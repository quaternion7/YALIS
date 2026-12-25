//! Host-owned optional UI/clipboard policy. Callers supply authenticated slots;
//! this module cannot enroll a peer, inject input or renew any input lease.
use std::io;
use yalis_wire::interaction::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InteractionOrigin {
    pub target: DeviceTarget,
    /// Exact authenticated connection incarnation, never an address or index.
    pub connection: [u8; 16],
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InteractionDevice {
    pub origin: InteractionOrigin,
    pub label: String,
    pub ready: bool,
    pub capabilities: UiCapabilities,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InteractionEffect {
    Control {
        to: InteractionOrigin,
        packet: InteractionControl,
    },
    FileSaved {
        id: u64,
    },
    Data {
        to: InteractionOrigin,
        packet: ClipboardData,
    },
    Paste {
        id: u64,
        scope: InteractionScope,
    },
    Select {
        scope: InteractionScope,
        target: DeviceTarget,
    },
    MenuReady {
        id: u64,
        scope: InteractionScope,
    },
    Resume {
        scope: InteractionScope,
    },
    RetryMenu {
        id: u64,
        scope: InteractionScope,
    },
}
struct Menu {
    id: u64,
    owner: InteractionOrigin,
    scope: InteractionScope,
    kind: MenuKind,
    request: Option<u64>,
    opened: u64,
    ready: bool,
}
struct Transfer {
    id: u64,
    source: InteractionOrigin,
    destination: InteractionOrigin,
    scope: InteractionScope,
    opened: u64,
    formats: Vec<ClipboardFormat>,
    declared: Option<usize>,
    offered_size: Option<u64>,
    choice: Option<bool>,
    received: usize,
    delivered: bool,
    accepted: bool,
}
pub struct InteractionRouter {
    scope: InteractionScope,
    devices: Vec<InteractionDevice>,
    focused: Option<InteractionOrigin>,
    next: u64,
    menu: Option<Menu>,
    transfer: Option<Transfer>,
    // Monotonic per live UI owner; new connection incarnations reset this table.
    requests: Vec<(InteractionOrigin, u64)>,
    edge_requests: Vec<(InteractionOrigin, InteractionScope, u64)>,
    edge_updates: Vec<(InteractionOrigin, u64, bool)>,
}
impl InteractionRouter {
    pub fn new(run: [u8; 16]) -> io::Result<Self> {
        let scope = InteractionScope {
            run,
            revision: 1,
            selection: 0,
        };
        scope.validate()?;
        Ok(Self {
            scope,
            devices: Vec::new(),
            focused: None,
            next: 0,
            menu: None,
            transfer: None,
            requests: Vec::new(),
            edge_requests: Vec::new(),
            edge_updates: Vec::new(),
        })
    }
    fn id(&mut self) -> io::Result<u64> {
        self.next = self
            .next
            .checked_add(1)
            .filter(|n| *n < u64::MAX)
            .ok_or_else(|| bad("Interaction identity exhausted"))?;
        Ok(self.next)
    }
    fn current(&self, origin: &InteractionOrigin) -> Option<&InteractionDevice> {
        self.devices.iter().find(|d| &d.origin == origin)
    }
    pub fn scope(&self) -> InteractionScope {
        self.scope
    }
    /// Stable order comes only from host settings. Every revision invalidates
    /// old UI/transfer scope; connection arrival alone never changes focus.
    pub fn synchronize(
        &mut self,
        devices: Vec<InteractionDevice>,
        focused: Option<InteractionOrigin>,
        selection: u64,
    ) -> io::Result<Vec<InteractionEffect>> {
        let receiver = devices
            .iter()
            .find(|d| d.origin.target == DeviceTarget::Host)
            .ok_or_else(|| bad("Host missing from interaction roster"))?
            .origin
            .clone();
        let roster = DeviceRoster {
            scope: InteractionScope {
                selection,
                ..self.scope
            },
            receiver: receiver.target,
            focused: focused.as_ref().map(|o| o.target.clone()),
            entries: devices.iter().map(entry).collect(),
        };
        roster.validate()?;
        if devices.iter().any(|d| d.origin.connection == [0; 16])
            || focused
                .as_ref()
                .is_some_and(|o| !devices.iter().any(|d| d.ready && &d.origin == o))
        {
            return Err(bad("Unknown interaction connection or focus"));
        }
        if self.devices == devices && self.focused == focused && self.scope.selection == selection {
            return Ok(Vec::new());
        }
        let mut effects = self.cancel();
        self.scope.revision = self
            .scope
            .revision
            .checked_add(1)
            .filter(|n| *n < u64::MAX)
            .ok_or_else(|| bad("Roster revision exhausted"))?;
        self.scope.selection = selection;
        self.edge_requests.clear();
        self.edge_updates.retain(|(origin, _, _)| {
            devices
                .iter()
                .any(|d| d.ready && d.origin == *origin && d.capabilities.edges.is_some())
        });
        self.devices = devices;
        self.focused = focused;
        self.requests
            .retain(|(o, _)| self.devices.iter().any(|d| &d.origin == o));
        for d in &self.devices {
            effects.push(control(
                &d.origin,
                InteractionControl::Roster {
                    roster: self.roster(&d.origin)?,
                },
            ));
        }
        Ok(effects)
    }
    pub fn roster(&self, origin: &InteractionOrigin) -> io::Result<DeviceRoster> {
        if self.current(origin).is_none() {
            return Err(bad("Retired interaction connection"));
        }
        let mut roster = DeviceRoster {
            scope: self.scope,
            receiver: origin.target.clone(),
            focused: self.focused.as_ref().map(|o| o.target.clone()),
            entries: self.devices.iter().map(entry).collect(),
        };
        if self
            .current(origin)
            .is_none_or(|d| d.capabilities.edges.is_none())
        {
            for e in &mut roster.entries {
                e.capabilities.edges = None;
            }
        }
        Ok(roster)
    }
    /// The source chooses an exact live origin once; retries carry desired state.
    pub fn capture_edges(&mut self) -> io::Result<Vec<InteractionEffect>> {
        let Some(origin) = self.focused.clone() else {
            return Ok(Vec::new());
        };
        let Some(enabled) = self
            .current(&origin)
            .and_then(|d| d.capabilities.edges)
            .map(|e| e.enabled)
        else {
            return Ok(Vec::new());
        };
        let previous = self
            .edge_updates
            .iter()
            .rev()
            .find(|(o, _, _)| *o == origin)
            .map_or(enabled, |(_, _, desired)| *desired);
        let id = self.id()?;
        self.edge_updates.retain(|(o, _, _)| *o != origin);
        self.edge_updates.push((origin.clone(), id, !previous));
        Ok(vec![control(
            &origin,
            InteractionControl::SetEdges {
                id,
                enabled: !previous,
            },
        )])
    }
    pub fn pending_edges(&self, origin: &InteractionOrigin, id: u64) -> bool {
        self.edge_updates
            .iter()
            .any(|(o, n, _)| o == origin && *n == id)
    }
    fn eligible(&self, target: &DeviceTarget, kind: MenuKind) -> bool {
        let Some(d) = self
            .devices
            .iter()
            .find(|d| &d.origin.target == target && d.ready)
        else {
            return false;
        };
        match kind {
            MenuKind::Devices => true,
            MenuKind::ClipboardSources => self.focused.as_ref().is_some_and(|owner| {
                &d.origin != owner
                    && self
                        .current(owner)
                        .is_some_and(|dest| !formats(d.capabilities, dest.capabilities).is_empty())
            }),
        }
    }
    pub fn open_devices(
        &mut self,
        selected: Option<DeviceTarget>,
        now: u64,
    ) -> io::Result<Vec<InteractionEffect>> {
        self.open(MenuKind::Devices, selected, None, now)
    }
    /// Capture already deduplicates gesture tokens. Keep its counter separate
    /// from UI request identities, which have their own connection-local order.
    pub fn capture_paste(&mut self, request: u64, now: u64) -> io::Result<Vec<InteractionEffect>> {
        let Some(origin) = self.focused.clone() else {
            return Ok(Vec::new());
        };
        self.request_paste(origin, request, now)
    }
    fn request_paste(
        &mut self,
        origin: InteractionOrigin,
        id: u64,
        now: u64,
    ) -> io::Result<Vec<InteractionEffect>> {
        let sources: Vec<_> = self
            .devices
            .iter()
            .filter(|d| self.eligible(&d.origin.target, MenuKind::ClipboardSources))
            .map(|d| d.origin.target.clone())
            .collect();
        if sources.len() == 1 {
            return self.begin_transfer(origin, id, sources[0].clone(), now);
        }
        if sources.is_empty()
            || !self
                .current(&origin)
                .is_some_and(|d| d.capabilities.selector)
        {
            return Ok(vec![control(
                &origin,
                InteractionControl::PasteUnavailable { request: id },
            )]);
        }
        self.open(MenuKind::ClipboardSources, None, Some(id), now)
    }
    fn open(
        &mut self,
        kind: MenuKind,
        selected: Option<DeviceTarget>,
        request: Option<u64>,
        now: u64,
    ) -> io::Result<Vec<InteractionEffect>> {
        let Some(owner) = self.focused.clone() else {
            return Ok(vec![InteractionEffect::Resume { scope: self.scope }]);
        };
        if !self
            .current(&owner)
            .is_some_and(|d| d.capabilities.selector)
        {
            return Ok(vec![InteractionEffect::Resume { scope: self.scope }]);
        }
        let mut effects = self.cancel_menu();
        let id = self.id()?;
        let selected = selected.filter(|t| self.eligible(t, kind)).or_else(|| {
            self.devices
                .iter()
                .find(|d| self.eligible(&d.origin.target, kind))
                .map(|d| d.origin.target.clone())
        });
        let mut roster = self.roster(&owner)?;
        if kind == MenuKind::ClipboardSources {
            for e in &mut roster.entries {
                e.ready = self.eligible(&e.target, kind);
            }
        }
        self.menu = Some(Menu {
            id,
            owner: owner.clone(),
            scope: self.scope,
            kind,
            request,
            opened: now,
            ready: false,
        });
        effects.push(control(
            &owner,
            InteractionControl::Menu {
                id,
                scope: self.scope,
                action: MenuAction::Open {
                    kind,
                    roster,
                    selected,
                },
            },
        ));
        Ok(effects)
    }
    pub fn menu_command(&mut self, action: MenuAction) -> Vec<InteractionEffect> {
        self.menu
            .as_ref()
            .map(|m| {
                vec![control(
                    &m.owner,
                    InteractionControl::Menu {
                        id: m.id,
                        scope: m.scope,
                        action,
                    },
                )]
            })
            .unwrap_or_default()
    }
    pub fn choose_index(&mut self, index: usize, now: u64) -> io::Result<Vec<InteractionEffect>> {
        let Some(menu) = &self.menu else {
            return Ok(Vec::new());
        };
        let retry = InteractionEffect::RetryMenu {
            id: menu.id,
            scope: menu.scope,
        };
        let Some(target) = self
            .devices
            .get(index)
            .filter(|_| index < 9)
            .map(|d| d.origin.target.clone())
        else {
            return Ok(vec![retry]);
        };
        if !self.eligible(&target, menu.kind) {
            return Ok(vec![retry]);
        }
        let packet = InteractionControl::MenuSelected {
            id: menu.id,
            scope: menu.scope,
            target,
        };
        self.control(menu.owner.clone(), packet, now)
    }
    /// Source-authorized shortcut chord; no surface or menu readiness required.
    pub fn fast_choose(&self, index: usize) -> Vec<InteractionEffect> {
        let scope = self.scope;
        match self.devices.get(index).filter(|d| index < 9 && d.ready) {
            Some(device)
                if self
                    .focused
                    .as_ref()
                    .is_some_and(|o| o.target != device.origin.target) =>
            {
                vec![InteractionEffect::Select {
                    scope,
                    target: device.origin.target.clone(),
                }]
            }
            _ => vec![InteractionEffect::Resume { scope }],
        }
    }
    pub fn accept_edge(
        &mut self,
        origin: &InteractionOrigin,
        id: u64,
        scope: InteractionScope,
        target: &DeviceTarget,
    ) -> bool {
        if self.edge_updates.iter().any(|(o, _, _)| o == origin)
            || self
                .current(origin)
                .is_some_and(|d| d.capabilities.edges.is_some_and(|e| !e.enabled))
            || scope != self.scope
            || self.focused.as_ref() != Some(origin)
            || &origin.target == target
            || !self.eligible(target, MenuKind::Devices)
            || self
                .edge_requests
                .iter()
                .any(|r| r == &(origin.clone(), scope, id))
        {
            return false;
        }
        if self.edge_requests.len() == 32 {
            self.edge_requests.remove(0);
        }
        self.edge_requests.push((origin.clone(), scope, id));
        true
    }
    pub fn control(
        &mut self,
        origin: InteractionOrigin,
        packet: InteractionControl,
        now: u64,
    ) -> io::Result<Vec<InteractionEffect>> {
        packet.validate()?;
        if self.current(&origin).is_none() {
            return Ok(Vec::new());
        }
        match packet {
            InteractionControl::EdgesApplied { id, enabled } => {
                if !self.pending_edges(&origin, id) {
                    return Ok(Vec::new());
                }
                self.edge_updates
                    .retain(|(o, n, _)| o != &origin || *n != id);
                let mut devices = self.devices.clone();
                if let Some(state) = devices
                    .iter_mut()
                    .find(|d| d.origin == origin)
                    .and_then(|d| d.capabilities.edges.as_mut())
                {
                    state.enabled = enabled;
                }
                return self.synchronize(devices, self.focused.clone(), self.scope.selection);
            }
            InteractionControl::Capabilities { capabilities } => {
                let mut devices = self.devices.clone();
                devices
                    .iter_mut()
                    .find(|d| d.origin == origin)
                    .unwrap()
                    .capabilities = capabilities;
                return self.synchronize(devices, self.focused.clone(), self.scope.selection);
            }
            InteractionControl::MenuReady { id, scope } => {
                if let Some(m) = &mut self.menu
                    && m.id == id
                    && m.scope == scope
                    && m.owner == origin
                    && !m.ready
                {
                    m.ready = true;
                    return Ok(vec![InteractionEffect::MenuReady { id, scope }]);
                }
            }
            InteractionControl::MenuSelected { id, scope, target } => {
                let Some(m) = &self.menu else {
                    return Ok(Vec::new());
                };
                if m.id != id
                    || m.scope != scope
                    || m.owner != origin
                    || !self.eligible(&target, m.kind)
                {
                    return Ok(Vec::new());
                }
                let kind = m.kind;
                let request = m.request.unwrap_or(id);
                let mut effects = self.cancel_menu();
                match kind {
                    MenuKind::Devices => effects.push(if origin.target == target {
                        InteractionEffect::Resume { scope }
                    } else {
                        InteractionEffect::Select { scope, target }
                    }),
                    MenuKind::ClipboardSources => {
                        effects.extend(self.begin_transfer(origin, request, target, now)?)
                    }
                }
                return Ok(effects);
            }
            InteractionControl::MenuCancelled { id, scope } => {
                if self
                    .menu
                    .as_ref()
                    .is_some_and(|m| m.id == id && m.scope == scope && m.owner == origin)
                {
                    let mut effects = self.cancel_menu();
                    effects.push(InteractionEffect::Resume { scope });
                    return Ok(effects);
                }
            }
            InteractionControl::RequestPaste { id, scope } => {
                if !self.accept_request(&origin, id, scope) {
                    return Ok(Vec::new());
                }
                return self.request_paste(origin, id, now);
            }
            InteractionControl::Paste { id, scope, source } => {
                if !self.accept_request(&origin, id, scope) {
                    return Ok(Vec::new());
                }
                return self.begin_transfer(origin, id, source, now);
            }
            InteractionControl::ClipboardAccepted { id, scope } => {
                if let Some(t) = &mut self.transfer
                    && t.id == id
                    && t.scope == scope
                    && scope == self.scope
                    && t.destination == origin
                    && self.focused.as_ref() == Some(&origin)
                    && !t.accepted
                    && now.saturating_sub(t.opened) < 20_000
                {
                    t.accepted = true;
                    return Ok(vec![InteractionEffect::Resume { scope }]);
                }
            }
            InteractionControl::FileChoice { id, copy } => {
                if let Some(t) = &mut self.transfer
                    && t.id == id
                    && t.destination == origin
                    && t.accepted
                    && t.scope == self.scope
                    && self.focused.as_ref() == Some(&origin)
                    && t.choice.is_none()
                    && t.offered_size
                        .is_some_and(|size| !copy || size <= FILE_BYTES as u64)
                    && now.saturating_sub(t.opened) < FILE_CHOICE_MS
                {
                    t.choice = Some(copy);
                    t.opened = now;
                    return Ok(vec![control(
                        &t.source,
                        InteractionControl::FileChoice { id, copy },
                    )]);
                }
            }
            InteractionControl::FileSaved { id, scope } => {
                if self.transfer.as_ref().is_some_and(|t| {
                    t.id == id
                        && t.scope == scope
                        && t.destination == origin
                        && t.choice == Some(true)
                        && t.delivered
                }) {
                    self.transfer = None;
                    return Ok(vec![InteractionEffect::FileSaved { id }]);
                }
            }
            InteractionControl::ClipboardReady { id, scope } => {
                if self.transfer.as_ref().is_some_and(|t| {
                    t.id == id
                        && t.scope == scope
                        && scope == self.scope
                        && t.destination == origin
                        && self.focused.as_ref() == Some(&origin)
                        && t.choice != Some(true)
                        && t.delivered
                        && t.accepted
                        && now.saturating_sub(t.opened) < 20_000
                }) {
                    self.transfer = None;
                    return Ok(vec![InteractionEffect::Paste { id, scope }]);
                }
            }
            InteractionControl::ClipboardCancel { id } => {
                if self
                    .transfer
                    .as_ref()
                    .is_some_and(|t| t.id == id && (t.source == origin || t.destination == origin))
                {
                    return Ok(self.cancel_transfer());
                }
            }
            _ => return Err(bad("Invalid interaction message direction")),
        }
        Ok(Vec::new())
    }
    fn accept_request(
        &mut self,
        origin: &InteractionOrigin,
        id: u64,
        scope: InteractionScope,
    ) -> bool {
        if scope != self.scope
            || self.focused.as_ref() != Some(origin)
            || self
                .requests
                .iter()
                .any(|(o, last)| o == origin && id <= *last)
        {
            return false;
        }
        self.requests.retain(|(o, _)| o != origin);
        self.requests.push((origin.clone(), id));
        true
    }
    fn begin_transfer(
        &mut self,
        destination: InteractionOrigin,
        request: u64,
        source: DeviceTarget,
        now: u64,
    ) -> io::Result<Vec<InteractionEffect>> {
        if self.focused.as_ref() != Some(&destination)
            || !self.eligible(&source, MenuKind::ClipboardSources)
        {
            return Ok(Vec::new());
        }
        let source = self
            .devices
            .iter()
            .find(|d| d.origin.target == source)
            .unwrap();
        let formats = formats(
            source.capabilities,
            self.current(&destination).unwrap().capabilities,
        );
        let source = source.origin.clone();
        let mut effects = self.cancel_transfer();
        let id = self.id()?;
        self.transfer = Some(Transfer {
            id,
            source: source.clone(),
            destination: destination.clone(),
            scope: self.scope,
            opened: now,
            formats: formats.clone(),
            declared: None,
            offered_size: None,
            choice: None,
            received: 0,
            delivered: false,
            accepted: false,
        });
        effects.push(control(
            &destination,
            InteractionControl::ClipboardOffer {
                request,
                transfer: id,
                scope: self.scope,
                source: source.target.clone(),
            },
        ));
        effects.push(control(
            &source,
            InteractionControl::ClipboardRead { id, formats },
        ));
        Ok(effects)
    }
    pub fn data(
        &mut self,
        origin: &InteractionOrigin,
        packet: ClipboardData,
        now: u64,
    ) -> io::Result<Vec<InteractionEffect>> {
        packet.validate()?;
        let Some(t) = &mut self.transfer else {
            return Ok(Vec::new());
        };
        if &t.source != origin || t.id != packet.id() || t.delivered {
            return Ok(Vec::new());
        }
        if matches!(packet, ClipboardData::Error { .. }) {
            return Ok(self.cancel_transfer());
        }
        if t.scope != self.scope
            || self.focused.as_ref() != Some(&t.destination)
            || now.saturating_sub(t.opened)
                >= if t.offered_size.is_some() && t.choice.is_none() {
                    FILE_CHOICE_MS
                } else {
                    20_000
                }
        {
            return Ok(self.cancel_transfer());
        }
        let valid = match &packet {
            ClipboardData::FileOffer { size, .. }
                if t.formats.contains(&ClipboardFormat::File)
                    && t.offered_size.is_none()
                    && t.declared.is_none() =>
            {
                t.offered_size = Some(*size);
                true
            }
            ClipboardData::Start { format, size, .. }
                if t.declared.is_none()
                    && t.formats.contains(format)
                    && match t.choice {
                        Some(true) => {
                            *format == ClipboardFormat::File && t.offered_size == Some(*size as u64)
                        }
                        Some(false) => *format == ClipboardFormat::Text,
                        None => t.offered_size.is_none() && *format != ClipboardFormat::File,
                    } =>
            {
                t.declared = Some(*size);
                true
            }
            ClipboardData::Chunk { offset, data, .. } if t.declared.is_some() => {
                use base64::{Engine, engine::general_purpose::STANDARD};
                let length = STANDARD
                    .decode(data)
                    .map_err(|_| bad("Invalid clipboard chunk"))?
                    .len();
                if *offset != t.received || length > t.declared.unwrap().saturating_sub(t.received)
                {
                    false
                } else {
                    t.received += length;
                    true
                }
            }
            ClipboardData::End { .. } => t.declared == Some(t.received),
            _ => false,
        };
        if !valid {
            return Ok(self.cancel_transfer());
        }
        if t.offered_size.is_some() {
            t.opened = now;
        }
        let effect = InteractionEffect::Data {
            to: t.destination.clone(),
            packet: packet.clone(),
        };
        if matches!(packet, ClipboardData::End { .. }) {
            t.delivered = true;
        }
        Ok(vec![effect])
    }
    pub fn tick(&mut self, now: u64) -> Vec<InteractionEffect> {
        let mut effects = Vec::new();
        if self
            .menu
            .as_ref()
            .is_some_and(|m| now.saturating_sub(m.opened) >= if m.ready { 30_000 } else { 1500 })
        {
            let scope = self.menu.as_ref().unwrap().scope;
            effects.extend(self.cancel_menu());
            effects.push(InteractionEffect::Resume { scope });
        }
        if self.transfer.as_ref().is_some_and(|t| {
            now.saturating_sub(t.opened)
                >= if !t.accepted {
                    1_500
                } else if t.offered_size.is_some() && t.choice.is_none() {
                    FILE_CHOICE_MS
                } else {
                    20_000
                }
        }) {
            effects.extend(self.cancel_transfer());
        }
        effects
    }
    fn cancel_menu(&mut self) -> Vec<InteractionEffect> {
        self.menu
            .take()
            .map(|m| {
                vec![control(
                    &m.owner,
                    InteractionControl::Menu {
                        id: m.id,
                        scope: m.scope,
                        action: MenuAction::Close,
                    },
                )]
            })
            .unwrap_or_default()
    }
    pub fn cancel_clipboard(&mut self) -> Vec<InteractionEffect> {
        self.cancel_transfer()
    }
    fn cancel_transfer(&mut self) -> Vec<InteractionEffect> {
        self.transfer
            .take()
            .map(|t| {
                vec![
                    control(&t.source, InteractionControl::ClipboardCancel { id: t.id }),
                    control(
                        &t.destination,
                        InteractionControl::ClipboardCancel { id: t.id },
                    ),
                ]
            })
            .unwrap_or_default()
    }
    pub fn cancel(&mut self) -> Vec<InteractionEffect> {
        let menu_scope = self.menu.as_ref().map(|m| m.scope);
        let mut effects = self.cancel_menu();
        effects.extend(self.cancel_transfer());
        if let Some(scope) = menu_scope {
            effects.push(InteractionEffect::Resume { scope });
        }
        effects
    }
}
fn entry(d: &InteractionDevice) -> DeviceEntry {
    DeviceEntry {
        target: d.origin.target.clone(),
        label: d.label.clone(),
        ready: d.ready,
        capabilities: d.capabilities,
    }
}
fn formats(a: UiCapabilities, b: UiCapabilities) -> Vec<ClipboardFormat> {
    let mut formats = Vec::new();
    if a.text && b.text {
        formats.push(ClipboardFormat::Text);
    }
    if a.files && b.files && a.text && b.text {
        formats.push(ClipboardFormat::File);
    }
    if a.png && b.png {
        formats.push(ClipboardFormat::Png);
    }
    formats
}
fn control(to: &InteractionOrigin, packet: InteractionControl) -> InteractionEffect {
    InteractionEffect::Control {
        to: to.clone(),
        packet,
    }
}
fn bad(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (InteractionRouter, Vec<InteractionDevice>) {
        let caps = UiCapabilities {
            edges: None,
            selector: true,
            text: true,
            png: true,
            files: false,
            paste_shortcut: None,
        };
        let devices = (0..3)
            .map(|n| InteractionDevice {
                origin: InteractionOrigin {
                    target: if n == 0 {
                        DeviceTarget::Host
                    } else {
                        DeviceTarget::Peer(format!("{n:032x}"))
                    },
                    connection: [n + 1; 16],
                },
                label: format!("Device {n}"),
                ready: true,
                capabilities: caps,
            })
            .collect::<Vec<_>>();
        let mut router = InteractionRouter::new([7; 16]).unwrap();
        router
            .synchronize(devices.clone(), Some(devices[0].origin.clone()), 0)
            .unwrap();
        (router, devices)
    }
    fn menu(effects: &[InteractionEffect]) -> (u64, InteractionScope, MenuKind) {
        effects
            .iter()
            .find_map(|e| match e {
                InteractionEffect::Control {
                    packet:
                        InteractionControl::Menu {
                            id,
                            scope,
                            action: MenuAction::Open { kind, .. },
                        },
                    ..
                } => Some((*id, *scope, *kind)),
                _ => None,
            })
            .unwrap()
    }
    fn transfer(effects: &[InteractionEffect]) -> u64 {
        effects
            .iter()
            .find_map(|e| match e {
                InteractionEffect::Control {
                    packet: InteractionControl::ClipboardRead { id, .. },
                    ..
                } => Some(*id),
                _ => None,
            })
            .unwrap()
    }
    fn request(
        router: &mut InteractionRouter,
        owner: &InteractionOrigin,
        id: u64,
        source: DeviceTarget,
    ) -> Vec<InteractionEffect> {
        router
            .control(
                owner.clone(),
                InteractionControl::Paste {
                    id,
                    scope: router.scope(),
                    source,
                },
                0,
            )
            .unwrap()
    }
    #[test]
    fn fast_selection_needs_no_surface_and_keeps_unavailable_indices() {
        let (mut r, mut d) = fixture();
        for device in &mut d {
            device.capabilities.selector = false;
        }
        d[1].ready = false;
        r.synchronize(d.clone(), Some(d[0].origin.clone()), 0)
            .unwrap();
        for index in [0, 1, 9, usize::MAX] {
            assert_eq!(
                r.fast_choose(index),
                vec![InteractionEffect::Resume { scope: r.scope() }]
            );
        }
        assert_eq!(
            r.fast_choose(2),
            vec![InteractionEffect::Select {
                scope: r.scope(),
                target: d[2].origin.target.clone()
            }]
        );
    }
    #[test]
    fn targeted_edges_require_exact_focus_scope_and_connection_and_deduplicate() {
        let (mut r, d) = fixture();
        let scope = r.scope();
        let target = &d[2].origin.target;
        assert!(!r.accept_edge(&d[1].origin, 1, scope, target));
        let mut stale = d[0].origin.clone();
        stale.connection = [99; 16];
        assert!(!r.accept_edge(&stale, 1, scope, target));
        let mut old = scope;
        old.selection += 1;
        assert!(!r.accept_edge(&d[0].origin, 1, old, target));
        assert!(!r.accept_edge(&d[0].origin, 1, scope, &d[0].origin.target));
        assert!(r.accept_edge(&d[0].origin, 1, scope, target));
        assert!(!r.accept_edge(&d[0].origin, 1, scope, target));
        r.synchronize(d.clone(), Some(d[2].origin.clone()), 1)
            .unwrap();
        assert!(!r.accept_edge(&d[0].origin, 2, scope, target));
        assert!(r.accept_edge(&d[2].origin, 1, r.scope(), &d[0].origin.target));
    }
    #[test]
    fn edge_toggle_targets_exact_focus_blocks_pending_edges_and_rejects_stale_receipts() {
        let (mut r, mut d) = fixture();
        for device in &mut d {
            device.capabilities.edges = Some(EdgeControl {
                enabled: true,
                shortcut: None,
            });
        }
        r.synchronize(d.clone(), Some(d[1].origin.clone()), 1)
            .unwrap();
        let update = r.capture_edges().unwrap();
        let InteractionEffect::Control {
            to,
            packet: InteractionControl::SetEdges { id, enabled },
        } = &update[0]
        else {
            panic!("Expected exact state update");
        };
        let id = *id;
        assert_eq!(to, &d[1].origin);
        assert!(!enabled);
        assert!(!r.accept_edge(to, 1, r.scope(), &d[0].origin.target));
        assert!(
            r.control(
                d[0].origin.clone(),
                InteractionControl::EdgesApplied { id, enabled: false },
                0
            )
            .unwrap()
            .is_empty()
        );
        assert!(r.pending_edges(to, id));
        r.control(
            to.clone(),
            InteractionControl::EdgesApplied { id, enabled: false },
            0,
        )
        .unwrap();
        assert!(!r.pending_edges(to, id));
        assert!(!r.accept_edge(to, 2, r.scope(), &d[0].origin.target));
        let roster = r.roster(to).unwrap();
        assert!(roster.entries[0].capabilities.edges.unwrap().enabled);
        assert!(!roster.entries[1].capabilities.edges.unwrap().enabled);
        assert!(
            r.control(
                to.clone(),
                InteractionControl::EdgesApplied { id, enabled: false },
                0
            )
            .unwrap()
            .is_empty()
        );
        // Multiple physical presses alternate the pending desired state, not stale confirmed state.
        let first = r.capture_edges().unwrap();
        let second = r.capture_edges().unwrap();
        assert!(matches!(
            first[0],
            InteractionEffect::Control {
                packet: InteractionControl::SetEdges { enabled: true, .. },
                ..
            }
        ));
        let InteractionEffect::Control {
            packet:
                InteractionControl::SetEdges {
                    id: latest,
                    enabled: false,
                },
            ..
        } = second[0]
        else {
            panic!("Expected second desired state");
        };
        // A reconnected device is a new owner, even with the same stable device ID.
        d[1].origin.connection = [99; 16];
        r.synchronize(d.clone(), Some(d[1].origin.clone()), 2)
            .unwrap();
        assert!(
            r.control(
                to.clone(),
                InteractionControl::EdgesApplied {
                    id: latest,
                    enabled: false
                },
                0
            )
            .unwrap()
            .is_empty()
        );
        assert!(
            r.roster(&d[1].origin).unwrap().entries[1]
                .capabilities
                .edges
                .unwrap()
                .enabled
        );
    }
    #[test]
    fn optional_ui_replacement_retires_pending_toggle_without_blocking_future_edges() {
        let (mut r, mut d) = fixture();
        d[0].capabilities.edges = Some(EdgeControl {
            enabled: true,
            shortcut: None,
        });
        r.synchronize(d.clone(), Some(d[0].origin.clone()), 0)
            .unwrap();
        let effects = r.capture_edges().unwrap();
        let InteractionEffect::Control {
            packet: InteractionControl::SetEdges { id, .. },
            ..
        } = effects[0]
        else {
            panic!("Expected update");
        };
        assert!(r.pending_edges(&d[0].origin, id));
        // Optional UI detaches while the authenticated input link stays alive.
        d[0].capabilities.edges = None;
        r.synchronize(d.clone(), Some(d[0].origin.clone()), 0)
            .unwrap();
        assert!(!r.pending_edges(&d[0].origin, id));
        d[0].capabilities.edges = Some(EdgeControl {
            enabled: true,
            shortcut: None,
        });
        r.synchronize(d.clone(), Some(d[0].origin.clone()), 0)
            .unwrap();
        assert!(r.accept_edge(&d[0].origin, 1, r.scope(), &d[1].origin.target));
        assert!(
            r.control(
                d[0].origin.clone(),
                InteractionControl::EdgesApplied { id, enabled: false },
                0
            )
            .unwrap()
            .is_empty()
        );
        assert!(
            r.roster(&d[0].origin).unwrap().entries[0]
                .capabilities
                .edges
                .unwrap()
                .enabled
        );
    }
    #[test]
    fn menu_accepts_only_current_focused_connection_and_executes_selection_once() {
        let (mut r, d) = fixture();
        let effects = r.open_devices(Some(d[1].origin.target.clone()), 0).unwrap();
        let (id, scope, _) = menu(&effects);
        let choose = InteractionControl::MenuSelected {
            id,
            scope,
            target: d[2].origin.target.clone(),
        };
        assert!(
            r.control(d[1].origin.clone(), choose.clone(), 1)
                .unwrap()
                .is_empty()
        );
        let mut stale = scope;
        stale.selection += 1;
        assert!(
            r.control(
                d[0].origin.clone(),
                InteractionControl::MenuSelected {
                    id,
                    scope: stale,
                    target: d[2].origin.target.clone()
                },
                1
            )
            .unwrap()
            .is_empty()
        );
        let effects = r.control(d[0].origin.clone(), choose.clone(), 2).unwrap();
        assert!(effects.contains(&InteractionEffect::Select {
            scope,
            target: d[2].origin.target.clone()
        }));
        assert!(
            r.control(d[0].origin.clone(), choose, 3)
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn missing_ui_or_readiness_timeout_resumes_but_does_not_select() {
        let (mut r, mut d) = fixture();
        d[0].capabilities.selector = false;
        r.synchronize(d.clone(), Some(d[0].origin.clone()), 0)
            .unwrap();
        assert_eq!(
            r.open_devices(None, 0).unwrap(),
            vec![InteractionEffect::Resume { scope: r.scope() }]
        );
        d[0].capabilities.selector = true;
        r.synchronize(d.clone(), Some(d[0].origin.clone()), 0)
            .unwrap();
        let (id, scope, _) = menu(&r.open_devices(None, 0).unwrap());
        assert!(r.tick(1499).is_empty());
        assert_eq!(
            r.control(
                d[0].origin.clone(),
                InteractionControl::MenuReady { id, scope },
                1499
            )
            .unwrap(),
            vec![InteractionEffect::MenuReady { id, scope }]
        );
        assert!(r.tick(1500).is_empty());
        assert!(
            r.tick(30_000)
                .contains(&InteractionEffect::Resume { scope })
        );
        assert!(r.tick(30_001).is_empty());
    }
    #[test]
    fn unavailable_numbers_keep_the_same_menu_and_request_capture_retry() {
        let (mut r, mut d) = fixture();
        d[1].ready = false;
        r.synchronize(d.clone(), Some(d[0].origin.clone()), 0)
            .unwrap();
        let (id, scope, _) = menu(&r.open_devices(None, 0).unwrap());
        for index in [1, 9, 99] {
            assert_eq!(
                r.choose_index(index, 1).unwrap(),
                vec![InteractionEffect::RetryMenu { id, scope }]
            );
        }
        assert!(
            r.choose_index(2, 2)
                .unwrap()
                .contains(&InteractionEffect::Select {
                    scope,
                    target: d[2].origin.target.clone()
                })
        );
    }
    #[test]
    fn clipboard_direct_with_one_picker_with_several_keeps_request_identity() {
        let (mut r, mut d) = fixture();
        let scope = r.scope();
        let effects = r
            .control(
                d[0].origin.clone(),
                InteractionControl::RequestPaste { id: 42, scope },
                0,
            )
            .unwrap();
        let (menu_id, menu_scope, kind) = menu(&effects);
        assert_eq!(kind, MenuKind::ClipboardSources);
        let effects = r
            .control(
                d[0].origin.clone(),
                InteractionControl::MenuSelected {
                    id: menu_id,
                    scope: menu_scope,
                    target: d[1].origin.target.clone(),
                },
                1,
            )
            .unwrap();
        assert!(effects.iter().any(|e| matches!(
            e,
            InteractionEffect::Control {
                packet: InteractionControl::ClipboardOffer { request: 42, .. },
                ..
            }
        )));
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, InteractionEffect::Select { .. }))
        );
        d[2].ready = false;
        r.synchronize(d.clone(), Some(d[0].origin.clone()), 0)
            .unwrap();
        let effects = r
            .control(
                d[0].origin.clone(),
                InteractionControl::RequestPaste {
                    id: 43,
                    scope: r.scope(),
                },
                2,
            )
            .unwrap();
        transfer(&effects);
        assert!(!effects.iter().any(|e| matches!(
            e,
            InteractionEffect::Control {
                packet: InteractionControl::Menu { .. },
                ..
            }
        )));
    }
    #[test]
    fn clipboard_relay_rejects_wrong_source_duplicate_request_and_reordered_chunks() {
        let (mut r, d) = fixture();
        let owner = &d[0].origin;
        let effects = request(&mut r, owner, 42, d[1].origin.target.clone());
        let id = transfer(&effects);
        assert!(request(&mut r, owner, 42, d[1].origin.target.clone()).is_empty());
        let start = ClipboardData::Start {
            id,
            format: ClipboardFormat::Text,
            size: 3,
        };
        assert!(r.data(&d[2].origin, start.clone(), 0).unwrap().is_empty());
        assert_eq!(r.data(&d[1].origin, start, 1).unwrap().len(), 1);
        let cancelled = r
            .data(
                &d[1].origin,
                ClipboardData::Chunk {
                    id,
                    offset: 1,
                    data: "YWJj".into(),
                },
                2,
            )
            .unwrap();
        assert_eq!(cancelled.len(), 2);
        assert!(cancelled.iter().all(|e| matches!(
            e,
            InteractionEffect::Control {
                packet: InteractionControl::ClipboardCancel { .. },
                ..
            }
        )));
        assert!(
            r.data(&d[1].origin, ClipboardData::End { id }, 3)
                .unwrap()
                .is_empty()
        );
        let effects = request(&mut r, owner, 43, d[1].origin.target.clone());
        let id = transfer(&effects);
        for packet in [
            ClipboardData::Start {
                id,
                format: ClipboardFormat::Text,
                size: 3,
            },
            ClipboardData::Chunk {
                id,
                offset: 0,
                data: "YWJj".into(),
            },
            ClipboardData::End { id },
        ] {
            assert_eq!(
                r.data(&d[1].origin, packet.clone(), 4).unwrap(),
                vec![InteractionEffect::Data {
                    to: owner.clone(),
                    packet
                }]
            );
        }
        assert!(
            r.data(&d[1].origin, ClipboardData::End { id }, 5)
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn connection_replacement_and_focus_change_cancel_frozen_transfer_and_menu() {
        let (mut r, mut d) = fixture();
        let old = d[1].origin.clone();
        let old_scope = r.scope();
        let effects = request(&mut r, &d[0].origin, 42, old.target.clone());
        let id = transfer(&effects);
        r.open_devices(None, 0).unwrap();
        d[1].origin.connection = [99; 16];
        let effects = r
            .synchronize(d.clone(), Some(d[2].origin.clone()), 1)
            .unwrap();
        assert!(effects.contains(&InteractionEffect::Resume { scope: old_scope }));
        assert!(effects.iter().any(|e|matches!(e,InteractionEffect::Control {to,packet:InteractionControl::ClipboardCancel{..}} if to==&old)));
        assert!(
            r.data(
                &old,
                ClipboardData::Start {
                    id,
                    format: ClipboardFormat::Text,
                    size: 0
                },
                1
            )
            .unwrap()
            .is_empty()
        );
        assert!(
            r.control(
                d[0].origin.clone(),
                InteractionControl::RequestPaste {
                    id: 43,
                    scope: old_scope
                },
                1
            )
            .unwrap()
            .is_empty()
        );
        assert!(r.roster(&old).is_err());
    }
    #[test]
    fn clipboard_write_receipt_authorizes_one_paste_only_on_the_same_focused_destination() {
        let (mut r, d) = fixture();
        let owner = &d[0].origin;
        let effects = request(&mut r, owner, 42, d[1].origin.target.clone());
        let id = transfer(&effects);
        let scope = r.scope();
        let receipt = InteractionControl::ClipboardReady { id, scope };
        assert!(
            r.control(owner.clone(), receipt.clone(), 0)
                .unwrap()
                .is_empty()
        );
        let accept = InteractionControl::ClipboardAccepted { id, scope };
        assert!(
            r.control(d[1].origin.clone(), accept.clone(), 0)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            r.control(owner.clone(), accept.clone(), 0).unwrap(),
            vec![InteractionEffect::Resume { scope }]
        );
        assert!(r.control(owner.clone(), accept, 0).unwrap().is_empty());
        for packet in [
            ClipboardData::Start {
                id,
                format: ClipboardFormat::Text,
                size: 0,
            },
            ClipboardData::End { id },
        ] {
            r.data(&d[1].origin, packet, 1).unwrap();
        }
        assert!(
            r.control(d[1].origin.clone(), receipt.clone(), 2)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            r.control(owner.clone(), receipt.clone(), 2).unwrap(),
            vec![InteractionEffect::Paste { id, scope }]
        );
        assert!(r.control(owner.clone(), receipt, 3).unwrap().is_empty());
    }
    #[test]
    fn file_offer_waits_for_focused_recipient_and_never_synthesizes_paste_after_save() {
        let (mut r, mut devices) = fixture();
        for device in &mut devices {
            device.capabilities.files = true;
        }
        let dest = devices[0].origin.clone();
        let src = devices[1].origin.clone();
        r.synchronize(devices.clone(), Some(dest.clone()), 0)
            .unwrap();
        let id = transfer(&request(&mut r, &dest, 42, src.target.clone()));
        let scope = r.scope;
        r.control(
            dest.clone(),
            InteractionControl::ClipboardAccepted { id, scope },
            1,
        )
        .unwrap();
        assert_eq!(
            r.data(
                &src,
                ClipboardData::FileOffer {
                    id,
                    path: "/sample.bin".into(),
                    size: 2
                },
                2
            )
            .unwrap()
            .len(),
            1
        );
        assert!(r.tick(25_000).is_empty());
        let choice = InteractionControl::FileChoice { id, copy: true };
        assert!(
            r.control(devices[2].origin.clone(), choice.clone(), 25_001)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            r.control(dest.clone(), choice.clone(), 25_002).unwrap(),
            vec![control(&src, choice.clone())]
        );
        assert!(r.control(dest.clone(), choice, 25_003).unwrap().is_empty());
        for packet in [
            ClipboardData::Start {
                id,
                format: ClipboardFormat::File,
                size: 2,
            },
            ClipboardData::Chunk {
                id,
                offset: 0,
                data: "AP8=".into(),
            },
            ClipboardData::End { id },
        ] {
            assert_eq!(r.data(&src, packet, 25_004).unwrap().len(), 1);
        }
        assert!(
            r.control(
                dest.clone(),
                InteractionControl::ClipboardReady { id, scope },
                25_005
            )
            .unwrap()
            .is_empty()
        );
        assert_eq!(
            r.control(dest, InteractionControl::ClipboardCancel { id }, 25_006)
                .unwrap()
                .len(),
            2
        );
    }
    #[test]
    fn clipboard_lifetime_and_format_capabilities_are_enforced_without_focus_effects() {
        let (mut r, d) = fixture();
        let effects = request(&mut r, &d[0].origin, 42, d[1].origin.target.clone());
        let id = transfer(&effects);
        assert!(r.tick(1499).is_empty());
        assert_eq!(r.tick(1500).len(), 2);
        let effects = request(&mut r, &d[0].origin, 43, d[1].origin.target.clone());
        let id2 = transfer(&effects);
        r.control(
            d[0].origin.clone(),
            InteractionControl::ClipboardAccepted {
                id: id2,
                scope: r.scope(),
            },
            0,
        )
        .unwrap();
        assert!(r.tick(19_999).is_empty());
        assert_eq!(r.tick(20_000).len(), 2);
        assert!(
            r.data(&d[1].origin, ClipboardData::End { id }, 20_001)
                .unwrap()
                .is_empty()
        );
        let mut d = d;
        d[1].capabilities.png = false;
        r.synchronize(d.clone(), Some(d[0].origin.clone()), 0)
            .unwrap();
        let effects = request(&mut r, &d[0].origin, 44, d[1].origin.target.clone());
        let id = transfer(&effects);
        assert_eq!(
            r.data(
                &d[1].origin,
                ClipboardData::Start {
                    id,
                    format: ClipboardFormat::Png,
                    size: 0
                },
                0
            )
            .unwrap()
            .len(),
            2
        );
    }
}
