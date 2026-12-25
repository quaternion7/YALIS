use crate::{Result, SessionCleanupFailure};
use std::{collections::BTreeMap, io, path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{mpsc, watch},
    task::JoinSet,
    time::{Instant, MissedTickBehavior, interval, timeout},
};
use yalis_core::{CLEANUP_MS, Epoch, OWNER_STALL_MS, PROBE_INTERVAL_MS};
use yalis_runtime::{WORKER_MODEL_CAPABILITY, worker_frame};
use yalis_transport::{FrameReader, FrameWriter, Link};
use yalis_wire::{Frame, MAX_FRAME, REQUIRED_CAPABILITIES, decode};

// Input expiry remains independent. Process exit/reaping allows scheduler
// grace so a busy native worker is not declared dead after an input deadline.
const REAP_BUDGET: Duration = Duration::from_millis(OWNER_STALL_MS - CLEANUP_MS);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerMode {
    Native,
    ModelOnly,
}
impl WorkerMode {
    fn capabilities(self) -> u64 {
        REQUIRED_CAPABILITIES
            | crate::FEATURE_CAPABILITY
            | if self == Self::ModelOnly {
                WORKER_MODEL_CAPABILITY
            } else {
                0
            }
    }
}

/// The installed application derives this path from its package, never peer
/// input or a configurable arbitrary command. ModelOnly is development tooling.
pub struct WorkerSpec {
    pub executable: PathBuf,
    pub mode: WorkerMode,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

pub fn new_session_hello(mode: WorkerMode) -> Result<Frame> {
    let mut session = [0; 16];
    getrandom::fill(&mut session).map_err(|e| invalid(e.to_string()))?;
    Ok(Frame::Hello {
        epoch: Epoch { session, route: 0 },
        capabilities: mode.capabilities(),
    })
}

pub fn validate_session_hello(frame: &Frame, epoch: Epoch, mode: WorkerMode) -> Result<()> {
    Link::validate_hello(frame, epoch)?;
    if epoch.route != 0 {
        return Err(invalid("Connection hello requires route zero").into());
    }
    let Frame::Hello { capabilities, .. } = frame else {
        return Err(invalid("Expected hello").into());
    };
    if (capabilities & WORKER_MODEL_CAPABILITY != 0) != (mode == WorkerMode::ModelOnly) {
        return Err(invalid("Native/model sink mismatch; no input authority granted").into());
    }
    Ok(())
}

enum WorkerOutput {
    Frame(Frame),
    #[cfg(target_os = "linux")]
    Modifiers(u8),
}

async fn read_worker(reader: &mut (impl AsyncRead + Unpin)) -> Result<WorkerOutput> {
    let count = reader.read_u32().await? as usize;
    #[cfg(target_os = "linux")]
    if count == yalis_runtime::MODIFIER_PACKET_LEN {
        let mask = reader.read_u8().await?;
        if mask > 15 {
            return Err(invalid("Invalid worker modifiers").into());
        }
        return Ok(WorkerOutput::Modifiers(mask));
    }
    if count == 0 || count > MAX_FRAME {
        return Err(invalid("Worker frame length limit").into());
    }
    let mut bytes = vec![0; count];
    reader.read_exact(&mut bytes).await?;
    Ok(WorkerOutput::Frame(decode(&bytes)?))
}

fn notify(errors: &watch::Sender<Option<String>>, error: impl std::fmt::Display) {
    errors.send_if_modified(|current| {
        if current.is_none() {
            *current = Some(error.to_string());
            true
        } else {
            false
        }
    });
}

fn bounded_send(sender: &mpsc::Sender<Frame>, frame: Frame) -> Result<()> {
    sender
        .try_send(frame)
        .map_err(|_| invalid("Service control-writer queue unavailable or full"))?;
    Ok(())
}

async fn enqueue_lane<T>(sender: &mpsc::Sender<T>, frame: T, lane: &str) -> Result<()> {
    // Each reader is independent. Let a bounded queue backpressure its reader
    // instead of treating a transient scheduling/burst backlog as session loss.
    // The coordinator and native worker keep their own progress/ownership leases;
    // session cancellation aborts a blocked reader without retrying its frame.
    sender
        .send(frame)
        .await
        .map_err(|_| invalid(format!("Service {lane} queue closed")))?;
    Ok(())
}

/// A destination session owns one child input worker. Readers and the control
/// writer are independent tasks with bounded queues; neither a blocked input
/// stream nor a blocked network writer stops the worker's own lease timer.
pub struct ClientSession {
    link: Link,
    epoch: Epoch,
    child: Child,
    input: Option<ChildStdin>,
    output: Option<ChildStdout>,
    control: Option<(FrameWriter, FrameReader)>,
    tasks: JoinSet<()>,
    stderr: Option<tokio::task::JoinHandle<String>>,
    route: watch::Sender<&'static str>,
    log: Option<crate::EventLog>,
    quality: Option<std::sync::Arc<crate::QualityMonitor>>,
    features: Option<std::sync::Arc<crate::FeatureHub>>,
    features_supported: bool,
    interactions: Option<std::sync::Arc<crate::InteractionHub>>,
    interactions_supported: bool,
    edges_supported: bool,
    files_supported: bool,
    overview_supported: u64,
    audio_supported: bool,
}

impl ClientSession {
    pub async fn start_coordinated(link: Link, spec: WorkerSpec) -> Result<Self> {
        crate::multi_peer::negotiate(&link, crate::ConfiguredRole::Client, spec.mode).await?;
        Self::start(link, spec).await
    }
    pub async fn start(link: Link, spec: WorkerSpec) -> Result<Self> {
        let (mut writer, mut reader) =
            timeout(Duration::from_secs(5), link.accept_control()).await??;
        let hello = timeout(Duration::from_secs(5), reader.receive()).await??;
        let epoch = hello.epoch();
        validate_session_hello(&hello, epoch, spec.mode)?;
        let mut command = Command::new(spec.executable);
        #[cfg(target_os = "linux")]
        if spec.mode == WorkerMode::Native {
            command.env(yalis_runtime::WORKER_MODIFIERS_ENV, "1");
        }
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        command
            .args([
                if spec.mode == WorkerMode::Native {
                    "--native-client"
                } else {
                    "--model-client"
                },
                "--inherited-stdio",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| invalid("Missing private worker input"))?;
        let mut output = child
            .stdout
            .take()
            .ok_or_else(|| invalid("Missing private worker output"))?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| invalid("Missing worker diagnostics"))?
            .take(4096);
        let mut stderr = tokio::spawn(async move {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text).await;
            text
        });
        let startup: Result<()> = async {
            timeout(
                Duration::from_secs(5),
                input.write_all(&worker_frame(&Frame::Hello {
                    epoch,
                    capabilities: spec.mode.capabilities(),
                })?),
            )
            .await??;
            let response = match timeout(Duration::from_secs(5), read_worker(&mut output)).await?? {
                WorkerOutput::Frame(frame) => frame,
                #[cfg(target_os = "linux")]
                WorkerOutput::Modifiers(_) => return Err(invalid("Expected worker hello").into()),
            };
            validate_session_hello(&response, epoch, spec.mode)?;
            writer
                .send(&Frame::Hello {
                    epoch,
                    capabilities: spec.mode.capabilities() | if matches!(hello, Frame::Hello {capabilities,..} if capabilities & crate::interactions::INTERACTION_CAPABILITY != 0) { crate::interactions::INTERACTION_CAPABILITY } else {0}
                    | if matches!(hello, Frame::Hello {capabilities,..} if capabilities & crate::interactions::EDGE_CONTROL_CAPABILITY != 0) {crate::interactions::EDGE_CONTROL_CAPABILITY} else {0}
                    | match hello {Frame::Hello{capabilities,..} => capabilities & (crate::interactions::FILE_CAPABILITY | yalis_transport::DESKTOP_OVERVIEW_CAPABILITY | yalis_transport::LINK_REPORT_CAPABILITY | yalis_transport::SHORTCUT_CAPABILITY), _=>0}
                    | if matches!(hello, Frame::Hello {capabilities,..} if capabilities & yalis_transport::AUDIO_CAPABILITY != 0) {yalis_transport::AUDIO_CAPABILITY} else {0},
                })
                .await?;
            Ok(())
        }
        .await;
        if let Err(error) = startup {
            link.close();
            drop(input);
            drop(output);
            let cleanup: Result<()> = async {
                if child.try_wait()?.is_none() {
                    child.start_kill()?;
                    timeout(REAP_BUDGET, child.wait())
                        .await
                        .map_err(|_| invalid("Starting input worker termination unconfirmed"))??;
                }
                Ok(())
            }
            .await;
            if let Err(error) = cleanup {
                stderr.abort();
                return Err(SessionCleanupFailure::new(error).into());
            }
            let diagnostics = match timeout(Duration::from_millis(CLEANUP_MS), &mut stderr).await {
                Ok(Ok(text)) => text.trim().to_owned(),
                _ => {
                    stderr.abort();
                    String::new()
                }
            };
            return Err(invalid(format!(
                "Input worker startup failed: {error}; {diagnostics}"
            ))
            .into());
        }
        Ok(Self {
            link,
            epoch,
            child,
            input: Some(input),
            output: Some(output),
            control: Some((writer, reader)),
            tasks: JoinSet::new(),
            stderr: Some(stderr),
            route: watch::channel("Host").0,
            log: None,
            quality: None,
            features: None,
            interactions: None,
            overview_supported: match hello {
                Frame::Hello { capabilities, .. } => capabilities,
                _ => 0,
            },
            audio_supported: matches!(hello,Frame::Hello{capabilities,..} if capabilities & yalis_transport::AUDIO_CAPABILITY != 0),
            files_supported: matches!(hello,Frame::Hello{capabilities,..} if capabilities & crate::interactions::FILE_CAPABILITY != 0),
            edges_supported: matches!(hello,Frame::Hello{capabilities,..} if capabilities & crate::interactions::EDGE_CONTROL_CAPABILITY != 0),
            interactions_supported: matches!(hello,Frame::Hello{capabilities,..} if capabilities & crate::interactions::INTERACTION_CAPABILITY != 0),
            features_supported: matches!(hello,Frame::Hello{capabilities,..} if capabilities & crate::FEATURE_CAPABILITY != 0),
        })
    }

    pub fn set_features(&mut self, features: std::sync::Arc<crate::FeatureHub>) {
        features.route(0);
        self.features = Some(features);
    }
    pub fn set_interactions(&mut self, hub: std::sync::Arc<crate::InteractionHub>) {
        self.interactions = Some(hub);
    }
    pub fn worker_id(&self) -> Option<u32> {
        self.child.id()
    }
    pub fn set_log(&mut self, log: crate::EventLog) {
        self.log = Some(log);
    }
    pub fn set_quality(&mut self, quality: std::sync::Arc<crate::QualityMonitor>) {
        quality.connected(true);
        self.quality = Some(quality);
    }
    pub fn route_status(&self) -> watch::Receiver<&'static str> {
        self.route.subscribe()
    }

    pub async fn run(&mut self) -> Result<()> {
        self.run_until(std::future::pending()).await
    }

    pub async fn run_until(&mut self, stop: impl std::future::Future<Output = ()>) -> Result<()> {
        let overview = self.overview_supported;
        if self.audio_supported
            && let Some(hub) = self.interactions.clone()
        {
            let link = self.link.clone();
            self.tasks.spawn(async move {
                let _ =
                    yalis_transport::roster_offers(link, false, hub.audio.clone(), overview).await;
            });
        }
        if self.features_supported
            && let Some(features) = self.features.clone()
        {
            self.tasks.spawn(crate::feature_lane(
                self.link.clone(),
                false,
                features,
                self.log.clone(),
            ));
        }
        let edges_supported = self.edges_supported;
        let files_supported = self.files_supported;
        if self.interactions_supported
            && let Some(hub) = self.interactions.clone()
        {
            let link = self.link.clone();
            let log = self.log.clone();
            self.tasks.spawn(async move {
                while !link.is_closed() {
                    let _ = yalis_transport::serve_interaction_ui_with_features(
                        &link,
                        hub.clone(),
                        edges_supported,
                        files_supported,
                    )
                    .await;
                    if let Some(log) = &log {
                        log.event(
                            "interactions_ended",
                            "Optional UI/clipboard stream; input stays independent",
                        );
                    }
                    tokio::time::sleep(Duration::from_millis(750)).await;
                }
            });
        }
        let result = tokio::select! {result=self.run_inner()=>result,_=stop=>Ok(())};
        self.link.close();
        if let Some(quality) = &self.quality {
            quality.connected(false);
        }
        self.tasks.abort_all();
        self.input.take();
        self.output.take();
        let cleanup: Result<()> = async {
            // Normal EOF gets cleanup time; a frozen owned child is killed.
            if !matches!(
                timeout(Duration::from_millis(CLEANUP_MS), self.child.wait()).await,
                Ok(Ok(_))
            ) {
                self.child.start_kill()?;
                timeout(REAP_BUDGET, self.child.wait())
                    .await
                    .map_err(|_| {
                        invalid("Input worker did not terminate within cleanup budget")
                    })??;
            }
            Ok(())
        }
        .await;
        cleanup.map_err(SessionCleanupFailure::new)?;
        self.route.send_replace("Host");
        result
    }

    pub async fn diagnostics(&mut self) -> String {
        if let Some(mut task) = self.stderr.take() {
            match timeout(Duration::from_millis(CLEANUP_MS), &mut task).await {
                Ok(Ok(text)) => text,
                _ => {
                    task.abort();
                    String::new()
                }
            }
        } else {
            String::new()
        }
    }

    async fn run_inner(&mut self) -> Result<()> {
        let (mut writer, mut reader) = self
            .control
            .take()
            .ok_or_else(|| invalid("Session already run"))?;
        let mut input = self
            .input
            .take()
            .ok_or_else(|| invalid("Worker input missing"))?;
        let mut output = self
            .output
            .take()
            .ok_or_else(|| invalid("Worker output missing"))?;
        let (control_send, mut control) = mpsc::channel(8);
        let (state_send, mut state) = mpsc::channel(64);
        let (input_send, mut records) = mpsc::channel(16);
        let (out_send, mut worker) = mpsc::channel(64);
        let (write_send, mut write) = mpsc::channel(8);
        let (errors, mut error) = watch::channel(None::<String>);
        let failed = errors.clone();
        self.tasks.spawn(async move {
            loop {
                match reader.receive().await {
                    Ok(frame) if !matches!(frame, Frame::Hello { .. }) => {
                        if let Err(e) = enqueue_lane(&control_send, frame, "control-reader").await {
                            notify(&failed, e);
                            return;
                        }
                    }
                    Ok(_) => {
                        notify(&failed, "Repeated connection hello");
                        return;
                    }
                    Err(e) => {
                        notify(&failed, e);
                        return;
                    }
                }
            }
        });
        let link = self.link.clone();
        let failed = errors.clone();
        self.tasks.spawn(async move {
            let result: Result<()> = async {
                let mut reader = link.accept_input().await?;
                loop {
                    enqueue_lane(&input_send, reader.receive().await?, "input-history").await?;
                }
            }
            .await;
            if let Err(e) = result {
                notify(&failed, e);
            }
        });
        let link = self.link.clone();
        let failed = errors.clone();
        let quality = self.quality.clone();
        self.tasks.spawn(async move {
            loop {
                match link.receive_datagram().await {
                    Ok(frame)
                        if matches!(frame, Frame::SnapshotPart(_) | Frame::Records { .. }) =>
                    {
                        if let (Some(q), Frame::SnapshotPart(part)) = (&quality, &frame) {
                            q.peer_update(part.epoch, part.state_seq);
                        }
                        if let Err(e) = enqueue_lane(&state_send, frame, "datagram-reader").await {
                            notify(&failed, e);
                            return;
                        }
                    }
                    Ok(_) => {
                        notify(&failed, "Wrong destination datagram direction");
                        return;
                    }
                    Err(e) => {
                        notify(&failed, e);
                        return;
                    }
                }
            }
        });
        let failed = errors.clone();
        self.tasks.spawn(async move {
            loop {
                match read_worker(&mut output).await {
                    Ok(frame) => {
                        if let Err(e) = enqueue_lane(&out_send, frame, "worker-output").await {
                            notify(&failed, e);
                            return;
                        }
                    }
                    Err(e) => {
                        notify(&failed, e);
                        return;
                    }
                }
            }
        });
        let failed = errors.clone();
        self.tasks.spawn(async move {
            while let Some(frame) = write.recv().await {
                match timeout(Duration::from_millis(OWNER_STALL_MS), writer.send(&frame)).await {
                    Ok(Ok(())) => (),
                    Ok(Err(e)) => {
                        notify(&failed, e);
                        return;
                    }
                    Err(e) => {
                        notify(&failed, e);
                        return;
                    }
                }
            }
        });
        let mut pending = BTreeMap::new();
        let mut probe_id = 0_u64;
        let mut deadline = Instant::now() + Duration::from_millis(OWNER_STALL_MS);
        let mut next_probe = Instant::now();
        let mut timer = interval(Duration::from_millis(5));
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut last_tick = Instant::now();
        loop {
            let frame = tokio::select! {biased;
                _=error.changed()=>return Err(invalid(error.borrow().clone().unwrap_or_else(||"Service lane closed".into())).into()),
                _=timer.tick()=>{
                    let now=Instant::now();
                    if let Some(q)=&self.quality && q.is_collecting() {
                        q.network(&self.link);
                        q.timing(crate::TimingStage::SessionTickLate, now.duration_since(last_tick).saturating_sub(Duration::from_millis(5)));
                        if let Some(sent)=pending.values().next() {q.native_pending(now.duration_since(*sent));}
                    }
                    last_tick=now;
                    if now>=deadline {return Err(invalid("Input worker progress lease expired").into());}
                    pending.retain(|_,sent:&mut Instant|now.duration_since(*sent)<Duration::from_millis(OWNER_STALL_MS));
                    if now<next_probe {continue;}
                    probe_id=probe_id.checked_add(1).filter(|n|*n<u64::MAX).ok_or_else(||invalid("Worker probe counter exhausted"))?;
                    pending.insert(probe_id,now);next_probe=now+Duration::from_millis(PROBE_INTERVAL_MS);
                    Frame::Probe {epoch:self.epoch,id:probe_id}
                },
                frame=worker.recv()=>{
                    let frame=match frame.ok_or_else(||invalid("Worker output queue closed"))? {
                        WorkerOutput::Frame(frame) => frame,
                        #[cfg(target_os = "linux")]
                        WorkerOutput::Modifiers(mask) => {
                            if let Some(features) = &self.features {
                                features.applied_modifiers.store(mask, std::sync::atomic::Ordering::Relaxed);
                            }
                            continue;
                        }
                    };
                    if let Frame::Probe {epoch,id}=frame && epoch==self.epoch {
                        if let Some(sent)=pending.remove(&id) {
                            if let Some(q)=&self.quality {q.native_round_trip(sent.elapsed());}
                            let candidate=sent+Duration::from_millis(OWNER_STALL_MS);if Instant::now()<candidate {deadline=deadline.max(candidate);}
                        }
                        continue;
                    }
                    if frame.epoch().session!=self.epoch.session || frame.epoch().route==0 {
                        return Err(invalid("Input-worker epoch mismatch").into());
                    }
                    match frame {
                        Frame::Ready(_)=>{self.route.send_replace("Switching");bounded_send(&write_send,frame)?;},
                        Frame::Commit(epoch)=>{if let Some(features)=&self.features{features.route(epoch.route);}
                            if let Some(q)=&self.quality {q.peer_period(yalis_core::HEARTBEAT_MS);}self.route.send_replace("Client");bounded_send(&write_send,frame)?;},
                        Frame::Close {..}=>{if let Some(features)=&self.features{features.route(0);}
                            if let Some(q)=&self.quality {q.peer_period(0);}self.route.send_replace("Host");bounded_send(&write_send,frame)?;},
                        Frame::Fault {code,..}=>{
                            if let Some(features)=&self.features{features.route(0);}
                            if let Some(log)=&self.log {log.event("route_fault",format!("destination_code={code}; {}",self.link.diagnostics()));}
                            self.route.send_replace("Recovering");bounded_send(&write_send,frame)?;
                        },
                        Frame::Probe {..}|Frame::AppliedAck {..}=>self.link.send_datagram(&frame)?,
                        _=>return Err(invalid("Unexpected input-worker output").into()),
                    }
                    continue;
                },
                frame=control.recv()=>frame.ok_or_else(||invalid("Control queue closed"))?,
                frame=state.recv()=>frame.ok_or_else(||invalid("State queue closed"))?,
                frame=records.recv()=>frame.ok_or_else(||invalid("Input queue closed"))?,
            };
            // Cancellation after a partial IPC write ends this session/child.
            let writing = Instant::now();
            let written = timeout(
                Duration::from_millis(yalis_core::IPC_IO_MS),
                input.write_all(&worker_frame(&frame)?),
            )
            .await;
            if let Some(q) = &self.quality {
                q.timing(crate::TimingStage::WorkerWrite, writing.elapsed());
            }
            written??;
        }
    }
}

impl Drop for ClientSession {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(features) = &self.features {
            features
                .applied_modifiers
                .store(0, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(quality) = &self.quality {
            quality.connected(false);
        }
        self.link.close();
        self.tasks.abort_all();
        let _ = self.child.start_kill();
        if let Some(task) = self.stderr.take() {
            task.abort();
        }
    }
}

#[cfg(test)]
mod lane_tests {
    use super::*;
    use std::{future::Future, task::Poll};

    fn frame(id: u64) -> Frame {
        Frame::Probe {
            epoch: Epoch {
                session: [1; 16],
                route: 1,
            },
            id,
        }
    }

    #[tokio::test]
    async fn full_reader_queue_waits_and_preserves_order_while_control_remains_live() {
        let (send, mut receive) = mpsc::channel(16);
        for id in 1..=16 {
            enqueue_lane(&send, frame(id), "input-history")
                .await
                .unwrap();
        }
        let pending = enqueue_lane(&send, frame(17), "input-history");
        tokio::pin!(pending);
        assert!(
            std::future::poll_fn(|cx| Poll::Ready(pending.as_mut().poll(cx).is_pending())).await
        );

        let (control, mut controls) = mpsc::channel(1);
        enqueue_lane(&control, frame(99), "control-reader")
            .await
            .unwrap();
        assert!(matches!(
            controls.recv().await,
            Some(Frame::Probe { id: 99, .. })
        ));

        assert!(matches!(
            receive.recv().await,
            Some(Frame::Probe { id: 1, .. })
        ));
        timeout(Duration::from_secs(1), pending)
            .await
            .unwrap()
            .unwrap();
        for expected in 2..=17 {
            assert!(
                matches!(receive.recv().await, Some(Frame::Probe { id, .. }) if id == expected)
            );
        }
        assert!(receive.try_recv().is_err());
    }

    #[tokio::test]
    async fn closed_reader_names_its_lane() {
        let (send, receive) = mpsc::channel(1);
        drop(receive);
        let error = enqueue_lane(&send, frame(1), "input-history")
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "Service input-history queue closed");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod modifier_tests {
    use super::*;

    #[tokio::test]
    async fn private_modifier_update_is_bounded_and_does_not_consume_the_next_frame() {
        let mut bytes = vec![0, 0, 0, 1, 9];
        bytes.extend(
            worker_frame(&Frame::Probe {
                epoch: Epoch {
                    session: [1; 16],
                    route: 1,
                },
                id: 22,
            })
            .unwrap(),
        );
        let mut pipe = bytes.as_slice();
        assert!(matches!(
            read_worker(&mut pipe).await.unwrap(),
            WorkerOutput::Modifiers(9)
        ));
        assert!(matches!(
            read_worker(&mut pipe).await.unwrap(),
            WorkerOutput::Frame(Frame::Probe { id: 22, .. })
        ));
        assert!(read_worker(&mut &[0, 0, 0, 1, 16][..]).await.is_err());
        assert!(read_worker(&mut &[0, 0, 0, 1][..]).await.is_err());
    }
}
