use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    time::Duration,
};
use yalis_core::{MAX_HELD, OWNER_STALL_MS};
use yalis_windows_input::{Control, KeyCode, NativeEvent, NativeSink};

pub const GUARD_PACKET_LIMIT: usize = 256 * 1024;
pub const GUARD_EVENT_LIMIT: usize = 8192;
// Keep ready-reply, caller scheduling and process reaping separate from the
// post-expiry release budget. None of these refresh the guardian's owner lease.
pub const GUARD_RPC_MS: u64 = 500;
// Only an empty poll with no owned input can use the extra scheduling margin.
pub(crate) const GUARD_IDLE_RPC_MS: u64 = 750;
pub const GUARD_REAP_MS: u64 = 1000;
const _: () = assert!(GUARD_RPC_MS < GUARD_IDLE_RPC_MS);
const _: () = assert!(GUARD_IDLE_RPC_MS < yalis_windows_input::NATIVE_IO_BUDGET_MS);
const _: () = assert!(yalis_windows_input::NATIVE_IO_BUDGET_MS < OWNER_STALL_MS);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuardRequest {
    pub sequence: u64,
    pub echo: u64,
    pub events: Vec<NativeEvent>,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuardReply {
    pub sequence: u64,
    pub challenge: u64,
    pub model_only: bool,
}

fn error(text: &str) -> io::Error {
    io::Error::other(text)
}

pub fn next_owned(
    owned: &BTreeSet<Control>,
    events: &[NativeEvent],
) -> io::Result<(BTreeSet<Control>, BTreeSet<Control>)> {
    if events.len() > GUARD_EVENT_LIMIT {
        return Err(error("Guardian event limit"));
    }
    let mut next = owned.clone();
    let mut intent = owned.clone();
    for event in events {
        let transition = match *event {
            NativeEvent::Key { code, down } => {
                match code {
                    KeyCode::Scan { code: 1..=127, .. } | KeyCode::Virtual(1..=255) => {}
                    _ => return Err(error("Invalid guardian key code")),
                }
                Some((Control::Key(code), down))
            }
            NativeEvent::Button {
                button: button @ 1..=5,
                down,
            } => Some((Control::Button(button), down)),
            NativeEvent::Motion { .. }
            | NativeEvent::MotionPixels { .. }
            | NativeEvent::Wheel { .. } => None,
            _ => return Err(error("Secure attention must use the service broker")),
        };
        if let Some((control, down)) = transition {
            if down {
                next.insert(control);
                intent.insert(control);
            } else {
                next.remove(&control);
            }
        }
        if next.len() > MAX_HELD || intent.len() > MAX_HELD {
            return Err(error("Guardian ownership limit"));
        }
    }
    Ok((next, intent))
}

/// Only the injector process owns this sink. Challenges are issued by this
/// loop, with deadlines from issue time, never from delayed echo arrival.
pub struct Guardian<S: NativeSink> {
    sink: S,
    model_only: bool,
    owned: BTreeSet<Control>,
    sequence: u64,
    challenge: u64,
    probes: BTreeMap<u64, u64>,
    deadline: u64,
    last_issue: u64,
    now: u64,
    failed: bool,
}
impl<S: NativeSink> Guardian<S> {
    pub fn new(sink: S, now: u64, model_only: bool) -> Self {
        Self {
            sink,
            model_only,
            owned: BTreeSet::new(),
            sequence: 0,
            challenge: 1,
            probes: BTreeMap::from([(1, now)]),
            deadline: now.saturating_add(OWNER_STALL_MS),
            last_issue: now,
            now,
            failed: false,
        }
    }
    pub fn hello(&self) -> GuardReply {
        GuardReply {
            sequence: 0,
            challenge: 1,
            model_only: self.model_only,
        }
    }
    pub fn sink(&self) -> &S {
        &self.sink
    }
    pub fn owned(&self) -> &BTreeSet<Control> {
        &self.owned
    }
    pub fn release(&mut self) -> io::Result<()> {
        self.failed = true;
        let events: Vec<_> = self.owned.iter().map(|c| c.event(false)).collect();
        if !events.is_empty() {
            self.sink.emit(&events)?;
        }
        self.owned.clear();
        Ok(())
    }
    pub fn tick(&mut self, now: u64) -> io::Result<()> {
        if self.failed || now < self.now || now >= self.deadline {
            let release = self.release();
            return Err(release
                .err()
                .unwrap_or_else(|| error("Guardian owner lease expired or clock regressed")));
        }
        self.now = now;
        Ok(())
    }
    pub fn receive(&mut self, request: GuardRequest, now: u64) -> io::Result<GuardReply> {
        self.tick(now)?;
        let result = (|| {
            if request.sequence
                != self
                    .sequence
                    .checked_add(1)
                    .filter(|v| *v < u64::MAX)
                    .ok_or_else(|| error("Guardian sequence exhausted"))?
            {
                return Err(error("Guardian sequence mismatch"));
            }
            let issued = *self
                .probes
                .get(&request.echo)
                .ok_or_else(|| error("Unknown guardian challenge"))?;
            if now >= issued.saturating_add(OWNER_STALL_MS) {
                return Err(error("Expired guardian challenge"));
            }
            let (next, intent) = next_owned(&self.owned, &request.events)?;
            self.owned = intent; // write-ahead ownership, before any native call
            if !request.events.is_empty() {
                self.sink.emit(&request.events)?;
            }
            self.owned = next;
            self.sequence = request.sequence;
            self.deadline = self.deadline.max(issued.saturating_add(OWNER_STALL_MS));
            self.probes
                .retain(|_, sent| now < sent.saturating_add(OWNER_STALL_MS));
            if now.saturating_sub(self.last_issue) >= 20 {
                self.challenge = self
                    .challenge
                    .checked_add(1)
                    .filter(|n| *n < u64::MAX)
                    .ok_or_else(|| error("Guardian challenge exhausted"))?;
                self.probes.insert(self.challenge, now);
                self.last_issue = now;
            }
            Ok(GuardReply {
                sequence: self.sequence,
                challenge: self.challenge,
                model_only: self.model_only,
            })
        })();
        if result.is_err() {
            let _ = self.release();
        }
        result
    }
}
impl<S: NativeSink> Drop for Guardian<S> {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

pub trait GuardLink {
    fn exchange(&mut self, request: GuardRequest, timeout: Duration) -> io::Result<GuardReply>;
    /// Must confirm process termination before a rescue injection can run.
    fn terminate(&mut self, timeout: Duration) -> io::Result<()>;
}

/// Parent-side mirrored intent survives an injector crash. The parent is itself
/// a privileged session helper, so it can release on the original input desktop.
/// If the parent stalls/dies, the child's independent challenge lease releases.
pub struct GuardedSink<L: GuardLink, R: NativeSink> {
    link: L,
    rescue: R,
    owned: BTreeSet<Control>,
    sequence: u64,
    echo: u64,
    model_only: bool,
    failed: bool,
}
impl<L: GuardLink, R: NativeSink> GuardedSink<L, R> {
    pub fn new(link: L, rescue: R, hello: GuardReply) -> io::Result<Self> {
        if hello.sequence != 0 || hello.challenge != 1 {
            return Err(error("Invalid guardian hello"));
        }
        Ok(Self {
            link,
            rescue,
            owned: BTreeSet::new(),
            sequence: 0,
            echo: 1,
            model_only: hello.model_only,
            failed: false,
        })
    }
    pub fn owned(&self) -> &BTreeSet<Control> {
        &self.owned
    }
    pub fn is_failed(&self) -> bool {
        self.failed
    }
    pub fn shutdown(&mut self) -> io::Result<()> {
        self.failed = true;
        self.link.terminate(Duration::from_millis(GUARD_REAP_MS))?;
        let releases: Vec<_> = self.owned.iter().map(|c| c.event(false)).collect();
        if !releases.is_empty() {
            self.rescue.emit(&releases)?;
        }
        self.owned.clear();
        Ok(())
    }
    fn send(&mut self, events: &[NativeEvent]) -> io::Result<()> {
        if self.failed {
            return Err(error("Guardian sink retired"));
        }
        let (next, intent) = next_owned(&self.owned, events)?;
        let sequence = self
            .sequence
            .checked_add(1)
            .filter(|n| *n < u64::MAX)
            .ok_or_else(|| error("Guardian sequence exhausted"))?;
        let budget = if events.is_empty() && self.owned.is_empty() {
            GUARD_IDLE_RPC_MS
        } else {
            GUARD_RPC_MS
        };
        self.owned = intent;
        let result = self.link.exchange(
            GuardRequest {
                sequence,
                echo: self.echo,
                events: events.to_vec(),
            },
            Duration::from_millis(budget),
        );
        match result {
            Ok(reply)
                if reply.sequence == sequence
                    && reply.model_only == self.model_only
                    && reply.challenge >= self.echo
                    && reply.challenge < u64::MAX =>
            {
                self.sequence = sequence;
                self.echo = reply.challenge;
                self.owned = next;
                Ok(())
            }
            reply => {
                let cause = match reply {
                    Err(error) => error,
                    Ok(_) => error("Guardian reply mismatch"),
                };
                let cleanup = self.shutdown();
                Err(error(&match cleanup {
                    Ok(()) => format!("Guardian write failed: {cause}; no input batch retried"),
                    Err(cleanup) => {
                        format!("Guardian write failed: {cause}; cleanup failed: {cleanup}")
                    }
                }))
            }
        }
    }
}
impl<L: GuardLink, R: NativeSink> NativeSink for GuardedSink<L, R> {
    fn emit(&mut self, events: &[NativeEvent]) -> io::Result<()> {
        self.send(events)
    }
    fn poll(&mut self) -> io::Result<()> {
        self.send(&[])
    }
}
impl<L: GuardLink, R: NativeSink> Drop for GuardedSink<L, R> {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}
