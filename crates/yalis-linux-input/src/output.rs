use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};
use yalis_core::{Backend, Change, Held, Input, MAX_HELD, MAX_RECORDS};

use crate::hid_to_evdev;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DeviceKind {
    Keyboard,
    Mouse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeEvent {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

impl NativeEvent {
    pub const fn new(kind: u16, code: u16, value: i32) -> Self {
        Self { kind, code, value }
    }
    pub const SYN: Self = Self::new(0, 0, 0);
}

/// One native frame per ordered operation, ending in SYN_REPORT. An error can
/// mean a partial write; callers must clear/drop owned devices, never retry a down.
pub trait NativeSink {
    fn emit(&mut self, device: DeviceKind, events: &[NativeEvent]) -> io::Result<()>;
    fn retire(&mut self);
}

#[derive(Clone, Default)]
struct Projection {
    held: Held,
    counts: BTreeMap<(DeviceKind, u16), usize>,
    horizontal_remainder: i64,
    vertical_remainder: i64,
}

fn invalid(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text)
}

fn batch_clock() -> u128 {
    #[cfg(target_os = "linux")]
    {
        let time = rustix::time::clock_gettime(rustix::time::ClockId::Boottime);
        time.tv_sec as u128 * 1000 + time.tv_nsec as u128 / 1_000_000
    }
    #[cfg(not(target_os = "linux"))]
    {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_millis()
    }
}

fn target(input: Input) -> io::Result<(DeviceKind, u16)> {
    let code = hid_to_evdev(input).ok_or_else(|| invalid("Unsupported HID input on Linux"))?;
    Ok((
        if matches!(input, Input::Button(_)) {
            DeviceKind::Mouse
        } else {
            DeviceKind::Keyboard
        },
        code,
    ))
}

impl Projection {
    fn plan(&mut self, operation: &Change) -> io::Result<(DeviceKind, Vec<NativeEvent>)> {
        let mut events = Vec::with_capacity(5);
        let device = match *operation {
            Change::Down { input, press } => {
                if press == 0
                    || press == u64::MAX
                    || self.held.contains_key(&input)
                    || self.held.len() >= MAX_HELD
                {
                    return Err(invalid("Invalid native down lifetime"));
                }
                let (device, code) = target(input)?;
                self.held.insert(input, press);
                let count = self.counts.entry((device, code)).or_default();
                *count += 1;
                if *count == 1 {
                    events.push(NativeEvent::new(1, code, 1));
                }
                device
            }
            Change::Up { input, press } => {
                if self.held.get(&input) != Some(&press) {
                    return Err(invalid("Mismatched native up lifetime"));
                }
                let (device, code) = target(input)?;
                self.held.remove(&input);
                let count = self
                    .counts
                    .get_mut(&(device, code))
                    .expect("held native code");
                *count -= 1;
                if *count == 0 {
                    self.counts.remove(&(device, code));
                    events.push(NativeEvent::new(1, code, 0));
                }
                device
            }
            Change::Motion { x, y } => {
                if x != 0 {
                    events.push(NativeEvent::new(2, 0, x));
                }
                if y != 0 {
                    events.push(NativeEvent::new(2, 1, y));
                }
                DeviceKind::Mouse
            }
            Change::Wheel {
                horizontal,
                vertical,
            } => {
                for (units, remainder, high, low) in [
                    (horizontal, &mut self.horizontal_remainder, 12, 6),
                    (vertical, &mut self.vertical_remainder, 11, 8),
                ] {
                    if units == 0 {
                        continue;
                    }
                    events.push(NativeEvent::new(2, high, units));
                    *remainder += i64::from(units);
                    let detents = *remainder / 120;
                    *remainder %= 120;
                    if detents != 0 {
                        events.push(NativeEvent::new(
                            2,
                            low,
                            i32::try_from(detents).map_err(|_| invalid("Wheel overflow"))?,
                        ));
                    }
                }
                DeviceKind::Mouse
            }
        };
        if !events.is_empty() {
            events.push(NativeEvent::SYN);
        }
        Ok((device, events))
    }
}

/// Isolated uinput devices only. Native repeats are never emitted by this adapter.
pub struct LinuxBackend<S: NativeSink> {
    sink: S,
    state: Projection,
    possibly_held: BTreeSet<(DeviceKind, u16)>,
    failed: bool,
}

impl<S: NativeSink> LinuxBackend<S> {
    pub fn new(sink: S) -> Self {
        Self {
            sink,
            state: Projection::default(),
            possibly_held: BTreeSet::new(),
            failed: false,
        }
    }
    pub fn sink(&self) -> &S {
        &self.sink
    }
    pub fn held(&self) -> &Held {
        &self.state.held
    }
    pub fn is_failed(&self) -> bool {
        self.failed
    }

    fn clear_owned(&mut self) -> io::Result<()> {
        let mut error = None;
        for &(device, code) in &self.possibly_held {
            if let Err(e) = self
                .sink
                .emit(device, &[NativeEvent::new(1, code, 0), NativeEvent::SYN])
            {
                error.get_or_insert(e);
            }
        }
        self.state = Projection::default();
        self.possibly_held.clear();
        if let Some(error) = error {
            self.failed = true;
            self.sink.retire();
            Err(error)
        } else {
            Ok(())
        }
    }
}

impl<S: NativeSink> Backend for LinuxBackend<S> {
    type Error = io::Error;

    fn apply(&mut self, operations: &[Change]) -> io::Result<()> {
        let started = batch_clock();
        if self.failed {
            return Err(invalid("Native device retired after failure"));
        }
        if operations.len() > MAX_RECORDS {
            return Err(invalid("Native batch limit"));
        }
        // Validate the whole batch before the first native side effect.
        let mut next = self.state.clone();
        let plan: Vec<_> = operations
            .iter()
            .map(|operation| next.plan(operation))
            .collect::<io::Result<_>>()?;
        for operation in operations {
            if let Change::Down { input, .. } = *operation {
                self.possibly_held.insert(target(input)?);
            }
        }
        for (device, events) in plan {
            if batch_clock()
                .checked_sub(started)
                .is_none_or(|elapsed| elapsed >= u128::from(yalis_core::CLEANUP_MS))
            {
                self.failed = true;
                let _ = self.clear_owned();
                self.sink.retire();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Native batch exceeded its input-loop budget",
                ));
            }
            if events.is_empty() {
                continue;
            }
            if let Err(error) = self.sink.emit(device, &events) {
                self.failed = true;
                let _ = self.clear_owned();
                self.sink.retire();
                return Err(error);
            }
        }
        self.possibly_held = next.counts.keys().copied().collect();
        self.state = next;
        Ok(())
    }

    fn release_all(&mut self) -> io::Result<()> {
        self.clear_owned()
    }
}

impl<S: NativeSink> Drop for LinuxBackend<S> {
    fn drop(&mut self) {
        let _ = self.clear_owned();
        self.sink.retire();
    }
}

/// The focused desktop needs only the four applied modifier bits for edge rules.
pub fn modifier_mask(held: &yalis_core::Held) -> u8 {
    held.keys().fold(0, |mask, key| match key {
        yalis_core::Input::Key {
            page: 7,
            usage: usage @ 0xe0..=0xe7,
        } => mask | (1 << (usage % 4)),
        _ => mask,
    })
}
