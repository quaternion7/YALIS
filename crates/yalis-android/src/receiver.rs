use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    io,
    net::SocketAddr,
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::mpsc,
    task::JoinSet,
    time::{Instant, MissedTickBehavior, interval, timeout},
};
use yalis_core::{Backend, Change, Epoch, MAX_RECENT};
use yalis_runtime::ClientWorker;
use yalis_transport::{Credentials, Link, PeerEndpoint};
use yalis_wire::{Frame, REQUIRED_CAPABILITIES};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;
pub static STOP: AtomicBool = AtomicBool::new(false);
static STATUS: Mutex<String> = Mutex::new(String::new());
static IDENTITY_LOCK: Mutex<()> = Mutex::new(());
static EVENTS: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static CONNECTED_LINKS: AtomicUsize = AtomicUsize::new(0);
struct ConnectedLink;
impl ConnectedLink {
    fn new() -> Self {
        CONNECTED_LINKS.fetch_add(1, Ordering::AcqRel);
        Self
    }
}
impl Drop for ConnectedLink {
    fn drop(&mut self) {
        CONNECTED_LINKS.fetch_sub(1, Ordering::AcqRel);
    }
}
pub fn connected() -> bool {
    CONNECTED_LINKS.load(Ordering::Acquire) != 0
}

pub fn status() -> String {
    STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}
pub fn set_status(message: impl Into<String>) {
    let message = message.into();
    let mut status = STATUS.lock().unwrap_or_else(|e| e.into_inner());
    let category = |s: &str| s.split(" · ").take(2).collect::<Vec<_>>().join(" · ");
    if category(&status) != category(&message) && !message.is_empty() {
        log_event(message.clone());
    }
    *status = message;
}
pub fn log_event(message: String) {
    let mut events = EVENTS.lock().unwrap_or_else(|e| e.into_inner());
    if events.len() == 64 {
        events.pop_front();
    }
    events.push_back(message);
}
pub fn take_events() -> String {
    EVENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain(..)
        .collect::<Vec<_>>()
        .join("\n")
}
fn failed(text: impl Into<String>) -> Error {
    io::Error::other(text.into()).into()
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    certificate: String,
    key: String,
}

pub fn credentials(directory: &Path) -> Result<Credentials> {
    let _identity_lock = IDENTITY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = directory.join("yalis-identity.json");
    let identity: Identity = if path.exists() {
        serde_json::from_slice(&std::fs::read(&path)?)?
    } else {
        let key = rcgen::KeyPair::generate()?;
        let params = rcgen::CertificateParams::new(vec!["yalis.local".to_owned()])?;
        let certificate = params.self_signed(&key)?;
        let identity = Identity {
            certificate: STANDARD.encode(certificate.der()),
            key: STANDARD.encode(key.serialize_der()),
        };
        let mut file = atomic_write_file::AtomicWriteFile::open(&path)?;
        use std::io::Write;
        file.write_all(&serde_json::to_vec(&identity)?)?;
        file.write_all(b"\n")?;
        file.commit()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        identity
    };
    Ok(Credentials {
        certificate: STANDARD.decode(identity.certificate)?.into(),
        private_key: rustls::pki_types::PrivatePkcs8KeyDer::from(STANDARD.decode(identity.key)?)
            .into(),
    })
}

pub fn public_identity(directory: &Path) -> Result<String> {
    let certificate = credentials(directory)?.certificate;
    let encoded = STANDARD.encode(certificate);
    let mut pem = "-----BEGIN CERTIFICATE-----\n".to_owned();
    for chunk in encoded.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(chunk)?);
        pem.push('\n');
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    Ok(pem)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiverConfig {
    pub directory: String,
    pub host: SocketAddr,
    pub certificate: String,
    pub multi: bool,
}

impl ReceiverConfig {
    pub fn validate(&self) -> Result<rustls::pki_types::CertificateDer<'static>> {
        if self.host.ip().is_unspecified()
            || self.host.port() == 0
            || self.certificate.len() > 16384
        {
            return Err(failed("Invalid host address or certificate size"));
        }
        let pem = self.certificate.trim();
        let body = pem
            .strip_prefix("-----BEGIN CERTIFICATE-----")
            .and_then(|p| p.strip_suffix("-----END CERTIFICATE-----"))
            .ok_or_else(|| failed("Paste the host's exact public certificate"))?;
        let der = STANDARD.decode(
            body.chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>(),
        )?;
        if der.is_empty() || der.len() > 8192 {
            return Err(failed("Invalid host certificate"));
        }
        Ok(der.into())
    }
}

struct Borrowed<'a, B>(&'a mut B);
impl<B: Backend> Backend for Borrowed<'_, B> {
    type Error = B::Error;
    fn apply(&mut self, changes: &[Change]) -> std::result::Result<(), Self::Error> {
        self.0.apply(changes)
    }
    fn release_all(&mut self) -> std::result::Result<(), Self::Error> {
        self.0.release_all()
    }
    fn poll(&mut self) -> std::result::Result<(), Self::Error> {
        self.0.poll()
    }
}

async fn negotiate(link: &Link) -> Result<()> {
    let (mut tx, mut rx) = link.accept_auxiliary().await?;
    let own = [b'Y', b'M', b'P', 2, 1, 0, 0, 0];
    tx.write_all(&own).await?;
    tx.finish()?;
    let mut host = [0; 8];
    rx.read_exact(&mut host).await?;
    rx.read_to_end(0).await?;
    if host != [b'Y', b'M', b'P', 2, 0, 0, 0, 0] {
        return Err(failed("Host role or native-backend mode mismatch"));
    }
    Ok(())
}

// Amortize native RPCs across already queued, contiguous history only. Never
// delay a frame to form a batch, replace history, or cross a route/gap boundary.
fn gather_history(
    mut frame: Frame,
    incoming: &mut mpsc::Receiver<Frame>,
    pending: &mut Option<Frame>,
) -> (Frame, usize) {
    let mut frames = 1;
    if let Frame::Records { epoch, records } = &mut frame {
        while !records.is_empty() && records.len() < MAX_RECENT {
            let Ok(next) = incoming.try_recv() else { break };
            if let Frame::Records {
                epoch: next_epoch,
                records: next_records,
            } = &next
                && next_epoch == epoch
                && !next_records.is_empty()
                && records.len() + next_records.len() <= MAX_RECENT
                && records.last().unwrap().seq.checked_add(1) == Some(next_records[0].seq)
            {
                records.extend_from_slice(next_records);
                frames += 1;
            } else {
                *pending = Some(next);
                break;
            }
        }
    }
    (frame, frames)
}

#[derive(Default)]
struct DeliveryProgress {
    epoch: Option<Epoch>,
    stream_records: u64,
    stream_seq_max: u64,
    stream_gap_frames: u64,
    applied_ack_seq: u64,
    faults: u64,
}
impl DeliveryProgress {
    fn received(&mut self, frame: &Frame) {
        if let Frame::Prepare(epoch) = frame
            && self.epoch.is_none_or(|e| epoch.route > e.route)
        {
            *self = Self {
                epoch: Some(*epoch),
                faults: self.faults,
                ..Self::default()
            };
        }
        if self.epoch != Some(frame.epoch()) {
            return;
        }
        if let Frame::Records { records, .. } = frame {
            if records
                .first()
                .is_some_and(|r| r.seq > self.stream_seq_max.saturating_add(1))
            {
                self.stream_gap_frames += 1;
            }
            self.stream_records += records.len() as u64;
            self.stream_seq_max = records
                .iter()
                .map(|r| r.seq)
                .max()
                .unwrap_or(0)
                .max(self.stream_seq_max);
        }
    }
    fn sent(&mut self, frame: &Frame) {
        if self.epoch != Some(frame.epoch()) {
            return;
        }
        match frame {
            Frame::AppliedAck { history_seq, .. } => {
                self.applied_ack_seq = self.applied_ack_seq.max(*history_seq)
            }
            Frame::Fault { .. } => self.faults += 1,
            _ => {}
        }
    }
    fn summary(&self) -> String {
        // The unacknowledged span is an upper bound, not a lost-event count:
        // ACKs are periodic, and snapshots can carry duplicate/recovered history.
        format!(
            "route={}; stream_records={}; stream_seq_max={}; stream_gap_frames={}; applied_ack_seq={}; unacked_seq_span={}; route_faults={}",
            self.epoch.map_or(0, |e| e.route),
            self.stream_records,
            self.stream_seq_max,
            self.stream_gap_frames,
            self.applied_ack_seq,
            self.stream_seq_max.saturating_sub(self.applied_ack_seq),
            self.faults
        )
    }
}

/// Same ClientWorker/reconciliation as desktop. Network possession grants no input.
pub async fn receive_link<B: Backend>(
    link: Link,
    multi: bool,
    backend: &mut B,
    stop: &AtomicBool,
) -> Result<()>
where
    B::Error: std::fmt::Display,
{
    receive_link_with_interactions(link, multi, backend, stop, None).await
}

pub async fn receive_link_with_interactions<B: Backend>(
    link: Link,
    multi: bool,
    backend: &mut B,
    stop: &AtomicBool,
    interactions: Option<std::sync::Arc<yalis_transport::InteractionHub>>,
) -> Result<()>
where
    B::Error: std::fmt::Display,
{
    let setup = async {
        if multi {
            negotiate(&link).await?;
        }
        let (mut writer, mut reader) = link.accept_control().await?;
        let hello = reader.receive().await?;
        let epoch = hello.epoch();
        Link::validate_hello(&hello, epoch)?;
        if epoch.route != 0
            || !matches!(hello, Frame::Hello { capabilities, .. } if capabilities & (1 << 63) == 0)
        {
            return Err(failed("Expected native host connection hello"));
        }
        let supported = multi
            && interactions.is_some()
            && matches!(hello, Frame::Hello { capabilities, .. } if capabilities & yalis_wire::interaction::INTERACTION_CAPABILITY != 0);
        let audio_supported = supported
            && matches!(hello, Frame::Hello { capabilities, .. } if capabilities & yalis_transport::AUDIO_CAPABILITY != 0);
        let edges_supported = supported
            && matches!(hello,Frame::Hello{capabilities,..} if capabilities & yalis_wire::interaction::EDGE_CONTROL_CAPABILITY != 0);
        writer
            .send(&Frame::Hello {
                epoch,
                capabilities: REQUIRED_CAPABILITIES
                    | if edges_supported {
                        yalis_wire::interaction::EDGE_CONTROL_CAPABILITY
                    } else {
                        0
                    }
                    | if supported {
                        yalis_wire::interaction::INTERACTION_CAPABILITY
                    } else {
                        0
                    }
                    | if audio_supported {
                        yalis_transport::AUDIO_CAPABILITY
                    } else {
                        0
                    },
            })
            .await?;
        Ok::<_, Error>((
            writer,
            reader,
            epoch,
            supported,
            audio_supported,
            edges_supported,
        ))
    };
    let setup = timeout(Duration::from_secs(5), setup);
    tokio::pin!(setup);
    let mut setup_timer = interval(Duration::from_millis(20));
    let (mut writer, mut reader, epoch, interactions_supported, audio_supported, edges_supported) = loop {
        tokio::select! {
            result = &mut setup => break result??,
            _ = setup_timer.tick() => {
                if stop.load(Ordering::Acquire) { link.close(); return Ok(()); }
                backend.poll().map_err(|e| failed(e.to_string()))?;
            }
        }
    };
    let _interactions = if interactions_supported {
        match crate::interactions::InteractionOwner::start(
            link.clone(),
            interactions.as_ref().unwrap().clone(),
            audio_supported,
            edges_supported,
        ) {
            Ok(owner) => Some(owner),
            Err(_) => {
                log_event("Optional interaction thread unavailable; input retained".into());
                None
            }
        }
    } else {
        None
    };
    let mut worker = ClientWorker::new(epoch.session, Borrowed(backend))?;
    #[cfg(target_os = "android")]
    struct EdgeFocus;
    #[cfg(target_os = "android")]
    impl Drop for EdgeFocus {
        fn drop(&mut self) {
            crate::interactions::publish_input(false);
        }
    }
    #[cfg(target_os = "android")]
    let _edge_focus = EdgeFocus;
    let _connected = ConnectedLink::new();
    // Route control has its own bounded lane. Freshness and input retain their
    // receive order: moving a snapshot ahead of queued modifier history could
    // cause an early release before dependent typing has been applied.
    let (control_tx, mut control) = mpsc::channel(64);
    let (input_tx, mut incoming) = mpsc::channel(1024);
    let datagram_tx = input_tx.clone();
    let (outgoing, mut out_rx) = mpsc::channel(1024);
    let mut tasks: JoinSet<Result<()>> = JoinSet::new();
    tasks.spawn(async move {
        loop {
            control_tx
                .send(reader.receive().await?)
                .await
                .map_err(|_| failed("Receiver stopped"))?;
        }
    });
    let input_link = link.clone();
    tasks.spawn(async move {
        let mut reader = input_link.accept_input().await?;
        loop {
            input_tx
                .send(reader.receive().await?)
                .await
                .map_err(|_| failed("Receiver stopped"))?;
        }
    });
    let datagram_link = link.clone();
    tasks.spawn(async move {
        loop {
            datagram_tx
                .send(datagram_link.receive_datagram().await?)
                .await
                .map_err(|_| failed("Receiver stopped"))?;
        }
    });
    tasks.spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            writer.send(&frame).await?;
        }
        Ok(())
    });
    let started = Instant::now();
    let mut last_diagnostics = Instant::now();
    let mut last_loop = Instant::now();
    let (mut frames_seen, mut queue_max, mut batch_max) = (0u64, 0usize, 0usize);
    let (mut loop_gap_max_us, mut work_max_us) = (0u128, 0u128);
    let mut timer = interval(Duration::from_millis(10));
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut pending_input = None;
    let mut delivery = DeliveryProgress::default();
    let result: Result<()> = async {
        loop {
            let (frame, input_lane) = tokio::select! {
                biased;
                result = tasks.join_next() => return Err(failed(format!("Input lane ended: {result:?}"))),
                frame = control.recv() => (Some(frame.ok_or_else(|| failed("Control lane closed"))?), false),
                _ = timer.tick() => (None, false),
                frame = async {
                    if pending_input.is_some() { pending_input.take() } else { incoming.recv().await }
                } => (Some(frame.ok_or_else(|| failed("Input lane closed"))?), true),
            };
            if stop.load(Ordering::Acquire) { return Ok(()); }
            let loop_started = Instant::now();
            loop_gap_max_us = loop_gap_max_us.max(loop_started.duration_since(last_loop).as_micros());
            last_loop = loop_started;
            queue_max = queue_max.max(incoming.len() + control.len());
            let mut output = Vec::new();
            let mut batch = 0;
            if let Some(frame) = frame {
                let (frame, count) = if input_lane {
                    gather_history(frame, &mut incoming, &mut pending_input)
                } else { (frame, 1) };
                batch = count;
                delivery.received(&frame);
                match &frame {
                    Frame::Prepare(epoch) => log_event(format!("Route prepare: route={}; t_ms={}", epoch.route, started.elapsed().as_millis())),
                    Frame::Commit(epoch) => log_event(format!("Route commit: route={}; t_ms={}", epoch.route, started.elapsed().as_millis())),
                    Frame::Close { epoch, .. } => log_event(format!("Host route close: route={}; t_ms={}", epoch.route, started.elapsed().as_millis())),
                    Frame::Fault { epoch, code } => log_event(format!("Host route fault: route={}; code={code}; t_ms={}", epoch.route, started.elapsed().as_millis())),
                    _ => {},
                }
                output.extend(worker.receive(frame, started.elapsed().as_millis() as u64));
            }
            frames_seen += batch as u64;
            batch_max = batch_max.max(batch);
            output.extend(worker.poll_backend(started.elapsed().as_millis() as u64));
            if !worker.usable() {
                return Err(failed("Native backend retired; helper replacement required"));
            }
            for frame in output {
                delivery.sent(&frame);
                if let Frame::Fault { epoch, code } = &frame {
                    log_event(format!("Receiver route fault: route={}; code={code}; t_ms={}", epoch.route, started.elapsed().as_millis()));
                    log_event(format!("Delivery interrupted: {}; t_ms={}", delivery.summary(), started.elapsed().as_millis()));
                }
                if frame.is_control() { outgoing.try_send(frame).map_err(|_| failed("Control writer backlog limit"))?; }
                else { link.send_datagram(&frame)?; }
            }
            let focus = if worker.is_local() { "Standby" } else { "Input on this phone" };
            #[cfg(target_os = "android")]
            crate::interactions::publish_input(!worker.is_local());
            set_status(format!("Connected · {focus} · {:.1} ms RTT", link.rtt().as_secs_f64() * 1000.0));
            work_max_us = work_max_us.max(loop_started.elapsed().as_micros());
            if last_diagnostics.elapsed() >= Duration::from_secs(5) {
                log_event(format!("Network timing: {}", link.diagnostics()));
                log_event(format!("Delivery timing: {}; t_ms={}", delivery.summary(), started.elapsed().as_millis()));
                log_event(format!("Worker timing: frames={frames_seen}; queue_max={queue_max}; batch_max={batch_max}; loop_gap_max_us={loop_gap_max_us}; work_max_us={work_max_us}; t_ms={}", started.elapsed().as_millis()));
                (frames_seen, queue_max, batch_max) = (0, 0, 0);
                (loop_gap_max_us, work_max_us) = (0, 0);
                last_diagnostics = Instant::now();
            }
            // Native Backend calls block this current-thread runtime. Explicitly
            // let QUIC readers/writers run after every bounded history batch;
            // Tokio's operation-count budget alone permits ~128 ms RPC bursts.
            tokio::task::yield_now().await;
        }
    }.await;
    log_event(format!(
        "Delivery link ended: {}; stopped={}; t_ms={}",
        delivery.summary(),
        stop.load(Ordering::Acquire),
        started.elapsed().as_millis()
    ));
    worker.disconnect();
    link.close();
    tasks.abort_all();
    if stop.load(Ordering::Acquire) {
        Ok(())
    } else {
        result
    }
}

pub async fn run_receiver<B: Backend>(
    config: ReceiverConfig,
    backend: &mut B,
    stop: &AtomicBool,
) -> Result<()>
where
    B::Error: std::fmt::Display,
{
    run_receiver_with_interactions(config, backend, stop, None).await
}

pub async fn run_receiver_with_interactions<B: Backend>(
    config: ReceiverConfig,
    backend: &mut B,
    stop: &AtomicBool,
    interactions: Option<std::sync::Arc<yalis_transport::InteractionHub>>,
) -> Result<()>
where
    B::Error: std::fmt::Display,
{
    let pin = config.validate()?;
    #[cfg(target_os = "android")]
    let _audio_configuration = interactions
        .as_ref()
        .map(|hub| crate::audio::configure(pin.as_ref(), hub.audio.clone()));
    let identity = credentials(Path::new(&config.directory))?;
    let endpoint = if config.multi {
        PeerEndpoint::bind_registry("0.0.0.0:0".parse()?, identity, vec![pin])?
    } else {
        PeerEndpoint::bind("0.0.0.0:0".parse()?, identity, pin)?
    };
    let mut timer = interval(Duration::from_millis(20));
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut failures = 0;
    while !stop.load(Ordering::Acquire) {
        set_status("Connecting to trusted host");
        let connecting = timeout(Duration::from_secs(5), endpoint.connect(config.host));
        tokio::pin!(connecting);
        let link = loop {
            tokio::select! {
                result = &mut connecting => break result.map_err(|_| failed("Host connection timeout")).and_then(|r| r),
                _ = timer.tick() => {
                    if stop.load(Ordering::Acquire) { endpoint.close(); return Ok(()); }
                    backend.poll().map_err(|e| failed(e.to_string()))?;
                }
            }
        };
        let result = match link {
            Ok(link) => {
                receive_link_with_interactions(
                    link,
                    config.multi,
                    backend,
                    stop,
                    interactions.clone(),
                )
                .await
            }
            Err(error) => Err(error),
        };
        backend
            .release_all()
            .map_err(|e| failed(format!("Helper cleanup failed: {e}")))?;
        if stop.load(Ordering::Acquire) {
            break;
        }
        failures = (failures + 1).min(6);
        set_status(format!(
            "Reconnecting: {}",
            result
                .err()
                .map_or_else(|| "Host closed".into(), |e| e.to_string())
        ));
        let until = Instant::now() + Duration::from_millis(250 * failures);
        while Instant::now() < until && !stop.load(Ordering::Acquire) {
            timer.tick().await;
            backend.poll().map_err(|e| failed(e.to_string()))?;
        }
    }
    endpoint.close();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn history(epoch: Epoch, seq: u64) -> Frame {
        Frame::Records {
            epoch,
            records: vec![yalis_core::Record {
                seq,
                source_tick: seq,
                change: Change::Motion {
                    x: seq as i32,
                    y: 0,
                },
            }],
        }
    }
    #[test]
    fn history_gathering_preserves_all_records_in_bounded_native_batches() {
        let epoch = Epoch {
            session: [1; 16],
            route: 1,
        };
        let (tx, mut rx) = mpsc::channel(64);
        let expected: Vec<_> = (1..=40).map(|seq| history(epoch, seq)).collect();
        for frame in &expected {
            tx.try_send(frame.clone()).unwrap();
        }
        let mut pending = None;
        let mut actual = Vec::new();
        let mut batches = Vec::new();
        while let Some(first) = pending.take().or_else(|| rx.try_recv().ok()) {
            let (frame, count) = gather_history(first, &mut rx, &mut pending);
            let Frame::Records { records, .. } = frame else {
                panic!("Expected history")
            };
            batches.push(count);
            actual.extend(records);
        }
        let expected: Vec<_> = expected
            .into_iter()
            .flat_map(|f| {
                let Frame::Records { records, .. } = f else {
                    unreachable!()
                };
                records
            })
            .collect();
        assert_eq!(actual, expected);
        assert_eq!(batches, [32, 8]);
    }
    #[test]
    fn history_gathering_stops_at_gaps_nonhistory_and_other_epochs() {
        let epoch = Epoch {
            session: [1; 16],
            route: 1,
        };
        for boundary in [
            history(epoch, 3),
            Frame::Commit(epoch),
            history(Epoch { route: 2, ..epoch }, 2),
        ] {
            let (tx, mut rx) = mpsc::channel(4);
            tx.try_send(boundary.clone()).unwrap();
            tx.try_send(history(epoch, 4)).unwrap();
            let mut pending = None;
            let first = history(epoch, 1);
            assert_eq!(
                gather_history(first.clone(), &mut rx, &mut pending),
                (first, 1)
            );
            assert_eq!(pending, Some(boundary));
            assert_eq!(rx.try_recv().unwrap(), history(epoch, 4));
        }
    }
    #[test]
    fn delivery_progress_distinguishes_pending_history_from_proven_faults() {
        let epoch = Epoch {
            session: [1; 16],
            route: 1,
        };
        let mut delivery = DeliveryProgress::default();
        delivery.received(&Frame::Prepare(epoch));
        delivery.received(&history(epoch, 1));
        delivery.received(&history(epoch, 3));
        assert_eq!(
            (
                delivery.stream_records,
                delivery.stream_gap_frames,
                delivery.applied_ack_seq
            ),
            (2, 1, 0)
        );
        delivery.sent(&Frame::AppliedAck {
            epoch,
            history_seq: 3,
        });
        assert!(delivery.summary().contains("unacked_seq_span=0"));
        delivery.sent(&Frame::Fault { epoch, code: 6 });
        delivery.received(&Frame::Prepare(Epoch { route: 2, ..epoch }));
        assert_eq!(
            (
                delivery.faults,
                delivery.stream_seq_max,
                delivery.applied_ack_seq
            ),
            (1, 0, 0)
        );
    }
    #[test]
    fn rejects_unbounded_or_ambiguous_host_enrollment() {
        for host in ["0.0.0.0:24192", "127.0.0.1:0"] {
            let config = ReceiverConfig {
                directory: String::new(),
                host: host.parse().unwrap(),
                certificate: String::new(),
                multi: true,
            };
            assert!(config.validate().is_err());
        }
        let config = ReceiverConfig {
            directory: String::new(),
            host: "127.0.0.1:24192".parse().unwrap(),
            certificate: "-----BEGIN CERTIFICATE-----\n-----END CERTIFICATE-----".into(),
            multi: true,
        };
        assert!(config.validate().is_err());
    }
}
