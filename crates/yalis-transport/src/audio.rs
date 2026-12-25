//! Certificate/consent exchange only. Media uses a separate QUIC endpoint.
use crate::{Link, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub const AUDIO_CAPABILITY: u64 = 1 << 10;
const LEASE: Duration = Duration::from_secs(5);
pub const SHORTCUT_CAPABILITY: u64 = 1 << 14;
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShortcutChange {
    pub id: String,
    pub before: Vec<[u16; 2]>,
    pub after: Vec<[u16; 2]>,
}
impl ShortcutChange {
    pub fn validate(&self) -> io::Result<()> {
        if self.id.len() != 32
            || !self.id.bytes().all(|b| b.is_ascii_hexdigit())
            || [&self.before, &self.after].iter().any(|keys| {
                keys.is_empty()
                    || keys.len() > 8
                    || keys
                        .iter()
                        .any(|[page, usage]| *page != 7 || *usage == 0 || *usage > 0xe7)
            })
        {
            return Err(io::Error::other("Invalid switch shortcut request"));
        }
        Ok(())
    }
}
#[derive(Default, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShortcutReceipt {
    pub id: String,
    pub error: Option<String>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ShortcutControl {
    Change(ShortcutChange),
    Host(ShortcutReceipt),
}
pub const LINK_REPORT_CAPABILITY: u64 = 1 << 13;
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkReport {
    pub sample: u64,
    pub rtt_us: BTreeMap<String, u32>,
    pub switch: Vec<[u16; 2]>,
}
pub const DESKTOP_OVERVIEW_CAPABILITY: u64 = 1 << 12;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DesktopPlatform {
    Windows,
    LinuxX11,
}
impl DesktopPlatform {
    pub fn label(self) -> &'static str {
        match self {
            Self::Windows => "Windows",
            Self::LinuxX11 => "Linux X11",
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceMedia {
    pub platform: Option<DesktopPlatform>,
    /// Host-relative sound and microphone. Off, enabled, streaming.
    pub routes: [u8; 2],
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopOverview {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<ShortcutControl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links: Option<LinkReport>,
    pub platform: DesktopPlatform,
    pub clients: BTreeMap<String, DeviceMedia>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioOffer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop: Option<DesktopOverview>,
    pub certificate: Vec<u8>,
    pub port: u16,
    pub send: bool,
    pub receive: bool,
}
impl AudioOffer {
    pub fn validate(&self) -> io::Result<()> {
        if let Some(info) = &self.desktop
            && (info.clients.len() > 16
                || info.clients.iter().any(|(id, item)| {
                    id.len() != 32
                        || !id.bytes().all(|b| b.is_ascii_hexdigit())
                        || item.routes.iter().any(|v| *v > 2)
                }))
        {
            return Err(io::Error::other("Invalid desktop roster summary"));
        }
        if let Some(report) = self.desktop.as_ref().and_then(|d| d.links.as_ref())
            && (report.switch.is_empty()
                || report.switch.len() > 8
                || report.rtt_us.len() > 16
                || report
                    .rtt_us
                    .keys()
                    .any(|id| id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit())))
        {
            return Err(io::Error::other("Invalid link report"));
        }
        match self.desktop.as_ref().and_then(|d| d.shortcut.as_ref()) {
            Some(ShortcutControl::Change(c)) => c.validate()?,
            Some(ShortcutControl::Host(r))
                if r.id.len() > 32 || r.error.as_ref().is_some_and(|e| e.len() > 512) =>
            {
                return Err(io::Error::other("Invalid shortcut reply"));
            }
            _ => (),
        }
        if self.certificate.len() > 4096
            || ((self.send || self.receive || self.port != 0) && self.certificate.is_empty())
        {
            return Err(io::Error::other("Invalid audio offer"));
        }
        if !self.certificate.is_empty() {
            let mut roots = rustls::RootCertStore::empty();
            roots
                .add(rustls::pki_types::CertificateDer::from(
                    self.certificate.clone(),
                ))
                .map_err(io::Error::other)?;
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioPoll {
    pub offers: BTreeMap<String, AudioOffer>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteAudio {
    pub peer: String,
    pub address: SocketAddr,
    pub offer: AudioOffer,
}
#[derive(Default)]
struct State {
    pending: Option<(String, u64, Instant, ShortcutChange)>,
    local: AudioPoll,
    polled: Option<Instant>,
    remote: BTreeMap<String, (u64, Instant, RemoteAudio)>,
    next: u64,
}
#[derive(Default)]
pub struct AudioHub(Mutex<State>);
impl AudioHub {
    pub fn poll(&self, poll: AudioPoll, allowed: &[String]) -> io::Result<Vec<RemoteAudio>> {
        if poll.offers.len() > 16 || poll.offers.keys().any(|key| !allowed.contains(key)) {
            return Err(io::Error::other("Audio requires a configured trusted peer"));
        }
        for offer in poll.offers.values() {
            offer.validate()?;
        }
        let mut s = self.0.lock().unwrap();
        s.local = poll;
        s.polled = Some(Instant::now());
        Ok(s.remote
            .values()
            .filter(|(_, t, p)| t.elapsed() < LEASE && allowed.contains(&p.peer))
            .map(|(_, _, p)| p.clone())
            .collect())
    }
    pub fn host_receipt(&self, peer: &str) -> Option<ShortcutReceipt> {
        let s = self.0.lock().unwrap();
        let (_, time, remote) = s.remote.get(peer)?;
        if time.elapsed() >= LEASE {
            return None;
        }
        match remote.offer.desktop.as_ref()?.shortcut.as_ref()? {
            ShortcutControl::Host(r) => Some(r.clone()),
            _ => None,
        }
    }
    pub fn request_shortcut(&self, peer: &str, change: ShortcutChange) -> io::Result<()> {
        change.validate()?;
        let mut s = self.0.lock().unwrap();
        let Some((generation, _, _)) = s.remote.get(peer).filter(|(_, at, r)| {
            at.elapsed() < LEASE
                && matches!(
                    r.offer.desktop.as_ref().and_then(|d| d.shortcut.as_ref()),
                    Some(ShortcutControl::Host(_))
                )
        }) else {
            return Err(io::Error::other(
                "Connect to a Host that supports shortcut editing",
            ));
        };
        s.pending = Some((peer.to_owned(), *generation, Instant::now(), change));
        Ok(())
    }
    fn outgoing_change(&self, peer: &str, generation: u64) -> Option<ShortcutControl> {
        let s = self.0.lock().unwrap();
        let (target, session, at, change) = s.pending.as_ref()?;
        if target != peer || *session != generation || at.elapsed() > Duration::from_secs(12) {
            return None;
        }
        Some(ShortcutControl::Change(change.clone()))
    }
    pub fn host_report(&self, peer: &str) -> Option<LinkReport> {
        let state = self.0.lock().unwrap();
        let (_, updated, remote) = state.remote.get(peer)?;
        (updated.elapsed() < LEASE)
            .then(|| remote.offer.desktop.as_ref()?.links.clone())
            .flatten()
    }
    fn local(&self, peer: &str) -> AudioOffer {
        let s = self.0.lock().unwrap();
        if s.polled.is_some_and(|t| t.elapsed() < LEASE) {
            s.local.offers.get(peer).cloned().unwrap_or_default()
        } else {
            AudioOffer::default()
        }
    }
}
struct Attachment {
    hub: Arc<AudioHub>,
    peer: String,
    generation: u64,
}
impl Drop for Attachment {
    fn drop(&mut self) {
        let mut s = self.hub.0.lock().unwrap();
        if s.remote
            .get(&self.peer)
            .is_some_and(|(g, _, _)| *g == self.generation)
        {
            s.remote.remove(&self.peer);
        }
    }
}
/// Client-initiated bidi: it cannot race Host-initiated input/UI/clipboard streams.
/// Call only after both input peers advertised AUDIO_CAPABILITY.
pub async fn audio_offers(link: Link, host: bool, hub: Arc<AudioHub>) -> Result<()> {
    desktop_audio_offers(link, host, hub, false).await
}
pub async fn desktop_audio_offers(
    link: Link,
    host: bool,
    hub: Arc<AudioHub>,
    overview: bool,
) -> Result<()> {
    roster_offers(
        link,
        host,
        hub,
        if overview {
            DESKTOP_OVERVIEW_CAPABILITY
        } else {
            0
        },
    )
    .await
}
pub async fn roster_offers(
    link: Link,
    host: bool,
    hub: Arc<AudioHub>,
    capabilities: u64,
) -> Result<()> {
    loop {
        let result = tokio::select! {
            result=audio_offers_once(link.clone(),host,hub.clone(),capabilities)=>result,
            _=link.closed()=>return Ok(()),
        };
        if result.is_ok() || link.is_closed() {
            return Ok(());
        }
        tokio::select! {_=tokio::time::sleep(Duration::from_secs(1))=>(),_=link.closed()=>return Ok(())}
    }
}
async fn audio_offers_once(
    link: Link,
    host: bool,
    hub: Arc<AudioHub>,
    capabilities: u64,
) -> Result<()> {
    let peer = STANDARD.encode(link.peer_certificate()?.as_ref());
    let generation = {
        let mut s = hub.0.lock().unwrap();
        s.next = s.next.wrapping_add(1);
        s.next
    };
    let attachment = Attachment {
        hub: hub.clone(),
        peer: peer.clone(),
        generation,
    };
    let (mut tx, mut rx) = if host {
        link.accept_auxiliary().await?
    } else {
        link.open_auxiliary().await?
    };
    // Below input/selector control, above bulk clipboard so consent stays fresh.
    tx.set_priority(-8)?;
    let result = async {
        let mut magic = [0; 8];
        tokio::time::timeout(Duration::from_secs(5), async {
            tx.write_all(b"YALISA01").await?;
            rx.read_exact(&mut magic).await?;
            Ok::<(), crate::Error>(())
        })
        .await??;
        if &magic != b"YALISA01" {
            return Err(crate::invalid("Audio control version mismatch"));
        }
        loop {
            let mut local = hub.local(&peer);
            if capabilities & DESKTOP_OVERVIEW_CAPABILITY == 0 {
                local.desktop = None;
            } else if (!host || capabilities & LINK_REPORT_CAPABILITY == 0)
                && let Some(d) = &mut local.desktop
            {
                d.links = None;
            }
            if let Some(info) = &mut local.desktop {
                if capabilities & SHORTCUT_CAPABILITY == 0 {
                    info.shortcut = None;
                } else if !host {
                    info.shortcut = hub.outgoing_change(&peer, generation);
                }
            }
            let bytes = serde_json::to_vec(&local)?;
            tokio::time::timeout(Duration::from_secs(3), async {
                tx.write_all(&(bytes.len() as u32).to_be_bytes()).await?;
                tx.write_all(&bytes).await
            })
            .await??;
            let remote = tokio::time::timeout(Duration::from_secs(4), async {
                let mut header = [0; 4];
                rx.read_exact(&mut header).await?;
                let count = u32::from_be_bytes(header) as usize;
                if count == 0 || count > 20 * 1024 {
                    return Err(crate::invalid("Audio control size limit"));
                }
                let mut bytes = vec![0; count];
                rx.read_exact(&mut bytes).await?;
                let mut offer: AudioOffer = serde_json::from_slice(&bytes)
                    .map_err(|_| crate::invalid("Invalid audio control"))?;
                if capabilities & DESKTOP_OVERVIEW_CAPABILITY == 0 {
                    offer.desktop = None;
                } else if (host || capabilities & LINK_REPORT_CAPABILITY == 0)
                    && let Some(d) = &mut offer.desktop
                {
                    d.links = None;
                }
                if host && let Some(info) = &mut offer.desktop {
                    info.clients.clear();
                }
                if let Some(d) = &mut offer.desktop
                    && (capabilities & SHORTCUT_CAPABILITY == 0
                        || matches!(
                            (&d.shortcut, host),
                            (Some(ShortcutControl::Host(_)), true)
                                | (Some(ShortcutControl::Change(_)), false)
                        ))
                {
                    d.shortcut = None;
                }
                offer.validate()?;
                Ok::<_, crate::Error>(offer)
            })
            .await??;
            hub.0.lock().unwrap().remote.insert(
                peer.clone(),
                (
                    generation,
                    Instant::now(),
                    RemoteAudio {
                        peer: peer.clone(),
                        address: link.remote_address(),
                        offer: remote,
                    },
                ),
            );
            tokio::select! {_=tokio::time::sleep(Duration::from_secs(1))=>(),_=link.closed()=>return Ok(())}
        }
    };
    let result = tokio::select! {r=result=>r,_=link.closed()=>Ok(())};
    drop(attachment);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Credentials, PEER_NAME, PeerEndpoint};
    fn identity() -> Credentials {
        let i = rcgen::generate_simple_self_signed(vec![PEER_NAME.into()]).unwrap();
        Credentials {
            certificate: i.cert.der().clone(),
            private_key: rustls::pki_types::PrivatePkcs8KeyDer::from(i.signing_key.serialize_der())
                .into(),
        }
    }
    #[test]
    fn consent_is_local_bounded_and_expires_without_a_ui() {
        let cert = identity().certificate.as_ref().to_vec();
        let hub = AudioHub::default();
        let offer = AudioOffer {
            desktop: None,
            certificate: cert,
            port: 1234,
            send: true,
            receive: false,
        };
        let poll = AudioPoll {
            offers: BTreeMap::from([("trusted".into(), offer.clone())]),
        };
        assert!(hub.poll(poll.clone(), &[]).is_err());
        hub.poll(poll, &["trusted".into()]).unwrap();
        assert_eq!(hub.local("trusted"), offer);
        hub.0.lock().unwrap().polled = Some(Instant::now() - LEASE);
        assert_eq!(hub.local("trusted"), AudioOffer::default());
        assert!(
            AudioOffer {
                send: true,
                ..Default::default()
            }
            .validate()
            .is_err()
        );
    }
    #[tokio::test]
    async fn authenticated_audio_offers_cannot_steal_host_input_streams() {
        check_connection(0).await;
    }
    #[tokio::test]
    async fn negotiated_overview_arrives_only_on_compatible_connections() {
        check_connection(DESKTOP_OVERVIEW_CAPABILITY).await;
        check_connection(DESKTOP_OVERVIEW_CAPABILITY | LINK_REPORT_CAPABILITY).await;
    }
    #[tokio::test]
    async fn shortcut_change_is_bound_to_the_negotiated_host_session() {
        check_connection(
            DESKTOP_OVERVIEW_CAPABILITY | LINK_REPORT_CAPABILITY | SHORTCUT_CAPABILITY,
        )
        .await;
    }
    async fn check_connection(caps: u64) {
        let h = identity();
        let c = identity();
        let hp = h.certificate.clone();
        let cp = c.certificate.clone();
        let host = PeerEndpoint::bind_registry("127.0.0.1:0".parse().unwrap(), h, vec![cp.clone()])
            .unwrap();
        let client =
            PeerEndpoint::bind_registry("127.0.0.1:0".parse().unwrap(), c, vec![hp.clone()])
                .unwrap();
        let (h, c) = tokio::join!(host.accept(), client.connect(host.local_addr().unwrap()));
        let (h, c) = (h.unwrap(), c.unwrap());
        let hh = Arc::new(AudioHub::default());
        let ch = Arc::new(AudioHub::default());
        let hk = STANDARD.encode(cp.as_ref());
        let ck = STANDARD.encode(hp.as_ref());
        let mut ho = AudioOffer {
            desktop: Some(DesktopOverview {
                shortcut: Some(ShortcutControl::Host(ShortcutReceipt::default())),
                links: Some(LinkReport {
                    sample: 7,
                    rtt_us: BTreeMap::from([(format!("{:032x}", 1), 3400)]),
                    switch: vec![[7, 69]],
                }),
                platform: DesktopPlatform::Windows,
                clients: BTreeMap::from([(
                    format!("{:032x}", 1),
                    DeviceMedia {
                        platform: Some(DesktopPlatform::LinuxX11),
                        routes: [2, 1],
                    },
                )]),
            }),
            certificate: hp.as_ref().to_vec(),
            port: 0,
            send: true,
            receive: true,
        };
        let co = AudioOffer {
            desktop: (caps & DESKTOP_OVERVIEW_CAPABILITY != 0).then_some(DesktopOverview {
                links: None,
                shortcut: None,
                platform: DesktopPlatform::LinuxX11,
                clients: BTreeMap::new(),
            }),
            certificate: cp.as_ref().to_vec(),
            port: 1234,
            send: true,
            receive: false,
        };
        hh.poll(
            AudioPoll {
                offers: BTreeMap::from([(hk.clone(), ho.clone())]),
            },
            std::slice::from_ref(&hk),
        )
        .unwrap();
        ch.poll(
            AudioPoll {
                offers: BTreeMap::from([(ck.clone(), co.clone())]),
            },
            std::slice::from_ref(&ck),
        )
        .unwrap();
        let ht = tokio::spawn(roster_offers(h.clone(), true, hh.clone(), caps));
        let mut ct = tokio::spawn(roster_offers(c.clone(), false, ch.clone(), caps));
        let frame = yalis_wire::Frame::Hello {
            epoch: yalis_core::Epoch {
                session: [1; 16],
                route: 0,
            },
            capabilities: yalis_wire::REQUIRED_CAPABILITIES,
        };
        let send_control = async {
            let (mut send, _) = h.open_control().await.unwrap();
            send.send(&frame).await.unwrap();
            send
        };
        let receive_control = async {
            let (_, mut recv) = c.accept_control().await.unwrap();
            recv.receive().await.unwrap()
        };
        let (_, received) = tokio::join!(send_control, receive_control);
        assert_eq!(received, frame);
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if hh.0.lock().unwrap().remote.contains_key(&hk)
                    && ch.0.lock().unwrap().remote.contains_key(&ck)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(hh.0.lock().unwrap().remote[&hk].2.offer, co);
        if caps & DESKTOP_OVERVIEW_CAPABILITY == 0 {
            ho.desktop = None;
        } else if caps & LINK_REPORT_CAPABILITY == 0 {
            ho.desktop.as_mut().unwrap().links = None;
        }
        let change = ShortcutChange {
            id: "b".repeat(32),
            before: vec![[7, 69]],
            after: vec![[7, 66]],
        };
        if caps & SHORTCUT_CAPABILITY == 0 {
            if let Some(d) = &mut ho.desktop {
                d.shortcut = None;
            }
            assert!(ch.request_shortcut(&ck, change).is_err());
        } else {
            assert!(ch.request_shortcut("other", change.clone()).is_err());
            ch.request_shortcut(&ck, change.clone()).unwrap();
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    if hh
                        .0
                        .lock()
                        .unwrap()
                        .remote
                        .get(&hk)
                        .and_then(|r| r.2.offer.desktop.as_ref())
                        .and_then(|d| d.shortcut.clone())
                        == Some(ShortcutControl::Change(change.clone()))
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap();
            assert!(ch.outgoing_change(&ck, u64::MAX).is_none());
        }
        assert_eq!(ch.0.lock().unwrap().remote[&ck].2.offer, ho);
        let generation = hh.0.lock().unwrap().remote[&hk].0;
        ct.abort();
        assert!(ct.await.unwrap_err().is_cancelled());
        ct = tokio::spawn(roster_offers(c.clone(), false, ch.clone(), caps));
        tokio::time::timeout(Duration::from_secs(6), async {
            loop {
                if hh
                    .0
                    .lock()
                    .unwrap()
                    .remote
                    .get(&hk)
                    .is_some_and(|(g, _, _)| *g > generation)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            !h.is_closed(),
            "Audio control recovery must not close input TLS"
        );
        assert!(
            hh.0.lock().unwrap().remote[&hk]
                .2
                .address
                .ip()
                .is_loopback()
        );
        h.close();
        ht.await.unwrap().unwrap();
        ct.await.unwrap().unwrap();
        assert!(hh.0.lock().unwrap().remote.is_empty());
        assert!(ch.0.lock().unwrap().remote.is_empty());
    }
}
