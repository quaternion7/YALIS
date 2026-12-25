use yalis_core::*;

pub const MAX_FRAME: usize = 4096;
// Ordered records, snapshots, probes, and explicit route-phase acknowledgements.
pub const REQUIRED_CAPABILITIES: u64 = 0b1111;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frame {
    Hello { epoch: Epoch, capabilities: u64 },
    Prepare(Epoch),
    Ready(Epoch),
    Commit(Epoch),
    Close { epoch: Epoch, final_seq: u64 },
    Fault { epoch: Epoch, code: u16 },
    Records { epoch: Epoch, records: Vec<Record> },
    SnapshotPart(Part),
    Probe { epoch: Epoch, id: u64 },
    AppliedAck { epoch: Epoch, history_seq: u64 },
}

impl Frame {
    pub fn epoch(&self) -> Epoch {
        match self {
            Self::Hello { epoch, .. }
            | Self::Close { epoch, .. }
            | Self::Fault { epoch, .. }
            | Self::Records { epoch, .. }
            | Self::Probe { epoch, .. }
            | Self::AppliedAck { epoch, .. } => *epoch,
            Self::Prepare(e) | Self::Ready(e) | Self::Commit(e) => *e,
            Self::SnapshotPart(p) => p.epoch,
        }
    }

    pub fn is_control(&self) -> bool {
        matches!(
            self,
            Self::Hello { .. }
                | Self::Prepare(_)
                | Self::Ready(_)
                | Self::Commit(_)
                | Self::Close { .. }
                | Self::Fault { .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub epoch: Epoch,
    pub state_seq: u64,
    pub event_cut: u64,
    pub source_tick: u64,
    pub probe: u64,
    pub index: u8,
    pub count: u8,
    pub total: u16,
    pub payload: Vec<u8>,
}

impl Part {
    pub fn valid(&self) -> bool {
        self.state_seq > 0
            && self.state_seq < u64::MAX
            && self.event_cut < u64::MAX
            && self.count > 0
            && self.count as usize <= MAX_PARTS
            && self.index < self.count
            && self.total > 0
            && self.total as usize <= MAX_SNAPSHOT_BYTES
            && !self.payload.is_empty()
            && self.payload.len() <= self.total as usize
    }
    pub fn same_snapshot(&self, other: &Self) -> bool {
        self.epoch == other.epoch
            && self.state_seq == other.state_seq
            && self.event_cut == other.event_cut
            && self.source_tick == other.source_tick
            && self.probe == other.probe
            && self.count == other.count
            && self.total == other.total
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireError {
    Truncated,
    Version,
    Malformed,
    Limit,
    Conflict,
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for WireError {}

fn put(out: &mut Vec<u8>, mut n: u64) {
    while n >= 128 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

struct Read<'a> {
    bytes: &'a [u8],
    at: usize,
}
impl<'a> Read<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], WireError> {
        let end = self.at.checked_add(len).ok_or(WireError::Limit)?;
        let bytes = self.bytes.get(self.at..end).ok_or(WireError::Truncated)?;
        self.at = end;
        Ok(bytes)
    }
    fn byte(&mut self) -> Result<u8, WireError> {
        Ok(self.take(1)?[0])
    }
    fn uint(&mut self) -> Result<u64, WireError> {
        let mut value = 0;
        for shift in (0..70).step_by(7) {
            let byte = self.byte()?;
            if shift == 63 && byte > 1 {
                return Err(WireError::Malformed);
            }
            value |= u64::from(byte & 127) << shift;
            if byte & 128 == 0 {
                if shift > 0 && byte == 0 {
                    return Err(WireError::Malformed);
                }
                return Ok(value);
            }
        }
        Err(WireError::Malformed)
    }
    fn u16(&mut self) -> Result<u16, WireError> {
        self.uint()?.try_into().map_err(|_| WireError::Malformed)
    }
    fn count(&mut self, cap: usize) -> Result<usize, WireError> {
        let n: usize = self.uint()?.try_into().map_err(|_| WireError::Limit)?;
        if n > cap {
            return Err(WireError::Limit);
        }
        Ok(n)
    }
    fn signed(&mut self) -> Result<i32, WireError> {
        let n: u32 = self.uint()?.try_into().map_err(|_| WireError::Malformed)?;
        Ok(((n >> 1) as i32) ^ -((n & 1) as i32))
    }
    fn done(&self) -> Result<(), WireError> {
        if self.at != self.bytes.len() {
            Err(WireError::Malformed)
        } else {
            Ok(())
        }
    }
}

fn signed(out: &mut Vec<u8>, n: i32) {
    put(out, ((n as u32) << 1 ^ ((n >> 31) as u32)) as u64);
}
fn input(out: &mut Vec<u8>, key: Input) {
    match key {
        Input::Key { page, usage } => {
            out.push(0);
            put(out, page.into());
            put(out, usage.into());
        }
        Input::Button(button) => {
            out.push(1);
            put(out, button.into());
        }
    }
}
fn read_input(r: &mut Read<'_>) -> Result<Input, WireError> {
    let input = match r.byte()? {
        0 => Input::Key {
            page: r.u16()?,
            usage: r.u16()?,
        },
        1 => Input::Button(r.u16()?),
        _ => return Err(WireError::Malformed),
    };
    if !input.valid() {
        return Err(WireError::Malformed);
    }
    Ok(input)
}
fn record(out: &mut Vec<u8>, r: &Record) {
    put(out, r.seq);
    put(out, r.source_tick);
    match r.change {
        Change::Down { input: key, press } => {
            out.push(0);
            input(out, key);
            put(out, press);
        }
        Change::Up { input: key, press } => {
            out.push(1);
            input(out, key);
            put(out, press);
        }
        Change::Motion { x, y } => {
            out.push(2);
            signed(out, x);
            signed(out, y);
        }
        Change::Wheel {
            horizontal,
            vertical,
        } => {
            out.push(3);
            signed(out, horizontal);
            signed(out, vertical);
        }
    }
}
fn read_record(r: &mut Read<'_>) -> Result<Record, WireError> {
    let seq = r.uint()?;
    let source_tick = r.uint()?;
    let change = match r.byte()? {
        0 => Change::Down {
            input: read_input(r)?,
            press: r.uint()?,
        },
        1 => Change::Up {
            input: read_input(r)?,
            press: r.uint()?,
        },
        2 => Change::Motion {
            x: r.signed()?,
            y: r.signed()?,
        },
        3 => Change::Wheel {
            horizontal: r.signed()?,
            vertical: r.signed()?,
        },
        _ => return Err(WireError::Malformed),
    };
    let record = Record {
        seq,
        source_tick,
        change,
    };
    if !record.valid() {
        return Err(WireError::Malformed);
    }
    Ok(record)
}

pub fn encode(frame: &Frame) -> Result<Vec<u8>, WireError> {
    let mut out = Vec::with_capacity(128);
    out.extend_from_slice(b"YLIS");
    out.extend_from_slice(&PROTOCOL_VERSION.to_be_bytes());
    let tag = match frame {
        Frame::Hello { .. } => 0,
        Frame::Prepare(_) => 1,
        Frame::Ready(_) => 2,
        Frame::Commit(_) => 3,
        Frame::Close { .. } => 4,
        Frame::Fault { .. } => 5,
        Frame::Records { .. } => 6,
        Frame::SnapshotPart(_) => 7,
        Frame::Probe { .. } => 8,
        Frame::AppliedAck { .. } => 9,
    };
    out.push(tag);
    out.extend_from_slice(&frame.epoch().session);
    put(&mut out, frame.epoch().route);
    match frame {
        Frame::Hello { capabilities, .. } => put(&mut out, *capabilities),
        Frame::Close { final_seq, .. } => put(&mut out, *final_seq),
        Frame::Fault { code, .. } => put(&mut out, (*code).into()),
        Frame::Records { records, .. } => {
            if records.len() > MAX_RECENT || records.iter().any(|r| !r.valid()) {
                return Err(WireError::Limit);
            }
            put(&mut out, records.len() as u64);
            for r in records {
                record(&mut out, r);
            }
        }
        Frame::SnapshotPart(part) => {
            if !part.valid() {
                return Err(WireError::Malformed);
            }
            for n in [part.state_seq, part.event_cut, part.source_tick, part.probe] {
                put(&mut out, n);
            }
            out.push(part.index);
            out.push(part.count);
            put(&mut out, part.total.into());
            put(&mut out, part.payload.len() as u64);
            out.extend_from_slice(&part.payload);
        }
        Frame::Probe { id, .. } => put(&mut out, *id),
        Frame::AppliedAck { history_seq, .. } => put(&mut out, *history_seq),
        _ => {}
    }
    if out.len() > MAX_FRAME {
        return Err(WireError::Limit);
    }
    Ok(out)
}

pub fn decode(bytes: &[u8]) -> Result<Frame, WireError> {
    if bytes.len() > MAX_FRAME {
        return Err(WireError::Limit);
    }
    let mut r = Read { bytes, at: 0 };
    if r.take(4)? != b"YLIS" {
        return Err(WireError::Malformed);
    }
    if r.take(2)? != PROTOCOL_VERSION.to_be_bytes() {
        return Err(WireError::Version);
    }
    let tag = r.byte()?;
    let epoch = Epoch {
        session: r.take(16)?.try_into().expect("sixteen bytes"),
        route: r.uint()?,
    };
    let frame = match tag {
        0 => Frame::Hello {
            epoch,
            capabilities: r.uint()?,
        },
        1 => Frame::Prepare(epoch),
        2 => Frame::Ready(epoch),
        3 => Frame::Commit(epoch),
        4 => Frame::Close {
            epoch,
            final_seq: r.uint()?,
        },
        5 => Frame::Fault {
            epoch,
            code: r.u16()?,
        },
        6 => {
            let count = r.count(MAX_RECENT)?;
            let mut records = Vec::with_capacity(count);
            for _ in 0..count {
                records.push(read_record(&mut r)?);
            }
            Frame::Records { epoch, records }
        }
        7 => {
            let state_seq = r.uint()?;
            let event_cut = r.uint()?;
            let source_tick = r.uint()?;
            let probe = r.uint()?;
            let index = r.byte()?;
            let count = r.byte()?;
            let total = r.u16()?;
            let len = r.count(MAX_SNAPSHOT_BYTES)?;
            let part = Part {
                epoch,
                state_seq,
                event_cut,
                source_tick,
                probe,
                index,
                count,
                total,
                payload: r.take(len)?.to_vec(),
            };
            if !part.valid() {
                return Err(WireError::Malformed);
            }
            Frame::SnapshotPart(part)
        }
        8 => Frame::Probe {
            epoch,
            id: r.uint()?,
        },
        9 => Frame::AppliedAck {
            epoch,
            history_seq: r.uint()?,
        },
        _ => return Err(WireError::Malformed),
    };
    r.done()?;
    Ok(frame)
}

pub fn encode_snapshot(snapshot: &Snapshot) -> Result<Vec<u8>, WireError> {
    if !snapshot.valid() {
        return Err(WireError::Malformed);
    }
    let mut out = vec![0; 32];
    let mut extensions = Vec::new();
    for (&key, &press) in &snapshot.held {
        if let Input::Key {
            page: 7,
            usage: 1..=255,
        } = key
        {
            if let Input::Key { usage, .. } = key {
                out[usage as usize / 8] |= 1 << (usage % 8);
                put(&mut out, press);
            }
        } else {
            extensions.push((key, press));
        }
    }
    put(&mut out, extensions.len() as u64);
    for (key, press) in extensions {
        input(&mut out, key);
        put(&mut out, press);
    }
    put(&mut out, snapshot.recent.len() as u64);
    for r in &snapshot.recent {
        record(&mut out, r);
    }
    if out.len() > MAX_SNAPSHOT_BYTES {
        return Err(WireError::Limit);
    }
    Ok(out)
}

pub fn decode_snapshot(part: &Part, bytes: &[u8]) -> Result<Snapshot, WireError> {
    if bytes.len() > MAX_SNAPSHOT_BYTES {
        return Err(WireError::Limit);
    }
    let mut r = Read { bytes, at: 0 };
    let bitmap = r.take(32)?;
    if bitmap[0] & 1 != 0 {
        return Err(WireError::Malformed);
    }
    let mut held = Held::new();
    for usage in 1..=255 {
        if bitmap[usage / 8] & (1 << (usage % 8)) != 0 {
            held.insert(Input::key(usage as u16), r.uint()?);
        }
    }
    let count = r.count(MAX_HELD.saturating_sub(held.len()))?;
    let mut previous = None;
    for _ in 0..count {
        let key = read_input(&mut r)?;
        if matches!(
            key,
            Input::Key {
                page: 7,
                usage: 1..=255
            }
        ) || previous.is_some_and(|prev| key <= prev)
        {
            return Err(WireError::Malformed);
        }
        previous = Some(key);
        held.insert(key, r.uint()?);
    }
    let count = r.count(MAX_RECENT)?;
    let mut recent = Vec::with_capacity(count);
    for _ in 0..count {
        recent.push(read_record(&mut r)?);
    }
    r.done()?;
    let snapshot = Snapshot {
        epoch: part.epoch,
        state_seq: part.state_seq,
        event_cut: part.event_cut,
        source_tick: part.source_tick,
        probe: part.probe,
        held,
        recent,
    };
    if !snapshot.valid() {
        return Err(WireError::Malformed);
    }
    Ok(snapshot)
}
