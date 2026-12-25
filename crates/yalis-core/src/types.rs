use std::collections::BTreeMap;

pub const PROTOCOL_VERSION: u16 = 1;
pub const HEARTBEAT_MS: u64 = 10;
pub const PROBE_INTERVAL_MS: u64 = 20;
// End-to-end freshness includes capture IPC, both schedulers and the network.
// A measured 114 ms Wi-Fi spike must not invalidate otherwise healthy input.
// This is an expiry bound, never an intentional input/playout delay.
pub const LEASE_MS: u64 = 250;
// Process/IPC liveness is distinct from the destination's held-input freshness.
// A busy scheduler may delay native work without proving that its owner died.
pub const OWNER_STALL_MS: u64 = 2000;
pub const IPC_IO_MS: u64 = 1000;
// Preparing a new route grants no destination input authority. Its multi-step
// handshake has a separate bound from freshness/ownership of active input.
pub const SWITCH_OPEN_MS: u64 = 1000;
// Empty routes may survive scheduling gaps; this never authorizes stale input.
pub const IDLE_ROUTE_MS: u64 = OWNER_STALL_MS;
pub const CLEANUP_MS: u64 = 20;
pub const GAP_MS: u64 = 500;
pub const PENDING_MS: u64 = 750;
pub const MAX_RECORDS: usize = 4096;
pub const MAX_BUFFER_BYTES: usize = 256 * 1024;
pub const RECORD_BUDGET_BYTES: usize = 64;
pub const MAX_RECENT: usize = 32;
pub const MAX_HELD: usize = 1024;
pub const MAX_SNAPSHOT_BYTES: usize = 16 * 1024;
pub const MAX_PARTS: usize = 32;
pub const MAX_ASSEMBLIES: usize = 4;
pub const DATAGRAM_CAP: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Epoch {
    pub session: [u8; 16],
    pub route: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Input {
    Key { page: u16, usage: u16 },
    Button(u16),
}

impl Input {
    pub const fn key(usage: u16) -> Self {
        Self::Key { page: 7, usage }
    }

    pub fn valid(self) -> bool {
        match self {
            Self::Key { page, usage } => page != 0 && usage != 0,
            Self::Button(button) => button != 0,
        }
    }
}

pub type Held = BTreeMap<Input, u64>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Down {
        input: Input,
        press: u64,
    },
    Up {
        input: Input,
        press: u64,
    },
    Motion {
        x: i32,
        y: i32,
    },
    /// Units of 1/120 of a conventional wheel detent, on both platforms.
    Wheel {
        horizontal: i32,
        vertical: i32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub seq: u64,
    pub source_tick: u64,
    pub change: Change,
}

impl Record {
    pub fn valid(&self) -> bool {
        if self.seq == 0 || self.seq == u64::MAX {
            return false;
        }
        match self.change {
            Change::Down { input, press } => input.valid() && press == self.seq,
            Change::Up { input, press } => input.valid() && press > 0 && press < self.seq,
            _ => true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub epoch: Epoch,
    pub state_seq: u64,
    pub event_cut: u64,
    pub source_tick: u64,
    pub probe: u64,
    pub held: Held,
    pub recent: Vec<Record>,
}

impl Snapshot {
    pub fn valid(&self) -> bool {
        self.state_seq > 0
            && self.state_seq < u64::MAX
            && self.event_cut < u64::MAX
            && self.held.len() <= MAX_HELD
            && self.recent.len() <= MAX_RECENT
            && self
                .held
                .iter()
                .all(|(input, press)| input.valid() && *press > 0 && *press <= self.event_cut)
            && self
                .recent
                .iter()
                .all(|r| r.valid() && r.seq <= self.event_cut)
            && self.recent.windows(2).all(|r| r[0].seq + 1 == r[1].seq)
            && self.recent.last().is_none_or(|r| r.seq == self.event_cut)
    }
}

/// A backend must serialize batches and independently release its owned devices
/// on process death/stall. This interface alone cannot prove that watchdog.
pub trait Backend {
    type Error;
    fn apply(&mut self, operations: &[Change]) -> Result<(), Self::Error>;
    fn release_all(&mut self) -> Result<(), Self::Error>;
    /// Optional destination-local work, after draining input and checking expiry.
    /// Repeats never authorize records or renew a network lease.
    fn poll(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Malformed,
    Conflict,
    InvalidHistory,
    HistoricalContext,
    SnapshotContradiction,
    LeaseExpired,
    GapExpired,
    PendingExpired,
    Overflow,
    CounterExhausted,
    CaptureLost,
    Backend,
    ClockRegressed,
    NotReady,
    Disconnected,
    Suspended,
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for Fault {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Applied,
    Buffered,
    Ignored,
}
