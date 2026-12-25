use std::collections::{BTreeMap, BTreeSet};

use crate::*;

#[derive(Clone)]
struct Pending {
    record: Record,
    learned: u64,
}

/// Single-owner state machine. The caller must run timers independently from
/// the stream reader, and must invalidate this epoch on suspend/resume.
pub struct Receiver<B: Backend> {
    epoch: Epoch,
    backend: B,
    committed: bool,
    terminal: bool,
    fault: Option<Fault>,
    cleanup_failed: bool,
    now: u64,
    history_seq: u64,
    history_held: Held,
    injected_held: Held,
    closed_early: BTreeSet<(Input, u64)>,
    pending: BTreeMap<u64, Pending>,
    resolved: BTreeMap<u64, Record>,
    snapshot: Option<Snapshot>,
    cut_evidence: BTreeMap<u64, u64>,
    probes: BTreeMap<u64, u64>,
    probe_seq: u64,
    lease: Option<u64>,
    gap_since: Option<u64>,
    gap_seq: Option<u64>,
    catch_up: Option<u64>,
    final_seq: Option<u64>,
}

impl<B: Backend> Receiver<B> {
    pub fn new(epoch: Epoch, backend: B) -> Self {
        Self {
            epoch,
            backend,
            committed: false,
            terminal: false,
            fault: None,
            cleanup_failed: false,
            now: 0,
            history_seq: 0,
            history_held: Held::new(),
            injected_held: Held::new(),
            closed_early: BTreeSet::new(),
            pending: BTreeMap::new(),
            resolved: BTreeMap::new(),
            snapshot: None,
            cut_evidence: BTreeMap::new(),
            probes: BTreeMap::new(),
            probe_seq: 0,
            lease: None,
            gap_since: None,
            gap_seq: None,
            catch_up: None,
            final_seq: None,
        }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }
    pub fn history_seq(&self) -> u64 {
        self.history_seq
    }
    pub fn injected_held(&self) -> &Held {
        &self.injected_held
    }
    pub fn history_held(&self) -> &Held {
        &self.history_held
    }
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }
    pub fn catch_up_barrier(&self) -> Option<u64> {
        self.catch_up
    }
    pub fn lease_deadline(&self) -> Option<u64> {
        self.lease
    }
    pub fn fault(&self) -> Option<Fault> {
        self.fault
    }
    pub fn is_terminal(&self) -> bool {
        self.terminal
    }
    pub fn cleanup_failed(&self) -> bool {
        self.cleanup_failed
    }

    pub fn abort(&mut self, fault: Fault) -> Fault {
        if !self.terminal {
            self.terminal = true;
            self.fault = Some(fault);
            self.cleanup_failed = self.backend.release_all().is_err();
            if !self.cleanup_failed {
                self.injected_held.clear();
            }
            self.pending.clear();
            self.closed_early.clear();
            self.probes.clear();
        }
        self.fault.unwrap_or(fault)
    }

    fn fail<T>(&mut self, fault: Fault) -> Result<T, Fault> {
        Err(self.abort(fault))
    }

    pub fn tick(&mut self, now: u64) -> Result<(), Fault> {
        if self.terminal {
            return Ok(());
        }
        if now < self.now {
            return self.fail(Fault::ClockRegressed);
        }
        self.now = now;
        if self.committed && self.lease.is_none_or(|d| now >= d) {
            let idle_grace = self.injected_held.is_empty()
                && self.history_held.is_empty()
                && self
                    .lease
                    .is_some_and(|d| now < d.saturating_add(IDLE_ROUTE_MS - LEASE_MS));
            if !idle_grace {
                return self.fail(Fault::LeaseExpired);
            }
        }
        if self
            .gap_since
            .is_some_and(|s| now.saturating_sub(s) >= GAP_MS)
        {
            return self.fail(Fault::GapExpired);
        }
        if self
            .pending
            .values()
            .any(|p| now.saturating_sub(p.learned) >= PENDING_MS)
        {
            return self.fail(Fault::PendingExpired);
        }
        self.probes
            .retain(|_, sent| now.saturating_sub(*sent) < LEASE_MS);
        Ok(())
    }

    pub fn probe(&mut self, now: u64) -> Result<u64, Fault> {
        self.tick(now)?;
        if self.terminal {
            return Err(self.fault.unwrap_or(Fault::NotReady));
        }
        self.probe_seq = match self.probe_seq.checked_add(1).filter(|s| *s < u64::MAX) {
            Some(seq) => seq,
            None => return self.fail(Fault::CounterExhausted),
        };
        if self.probes.len() >= 16 {
            return self.fail(Fault::Overflow);
        }
        self.probes.insert(self.probe_seq, now);
        Ok(self.probe_seq)
    }

    pub fn commit(&mut self, now: u64) -> Result<(), Fault> {
        self.tick(now)?;
        if self.terminal {
            return Err(self.fault.unwrap_or(Fault::NotReady));
        }
        if self.committed {
            return Ok(());
        }
        if self.lease.is_none_or(|d| now >= d)
            || self
                .snapshot
                .as_ref()
                .is_none_or(|s| s.event_cut != 0 || !s.held.is_empty())
        {
            return Err(Fault::NotReady);
        }
        self.committed = true;
        Ok(())
    }

    fn merge(&mut self, records: &[Record]) -> Result<(), Fault> {
        if records.len() > MAX_RECORDS {
            return self.fail(Fault::Overflow);
        }
        for record in records {
            if !record.valid() {
                return self.fail(Fault::Malformed);
            }
            if self.final_seq.is_some_and(|end| record.seq > end) {
                return self.fail(Fault::InvalidHistory);
            }
            if let Some(old) = self.resolved.get(&record.seq) {
                if old != record {
                    return self.fail(Fault::Conflict);
                }
                continue;
            }
            if record.seq <= self.history_seq {
                continue;
            }
            if let Some(old) = self.pending.get(&record.seq) {
                if old.record != *record {
                    return self.fail(Fault::Conflict);
                }
                continue;
            }
            if self.pending.len() >= MAX_RECORDS
                || (self.pending.len() + 1) * RECORD_BUDGET_BYTES > MAX_BUFFER_BYTES
            {
                return self.fail(Fault::Overflow);
            }
            self.pending.insert(
                record.seq,
                Pending {
                    record: record.clone(),
                    learned: self.now,
                },
            );
        }
        Ok(())
    }

    pub fn records(&mut self, epoch: Epoch, records: &[Record], now: u64) -> Result<Effect, Fault> {
        if epoch != self.epoch || self.terminal {
            return Ok(Effect::Ignored);
        }
        self.tick(now)?;
        if !self.committed {
            return self.fail(Fault::NotReady);
        }
        self.merge(records)?;
        let before = self.history_seq;
        self.drain()?;
        self.correct()?;
        self.update_gap();
        self.finish_close()?;
        Ok(if before != self.history_seq {
            Effect::Applied
        } else {
            Effect::Buffered
        })
    }

    pub fn snapshot(&mut self, snapshot: Snapshot, now: u64) -> Result<Effect, Fault> {
        if snapshot.epoch != self.epoch || self.terminal {
            return Ok(Effect::Ignored);
        }
        self.tick(now)?;
        if !snapshot.valid() {
            return self.fail(Fault::Malformed);
        }
        let Some(&sent) = self.probes.get(&snapshot.probe) else {
            return Ok(Effect::Ignored);
        };
        let deadline = sent.checked_add(LEASE_MS).ok_or(Fault::CounterExhausted)?;
        if now >= deadline {
            return Ok(Effect::Ignored);
        }
        if let Some(previous) = &self.snapshot {
            if snapshot.state_seq == previous.state_seq {
                if snapshot != *previous {
                    return self.fail(Fault::Conflict);
                }
                return Ok(Effect::Ignored);
            }
            if (snapshot.state_seq > previous.state_seq && snapshot.event_cut < previous.event_cut)
                || (snapshot.state_seq < previous.state_seq
                    && snapshot.event_cut > previous.event_cut)
            {
                return self.fail(Fault::SnapshotContradiction);
            }
            if snapshot.state_seq < previous.state_seq {
                return Ok(Effect::Ignored);
            }
        }
        if !self.committed && (snapshot.event_cut != 0 || !snapshot.held.is_empty()) {
            return self.fail(Fault::NotReady);
        }
        if self.final_seq.is_some_and(|end| snapshot.event_cut > end) {
            return self.fail(Fault::InvalidHistory);
        }
        // Install the barrier authority, merge the full tail, then drain/correct.
        // No accelerated release can interleave with tail application.
        self.merge(&snapshot.recent)?;
        self.lease = Some(self.lease.map_or(deadline, |d| d.max(deadline)));
        self.snapshot = Some(snapshot);
        self.note_cut(
            self.snapshot
                .as_ref()
                .expect("installed snapshot")
                .event_cut,
        )?;
        self.drain()?;
        self.correct()?;
        self.update_gap();
        self.finish_close()?;
        Ok(Effect::Applied)
    }

    fn check_equal_cut(&mut self) -> Result<(), Fault> {
        if self
            .snapshot
            .as_ref()
            .is_some_and(|s| s.event_cut == self.history_seq && s.held != self.history_held)
        {
            return self.fail(Fault::SnapshotContradiction);
        }
        Ok(())
    }

    fn drain(&mut self) -> Result<(), Fault> {
        // An empty route may wait out a hiccup, but stale freshness is never
        // authority to inject. A fresh echoed snapshot unlocks ordered history.
        if self.committed && self.lease.is_none_or(|deadline| self.now >= deadline) {
            return Ok(());
        }
        loop {
            self.check_equal_cut()?;
            let next = self.history_seq + 1;
            let Some(first) = self.pending.get(&next) else {
                break;
            };
            if self.catch_up.is_none()
                && let Change::Down { input, press } = first.record.change
                && let Some(snapshot) = &self.snapshot
                && first.record.seq <= snapshot.event_cut
                && snapshot.held.get(&input) != Some(&press)
            {
                self.catch_up = Some(snapshot.event_cut);
            }
            let end = if let Some(barrier) = self.catch_up {
                let contiguous = self
                    .pending
                    .range(next..=barrier)
                    .map(|(seq, _)| *seq)
                    .eq(next..=barrier);
                if !contiguous {
                    break;
                }
                barrier
            } else {
                // One native call for a bounded contiguous run. The backend
                // still receives every transition in order, and history only
                // advances after the whole write succeeds. Stop before an
                // unseen old press: its complete catch-up barrier must remain
                // atomic, including when it starts in the middle of this run.
                let mut end = next;
                for seq in next + 1..=next.saturating_add(MAX_RECENT as u64 - 1) {
                    let Some(item) = self.pending.get(&seq) else {
                        break;
                    };
                    if let Change::Down { input, press } = item.record.change
                        && self.snapshot.as_ref().is_some_and(|s| {
                            seq <= s.event_cut && s.held.get(&input) != Some(&press)
                        })
                    {
                        break;
                    }
                    end = seq;
                }
                end
            };
            self.apply_range(next, end)?;
            if self.catch_up == Some(end) {
                self.catch_up = None;
            }
        }
        self.check_equal_cut()
    }

    fn apply_range(&mut self, first: u64, last: u64) -> Result<(), Fault> {
        let mut history = self.history_held.clone();
        let mut injected = self.injected_held.clone();
        let mut closed = self.closed_early.clone();
        let mut operations = Vec::new();
        for seq in first..=last {
            let record = &self.pending[&seq].record;
            let contextual = !matches!(record.change, Change::Up { .. });
            if contextual
                && history
                    .iter()
                    .any(|(input, press)| injected.get(input) != Some(press))
            {
                return self.fail(Fault::HistoricalContext);
            }
            match record.change {
                Change::Down { input, press } => {
                    if history.insert(input, press).is_some() {
                        return self.fail(Fault::InvalidHistory);
                    }
                    if history.len() > MAX_HELD {
                        return self.fail(Fault::Overflow);
                    }
                    injected.insert(input, press);
                    operations.push(record.change.clone());
                }
                Change::Up { input, press } => {
                    if history.remove(&input) != Some(press) {
                        return self.fail(Fault::InvalidHistory);
                    }
                    if closed.remove(&(input, press)) {
                        // The OS release already happened; resolve history only.
                    } else if injected.get(&input) == Some(&press) {
                        injected.remove(&input);
                        operations.push(record.change.clone());
                    } else {
                        return self.fail(Fault::InvalidHistory);
                    }
                }
                _ => operations.push(record.change.clone()),
            }
            if self
                .snapshot
                .as_ref()
                .is_some_and(|s| s.event_cut == seq && s.held != history)
            {
                return self.fail(Fault::SnapshotContradiction);
            }
        }
        if !operations.is_empty() && self.backend.apply(&operations).is_err() {
            return self.fail(Fault::Backend);
        }
        self.history_held = history;
        self.injected_held = injected;
        self.closed_early = closed;
        for seq in first..=last {
            let item = self.pending.remove(&seq).expect("planned contiguous range");
            self.resolved.insert(seq, item.record);
        }
        while self.resolved.len() > MAX_RECORDS {
            self.resolved.pop_first();
        }
        self.history_seq = last;
        Ok(())
    }

    fn correct(&mut self) -> Result<(), Fault> {
        self.check_equal_cut()?;
        let Some(snapshot) = &self.snapshot else {
            return Ok(());
        };
        if snapshot.event_cut <= self.history_seq {
            return Ok(());
        }
        let releases: Vec<_> = self
            .injected_held
            .iter()
            .filter(|(input, press)| {
                **press <= snapshot.event_cut && snapshot.held.get(input) != Some(*press)
            })
            .map(|(input, press)| Change::Up {
                input: *input,
                press: *press,
            })
            .collect();
        if !releases.is_empty() && self.backend.apply(&releases).is_err() {
            return self.fail(Fault::Backend);
        }
        for release in releases {
            if let Change::Up { input, press } = release {
                self.injected_held.remove(&input);
                self.closed_early.insert((input, press));
            }
        }
        Ok(())
    }

    fn note_cut(&mut self, cut: u64) -> Result<(), Fault> {
        if cut > self.history_seq && !self.cut_evidence.contains_key(&cut) {
            if self.cut_evidence.len() >= MAX_RECORDS {
                return self.fail(Fault::Overflow);
            }
            self.cut_evidence.insert(cut, self.now);
        }
        Ok(())
    }

    fn update_gap(&mut self) {
        while self
            .cut_evidence
            .first_key_value()
            .is_some_and(|(cut, _)| *cut <= self.history_seq)
        {
            self.cut_evidence.pop_first();
        }
        let mut missing = self.history_seq + 1;
        if let Some(barrier) = self.catch_up {
            for (&seq, _) in self.pending.range(missing..=barrier) {
                if seq != missing {
                    break;
                }
                missing += 1;
            }
        }
        let mut evidence = self
            .pending
            .range(missing.saturating_add(1)..)
            .map(|(_, p)| p.learned)
            .min();
        if let Some(first) = self.cut_evidence.range(missing..).map(|(_, at)| *at).min() {
            evidence = Some(evidence.map_or(first, |t| t.min(first)));
        }
        if let Some(since) = evidence {
            self.gap_since = Some(if self.gap_seq == Some(missing) {
                self.gap_since.map_or(since, |old| old.min(since))
            } else {
                since
            });
            self.gap_seq = Some(missing);
        } else {
            self.gap_since = None;
            self.gap_seq = None;
        }
    }

    /// Close is terminal for authority, but final ordered history must drain.
    pub fn close(&mut self, epoch: Epoch, final_seq: u64, now: u64) -> Result<Effect, Fault> {
        if epoch != self.epoch || self.terminal {
            return Ok(Effect::Ignored);
        }
        self.tick(now)?;
        if !self.committed
            || final_seq < self.history_seq
            || final_seq == u64::MAX
            || self.pending.keys().any(|seq| *seq > final_seq)
            || self
                .snapshot
                .as_ref()
                .is_some_and(|s| s.event_cut > final_seq)
            || self.final_seq.is_some_and(|end| end != final_seq)
        {
            return self.fail(Fault::InvalidHistory);
        }
        self.final_seq = Some(final_seq);
        self.note_cut(final_seq)?;
        self.drain()?;
        self.update_gap();
        self.finish_close()?;
        Ok(Effect::Applied)
    }

    fn finish_close(&mut self) -> Result<(), Fault> {
        if self.final_seq == Some(self.history_seq) {
            if !self.history_held.is_empty() {
                return self.fail(Fault::InvalidHistory);
            }
            if self.backend.release_all().is_err() {
                return self.fail(Fault::Backend);
            }
            self.injected_held.clear();
            self.terminal = true;
            self.probes.clear();
        }
        Ok(())
    }
}

impl<B: Backend> Drop for Receiver<B> {
    fn drop(&mut self) {
        // Best effort only. Process termination requires an independent watchdog.
        if !self.terminal || self.cleanup_failed {
            let _ = self.backend.release_all();
        }
    }
}
