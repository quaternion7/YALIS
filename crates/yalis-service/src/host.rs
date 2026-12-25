use crate::{Result, SessionCleanupFailure, WorkerMode, new_session_hello, validate_session_hello};
use std::{collections::BTreeMap, io, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    task::JoinSet,
    time::{Instant, MissedTickBehavior, interval, timeout},
};
use yalis_core::{CLEANUP_MS, Epoch, OWNER_STALL_MS, PROBE_INTERVAL_MS};
use yalis_runtime::{HostEffects, fault_from_code, recoverable_route_fault};
use yalis_transport::{FrameReader, FrameWriter, Link};
use yalis_wire::Frame;

/// Private service-to-source operations. The native owner remains alive across
/// network disconnects and finishes HostWorker's Local recovery independently.
#[derive(Debug)]
pub enum SourceCommand {
    Coordinate {
        request: u64,
        activation: u64,
        instruction: crate::multi_peer::CaptureInstruction,
    },
    Attach(Frame),
    Switch {
        session: [u8; 16],
        from: crate::ConfiguredRole,
        route: u64,
    },
    Paste {
        session: [u8; 16],
        from: crate::ConfiguredRole,
        route: u64,
    },
    Receive(Frame),
    Probe {
        id: u64,
    },
    Detach {
        session: [u8; 16],
    },
}
#[derive(Debug)]
pub enum SourceEvent {
    Coordinate(crate::multi_peer::CaptureReport),
    Attached(Frame),
    Effects(HostEffects),
    /// Emit only after a fresh physical drain and successful native backend poll.
    Progress {
        id: u64,
    },
    /// Confirms the old attachment was revoked. Local recovery can still be in
    /// progress in the persistent native owner; another Attach must wait for Local.
    Detached {
        session: [u8; 16],
        confirmed: bool,
    },
}

pub struct SourcePort {
    pub(crate) commands: mpsc::Sender<SourceCommand>,
    pub(crate) events: mpsc::Receiver<SourceEvent>,
}
/// Consumed only by the service's fixed native owner/IPC adapter. Not a UI API.
pub struct SourceEndpoint {
    pub commands: mpsc::Receiver<SourceCommand>,
    pub events: mpsc::Sender<SourceEvent>,
}
pub fn source_channel() -> (SourcePort, SourceEndpoint) {
    let (commands, received) = mpsc::channel(64);
    let (events, produced) = mpsc::channel(64);
    (
        SourcePort {
            commands,
            events: produced,
        },
        SourceEndpoint {
            commands: received,
            events,
        },
    )
}
fn invalid(message: &str) -> io::Error {
    io::Error::other(message)
}
async fn send<T>(channel: &mpsc::Sender<T>, value: T, lane: &str) -> Result<()> {
    // Reader bursts after a scheduler stall are backpressure, not lost input.
    // Cancellation drops the closed session; accepted frames are never retried.
    timeout(Duration::from_millis(OWNER_STALL_MS), channel.send(value))
        .await
        .map_err(|_| invalid(&format!("Source {lane} backpressure deadline expired")))?
        .map_err(|_| invalid(&format!("Source {lane} queue closed")))?;
    Ok(())
}

async fn await_source_revocation(
    events: &mut mpsc::Receiver<SourceEvent>,
    session: [u8; 16],
) -> Result<()> {
    // Confirming revocation across scheduled IPC is not a native release call.
    // Old authority still expires independently; no new owner may attach until
    // the matching acknowledgement and Local recovery have completed.
    timeout(Duration::from_millis(OWNER_STALL_MS + CLEANUP_MS), async {
        loop {
            match events.recv().await {
                Some(SourceEvent::Detached {
                    session: reply,
                    confirmed: true,
                }) if reply == session => return Ok(()),
                Some(SourceEvent::Detached { .. }) | None => {
                    return Err(invalid("Source revocation unconfirmed").into());
                }
                Some(_) => (), // in-flight effects from the closed link
            }
        }
    })
    .await
    .map_err(|_| invalid("Source revocation deadline expired"))?
}

/// Source counterpart to ClientSession. All network IO lives outside the native
/// capture loop. No transport task can authorize a switch or fabricate snapshots.
pub struct HostSession {
    link: Link,
    epoch: Epoch,
    source: SourcePort,
    control: Option<(FrameWriter, FrameReader)>,
    tasks: JoinSet<()>,
    attached: bool,
    log: Option<crate::EventLog>,
    quality: Option<std::sync::Arc<crate::QualityMonitor>>,
    features: Option<std::sync::Arc<crate::FeatureHub>>,
    features_supported: bool,
}
impl HostSession {
    pub async fn start(link: Link, source: SourcePort, mode: WorkerMode) -> Result<Self> {
        let hello = new_session_hello(mode)?;
        let epoch = hello.epoch();
        let mut session = Self {
            link,
            epoch,
            source,
            control: None,
            tasks: JoinSet::new(),
            attached: false,
            log: None,
            quality: None,
            features: None,
            features_supported: false,
        };
        let (mut writer, mut reader) =
            timeout(Duration::from_secs(5), session.link.open_control()).await??;
        timeout(Duration::from_secs(5), writer.send(&hello)).await??;
        let reply = timeout(Duration::from_secs(5), reader.receive()).await??;
        validate_session_hello(&reply, epoch, mode)?;
        send(
            &session.source.commands,
            SourceCommand::Attach(hello),
            "attach",
        )
        .await?;
        session.attached = true;
        let attached: Result<()> = async {
            match timeout(
                Duration::from_millis(OWNER_STALL_MS),
                session.source.events.recv(),
            )
            .await?
            {
                Some(SourceEvent::Attached(reply)) => validate_session_hello(&reply, epoch, mode),
                _ => Err(invalid("Expected source attachment acknowledgement").into()),
            }
        }
        .await;
        if let Err(failure) = attached {
            session.link.close();
            session
                .detach_source()
                .await
                .map_err(SessionCleanupFailure::new)?;
            return Err(failure);
        }
        session.features_supported = matches!(reply,Frame::Hello{capabilities,..} if capabilities & crate::FEATURE_CAPABILITY != 0);
        session.control = Some((writer, reader));
        Ok(session)
    }
    pub fn set_features(&mut self, features: std::sync::Arc<crate::FeatureHub>) {
        features.route(0);
        self.features = Some(features);
    }
    pub fn epoch(&self) -> Epoch {
        self.epoch
    }
    pub fn set_log(&mut self, log: crate::EventLog) {
        self.log = Some(log);
    }
    pub fn set_quality(&mut self, quality: std::sync::Arc<crate::QualityMonitor>) {
        quality.connected(true);
        self.quality = Some(quality);
    }

    pub async fn run_until(&mut self, stop: impl std::future::Future<Output = ()>) -> Result<()> {
        if self.features_supported
            && let Some(features) = self.features.clone()
        {
            self.tasks.spawn(crate::feature_lane(
                self.link.clone(),
                true,
                features,
                self.log.clone(),
            ));
        }
        let result = tokio::select! {biased; _=stop=>Ok(()), result=self.run_inner()=>result};
        self.link.close();
        if let Some(quality) = &self.quality {
            quality.connected(false);
        }
        self.tasks.abort_all();
        self.detach_source()
            .await
            .map_err(SessionCleanupFailure::new)?;
        result
    }

    async fn detach_source(&mut self) -> Result<()> {
        // This request is connection-scoped. Do not kill a persistent source
        // owner or expose Local early while the old remote lease may still live.
        let cleanup: Result<()> = async {
            send(
                &self.source.commands,
                SourceCommand::Detach {
                    session: self.epoch.session,
                },
                "detach",
            )
            .await?;
            await_source_revocation(&mut self.source.events, self.epoch.session).await
        }
        .await;
        cleanup?;
        self.attached = false;
        Ok(())
    }

    async fn run_inner(&mut self) -> Result<()> {
        let (writer, mut reader) = self
            .control
            .take()
            .ok_or_else(|| invalid("Source session already run"))?;
        let input_writer = timeout(Duration::from_secs(5), self.link.open_input()).await??;
        let (received, mut network) = mpsc::channel(64);
        let (controls, control) = mpsc::channel::<Frame>(8);
        let (records, input) = mpsc::channel::<Frame>(16);
        let (errors, mut failed) = watch::channel(None::<String>);
        let error = errors.clone();
        let received_control = received.clone();
        self.tasks.spawn(async move {
            loop {
                let result: Result<()> = async {
                    let frame = reader.receive().await?;
                    if !matches!(
                        frame,
                        Frame::Ready(_)
                            | Frame::Commit(_)
                            | Frame::Close { .. }
                            | Frame::Fault { .. }
                    ) {
                        return Err(invalid("Wrong source control direction").into());
                    }
                    send(&received_control, frame, "control-reader").await
                }
                .await;
                if let Err(e) = result {
                    error.send_replace(Some(e.to_string()));
                    return;
                }
            }
        });
        let link = self.link.clone();
        let error = errors.clone();
        self.tasks.spawn(async move {
            loop {
                let result: Result<()> = async {
                    let frame = link.receive_datagram().await?;
                    if !matches!(frame, Frame::Probe { .. } | Frame::AppliedAck { .. }) {
                        return Err(invalid("Wrong source datagram direction").into());
                    }
                    send(&received, frame, "datagram-reader").await
                }
                .await;
                if let Err(e) = result {
                    error.send_replace(Some(e.to_string()));
                    return;
                }
            }
        });
        self.tasks
            .spawn(write_lane(writer, control, errors.clone()));
        self.tasks
            .spawn(write_lane(input_writer, input, errors.clone()));
        let mut pending = BTreeMap::new();
        let mut probe = 0_u64;
        let mut deadline = Instant::now() + Duration::from_millis(OWNER_STALL_MS);
        let mut timer = interval(Duration::from_millis(PROBE_INTERVAL_MS));
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut last_tick = Instant::now();
        loop {
            tokio::select! {biased;
                _=failed.changed()=>return Err(invalid(&failed.borrow().clone().unwrap_or_else(||"Source lane stopped".into())).into()),
                _=timer.tick()=>{
                    if let Some(features)=&self.features && let Some(action)=features.take_input_action() {
                        let command=match action {
                            crate::FeaturePacket::Switch{from,route}=>SourceCommand::Switch{session:self.epoch.session,from,route},
                            crate::FeaturePacket::Paste{from,route}=>SourceCommand::Paste{session:self.epoch.session,from,route},
                            _=>unreachable!("Only typed native actions enter this mailbox"),
                        };
                        send(&self.source.commands,command, "desktop-action").await?;
                    }
                    let now=Instant::now();
                    if let Some(q)=&self.quality && q.is_collecting() {
                        q.network(&self.link);
                        q.timing(crate::TimingStage::SessionTickLate, now.duration_since(last_tick).saturating_sub(Duration::from_millis(PROBE_INTERVAL_MS)));
                        if let Some(sent)=pending.values().next() {q.native_pending(now.duration_since(*sent));}
                    }
                    last_tick=now;
                    if now>=deadline {return Err(invalid("Source native progress lease expired").into());}
                    pending.retain(|_,sent:&mut Instant|now.duration_since(*sent)<Duration::from_millis(OWNER_STALL_MS));
                    probe=probe.checked_add(1).filter(|n|*n<u64::MAX).ok_or_else(||invalid("Source progress counter exhausted"))?;
                    pending.insert(probe,now);
                    send(&self.source.commands,SourceCommand::Probe{id:probe}, "native-probe").await?;
                },
                frame=network.recv()=>{
                    let frame=frame.ok_or_else(||invalid("Source network queue closed"))?;
                    self.validate_route(&frame)?;
                    if let Some(q)=&self.quality {
                        match &frame {
                            Frame::Commit(_)=>q.peer_period(PROBE_INTERVAL_MS),
                            Frame::Probe{epoch,id}=>q.peer_update(*epoch,*id),
                            _=>(),
                        }
                    }
                    if let Frame::Fault {code,..}=frame {
                        if !fault_from_code(code).is_some_and(recoverable_route_fault) {
                            return Err(invalid(&format!("Peer route fault; code={code}; {}",self.link.diagnostics())).into());
                        }
                        if let Some(log)=&self.log {log.event("route_recovery",format!("peer_code={code}; same connection; {}",self.link.diagnostics()));}
                    }
                    send(&self.source.commands,SourceCommand::Receive(frame), "native-command").await?;
                },
                event=self.source.events.recv()=>match event.ok_or_else(||invalid("Source owner disconnected"))? {
                    SourceEvent::Progress{id}=>{
                        if let Some(sent)=pending.remove(&id) {
                            if let Some(q)=&self.quality {q.native_round_trip(sent.elapsed());}
                            let candidate=sent+Duration::from_millis(OWNER_STALL_MS);
                            if Instant::now()<candidate {deadline=deadline.max(candidate);}
                        }
                    },
                    SourceEvent::Effects(effects)=>{
                        for frame in effects.control {
                            if let Some(features)=&self.features {features.route(if matches!(frame,Frame::Close{..}|Frame::Fault{..}) {0} else {frame.epoch().route});}
                            if matches!(frame,Frame::Close{..}) && let Some(q)=&self.quality {q.peer_period(0);}
                            self.validate_route(&frame)?;
                            if !matches!(frame,Frame::Prepare(_)|Frame::Commit(_)|Frame::Close{..}|Frame::Fault{..}) {return Err(invalid("Wrong native source control direction").into());}
                            send(&controls,frame, "control-writer").await?;
                        }
                        for frame in effects.input {
                            self.validate_route(&frame)?;
                            if !matches!(frame,Frame::Records{..}) {return Err(invalid("Wrong native source history frame").into());}
                            send(&records,frame, "history-writer").await?;
                        }
                        for snapshot in effects.snapshots {
                            if snapshot.epoch.session!=self.epoch.session || snapshot.epoch.route==0 {return Err(invalid("Source snapshot epoch mismatch").into());}
                            self.link.send_snapshot(&snapshot)?;
                        }
                        if let Some(fault)=effects.fault {
                            if !recoverable_route_fault(fault) {return Err(invalid(&format!("Native source route fault; reason={fault:?}; {}",self.link.diagnostics())).into());}
                            if let Some(log)=&self.log {log.event("route_recovery",format!("source_reason={fault:?}; same connection; {}",self.link.diagnostics()));}
                        }
                    },
                    _=>return Err(invalid("Unexpected source lifecycle event").into()),
                }
            }
        }
    }
    fn validate_route(&self, frame: &Frame) -> Result<()> {
        if frame.epoch().session != self.epoch.session || frame.epoch().route == 0 {
            return Err(invalid("Source route epoch mismatch").into());
        }
        Ok(())
    }
}
impl Drop for HostSession {
    fn drop(&mut self) {
        if let Some(quality) = &self.quality {
            quality.connected(false);
        }
        self.link.close();
        self.tasks.abort_all();
        if self.attached {
            let _ = self.source.commands.try_send(SourceCommand::Detach {
                session: self.epoch.session,
            });
        }
    }
}

async fn write_lane(
    mut writer: FrameWriter,
    mut frames: mpsc::Receiver<Frame>,
    errors: watch::Sender<Option<String>>,
) {
    while let Some(frame) = frames.recv().await {
        if !matches!(
            timeout(Duration::from_millis(OWNER_STALL_MS), writer.send(&frame)).await,
            Ok(Ok(()))
        ) {
            errors.send_replace(Some("Source reliable lane write failed".into()));
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_full_source_lane_waits_for_capacity_without_losing_order() {
        let (sender, mut receiver) = mpsc::channel(2);
        send(&sender, 1, "datagram-reader").await.unwrap();
        send(&sender, 2, "datagram-reader").await.unwrap();
        let writing = tokio::spawn(async move { send(&sender, 3, "datagram-reader").await });
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(
            !writing.is_finished(),
            "A short queue burst ended the session"
        );
        assert_eq!(receiver.recv().await, Some(1));
        writing.await.unwrap().unwrap();
        assert_eq!(receiver.recv().await, Some(2));
        assert_eq!(receiver.recv().await, Some(3));
    }

    #[tokio::test]
    async fn source_revocation_ack_survives_short_ipc_scheduling_delay() {
        let session = [7; 16];
        let (send, mut receive) = mpsc::channel(1);
        let peer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            let _ = send
                .send(SourceEvent::Detached {
                    session,
                    confirmed: true,
                })
                .await;
        });
        let result = await_source_revocation(&mut receive, session).await;
        peer.await.unwrap();
        result.expect("An IPC acknowledgement is not the post-expiry native release deadline");
    }

    #[tokio::test]
    async fn source_revocation_requires_a_matching_confirmed_ack() {
        for (reply, confirmed) in [([8; 16], true), ([7; 16], false)] {
            let (send, mut receive) = mpsc::channel(1);
            send.send(SourceEvent::Detached {
                session: reply,
                confirmed,
            })
            .await
            .unwrap();
            assert!(
                await_source_revocation(&mut receive, [7; 16])
                    .await
                    .is_err()
            );
        }
        let (_send, mut receive) = mpsc::channel(1);
        assert!(
            await_source_revocation(&mut receive, [7; 16])
                .await
                .is_err()
        );
    }
}
