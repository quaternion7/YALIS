use std::collections::VecDeque;

use crate::*;

/// Source-side journal for one committed remote epoch.
/// Call only from the serialized capture pipeline, never a cached network view.
pub struct Sender {
    epoch: Epoch,
    seq: u64,
    state_seq: u64,
    tick: u64,
    held: Held,
    journal: VecDeque<Record>,
    fault: Option<Fault>,
    closed: bool,
}

impl Sender {
    pub fn new(epoch: Epoch) -> Self {
        Self {
            epoch,
            seq: 0,
            state_seq: 0,
            tick: 0,
            held: Held::new(),
            journal: VecDeque::new(),
            fault: None,
            closed: false,
        }
    }

    pub fn event_cut(&self) -> u64 {
        self.seq
    }

    pub fn journal(&self) -> &VecDeque<Record> {
        &self.journal
    }

    pub fn held(&self) -> &Held {
        &self.held
    }

    pub fn capture_lost(&mut self) -> Fault {
        self.fault = Some(Fault::CaptureLost);
        Fault::CaptureLost
    }

    fn check(&mut self, tick: u64) -> Result<(), Fault> {
        if let Some(fault) = self.fault {
            return Err(fault);
        }
        if self.closed {
            return Err(Fault::NotReady);
        }
        if tick < self.tick {
            self.fault = Some(Fault::ClockRegressed);
            return Err(Fault::ClockRegressed);
        }
        self.tick = tick;
        Ok(())
    }

    fn append(&mut self, change: Change, tick: u64) -> Result<Record, Fault> {
        self.check(tick)?;
        if self.journal.len() >= MAX_RECORDS
            || (self.journal.len() + 1) * RECORD_BUDGET_BYTES > MAX_BUFFER_BYTES
        {
            self.fault = Some(Fault::Overflow);
            return Err(Fault::Overflow);
        }
        let seq = self.seq.checked_add(1).filter(|s| *s < u64::MAX);
        let Some(seq) = seq else {
            self.fault = Some(Fault::CounterExhausted);
            return Err(Fault::CounterExhausted);
        };
        let record = Record {
            seq,
            source_tick: tick,
            change,
        };
        self.seq = seq;
        self.journal.push_back(record.clone());
        Ok(record)
    }

    /// Physical repeat notifications produce no record and cannot reset repeat.
    pub fn down(&mut self, input: Input, tick: u64) -> Result<Option<Record>, Fault> {
        self.check(tick)?;
        if !input.valid() {
            return Err(Fault::Malformed);
        }
        if self.held.contains_key(&input) {
            return Ok(None);
        }
        if self.held.len() >= MAX_HELD {
            self.fault = Some(Fault::Overflow);
            return Err(Fault::Overflow);
        }
        let press = self.seq.checked_add(1).ok_or(Fault::CounterExhausted)?;
        let record = self.append(Change::Down { input, press }, tick)?;
        self.held.insert(input, press);
        Ok(Some(record))
    }

    pub fn up(&mut self, input: Input, tick: u64) -> Result<Option<Record>, Fault> {
        self.check(tick)?;
        let Some(&press) = self.held.get(&input) else {
            return Ok(None);
        };
        let record = self.append(Change::Up { input, press }, tick)?;
        self.held.remove(&input);
        Ok(Some(record))
    }

    pub fn motion(&mut self, x: i32, y: i32, tick: u64) -> Result<Record, Fault> {
        self.append(Change::Motion { x, y }, tick)
    }

    pub fn wheel(&mut self, horizontal: i32, vertical: i32, tick: u64) -> Result<Record, Fault> {
        self.append(
            Change::Wheel {
                horizontal,
                vertical,
            },
            tick,
        )
    }

    pub fn acknowledge(&mut self, epoch: Epoch, history_seq: u64) -> Result<(), Fault> {
        if epoch != self.epoch {
            return Ok(());
        }
        if history_seq > self.seq {
            self.fault = Some(Fault::InvalidHistory);
            return Err(Fault::InvalidHistory);
        }
        while self.journal.front().is_some_and(|r| r.seq <= history_seq) {
            self.journal.pop_front();
        }
        Ok(())
    }

    /// Invoke after a healthy capture barrier that incorporates queued input.
    /// A source overflow must call capture_lost; a state query cannot repair it.
    pub fn snapshot(&mut self, probe: u64, tick: u64) -> Result<Snapshot, Fault> {
        self.check(tick)?;
        self.state_seq = self
            .state_seq
            .checked_add(1)
            .filter(|s| *s < u64::MAX)
            .ok_or(Fault::CounterExhausted)?;
        let skip = self.journal.len().saturating_sub(MAX_RECENT);
        Ok(Snapshot {
            epoch: self.epoch,
            state_seq: self.state_seq,
            event_cut: self.seq,
            source_tick: tick,
            probe,
            held: self.held.clone(),
            recent: self.journal.iter().skip(skip).cloned().collect(),
        })
    }

    /// Append terminal ups before freezing the journal's final sequence.
    /// The caller sends one final snapshot, then must stop freshness responses.
    pub fn close(&mut self, probe: u64, tick: u64) -> Result<(u64, Snapshot), Fault> {
        self.check(tick)?;
        for input in self.held.keys().copied().collect::<Vec<_>>() {
            self.up(input, tick)?;
        }
        let snapshot = self.snapshot(probe, tick)?;
        self.closed = true;
        Ok((self.seq, snapshot))
    }
}
