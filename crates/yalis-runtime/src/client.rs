use std::{
    cell::{Ref, RefCell, RefMut},
    rc::Rc,
};
use yalis_core::{Backend, Change, Epoch, Fault, PROBE_INTERVAL_MS, Receiver};
use yalis_wire::{Assembler, Frame};

// The actor runs on one input worker, not on network/UI threads. RefCell keeps
// backend ownership reusable between epochs without sharing a native write lock.
struct BackendHandle<B>(Rc<RefCell<B>>);
impl<B: Backend> Backend for BackendHandle<B> {
    type Error = B::Error;
    fn apply(&mut self, changes: &[Change]) -> Result<(), Self::Error> {
        self.0.borrow_mut().apply(changes)
    }
    fn release_all(&mut self) -> Result<(), Self::Error> {
        self.0.borrow_mut().release_all()
    }
}

struct Active<B: Backend> {
    epoch: Epoch,
    receiver: Receiver<BackendHandle<B>>,
    assembler: Assembler,
    prepared_at: u64,
    next_probe: u64,
    next_ack: u64,
    last_ack: u64,
    ready: bool,
    committed: bool,
    closing: Option<u64>,
}

/// Destination actor for one authenticated connection, inside the input worker.
/// It owns probe creation, deadline checks, reconciliation and native writes.
/// A frozen network/service process cannot renew its lease using cached traffic.
pub struct ClientWorker<B: Backend> {
    session: [u8; 16],
    backend: Rc<RefCell<B>>,
    active: Option<Active<B>>,
    last_route: u64,
    now: u64,
    usable: bool,
    last_closed: Option<(Epoch, u64)>,
}

impl<B: Backend> ClientWorker<B> {
    pub fn new(session: [u8; 16], mut backend: B) -> Result<Self, Fault> {
        backend.release_all().map_err(|_| Fault::Backend)?;
        Ok(Self {
            session,
            backend: Rc::new(RefCell::new(backend)),
            active: None,
            last_route: 0,
            now: 0,
            usable: true,
            last_closed: None,
        })
    }

    pub fn backend(&self) -> Ref<'_, B> {
        self.backend.borrow()
    }
    pub fn backend_mut(&mut self) -> RefMut<'_, B> {
        self.backend.borrow_mut()
    }
    pub fn is_local(&self) -> bool {
        self.active.as_ref().is_none_or(|a| !a.committed)
    }
    pub fn active_epoch(&self) -> Option<Epoch> {
        self.active.as_ref().map(|a| a.epoch)
    }
    /// A retired native backend needs a new owner before this session is usable.
    pub fn usable(&self) -> bool {
        self.usable
    }

    fn close_fault(&mut self, fault: Fault, output: &mut Vec<Frame>) {
        // A failed native operation needs a new worker/device, even if the
        // subsequent best-effort release succeeds. Never advertise it Ready.
        if fault == Fault::Backend {
            self.usable = false;
        }
        if let Some(mut active) = self.active.take() {
            active.receiver.abort(fault);
            if active.receiver.cleanup_failed() {
                self.usable = false;
            }
            output.push(Frame::Fault {
                epoch: active.epoch,
                code: fault_code(fault),
            });
        }
    }

    pub fn disconnect(&mut self) {
        let mut ignored = Vec::new();
        self.close_fault(Fault::Disconnected, &mut ignored);
    }

    /// Drain received frames first, then call with a fresh worker-local time.
    /// Expiry/cleanup wins over a simultaneous destination repeat deadline.
    pub fn poll_backend(&mut self, now: u64) -> Vec<Frame> {
        let mut output = self.tick(now);
        if self.usable {
            let result = self.backend.borrow_mut().poll();
            if result.is_err() {
                self.close_fault(Fault::Backend, &mut output);
            }
        }
        output
    }

    /// Call on a timer independent of all stream reads, before handling new data.
    pub fn tick(&mut self, now: u64) -> Vec<Frame> {
        let mut output = Vec::new();
        if now < self.now {
            self.close_fault(Fault::ClockRegressed, &mut output);
            self.usable = false;
            return output;
        }
        self.now = now;
        let failure = self.active.as_mut().and_then(|a| {
            if !a.committed && now.saturating_sub(a.prepared_at) >= yalis_core::SWITCH_OPEN_MS {
                return Some(Fault::NotReady);
            }
            a.receiver.tick(now).err()
        });
        if let Some(failure) = failure {
            self.close_fault(failure, &mut output);
            return output;
        }
        if let Some(a) = &mut self.active {
            if now >= a.next_probe {
                match a.receiver.probe(now) {
                    Ok(id) => {
                        output.push(Frame::Probe { epoch: a.epoch, id });
                        a.next_probe = now.saturating_add(PROBE_INTERVAL_MS);
                    }
                    Err(failure) => {
                        self.close_fault(failure, &mut output);
                        return output;
                    }
                }
            }
            if a.committed && now >= a.next_ack && a.receiver.history_seq() != a.last_ack {
                a.last_ack = a.receiver.history_seq();
                a.next_ack = now.saturating_add(10);
                output.push(Frame::AppliedAck {
                    epoch: a.epoch,
                    history_seq: a.last_ack,
                });
            }
        }
        output
    }

    pub fn receive(&mut self, frame: Frame, now: u64) -> Vec<Frame> {
        let mut output = self.tick(now);
        if !self.usable || frame.epoch().session != self.session {
            return output;
        }
        let epoch = frame.epoch();
        if let Frame::Prepare(_) = frame {
            if self.active_epoch() == Some(epoch) {
                if self.active.as_ref().is_some_and(|a| a.ready) {
                    output.push(Frame::Ready(epoch));
                }
                return output;
            }
            if epoch.route == 0 || epoch.route <= self.last_route {
                return output;
            }
            if self.active.is_some() {
                self.close_fault(Fault::NotReady, &mut output);
            }
            if !self.usable {
                return output;
            }
            self.last_route = epoch.route;
            self.active = Some(Active {
                epoch,
                receiver: Receiver::new(epoch, BackendHandle(self.backend.clone())),
                assembler: Assembler::new(epoch),
                prepared_at: now,
                next_probe: now,
                next_ack: now,
                last_ack: 0,
                ready: false,
                committed: false,
                closing: None,
            });
            output.extend(self.tick(now));
            return output;
        }
        let Some(active) = &mut self.active else {
            if let Frame::Close { final_seq, .. } = frame
                && self.last_closed == Some((epoch, final_seq))
            {
                output.push(Frame::Close { epoch, final_seq });
            }
            return output;
        };
        if active.epoch != epoch {
            return output;
        }
        let result = match frame {
            Frame::Commit(_) => active.receiver.commit(now).map(|_| {
                active.committed = true;
                output.push(Frame::Commit(epoch));
            }),
            Frame::Records { records, .. } => {
                active.receiver.records(epoch, &records, now).map(|_| ())
            }
            Frame::SnapshotPart(part) => match active.assembler.push(part, now) {
                Ok(Some(snapshot)) => {
                    let result = active.receiver.snapshot(snapshot, now).map(|_| ());
                    if result.is_ok()
                        && !active.ready
                        && active
                            .receiver
                            .lease_deadline()
                            .is_some_and(|deadline| now < deadline)
                    {
                        active.ready = true;
                        output.push(Frame::Ready(epoch));
                    }
                    result
                }
                Ok(None) => Ok(()),
                Err(_) => Err(Fault::Malformed),
            },
            Frame::Close { final_seq, .. } => active
                .receiver
                .close(epoch, final_seq, now)
                .map(|_| active.closing = Some(final_seq)),
            Frame::Fault { .. } => Err(Fault::Disconnected),
            _ => Err(Fault::Malformed),
        };
        if let Err(failure) = result {
            self.close_fault(failure, &mut output);
            return output;
        }
        if active.receiver.is_terminal() {
            output.push(Frame::AppliedAck {
                epoch,
                history_seq: active.receiver.history_seq(),
            });
            if let Some(final_seq) = active.closing {
                self.last_closed = Some((epoch, final_seq));
                output.push(Frame::Close { epoch, final_seq });
            }
            self.active = None;
        } else {
            output.extend(self.tick(now));
        }
        output
    }
}

// Explicit stable IPC fault codes; never cast Rust enum layout onto a wire.
pub fn fault_code(fault: Fault) -> u16 {
    match fault {
        Fault::Malformed => 1,
        Fault::Conflict => 2,
        Fault::InvalidHistory => 3,
        Fault::HistoricalContext => 4,
        Fault::SnapshotContradiction => 5,
        Fault::LeaseExpired => 6,
        Fault::GapExpired => 7,
        Fault::PendingExpired => 8,
        Fault::Overflow => 9,
        Fault::CounterExhausted => 10,
        Fault::CaptureLost => 11,
        Fault::Backend => 12,
        Fault::ClockRegressed => 13,
        Fault::NotReady => 14,
        Fault::Disconnected => 15,
        Fault::Suspended => 16,
    }
}

pub fn fault_from_code(code: u16) -> Option<Fault> {
    [
        Fault::Malformed,
        Fault::Conflict,
        Fault::InvalidHistory,
        Fault::HistoricalContext,
        Fault::SnapshotContradiction,
        Fault::LeaseExpired,
        Fault::GapExpired,
        Fault::PendingExpired,
        Fault::Overflow,
        Fault::CounterExhausted,
        Fault::CaptureLost,
        Fault::Backend,
        Fault::ClockRegressed,
        Fault::NotReady,
        Fault::Disconnected,
        Fault::Suspended,
    ]
    .into_iter()
    .find(|fault| fault_code(*fault) == code)
}

/// Retire only the routing epoch after a transient delivery/scheduling failure.
/// Native, identity, framing and history corruption still end the session.
pub fn recoverable_route_fault(fault: Fault) -> bool {
    matches!(
        fault,
        Fault::LeaseExpired
            | Fault::GapExpired
            | Fault::PendingExpired
            | Fault::HistoricalContext
            | Fault::NotReady
            | Fault::Disconnected
    )
}
