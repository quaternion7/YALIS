use std::collections::BTreeMap;
use yalis_core::*;
use yalis_runtime::*;
use yalis_wire::{Frame, fragment};

#[derive(Default)]
struct CheckedBackend {
    held: BTreeMap<Input, u64>,
    trace: Vec<Change>,
    fail_cleanup: bool,
}
impl Backend for CheckedBackend {
    type Error = ();
    fn apply(&mut self, changes: &[Change]) -> Result<(), ()> {
        for change in changes {
            match *change {
                Change::Down { input, press } => assert!(self.held.insert(input, press).is_none()),
                Change::Up { input, press } => assert_eq!(self.held.remove(&input), Some(press)),
                _ => (),
            }
            self.trace.push(change.clone());
        }
        Ok(())
    }
    fn release_all(&mut self) -> Result<(), ()> {
        if self.fail_cleanup {
            return Err(());
        }
        for (input, press) in std::mem::take(&mut self.held) {
            self.trace.push(Change::Up { input, press });
        }
        Ok(())
    }
}
fn epoch() -> Epoch {
    Epoch {
        session: [42; 16],
        route: 1,
    }
}
fn snapshot(
    worker: &mut ClientWorker<CheckedBackend>,
    snapshot: &Snapshot,
    now: u64,
) -> Vec<Frame> {
    fragment(snapshot, 1000)
        .unwrap()
        .into_iter()
        .flat_map(|frame| worker.receive(frame, now))
        .collect()
}
fn prepared() -> (ClientWorker<CheckedBackend>, Sender) {
    let mut worker = ClientWorker::new(epoch().session, CheckedBackend::default()).unwrap();
    let messages = worker.receive(Frame::Prepare(epoch()), 0);
    let id = messages
        .iter()
        .find_map(|m| {
            if let Frame::Probe { id, .. } = m {
                Some(*id)
            } else {
                None
            }
        })
        .unwrap();
    let mut sender = Sender::new(epoch());
    assert!(
        snapshot(&mut worker, &sender.snapshot(id, 100).unwrap(), 1)
            .contains(&Frame::Ready(epoch()))
    );
    assert!(worker.is_local());
    worker.receive(Frame::Commit(epoch()), 2);
    assert!(!worker.is_local());
    (worker, sender)
}

#[test]
fn input_requires_fresh_preparation_and_explicit_commit() {
    let mut worker = ClientWorker::new(epoch().session, CheckedBackend::default()).unwrap();
    let mut sender = Sender::new(epoch());
    worker.receive(Frame::Prepare(epoch()), 0);
    let down = sender.down(Input::key(4), 0).unwrap().unwrap();
    let output = worker.receive(
        Frame::Records {
            epoch: epoch(),
            records: vec![down],
        },
        1,
    );
    assert!(
        output
            .iter()
            .any(|m| matches!(m, Frame::Fault { code: 14, .. }))
    );
    assert!(worker.backend().trace.is_empty() && worker.is_local());
    assert!(worker.receive(Frame::Commit(epoch()), 2).is_empty());
}

#[test]
fn snapshot_accelerates_release_and_late_stream_does_not_repeat_it() {
    let (mut worker, mut sender) = prepared();
    let down = sender.down(Input::key(4), 101).unwrap().unwrap();
    worker.receive(
        Frame::Records {
            epoch: epoch(),
            records: vec![down.clone()],
        },
        3,
    );
    let up = sender.up(Input::key(4), 102).unwrap().unwrap();
    let mut latest = sender.snapshot(1, 103).unwrap();
    latest.recent.clear();
    snapshot(&mut worker, &latest, 4);
    worker.receive(
        Frame::Records {
            epoch: epoch(),
            records: vec![down, up],
        },
        5,
    );
    assert_eq!(worker.backend().trace.len(), 2);
    assert!(worker.backend().held.is_empty());
}

#[test]
fn unseen_completed_tap_waits_for_history_and_is_applied_once() {
    let (mut worker, mut sender) = prepared();
    let records = vec![
        sender.down(Input::key(4), 101).unwrap().unwrap(),
        sender.up(Input::key(4), 102).unwrap().unwrap(),
    ];
    let mut latest = sender.snapshot(1, 103).unwrap();
    latest.recent.clear();
    snapshot(&mut worker, &latest, 3);
    assert!(worker.backend().trace.is_empty());
    worker.receive(
        Frame::Records {
            epoch: epoch(),
            records: records.clone(),
        },
        4,
    );
    worker.receive(
        Frame::Records {
            epoch: epoch(),
            records,
        },
        5,
    );
    assert_eq!(worker.backend().trace.len(), 2);
    assert!(worker.backend().held.is_empty());
}

#[test]
fn cached_heartbeat_cannot_renew_lease_or_rearm_closed_epoch() {
    let (mut worker, mut sender) = prepared();
    let down = sender.down(Input::key(4), 101).unwrap().unwrap();
    worker.receive(
        Frame::Records {
            epoch: epoch(),
            records: vec![down],
        },
        3,
    );
    snapshot(&mut worker, &sender.snapshot(1, 102).unwrap(), 60);
    assert!(!worker.is_local());
    assert!(
        worker
            .tick(yalis_core::LEASE_MS - 1)
            .iter()
            .all(|m| !matches!(m, Frame::Fault { .. }))
    );
    assert!(
        worker
            .tick(yalis_core::LEASE_MS)
            .iter()
            .any(|m| matches!(m, Frame::Fault { code: 6, .. }))
    );
    assert!(worker.is_local() && worker.backend().held.is_empty());
    snapshot(
        &mut worker,
        &sender.snapshot(1, 103).unwrap(),
        yalis_core::LEASE_MS + 1,
    );
    worker.receive(Frame::Prepare(epoch()), yalis_core::LEASE_MS + 2);
    worker.receive(Frame::Commit(epoch()), yalis_core::LEASE_MS + 3);
    assert!(worker.is_local() && worker.active_epoch().is_none());
    assert_eq!(worker.backend().trace.len(), 2);
}

#[test]
fn close_must_drain_final_history_before_acknowledging_success() {
    let (mut worker, mut sender) = prepared();
    let down = sender.down(Input::key(4), 101).unwrap().unwrap();
    worker.receive(
        Frame::Records {
            epoch: epoch(),
            records: vec![down],
        },
        3,
    );
    let (final_seq, mut final_state) = sender.close(1, 102).unwrap();
    final_state.recent.clear();
    snapshot(&mut worker, &final_state, 4);
    let output = worker.receive(
        Frame::Close {
            epoch: epoch(),
            final_seq,
        },
        5,
    );
    assert!(!output.contains(&Frame::AppliedAck {
        epoch: epoch(),
        history_seq: final_seq
    }));
    let output = worker.receive(
        Frame::Records {
            epoch: epoch(),
            records: sender.journal().iter().cloned().collect(),
        },
        6,
    );
    assert!(output.contains(&Frame::AppliedAck {
        epoch: epoch(),
        history_seq: final_seq
    }));
    assert!(worker.is_local() && worker.backend().held.is_empty());
    worker.receive(Frame::Commit(epoch()), 7);
    assert!(worker.is_local());
}

#[test]
fn duplicate_prepare_does_not_extend_preparation_deadline() {
    let mut worker = ClientWorker::new(epoch().session, CheckedBackend::default()).unwrap();
    worker.receive(Frame::Prepare(epoch()), 0);
    worker.receive(Frame::Prepare(epoch()), yalis_core::SWITCH_OPEN_MS - 10);
    assert!(worker.tick(yalis_core::SWITCH_OPEN_MS - 1).is_empty());
    assert!(
        worker
            .tick(yalis_core::SWITCH_OPEN_MS)
            .iter()
            .any(|m| matches!(m, Frame::Fault { code: 14, .. }))
    );
    assert!(worker.active_epoch().is_none());
}

#[test]
fn other_session_and_old_epoch_never_touch_current_input() {
    let (mut worker, mut sender) = prepared();
    let down = sender.down(Input::key(4), 101).unwrap().unwrap();
    let old = Epoch {
        session: [9; 16],
        route: 10,
    };
    worker.receive(
        Frame::Records {
            epoch: old,
            records: vec![down.clone()],
        },
        3,
    );
    assert!(worker.backend().trace.is_empty());
    worker.receive(
        Frame::Records {
            epoch: epoch(),
            records: vec![down],
        },
        4,
    );
    worker.receive(
        Frame::Fault {
            epoch: old,
            code: 1,
        },
        5,
    );
    assert_eq!(worker.backend().held.len(), 1);
    worker.disconnect();
    assert!(worker.is_local() && worker.backend().held.is_empty());
}

#[test]
fn fragmented_worker_pipe_is_bounded_and_canonical() {
    let data = worker_frame(&Frame::Prepare(epoch())).unwrap();
    let mut inbox = WorkerInbox::default();
    for byte in &data[..data.len() - 1] {
        assert!(inbox.push(&[*byte]).unwrap().is_empty());
    }
    assert_eq!(
        inbox.push(&data[data.len() - 1..]).unwrap(),
        [Frame::Prepare(epoch())]
    );
    assert!(inbox.is_empty());
    assert!(inbox.push(&u32::MAX.to_be_bytes()).is_err());
    let mut inbox = WorkerInbox::default();
    assert!(inbox.push(&vec![0; yalis_wire::MAX_FRAME * 2 + 9]).is_err());
}
