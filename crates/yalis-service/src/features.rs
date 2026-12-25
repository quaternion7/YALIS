//! Optional desktop features. Bounded, acknowledged mailboxes; no input history.
use crate::{ConfiguredRole, EventLog, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{io::AsyncReadExt, sync::Notify, time::timeout};
use yalis_transport::Link;

pub const FEATURE_CAPABILITY: u64 = 1 << 8;
pub const FEATURE_CHUNK: usize = 16 * 1024;
pub const CLIPBOARD_LIMIT: usize = 8 * 1024 * 1024;
const QUEUE_LIMIT: usize = 8;
const PACKET_LIMIT: usize = 32 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum FeaturePacket {
    Switch {
        from: ConfiguredRole,
        route: u64,
    },
    Paste {
        from: ConfiguredRole,
        route: u64,
    },
    ClipboardRequest {
        id: u64,
    },
    ClipboardStart {
        id: u64,
        mime: String,
        size: usize,
    },
    ClipboardChunk {
        id: u64,
        offset: usize,
        data: String,
    },
    ClipboardEnd {
        id: u64,
    },
    ClipboardError {
        id: u64,
        message: String,
    },
}
impl FeaturePacket {
    pub fn validate(&self) -> io::Result<()> {
        use base64::Engine;
        match self {
            Self::ClipboardStart { mime, size, .. }
                if !matches!(mime.as_str(), "text/plain;charset=utf-8" | "image/png")
                    || *size > CLIPBOARD_LIMIT =>
            {
                return Err(io::Error::other("Clipboard format or size limit"));
            }
            Self::ClipboardChunk { offset, data, .. }
                if *offset > CLIPBOARD_LIMIT
                    || data.len() > FEATURE_CHUNK.div_ceil(3) * 4
                    || base64::engine::general_purpose::STANDARD
                        .decode(data)
                        .map_err(io::Error::other)?
                        .len()
                        > FEATURE_CHUNK =>
            {
                return Err(io::Error::other("Clipboard chunk limit"));
            }
            Self::ClipboardError { message, .. } if message.len() > 256 => {
                return Err(io::Error::other("Clipboard error limit"));
            }
            _ => (),
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeaturePoll {
    pub generation: u64,
    pub ack: u64,
    pub sequence: u64,
    pub outgoing: Option<FeaturePacket>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FeatureReply {
    pub generation: u64,
    pub route: u64,
    pub accepted: u64,
    pub incoming: Option<(u64, FeaturePacket)>,
}
#[derive(Default)]
struct Mailbox {
    generation: u64,
    active: bool,
    accepted: u64,
    next: u64,
    incoming: VecDeque<(u64, FeaturePacket)>,
    outgoing: VecDeque<FeaturePacket>,
    switches: VecDeque<FeaturePacket>,
    route: u64,
}
#[derive(Default)]
pub struct FeatureHub {
    #[cfg(target_os = "linux")]
    pub(crate) applied_modifiers: std::sync::atomic::AtomicU8,
    state: Mutex<Mailbox>,
    outgoing_ready: Notify,
    incoming_space: Notify,
}
impl FeatureHub {
    #[cfg(target_os = "linux")]
    pub fn set_host_modifiers(&self, mask: u8) {
        self.applied_modifiers
            .store(mask & 15, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn poll(
        &self,
        poll: FeaturePoll,
        role: ConfiguredRole,
        focused: bool,
    ) -> io::Result<FeatureReply> {
        if let Some(packet) = &poll.outgoing {
            packet.validate()?;
        }
        let mut s = self.state.lock().unwrap();
        if !s.active {
            return Ok(FeatureReply::default());
        }
        if poll.generation == s.generation {
            while s.incoming.front().is_some_and(|(id, _)| *id <= poll.ack) {
                s.incoming.pop_front();
            }
            if poll.sequence > s.accepted
                && let Some(packet) = poll.outgoing
                && s.outgoing.len() < QUEUE_LIMIT
                && s.switches.len() < QUEUE_LIMIT
            {
                match packet {
                    FeaturePacket::Switch { from, route }
                    | FeaturePacket::Paste { from, route } => {
                        if from != role || !focused || route != s.route {
                            return Err(io::Error::other("Desktop action has stale input focus"));
                        }
                        if role == ConfiguredRole::Host {
                            s.switches.push_back(packet);
                        } else {
                            s.outgoing.push_back(packet);
                        }
                    }
                    _ => s.outgoing.push_back(packet),
                }
                s.accepted = poll.sequence;
            }
        }
        let reply = FeatureReply {
            generation: s.generation,
            route: s.route,
            accepted: s.accepted,
            incoming: s.incoming.front().cloned(),
        };
        drop(s);
        self.outgoing_ready.notify_one();
        self.incoming_space.notify_one();
        Ok(reply)
    }
    pub fn take_input_action(&self) -> Option<FeaturePacket> {
        self.state.lock().unwrap().switches.pop_front()
    }
    pub fn route(&self, route: u64) {
        self.state.lock().unwrap().route = route;
    }
    fn attach(self: &Arc<Self>) -> Attached {
        let mut s = self.state.lock().unwrap();
        let generation = s
            .generation
            .checked_add(1)
            .expect("Feature generation exhausted");
        let route = s.route;
        *s = Mailbox {
            generation,
            route,
            active: true,
            ..Default::default()
        };
        Attached(self.clone(), generation)
    }
    async fn next(&self, generation: u64) -> Result<FeaturePacket> {
        loop {
            let notified = self.outgoing_ready.notified();
            {
                let mut s = self.state.lock().unwrap();
                if s.generation != generation || !s.active {
                    return Err("Feature session ended".into());
                }
                if let Some(packet) = s.outgoing.pop_front() {
                    return Ok(packet);
                }
            }
            notified.await;
        }
    }
    async fn receive(&self, generation: u64, packet: FeaturePacket, host: bool) -> Result<()> {
        packet.validate()?;
        loop {
            let notified = self.incoming_space.notified();
            {
                let mut s = self.state.lock().unwrap();
                if s.generation != generation || !s.active {
                    return Err("Feature session ended".into());
                }
                if let FeaturePacket::Switch { from, .. } | FeaturePacket::Paste { from, .. } =
                    &packet
                {
                    if !host || *from != ConfiguredRole::Client {
                        return Err("Invalid peer input-action direction".into());
                    }
                    if s.switches.len() < QUEUE_LIMIT {
                        s.switches.push_back(packet);
                        return Ok(());
                    }
                } else if s.incoming.len() < QUEUE_LIMIT {
                    s.next = s.next.checked_add(1).ok_or("Feature counter exhausted")?;
                    let id = s.next;
                    s.incoming.push_back((id, packet));
                    return Ok(());
                }
            }
            notified.await;
        }
    }
}
struct Attached(Arc<FeatureHub>, u64);
impl Drop for Attached {
    fn drop(&mut self) {
        let mut s = self.0.state.lock().unwrap();
        if s.generation == self.1 {
            s.active = false;
            s.incoming.clear();
            s.outgoing.clear();
            s.switches.clear();
        }
        drop(s);
        self.0.outgoing_ready.notify_waiters();
        self.0.incoming_space.notify_waiters();
    }
}
/// A failure here disables desktop extras only. It never closes the input link.
pub async fn feature_lane(link: Link, host: bool, hub: Arc<FeatureHub>, log: Option<EventLog>) {
    let result: Result<()> = async {
        let (mut send, mut recv) = timeout(Duration::from_secs(5), async {
            let (mut send, mut recv) = if host {
                link.open_auxiliary().await?
            } else {
                link.accept_auxiliary().await?
            };
            if host {
                send.write_all(b"YALISA01").await?;
            }
            let mut magic = [0; 8];
            recv.read_exact(&mut magic).await?;
            if &magic != b"YALISA01" {
                return Err("Feature lane version mismatch".into());
            }
            if !host {
                send.write_all(b"YALISA01").await?;
            }
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>((send, recv))
        })
        .await??;
        let attached = hub.attach();
        let generation = attached.1;
        if let Some(log) = &log {
            log.event("features_connected", "Independent clipboard/edge stream");
        }
        let writer = async {
            loop {
                let packet = hub.next(generation).await?;
                let bytes = serde_json::to_vec(&packet)?;
                if bytes.len() > PACKET_LIMIT {
                    return Err("Feature packet limit".into());
                }
                send.write_all(&(bytes.len() as u32).to_be_bytes()).await?;
                send.write_all(&bytes).await?;
            }
            #[allow(unreachable_code)]
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        };
        let reader = async {
            loop {
                let length = recv.read_u32().await? as usize;
                if length == 0 || length > PACKET_LIMIT {
                    return Err("Feature packet length limit".into());
                }
                let mut bytes = vec![0; length];
                recv.read_exact(&mut bytes).await?;
                hub.receive(generation, serde_json::from_slice(&bytes)?, host)
                    .await?;
            }
            #[allow(unreachable_code)]
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        };
        tokio::select! { result=writer=>result, result=reader=>result }
    }
    .await;
    if let (Some(log), Err(error)) = (log, result) {
        log.event("feature_lane_stopped", error.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn local_ack_deduplicates_and_reconnect_rejects_old_commands() {
        let hub = Arc::new(FeatureHub::default());
        let first = hub.attach();
        let initial = hub
            .poll(FeaturePoll::default(), ConfiguredRole::Host, true)
            .unwrap();
        let poll = FeaturePoll {
            generation: initial.generation,
            ack: 0,
            sequence: 1,
            outgoing: Some(FeaturePacket::ClipboardRequest { id: 7 }),
        };
        hub.poll(poll.clone(), ConfiguredRole::Host, true).unwrap();
        hub.poll(poll.clone(), ConfiguredRole::Host, true).unwrap();
        assert_eq!(hub.state.lock().unwrap().outgoing.len(), 1);
        hub.receive(
            initial.generation,
            FeaturePacket::ClipboardEnd { id: 7 },
            true,
        )
        .await
        .unwrap();
        let reply = hub
            .poll(
                FeaturePoll {
                    generation: initial.generation,
                    ..Default::default()
                },
                ConfiguredRole::Host,
                true,
            )
            .unwrap();
        let id = reply.incoming.unwrap().0;
        assert!(
            hub.poll(
                FeaturePoll {
                    generation: initial.generation,
                    ack: id,
                    ..Default::default()
                },
                ConfiguredRole::Host,
                true
            )
            .unwrap()
            .incoming
            .is_none()
        );
        drop(first);
        let _second = hub.attach();
        hub.poll(poll, ConfiguredRole::Host, true).unwrap();
        assert!(hub.state.lock().unwrap().outgoing.is_empty());
    }
    #[tokio::test]
    async fn mutually_trusted_peers_exchange_clipboard_without_input_authority() {
        fn credentials() -> yalis_transport::Credentials {
            let cert = rcgen::generate_simple_self_signed(vec![yalis_transport::PEER_NAME.into()])
                .unwrap();
            yalis_transport::Credentials {
                certificate: cert.cert.der().clone(),
                private_key: rustls::pki_types::PrivatePkcs8KeyDer::from(
                    cert.signing_key.serialize_der(),
                )
                .into(),
            }
        }
        timeout(Duration::from_secs(5), async {
            let host = credentials();
            let client = credentials();
            let hp = host.certificate.clone();
            let cp = client.certificate.clone();
            let host =
                yalis_transport::PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), host, cp)
                    .unwrap();
            let client =
                yalis_transport::PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), client, hp)
                    .unwrap();
            let (dial, accept) =
                tokio::join!(client.connect(host.local_addr().unwrap()), host.accept());
            let h = Arc::new(FeatureHub::default());
            let c = Arc::new(FeatureHub::default());
            let ht = tokio::spawn(feature_lane(accept.unwrap(), true, h.clone(), None));
            let ct = tokio::spawn(feature_lane(dial.unwrap(), false, c.clone(), None));
            while h.state.lock().unwrap().generation == 0 || c.state.lock().unwrap().generation == 0
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let outgoing = FeaturePacket::ClipboardRequest { id: 42 };
            c.poll(
                FeaturePoll {
                    generation: 1,
                    sequence: 1,
                    outgoing: Some(outgoing),
                    ..Default::default()
                },
                ConfiguredRole::Client,
                true,
            )
            .unwrap();
            loop {
                let reply = h
                    .poll(
                        FeaturePoll {
                            generation: 1,
                            ..Default::default()
                        },
                        ConfiguredRole::Host,
                        false,
                    )
                    .unwrap();
                if let Some((ack, FeaturePacket::ClipboardRequest { id: 42 })) = reply.incoming {
                    h.poll(
                        FeaturePoll {
                            generation: 1,
                            ack,
                            sequence: 1,
                            outgoing: Some(FeaturePacket::ClipboardStart {
                                id: 42,
                                mime: "text/plain;charset=utf-8".into(),
                                size: 3,
                            }),
                        },
                        ConfiguredRole::Host,
                        false,
                    )
                    .unwrap();
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            loop {
                let reply = c
                    .poll(
                        FeaturePoll {
                            generation: 1,
                            ..Default::default()
                        },
                        ConfiguredRole::Client,
                        true,
                    )
                    .unwrap();
                if matches!(
                    reply.incoming,
                    Some((
                        _,
                        FeaturePacket::ClipboardStart {
                            id: 42,
                            size: 3,
                            ..
                        }
                    ))
                ) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            ht.abort();
            ct.abort();
            let _ = ht.await;
            let _ = ct.await;
            assert!(!h.state.lock().unwrap().active);
            assert!(!c.state.lock().unwrap().active);
        })
        .await
        .unwrap();
    }

    #[test]
    fn edge_requests_require_current_local_focus_and_correct_role() {
        let hub = Arc::new(FeatureHub::default());
        let _session = hub.attach();
        let poll = FeaturePoll {
            generation: 1,
            sequence: 1,
            outgoing: Some(FeaturePacket::Switch {
                from: ConfiguredRole::Host,
                route: 0,
            }),
            ..Default::default()
        };
        assert!(hub.poll(poll.clone(), ConfiguredRole::Host, false).is_err());
        assert!(
            hub.poll(poll.clone(), ConfiguredRole::Client, true)
                .is_err()
        );
        hub.poll(poll, ConfiguredRole::Host, true).unwrap();
        assert!(matches!(
            hub.take_input_action(),
            Some(FeaturePacket::Switch {
                from: ConfiguredRole::Host,
                route: 0
            })
        ));
        assert!(hub.take_input_action().is_none());
    }
    #[test]
    fn clipboard_sizes_formats_and_encoded_chunks_are_bounded() {
        assert!(
            FeaturePacket::ClipboardStart {
                id: 1,
                mime: "file/list".into(),
                size: 1
            }
            .validate()
            .is_err()
        );
        assert!(
            FeaturePacket::ClipboardStart {
                id: 1,
                mime: "image/png".into(),
                size: CLIPBOARD_LIMIT + 1
            }
            .validate()
            .is_err()
        );
        assert!(
            FeaturePacket::ClipboardChunk {
                id: 1,
                offset: 0,
                data: "invalid!".into()
            }
            .validate()
            .is_err()
        );
    }
}
