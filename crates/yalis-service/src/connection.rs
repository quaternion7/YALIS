use crate::{ConfiguredRole, Result, Settings};
use std::{future::Future, io, net::SocketAddr, time::Duration};
use tokio::{
    sync::watch,
    time::{Instant, sleep_until, timeout},
};
use yalis_core::{CLEANUP_MS, OWNER_STALL_MS};
use yalis_transport::{Credentials, Link, PeerEndpoint};

const RETRY: Duration = Duration::from_millis(250);
const DRAIN: Duration = Duration::from_millis(OWNER_STALL_MS + CLEANUP_MS);
/// Callers must allow the controller to finish its entire ownership drain.
/// This scheduling allowance grants no fresh input or second-owner authority.
pub const CONTROLLER_STOP_MS: u64 = OWNER_STALL_MS + CLEANUP_MS + yalis_core::IPC_IO_MS;

pub async fn finish_controller(task: &mut tokio::task::JoinHandle<Result<()>>) -> Result<()> {
    let completed = timeout(Duration::from_millis(CONTROLLER_STOP_MS), task)
        .await
        .map_err(|_| io::Error::other("Connection controller stop budget expired"))?;
    completed?
}

/// Cleanup of native authority is unconfirmed. Do not reconnect automatically.
#[derive(Debug)]
pub struct SessionCleanupFailure(io::Error);
impl SessionCleanupFailure {
    pub fn new(cause: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self(io::Error::other(cause))
    }
}
impl std::fmt::Display for SessionCleanupFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Session worker cleanup failed: {}", self.0)
    }
}
impl std::error::Error for SessionCleanupFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionPhase {
    Idle,
    Connecting,
    Linked,
    Draining,
    Stopped,
}

/// Link status is not native input readiness or authority to switch remotely.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionStatus {
    pub phase: ConnectionPhase,
    pub connect_intent: bool,
    pub last_error: Option<String>,
}

#[derive(Clone, Copy)]
struct Desired {
    running: bool,
    connect: bool,
    generation: u64,
}

/// Private in-process control. An OS-authenticated IPC layer must wrap this;
/// exposing a socket or dropping the desktop process grants no input authority.
#[derive(Clone)]
pub struct ConnectionHandle {
    desired: watch::Sender<Desired>,
    status: watch::Receiver<ConnectionStatus>,
}

impl ConnectionHandle {
    pub fn status(&self) -> ConnectionStatus {
        self.status.borrow().clone()
    }
    pub fn subscribe(&self) -> watch::Receiver<ConnectionStatus> {
        self.status.clone()
    }
    pub fn connect(&self) -> io::Result<()> {
        self.change(Some(true))
    }
    pub fn disconnect(&self) -> io::Result<()> {
        self.change(Some(false))
    }
    pub fn stop(&self) -> io::Result<()> {
        self.change(None)
    }
    fn change(&self, connect: Option<bool>) -> io::Result<()> {
        let mut failure = None;
        self.desired.send_if_modified(|desired| {
            if !desired.running {
                failure = Some(io::Error::other("Service connection controller is stopped"));
                return false;
            }
            if connect == Some(desired.connect) {
                return false;
            }
            let next = desired.generation.checked_add(1);
            desired.running = connect.is_some() && next.is_some();
            desired.connect = desired.running && connect == Some(true);
            desired.generation = next.unwrap_or(u64::MAX);
            if next.is_none() {
                failure = Some(io::Error::other("Connection generation exhausted"));
            }
            true
        });
        failure.map_or(Ok(()), Err)
    }
}

struct CloseLink(Link);
impl Drop for CloseLink {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Owns one configured peer endpoint and at most one live session. It never
/// captures input or switches a route. Native actors grant that authority only
/// through their Prepare/Ready/Commit handshake and physical switch binding.
pub struct ConnectionController {
    endpoint: PeerEndpoint,
    role: ConfiguredRole,
    peer: SocketAddr,
    desired: watch::Receiver<Desired>,
    // Service ownership survives every UI/control handle being dropped.
    owner: watch::Sender<Desired>,
    status: watch::Sender<ConnectionStatus>,
}

impl ConnectionController {
    pub fn bind(
        settings: &Settings,
        address: SocketAddr,
        credentials: Credentials,
    ) -> Result<(Self, ConnectionHandle)> {
        settings.validate()?;
        let peer = settings
            .peer
            .as_ref()
            .ok_or_else(|| io::Error::other("Configure explicit peer trust before connecting"))?;
        let endpoint = PeerEndpoint::bind(address, credentials, peer.certificate()?)?;
        Self::from_endpoint(
            endpoint,
            settings.role,
            peer.endpoint,
            settings.connect_automatically,
        )
    }

    /// Explicit v2 client path. The caller also uses the coordinated session
    /// handshake; v1 configuration and automatic connection intent are unchanged.
    pub fn bind_coordinated_client(
        settings: &crate::multi_peer::MultiPeerSettings,
        address: SocketAddr,
        credentials: Credentials,
    ) -> Result<(Self, ConnectionHandle)> {
        settings.validate()?;
        if settings.role != ConfiguredRole::Client {
            return Err(io::Error::other("Coordinated client requires Client role").into());
        }
        let peer = settings
            .peers
            .iter()
            .find(|p| p.enabled)
            .ok_or_else(|| io::Error::other("Configure an enabled trusted host"))?;
        let endpoint = PeerEndpoint::bind_registry(
            address,
            credentials,
            vec![peer.connection.certificate()?],
        )?;
        Self::from_endpoint(
            endpoint,
            ConfiguredRole::Client,
            peer.connection.endpoint,
            settings.connect_automatically && peer.connect_automatically,
        )
    }

    fn from_endpoint(
        endpoint: PeerEndpoint,
        role: ConfiguredRole,
        peer: SocketAddr,
        connect: bool,
    ) -> Result<(Self, ConnectionHandle)> {
        let (owner, desired) = watch::channel(Desired {
            running: true,
            connect,
            generation: 0,
        });
        let (status, observed) = watch::channel(ConnectionStatus {
            phase: ConnectionPhase::Idle,
            connect_intent: connect,
            last_error: None,
        });
        let handle = ConnectionHandle {
            desired: owner.clone(),
            status: observed,
        };
        Ok((
            Self {
                endpoint,
                role,
                peer,
                desired,
                owner,
                status,
            },
            handle,
        ))
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.endpoint.local_addr()
    }

    fn publish(&self, phase: ConnectionPhase, error: &Option<String>) {
        self.status.send_replace(ConnectionStatus {
            phase,
            connect_intent: self.desired.borrow().connect,
            last_error: error.clone(),
        });
    }

    /// The installed service supplies its fixed role-specific session runner.
    /// On cancellation it must revoke the old remote epoch, clear its route's
    /// input and reap any session-owned worker. A service-owned source worker
    /// can keep local capture running and finish recovery independently. Its
    /// next attachment must wait for Local. Drop and independent leases cover
    /// forced aborts. Return SessionCleanupFailure if cleanup is unconfirmed;
    /// other errors may be retried after cleanup. No peer/UI supplies this code.
    pub async fn run<R, F>(mut self, mut session: R) -> Result<()>
    where
        R: FnMut(Link, watch::Receiver<bool>) -> F,
        F: Future<Output = Result<()>>,
    {
        let result = self.run_inner(&mut session).await;
        self.owner.send_modify(|desired| {
            desired.running = false;
            desired.connect = false;
        });
        self.endpoint.close();
        let error = result.as_ref().err().map(|e| short_error(e.as_ref()));
        self.publish(ConnectionPhase::Stopped, &error);
        result
    }

    async fn run_inner<R, F>(&mut self, session: &mut R) -> Result<()>
    where
        R: FnMut(Link, watch::Receiver<bool>) -> F,
        F: Future<Output = Result<()>>,
    {
        let mut error = None;
        let mut retry_at = Instant::now();
        loop {
            let desired = *self.desired.borrow_and_update();
            if !desired.running {
                return Ok(());
            }
            if !desired.connect {
                self.publish(ConnectionPhase::Idle, &error);
                self.desired.changed().await?;
                continue;
            }
            self.publish(ConnectionPhase::Connecting, &error);
            tokio::select! {biased;
                changed=self.desired.changed()=>{changed?;retry_at=Instant::now();continue;},
                _=sleep_until(retry_at)=>(),
            }
            let endpoint = &self.endpoint;
            let role = self.role;
            let peer = self.peer;
            let attempt = async move {
                match role {
                    ConfiguredRole::Host => endpoint.accept().await,
                    ConfiguredRole::Client => {
                        timeout(Duration::from_secs(5), endpoint.connect(peer)).await?
                    }
                }
            };
            let link = tokio::select! {biased;
                changed=self.desired.changed()=>{changed?;continue;},
                result=attempt=>match result {
                    Ok(link)=>CloseLink(link),
                    Err(failure)=>{error=Some(short_error(failure.as_ref()));retry_at=Instant::now()+RETRY;continue;},
                }
            };
            // A command racing handshake completion cannot adopt the old link.
            if self.desired.borrow().generation != desired.generation {
                continue;
            }
            error = None;
            self.publish(ConnectionPhase::Linked, &error);
            let (cancel, cancelled) = watch::channel(false);
            let mut active = Box::pin(session(link.0.clone(), cancelled));
            let finished = tokio::select! {biased;
                changed=self.desired.changed()=>{changed?;None},
                failure=link.0.closed()=>{error=Some(short_error(failure.as_ref()));None},
                result=&mut active=>Some(result),
            };
            let manual = self.desired.borrow().generation != desired.generation;
            let remote_clear_at = Instant::now() + DRAIN;
            link.0.close();
            cancel.send_replace(true);
            self.publish(ConnectionPhase::Draining, &error);
            let result = match finished {
                Some(result) => result,
                None => timeout(DRAIN, &mut active).await.map_err(|_| {
                    io::Error::other(
                        "Session cleanup deadline expired; refusing another connection",
                    )
                })?,
            };
            if let Err(failure) = result {
                if failure.is::<SessionCleanupFailure>() {
                    return Err(failure);
                }
                error = Some(short_error(failure.as_ref()));
            }
            drop(active);
            // Even a successful local cleanup must not authorize another route
            // until the remote's fixed lease + cleanup budget has elapsed.
            sleep_until(remote_clear_at).await;
            retry_at = if manual {
                Instant::now()
            } else {
                Instant::now() + RETRY
            };
        }
    }
}

impl Drop for ConnectionController {
    fn drop(&mut self) {
        self.endpoint.close();
        self.owner.send_modify(|desired| {
            desired.running = false;
            desired.connect = false;
        });
        if self.status.borrow().phase != ConnectionPhase::Stopped {
            self.publish(ConnectionPhase::Stopped, &None);
        }
    }
}

fn short_error(error: &dyn std::error::Error) -> String {
    error.to_string().chars().take(160).collect()
}
