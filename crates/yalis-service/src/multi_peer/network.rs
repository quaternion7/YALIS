#[path = "network_ui.rs"]
mod ui;
use super::lane::Outbox;
use super::*;
use crate::{
    ConfiguredRole, Result, SourceCommand, SourceEvent, SourcePort, WorkerMode, new_session_hello,
    validate_session_hello,
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io,
    net::SocketAddr,
    time::Duration,
};
use tokio::{
    sync::{Notify, mpsc, watch},
    task::JoinSet,
    time::{Instant, timeout},
};
use yalis_core::{OWNER_STALL_MS, PROBE_INTERVAL_MS};
use yalis_transport::{Credentials, FrameReader, FrameWriter, Link, PeerEndpoint};
use yalis_wire::Frame;

/// Role/mode negotiation uses its own first stream under yalis/2 ALPN. It
/// cannot be mistaken for a v1 control Hello or grant any input authority.
pub async fn negotiate(link: &Link, local: ConfiguredRole, mode: WorkerMode) -> Result<()> {
    timeout(Duration::from_secs(5), async {
        let own = [
            b'Y',
            b'M',
            b'P',
            2,
            if local == ConfiguredRole::Host { 0 } else { 1 },
            if mode == WorkerMode::Native { 0 } else { 1 },
            0,
            0,
        ];
        let (mut tx, mut rx) = if local == ConfiguredRole::Host {
            link.open_auxiliary().await?
        } else {
            link.accept_auxiliary().await?
        };
        tx.write_all(&own).await?;
        tx.finish()?;
        let mut remote = [0; 8];
        rx.read_exact(&mut remote).await?;
        rx.read_to_end(0).await?;
        let mut expected = own;
        expected[4] ^= 1;
        if remote != expected {
            return Err(failed("Multi-peer role or backend mode mismatch"));
        }
        Ok(())
    })
    .await
    .map_err(|_| failed("Multi-peer negotiation timeout"))?
}
#[derive(Clone)]
struct Desired {
    enabled: BTreeSet<PeerId>,
    running: bool,
    allowed: BTreeSet<PeerId>,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PeerConnectionStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt_us: Option<u32>,
    pub id: PeerId,
    pub connect_intent: bool,
    pub connected: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MultiStatus {
    #[serde(default)]
    pub link_sample: u64,
    pub connected: usize,
    pub peers: Vec<PeerConnectionStatus>,
    pub requested: Destination,
    pub focused: Option<Destination>,
    pub stopped: bool,
    /// Uncommitted capture cancelled by a newer explicit physical selection.
    /// Counts only; never expose key identities or input contents.
    pub cancelled_capture: usize,
    pub last_error: Option<String>,
}
struct RosterEdit {
    settings: MultiPeerSettings,
    reply: tokio::sync::oneshot::Sender<Result<()>>,
}
#[derive(Clone)]
pub struct MultiHandle {
    desired: watch::Sender<Desired>,
    status: watch::Receiver<MultiStatus>,
    edits: mpsc::Sender<RosterEdit>,
}
impl MultiHandle {
    pub async fn replace_roster(&self, settings: MultiPeerSettings) -> Result<()> {
        settings.validate()?;
        if settings.role != ConfiguredRole::Host {
            return Err(failed("Expected Host roster"));
        }
        let (reply, done) = tokio::sync::oneshot::channel();
        self.edits
            .send(RosterEdit { settings, reply })
            .await
            .map_err(|_| failed("Multi-peer controller stopped"))?;
        done.await
            .map_err(|_| failed("Multi-peer controller stopped"))?
    }
    pub fn set_connections(&self, peers: &BTreeSet<PeerId>) -> Result<()> {
        let mut result = Ok(());
        self.desired.send_if_modified(|d| {
            if !d.running {
                result = Err(failed("Multi-peer controller stopped"));
                return false;
            }
            if !peers.is_subset(&d.enabled) {
                result = Err(failed("Unknown or disabled device"));
                return false;
            }
            if d.allowed == *peers {
                return false;
            }
            d.allowed.clone_from(peers);
            true
        });
        result
    }
    pub fn connect(&self) {
        self.desired.send_modify(|d| {
            if d.running {
                d.allowed.clone_from(&d.enabled);
            }
        });
    }
    pub fn disconnect(&self) {
        self.desired.send_modify(|d| d.allowed.clear());
    }
    pub fn connect_peer(&self, peer: PeerId) -> Result<()> {
        let mut result = Ok(());
        self.desired.send_if_modified(|d| {
            if !d.running || !d.enabled.contains(&peer) {
                result = Err(failed("Unknown enabled peer or controller stopped"));
                return false;
            }
            d.allowed.insert(peer)
        });
        result
    }
    pub fn disconnect_peer(&self, peer: PeerId) {
        self.desired.send_modify(|d| {
            d.allowed.remove(&peer);
        });
    }
    pub fn stop(&self) {
        self.desired.send_modify(|d| d.running = false);
    }
    pub fn status(&self) -> MultiStatus {
        self.status.borrow().clone()
    }
    pub fn subscribe(&self) -> watch::Receiver<MultiStatus> {
        self.status.clone()
    }
}
struct Reservation {
    id: PeerId,
    owners: std::sync::Arc<std::sync::Mutex<BTreeSet<PeerId>>>,
}
impl Reservation {
    fn claim(
        id: PeerId,
        owners: std::sync::Arc<std::sync::Mutex<BTreeSet<PeerId>>>,
    ) -> Result<Self> {
        if !owners.lock().unwrap().insert(id) {
            return Err(failed("Device connection already exists"));
        }
        Ok(Self { id, owners })
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        self.owners.lock().unwrap().remove(&self.id);
    }
}
struct ReadyLink {
    overview: u64,
    edges: bool,
    files: bool,
    audio: bool,
    interactions: bool,
    reservation: Reservation,
    link: Link,
    hello: Frame,
    reader: FrameReader,
    writer: FrameWriter,
    input: FrameWriter,
}
struct PeerWire {
    rtt_us: Option<u32>,
    edges: bool,
    files: bool,
    interactions: bool,
    _reservation: Reservation,
    key: PeerSession,
    session: [u8; 16],
    link: Link,
    control: Outbox,
    input: Outbox,
    admitted_input: watch::Sender<bool>,
}
enum PeerEvent {
    Frame(PeerSession, Frame),
    Lost(PeerSession),
}
#[derive(Clone, Copy)]
enum Waiting {
    Barrier(Preparation),
    Retire(Grant, u64),
    Activate(Grant),
    Resume,
}

/// One native source port and one coordinator supervise all bounded peer lanes.
/// Standby peers own no capture actor. No native backend is created here.
pub struct MultiPeerHost {
    quality: Option<std::sync::Arc<crate::QualityMonitor>>,
    audio: Option<std::sync::Arc<yalis_transport::AudioHub>>,
    endpoint: PeerEndpoint,
    edits: mpsc::Receiver<RosterEdit>,
    admission: std::sync::Arc<TrustRegistry>,
    reservations: std::sync::Arc<std::sync::Mutex<BTreeSet<PeerId>>>,
    coordinator: HostCoordinator,
    source: SourcePort,
    mode: WorkerMode,
    desired: watch::Receiver<Desired>,
    owner: watch::Sender<Desired>,
    status: watch::Sender<MultiStatus>,
    peers: BTreeMap<PeerId, PeerWire>,
    tasks: JoinSet<()>,
    setup: JoinSet<Result<ReadyLink>>,
    events: mpsc::Receiver<PeerEvent>,
    event_sender: mpsc::Sender<PeerEvent>,
    controls: VecDeque<SourceCommand>,
    waiting: BTreeMap<u64, Waiting>,
    native_grant: (Grant, u64),
    request: u64,
    source_activation: u64,
    activation: u64,
    probe: u64,
    probes: BTreeMap<u64, Instant>,
    deadline: Option<Instant>,
    stopping: bool,
    writable: std::sync::Arc<Notify>,
    cancelled_capture: usize,
    ui: Option<ui::State>,
    ui_controls: mpsc::Receiver<super::interaction_io::ControlEvent>,
    ui_control_sender: mpsc::Sender<super::interaction_io::ControlEvent>,
    ui_packets: mpsc::Receiver<super::interaction_io::DataEvent>,
    ui_data_sender: mpsc::Sender<super::interaction_io::DataEvent>,
}
impl MultiPeerHost {
    pub fn bind(
        settings: &MultiPeerSettings,
        address: SocketAddr,
        credentials: Credentials,
        source: SourcePort,
        mode: WorkerMode,
    ) -> Result<(Self, MultiHandle)> {
        let coordinator = HostCoordinator::new(settings)?;
        let pins = settings
            .peers
            .iter()
            .filter(|p| p.enabled)
            .map(|p| p.connection.certificate())
            .collect::<Result<Vec<_>>>()?;
        let endpoint = PeerEndpoint::bind_registry(address, credentials, pins)?;
        let peers: BTreeSet<_> = settings
            .peers
            .iter()
            .filter(|p| p.enabled)
            .map(|p| p.id)
            .collect();
        let allowed = settings
            .peers
            .iter()
            .filter(|p| p.enabled && p.connect_automatically && settings.connect_automatically)
            .map(|p| p.id)
            .collect();
        let (owner, desired) = watch::channel(Desired {
            enabled: peers.clone(),
            running: true,
            allowed,
        });
        let (status, seen) = watch::channel(MultiStatus {
            link_sample: 0,
            connected: 0,
            peers: peers
                .iter()
                .map(|id| PeerConnectionStatus {
                    rtt_us: None,
                    id: *id,
                    connect_intent: false,
                    connected: false,
                })
                .collect(),
            requested: Destination::Host,
            focused: Some(Destination::Host),
            stopped: false,
            cancelled_capture: 0,
            last_error: None,
        });
        let (event_sender, events) = mpsc::channel(128);
        let (ui_control_sender, ui_controls) = mpsc::channel(64);
        let (ui_data_sender, ui_packets) = mpsc::channel(crate::interactions::INTERACTION_QUEUE);
        let native_grant = (coordinator.authority().unwrap(), 0);
        let (edit_sender, edits) = mpsc::channel(1);
        let handle = MultiHandle {
            desired: owner.clone(),
            status: seen,
            edits: edit_sender,
        };
        Ok((
            Self {
                audio: None,
                quality: None,
                edits,
                endpoint,
                admission: std::sync::Arc::new(TrustRegistry::new(&settings.peers)?),
                reservations: std::sync::Arc::new(std::sync::Mutex::new(BTreeSet::new())),
                coordinator,
                source,
                mode,
                desired,
                owner,
                status,
                peers: BTreeMap::new(),
                tasks: JoinSet::new(),
                setup: JoinSet::new(),
                events,
                event_sender,
                controls: VecDeque::new(),
                waiting: BTreeMap::new(),
                native_grant,
                request: 0,
                source_activation: 0,
                activation: 0,
                probe: 0,
                probes: BTreeMap::new(),
                deadline: None,
                stopping: false,
                writable: std::sync::Arc::new(Notify::new()),
                cancelled_capture: 0,
                ui: None,
                ui_controls,
                ui_control_sender,
                ui_packets,
                ui_data_sender,
            },
            handle,
        ))
    }
    pub fn set_quality(&mut self, quality: std::sync::Arc<crate::QualityMonitor>) {
        self.quality = Some(quality);
    }
    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.endpoint.local_addr()
    }
    fn queue(&mut self, command: SourceCommand) -> Result<()> {
        // Only cumulative acknowledgements and unsampled freshness requests
        // may supersede their queued predecessor. Input history/control barriers
        // retain exact ordering. This absorbs IPC scheduling bursts.
        if let SourceCommand::Receive(incoming) = &command {
            for queued in self.controls.iter_mut().rev() {
                let SourceCommand::Receive(previous) = queued else {
                    continue;
                };
                if previous.epoch() != incoming.epoch() {
                    continue;
                }
                match (&*previous, incoming) {
                    (
                        Frame::AppliedAck {
                            history_seq: old, ..
                        },
                        Frame::AppliedAck {
                            history_seq: new, ..
                        },
                    ) if new >= old => {
                        *previous = incoming.clone();
                        return Ok(());
                    }
                    (Frame::Probe { id: old, .. }, Frame::Probe { id: new, .. }) if new >= old => {
                        *previous = incoming.clone();
                        return Ok(());
                    }
                    _ => (),
                }
            }
        }
        if self.controls.len() >= 256 {
            return Err(failed("Multi-source command queue limit"));
        }
        self.controls.push_back(command);
        Ok(())
    }
    fn command(&mut self, instruction: CaptureInstruction, waiting: Waiting) -> Result<u64> {
        self.request = self
            .request
            .checked_add(1)
            .ok_or_else(|| failed("Capture request exhausted"))?;
        let request = self.request;
        // Resume has no new authority or asynchronous completion to await.
        // Retaining a waiter for it would leak one slot on every cancelled F12.
        if !matches!(waiting, Waiting::Resume) {
            if self.waiting.len() >= 128 {
                return Err(failed("Capture acknowledgement queue limit"));
            }
            self.waiting.insert(request, waiting);
        }
        self.queue(SourceCommand::Coordinate {
            request,
            activation: self.source_activation,
            instruction,
        })?;
        Ok(request)
    }
    fn effects(&mut self, effects: Vec<Effect>) -> Result<()> {
        if let Some(ui) = &mut self.ui {
            ui.dirty = true;
        }
        let mut work: VecDeque<_> = effects.into();
        while let Some(effect) = work.pop_front() {
            match effect {
                Effect::CaptureBarrier(selection) => {
                    let ticket = work
                        .iter()
                        .find_map(|e| {
                            if let Effect::Prepare(t) = e {
                                if t.selection() == selection {
                                    Some(*t)
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        })
                        .ok_or_else(|| failed("Missing capture preparation"))?;
                    self.command(CaptureInstruction::Barrier, Waiting::Barrier(ticket))?;
                }
                Effect::Prepare(ticket) => {
                    // Destination readiness is established by the native worker
                    // Hello. Core Prepare/Ready/Commit runs after old retirement
                    // under the coordinator's Commit permission.
                    work.extend(self.coordinator.prepared(ticket));
                }
                Effect::CancelPreparation(ticket) => {
                    self.waiting
                        .retain(|_, w| !matches!(w,Waiting::Barrier(t) if *t==ticket));
                }
                Effect::Retire(grant) => {
                    if self.native_grant.0 != grant {
                        return Err(failed("Native retirement authority mismatch"));
                    }
                    self.command(
                        CaptureInstruction::Retire {
                            grant: self.native_grant.1,
                        },
                        Waiting::Retire(grant, self.native_grant.1),
                    )?;
                }
                Effect::Commit(grant) => {
                    let session = match grant.session() {
                        None => None,
                        Some(key) => Some(
                            self.peers
                                .get(&key.peer())
                                .filter(|p| p.key == key)
                                .ok_or_else(|| failed("Commit session vanished"))?
                                .session,
                        ),
                    };
                    let request = self.command(
                        CaptureInstruction::Activate {
                            session,
                            paste_shortcut: self.ui_shortcut(grant.target()),
                            edge_shortcut: self
                                .ui_edge_shortcut()
                                .filter(|edge| Some(*edge) != self.ui_shortcut(grant.target())),
                        },
                        Waiting::Activate(grant),
                    )?;
                    self.native_grant = (grant, request);
                    for peer in self.peers.values() {
                        peer.admitted_input
                            .send_replace(grant.session() == Some(peer.key));
                    }
                }
                Effect::Resume(grant) => {
                    if self.native_grant.0 != grant {
                        return Err(failed("Native resume authority mismatch"));
                    }
                    self.command(
                        CaptureInstruction::Resume {
                            grant: self.native_grant.1,
                        },
                        Waiting::Resume,
                    )?;
                }
                Effect::CloseSession(key) => {
                    if let Some(p) = self.peers.get(&key.peer()).filter(|p| p.key == key) {
                        p.link.close();
                    }
                }
                Effect::FocusChanged(_) => (),
            }
        }
        Ok(())
    }
    fn report(&mut self, report: CaptureReport) -> Result<()> {
        if self.ui_report(&report)? {
            return Ok(());
        }
        let effects = match report {
            CaptureReport::PasteShortcutConfigured { .. }
            | CaptureReport::PasteQueued { .. }
            | CaptureReport::ModalOpened { .. } => return Ok(()),
            CaptureReport::Selector {
                activation, action, ..
            } => {
                // Selector capture remains opt-in until its optional UI adapter
                // is connected. A missing adapter releases the modal gate.
                if activation < self.source_activation {
                    return Ok(());
                }
                if action == yalis_wire::interaction::SelectorAction::TogglePrevious {
                    if activation <= self.source_activation {
                        return Ok(());
                    }
                    self.source_activation = activation;
                    self.activation = self
                        .activation
                        .checked_add(1)
                        .ok_or_else(|| failed("Switch activation exhausted"))?;
                    let effects = self.coordinator.toggle_previous(self.activation)?;
                    self.effects(effects)?;
                }
                self.source_activation = activation;
                if let Some(grant) = self.coordinator.focused() {
                    self.effects(vec![Effect::Resume(grant)])?;
                }
                return Ok(());
            }
            CaptureReport::Cycle {
                activation,
                cancelled_capture,
            } => {
                if activation <= self.source_activation {
                    return Ok(());
                }
                if activation - self.source_activation > 64 {
                    return Err(failed("Physical switch batch limit"));
                }
                let count = activation - self.source_activation;
                self.cancelled_capture = self.cancelled_capture.saturating_add(cancelled_capture);
                self.source_activation = activation;
                for _ in 0..count {
                    self.activation = self
                        .activation
                        .checked_add(1)
                        .ok_or_else(|| failed("Switch activation exhausted"))?;
                    let effects = self.coordinator.cycle(self.activation)?;
                    self.effects(effects)?;
                }
                // A cycle with only Host available still releases the source's
                // physical barrier, without allocating another native owner.
                if let Some(grant) = self.coordinator.focused() {
                    self.effects(vec![Effect::Resume(grant)])?;
                }
                return Ok(());
            }
            CaptureReport::Barrier { request } => {
                if let Some(Waiting::Barrier(ticket)) = self.waiting.remove(&request) {
                    self.coordinator.capture_barrier(ticket.selection())
                } else {
                    Vec::new()
                }
            }
            CaptureReport::Retired { request, grant } => {
                if let Some(Waiting::Retire(owner, expected)) = self.waiting.remove(&request) {
                    if grant != expected {
                        return Err(failed("Native retirement acknowledgement mismatch"));
                    }
                    self.waiting
                        .retain(|_, w| !matches!(w,Waiting::Activate(g) if *g==owner));
                    self.coordinator.retirement_confirmed(owner)
                } else {
                    Vec::new()
                }
            }
            CaptureReport::Activated {
                request, session, ..
            } => {
                if let Some(Waiting::Activate(grant)) = self.waiting.remove(&request) {
                    // A late reply from an already retired/superseded grant
                    // cannot publish focus or fail a newer destination.
                    if self.coordinator.authority() != Some(grant)
                        || self.coordinator.phase() != CoordinatorPhase::Committing
                    {
                        return Ok(());
                    }
                    let expected = grant.session().and_then(|s| {
                        self.peers
                            .get(&s.peer())
                            .filter(|p| p.key == s)
                            .map(|p| p.session)
                    });
                    if session != expected {
                        return Err(failed("Native activation session mismatch"));
                    }
                    self.coordinator.committed(grant)
                } else {
                    Vec::new()
                }
            }
            CaptureReport::Rejected { request, .. } => match self.waiting.remove(&request) {
                Some(Waiting::Activate(grant)) => self.coordinator.commit_failed(grant)?,
                Some(Waiting::Barrier(ticket)) => self.coordinator.preparation_failed(ticket)?,
                _ => Vec::new(),
            },
        };
        self.effects(effects)
    }
    fn lost(&mut self, key: PeerSession) -> Result<()> {
        if let Some(ui) = &mut self.ui {
            ui.dirty = true;
        }
        if let Some(peer) = self.peers.get(&key.peer()).filter(|p| p.key == key) {
            peer.link.close();
        }
        if self.peers.get(&key.peer()).is_some_and(|p| p.key == key) {
            self.peers.remove(&key.peer());
        }
        let effects = self.coordinator.disconnected(key)?;
        self.effects(effects)
    }
    fn source_effects(&mut self, effects: yalis_runtime::HostEffects) -> Result<()> {
        if let Some(fault) = effects.fault
            && !yalis_runtime::recoverable_route_fault(fault)
        {
            if matches!(
                fault,
                yalis_core::Fault::Backend
                    | yalis_core::Fault::CaptureLost
                    | yalis_core::Fault::ClockRegressed
                    | yalis_core::Fault::CounterExhausted
            ) {
                return Err(failed("Native multi-source backend failed"));
            }
            if let Some(key) = self.native_grant.0.session() {
                self.lost(key)?;
            } else {
                return Err(failed("Host-local capture failed"));
            }
        }
        let mut frames = effects.control;
        frames.extend(effects.input);
        for frame in frames {
            let session = frame.epoch().session;
            let Some(peer) = self.peers.values_mut().find(|p| p.session == session) else {
                continue;
            };
            let lane = if matches!(frame, Frame::Records { .. }) {
                &mut peer.input
            } else {
                &mut peer.control
            };
            if lane.push(frame).is_err() {
                let key = peer.key;
                self.lost(key)?;
            }
        }
        for snapshot in effects.snapshots {
            if let Some(peer) = self
                .peers
                .values()
                .find(|p| p.session == snapshot.epoch.session)
                && peer.link.send_snapshot(&snapshot).is_err()
            {
                let key = peer.key;
                self.lost(key)?;
            }
        }
        Ok(())
    }
    async fn setup_link(
        link: Link,
        mode: WorkerMode,
        admission: std::sync::Arc<TrustRegistry>,
        desired: watch::Receiver<Desired>,
        reservations: std::sync::Arc<std::sync::Mutex<BTreeSet<PeerId>>>,
        interactions: bool,
    ) -> Result<ReadyLink> {
        // Deny disconnected/duplicate identities before sending worker Hello.
        // Otherwise an auto-retrying client would repeatedly hotplug its native
        // destination devices before the final admission check rejected it.
        let id = admission
            .authenticate(&link, None, ConfiguredRole::Client)?
            .id();
        if !desired.borrow().running || !desired.borrow().allowed.contains(&id) {
            link.close();
            return Err(failed("Device connection is disabled"));
        }
        let reservation = match Reservation::claim(id, reservations) {
            Ok(r) => r,
            Err(e) => {
                link.close();
                return Err(e);
            }
        };
        negotiate(&link, ConfiguredRole::Host, mode).await?;
        if !desired.borrow().running || !desired.borrow().allowed.contains(&id) {
            link.close();
            return Err(failed("Device connection was cancelled"));
        }
        let mut hello = new_session_hello(mode)?;
        // Never advertise v1's pair-only feature lane here. Optional v2 UI
        // capability requires the host adapter and the peer's matching reply.
        if let Frame::Hello { capabilities, .. } = &mut hello {
            *capabilities &= !crate::FEATURE_CAPABILITY;
            if interactions {
                *capabilities |= crate::interactions::INTERACTION_CAPABILITY;
                *capabilities |= yalis_transport::AUDIO_CAPABILITY
                    | yalis_transport::DESKTOP_OVERVIEW_CAPABILITY
                    | yalis_transport::LINK_REPORT_CAPABILITY
                    | yalis_transport::SHORTCUT_CAPABILITY;
                *capabilities |= crate::interactions::EDGE_CONTROL_CAPABILITY
                    | crate::interactions::FILE_CAPABILITY;
            }
        }
        let (mut writer, mut reader) = link.open_control().await?;
        writer.send(&hello).await?;
        let reply = reader.receive().await?;
        validate_session_hello(&reply, hello.epoch(), mode)?;
        let interactions = interactions
            && matches!(reply, Frame::Hello { capabilities, .. } if capabilities & crate::interactions::INTERACTION_CAPABILITY != 0);
        let input = link.open_input().await?;
        Ok(ReadyLink {
            overview: match reply {
                Frame::Hello { capabilities, .. } => capabilities,
                _ => 0,
            },
            files: matches!(reply,Frame::Hello{capabilities,..} if capabilities & crate::interactions::FILE_CAPABILITY != 0),
            edges: matches!(reply,Frame::Hello{capabilities,..} if capabilities & crate::interactions::EDGE_CONTROL_CAPABILITY != 0),
            audio: matches!(reply, Frame::Hello {capabilities,..} if capabilities & yalis_transport::AUDIO_CAPABILITY != 0),
            interactions,
            reservation,
            link,
            hello,
            reader,
            writer,
            input,
        })
    }
    fn admit(&mut self, ready: ReadyLink) -> Result<()> {
        if self.stopping || !self.desired.borrow().running {
            ready.link.close();
            return Ok(());
        }
        let auth = match self.coordinator.registry().authenticate(
            &ready.link,
            Some(ready.reservation.id),
            ConfiguredRole::Client,
        ) {
            Ok(a) => a,
            Err(_) => {
                ready.link.close();
                return Ok(());
            }
        };
        if !self.desired.borrow().allowed.contains(&auth.id()) {
            ready.link.close();
            return Ok(());
        }
        let key = match self.coordinator.connected(auth) {
            Ok(k) => k,
            Err(_) => {
                ready.link.close();
                return Ok(());
            }
        };
        let session = ready.hello.epoch().session;
        let (control, controls) = mpsc::channel(16);
        let (input, inputs) = mpsc::channel(32);
        let (admitted_input, permitted) = watch::channel(false);
        let (link, mut reader, writer, input_writer) =
            (ready.link, ready.reader, ready.writer, ready.input);
        if ready.audio
            && let Some(hub) = self.audio.clone()
        {
            let audio_link = link.clone();
            self.tasks.spawn(async move {
                let _ = yalis_transport::roster_offers(audio_link, true, hub, ready.overview).await;
            });
        }
        let tx = self.event_sender.clone();
        let writable = self.writable.clone();
        self.tasks
            .spawn(async move { write_lane(key, writer, controls, tx, writable).await });
        let tx = self.event_sender.clone();
        let writable = self.writable.clone();
        self.tasks
            .spawn(async move { write_lane(key, input_writer, inputs, tx, writable).await });
        let tx = self.event_sender.clone();
        let control_permitted = permitted.clone();
        self.tasks.spawn(async move {
            loop {
                match reader.receive().await {
                    Ok(frame)
                        if frame.epoch().session == session
                            && matches!(
                                frame,
                                Frame::Ready(_)
                                    | Frame::Commit(_)
                                    | Frame::Close { .. }
                                    | Frame::Fault { .. }
                            ) =>
                    {
                        let allowed = *control_permitted.borrow();
                        if allowed && tx.send(PeerEvent::Frame(key, frame)).await.is_err() {
                            return;
                        }
                    }
                    _ => {
                        let _ = tx.send(PeerEvent::Lost(key)).await;
                        return;
                    }
                }
            }
        });
        let datagrams = link.clone();
        let tx = self.event_sender.clone();
        self.tasks.spawn(async move {
            loop {
                match datagrams.receive_datagram().await {
                    Ok(frame)
                        if frame.epoch().session == session
                            && matches!(frame, Frame::Probe { .. } | Frame::AppliedAck { .. }) =>
                    {
                        let allowed = *permitted.borrow();
                        if allowed && tx.send(PeerEvent::Frame(key, frame)).await.is_err() {
                            return;
                        }
                    }
                    _ => {
                        let _ = tx.send(PeerEvent::Lost(key)).await;
                        return;
                    }
                }
            }
        });
        let closed = link.clone();
        let tx = self.event_sender.clone();
        self.tasks.spawn(async move {
            closed.closed().await;
            let _ = tx.send(PeerEvent::Lost(key)).await;
        });
        self.peers.insert(
            key.peer(),
            PeerWire {
                rtt_us: None,
                edges: ready.edges,
                files: ready.files,
                interactions: ready.interactions,
                _reservation: ready.reservation,
                key,
                session,
                link,
                control: Outbox::new(control),
                input: Outbox::new(input),
                admitted_input,
            },
        );
        let effects = self.coordinator.set_ready(key, true)?;
        self.effects(effects)?;
        if let Some(ui) = &mut self.ui {
            ui.dirty = true;
        }
        self.start_peer_ui(key.peer());
        self.sync_ui()
    }
    fn apply_roster(&mut self, settings: MultiPeerSettings) -> Result<()> {
        let registry = TrustRegistry::new(&settings.peers)?;
        let enabled: BTreeSet<_> = registry
            .peers()
            .filter(|p| p.enabled)
            .map(|p| p.id)
            .collect();
        let pins = registry
            .peers()
            .filter(|p| p.enabled)
            .map(|p| p.connection.certificate())
            .collect::<Result<_>>()?;
        self.endpoint.replace_registry(pins)?;
        let revoked: Vec<_> = self
            .peers
            .values()
            .filter(|p| {
                registry
                    .authenticate(&p.link, Some(p.key.peer()), ConfiguredRole::Client)
                    .is_err()
            })
            .map(|p| p.key)
            .collect();
        for peer in revoked {
            self.lost(peer)?;
        }
        self.admission = std::sync::Arc::new(registry.clone());
        self.coordinator
            .replace_registry(registry, settings.cycle_order);
        self.owner.send_modify(|d| {
            d.allowed.retain(|id| enabled.contains(id));
            d.enabled = enabled;
        });
        if let Some(ui) = &mut self.ui {
            ui.dirty = true;
        }
        self.sync_ui()
    }
    pub async fn run(mut self) -> Result<()> {
        let result = self.run_inner().await;
        if let Some(quality) = &self.quality {
            quality.connected(false);
        }
        self.endpoint.close();
        self.tasks.abort_all();
        self.setup.abort_all();
        self.status.send_modify(|s| {
            s.stopped = true;
            s.last_error = result
                .as_ref()
                .err()
                .map(|e| e.to_string().chars().take(160).collect());
        });
        self.owner.send_modify(|d| d.running = false);
        result
    }
    async fn run_inner(&mut self) -> Result<()> {
        let mut next_sample = Instant::now();
        let mut last_tick = next_sample;
        let mut observed = None;
        let mut link_sample = 0;
        let mut interval = tokio::time::interval(Duration::from_millis(PROBE_INTERVAL_MS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            self.ui_tick()?;
            let failed_lanes: Vec<_> = self
                .peers
                .values_mut()
                .filter_map(|peer| {
                    (peer.control.flush().is_err() || peer.input.flush().is_err())
                        .then_some(peer.key)
                })
                .collect();
            for key in failed_lanes {
                self.lost(key)?;
            }
            while let Some(command) = self.controls.pop_front() {
                match self.source.commands.try_send(command) {
                    Ok(()) => (),
                    Err(mpsc::error::TrySendError::Full(command)) => {
                        self.controls.push_front(command);
                        break;
                    }
                    Err(_) => return Err(failed("Native source command channel closed")),
                }
            }
            let status = MultiStatus {
                link_sample,
                connected: self.peers.len(),
                peers: self
                    .coordinator
                    .registry()
                    .peers()
                    .map(|p| PeerConnectionStatus {
                        rtt_us: self.peers.get(&p.id).and_then(|p| p.rtt_us),
                        id: p.id,
                        connect_intent: self.desired.borrow().allowed.contains(&p.id),
                        connected: self.peers.contains_key(&p.id),
                    })
                    .collect(),
                requested: self.coordinator.requested(),
                focused: self.coordinator.focused().map(|g| g.target()),
                stopped: false,
                cancelled_capture: self.cancelled_capture,
                last_error: None,
            };
            self.status.send_if_modified(|old| {
                if *old == status {
                    false
                } else {
                    *old = status;
                    true
                }
            });
            if self.stopping && self.coordinator.phase() == CoordinatorPhase::Stopped {
                return Ok(());
            }
            tokio::select! {biased;
                Some(edit) = self.edits.recv(), if !self.stopping => {
                    match self.apply_roster(edit.settings) {
                        Ok(()) => { let _ = edit.reply.send(Ok(())); }
                        Err(e) => {
                            let _ = edit.reply.send(Err(failed(&e.to_string())));
                            return Err(e);
                        }
                    }
                },
                _=interval.tick()=>{
                    let now = Instant::now();
                    if let Some(quality) = &self.quality {
                        // Keep transport counters on one link. Follow the active
                        // client, or the sole connected client while local.
                        let peer = self.native_grant.0.session().and_then(|key| self.peers.get(&key.peer()))
                            .or_else(|| if self.peers.len() == 1 { self.peers.values().next() } else { None });
                        let session = peer.map(|p| p.session);
                        if session != observed {
                            quality.connected(session.is_some());
                            observed = session;
                        }
                        if quality.is_collecting() {
                            quality.timing(crate::TimingStage::SessionTickLate,
                                now.duration_since(last_tick).saturating_sub(Duration::from_millis(PROBE_INTERVAL_MS)));
                            if let Some(peer) = peer {
                                quality.network(&peer.link);
                            }
                        }
                        last_tick = now;
                    }
                    if now >= next_sample {
                        next_sample = now + Duration::from_secs(1);
                        if !self.peers.is_empty() {
                            link_sample += 1;
                            for peer in self.peers.values_mut() {
                                peer.rtt_us = Some(peer.link.rtt().as_micros().min(u32::MAX as u128) as u32);
                            }
                        }
                    }
                    if !self.desired.borrow().allowed.is_empty() || self.stopping || self.coordinator.focused().is_none(){
                        let now=Instant::now();if self.deadline.is_none(){self.deadline=Some(now+Duration::from_millis(OWNER_STALL_MS));}
                        if now>=self.deadline.unwrap(){return Err(failed("Multi-source native progress expired"));}
                        self.probes.retain(|_,sent|now.duration_since(*sent)<Duration::from_millis(OWNER_STALL_MS));
                        self.probe=self.probe.checked_add(1).ok_or_else(||failed("Source progress exhausted"))?;
                        self.probes.insert(self.probe,now);self.queue(SourceCommand::Probe{id:self.probe})?;
                    } else {
                        self.deadline=None;
                        self.probes.clear();
                    }
                },
                event=self.source.events.recv()=>match event.ok_or_else(||failed("Native source owner stopped"))?{
                    SourceEvent::Coordinate(report)=>self.report(report)?,
                    SourceEvent::Effects(effects)=>self.source_effects(effects)?,
                    SourceEvent::Progress{id}=>if let Some(sent)=self.probes.remove(&id){let until=sent+Duration::from_millis(OWNER_STALL_MS);if Instant::now()<until{self.deadline=Some(self.deadline.unwrap_or(until).max(until));}},
                    _=>return Err(failed("Unexpected multi-source lifecycle event")),
                },
                _=self.desired.changed()=>{
                    if !self.desired.borrow().running && !self.stopping {self.stopping=true;self.setup.abort_all();let effects=self.coordinator.shutdown();self.effects(effects)?;}
                    let removed:Vec<_>=self.peers.values().filter(|p|!self.desired.borrow().allowed.contains(&p.key.peer())).map(|p|p.key).collect();
                    for key in removed{self.lost(key)?;}
                },
                incoming=self.endpoint.accept_pending(),if !self.stopping && !self.desired.borrow().allowed.is_empty() && self.setup.len()<MAX_PEERS=>{
                    let incoming=incoming?;let mode=self.mode;let admission=self.admission.clone();let desired=self.desired.clone();let reservations=self.reservations.clone();let interactions=self.ui.is_some();
                    self.setup.spawn(async move{timeout(Duration::from_secs(5),async{let link=incoming.finish().await?;Self::setup_link(link,mode,admission,desired,reservations,interactions).await}).await.map_err(|_|failed("Peer setup expired"))?});
                },
                ready=self.setup.join_next(),if !self.setup.is_empty()=>if let Some(Ok(Ok(ready)))=ready{self.admit(ready)?;},
                event=self.events.recv()=>match event.ok_or_else(||failed("Peer event channel stopped"))?{
                    PeerEvent::Lost(key)=>self.lost(key)?,
                    PeerEvent::Frame(key,frame)=>{
                        if self.peers.get(&key.peer()).is_some_and(|p|p.key==key) && self.native_grant.0.session()==Some(key){
                            // A destination's native failure is not a failure of
                            // the physical host backend. Retire only this peer.
                            if let Frame::Fault{code,..}=&frame
                                && !yalis_runtime::fault_from_code(*code).is_some_and(yalis_runtime::recoverable_route_fault) {
                                self.lost(key)?;
                            } else {self.queue(SourceCommand::Receive(frame))?;}
                        }
                    }
                },
                event=self.ui_controls.recv(),if self.ui.is_some()=>if let Some(event)=event{self.ui_control(event)?;},
                event=self.ui_packets.recv(),if self.ui.as_ref().is_some_and(|s|s.data_space())=>if let Some(event)=event{self.ui_data(event)?;},
                _=self.writable.notified()=>(),
                _=self.tasks.join_next(),if !self.tasks.is_empty()=>(),
            }
        }
    }
}
impl Drop for MultiPeerHost {
    fn drop(&mut self) {
        self.endpoint.close();
        self.tasks.abort_all();
        self.setup.abort_all();
    }
}
async fn write_lane(
    key: PeerSession,
    mut writer: FrameWriter,
    mut rx: mpsc::Receiver<Frame>,
    events: mpsc::Sender<PeerEvent>,
    writable: std::sync::Arc<Notify>,
) {
    while let Some(frame) = rx.recv().await {
        if !matches!(
            timeout(Duration::from_millis(OWNER_STALL_MS), writer.send(&frame)).await,
            Ok(Ok(()))
        ) {
            let _ = events.send(PeerEvent::Lost(key)).await;
            return;
        }
        writable.notify_one();
    }
}
fn failed(message: &str) -> Box<dyn std::error::Error + Send + Sync> {
    io::Error::other(message).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use rustls::pki_types::PrivatePkcs8KeyDer;
    fn credentials() -> Credentials {
        let c =
            rcgen::generate_simple_self_signed(vec![yalis_transport::PEER_NAME.into()]).unwrap();
        Credentials {
            certificate: c.cert.der().clone(),
            private_key: PrivatePkcs8KeyDer::from(c.signing_key.serialize_der()).into(),
        }
    }
    #[tokio::test]
    async fn cancelled_cycles_do_not_leak_waiters_and_retirement_discards_old_activation_reply() {
        let mut settings = crate::Settings::initial(ConfiguredRole::Host);
        settings.peer = Some(crate::PeerSettings {
            endpoint: "127.0.0.1:1".parse().unwrap(),
            certificate_der_base64: STANDARD.encode(credentials().certificate.as_ref()),
        });
        let config = MultiPeerSettings::from_legacy(
            &settings,
            "00000000000000000000000000000001".parse().unwrap(),
            "Client",
        )
        .unwrap();
        let (source, _) = crate::source_channel();
        let (mut h, _) = MultiPeerHost::bind(
            &config,
            "127.0.0.1:0".parse().unwrap(),
            credentials(),
            source,
            WorkerMode::ModelOnly,
        )
        .unwrap();
        let grant = h.native_grant.0;
        for _ in 0..512 {
            h.effects(vec![Effect::Resume(grant)]).unwrap();
            h.controls.clear();
        }
        assert!(h.waiting.is_empty());
        h.waiting.insert(513, Waiting::Activate(grant));
        h.waiting.insert(514, Waiting::Retire(grant, 0));
        h.report(CaptureReport::Retired {
            request: 514,
            grant: 0,
        })
        .unwrap();
        assert!(h.waiting.is_empty());
        // Late ACK after the authority was retired cannot publish focus.
        h.report(CaptureReport::Activated {
            request: 513,
            session: Some([9; 16]),
            route: 1,
        })
        .unwrap();
        assert_eq!(h.coordinator.focused(), Some(grant));
    }
    #[tokio::test]
    async fn coordinated_role_and_backend_mismatch_fail_before_worker_or_capture_start() {
        for (claim, mode) in [(0, 1), (1, 0)] {
            let a = credentials();
            let b = credentials();
            let ap = a.certificate.clone();
            let bp = b.certificate.clone();
            let host =
                PeerEndpoint::bind_registry("127.0.0.1:0".parse().unwrap(), a, vec![bp]).unwrap();
            let client =
                PeerEndpoint::bind_registry("127.0.0.1:0".parse().unwrap(), b, vec![ap]).unwrap();
            let (host, client) =
                tokio::join!(host.accept(), client.connect(host.local_addr().unwrap()));
            let host = host.unwrap();
            let client = client.unwrap();
            let malformed = async {
                let (mut tx, mut rx) = client.accept_auxiliary().await.unwrap();
                tx.write_all(&[b'Y', b'M', b'P', 2, claim, mode, 0, 0])
                    .await
                    .unwrap();
                tx.finish().unwrap();
                let mut remote = [0; 8];
                rx.read_exact(&mut remote).await.unwrap();
            };
            let (result, ()) = tokio::join!(
                negotiate(&host, ConfiguredRole::Host, WorkerMode::ModelOnly),
                malformed
            );
            assert!(result.is_err());
            host.close();
            client.close();
        }
    }
}
