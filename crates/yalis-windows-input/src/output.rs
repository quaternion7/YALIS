use crate::{
    Clock, KeyCode, MonotonicClock, RepeatTiming, hid_to_windows, is_modifier, is_repeatable,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};
use yalis_core::{Backend, Change, Held, Input, MAX_HELD, MAX_RECORDS};

/// Ordinary Windows scheduling is not the post-expiry cleanup budget. Native
/// writes tolerate scheduling stalls, below the independent process-owner lease.
pub const NATIVE_IO_BUDGET_MS: u64 = yalis_core::IPC_IO_MS;

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum Control {
    Key(KeyCode),
    Button(u16),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NativeEvent {
    Key {
        code: KeyCode,
        down: bool,
    },
    Button {
        button: u16,
        down: bool,
    },
    Motion {
        x: i32,
        y: i32,
    },
    /// Source-local pointer pixels have already passed Windows acceleration.
    /// Reinjection must position the cursor without accelerating them again.
    MotionPixels {
        x: i32,
        y: i32,
    },
    Wheel {
        horizontal: i32,
        vertical: i32,
    },
    /// Requires an authenticated service broker; never fake three SendInput keys.
    SecureAttention,
}

impl Control {
    pub fn event(self, down: bool) -> NativeEvent {
        match self {
            Self::Key(code) => NativeEvent::Key { code, down },
            Self::Button(button) => NativeEvent::Button { button, down },
        }
    }
}

/// Failure may follow partial insertion. Never retry an input batch. An external
/// supervisor must eventually journal intent before native writes and reconcile
/// it on worker death; this trait and Drop alone cannot provide that guarantee.
pub trait NativeSink {
    fn emit(&mut self, events: &[NativeEvent]) -> io::Result<()>;
    fn poll(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn invalid(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text)
}

fn control(input: Input) -> io::Result<Control> {
    match input {
        Input::Button(button @ 1..=5) => Ok(Control::Button(button)),
        _ => hid_to_windows(input)
            .map(Control::Key)
            .ok_or_else(|| invalid("Unsupported HID input on Windows")),
    }
}

#[derive(Clone)]
struct Repeating {
    input: Input,
    press: u64,
    code: KeyCode,
    next_us: u64,
    interval_us: u64,
}

#[derive(Clone, Default)]
struct Projection {
    held: Held,
    delivered: BTreeMap<Input, Control>,
    counts: BTreeMap<Control, usize>,
    repeat: Option<Repeating>,
}

impl Projection {
    fn plan(
        &mut self,
        operation: &Change,
        now: u64,
        timing: RepeatTiming,
    ) -> io::Result<Vec<NativeEvent>> {
        let mut events = Vec::new();
        match *operation {
            Change::Down { input, press } => {
                if press == 0
                    || press == u64::MAX
                    || self.held.contains_key(&input)
                    || self.held.len() >= MAX_HELD
                {
                    return Err(invalid("Invalid Windows down lifetime"));
                }
                let target = control(input)?;
                self.held.insert(input, press);
                let has = |a, b| {
                    self.held.contains_key(&Input::key(a)) || self.held.contains_key(&Input::key(b))
                };
                if input == Input::key(0x4c) && has(0xe0, 0xe4) && has(0xe2, 0xe6) {
                    self.repeat = None;
                    events.push(NativeEvent::SecureAttention);
                    return Ok(events);
                }
                self.delivered.insert(input, target);
                let count = self.counts.entry(target).or_default();
                *count += 1;
                if *count == 1 {
                    events.push(target.event(true));
                }
                if !is_modifier(input) && matches!(input, Input::Key { .. }) {
                    self.repeat = if is_repeatable(input) {
                        let Control::Key(code) = target else {
                            unreachable!()
                        };
                        Some(Repeating {
                            input,
                            press,
                            code,
                            next_us: now.saturating_add(timing.delay_us()),
                            interval_us: timing.interval_us(),
                        })
                    } else {
                        None
                    };
                }
            }
            Change::Up { input, press } => {
                if self.held.get(&input) != Some(&press) {
                    return Err(invalid("Mismatched Windows up lifetime"));
                }
                self.held.remove(&input);
                if self
                    .repeat
                    .as_ref()
                    .is_some_and(|r| r.input == input && r.press == press)
                {
                    self.repeat = None;
                }
                if let Some(target) = self.delivered.remove(&input) {
                    let count = self.counts.get_mut(&target).expect("delivered control");
                    *count -= 1;
                    if *count == 0 {
                        self.counts.remove(&target);
                        events.push(target.event(false));
                    }
                }
            }
            Change::Motion { x, y } => events.push(NativeEvent::Motion { x, y }),
            Change::Wheel {
                horizontal,
                vertical,
            } => events.push(NativeEvent::Wheel {
                horizontal,
                vertical,
            }),
        }
        Ok(events)
    }
}

pub struct WindowsBackend<S: NativeSink, C: Clock = MonotonicClock> {
    sink: S,
    clock: C,
    timing: RepeatTiming,
    last_us: u64,
    state: Projection,
    possibly_held: BTreeSet<Control>,
    failed: bool,
    failure_reason: Option<String>,
    source_pointer_pixels: bool,
}

impl<S: NativeSink, C: Clock> WindowsBackend<S, C> {
    pub fn new(sink: S, clock: C, timing: RepeatTiming) -> Self {
        Self {
            sink,
            clock,
            timing,
            last_us: 0,
            state: Projection::default(),
            possibly_held: BTreeSet::new(),
            failed: false,
            failure_reason: None,
            source_pointer_pixels: false,
        }
    }
    pub fn source_pointer_pixels(mut self) -> Self {
        self.source_pointer_pixels = true;
        self
    }
    pub fn sink(&self) -> &S {
        &self.sink
    }
    /// Only the owning native loop may retire its sink during explicit cleanup.
    pub fn sink_mut(&mut self) -> &mut S {
        &mut self.sink
    }
    pub fn held(&self) -> &Held {
        &self.state.held
    }
    pub fn is_failed(&self) -> bool {
        self.failed
    }
    pub fn failure_reason(&self) -> Option<&str> {
        self.failure_reason.as_deref()
    }
    /// The service's future write-ahead ownership journal must cover this set.
    pub fn possibly_held(&self) -> &BTreeSet<Control> {
        &self.possibly_held
    }
    /// A settings refresh affects new presses; existing holds retain their timing.
    pub fn set_timing(&mut self, timing: RepeatTiming) {
        self.timing = timing;
    }

    fn clear_owned(&mut self) -> io::Result<()> {
        self.state = Projection::default(); // Cancel repeat before any cleanup call.
        let releases: Vec<_> = self.possibly_held.iter().map(|c| c.event(false)).collect();
        if !releases.is_empty() {
            self.sink.emit(&releases)?;
        }
        self.possibly_held.clear();
        Ok(())
    }
    fn fail(&mut self, error: io::Error) -> io::Error {
        self.failure_reason.get_or_insert_with(|| error.to_string());
        self.failed = true;
        let _ = self.clear_owned(); // Retain uncertain ownership if release fails.
        error
    }
    fn now(&mut self) -> io::Result<u64> {
        if self.failed {
            return Err(invalid("Windows backend retired after failure"));
        }
        let now = self.clock.now_us();
        if now < self.last_us {
            return Err(self.fail(invalid("Windows backend clock regressed")));
        }
        self.last_us = now;
        Ok(now)
    }
}

impl<S: NativeSink, C: Clock> Backend for WindowsBackend<S, C> {
    type Error = io::Error;
    fn apply(&mut self, operations: &[Change]) -> io::Result<()> {
        let now = self.now()?;
        if operations.len() > MAX_RECORDS {
            return Err(invalid("Windows batch limit"));
        }
        let mut next = self.state.clone();
        let mut events = Vec::new();
        let mut intent = self.possibly_held.clone();
        // Validate all history before the first native side effect, including
        // short-lived keys in a batch that might fail after their down.
        for operation in operations {
            let planned = next.plan(operation, now, self.timing)?;
            for event in &planned {
                match *event {
                    NativeEvent::Key { code, down: true } => {
                        intent.insert(Control::Key(code));
                    }
                    NativeEvent::Button { button, down: true } => {
                        intent.insert(Control::Button(button));
                    }
                    _ => {}
                }
            }
            events.extend(planned.into_iter().map(|event| match event {
                NativeEvent::Motion { x, y } if self.source_pointer_pixels => {
                    NativeEvent::MotionPixels { x, y }
                }
                event => event,
            }));
        }
        self.possibly_held = intent;
        if !events.is_empty()
            && let Err(error) = self.sink.emit(&events)
        {
            return Err(self.fail(error));
        }
        let finished = self.clock.now_us();
        if finished
            .checked_sub(now)
            .is_none_or(|elapsed| elapsed >= NATIVE_IO_BUDGET_MS * 1000)
        {
            return Err(self.fail(io::Error::new(
                io::ErrorKind::TimedOut,
                "Windows batch exceeded input-loop budget",
            )));
        }
        self.possibly_held = next.counts.keys().copied().collect();
        self.state = next;
        Ok(())
    }
    fn release_all(&mut self) -> io::Result<()> {
        if let Err(error) = self.clear_owned() {
            self.failure_reason.get_or_insert_with(|| error.to_string());
            self.failed = true;
            return Err(error);
        }
        Ok(())
    }
    fn poll(&mut self) -> io::Result<()> {
        let now = self.now()?;
        if let Err(error) = self.sink.poll() {
            return Err(self.fail(error));
        }
        let Some(repeat) = &mut self.state.repeat else {
            return Ok(());
        };
        if now < repeat.next_us {
            return Ok(());
        }
        // One tick per wake, with a new deadline. Never replay missed periods.
        repeat.next_us = now.saturating_add(repeat.interval_us);
        let event = NativeEvent::Key {
            code: repeat.code,
            down: true,
        };
        if let Err(error) = self.sink.emit(&[event]) {
            return Err(self.fail(error));
        }
        let finished = self.clock.now_us();
        if finished
            .checked_sub(now)
            .is_none_or(|elapsed| elapsed >= NATIVE_IO_BUDGET_MS * 1000)
        {
            return Err(self.fail(io::Error::new(
                io::ErrorKind::TimedOut,
                "Windows repeat write exceeded input-loop budget",
            )));
        }
        Ok(())
    }
}

impl<S: NativeSink, C: Clock> Drop for WindowsBackend<S, C> {
    fn drop(&mut self) {
        let _ = self.clear_owned();
    }
}
