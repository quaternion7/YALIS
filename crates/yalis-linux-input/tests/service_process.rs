#![cfg(target_os = "linux")]

use base64::{Engine, engine::general_purpose::STANDARD};
use rustls::pki_types::PrivatePkcs8KeyDer;
use std::{path::PathBuf, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, MissedTickBehavior, interval, timeout},
};
use yalis_core::{Backend, Change, Input};
use yalis_runtime::{HostEffects, HostPhase, HostWorker, PhysicalInput};
use yalis_service::{
    ClientSession, ConfiguredRole, ConnectionController, ConnectionPhase, PeerSettings, Settings,
    SwitchKey, WorkerMode, WorkerSpec, new_session_hello, validate_session_hello,
};
use yalis_transport::{Credentials, FrameReader, FrameWriter, Link, PEER_NAME, PeerEndpoint};
use yalis_wire::Frame;

fn credentials() -> Credentials {
    let cert = rcgen::generate_simple_self_signed(vec![PEER_NAME.into()]).unwrap();
    Credentials {
        certificate: cert.cert.der().clone(),
        private_key: PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
    }
}

#[tokio::test]
async fn failed_worker_startup_retains_diagnostics_and_reaps_the_child() {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let directory = std::env::temp_dir().join(format!(
        "yalis-worker-start-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .unwrap();
    let _cleanup = Cleanup(directory.clone());
    let executable = directory.join("worker");
    std::fs::write(&executable, "#!/bin/sh\nprintf '%s\\n' \"$$\" > \"$0.pid\"\nprintf '%s\\n' 'native-startup-test-diagnostic' >&2\nexit 4\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let host = credentials();
    let client = credentials();
    let hp = host.certificate.clone();
    let cp = client.certificate.clone();
    let source = PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), host, cp).unwrap();
    let destination = PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), client, hp).unwrap();
    let (dial, accept) = tokio::join!(
        destination.connect(source.local_addr().unwrap()),
        source.accept()
    );
    let link = accept.unwrap();
    let (mut writer, _reader) = link.open_control().await.unwrap();
    writer
        .send(&new_session_hello(WorkerMode::ModelOnly).unwrap())
        .await
        .unwrap();
    let result = ClientSession::start(
        dial.unwrap(),
        WorkerSpec {
            executable: executable.clone(),
            mode: WorkerMode::ModelOnly,
        },
    )
    .await;
    let error = result
        .err()
        .expect("Failed worker must not create a session");
    assert!(
        error.to_string().contains("native-startup-test-diagnostic"),
        "{error}"
    );
    let pid = std::fs::read_to_string(executable.with_extension("pid")).unwrap();
    assert!(
        !std::path::Path::new("/proc").join(pid.trim()).exists(),
        "Startup child was not reaped"
    );
}
struct Peer {
    link: Link,
    writer: FrameWriter,
    reader: FrameReader,
    input: FrameWriter,
    _host_endpoint: PeerEndpoint,
    _client_endpoint: Option<PeerEndpoint>,
    host: HostWorker<NoLocalInput>,
    origin: Instant,
    ack: u64,
    gate_input: bool,
}
#[derive(Default)]
struct NoLocalInput;
impl Backend for NoLocalInput {
    type Error = ();
    fn apply(&mut self, changes: &[Change]) -> Result<(), ()> {
        assert!(
            changes.is_empty(),
            "No real or local model input expected in this test"
        );
        Ok(())
    }
    fn release_all(&mut self) -> Result<(), ()> {
        Ok(())
    }
}

async fn pair() -> (Peer, ClientSession) {
    let host = credentials();
    let client = credentials();
    let hp = host.certificate.clone();
    let cp = client.certificate.clone();
    let host_endpoint = PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), host, cp).unwrap();
    let client_endpoint = PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), client, hp).unwrap();
    let (dial, accept) = tokio::join!(
        client_endpoint.connect(host_endpoint.local_addr().unwrap()),
        host_endpoint.accept()
    );
    let link = accept.unwrap();
    let client_link = dial.unwrap();
    let (peer, session) = tokio::join!(
        source(link, host_endpoint, Some(client_endpoint)),
        ClientSession::start(
            client_link,
            WorkerSpec {
                executable: PathBuf::from(env!("CARGO_BIN_EXE_yalis-input-worker")),
                mode: WorkerMode::ModelOnly
            }
        )
    );
    (peer, session.unwrap())
}

async fn source(
    link: Link,
    host_endpoint: PeerEndpoint,
    client_endpoint: Option<PeerEndpoint>,
) -> Peer {
    let (mut writer, mut reader) = link.open_control().await.unwrap();
    let hello = new_session_hello(WorkerMode::ModelOnly).unwrap();
    let epoch = hello.epoch();
    writer.send(&hello).await.unwrap();
    validate_session_hello(
        &reader.receive().await.unwrap(),
        epoch,
        WorkerMode::ModelOnly,
    )
    .unwrap();
    let input = link.open_input().await.unwrap();
    let mut host = HostWorker::new(NoLocalInput, [Input::key(0x45)]).unwrap();
    host.attach(epoch.session).unwrap();
    Peer {
        link,
        writer,
        reader,
        input,
        _host_endpoint: host_endpoint,
        _client_endpoint: client_endpoint,
        host,
        origin: Instant::now(),
        ack: 0,
        gate_input: false,
    }
}
impl Peer {
    fn now(&self) -> u64 {
        self.origin.elapsed().as_millis() as u64
    }
    async fn effects(&mut self, effects: HostEffects) {
        assert!(
            effects.fault.is_none(),
            "Unexpected model source fault: {:?}",
            effects.fault
        );
        for frame in effects.control {
            self.writer.send(&frame).await.unwrap();
        }
        if !self.gate_input {
            for frame in effects.input {
                self.input.send(&frame).await.unwrap();
            }
        }
        for snapshot in effects.snapshots {
            self.link.send_snapshot(&snapshot).unwrap();
        }
    }
    async fn physical(&mut self, input: PhysicalInput) {
        let effects = self.host.physical(1, input, self.now());
        self.effects(effects).await;
    }
    async fn switch(&mut self) {
        if self.host.phase() == HostPhase::Local {
            self.ack = 0;
        }
        self.physical(PhysicalInput::Down(Input::key(0x45))).await;
        self.physical(PhysicalInput::Up(Input::key(0x45))).await;
    }
    async fn drive(&mut self, done: impl Fn(&Self) -> bool) {
        timeout(Duration::from_secs(2), async {
            let mut timer = interval(Duration::from_millis(5));
            timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
            while !done(self) {
                let frame = tokio::select! {
                    frame=self.reader.receive()=>Some(frame.unwrap()),
                    frame=self.link.receive_datagram()=>Some(frame.unwrap()),
                    _=timer.tick()=>None,
                };
                if let Some(frame) = frame {
                    if let Frame::AppliedAck { history_seq, .. } = frame
                        && Some(frame.epoch()) == self.host.epoch()
                    {
                        self.ack = self.ack.max(history_seq);
                    }
                    assert!(
                        frame.epoch().route > 0,
                        "Private supervisor probes must not leak onto the network"
                    );
                    let effects = self.host.receive(frame, self.now());
                    self.effects(effects).await;
                }
                // No physical devices exist in this model source, so the model
                // capture pipeline is drained here. This is not a native proof.
                let effects = self.host.complete_capture_cycle(self.now());
                self.effects(effects).await;
            }
        })
        .await
        .expect("Service model deadline");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quic_and_private_worker_preserve_tap_while_input_stream_is_gated() {
    timeout(Duration::from_secs(8), async {
        let (mut peer, mut session) = pair().await;
        peer.gate_input = true;
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            let result = session
                .run_until(async {
                    let _ = stopped.await;
                })
                .await;
            let diagnostics = session.diagnostics().await;
            (result, diagnostics)
        });
        peer.switch().await;
        // A complete tap during preparation must stay queued until Commit echo.
        peer.physical(PhysicalInput::Down(Input::key(4))).await;
        peer.physical(PhysicalInput::Up(Input::key(4))).await;
        peer.drive(|peer| peer.host.phase() == HostPhase::Remote && peer.ack == 2)
            .await;
        peer.switch().await;
        peer.drive(|peer| peer.host.phase() == HostPhase::Local)
            .await;
        // Reuse the same worker for another epoch, then manually disconnect
        // with a model key still held. EOF must release that owned hold.
        peer.switch().await;
        peer.drive(|peer| peer.host.phase() == HostPhase::Remote)
            .await;
        peer.physical(PhysicalInput::Down(Input::key(4))).await;
        peer.drive(|peer| peer.ack == 1).await;
        stop.send(()).unwrap();
        let (result, diagnostics) = task.await.unwrap();
        result.unwrap();
        assert!(
            diagnostics.contains("\"model_only\":true")
                && diagnostics.contains("\"downs\":2")
                && diagnostics.contains("\"ups\":2")
                && diagnostics.contains("\"held_after_cleanup\":0"),
            "{diagnostics}"
        );
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn frozen_owned_model_worker_is_detected_and_reaped() {
    timeout(Duration::from_secs(8), async {
        let (mut peer, mut session) = pair().await;
        let worker_id = session.worker_id().unwrap();
        let task = tokio::spawn(async move {
            let result = session.run().await;
            let reaped = session.worker_id().is_none();
            (result, reaped)
        });
        peer.switch().await;
        peer.drive(|peer| peer.host.phase() == HostPhase::Remote)
            .await;
        peer.physical(PhysicalInput::Down(Input::key(4))).await;
        peer.drive(|peer| peer.ack == 1).await;
        // Stop only our own model child: no native devices, hooks, or operator input.
        rustix::process::kill_process(
            rustix::process::Pid::from_raw(worker_id as i32).unwrap(),
            rustix::process::Signal::STOP,
        )
        .unwrap();
        let (result, reaped) = timeout(
            Duration::from_millis(yalis_core::OWNER_STALL_MS + 1000),
            task,
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("worker progress lease expired")
        );
        assert!(reaped);
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn controller_disconnect_clears_the_real_model_child_and_disarms_retry() {
    timeout(Duration::from_secs(8), async {
        let host = credentials();
        let client = credentials();
        let hp = host.certificate.clone();
        let cp = client.certificate.clone();
        let endpoint = PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), host, cp).unwrap();
        let settings = Settings {
            schema_version: 1,
            role: ConfiguredRole::Client,
            start_automatically: false,
            connect_automatically: true,
            repeat: yalis_service::RepeatSettings::System {},
            switch: vec![SwitchKey { page: 7, usage: 69 }],
            peer: Some(PeerSettings {
                endpoint: endpoint.local_addr().unwrap(),
                certificate_der_base64: STANDARD.encode(hp),
            }),
        };
        let (controller, handle) =
            ConnectionController::bind(&settings, "127.0.0.1:0".parse().unwrap(), client).unwrap();
        let mut status = handle.subscribe();
        let (completed, mut diagnostics) = mpsc::channel(2);
        let task = tokio::spawn(controller.run(move |link, mut stop| {
            let completed = completed.clone();
            async move {
                // Cancellation must cover startup as well as a ready worker.
                let mut session = tokio::select! {biased;
                    _=stop.wait_for(|stop|*stop)=>return Ok(()),
                    result=ClientSession::start(link,WorkerSpec {
                        executable:PathBuf::from(env!("CARGO_BIN_EXE_yalis-input-worker")),
                        mode:WorkerMode::ModelOnly,
                    })=>result?,
                };
                let result = session
                    .run_until(async {
                        let _ = stop.wait_for(|stop| *stop).await;
                    })
                    .await;
                completed.send(session.diagnostics().await).await.unwrap();
                result
            }
        }));
        let link = endpoint.accept().await.unwrap();
        let mut peer = source(link, endpoint, None).await;
        assert_eq!(peer.host.phase(), HostPhase::Local);
        peer.switch().await;
        peer.drive(|peer| peer.host.phase() == HostPhase::Remote)
            .await;
        peer.physical(PhysicalInput::Down(Input::key(4))).await;
        peer.drive(|peer| peer.ack == 1).await;
        handle.disconnect().unwrap();
        let diagnostics = diagnostics.recv().await.unwrap();
        assert!(
            diagnostics.contains("\"model_only\":true")
                && diagnostics.contains("\"downs\":1")
                && diagnostics.contains("\"ups\":1")
                && diagnostics.contains("\"held_after_cleanup\":0"),
            "{diagnostics}"
        );
        while status.borrow_and_update().phase != ConnectionPhase::Idle {
            status.changed().await.unwrap();
        }
        assert!(!status.borrow().connect_intent);
        // The actual peer remains listening beyond the controller retry delay.
        assert!(
            timeout(Duration::from_millis(400), peer._host_endpoint.accept())
                .await
                .is_err()
        );
        handle.stop().unwrap();
        task.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}
