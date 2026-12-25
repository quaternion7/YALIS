//! Host adapter for optional focused-device interactions. The coordinator and
//! source capture grant remain the only authorities for input.
use super::super::interaction_io::{self, ControlEvent, DataEvent, Events, Outbox as UiOutbox};
use super::*;
use yalis_wire::interaction::*;

pub(super) struct Lane {
    origin: InteractionOrigin,
    generation: u64,
    capabilities: UiCapabilities,
    control: UiOutbox<InteractionControl>,
    data: UiOutbox<ClipboardData>,
}
#[derive(Clone, Copy)]
struct Modal {
    gesture: u64,
    activation: u64,
    grant: u64,
    scope: InteractionScope,
}
struct Paste {
    destination: InteractionOrigin,
    gesture: u64,
    id: u64,
    scope: InteractionScope,
    grant: u64,
    activation: u64,
    until: Instant,
    next: Instant,
    ready: bool,
    inflight: Option<u64>,
}
type Configuration = (u64, u64, Option<PasteShortcut>, Option<PasteShortcut>);
pub(super) struct State {
    router: InteractionRouter,
    host: InteractionOrigin,
    lanes: BTreeMap<DeviceTarget, Lane>,
    started: Instant,
    modal: Option<Modal>,
    paste: Option<Paste>,
    gesture: u64,
    pub dirty: bool,
    configure_after: Instant,
    configured: Option<Configuration>,
    configuring: Option<(u64, Configuration)>,
    log: Option<crate::EventLog>,
}
impl State {
    fn clipboard_stage(&self, id: u64, stage: &str) {
        if let Some(log) = &self.log {
            log.event("clipboard_stage", format!("transfer={id}; stage={stage}"));
        }
    }
    fn now(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }
    pub fn data_space(&self) -> bool {
        self.lanes.values().all(|l| l.data.space())
    }
    fn current(&self, origin: &InteractionOrigin, generation: u64) -> bool {
        self.lanes
            .get(&origin.target)
            .is_some_and(|l| l.origin == *origin && l.generation == generation)
    }
    fn log_failure(&self) {
        if let Some(log) = &self.log {
            log.event(
                "interaction_retired",
                "Optional UI/clipboard lane retired; input connection retained",
            );
        }
    }
}
fn target(destination: Destination) -> DeviceTarget {
    match destination {
        Destination::Host => DeviceTarget::Host,
        Destination::Peer(id) => DeviceTarget::Peer(id.to_string()),
    }
}
fn destination(target: DeviceTarget) -> io::Result<Destination> {
    Ok(match target {
        DeviceTarget::Host => Destination::Host,
        DeviceTarget::Peer(id) => Destination::Peer(id.parse()?),
    })
}
impl MultiPeerHost {
    /// Call before run, on the owning Tokio runtime. Optional capability is
    /// advertised only when this host has the matching service/UI bridge.
    pub fn set_interactions(
        &mut self,
        hub: std::sync::Arc<crate::InteractionHub>,
        log: Option<crate::EventLog>,
    ) -> Result<()> {
        self.audio = Some(hub.audio.clone());
        if self.ui.is_some() {
            return Err(failed("Host interaction owner already configured"));
        }
        let mut run = [0; 16];
        getrandom::fill(&mut run)?;
        let host = InteractionOrigin {
            target: DeviceTarget::Host,
            connection: run,
        };
        self.ui = Some(State {
            router: InteractionRouter::new(run)?,
            host: host.clone(),
            lanes: BTreeMap::new(),
            started: Instant::now(),
            modal: None,
            paste: None,
            gesture: 0,
            dirty: true,
            configure_after: Instant::now(),
            configured: None,
            configuring: None,
            log,
        });
        let events = self.ui_events();
        interaction_io::spawn_local(&mut self.tasks, hub, host, events);
        Ok(())
    }
    fn ui_events(&self) -> Events {
        Events {
            control: self.ui_control_sender.clone(),
            data: self.ui_data_sender.clone(),
            writable: self.writable.clone(),
        }
    }
    pub(super) fn ui_shortcut(&self, destination: Destination) -> Option<PasteShortcut> {
        let origin = self.ui_origin(destination)?;
        self.ui
            .as_ref()?
            .lanes
            .get(&origin.target)
            .filter(|l| l.origin == origin)?
            .capabilities
            .paste_shortcut
    }
    pub(super) fn ui_edge_shortcut(&self) -> Option<PasteShortcut> {
        self.ui
            .as_ref()?
            .lanes
            .get(&DeviceTarget::Host)?
            .capabilities
            .edges?
            .shortcut
    }
    fn ui_origin(&self, destination: Destination) -> Option<InteractionOrigin> {
        match destination {
            Destination::Host => self.ui.as_ref().map(|s| s.host.clone()),
            Destination::Peer(id) => self.peers.get(&id).map(|p| InteractionOrigin {
                target: target(destination),
                connection: p.session,
            }),
        }
    }
    pub(super) fn start_peer_ui(&mut self, peer: PeerId) {
        if self.ui.is_none() {
            return;
        }
        let Some(p) = self.peers.get(&peer).filter(|p| p.interactions) else {
            return;
        };
        let (link, origin) = (
            p.link.clone(),
            InteractionOrigin {
                target: target(Destination::Peer(peer)),
                connection: p.session,
            },
        );
        let events = self.ui_events();
        interaction_io::spawn_peer(
            &mut self.tasks,
            link,
            origin,
            events,
            self.peers[&peer].edges,
            self.peers[&peer].files,
        );
    }
    fn end_ui_modal(&mut self, scope: InteractionScope) -> Result<()> {
        let Some(m) = self.ui.as_mut().and_then(|s| s.modal.take()) else {
            return Ok(());
        };
        if m.scope != scope {
            self.ui.as_mut().unwrap().modal = Some(m);
            return Ok(());
        }
        // Preparing/retiring owns the gate now. Its ordinary retire/activate or
        // failed-preparation Resume completes cleanup; do not reopen old input.
        if m.activation == self.source_activation
            && m.grant == self.native_grant.1
            && matches!(
                self.coordinator.phase(),
                CoordinatorPhase::Stable | CoordinatorPhase::Committing
            )
        {
            self.command(
                CaptureInstruction::EndModal {
                    grant: m.grant,
                    gesture: m.gesture,
                },
                Waiting::Resume,
            )?;
        }
        Ok(())
    }
    fn ui_effects(&mut self, effects: Vec<InteractionEffect>) -> Result<()> {
        for effect in effects {
            match effect {
                InteractionEffect::Control { to, packet } => {
                    let scope = self.ui.as_ref().unwrap().router.scope();
                    match &packet {
                        InteractionControl::ClipboardOffer {
                            transfer, scope, ..
                        } => {
                            self.ui
                                .as_ref()
                                .unwrap()
                                .clipboard_stage(*transfer, "offered");
                            let gesture = self.ui.as_ref().unwrap().modal.map_or(0, |m| m.gesture);
                            self.ui.as_mut().unwrap().paste = Some(Paste {
                                destination: to.clone(),
                                gesture,
                                id: *transfer,
                                scope: *scope,
                                grant: self.native_grant.1,
                                activation: self.source_activation,
                                until: Instant::now() + Duration::from_secs(20),
                                next: Instant::now(),
                                ready: false,
                                inflight: None,
                            });
                        }
                        InteractionControl::PasteUnavailable { .. } => self.end_ui_modal(scope)?,
                        InteractionControl::ClipboardCancel { id }
                            if self
                                .ui
                                .as_ref()
                                .unwrap()
                                .paste
                                .as_ref()
                                .is_some_and(|p| p.id == *id) =>
                        {
                            let scope = self.ui.as_ref().unwrap().paste.as_ref().unwrap().scope;
                            self.end_ui_modal(scope)?;
                            self.ui.as_mut().unwrap().paste = None;
                        }
                        _ => (),
                    }
                    let state = self.ui.as_mut().unwrap();
                    if let Some(lane) = state.lanes.get_mut(&to.target).filter(|l| l.origin == to)
                        && lane.control.push_control(packet).is_err()
                    {
                        state.log_failure();
                        state.lanes.remove(&to.target);
                        state.dirty = true;
                    }
                }
                InteractionEffect::FileSaved { id } => {
                    let state = self.ui.as_mut().unwrap();
                    if state.paste.as_ref().is_some_and(|p| p.id == id) {
                        state.paste = None;
                        state.clipboard_stage(id, "file_saved");
                    }
                }
                InteractionEffect::Data { to, packet } => {
                    let state = self.ui.as_mut().unwrap();
                    if let Some(paste) = &mut state.paste
                        && paste.id == packet.id()
                    {
                        paste.until = Instant::now()
                            + match packet {
                                ClipboardData::FileOffer { .. } => {
                                    Duration::from_millis(FILE_CHOICE_MS)
                                }
                                _ => Duration::from_secs(20),
                            };
                    }
                    if let Some(lane) = state.lanes.get_mut(&to.target).filter(|l| l.origin == to)
                        && lane.data.push(packet).is_err()
                    {
                        state.log_failure();
                        state.lanes.remove(&to.target);
                        state.dirty = true;
                    }
                }
                InteractionEffect::Resume { scope } => self.end_ui_modal(scope)?,
                InteractionEffect::MenuReady { scope, .. }
                | InteractionEffect::RetryMenu { scope, .. } => {
                    if let Some(m) = self.ui.as_ref().unwrap().modal.filter(|m| {
                        m.scope == scope
                            && m.grant == self.native_grant.1
                            && m.activation == self.source_activation
                    }) {
                        let instruction = if matches!(effect, InteractionEffect::MenuReady { .. }) {
                            CaptureInstruction::SelectorReady { gesture: m.gesture }
                        } else {
                            CaptureInstruction::SelectorRetry { gesture: m.gesture }
                        };
                        self.command(instruction, Waiting::Resume)?;
                    }
                }
                InteractionEffect::Select { scope, target } => {
                    let valid = self.ui.as_ref().unwrap().modal.is_some_and(|m| {
                        m.scope == scope
                            && m.grant == self.native_grant.1
                            && m.activation == self.source_activation
                    });
                    if valid && self.coordinator.phase() == CoordinatorPhase::Stable {
                        let destination = destination(target)?;
                        if self.coordinator.selectable(destination) {
                            let effects = self.coordinator.select(destination)?;
                            if effects.is_empty() {
                                self.end_ui_modal(scope)?;
                            } else {
                                self.ui.as_mut().unwrap().modal = None;
                                self.effects(effects)?;
                            }
                        } else {
                            self.end_ui_modal(scope)?;
                        }
                    }
                }
                InteractionEffect::Paste { id, scope } => {
                    self.ui
                        .as_ref()
                        .unwrap()
                        .clipboard_stage(id, "destination_ready");
                    if let Some(p) = &mut self.ui.as_mut().unwrap().paste
                        && p.id == id
                        && p.scope == scope
                        && p.grant == self.native_grant.1
                        && p.activation == self.source_activation
                    {
                        p.ready = true;
                        p.until = Instant::now() + Duration::from_secs(3);
                    }
                }
            }
        }
        Ok(())
    }
    pub(super) fn sync_ui(&mut self) -> Result<()> {
        let Some(state) = &self.ui else {
            return Ok(());
        };
        if !state.dirty {
            return Ok(());
        }
        let mut devices = Vec::new();
        for d in self.coordinator.cycle_order() {
            let origin = self.ui_origin(*d).unwrap_or_else(|| {
                let Destination::Peer(id) = d else {
                    unreachable!()
                };
                let text = id.to_string();
                let mut bytes = [0; 16];
                for (n, b) in bytes.iter_mut().enumerate() {
                    *b = u8::from_str_radix(&text[n * 2..n * 2 + 2], 16).unwrap();
                }
                InteractionOrigin {
                    target: target(*d),
                    connection: bytes,
                }
            });
            let capabilities = state
                .lanes
                .get(&origin.target)
                .filter(|l| l.origin == origin)
                .map_or(UiCapabilities::default(), |l| l.capabilities);
            let label = match d {
                Destination::Host => "Host".into(),
                Destination::Peer(id) => {
                    self.coordinator.registry().get(*id).unwrap().label.clone()
                }
            };
            devices.push(InteractionDevice {
                origin,
                label,
                ready: self.coordinator.selectable(*d),
                capabilities,
            });
        }
        let focused = self
            .coordinator
            .focused()
            .and_then(|g| self.ui_origin(g.target()));
        let effects = self.ui.as_mut().unwrap().router.synchronize(
            devices,
            focused,
            self.coordinator.selection().serial(),
        )?;
        self.ui.as_mut().unwrap().dirty = false;
        self.ui_effects(effects)?;
        Ok(())
    }
    pub(super) fn ui_control(&mut self, event: ControlEvent) -> Result<()> {
        if self.ui.is_none() {
            return Ok(());
        }
        match event {
            ControlEvent::Attached {
                origin,
                generation,
                control,
                data,
            } => {
                let Ok(d) = destination(origin.target.clone()) else {
                    return Ok(());
                };
                if self.ui_origin(d).as_ref() != Some(&origin) {
                    return Ok(());
                }
                let state = self.ui.as_mut().unwrap();
                if state
                    .lanes
                    .get(&origin.target)
                    .is_some_and(|l| l.origin == origin && l.generation >= generation)
                {
                    return Ok(());
                }
                state.dirty = true;
                state.lanes.insert(
                    origin.target.clone(),
                    Lane {
                        origin: origin.clone(),
                        generation,
                        control: UiOutbox::new(control),
                        data: UiOutbox::new(data),
                        capabilities: UiCapabilities::default(),
                    },
                );
                self.sync_ui()?;
                // A new surface generation needs the roster even if every
                // capability still equals the previous unavailable defaults.
                let roster = self.ui.as_ref().unwrap().router.roster(&origin)?;
                self.ui_effects(vec![InteractionEffect::Control {
                    to: origin,
                    packet: InteractionControl::Roster { roster },
                }])?;
            }
            ControlEvent::Lost { origin, generation } => {
                if self.ui.as_ref().unwrap().current(&origin, generation) {
                    let state = self.ui.as_mut().unwrap();
                    state.log_failure();
                    state.lanes.remove(&origin.target);
                    state.dirty = true;
                    self.sync_ui()?;
                }
            }
            ControlEvent::Packet {
                origin,
                generation,
                packet,
            } => {
                if !self.ui.as_ref().unwrap().current(&origin, generation) {
                    return Ok(());
                }
                let state = self.ui.as_ref().unwrap();
                if let InteractionControl::SelectDevice { id, scope, target } = &packet {
                    packet.validate()?;
                    let destination = destination(target.clone())?;
                    let focused = self
                        .coordinator
                        .focused()
                        .and_then(|g| self.ui_origin(g.target()));
                    if scope.selection == self.coordinator.selection().serial()
                        && focused.as_ref() == Some(&origin)
                        && self.coordinator.selectable(destination)
                        && state.modal.is_none()
                        && state.paste.is_none()
                        && self.coordinator.phase() == CoordinatorPhase::Stable
                        && self
                            .ui
                            .as_mut()
                            .unwrap()
                            .router
                            .accept_edge(&origin, *id, *scope, target)
                    {
                        // The ordinary coordinator barrier/retire/prepare path
                        // owns capture; a UI edge request never grants input.
                        let effects = self.coordinator.select(destination)?;
                        self.effects(effects)?;
                    }
                    return Ok(());
                }
                match &packet {
                    InteractionControl::ClipboardAccepted { id, .. }
                        if state
                            .paste
                            .as_ref()
                            .is_some_and(|p| p.id == *id && p.destination == origin) =>
                    {
                        state.clipboard_stage(*id, "destination_accepted")
                    }
                    InteractionControl::ClipboardCancel { id }
                        if state.paste.as_ref().is_some_and(|p| p.id == *id) =>
                    {
                        state.clipboard_stage(*id, "peer_cancelled")
                    }
                    _ => (),
                }
                if let InteractionControl::ClipboardCancel { id } = &packet
                    && self
                        .ui
                        .as_ref()
                        .unwrap()
                        .paste
                        .as_ref()
                        .is_some_and(|p| p.id == *id && p.destination == origin)
                {
                    self.finish_ui_paste(false)?;
                    return Ok(());
                }
                // All global shortcut intent originates in the guarded source.
                // Surface peers report display/clipboard results, never input.
                if matches!(
                    packet,
                    InteractionControl::RequestPaste { .. } | InteractionControl::Paste { .. }
                ) {
                    return Ok(());
                }
                if let InteractionControl::EdgesApplied { id, enabled } = &packet
                    && self.ui.as_ref().unwrap().router.pending_edges(&origin, *id)
                    && let Some(edge) = self
                        .ui
                        .as_mut()
                        .unwrap()
                        .lanes
                        .get_mut(&origin.target)
                        .and_then(|l| l.capabilities.edges.as_mut())
                {
                    edge.enabled = *enabled;
                }
                if let InteractionControl::Capabilities { capabilities } = packet {
                    self.ui.as_mut().unwrap().dirty = true;
                    self.ui
                        .as_mut()
                        .unwrap()
                        .lanes
                        .get_mut(&origin.target)
                        .unwrap()
                        .capabilities = capabilities;
                    self.sync_ui()?;
                } else {
                    let state = self.ui.as_mut().unwrap();
                    let now = state.now();
                    match state.router.control(origin.clone(), packet, now) {
                        Ok(effects) => self.ui_effects(effects)?,
                        Err(_) => {
                            self.ui.as_mut().unwrap().lanes.remove(&origin.target);
                            self.ui.as_mut().unwrap().dirty = true;
                            self.sync_ui()?;
                        }
                    }
                }
            }
        }
        Ok(())
    }
    pub(super) fn ui_data(&mut self, event: DataEvent) -> Result<()> {
        let Some(state) = &mut self.ui else {
            return Ok(());
        };
        if !state.current(&event.origin, event.generation) {
            return Ok(());
        }
        let now = state.now();
        if state
            .paste
            .as_ref()
            .is_some_and(|p| p.id == event.packet.id())
        {
            match &event.packet {
                ClipboardData::Start { .. } => {
                    state.clipboard_stage(event.packet.id(), "source_started")
                }
                ClipboardData::End { .. } => {
                    state.clipboard_stage(event.packet.id(), "source_finished")
                }
                ClipboardData::Error { .. } => {
                    state.clipboard_stage(event.packet.id(), "source_failed")
                }
                _ => (),
            }
        }
        match state.router.data(&event.origin, event.packet, now) {
            Ok(effects) => self.ui_effects(effects),
            Err(_) => {
                self.ui.as_mut().unwrap().lanes.remove(&event.origin.target);
                self.ui.as_mut().unwrap().dirty = true;
                self.sync_ui()
            }
        }
    }
    fn finish_ui_paste(&mut self, done: bool) -> Result<()> {
        let Some(p) = self.ui.as_mut().and_then(|s| s.paste.take()) else {
            return Ok(());
        };
        self.ui
            .as_ref()
            .unwrap()
            .clipboard_stage(p.id, if done { "paste_queued" } else { "cancelled" });
        if done {
            return self.ui_effects(vec![InteractionEffect::Control {
                to: p.destination,
                packet: InteractionControl::ClipboardDone {
                    id: p.id,
                    scope: p.scope,
                },
            }]);
        }
        if self
            .ui
            .as_ref()
            .unwrap()
            .modal
            .is_some_and(|m| m.gesture == p.gesture && m.scope == p.scope)
        {
            self.end_ui_modal(p.scope)?;
        }
        let mut effects = self.ui.as_mut().unwrap().router.cancel_clipboard();
        if effects.is_empty() {
            effects.push(InteractionEffect::Control {
                to: p.destination,
                packet: InteractionControl::ClipboardCancel { id: p.id },
            });
        }
        self.ui_effects(effects)
    }
    pub(super) fn ui_tick(&mut self) -> Result<()> {
        let Some(state) = &mut self.ui else {
            return Ok(());
        };
        let failed: Vec<_> = state
            .lanes
            .iter_mut()
            .filter_map(|(key, l)| {
                (l.control.flush().is_err() || l.data.flush().is_err()).then_some(key.clone())
            })
            .collect();
        for key in failed {
            state.log_failure();
            state.lanes.remove(&key);
            state.dirty = true;
        }
        let now = state.now();
        let effects = state.router.tick(now);
        self.ui_effects(effects)?;
        self.sync_ui()?;
        let state = self.ui.as_mut().unwrap();
        let expired = state.paste.as_ref().is_some_and(|p| {
            p.until <= Instant::now()
                || p.scope != state.router.scope()
                || p.grant != self.native_grant.1
                || p.activation != self.source_activation
                || self.coordinator.phase() != CoordinatorPhase::Stable
        });
        if expired {
            self.finish_ui_paste(false)?;
        }
        let state = self.ui.as_mut().unwrap();
        let pending = state
            .paste
            .as_ref()
            .filter(|p| p.ready && p.inflight.is_none() && p.next <= Instant::now())
            .map(|p| p.grant);
        if let Some(grant) = pending {
            let request = self.command(CaptureInstruction::Paste { grant }, Waiting::Resume)?;
            self.ui.as_mut().unwrap().paste.as_mut().unwrap().inflight = Some(request);
        }
        if let Some(g) = self.coordinator.focused() {
            let origin = self.ui_origin(g.target()).unwrap();
            let state = self.ui.as_ref().unwrap();
            let shortcut = state
                .lanes
                .get(&origin.target)
                .filter(|l| l.origin == origin)
                .and_then(|l| l.capabilities.paste_shortcut);
            let edge_shortcut = self
                .ui_edge_shortcut()
                .filter(|edge| Some(*edge) != shortcut);
            let configuration = (
                self.native_grant.1,
                self.source_activation,
                shortcut,
                edge_shortcut,
            );
            if state.configured != Some(configuration)
                && state.configuring.is_none()
                && Instant::now() >= state.configure_after
            {
                let request = self.command(
                    CaptureInstruction::PasteShortcut {
                        grant: configuration.0,
                        shortcut,
                        edge_shortcut,
                    },
                    Waiting::Resume,
                )?;
                self.ui.as_mut().unwrap().configuring = Some((request, configuration));
            }
        }
        Ok(())
    }
    pub(super) fn ui_report(&mut self, report: &CaptureReport) -> Result<bool> {
        if self.ui.is_none() {
            return Ok(false);
        }
        match report {
            CaptureReport::PasteShortcutConfigured { request } => {
                let state = self.ui.as_mut().unwrap();
                if let Some((id, config)) = state.configuring
                    && id == *request
                {
                    state.configuring = None;
                    state.configured = Some(config);
                }
                return Ok(true);
            }
            CaptureReport::Rejected { request, .. } => {
                let state = self.ui.as_mut().unwrap();
                if state.configuring.is_some_and(|(id, _)| id == *request) {
                    state.configuring = None;
                    state.configure_after = Instant::now() + Duration::from_millis(50);
                    return Ok(true);
                }
                if state
                    .paste
                    .as_ref()
                    .is_some_and(|p| p.inflight == Some(*request))
                {
                    self.finish_ui_paste(false)?;
                    return Ok(true);
                }
            }
            CaptureReport::PasteQueued { request, queued } => {
                let state = self.ui.as_mut().unwrap();
                if state
                    .paste
                    .as_ref()
                    .is_some_and(|p| p.inflight == Some(*request))
                {
                    if *queued {
                        self.finish_ui_paste(true)?;
                    } else if let Some(p) = &mut state.paste {
                        p.inflight = None;
                        p.next = Instant::now() + Duration::from_millis(50);
                    }
                }
                return Ok(true);
            }
            CaptureReport::Selector {
                activation,
                gesture,
                action,
            } => {
                if *activation < self.source_activation {
                    return Ok(true);
                }
                if *action == SelectorAction::ToggleEdges {
                    if *activation != self.source_activation
                        || *gesture <= self.ui.as_ref().unwrap().gesture
                        || self.coordinator.phase() != CoordinatorPhase::Stable
                        || self.ui.as_ref().unwrap().modal.is_some()
                        || self.ui.as_ref().unwrap().paste.is_some()
                    {
                        return Ok(true);
                    }
                    let state = self.ui.as_mut().unwrap();
                    state.gesture = *gesture;
                    let effects = state.router.capture_edges()?;
                    self.ui_effects(effects)?;
                    return Ok(true);
                }
                if matches!(
                    action,
                    SelectorAction::TogglePrevious
                        | SelectorAction::Open
                        | SelectorAction::Paste
                        | SelectorAction::FastChoose { .. }
                ) {
                    if *gesture <= self.ui.as_ref().unwrap().gesture {
                        return Ok(true);
                    }
                    self.source_activation = *activation;
                    let state = self.ui.as_mut().unwrap();
                    state.gesture = *gesture;
                    let effects = state.router.cancel();
                    self.ui_effects(effects)?;
                    if *action == SelectorAction::TogglePrevious {
                        self.activation = self
                            .activation
                            .checked_add(1)
                            .ok_or_else(|| failed("Switch activation exhausted"))?;
                        let effects = self.coordinator.toggle_previous(self.activation)?;
                        self.effects(effects)?;
                        if let Some(grant) = self.coordinator.focused() {
                            self.effects(vec![Effect::Resume(grant)])?;
                        }
                        return Ok(true);
                    }
                    let scope = self.ui.as_ref().unwrap().router.scope();
                    self.ui.as_mut().unwrap().modal = Some(Modal {
                        gesture: *gesture,
                        activation: *activation,
                        grant: self.native_grant.1,
                        scope,
                    });
                    if self.coordinator.phase() != CoordinatorPhase::Stable {
                        self.end_ui_modal(scope)?;
                        return Ok(true);
                    }
                    let previous = target(self.coordinator.previous_target());
                    let state = self.ui.as_mut().unwrap();
                    let now = state.now();
                    let effects = if *action == SelectorAction::Open {
                        state.router.open_devices(Some(previous), now)?
                    } else if let SelectorAction::FastChoose { index } = action {
                        state.router.fast_choose(*index)
                    } else {
                        state.router.capture_paste(*gesture, now)?
                    };
                    self.ui_effects(effects)?;
                } else {
                    let state = self.ui.as_mut().unwrap();
                    if !state.modal.is_some_and(|m| {
                        m.gesture == *gesture
                            && m.activation == *activation
                            && m.scope == state.router.scope()
                            && m.grant == self.native_grant.1
                    }) {
                        return Ok(true);
                    }
                    let now = state.now();
                    let effects = match action {
                        SelectorAction::Step { reverse } => state
                            .router
                            .menu_command(MenuAction::Step { reverse: *reverse }),
                        SelectorAction::Confirm => state.router.menu_command(MenuAction::Confirm),
                        SelectorAction::PointerConfirm => {
                            state.router.menu_command(MenuAction::PointerConfirm)
                        }
                        SelectorAction::Choose { index } => {
                            state.router.choose_index(*index, now)?
                        }
                        SelectorAction::Cancel => state.router.cancel(),
                        _ => Vec::new(),
                    };
                    self.ui_effects(effects)?;
                }
                return Ok(true);
            }
            _ => (),
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use rustls::pki_types::PrivatePkcs8KeyDer;
    use yalis_core::{Backend, Change, Input};
    use yalis_runtime::{HostWorker, PhysicalInput};

    #[derive(Default)]
    struct Trace {
        changes: Vec<Change>,
        held: BTreeMap<Input, u64>,
    }
    impl Backend for Trace {
        type Error = ();
        fn apply(&mut self, changes: &[Change]) -> std::result::Result<(), ()> {
            for c in changes {
                match c {
                    Change::Down { input, press } => {
                        assert!(self.held.insert(*input, *press).is_none())
                    }
                    Change::Up { input, press } => {
                        assert_eq!(self.held.remove(input), Some(*press))
                    }
                    _ => (),
                }
                self.changes.push(c.clone());
            }
            Ok(())
        }
        fn release_all(&mut self) -> std::result::Result<(), ()> {
            for (input, press) in std::mem::take(&mut self.held) {
                self.changes.push(Change::Up { input, press });
            }
            Ok(())
        }
    }
    fn credentials() -> Credentials {
        let c =
            rcgen::generate_simple_self_signed(vec![yalis_transport::PEER_NAME.into()]).unwrap();
        Credentials {
            certificate: c.cert.der().clone(),
            private_key: PrivatePkcs8KeyDer::from(c.signing_key.serialize_der()).into(),
        }
    }
    // Policy fixture explicitly supplies authenticated slots. Actual pinned TLS
    // and optional-stream failure are tested separately in interaction_io.
    fn fixture() -> (
        MultiPeerHost,
        InteractionOrigin,
        InteractionOrigin,
        mpsc::Receiver<InteractionControl>,
        mpsc::Receiver<ClipboardData>,
    ) {
        let peer = credentials();
        let mut settings = crate::Settings::initial(ConfiguredRole::Host);
        settings.peer = Some(crate::PeerSettings {
            endpoint: "127.0.0.1:1".parse().unwrap(),
            certificate_der_base64: STANDARD.encode(peer.certificate.as_ref()),
        });
        let settings = MultiPeerSettings::from_legacy(
            &settings,
            format!("{:032x}", 1).parse().unwrap(),
            "Peer",
        )
        .unwrap();
        let (source, _) = crate::source_channel();
        let (mut h, _) = MultiPeerHost::bind(
            &settings,
            "127.0.0.1:0".parse().unwrap(),
            credentials(),
            source,
            WorkerMode::ModelOnly,
        )
        .unwrap();
        h.set_interactions(std::sync::Arc::new(crate::InteractionHub::default()), None)
            .unwrap();
        h.tasks.abort_all();
        let host = h.ui.as_ref().unwrap().host.clone();
        let peer = InteractionOrigin {
            target: DeviceTarget::Peer(format!("{:032x}", 1)),
            connection: [2; 16],
        };
        let caps = UiCapabilities {
            edges: None,
            selector: true,
            text: true,
            png: true,
            files: false,
            paste_shortcut: Some(PasteShortcut {
                key: 0x45,
                modifiers: 1,
            }),
        };
        let state = h.ui.as_mut().unwrap();
        state
            .router
            .synchronize(
                [host.clone(), peer.clone()]
                    .into_iter()
                    .map(|origin| InteractionDevice {
                        label: if origin.target == DeviceTarget::Host {
                            "Host"
                        } else {
                            "Peer"
                        }
                        .into(),
                        origin,
                        ready: true,
                        capabilities: caps,
                    })
                    .collect(),
                Some(host.clone()),
                0,
            )
            .unwrap();
        let (control, controls) = mpsc::channel(8);
        let (data, packets) = mpsc::channel(8);
        state.lanes.insert(
            host.target.clone(),
            Lane {
                origin: host.clone(),
                generation: 1,
                capabilities: caps,
                control: UiOutbox::new(control),
                data: UiOutbox::new(data),
            },
        );
        state.dirty = false;
        (h, host, peer, controls, packets)
    }
    fn report_intents(h: &mut MultiPeerHost, worker: &mut HostWorker<Trace>) {
        for i in worker.take_selector_intents() {
            h.report(CaptureReport::Selector {
                activation: i.activation,
                gesture: i.gesture,
                action: i.action,
            })
            .unwrap();
        }
    }
    fn pump(
        h: &mut MultiPeerHost,
        worker: &mut HostWorker<Trace>,
        capture: &mut CaptureState,
        now: u64,
    ) {
        while let Some(command) = h.controls.pop_front() {
            let SourceCommand::Coordinate {
                request,
                activation,
                instruction,
            } = command
            else {
                panic!("Expected private capture command");
            };
            let (effects, reports) = capture
                .apply(worker, request, activation, instruction, now)
                .unwrap();
            for e in effects {
                assert!(e.fault.is_none());
                assert!(e.input.is_empty());
            }
            for r in reports {
                h.report(r).unwrap();
            }
        }
    }
    #[tokio::test]
    async fn fast_same_device_resumes_without_popup_and_duplicate_gesture_is_inert() {
        for usage in [0x1e, 0x1f, 0x26] {
            let (mut h, _, _, mut surface, _) = fixture();
            let mut worker =
                HostWorker::new_coordinated(Trace::default(), [Input::key(0x45)]).unwrap();
            worker.enable_selector().unwrap();
            let mut capture = CaptureState::default();
            worker.physical(1, PhysicalInput::Down(Input::key(0x45)), 1);
            worker.physical(1, PhysicalInput::Down(Input::key(usage)), 20);
            let intents = worker.take_selector_intents();
            assert_eq!(intents.len(), 1);
            let i = intents[0];
            for _ in 0..2 {
                h.report(CaptureReport::Selector {
                    activation: i.activation,
                    gesture: i.gesture,
                    action: i.action,
                })
                .unwrap();
            }
            assert!(surface.try_recv().is_err());
            assert_eq!(h.controls.len(), 1);
            pump(&mut h, &mut worker, &mut capture, 21);
            assert!(!worker.capture_held());
            worker.physical(1, PhysicalInput::Up(Input::key(usage)), 22);
            worker.physical(1, PhysicalInput::Up(Input::key(0x45)), 23);
            assert!(worker.backend().changes.is_empty());
            assert_eq!(h.coordinator.focused().unwrap().target(), Destination::Host);
        }
    }

    #[tokio::test]
    async fn popup_loss_releases_only_its_capture_gate_and_stale_selection_is_inert() {
        let (mut h, host, _, mut surface, _bulk) = fixture();
        let mut worker = HostWorker::new_coordinated(Trace::default(), [Input::key(0x45)]).unwrap();
        worker.enable_selector().unwrap();
        let mut capture = CaptureState::default();
        worker.physical(1, PhysicalInput::Down(Input::key(0x45)), 1);
        worker.tick(301);
        report_intents(&mut h, &mut worker);
        let InteractionControl::Menu { id, scope, .. } = surface.try_recv().unwrap() else {
            panic!("Expected menu");
        };
        h.ui_control(ControlEvent::Packet {
            origin: host.clone(),
            generation: 1,
            packet: InteractionControl::MenuReady { id, scope },
        })
        .unwrap();
        pump(&mut h, &mut worker, &mut capture, 302);
        assert!(worker.capture_held());
        h.ui_control(ControlEvent::Lost {
            origin: host.clone(),
            generation: 1,
        })
        .unwrap();
        pump(&mut h, &mut worker, &mut capture, 303);
        assert!(!worker.capture_held());
        assert_eq!(h.coordinator.focused().unwrap().target(), Destination::Host);
        h.ui_control(ControlEvent::Packet {
            origin: host,
            generation: 1,
            packet: InteractionControl::MenuSelected {
                id,
                scope,
                target: DeviceTarget::Host,
            },
        })
        .unwrap();
        assert!(h.controls.is_empty());
        assert!(worker.backend().changes.is_empty());
    }
    #[tokio::test]
    async fn paste_freezes_destination_before_resuming_and_uses_one_guarded_balanced_action() {
        let (mut h, host, peer, mut surface, _bulk) = fixture();
        let mut worker = HostWorker::new_coordinated(Trace::default(), [Input::key(0x45)]).unwrap();
        worker.enable_selector().unwrap();
        worker.configure_paste_shortcut(Some(PasteShortcut {
            key: 0x45,
            modifiers: 1,
        }));
        let mut capture = CaptureState::default();
        worker.physical(1, PhysicalInput::Down(Input::key(0xe0)), 1);
        worker.physical(1, PhysicalInput::Down(Input::key(0x45)), 2);
        report_intents(&mut h, &mut worker);
        let InteractionControl::ClipboardOffer {
            transfer: id,
            scope,
            ..
        } = surface.try_recv().unwrap()
        else {
            panic!("Expected offer");
        };
        assert!(h.controls.is_empty());
        assert!(worker.capture_held());
        h.ui_control(ControlEvent::Packet {
            origin: host.clone(),
            generation: 1,
            packet: InteractionControl::ClipboardAccepted { id, scope },
        })
        .unwrap();
        pump(&mut h, &mut worker, &mut capture, 3);
        assert!(!worker.capture_held());
        for packet in [
            ClipboardData::Start {
                id,
                format: ClipboardFormat::Text,
                size: 0,
            },
            ClipboardData::End { id },
        ] {
            let effects =
                h.ui.as_mut()
                    .unwrap()
                    .router
                    .data(&peer, packet, 4)
                    .unwrap();
            h.ui_effects(effects).unwrap();
        }
        h.ui_control(ControlEvent::Packet {
            origin: host.clone(),
            generation: 1,
            packet: InteractionControl::ClipboardReady { id, scope },
        })
        .unwrap();
        h.ui_tick().unwrap();
        pump(&mut h, &mut worker, &mut capture, 5);
        assert_eq!(worker.backend().changes.len(), 2); // Prefix Ctrl balanced by modal opening.
        worker.physical(1, PhysicalInput::Up(Input::key(0x45)), 6);
        worker.physical(1, PhysicalInput::Up(Input::key(0xe0)), 7);
        h.ui.as_mut().unwrap().paste.as_mut().unwrap().next = Instant::now();
        h.ui_tick().unwrap();
        pump(&mut h, &mut worker, &mut capture, 8);
        assert_eq!(worker.backend().changes.len(), 6);
        assert!(worker.backend().held.is_empty());
        h.ui_control(ControlEvent::Packet {
            origin: host,
            generation: 1,
            packet: InteractionControl::ClipboardReady { id, scope },
        })
        .unwrap();
        h.ui_tick().unwrap();
        pump(&mut h, &mut worker, &mut capture, 9);
        assert_eq!(worker.backend().changes.len(), 6);
        assert!(
            matches!(surface.try_recv().unwrap(), InteractionControl::ClipboardDone { id: completed, .. } if completed == id)
        );

        // A destination can revoke readiness while the physical source still
        // holds its shortcut. The router has already consumed ClipboardReady;
        // cancellation must also retire the pending native paste request.
        worker.physical(1, PhysicalInput::Down(Input::key(0xe0)), 10);
        worker.physical(1, PhysicalInput::Down(Input::key(0x45)), 11);
        report_intents(&mut h, &mut worker);
        let InteractionControl::ClipboardOffer {
            transfer: second,
            scope,
            ..
        } = surface.try_recv().unwrap()
        else {
            panic!("Expected second offer");
        };
        let host = h.ui.as_ref().unwrap().host.clone();
        h.ui_control(ControlEvent::Packet {
            origin: host.clone(),
            generation: 1,
            packet: InteractionControl::ClipboardAccepted { id: second, scope },
        })
        .unwrap();
        pump(&mut h, &mut worker, &mut capture, 12);
        for packet in [
            ClipboardData::Start {
                id: second,
                format: ClipboardFormat::Text,
                size: 0,
            },
            ClipboardData::End { id: second },
        ] {
            let effects =
                h.ui.as_mut()
                    .unwrap()
                    .router
                    .data(&peer, packet, 13)
                    .unwrap();
            h.ui_effects(effects).unwrap();
        }
        h.ui_control(ControlEvent::Packet {
            origin: host.clone(),
            generation: 1,
            packet: InteractionControl::ClipboardReady { id: second, scope },
        })
        .unwrap();
        h.ui_tick().unwrap();
        pump(&mut h, &mut worker, &mut capture, 14);
        h.ui_control(ControlEvent::Packet {
            origin: host,
            generation: 1,
            packet: InteractionControl::ClipboardCancel { id: second },
        })
        .unwrap();
        worker.physical(1, PhysicalInput::Up(Input::key(0x45)), 15);
        worker.physical(1, PhysicalInput::Up(Input::key(0xe0)), 16);
        h.ui_tick().unwrap();
        pump(&mut h, &mut worker, &mut capture, 17);
        assert!(h.ui.as_ref().unwrap().paste.is_none());
        assert_eq!(worker.backend().changes.len(), 8); // Only the second balanced Ctrl prefix.
    }
    #[tokio::test]
    async fn failed_source_clipboard_read_releases_the_unaccepted_modal() {
        let (mut h, _, peer, mut surface, _bulk) = fixture();
        let mut worker = HostWorker::new_coordinated(Trace::default(), [Input::key(0x45)]).unwrap();
        worker.enable_selector().unwrap();
        worker.configure_paste_shortcut(Some(PasteShortcut {
            key: 0x45,
            modifiers: 1,
        }));
        let mut capture = CaptureState::default();
        worker.physical(1, PhysicalInput::Down(Input::key(0xe0)), 1);
        worker.physical(1, PhysicalInput::Down(Input::key(0x45)), 2);
        report_intents(&mut h, &mut worker);
        let InteractionControl::ClipboardOffer { transfer: id, .. } = surface.try_recv().unwrap()
        else {
            panic!("Expected offer");
        };
        let effects =
            h.ui.as_mut()
                .unwrap()
                .router
                .data(&peer, ClipboardData::Error { id }, 3)
                .unwrap();
        h.ui_effects(effects).unwrap();
        pump(&mut h, &mut worker, &mut capture, 4);
        assert!(!worker.capture_held());
        assert!(h.ui.as_ref().unwrap().paste.is_none());
        assert_eq!(worker.backend().changes.len(), 2);
        assert!(worker.backend().held.is_empty());
    }
}
