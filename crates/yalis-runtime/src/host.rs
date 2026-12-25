use crate::{SelectorAction, SelectorGesture, SelectorIntent};
use std::collections::VecDeque;
use yalis_core::{
    Backend, CLEANUP_MS, CaptureAction, Change, Epoch, Fault, HEARTBEAT_MS, Held, Input, LEASE_MS,
    MAX_RECORDS, Sender, Snapshot, SwitchCapture,
};
use yalis_wire::{Frame, interaction::PasteShortcut};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhysicalInput {
    Down(Input),
    Up(Input),
    Motion { x: i32, y: i32 },
    Wheel { horizontal: i32, vertical: i32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostPhase {
    Local,
    Preparing,
    Committing,
    Remote,
    Closing,
    Recovering,
}

/// Effects are handed to independently bounded control, input and datagram
/// writers. This actor never blocks a native capture callback on the network.
#[derive(Default, Debug)]
pub struct HostEffects {
    pub control: Vec<Frame>,
    pub input: Vec<Frame>,
    pub snapshots: Vec<Snapshot>,
    pub fault: Option<Fault>,
    pub needs_capture_barrier: bool,
}

/// Source state lives in the native input worker. Probe reception alone cannot
/// sample cached held state: complete_capture_cycle requires a healthy raw drain.
pub struct HostWorker<B: Backend> {
    backend: B,
    capture: SwitchCapture,
    phase: HostPhase,
    session: Option<[u8; 16]>,
    next_route: u64,
    epoch: Option<Epoch>,
    sender: Option<Sender>,
    local_held: Held,
    local_press: u64,
    pending: VecDeque<PhysicalInput>,
    deadline: u64,
    now: u64,
    last_probe_request: u64,
    last_probe_at: u64,
    sampled_probe: u64,
    pending_probe: Option<u64>,
    next_heartbeat: u64,
    state_dirty: bool,
    final_seq: Option<u64>,
    usable: bool,
    remote_intent: bool,
    coordinated: bool,
    capture_held: bool,
    activation: u64,
    cancelled_capture: usize,
    selector: Option<SelectorGesture>,
    selector_actions: VecDeque<SelectorIntent>,
    selector_motion: bool,
    selector_origin: Option<(HostPhase, Option<Epoch>)>,
    selector_gesture: u64,
    paste_shortcut: Option<PasteShortcut>,
    edge_shortcut: Option<PasteShortcut>,
}

impl<B: Backend> HostWorker<B> {
    pub fn new(mut backend: B, binding: impl IntoIterator<Item = Input>) -> Result<Self, Fault> {
        backend.release_all().map_err(|_| Fault::Backend)?;
        Ok(Self {
            backend,
            capture: SwitchCapture::new(binding)?,
            phase: HostPhase::Local,
            session: None,
            next_route: 0,
            epoch: None,
            sender: None,
            local_held: Held::new(),
            local_press: 0,
            pending: VecDeque::new(),
            deadline: 0,
            now: 0,
            last_probe_request: 0,
            last_probe_at: 0,
            sampled_probe: 0,
            pending_probe: None,
            next_heartbeat: 0,
            state_dirty: false,
            final_seq: None,
            usable: true,
            remote_intent: false,
            coordinated: false,
            capture_held: false,
            activation: 0,
            cancelled_capture: 0,
            selector: None,
            selector_actions: VecDeque::new(),
            selector_motion: false,
            selector_origin: None,
            selector_gesture: 0,
            paste_shortcut: None,
            edge_shortcut: None,
        })
    }
    pub fn phase(&self) -> HostPhase {
        self.phase
    }
    pub fn backend(&self) -> &B {
        &self.backend
    }
    /// Configuration updates from the owning native loop, outside callbacks.
    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }
    pub fn epoch(&self) -> Option<Epoch> {
        self.epoch
    }
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }
    pub fn usable(&self) -> bool {
        self.usable
    }
    pub fn new_coordinated(
        backend: B,
        binding: impl IntoIterator<Item = Input>,
    ) -> Result<Self, Fault> {
        let mut worker = Self::new(backend, binding)?;
        worker.coordinated = true;
        Ok(worker)
    }
    /// Opt in only when the service has the matching interaction adapter. Old
    /// native/model adapters keep their existing cycle behavior until rollout.
    pub fn enable_selector(&mut self) -> Result<(), Fault> {
        if !self.coordinated
            || self.capture_held
            || !self.capture.idle()
            || self.phase != HostPhase::Local
        {
            return Err(Fault::NotReady);
        }
        self.selector = Some(SelectorGesture::default());
        Ok(())
    }
    pub fn configure_paste_shortcut(&mut self, shortcut: Option<PasteShortcut>) -> bool {
        if shortcut.is_some_and(|s| s.validate().is_err()) {
            return false;
        }
        self.paste_shortcut = shortcut;
        true
    }
    pub fn configure_edge_shortcut(&mut self, shortcut: Option<PasteShortcut>) -> bool {
        if shortcut.is_some_and(|s| s.validate().is_err()) {
            return false;
        }
        self.edge_shortcut = shortcut;
        true
    }
    fn is_paste_shortcut(&self, input: Input) -> bool {
        self.matches_shortcut(input, self.paste_shortcut)
    }
    fn matches_shortcut(&self, input: Input, binding: Option<PasteShortcut>) -> bool {
        let Some(binding) = binding else {
            return false;
        };
        let modifiers = (0u16..4).fold(0u8, |mask, bit| {
            mask | if self.capture.held(Input::key(0xe0 + bit))
                || self.capture.held(Input::key(0xe4 + bit))
            {
                1 << bit
            } else {
                0
            }
        });
        input == Input::key(binding.key) && modifiers == binding.modifiers
    }
    pub fn selector_enabled(&self) -> bool {
        self.selector.is_some()
    }
    pub fn take_selector_actions(&mut self) -> Vec<(u64, SelectorAction)> {
        self.selector_actions
            .drain(..)
            .map(|i| (i.activation, i.action))
            .collect()
    }
    pub fn take_selector_intents(&mut self) -> Vec<SelectorIntent> {
        self.selector_actions.drain(..).collect()
    }
    pub fn selector_gesture(&self) -> u64 {
        self.selector_gesture
    }
    pub fn selector_ready(&mut self, activation: u64) -> bool {
        if activation != self.activation
            || !self.selector.as_ref().is_some_and(|s| s.open())
            || self.selector_origin != Some((self.phase, self.epoch))
        {
            return false;
        }
        self.selector_motion = true;
        true
    }
    pub fn selector_retry(&mut self, activation: u64, now: u64) -> bool {
        activation == self.activation && self.selector.as_mut().is_some_and(|s| s.retry(now))
    }
    fn selector_action(&mut self, action: SelectorAction) -> Result<(), Fault> {
        if action == SelectorAction::Open {
            self.cancelled_capture = self.cancelled_capture.saturating_add(self.pending.len());
            self.pending.clear();
            self.capture.boundary();
        }
        if self.selector_actions.len() >= 64 {
            return Err(Fault::Overflow);
        }
        self.selector_actions.push_back(SelectorIntent {
            activation: self.activation,
            gesture: self.selector_gesture,
            action,
        });
        Ok(())
    }
    fn finish_selector(&mut self) {
        if let Some(selector) = &mut self.selector {
            selector.finish();
        }
        self.selector_motion = false;
        self.selector_origin = None;
    }
    pub fn coordinated(&self) -> bool {
        self.coordinated
    }
    pub fn capture_held(&self) -> bool {
        self.capture_held
    }
    pub fn switch_activation(&self) -> u64 {
        self.activation
    }
    pub fn take_cancelled_capture(&mut self) -> usize {
        std::mem::take(&mut self.cancelled_capture)
    }
    pub fn current_session(&self) -> Option<[u8; 16]> {
        self.session
    }

    /// Run after draining physical input and received frames. Native helper
    /// supervision stays alive during route preparation/recovery as well.
    pub fn poll_backend(&mut self, now: u64) -> HostEffects {
        let mut effects = self.tick(now);
        if self.usable && self.backend.poll().is_err() {
            self.fail(Fault::Backend, now, &mut effects);
        }
        effects
    }

    /// Called only after authenticated transport setup; reconnect is Local.
    pub fn attach(&mut self, session: [u8; 16]) -> Result<(), Fault> {
        if !self.usable || self.phase != HostPhase::Local || self.session.is_some() {
            return Err(Fault::NotReady);
        }
        self.session = Some(session);
        if !self.coordinated {
            self.next_route = 0;
        }
        Ok(())
    }

    fn fail(&mut self, fault: Fault, now: u64, effects: &mut HostEffects) {
        self.remote_intent &= crate::recoverable_route_fault(fault);
        let preserve_local_queue = matches!(self.phase, HostPhase::Closing | HostPhase::Recovering)
            && fault == Fault::Disconnected;
        effects.fault = Some(fault);
        if let Some(epoch) = self.epoch {
            effects.control.push(Frame::Fault {
                epoch,
                code: crate::fault_code(fault),
            });
        }
        if self.backend.release_all().is_err()
            || matches!(
                fault,
                Fault::Backend | Fault::CaptureLost | Fault::ClockRegressed
            )
        {
            self.usable = false;
        }
        self.local_held.clear();
        if !preserve_local_queue {
            self.pending.clear();
            self.capture.boundary();
        }
        self.sender = None;
        self.pending_probe = None;
        self.state_dirty = false;
        if self.phase != HostPhase::Local {
            if !matches!(self.phase, HostPhase::Closing | HostPhase::Recovering) {
                self.deadline = now.saturating_add(LEASE_MS + CLEANUP_MS);
            }
            self.phase = HostPhase::Recovering;
        }
    }

    pub fn disconnected(&mut self, now: u64) -> HostEffects {
        // Actual connection loss resets intent. Automatic Remote recovery is
        // confined to the same authenticated connection, with a new epoch.
        self.remote_intent = false;
        let mut effects = self.tick(now);
        self.session = None;
        if self.phase != HostPhase::Local {
            self.fail(Fault::Disconnected, now, &mut effects);
        }
        effects
    }

    pub fn capture_lost(&mut self, now: u64) -> HostEffects {
        let mut effects = self.tick(now);
        self.fail(Fault::CaptureLost, now, &mut effects);
        effects
    }

    pub fn tick(&mut self, now: u64) -> HostEffects {
        let mut effects = HostEffects::default();
        if now < self.now {
            self.fail(Fault::ClockRegressed, now, &mut effects);
            return effects;
        }
        self.now = now;
        if self.usable
            && let Some(action) = self.selector.as_mut().and_then(|s| s.tick(now))
            && let Err(fault) = self.selector_action(action)
        {
            self.fail(fault, now, &mut effects);
        }
        if matches!(self.phase, HostPhase::Preparing | HostPhase::Committing)
            && now >= self.deadline
        {
            self.fail(Fault::NotReady, now, &mut effects);
        } else if self.phase == HostPhase::Remote
            && now.saturating_sub(self.last_probe_at)
                >= if self.sender.as_ref().is_some_and(|s| s.held().is_empty()) {
                    yalis_core::IDLE_ROUTE_MS
                } else {
                    LEASE_MS
                }
        {
            self.fail(Fault::Disconnected, now, &mut effects);
        } else if self.phase == HostPhase::Remote
            && self
                .sender
                .as_ref()
                .and_then(|s| s.journal().front())
                .is_some_and(|record| {
                    now.saturating_sub(record.source_tick) >= yalis_core::PENDING_MS
                })
        {
            self.fail(Fault::PendingExpired, now, &mut effects);
        } else if matches!(self.phase, HostPhase::Closing | HostPhase::Recovering)
            && now >= self.deadline
        {
            self.finish_local(now, &mut effects);
        }
        if self
            .selector_origin
            .is_some_and(|origin| origin != (self.phase, self.epoch))
        {
            self.selector_motion = false;
            if let Some(action) = self.selector.as_mut().and_then(|s| s.cancel())
                && let Err(fault) = self.selector_action(action)
            {
                self.fail(fault, now, &mut effects);
            }
        }
        effects
    }

    fn finish_local(&mut self, now: u64, effects: &mut HostEffects) {
        self.phase = HostPhase::Local;
        self.epoch = None;
        self.sender = None;
        self.final_seq = None;
        self.pending_probe = None;
        if !self.usable {
            self.pending.clear();
            return;
        }
        // A-to-B must never flush through Local between attachments.
        if self.coordinated && self.capture_held {
            return;
        }
        if self.remote_intent && self.session.is_some() {
            // No replay from the failed epoch or recovery interval. Physical
            // holds remain quarantined until release; Prepare/Commit gates
            // input to the fresh epoch before anything is injected remotely.
            self.pending.clear();
            self.capture.boundary();
            if let Err(fault) = self.switch(now, effects) {
                self.fail(fault, now, effects);
            }
            return;
        }
        while let Some(input) = self.pending.pop_front() {
            if let Err(fault) = self.local(input) {
                self.fail(fault, now, effects);
                break;
            }
        }
    }

    fn local(&mut self, input: PhysicalInput) -> Result<(), Fault> {
        let change = match input {
            PhysicalInput::Down(input) => {
                self.local_press = self
                    .local_press
                    .checked_add(1)
                    .filter(|p| *p < u64::MAX)
                    .ok_or(Fault::CounterExhausted)?;
                if self.local_held.insert(input, self.local_press).is_some() {
                    return Err(Fault::InvalidHistory);
                }
                Change::Down {
                    input,
                    press: self.local_press,
                }
            }
            PhysicalInput::Up(input) => {
                let Some(press) = self.local_held.remove(&input) else {
                    return Ok(());
                };
                Change::Up { input, press }
            }
            PhysicalInput::Motion { x, y } => Change::Motion { x, y },
            PhysicalInput::Wheel {
                horizontal,
                vertical,
            } => Change::Wheel {
                horizontal,
                vertical,
            },
        };
        self.backend.apply(&[change]).map_err(|_| Fault::Backend)
    }

    fn remote(
        &mut self,
        input: PhysicalInput,
        now: u64,
        effects: &mut HostEffects,
    ) -> Result<(), Fault> {
        let sender = self.sender.as_mut().ok_or(Fault::NotReady)?;
        let record = match input {
            PhysicalInput::Down(input) => sender.down(input, now)?,
            PhysicalInput::Up(input) => sender.up(input, now)?,
            PhysicalInput::Motion { x, y } => Some(sender.motion(x, y, now)?),
            PhysicalInput::Wheel {
                horizontal,
                vertical,
            } => Some(sender.wheel(horizontal, vertical, now)?),
        };
        if let Some(record) = record {
            let held_state_changed =
                matches!(record.change, Change::Down { .. } | Change::Up { .. });
            let append = effects.input.last_mut().and_then(|frame| match frame {
                Frame::Records { records, .. } if records.len() < yalis_core::MAX_RECENT => {
                    Some(records)
                }
                _ => None,
            });
            if let Some(records) = append {
                records.push(record);
            } else {
                effects.input.push(Frame::Records {
                    epoch: self.epoch.expect("remote epoch"),
                    records: vec![record],
                });
            }
            // Motion/wheel history already has its ordered lane and periodic
            // snapshot tail. Only held-state transitions need an urgent full
            // snapshot; pointer report rate must not become snapshot rate.
            self.state_dirty |= held_state_changed;
        }
        Ok(())
    }

    fn route(
        &mut self,
        input: PhysicalInput,
        now: u64,
        effects: &mut HostEffects,
    ) -> Result<(), Fault> {
        if self.coordinated && self.capture_held {
            if self.pending.len() >= MAX_RECORDS {
                return Err(Fault::Overflow);
            }
            self.pending.push_back(input);
            return Ok(());
        }
        match self.phase {
            HostPhase::Local => self.local(input),
            HostPhase::Remote => self.remote(input, now, effects),
            _ => {
                if self.pending.len() >= MAX_RECORDS {
                    return Err(Fault::Overflow);
                }
                self.pending.push_back(input);
                Ok(())
            }
        }
    }

    pub fn physical(&mut self, device: u64, input: PhysicalInput, now: u64) -> HostEffects {
        let mut effects = self.tick(now);
        if !self.usable {
            return effects;
        }
        let primary = self.capture.switch_primary();
        let primary_press = matches!(input, PhysicalInput::Down(key)
            if Some(key) == primary && !self.capture.held(key));
        let action = match input {
            PhysicalInput::Down(input) => self.capture.transition(device, input, true),
            PhysicalInput::Up(input) => self.capture.transition(device, input, false),
            _ => Ok(CaptureAction::Ignored),
        };
        if self.selector.is_some()
            && !self.selector.as_ref().is_some_and(|s| s.modal())
            && let Ok(CaptureAction::Down(key)) = action
            && self.matches_shortcut(key, self.edge_shortcut)
        {
            self.capture.suppress(key);
            if matches!(self.phase, HostPhase::Local | HostPhase::Remote) && !self.capture_held {
                if let Some(next) = self.selector_gesture.checked_add(1) {
                    self.selector_gesture = next;
                    if let Err(fault) = self.selector_action(SelectorAction::ToggleEdges) {
                        self.fail(fault, now, &mut effects);
                    }
                } else {
                    self.fail(Fault::CounterExhausted, now, &mut effects);
                }
            }
            return effects;
        }
        if self.selector.is_some()
            && !self.selector.as_ref().is_some_and(|s| s.modal())
            && let Ok(CaptureAction::Down(key)) = action
            && self.is_paste_shortcut(key)
        {
            self.capture.suppress(key);
            if matches!(self.phase, HostPhase::Local | HostPhase::Remote) && !self.capture_held {
                let (modal, gesture) = self.coordinated_modal(now);
                effects.control.extend(modal.control);
                effects.input.extend(modal.input);
                effects.snapshots.extend(modal.snapshots);
                effects.needs_capture_barrier |= modal.needs_capture_barrier;
                effects.fault = effects.fault.or(modal.fault);
                if gesture.is_some()
                    && let Err(fault) = self.selector_action(SelectorAction::Paste)
                {
                    self.fail(fault, now, &mut effects);
                }
            }
            return effects;
        }
        if self.selector.is_some() {
            self.capture.rearm_selector();
            let switched = matches!(action, Ok(CaptureAction::Switch));
            let modal_trigger = primary_press && self.selector.as_ref().is_some_and(|s| s.open());
            let trigger_held =
                primary.map_or_else(|| self.capture.switch_latched(), |k| self.capture.held(k));
            let intent = if switched || modal_trigger {
                self.selector.as_mut().unwrap().trigger(true, now)
            } else if !trigger_held {
                self.selector.as_mut().unwrap().trigger(false, now)
            } else {
                None
            };
            let mut result = Ok(());
            if switched && self.selector.as_ref().is_some_and(|s| s.pending()) {
                // Reserve the source generation on Down, before a delayed old
                // coordinator command could clear this new physical gesture.
                result = self
                    .activation
                    .checked_add(1)
                    .filter(|n| *n < u64::MAX)
                    .ok_or(Fault::CounterExhausted)
                    .and_then(|next| {
                        self.activation = next;
                        self.selector_gesture = self
                            .selector_gesture
                            .checked_add(1)
                            .filter(|n| *n < u64::MAX)
                            .ok_or(Fault::CounterExhausted)?;
                        self.selector_origin = Some((self.phase, self.epoch));
                        self.cancelled_capture =
                            self.cancelled_capture.saturating_add(self.pending.len());
                        self.pending.clear();
                        self.hold_capture(now, &mut effects)
                    });
            }
            if let Some(intent) = intent {
                result = result.and_then(|()| self.selector_action(intent));
            }
            if let Err(fault) = result {
                self.fail(fault, now, &mut effects);
                return effects;
            }
            if self.selector.as_ref().is_some_and(|s| s.modal()) {
                if let Ok(CaptureAction::Down(Input::Key { page: 7, usage })) = action {
                    let shift =
                        self.capture.held(Input::key(0xe1)) || self.capture.held(Input::key(0xe5));
                    if let Some(intent) = self.selector.as_mut().unwrap().key_down(usage, shift)
                        && let Err(fault) = self.selector_action(intent)
                    {
                        self.fail(fault, now, &mut effects);
                    }
                }
                if let Ok(CaptureAction::Down(Input::Button(button))) = action
                    && let Some(intent) = self.selector.as_mut().unwrap().pointer_down(button)
                    && let Err(fault) = self.selector_action(intent)
                {
                    self.fail(fault, now, &mut effects);
                }
                self.capture.boundary();
                // Only real native motion may reach the existing focused epoch
                // after UI readiness. Never bypass keyboard/button suppression.
                if self.selector_motion
                    && self.selector_origin == Some((self.phase, self.epoch))
                    && matches!(input, PhysicalInput::Motion { .. })
                {
                    let result = match self.phase {
                        HostPhase::Local => self.local(input),
                        HostPhase::Remote => self.remote(input, now, &mut effects),
                        _ => Ok(()),
                    };
                    if let Err(fault) = result {
                        self.fail(fault, now, &mut effects);
                    }
                }
                return effects;
            }
            if switched {
                return effects;
            }
        }
        let result = match action {
            Ok(CaptureAction::Switch) if self.coordinated => {
                if let Some(next) = self.activation.checked_add(1).filter(|n| *n < u64::MAX) {
                    self.activation = next;
                    // An explicit newer selection cancels only uncommitted
                    // capture, never an already accepted remote journal.
                    self.cancelled_capture =
                        self.cancelled_capture.saturating_add(self.pending.len());
                    self.pending.clear();
                    self.hold_capture(now, &mut effects)
                } else {
                    Err(Fault::CounterExhausted)
                }
            }
            Ok(CaptureAction::Switch) => self.switch(now, &mut effects),
            Ok(CaptureAction::Down(input)) => {
                self.route(PhysicalInput::Down(input), now, &mut effects)
            }
            Ok(CaptureAction::Up(input)) => self.route(PhysicalInput::Up(input), now, &mut effects),
            Ok(CaptureAction::Ignored)
                if matches!(
                    input,
                    PhysicalInput::Motion { .. } | PhysicalInput::Wheel { .. }
                ) =>
            {
                self.route(input, now, &mut effects)
            }
            Ok(CaptureAction::Ignored) => Ok(()),
            Err(fault) => Err(fault),
        };
        if let Err(fault) = result {
            self.fail(fault, now, &mut effects);
        }
        effects
    }

    fn hold_capture(&mut self, now: u64, effects: &mut HostEffects) -> Result<(), Fault> {
        self.capture.boundary();
        self.capture_held = true;
        if self.phase == HostPhase::Local {
            self.backend.release_all().map_err(|_| Fault::Backend)?;
            self.local_held.clear();
        } else if self.phase == HostPhase::Remote {
            // Balance holds suppressed by the physical hotkey, even if the
            // coordinator subsequently resumes the same destination.
            let held: Vec<_> = self
                .sender
                .as_ref()
                .ok_or(Fault::NotReady)?
                .held()
                .keys()
                .copied()
                .collect();
            for input in held {
                self.remote(PhysicalInput::Up(input), now, effects)?;
            }
        }
        Ok(())
    }
    pub fn coordinated_barrier(&mut self, activation: u64, now: u64) -> HostEffects {
        let mut effects = self.tick(now);
        if !self.coordinated || activation != self.activation || !self.usable {
            return effects;
        }
        if !self.capture_held
            && let Err(fault) = self.hold_capture(now, &mut effects)
        {
            self.fail(fault, now, &mut effects);
        }
        effects
    }
    pub fn coordinated_retire(&mut self, now: u64) -> HostEffects {
        let mut effects = self.tick(now);
        self.selector_motion = false;
        if !self.coordinated || !self.usable {
            return effects;
        }
        if !self.capture_held
            && let Err(fault) = self.hold_capture(now, &mut effects)
        {
            self.fail(fault, now, &mut effects);
            return effects;
        }
        self.remote_intent = false;
        let result = match self.phase {
            HostPhase::Local => self.backend.release_all().map_err(|_| Fault::Backend),
            HostPhase::Remote | HostPhase::Preparing | HostPhase::Committing => {
                self.close_remote(now, &mut effects)
            }
            _ => Ok(()),
        };
        if let Err(fault) = result {
            self.fail(fault, now, &mut effects);
        }
        effects
    }
    pub fn coordinated_activate(&mut self, session: Option<[u8; 16]>, now: u64) -> HostEffects {
        let mut effects = self.tick(now);
        if !self.coordinated || !self.capture_held || self.phase != HostPhase::Local || !self.usable
        {
            effects.fault = Some(Fault::NotReady);
            return effects;
        }
        self.paste_shortcut = None;
        self.edge_shortcut = None;
        self.finish_selector();
        self.session = None;
        self.remote_intent = false;
        let pending = std::mem::take(&mut self.pending);
        self.capture_held = false;
        if let Some(session) = session {
            let result = self
                .attach(session)
                .and_then(|_| self.switch(now, &mut effects));
            self.pending = pending;
            if let Err(fault) = result {
                self.fail(fault, now, &mut effects);
            }
        } else {
            self.pending = pending;
            self.finish_local(now, &mut effects);
        }
        effects
    }
    /// A focused client's explicit clipboard picker uses a fresh modal token,
    /// not a physical-switch activation. This cannot invalidate a handoff that
    /// was already queued under the same native ownership generation.
    pub fn coordinated_modal(&mut self, now: u64) -> (HostEffects, Option<u64>) {
        let mut effects = self.tick(now);
        if !self.coordinated
            || !self.usable
            || self.capture_held
            || self.selector.is_none()
            || !matches!(self.phase, HostPhase::Local | HostPhase::Remote)
        {
            return (effects, None);
        }
        let Some(next) = self
            .selector_gesture
            .checked_add(1)
            .filter(|n| *n < u64::MAX)
        else {
            self.fail(Fault::CounterExhausted, now, &mut effects);
            return (effects, None);
        };
        if let Err(fault) = self.hold_capture(now, &mut effects) {
            self.fail(fault, now, &mut effects);
            return (effects, None);
        }
        self.selector_gesture = next;
        self.selector_origin = Some((self.phase, self.epoch));
        self.selector_motion = false;
        self.selector.as_mut().unwrap().external_open(now);
        (effects, Some(next))
    }
    pub fn coordinated_resume(&mut self, now: u64) -> HostEffects {
        let mut effects = self.tick(now);
        if !self.coordinated || !self.usable {
            return effects;
        }
        self.finish_selector();
        self.capture_held = false;
        if self.phase == HostPhase::Local && self.remote_intent && self.session.is_some() {
            // A modal gate may have paused an ordinary route recovery after
            // cleanup. Resume that same peer with a fresh epoch, never Host.
            self.finish_local(now, &mut effects);
            return effects;
        }

        while let Some(input) = self.pending.pop_front() {
            let result = match self.phase {
                HostPhase::Local => self.local(input),
                HostPhase::Remote => self.remote(input, now, &mut effects),
                _ => {
                    self.pending.push_front(input);
                    break;
                }
            };
            if let Err(fault) = result {
                self.fail(fault, now, &mut effects);
                break;
            }
        }
        effects
    }

    /// Fresh, empty physical state on the exact existing destination. A modal
    /// gate must resume before paste; never buffer Ctrl+V across a handoff.
    pub fn can_paste(&self, remote_focused: bool, route: u64) -> bool {
        self.usable
            && (self.session.is_some() || self.coordinated)
            && !self.capture_held
            && self.capture.idle()
            && self.phase
                == if remote_focused {
                    HostPhase::Remote
                } else {
                    HostPhase::Local
                }
            && route
                == if remote_focused {
                    self.epoch.map_or(0, |e| e.route)
                } else {
                    0
                }
    }
    /// Explicit clipboard paste, carried by the existing guarded input path.
    /// Never combine it with physical holds or a different route epoch.
    pub fn paste(&mut self, remote_focused: bool, route: u64, now: u64) -> HostEffects {
        let mut effects = self.tick(now);
        if !self.can_paste(remote_focused, route) {
            return effects;
        }
        for event in [
            PhysicalInput::Down(Input::key(0xe0)),
            PhysicalInput::Down(Input::key(0x19)),
            PhysicalInput::Up(Input::key(0x19)),
            PhysicalInput::Up(Input::key(0xe0)),
        ] {
            if let Err(fault) = self.route(event, now, &mut effects) {
                self.fail(fault, now, &mut effects);
                break;
            }
        }
        effects
    }

    /// Local authenticated desktop/peer edge request. Same route handshake and
    /// cleanup as the physical shortcut; stale focus requests are ignored.
    pub fn edge_switch(&mut self, remote_focused: bool, now: u64) -> HostEffects {
        let mut effects = self.tick(now);
        if !self.usable
            || self.session.is_none()
            || self.phase
                != if remote_focused {
                    HostPhase::Remote
                } else {
                    HostPhase::Local
                }
        {
            return effects;
        }
        self.capture.boundary();
        if let Err(fault) = self.switch(now, &mut effects) {
            self.fail(fault, now, &mut effects);
        }
        effects
    }

    fn switch(&mut self, now: u64, effects: &mut HostEffects) -> Result<(), Fault> {
        if self.remote_intent && self.phase == HostPhase::Recovering {
            self.remote_intent = false;
            self.pending.clear();
            return Ok(());
        }
        if self.remote_intent && matches!(self.phase, HostPhase::Preparing | HostPhase::Committing)
        {
            self.remote_intent = false;
            self.fail(Fault::Disconnected, now, effects);
            return Ok(());
        }
        // SwitchCapture suppresses all current physical holds on every switch,
        // so even a rejected switch must balance their old local ownership.
        if self.phase == HostPhase::Local {
            self.backend.release_all().map_err(|_| Fault::Backend)?;
            self.local_held.clear();
            let session = self.session.ok_or(Fault::NotReady)?;
            self.remote_intent = true;
            self.next_route = self
                .next_route
                .checked_add(1)
                .filter(|r| *r < u64::MAX)
                .ok_or(Fault::CounterExhausted)?;
            let epoch = Epoch {
                session,
                route: self.next_route,
            };
            self.epoch = Some(epoch);
            self.sender = Some(Sender::new(epoch));
            self.phase = HostPhase::Preparing;
            self.deadline = now.saturating_add(yalis_core::SWITCH_OPEN_MS);
            self.pending.clear();
            self.last_probe_request = 0;
            self.last_probe_at = now;
            self.sampled_probe = 0;
            self.pending_probe = None;
            self.state_dirty = false;
            self.final_seq = None;
            self.next_heartbeat = now;
            effects.control.push(Frame::Prepare(epoch));
            Ok(())
        } else if self.phase == HostPhase::Remote {
            self.close_remote(now, effects)
        } else {
            Err(Fault::NotReady)
        }
    }

    fn close_remote(&mut self, now: u64, effects: &mut HostEffects) -> Result<(), Fault> {
        self.remote_intent = false;
        let sender = self.sender.as_mut().ok_or(Fault::NotReady)?;
        let before = sender.event_cut();
        let (final_seq, snapshot) = sender.close(self.sampled_probe, now)?;
        let records: Vec<_> = sender
            .journal()
            .iter()
            .filter(|r| r.seq > before)
            .cloned()
            .collect();
        for records in records.chunks(yalis_core::MAX_RECENT) {
            effects.input.push(Frame::Records {
                epoch: self.epoch.expect("active epoch"),
                records: records.to_vec(),
            });
        }
        effects.snapshots.push(snapshot);
        effects.control.push(Frame::Close {
            epoch: self.epoch.expect("active epoch"),
            final_seq,
        });
        self.final_seq = Some(final_seq);
        self.phase = HostPhase::Closing;
        self.deadline = now.saturating_add(LEASE_MS + CLEANUP_MS);
        if !self.coordinated {
            self.pending.clear();
        }
        self.pending_probe = None;
        self.state_dirty = false;
        Ok(())
    }

    pub fn receive(&mut self, frame: Frame, now: u64) -> HostEffects {
        let mut effects = self.tick(now);
        if !self.usable || self.phase == HostPhase::Recovering || self.epoch != Some(frame.epoch())
        {
            return effects;
        }
        let result = match frame {
            Frame::Ready(epoch) if self.phase == HostPhase::Preparing => {
                self.phase = HostPhase::Committing;
                effects.control.push(Frame::Commit(epoch));
                Ok(())
            }
            Frame::Commit(_) if self.phase == HostPhase::Committing => {
                self.phase = HostPhase::Remote;
                while !self.capture_held
                    && let Some(input) = self.pending.pop_front()
                {
                    if let Err(fault) = self.remote(input, now, &mut effects) {
                        self.fail(fault, now, &mut effects);
                        break;
                    }
                }
                Ok(())
            }
            Frame::Probe { id, .. }
                if matches!(
                    self.phase,
                    HostPhase::Preparing | HostPhase::Committing | HostPhase::Remote
                ) =>
            {
                if id > self.last_probe_request && id < u64::MAX {
                    self.last_probe_request = id;
                    self.last_probe_at = now;
                    self.pending_probe = Some(id);
                    effects.needs_capture_barrier = true;
                }
                Ok(())
            }
            Frame::AppliedAck { epoch, history_seq }
                if matches!(self.phase, HostPhase::Remote | HostPhase::Closing) =>
            {
                self.sender
                    .as_mut()
                    .ok_or(Fault::NotReady)
                    .and_then(|s| s.acknowledge(epoch, history_seq))
            }
            Frame::Close { final_seq, .. }
                if self.phase == HostPhase::Closing && self.final_seq == Some(final_seq) =>
            {
                self.finish_local(now, &mut effects);
                Ok(())
            }
            Frame::Fault { code, .. } => {
                Err(crate::fault_from_code(code).unwrap_or(Fault::Malformed))
            }
            _ => Ok(()),
        };
        if let Err(fault) = result {
            self.fail(fault, now, &mut effects);
        }
        effects
    }

    /// Only the native input loop may call this after draining all selected
    /// physical queues and confirming capture health. A timer/network callback
    /// must not use it to certify cached physical state.
    pub fn complete_capture_cycle(&mut self, now: u64) -> HostEffects {
        let mut effects = self.tick(now);
        if !self.usable
            || !matches!(
                self.phase,
                HostPhase::Preparing | HostPhase::Committing | HostPhase::Remote
            )
        {
            return effects;
        }
        let pending = self.pending_probe.take();
        if let Some(id) = pending {
            self.sampled_probe = id;
        }
        if self.sampled_probe == 0
            || (pending.is_none() && !self.state_dirty && now < self.next_heartbeat)
        {
            return effects;
        }
        match self
            .sender
            .as_mut()
            .expect("active sender")
            .snapshot(self.sampled_probe, now)
        {
            Ok(snapshot) => {
                effects.snapshots.push(snapshot);
                self.state_dirty = false;
                self.next_heartbeat = now.saturating_add(HEARTBEAT_MS);
            }
            Err(fault) => self.fail(fault, now, &mut effects),
        }
        effects
    }
}

impl<B: Backend> Drop for HostWorker<B> {
    fn drop(&mut self) {
        let _ = self.backend.release_all();
    }
}
