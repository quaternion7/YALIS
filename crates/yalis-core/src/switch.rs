use std::collections::{BTreeMap, BTreeSet};

use crate::{Fault, Input};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureAction {
    Down(Input),
    Up(Input),
    Switch,
    Ignored,
}

/// Aggregates physical devices, removes source repeats, and consumes a hotkey.
/// On Switch, the route owner must release the old destination before routing.
pub struct SwitchCapture {
    hotkey: BTreeSet<Input>,
    devices: BTreeMap<u64, BTreeSet<Input>>,
    counts: BTreeMap<Input, usize>,
    suppressed: BTreeSet<Input>,
    latched: bool,
}

impl SwitchCapture {
    pub fn new(hotkey: impl IntoIterator<Item = Input>) -> Result<Self, Fault> {
        let hotkey: BTreeSet<_> = hotkey.into_iter().collect();
        if hotkey.is_empty()
            || hotkey.len() > 8
            || hotkey
                .iter()
                .any(|k| !k.valid() || !matches!(k, Input::Key { .. }))
        {
            return Err(Fault::Malformed);
        }
        Ok(Self {
            hotkey,
            devices: BTreeMap::new(),
            counts: BTreeMap::new(),
            suppressed: BTreeSet::new(),
            latched: false,
        })
    }

    pub fn idle(&self) -> bool {
        self.counts.is_empty()
    }

    /// Aggregate chord state, including physical holds quarantined at a boundary.
    pub fn switch_latched(&self) -> bool {
        self.latched
    }
    pub fn held(&self, input: Input) -> bool {
        self.counts.contains_key(&input)
    }

    /// The one non-modifier trigger, if the configured chord has one. Modal
    /// selectors release on this key, even when their modifier stays held.
    pub fn switch_primary(&self) -> Option<Input> {
        let mut keys = self.hotkey.iter().copied().filter(|k| {
            !matches!(
                k,
                Input::Key {
                    page: 7,
                    usage: 0xe0..=0xe7
                }
            )
        });
        let first = keys.next()?;
        keys.next().is_none().then_some(first)
    }

    /// Opt-in selector behavior only. Quarantined modifier holds stay suppressed
    /// until release, but another primary press may start the next gesture.
    pub fn rearm_selector(&mut self) {
        if self.switch_primary().is_some_and(|k| !self.held(k)) {
            self.latched = false;
        }
    }

    /// Consume one reserved shortcut key without quarantining modifiers that
    /// still need their ordinary release on a busy destination.
    pub fn suppress(&mut self, input: Input) {
        if self.counts.contains_key(&input) {
            self.suppressed.insert(input);
        }
    }
    pub fn boundary(&mut self) {
        self.suppressed.extend(self.counts.keys().copied());
    }

    pub fn transition(
        &mut self,
        device: u64,
        input: Input,
        down: bool,
    ) -> Result<CaptureAction, Fault> {
        if !input.valid() {
            return Err(Fault::Malformed);
        }
        if down {
            if !self.counts.contains_key(&input) && self.counts.len() >= crate::MAX_HELD {
                return Err(Fault::Overflow);
            }
            if !self.devices.contains_key(&device) && self.devices.len() >= 64 {
                return Err(Fault::Overflow);
            }
            let held = self.devices.entry(device).or_default();
            if held.contains(&input) {
                return Ok(CaptureAction::Ignored);
            }
            if held.len() >= crate::MAX_HELD {
                return Err(Fault::Overflow);
            }
            held.insert(input);
            let count = self.counts.entry(input).or_default();
            *count += 1;
            if *count != 1 {
                return Ok(CaptureAction::Ignored);
            }
            if self.latched && self.hotkey.contains(&input) {
                self.suppressed.insert(input);
                return Ok(CaptureAction::Ignored);
            }
            if !self.latched
                && self.hotkey.iter().all(|k| self.counts.contains_key(k))
                && self
                    .counts
                    .keys()
                    .filter(|k| {
                        matches!(
                            k,
                            Input::Key {
                                page: 7,
                                usage: 0xe0..=0xe7
                            }
                        )
                    })
                    .all(|k| self.hotkey.contains(k))
            {
                self.latched = true;
                self.boundary();
                return Ok(CaptureAction::Switch);
            }
            if self.suppressed.contains(&input) {
                return Ok(CaptureAction::Ignored);
            }
            Ok(CaptureAction::Down(input))
        } else {
            let Some(held) = self.devices.get_mut(&device) else {
                return Ok(CaptureAction::Ignored);
            };
            if !held.remove(&input) {
                return Ok(CaptureAction::Ignored);
            }
            if held.is_empty() {
                self.devices.remove(&device);
            }
            let count = self
                .counts
                .get_mut(&input)
                .expect("physical device owns count");
            *count -= 1;
            if *count != 0 {
                return Ok(CaptureAction::Ignored);
            }
            self.counts.remove(&input);
            if self.hotkey.iter().all(|k| !self.counts.contains_key(k)) {
                self.latched = false;
            }
            if self.suppressed.remove(&input) {
                return Ok(CaptureAction::Ignored);
            }
            Ok(CaptureAction::Up(input))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Host,
    Client,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Local,
    Preparing(u64),
    Remote(u64),
    Closing(u64),
    Recovering(u64),
}

/// Service intent is independent from process startup and desktop UI lifetime.
pub struct Lifecycle {
    pub role: Role,
    pub connect_intent: bool,
    pub running: bool,
    pub route: Route,
    next_epoch: u64,
}

impl Lifecycle {
    pub fn start(role: Role, auto_connect: bool) -> Self {
        Self {
            role,
            connect_intent: auto_connect,
            running: true,
            route: Route::Local,
            next_epoch: 0,
        }
    }

    pub fn connect(&mut self) {
        if self.running {
            self.connect_intent = true;
        }
    }

    pub fn disconnect(&mut self) {
        self.connect_intent = false;
        self.connection_lost();
    }

    pub fn stop(&mut self) {
        self.disconnect();
        self.running = false;
    }

    pub fn connection_lost(&mut self) {
        self.route = match self.route {
            Route::Preparing(e) | Route::Remote(e) | Route::Closing(e) | Route::Recovering(e) => {
                Route::Recovering(e)
            }
            Route::Local => Route::Local,
        };
    }

    /// Only after owned-state cleanup (or proven remote lease + cleanup bound).
    pub fn recovered(&mut self) {
        self.route = Route::Local;
    }

    /// A connection callback can never authorize remote routing.
    pub fn connected(&self) -> bool {
        self.running && self.connect_intent
    }

    pub fn prepare(&mut self) -> Result<u64, Fault> {
        if self.role != Role::Host || !self.connected() || self.route != Route::Local {
            return Err(Fault::NotReady);
        }
        self.next_epoch = self
            .next_epoch
            .checked_add(1)
            .filter(|e| *e < u64::MAX)
            .ok_or(Fault::CounterExhausted)?;
        self.route = Route::Preparing(self.next_epoch);
        Ok(self.next_epoch)
    }

    pub fn commit(&mut self, epoch: u64) -> Result<(), Fault> {
        match self.route {
            Route::Preparing(e) if e == epoch => {
                self.route = Route::Remote(e);
                Ok(())
            }
            Route::Remote(e) if e == epoch => Ok(()),
            _ => Err(Fault::NotReady),
        }
    }

    pub fn close(&mut self, epoch: u64) -> Result<(), Fault> {
        match self.route {
            Route::Remote(e) | Route::Preparing(e) | Route::Closing(e) if e == epoch => {
                self.route = Route::Closing(e);
                Ok(())
            }
            _ => Err(Fault::NotReady),
        }
    }
}
