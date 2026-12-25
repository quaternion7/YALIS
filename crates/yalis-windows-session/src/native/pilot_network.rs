use crate::{SessionStatus, SourceRequest};
use std::io;
use tokio::{runtime::Runtime, sync::mpsc, task::JoinHandle};
use yalis_service::{
    ConnectionController, ConnectionHandle, HostSession, PILOT_HOST_PORT, PilotConfig,
    SourceCommand, SourceEndpoint, WorkerMode, source_channel,
};

struct PairNetwork {
    runtime: Runtime,
    handle: ConnectionHandle,
    task: JoinHandle<yalis_service::Result<()>>,
    owners: mpsc::Receiver<SourceEndpoint>,
    current: Option<SourceEndpoint>,
    session: Option<[u8; 16]>,
}
impl PairNetwork {
    pub fn status(&self) -> yalis_service::ConnectionStatus {
        self.handle.status()
    }
    pub fn start(
        config: PilotConfig,
        quality: Option<std::sync::Arc<yalis_service::QualityMonitor>>,
        features: Option<std::sync::Arc<yalis_service::FeatureHub>>,
    ) -> io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let (send, owners) = mpsc::channel(1);
        let (controller, handle) = runtime
            .block_on(async {
                ConnectionController::bind(
                    &config.settings,
                    ([0, 0, 0, 0], PILOT_HOST_PORT).into(),
                    config.credentials,
                )
            })
            .map_err(io::Error::other)?;
        let log = std::env::current_exe()
            .ok()
            .and_then(|p| crate::cleanup::helper_directory(&p).ok())
            .and_then(|p| yalis_service::EventLog::new(&p.join("logs"), "network").ok());
        let task = runtime.spawn(controller.run(move |link, mut cancel| {
            let send = send.clone();
            let log = log.clone();
            let quality = quality.clone();
            let features = features.clone();
            async move {
                let (port, endpoint) = source_channel();
                send.try_send(endpoint)
                    .map_err(|_| io::Error::other("Source owner handoff unavailable"))?;
                let mut session = tokio::select! {
                    _=cancel.wait_for(|v|*v)=>return Ok(()),
                    session=HostSession::start(link,port,WorkerMode::Native)=>session?,
                };
                if let Some(log) = &log {
                    session.set_log(log.clone());
                }
                if let Some(quality) = quality {
                    session.set_quality(quality);
                }
                if let Some(features) = features {
                    session.set_features(features);
                }
                let result = session
                    .run_until(async {
                        let _ = cancel.wait_for(|v| *v).await;
                    })
                    .await;
                if let (Some(log), Err(error)) = (&log, &result) {
                    log.event("session_fault", error.to_string());
                }
                result
            }
        }));
        Ok(Self {
            runtime,
            handle,
            task,
            owners,
            current: None,
            session: None,
        })
    }
    pub fn requests(&mut self) -> io::Result<Vec<SourceRequest>> {
        if self.current.is_none() {
            self.current = self.owners.try_recv().ok();
        }
        let mut requests = Vec::new();
        if let Some(owner) = &mut self.current {
            for _ in 0..64 {
                match owner.commands.try_recv() {
                    Ok(command) => {
                        match &command {
                            SourceCommand::Attach(hello) => {
                                self.session = Some(hello.epoch().session)
                            }
                            SourceCommand::Detach { session } if self.session == Some(*session) => {
                                self.session = None
                            }
                            _ => (),
                        }
                        requests.push(SourceRequest::from_command(command)?);
                    }
                    Err(mpsc::error::TryRecvError::Empty) => break,
                    Err(mpsc::error::TryRecvError::Disconnected) => {
                        if let Some(session) = self.session.take() {
                            requests.push(SourceRequest::Detach { session });
                        }
                        self.current = None;
                        break;
                    }
                }
            }
        }
        Ok(requests)
    }
    pub fn replies(&mut self, status: &mut SessionStatus) -> io::Result<()> {
        for reply in status.source.drain(..) {
            if let Some(owner) = &self.current {
                let event = reply.into_event()?;
                if !owner.events.is_closed() {
                    owner
                        .events
                        .try_send(event)
                        .map_err(|_| io::Error::other("Source owner output full"))?;
                }
            }
        }
        Ok(())
    }
    pub fn stop(&self) {
        let _ = self.handle.stop();
    }
    pub fn finished(&self) -> bool {
        self.task.is_finished()
    }
    pub fn finish(&mut self) -> io::Result<()> {
        self.stop();
        self.runtime
            .block_on(yalis_service::finish_controller(&mut self.task))
            .map_err(io::Error::other)
    }
}
impl Drop for PairNetwork {
    fn drop(&mut self) {
        self.stop();
        self.task.abort();
    }
}

/// One installed host network owner. The explicit saved schema selects its
/// protocol; both modes share the same helper cleanup/recovery lifecycle.
pub(super) struct PilotNetwork {
    inner: NetworkKind,
}
enum NetworkKind {
    Pair(PairNetwork),
    Multi(super::CoordinatedNetwork),
}
impl PilotNetwork {
    pub fn start(
        config: PilotConfig,
        quality: Option<std::sync::Arc<yalis_service::QualityMonitor>>,
        features: Option<std::sync::Arc<yalis_service::FeatureHub>>,
        interactions: Option<std::sync::Arc<yalis_service::InteractionHub>>,
        log: Option<yalis_service::EventLog>,
    ) -> io::Result<Self> {
        let inner = if let Some(settings) = config.multi {
            NetworkKind::Multi(super::CoordinatedNetwork::start(
                &settings,
                ([0, 0, 0, 0], PILOT_HOST_PORT).into(),
                config.credentials,
                quality,
                interactions,
                log,
            )?)
        } else {
            NetworkKind::Pair(PairNetwork::start(config, quality, features)?)
        };
        Ok(Self { inner })
    }
    pub fn coordinated(&self) -> bool {
        matches!(self.inner, NetworkKind::Multi(_))
    }
    pub fn replace_roster(
        &self,
        settings: yalis_service::multi_peer::MultiPeerSettings,
    ) -> io::Result<()> {
        match &self.inner {
            NetworkKind::Multi(m) => m.replace_roster(settings),
            NetworkKind::Pair(_) => Err(io::Error::other("Expected coordinated network")),
        }
    }
    pub fn apply_intent(&self, intent: &yalis_service::ConnectionIntent) -> io::Result<()> {
        match &self.inner {
            NetworkKind::Pair(p) => {
                if intent.pair {
                    p.handle.connect()
                } else {
                    p.handle.disconnect()
                }
            }
            NetworkKind::Multi(m) => m.set_connections(&intent.peers),
        }
    }
    pub fn multi_status(&self) -> Option<yalis_service::multi_peer::MultiStatus> {
        match &self.inner {
            NetworkKind::Multi(m) => Some(m.status()),
            _ => None,
        }
    }
    pub fn status(&self) -> yalis_service::ConnectionStatus {
        match &self.inner {
            NetworkKind::Pair(p) => p.status(),
            NetworkKind::Multi(m) => {
                let state = m.status();
                let connect = state.peers.iter().any(|p| p.connect_intent);
                yalis_service::ConnectionStatus {
                    phase: if state.stopped {
                        yalis_service::ConnectionPhase::Stopped
                    } else if state.connected > 0 {
                        yalis_service::ConnectionPhase::Linked
                    } else if connect {
                        yalis_service::ConnectionPhase::Connecting
                    } else {
                        yalis_service::ConnectionPhase::Idle
                    },
                    connect_intent: connect,
                    last_error: state.last_error,
                }
            }
        }
    }
    pub fn requests(&mut self) -> io::Result<Vec<SourceRequest>> {
        match &mut self.inner {
            NetworkKind::Pair(p) => p.requests(),
            NetworkKind::Multi(m) => m.requests(),
        }
    }
    pub fn replies(&mut self, status: &mut SessionStatus) -> io::Result<()> {
        match &mut self.inner {
            NetworkKind::Pair(p) => p.replies(status),
            NetworkKind::Multi(m) => m.replies(status),
        }
    }
    pub fn stop(&self) {
        match &self.inner {
            NetworkKind::Pair(p) => p.stop(),
            NetworkKind::Multi(m) => m.stop(),
        }
    }
    pub fn finished(&self) -> bool {
        match &self.inner {
            NetworkKind::Pair(p) => p.finished(),
            NetworkKind::Multi(m) => m.finished(),
        }
    }
    pub fn finish(&mut self) -> io::Result<()> {
        match &mut self.inner {
            NetworkKind::Pair(p) => p.finish(),
            NetworkKind::Multi(m) => m.finish(),
        }
    }
}
