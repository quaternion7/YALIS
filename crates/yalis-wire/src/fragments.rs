use crate::*;
use std::collections::BTreeMap;
use yalis_core::*;

pub fn fragment(snapshot: &Snapshot, negotiated_max: usize) -> Result<Vec<Frame>, WireError> {
    let mut compact = snapshot.clone();
    let mut payload = encode_snapshot(&compact)?;
    let cap = negotiated_max.min(DATAGRAM_CAP);
    let mut template = Part {
        epoch: snapshot.epoch,
        state_seq: snapshot.state_seq,
        event_cut: snapshot.event_cut,
        source_tick: snapshot.source_tick,
        probe: snapshot.probe,
        index: 0,
        count: 1,
        total: payload.len() as u16,
        payload: vec![0],
    };
    // Reserve the largest possible length-prefix expansion, not just template size.
    let overhead = encode(&Frame::SnapshotPart(template.clone()))?.len() + 2;
    let chunk = cap
        .checked_sub(overhead)
        .filter(|n| *n > 0)
        .ok_or(WireError::Limit)?;
    // A common single-part state should carry the largest suffix that fits,
    // rather than fragment solely to retain optional redundant history.
    let mut state_only = compact.clone();
    state_only.recent.clear();
    if encode_snapshot(&state_only)?.len() <= chunk {
        while payload.len() > chunk && !compact.recent.is_empty() {
            compact.recent.remove(0);
            payload = encode_snapshot(&compact)?;
        }
    }
    template.total = payload.len() as u16;
    let count = payload.len().div_ceil(chunk);
    if count > MAX_PARTS {
        return Err(WireError::Limit);
    }
    payload
        .chunks(chunk)
        .enumerate()
        .map(|(index, bytes)| {
            let part = Part {
                index: index as u8,
                count: count as u8,
                payload: bytes.to_vec(),
                ..template.clone()
            };
            let frame = Frame::SnapshotPart(part);
            if encode(&frame)?.len() > cap {
                return Err(WireError::Limit);
            }
            Ok(frame)
        })
        .collect()
}

struct Assembly {
    header: Part,
    parts: BTreeMap<u8, Vec<u8>>,
    bytes: usize,
    started: u64,
}

/// Partial snapshots can never be observed as state. Storage is bounded both
/// per assembly and globally; expired/older fragments cannot renew authority.
pub struct Assembler {
    epoch: Epoch,
    entries: BTreeMap<u64, Assembly>,
    completed: u64,
}

impl Assembler {
    pub fn new(epoch: Epoch) -> Self {
        Self {
            epoch,
            entries: BTreeMap::new(),
            completed: 0,
        }
    }
    pub fn incomplete_count(&self) -> usize {
        self.entries.len()
    }
    pub fn buffered_bytes(&self) -> usize {
        self.entries.values().map(|a| a.bytes).sum()
    }

    pub fn push(&mut self, part: Part, now: u64) -> Result<Option<Snapshot>, WireError> {
        if part.epoch != self.epoch || part.state_seq <= self.completed {
            return Ok(None);
        }
        if !part.valid() {
            return Err(WireError::Malformed);
        }
        self.entries
            .retain(|_, a| now.saturating_sub(a.started) < LEASE_MS);
        if !self.entries.contains_key(&part.state_seq) {
            if self.entries.len() >= MAX_ASSEMBLIES {
                let oldest = *self.entries.first_key_value().expect("nonempty").0;
                if part.state_seq < oldest {
                    return Ok(None);
                }
                self.entries.remove(&oldest);
            }
            self.entries.insert(
                part.state_seq,
                Assembly {
                    header: part.clone(),
                    parts: BTreeMap::new(),
                    bytes: 0,
                    started: now,
                },
            );
        }
        let assembly = self
            .entries
            .get_mut(&part.state_seq)
            .expect("inserted assembly");
        if !part.same_snapshot(&assembly.header) {
            return Err(WireError::Conflict);
        }
        if let Some(old) = assembly.parts.get(&part.index) {
            if old != &part.payload {
                return Err(WireError::Conflict);
            }
            return Ok(None);
        }
        if assembly.bytes + part.payload.len() > part.total as usize {
            return Err(WireError::Limit);
        }
        assembly.bytes += part.payload.len();
        assembly.parts.insert(part.index, part.payload);
        if assembly.parts.len() != assembly.header.count as usize {
            return Ok(None);
        }
        if assembly.bytes != assembly.header.total as usize {
            return Err(WireError::Malformed);
        }
        let bytes: Vec<_> = assembly.parts.values().flatten().copied().collect();
        let snapshot = decode_snapshot(&assembly.header, &bytes)?;
        self.completed = snapshot.state_seq;
        self.entries.retain(|seq, _| *seq > self.completed);
        Ok(Some(snapshot))
    }
}
