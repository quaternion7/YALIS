#![cfg(target_os = "linux")]
use rustls::pki_types::PrivatePkcs8KeyDer;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::{Instant, MissedTickBehavior, interval, timeout},
};
use yalis_core::{Backend, Change, Input};
use yalis_runtime::{HostEffects, HostPhase, HostWorker, PhysicalInput};
use yalis_service::*;
use yalis_transport::{Credentials, PEER_NAME, PeerEndpoint};
use yalis_wire::Frame;

fn credentials() -> Credentials {
    let cert = rcgen::generate_simple_self_signed(vec![PEER_NAME.into()]).unwrap();
    Credentials {
        certificate: cert.cert.der().clone(),
        private_key: PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
    }
}
struct NoLocalInput;
impl Backend for NoLocalInput {
    type Error = ();
    fn apply(&mut self, changes: &[Change]) -> std::result::Result<(), ()> {
        assert!(changes.is_empty());
        Ok(())
    }
    fn release_all(&mut self) -> std::result::Result<(), ()> {
        Ok(())
    }
}
#[derive(Clone, Debug)]
struct State {
    phase: HostPhase,
    ack: u64,
    route: u64,
}
async fn until(state: &mut watch::Receiver<State>, predicate: impl Fn(&State) -> bool) {
    timeout(Duration::from_secs(2), async {
        loop {
            if predicate(&state.borrow_and_update()) {
                return;
            }
            state.changed().await.unwrap();
        }
    })
    .await
    .expect("Model source deadline");
}
fn publish(endpoint: &SourceEndpoint, effects: HostEffects) {
    if !effects.control.is_empty()
        || !effects.input.is_empty()
        || !effects.snapshots.is_empty()
        || effects.fault.is_some()
    {
        endpoint
            .events
            .try_send(SourceEvent::Effects(effects))
            .unwrap();
    }
}
async fn model_source(
    mut endpoint: SourceEndpoint,
    mut physical: mpsc::Receiver<PhysicalInput>,
    status: watch::Sender<State>,
    progress: watch::Receiver<bool>,
) {
    let mut actor = HostWorker::new(NoLocalInput, [Input::key(0x45)]).unwrap();
    let started = Instant::now();
    let mut timer = interval(Duration::from_millis(2));
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut ack = 0;
    let mut pending = Vec::new();
    let mut session = None;
    let mut closed = false;
    loop {
        let now = || started.elapsed().as_millis() as u64;
        tokio::select! {biased;
            _=timer.tick()=>{
                // This task has no physical devices. The model queue is drained
                // before capture certification/progress, like the native contract.
                while let Ok(input)=physical.try_recv() {
                    let previous=actor.epoch();
                    publish(&endpoint,actor.physical(1,input,now()));
                    if actor.epoch()!=previous {ack=0;}
                }
                if !closed && *progress.borrow() {
                    publish(&endpoint,actor.complete_capture_cycle(now()));
                    publish(&endpoint,actor.poll_backend(now()));
                    for id in pending.drain(..) {
                        if *progress.borrow() {endpoint.events.try_send(SourceEvent::Progress{id}).unwrap();}
                    }
                } else if closed {
                    actor.poll_backend(now());
                    if actor.phase()==HostPhase::Local {return;}
                }
            },
            command=endpoint.commands.recv(),if !closed=>match command {
                Some(SourceCommand::Attach(hello))=>{
                    validate_session_hello(&hello,hello.epoch(),WorkerMode::ModelOnly).unwrap();
                    actor.attach(hello.epoch().session).unwrap();session=Some(hello.epoch().session);
                    endpoint.events.try_send(SourceEvent::Attached(hello)).unwrap();
                },
                Some(SourceCommand::Receive(frame))=>{
                    if let Frame::AppliedAck{history_seq,..}=frame {ack=ack.max(history_seq);}
                    publish(&endpoint,actor.receive(frame,now()));
                },
                Some(SourceCommand::Switch{session:requested,from,route:_})=>{
                    if session==Some(requested) {publish(&endpoint,actor.edge_switch(from==ConfiguredRole::Client,now()));}
                },
                Some(SourceCommand::Paste{session:requested,from,route})=>{
                    if session==Some(requested){publish(&endpoint,actor.paste(from==ConfiguredRole::Client,route,now()));}
                },
                Some(SourceCommand::Probe{id})=>pending.push(id),
                Some(SourceCommand::Detach{session:detached})=>{
                    assert_eq!(session,Some(detached));session=None;
                    actor.disconnected(now());
                    endpoint.events.try_send(SourceEvent::Detached{session:detached,confirmed:true}).unwrap();
                },
                Some(SourceCommand::Coordinate{..})=>panic!("v1 source received coordinated command"),
                None=>{actor.disconnected(now());closed=true;},
            }
        }
        status.send_replace(State {
            phase: actor.phase(),
            ack,
            route: actor.epoch().map_or(0, |epoch| epoch.route),
        });
    }
}
async fn key(physical: &mpsc::Sender<PhysicalInput>, usage: u16, down: bool) {
    physical
        .send(if down {
            PhysicalInput::Down(Input::key(usage))
        } else {
            PhysicalInput::Up(Input::key(usage))
        })
        .await
        .unwrap();
}
async fn switch(physical: &mpsc::Sender<PhysicalInput>) {
    key(physical, 0x45, true).await;
    key(physical, 0x45, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_bridge_switches_and_preserves_input_then_revokes_on_stop_or_missing_native_progress()
{
    timeout(Duration::from_secs(8), async {
        for stall in [false, true] {
            let host = credentials();
            let client = credentials();
            let hp = host.certificate.clone();
            let cp = client.certificate.clone();
            let host = PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), host, cp).unwrap();
            let client = PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), client, hp).unwrap();
            let (dial, accept) =
                tokio::join!(client.connect(host.local_addr().unwrap()), host.accept());
            let (port, endpoint) = source_channel();
            let (physical, events) = mpsc::channel(16);
            let (status, mut state) = watch::channel(State {
                phase: HostPhase::Local,
                ack: 0,
                route: 0,
            });
            let (progress, progressing) = watch::channel(true);
            let source = tokio::spawn(model_source(endpoint, events, status, progressing));
            let (session, destination) = tokio::join!(
                HostSession::start(accept.unwrap(), port, WorkerMode::ModelOnly),
                ClientSession::start(
                    dial.unwrap(),
                    WorkerSpec {
                        executable: PathBuf::from(env!("CARGO_BIN_EXE_yalis-input-worker")),
                        mode: WorkerMode::ModelOnly,
                    }
                )
            );
            let mut session = session.unwrap();
            let mut destination = destination.unwrap();
            let host_features = Arc::new(FeatureHub::default());
            let client_features = Arc::new(FeatureHub::default());
            session.set_features(host_features.clone());
            destination.set_features(client_features.clone());
            let host_quality = Arc::new(QualityMonitor::default());
            let client_quality = Arc::new(QualityMonitor::default());
            let host_timing = Arc::new(TimingMetrics::default());
            let client_timing = Arc::new(TimingMetrics::default());
            host_quality.set_timing(host_timing.clone());
            client_quality.set_timing(client_timing.clone());
            session.set_quality(host_quality.clone());
            destination.set_quality(client_quality.clone());
            host_quality.observe(true);
            client_quality.observe(true);
            let client_task = tokio::spawn(async move {
                let result = destination.run().await;
                let report = destination.diagnostics().await;
                (result, report)
            });
            let (stop, stopped) = oneshot::channel();
            let task = tokio::spawn(async move {
                session
                    .run_until(async {
                        let _ = stopped.await;
                    })
                    .await
            });
            switch(&physical).await;
            // A full tap queued during preparation must survive Commit ordering.
            key(&physical, 4, true).await;
            key(&physical, 4, false).await;
            until(&mut state, |s| s.phase == HostPhase::Remote && s.ack >= 2).await;
            // An authenticated focused-client edge request follows the same
            // close/cleanup handshake as the physical switch chord.
            let generation = timeout(Duration::from_secs(1), async {
                loop {
                    let reply = client_features
                        .poll(FeaturePoll::default(), ConfiguredRole::Client, true)
                        .unwrap();
                    if reply.generation > 0 {
                        break reply.generation;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            client_features
                .poll(
                    FeaturePoll {
                        generation,
                        sequence: 1,
                        outgoing: Some(FeaturePacket::Paste {
                            from: ConfiguredRole::Client,
                            route: state.borrow().route,
                        }),
                        ..Default::default()
                    },
                    ConfiguredRole::Client,
                    true,
                )
                .unwrap();
            until(&mut state, |s| s.ack >= 6).await;
            client_features
                .poll(
                    FeaturePoll {
                        generation,
                        sequence: 2,
                        outgoing: Some(FeaturePacket::Switch {
                            from: ConfiguredRole::Client,
                            route: state.borrow().route,
                        }),
                        ..Default::default()
                    },
                    ConfiguredRole::Client,
                    true,
                )
                .unwrap();
            until(&mut state, |s| s.phase == HostPhase::Local).await;
            switch(&physical).await;
            until(&mut state, |s| s.phase == HostPhase::Remote).await;
            key(&physical, 4, true).await;
            until(&mut state, |s| s.ack == 1).await;
            if stall {
                // Delay capture/progress beyond the old 80 ms process deadline.
                // The held epoch expires safely, but the QUIC session survives
                // and automatically opens a fresh remote epoch after recovery.
                let old_route = state.borrow().route;
                host_quality.observe(true);
                // Background timing continues when the client window is hidden.
                client_quality.observe(false);
                progress.send_replace(false);
                tokio::time::sleep(Duration::from_millis(250)).await;
                assert!(
                    !task.is_finished(),
                    "A scheduling hiccup closed the connection"
                );
                progress.send_replace(true);
                until(&mut state, |s| {
                    s.phase == HostPhase::Remote && s.route > old_route
                })
                .await;
                assert!(!task.is_finished());
                let sample = host_quality.observe(true).response_delay_us;
                assert!(sample.is_some_and(|delay| delay >= 150_000), "{sample:?}");
                assert!(
                    client_quality
                        .observe(true)
                        .response_delay_us
                        .is_none_or(|n| n < 1000)
                );
                let host = host_timing.snapshot();
                let client = client_timing.snapshot();
                assert!(
                    host["max_us"]["native_pending_age"].as_u64().unwrap() >= 150_000,
                    "{host}"
                );
                assert!(
                    client["max_us"]["peer_update_late"].as_u64().unwrap() >= 150_000,
                    "{client}"
                );
                assert!(host["transport"]["udp_tx"].as_u64().unwrap() > 0);
                progress.send_replace(false);
            } else {
                stop.send(()).unwrap();
            }
            let result = timeout(
                Duration::from_millis(yalis_core::OWNER_STALL_MS + 1000),
                task,
            )
            .await
            .unwrap()
            .unwrap();
            if stall {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("progress lease expired")
                );
            } else {
                result.unwrap();
            }
            drop(physical);
            timeout(Duration::from_millis(500), source)
                .await
                .unwrap()
                .unwrap();
            let (_, report) = timeout(Duration::from_millis(500), client_task)
                .await
                .unwrap()
                .unwrap();
            assert!(
                report.contains("\"downs\":4")
                    && report.contains("\"ups\":4")
                    && report.contains("\"held_after_cleanup\":0"),
                "{report}"
            );
        }
    })
    .await
    .unwrap();
}
