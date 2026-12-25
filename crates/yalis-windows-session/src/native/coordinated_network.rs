//! Explicit v2 service adapter. Owns networking, never another native capture
//! actor. A service pairs this with one ConfigureCoordinatedHost session helper.
use crate::{SessionStatus, SourceRequest};
use std::{io, net::SocketAddr};
use tokio::{runtime::Runtime, task::JoinHandle};
use yalis_service::{
    SourceEndpoint, WorkerMode, finish_controller,
    multi_peer::{MultiHandle, MultiPeerHost, MultiPeerSettings, MultiStatus},
    source_channel,
};
use yalis_transport::Credentials;

pub struct CoordinatedNetwork {
    runtime: Runtime,
    handle: MultiHandle,
    task: JoinHandle<yalis_service::Result<()>>,
    source: SourceEndpoint,
}
impl CoordinatedNetwork {
    /// Settings are explicit and already trusted; this never imports, saves or
    /// selects the installed single-pair settings. Connect only after the native
    /// helper reports source_ready. Restart it with new network session IDs.
    pub fn start(
        settings: &MultiPeerSettings,
        address: SocketAddr,
        credentials: Credentials,
        quality: Option<std::sync::Arc<yalis_service::QualityMonitor>>,
        interactions: Option<std::sync::Arc<yalis_service::InteractionHub>>,
        log: Option<yalis_service::EventLog>,
    ) -> io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let (port, source) = source_channel();
        let mut settings = settings.clone();
        settings.connect_automatically = false;
        let (host, handle) = runtime
            .block_on(async {
                let (mut host, handle) =
                    MultiPeerHost::bind(&settings, address, credentials, port, WorkerMode::Native)?;
                if let Some(monitor) = quality {
                    host.set_quality(monitor);
                }
                if let Some(hub) = interactions {
                    host.set_interactions(hub, log)?;
                }
                yalis_service::Result::Ok((host, handle))
            })
            .map_err(io::Error::other)?;
        let task = runtime.spawn(host.run());
        Ok(Self {
            runtime,
            handle,
            task,
            source,
        })
    }
    pub fn handle(&self) -> MultiHandle {
        self.handle.clone()
    }
    pub fn replace_roster(&self, settings: MultiPeerSettings) -> io::Result<()> {
        self.runtime
            .block_on(self.handle.replace_roster(settings))
            .map_err(io::Error::other)
    }
    pub fn set_connections(
        &self,
        peers: &std::collections::BTreeSet<yalis_service::multi_peer::PeerId>,
    ) -> io::Result<()> {
        self.handle.set_connections(peers).map_err(io::Error::other)
    }
    pub fn status(&self) -> MultiStatus {
        self.handle.status()
    }
    pub fn requests(&mut self) -> io::Result<Vec<SourceRequest>> {
        let mut requests = Vec::new();
        for _ in 0..64 {
            match self.source.commands.try_recv() {
                Ok(command) => requests.push(SourceRequest::from_command(command)?),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => break,
            }
        }
        Ok(requests)
    }
    pub fn replies(&mut self, status: &mut SessionStatus) -> io::Result<()> {
        for reply in status.source.drain(..) {
            let event = reply.into_event()?;
            if !self.source.events.is_closed() {
                self.source
                    .events
                    .try_send(event)
                    .map_err(|_| io::Error::other("Coordinated source output full"))?;
            }
        }
        Ok(())
    }
    pub fn stop(&self) {
        self.handle.stop();
    }
    pub fn finished(&self) -> bool {
        self.task.is_finished()
    }
    /// While stopping, continue requests -> helper.poll_source -> replies until
    /// finished. Then stop/reap that helper with its genuine cleanup receipt.
    pub fn finish(&mut self) -> io::Result<()> {
        self.stop();
        self.runtime
            .block_on(finish_controller(&mut self.task))
            .map_err(io::Error::other)
    }
}
impl Drop for CoordinatedNetwork {
    fn drop(&mut self) {
        self.stop();
        self.task.abort();
    }
}
