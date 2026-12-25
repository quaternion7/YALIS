#![cfg(target_os = "linux")]
// Loopback TLS/QUIC with model input workers. Only the ignored guest test
// exercises the native service and input devices, inside a disposable VM.
use base64::{Engine, engine::general_purpose::STANDARD};
use rustls::pki_types::PrivatePkcs8KeyDer;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    time::{Instant, timeout},
};
use yalis_core::{Backend, Change, Input};
use yalis_runtime::{HostEffects, HostPhase, HostWorker, PhysicalInput};
use yalis_service::{multi_peer::*, *};
use yalis_transport::{Credentials, Link, PEER_NAME, PeerEndpoint};
use yalis_wire::Frame;

fn credentials() -> Credentials {
    let c = rcgen::generate_simple_self_signed(vec![PEER_NAME.into()]).unwrap();
    Credentials {
        certificate: c.cert.der().clone(),
        private_key: PrivatePkcs8KeyDer::from(c.signing_key.serialize_der()).into(),
    }
}
fn copy(c: &Credentials) -> Credentials {
    Credentials {
        certificate: c.certificate.clone(),
        private_key: c.private_key.clone_key(),
    }
}
fn id(n: u8) -> PeerId {
    format!("{n:032x}").parse().unwrap()
}
fn settings(a: &Credentials, b: &Credentials) -> MultiPeerSettings {
    MultiPeerSettings {
        schema_version: 2,
        role: ConfiguredRole::Host,
        start_automatically: false,
        connect_automatically: true,
        repeat: RepeatSettings::System {},
        switch: vec![SwitchKey {
            page: 7,
            usage: 0x45,
        }],
        peers: [a, b]
            .into_iter()
            .enumerate()
            .map(|(i, c)| TrustedPeer {
                id: id(i as u8 + 1),
                label: format!("Device {i}"),
                role: ConfiguredRole::Client,
                enabled: true,
                connect_automatically: true,
                connection: PeerSettings {
                    endpoint: format!("127.0.0.1:{}", 25000 + i).parse().unwrap(),
                    certificate_der_base64: STANDARD.encode(c.certificate.as_ref()),
                },
            })
            .collect(),
        cycle_order: vec![
            Destination::Host,
            Destination::Peer(id(1)),
            Destination::Peer(id(2)),
        ],
    }
}
#[derive(Clone, Default)]
struct Trace(Arc<Mutex<Vec<Change>>>);
impl Backend for Trace {
    type Error = ();
    fn apply(&mut self, c: &[Change]) -> std::result::Result<(), ()> {
        self.0.lock().unwrap().extend_from_slice(c);
        Ok(())
    }
    fn release_all(&mut self) -> std::result::Result<(), ()> {
        Ok(())
    }
}
#[derive(Clone, Debug)]
struct State {
    phase: HostPhase,
    session: Option<[u8; 16]>,
    route: u64,
    ack: u64,
}
async fn until<T: Clone + std::fmt::Debug>(
    state: &mut watch::Receiver<T>,
    predicate: impl Fn(&T) -> bool,
) {
    timeout(Duration::from_secs(3), async {
        loop {
            if predicate(&state.borrow_and_update()) {
                return;
            }
            state.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("State deadline: {:?}", state.borrow()));
}
fn emit(endpoint: &SourceEndpoint, e: HostEffects) -> bool {
    if e.control.is_empty() && e.input.is_empty() && e.snapshots.is_empty() && e.fault.is_none() {
        return true;
    }
    endpoint.events.try_send(SourceEvent::Effects(e)).is_ok()
}
async fn model_source(
    mut endpoint: SourceEndpoint,
    mut physical: mpsc::Receiver<Vec<PhysicalInput>>,
    state: watch::Sender<State>,
    trace: Trace,
    progress: watch::Receiver<bool>,
    selector: bool,
) {
    let mut h = HostWorker::new_coordinated(trace, [Input::key(0x45)]).unwrap();
    if selector {
        h.enable_selector().unwrap();
    }
    let mut c = CaptureState::default();
    let start = Instant::now();
    let mut probes = Vec::new();
    let mut ack = 0;
    let mut timer = tokio::time::interval(Duration::from_millis(2));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        timer.tick().await;
        let now = start.elapsed().as_millis() as u64;
        if !*progress.borrow() {
            continue;
        }
        let old = h.epoch();
        while let Ok(batch) = physical.try_recv() {
            for input in batch {
                if !emit(&endpoint, h.physical(1, input, now)) {
                    return;
                }
            }
        }
        let mut commands = Vec::new();
        loop {
            match endpoint.commands.try_recv() {
                Ok(command) => commands.push(command),
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    h.disconnected(now);
                    return;
                }
            }
        }
        let mut controls = Vec::new();
        for cmd in commands {
            match cmd {
                SourceCommand::Coordinate {
                    request,
                    activation,
                    instruction,
                } => controls.push((request, activation, instruction)),
                SourceCommand::Receive(frame) => {
                    if h.current_session() == Some(frame.epoch().session) {
                        if let Frame::AppliedAck { history_seq, .. } = &frame {
                            ack = ack.max(*history_seq);
                        }
                        if !emit(&endpoint, h.receive(frame, now)) {
                            return;
                        }
                    }
                }
                SourceCommand::Probe { id } => probes.push(id),
                other => panic!("Unexpected v2 source command: {other:?}"),
            }
        }
        if !emit(&endpoint, h.complete_capture_cycle(now)) || !emit(&endpoint, h.poll_backend(now))
        {
            return;
        }
        let mut reports = c.poll(&mut h, true).unwrap();
        let mut effects = Vec::new();
        for (request, activation, instruction) in controls {
            let (e, r) = c
                .apply(&mut h, request, activation, instruction, now)
                .unwrap();
            effects.extend(e);
            reports.extend(r);
        }
        effects.push(h.poll_backend(now));
        reports.extend(c.poll(&mut h, true).unwrap());
        for r in reports {
            if endpoint
                .events
                .send(SourceEvent::Coordinate(r))
                .await
                .is_err()
            {
                return;
            }
        }
        for e in effects {
            if !emit(&endpoint, e) {
                return;
            }
        }
        for id in probes.drain(..) {
            if endpoint
                .events
                .send(SourceEvent::Progress { id })
                .await
                .is_err()
            {
                return;
            }
        }
        if h.epoch() != old {
            ack = 0;
        }
        state.send_replace(State {
            phase: h.phase(),
            session: h.current_session(),
            route: h.epoch().map_or(0, |e| e.route),
            ack,
        });
    }
}
fn switch() -> Vec<PhysicalInput> {
    vec![
        PhysicalInput::Down(Input::key(0x45)),
        PhysicalInput::Up(Input::key(0x45)),
    ]
}
fn switch_tap() -> Vec<PhysicalInput> {
    let mut v = switch();
    v.extend([
        PhysicalInput::Down(Input::key(4)),
        PhysicalInput::Up(Input::key(4)),
        PhysicalInput::Motion { x: 7, y: -3 },
    ]);
    v
}
async fn client(
    endpoint: &PeerEndpoint,
    address: std::net::SocketAddr,
) -> (Link, tokio::task::JoinHandle<(Result<()>, String)>) {
    let link = endpoint.connect(address).await.unwrap();
    let mut client = ClientSession::start_coordinated(
        link.clone(),
        WorkerSpec {
            executable: PathBuf::from(env!("CARGO_BIN_EXE_yalis-input-worker")),
            mode: WorkerMode::ModelOnly,
        },
    )
    .await
    .unwrap();
    let task = tokio::spawn(async move {
        let result = client.run().await;
        let report = client.diagnostics().await;
        (result, report)
    });
    (link, task)
}
fn balanced(report: &str, downs: u64) {
    assert!(
        report.contains(&format!("\"downs\":{downs}"))
            && report.contains(&format!("\"ups\":{downs}"))
            && report.contains("\"held_after_cleanup\":0"),
        "{report}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_source_cycles_two_real_quic_workers_and_isolates_standby_failure() {
    timeout(Duration::from_secs(12), async {
        let hc = credentials();
        let ac = credentials();
        let bc = credentials();
        let config = settings(&ac, &bc);
        let ap = PeerEndpoint::bind_registry(
            "127.0.0.1:0".parse().unwrap(),
            copy(&ac),
            vec![hc.certificate.clone()],
        )
        .unwrap();
        let bp = PeerEndpoint::bind_registry(
            "127.0.0.1:0".parse().unwrap(),
            copy(&bc),
            vec![hc.certificate.clone()],
        )
        .unwrap();
        let (port, endpoint) = source_channel();
        let mut first_only = config.clone();
        first_only.peers.pop();
        first_only.cycle_order.pop();
        let (host, handle) = MultiPeerHost::bind(
            &first_only,
            "127.0.0.1:0".parse().unwrap(),
            hc,
            port,
            WorkerMode::ModelOnly,
        )
        .unwrap();
        let address = host.local_addr().unwrap();
        let host = tokio::spawn(host.run());
        let (physical, events) = mpsc::channel(16);
        let trace = Trace::default();
        let (status, mut state) = watch::channel(State {
            phase: HostPhase::Local,
            session: None,
            route: 0,
            ack: 0,
        });
        let (_progress, progress) = watch::channel(true);
        let source = tokio::spawn(model_source(
            endpoint,
            events,
            status,
            trace.clone(),
            progress,
            false,
        ));
        let (al, at) = client(&ap, address).await;
        let mut status = handle.subscribe();
        until(&mut status, |s| s.connected == 1).await;
        assert!(handle.connect_peer(id(2)).is_err());
        handle.replace_roster(config.clone()).await.unwrap();
        handle.connect_peer(id(2)).unwrap();
        let (_, bt) = client(&bp, address).await;
        until(&mut status, |s| s.connected == 2).await;
        assert_eq!(status.borrow().focused, Some(Destination::Host));
        // Duplicate identity is denied before a second destination worker Hello.
        let duplicate = ap.connect(address).await.unwrap();
        assert!(
            negotiate(&duplicate, ConfiguredRole::Client, WorkerMode::ModelOnly)
                .await
                .is_err()
        );
        duplicate.close();
        assert_eq!(handle.status().connected, 2);
        physical.send(switch_tap()).await.unwrap();
        until(&mut status, |s| s.focused == Some(Destination::Peer(id(1)))).await;
        until(&mut state, |s| s.ack >= 3).await;
        let first_route = state.borrow().route;
        physical
            .send(vec![PhysicalInput::Down(Input::key(5))])
            .await
            .unwrap();
        until(&mut state, |s| s.ack >= 4).await;
        physical.send(switch_tap()).await.unwrap();
        until(&mut status, |s| s.focused == Some(Destination::Peer(id(2)))).await;
        until(&mut state, |s| s.ack >= 3).await;
        assert!(state.borrow().route > first_route);
        // A pre-switch hold is released on A and quarantined through B.
        physical
            .send(vec![PhysicalInput::Up(Input::key(5))])
            .await
            .unwrap();
        assert!(
            trace.0.lock().unwrap().is_empty(),
            "A-to-B leaked input through Host"
        );
        let mut edited = config.clone();
        edited.cycle_order.swap(0, 1);
        edited.peers[1].label = "Renamed while focused".into();
        let active = state.borrow().session.unwrap();
        handle.replace_roster(edited.clone()).await.unwrap();
        assert_eq!(state.borrow().session, Some(active));
        assert!(!al.is_closed());
        physical.send(switch()).await.unwrap();
        until(&mut status, |s| s.focused == Some(Destination::Peer(id(1)))).await;
        handle.replace_roster(config.clone()).await.unwrap();
        physical.send(switch()).await.unwrap();
        until(&mut status, |s| s.focused == Some(Destination::Peer(id(2)))).await;
        // A is standby. Losing it must not alter B's route/focus or source.
        al.close();
        until(&mut status, |s| s.connected == 1).await;
        let (_, report) = at.await.unwrap();
        balanced(&report, 2);
        assert_eq!(status.borrow().focused, Some(Destination::Peer(id(2))));
        assert!(!host.is_finished());
        let (al, at) = client(&ap, address).await;
        until(&mut status, |s| s.connected == 2).await;
        assert_eq!(status.borrow().focused, Some(Destination::Peer(id(2))));
        // Per-device disconnect must not hotplug a retrying client's worker.
        handle.disconnect_peer(id(1));
        until(&mut status, |s| s.connected == 1).await;
        drop(al);
        let (_, report) = at.await.unwrap();
        balanced(&report, 0);
        let denied = ap.connect(address).await.unwrap();
        assert!(
            negotiate(&denied, ConfiguredRole::Client, WorkerMode::ModelOnly)
                .await
                .is_err()
        );
        denied.close();
        assert_eq!(handle.status().focused, Some(Destination::Peer(id(2))));
        handle.connect_peer(id(1)).unwrap();
        let (al, at) = client(&ap, address).await;
        until(&mut status, |s| s.connected == 2).await;
        physical.send(switch()).await.unwrap();
        until(&mut status, |s| s.focused == Some(Destination::Host)).await;
        until(&mut state, |s| {
            s.phase == HostPhase::Local && s.session.is_none()
        })
        .await;
        physical.send(switch()).await.unwrap();
        until(&mut status, |s| s.focused == Some(Destination::Peer(id(1)))).await;
        // Removing the active peer revokes its certificate and returns input to Host.
        let mut reduced = config.clone();
        reduced.peers.remove(0);
        reduced.cycle_order.remove(1);
        handle.replace_roster(reduced).await.unwrap();
        al.closed().await;
        until(&mut status, |s| {
            s.connected == 1 && s.focused == Some(Destination::Host)
        })
        .await;
        let (_, report) = at.await.unwrap();
        balanced(&report, 0);
        assert!(handle.connect_peer(id(1)).is_err());
        if let Ok(denied) = ap.connect(address).await {
            assert!(
                negotiate(&denied, ConfiguredRole::Client, WorkerMode::ModelOnly)
                    .await
                    .is_err()
            );
        }
        handle.stop();
        host.await.unwrap().unwrap();
        source.await.unwrap();
        let (_, report) = bt.await.unwrap();
        balanced(&report, 1);
        assert!(trace.0.lock().unwrap().is_empty());
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cumulative_f12_batch_supersedes_uncommitted_routes_and_owner_stall_stops_all_links() {
    timeout(Duration::from_secs(8), async {
        let hc = credentials();
        let ac = credentials();
        let bc = credentials();
        let (port, endpoint) = source_channel();
        let (host, handle) = MultiPeerHost::bind(
            &settings(&ac, &bc),
            "127.0.0.1:0".parse().unwrap(),
            copy(&hc),
            port,
            WorkerMode::ModelOnly,
        )
        .unwrap();
        let address = host.local_addr().unwrap();
        let task = tokio::spawn(host.run());
        let (physical, events) = mpsc::channel(16);
        let trace = Trace::default();
        let (status, _state) = watch::channel(State {
            phase: HostPhase::Local,
            session: None,
            route: 0,
            ack: 0,
        });
        let (progress, progressing) = watch::channel(true);
        let source = tokio::spawn(model_source(
            endpoint,
            events,
            status,
            trace.clone(),
            progressing,
            false,
        ));
        let ap = PeerEndpoint::bind_registry(
            "127.0.0.1:0".parse().unwrap(),
            ac,
            vec![hc.certificate.clone()],
        )
        .unwrap();
        let bp = PeerEndpoint::bind_registry(
            "127.0.0.1:0".parse().unwrap(),
            bc,
            vec![hc.certificate.clone()],
        )
        .unwrap();
        let (_, at) = client(&ap, address).await;
        let (_, bt) = client(&bp, address).await;
        let mut status = handle.subscribe();
        until(&mut status, |s| s.connected == 2).await;
        let mut batch = switch();
        batch.extend(switch());
        physical.send(batch).await.unwrap();
        until(&mut status, |s| s.focused == Some(Destination::Peer(id(2)))).await;
        progress.send_replace(false);
        let error = task.await.unwrap().unwrap_err();
        assert!(
            error.to_string().contains("native progress expired"),
            "{error}"
        );
        progress.send_replace(true);
        source.await.unwrap();
        let (_, a) = at.await.unwrap();
        let (_, b) = bt.await.unwrap();
        balanced(&a, 0);
        balanced(&b, 0);
        assert!(trace.0.lock().unwrap().is_empty());
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_disconnect_does_not_rejoin_and_later_connect_gets_fresh_owner_deadline() {
    timeout(Duration::from_secs(9), async {
        let hc = credentials();
        let ac = credentials();
        let bc = credentials();
        let mut config = settings(&ac, &bc);
        config.peers.truncate(1);
        config.cycle_order.truncate(2);
        let ap = PeerEndpoint::bind_registry(
            "127.0.0.1:0".parse().unwrap(),
            ac,
            vec![hc.certificate.clone()],
        )
        .unwrap();
        let (port, endpoint) = source_channel();
        let (host, handle) = MultiPeerHost::bind(
            &config,
            "127.0.0.1:0".parse().unwrap(),
            hc,
            port,
            WorkerMode::ModelOnly,
        )
        .unwrap();
        let address = host.local_addr().unwrap();
        let task = tokio::spawn(host.run());
        let (physical, events) = mpsc::channel(16);
        let trace = Trace::default();
        let (status, _) = watch::channel(State {
            phase: HostPhase::Local,
            session: None,
            route: 0,
            ack: 0,
        });
        let (_progress, progress) = watch::channel(true);
        let source = tokio::spawn(model_source(
            endpoint, events, status, trace, progress, false,
        ));
        let (_, at) = client(&ap, address).await;
        let mut status = handle.subscribe();
        until(&mut status, |s| s.connected == 1).await;
        physical.send(switch()).await.unwrap();
        until(&mut status, |s| s.focused == Some(Destination::Peer(id(1)))).await;
        handle.disconnect();
        until(&mut status, |s| {
            s.connected == 0 && s.focused == Some(Destination::Host)
        })
        .await;
        let (_, report) = at.await.unwrap();
        balanced(&report, 0);
        tokio::time::sleep(Duration::from_millis(yalis_core::OWNER_STALL_MS + 30)).await;
        assert_eq!(handle.status().connected, 0);
        assert!(!task.is_finished());
        handle.connect_peer(id(1)).unwrap();
        let (_, at) = client(&ap, address).await;
        until(&mut status, |s| s.connected == 1).await;
        physical.send(switch()).await.unwrap();
        until(&mut status, |s| s.focused == Some(Destination::Peer(id(1)))).await;
        handle.stop();
        task.await.unwrap().unwrap();
        source.await.unwrap();
        let (_, report) = at.await.unwrap();
        balanced(&report, 0);
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn selector_commits_before_f12_or_number_release_before_and_after_hold_threshold() {
    use yalis_service::interactions::*;
    timeout(Duration::from_secs(10), async {
        let hc = credentials();
        let ac = credentials();
        let bc = credentials();
        let mut config = settings(&ac, &bc);
        config.peers.truncate(1);
        config.cycle_order.truncate(2);
        let ap = PeerEndpoint::bind_registry(
            "127.0.0.1:0".parse().unwrap(),
            ac,
            vec![hc.certificate.clone()],
        )
        .unwrap();
        let (port, endpoint) = source_channel();
        let (mut host, handle) = MultiPeerHost::bind(
            &config,
            "127.0.0.1:0".parse().unwrap(),
            hc,
            port,
            WorkerMode::ModelOnly,
        )
        .unwrap();
        let hub = Arc::new(InteractionHub::default());
        host.set_interactions(hub.clone(), None).unwrap();
        // Model the acknowledged optional UI lane; no native window or input API.
        let surface = tokio::spawn(async move {
            let mut poll = InteractionPoll {
                capabilities: UiCapabilities {
                    selector: true,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut outgoing = std::collections::VecDeque::new();
            let mut next = 0;
            loop {
                poll.control = outgoing.front().cloned();
                poll.sequence_control = next;
                let reply = hub.poll(poll.clone()).unwrap();
                if reply.generation != poll.generation {
                    poll.generation = reply.generation;
                    poll.ack_control = 0;
                    outgoing.clear();
                    next = 0;
                }
                if reply.accepted_control == next && !outgoing.is_empty() {
                    outgoing.pop_front();
                }
                if let Some((sequence, packet)) = reply.control
                    && sequence > poll.ack_control
                {
                    if let InteractionControl::Menu {
                        id,
                        scope,
                        action: MenuAction::Open { .. },
                    } = packet
                    {
                        outgoing.push_back(InteractionControl::MenuReady { id, scope });
                        next += 1;
                    }
                    poll.ack_control = sequence;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        let address = host.local_addr().unwrap();
        let host = tokio::spawn(host.run());
        let (physical, events) = mpsc::channel(16);
        let trace = Trace::default();
        let (status, mut state) = watch::channel(State {
            phase: HostPhase::Local,
            session: None,
            route: 0,
            ack: 0,
        });
        let (_progress, progress) = watch::channel(true);
        let source = tokio::spawn(model_source(
            endpoint,
            events,
            status,
            trace.clone(),
            progress,
            true,
        ));
        let (_, client_task) = client(&ap, address).await;
        let mut status = handle.subscribe();
        until(&mut status, |s| s.connected == 1).await;
        tokio::time::sleep(Duration::from_millis(75)).await;
        for (delay, usage, back) in [
            (35, 0x1f, 0x1e),
            (450, 0x1f, 0x1e),
            (35, 0x3b, 0x3a),
            (450, 0x3b, 0x3a),
        ] {
            physical
                .send(vec![PhysicalInput::Down(Input::key(0x45))])
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(delay)).await;
            physical
                .send(vec![PhysicalInput::Down(Input::key(usage))])
                .await
                .unwrap();
            // No Up has been submitted: both physical keys remain held.
            until(&mut status, |s| s.focused == Some(Destination::Peer(id(1)))).await;
            until(&mut state, |s| s.phase == HostPhase::Remote).await;
            physical
                .send(vec![
                    PhysicalInput::Up(Input::key(usage)),
                    PhysicalInput::Up(Input::key(0x45)),
                ])
                .await
                .unwrap();
            physical
                .send(vec![
                    PhysicalInput::Down(Input::key(0x45)),
                    PhysicalInput::Down(Input::key(back)),
                ])
                .await
                .unwrap();
            until(&mut status, |s| s.focused == Some(Destination::Host)).await;
            until(&mut state, |s| s.phase == HostPhase::Local).await;
            physical
                .send(vec![
                    PhysicalInput::Up(Input::key(back)),
                    PhysicalInput::Up(Input::key(0x45)),
                ])
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        handle.stop();
        host.await.unwrap().unwrap();
        source.await.unwrap();
        surface.abort();
        let (_, report) = client_task.await.unwrap();
        balanced(&report, 0);
        assert!(trace.0.lock().unwrap().is_empty());
    })
    .await
    .unwrap();
}

#[path = "multi_host/guest.rs"]
mod guest;
