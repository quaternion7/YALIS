use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU8, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{net::UdpSocket, task::JoinHandle, time::Instant};
use yalis_core::*;
use yalis_transport::*;
use yalis_wire::*;

pub const E: Epoch = Epoch {
    session: [77; 16],
    route: 1,
};
pub const A: Input = Input::key(4);

pub fn credentials() -> Credentials {
    let cert = rcgen::generate_simple_self_signed(vec![PEER_NAME.into()]).unwrap();
    Credentials {
        certificate: cert.cert.der().clone(),
        private_key: PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
    }
}

pub fn endpoints() -> (PeerEndpoint, PeerEndpoint) {
    let host = credentials();
    let client = credentials();
    let host_pin = host.certificate.clone();
    let client_pin = client.certificate.clone();
    (
        PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), host, client_pin).unwrap(),
        PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), client, host_pin).unwrap(),
    )
}

pub struct Pair {
    pub host: Link,
    pub client: Link,
    pub host_endpoint: PeerEndpoint,
    pub client_endpoint: PeerEndpoint,
}

impl Pair {
    pub async fn direct() -> Self {
        let (host_endpoint, client_endpoint) = endpoints();
        Self::connect(host_endpoint, client_endpoint, None).await
    }

    pub async fn connect(
        host_endpoint: PeerEndpoint,
        client_endpoint: PeerEndpoint,
        proxy: Option<SocketAddr>,
    ) -> Self {
        let address = proxy.unwrap_or(host_endpoint.local_addr().unwrap());
        let (client, host) = tokio::join!(client_endpoint.connect(address), host_endpoint.accept());
        Self {
            host: host.unwrap(),
            client: client.unwrap(),
            host_endpoint,
            client_endpoint,
        }
    }

    pub async fn hello(&self) {
        let hello = Frame::Hello {
            epoch: E,
            capabilities: REQUIRED_CAPABILITIES,
        };
        let (mut cw, mut cr) = self.client.open_control().await.unwrap();
        cw.send(&hello).await.unwrap();
        let (mut hw, mut hr) = self.host.accept_control().await.unwrap();
        Link::validate_hello(&hr.receive().await.unwrap(), E).unwrap();
        hw.send(&hello).await.unwrap();
        Link::validate_hello(&cr.receive().await.unwrap(), E).unwrap();
        cw.finish().unwrap();
        hw.finish().unwrap();
    }
}

#[derive(Default)]
pub struct Memory {
    pub held: Held,
    pub log: Vec<Change>,
}
impl Backend for Memory {
    type Error = ();
    fn apply(&mut self, operations: &[Change]) -> std::result::Result<(), ()> {
        for operation in operations {
            match *operation {
                Change::Down { input, press } => assert!(self.held.insert(input, press).is_none()),
                Change::Up { input, press } => assert_eq!(self.held.remove(&input), Some(press)),
                _ => {}
            }
            self.log.push(operation.clone());
        }
        Ok(())
    }
    fn release_all(&mut self) -> std::result::Result<(), ()> {
        for (input, press) in std::mem::take(&mut self.held) {
            self.log.push(Change::Up { input, press });
        }
        Ok(())
    }
}

pub fn now(origin: Instant) -> u64 {
    origin.elapsed().as_millis() as u64
}

pub async fn initial(pair: &Pair, origin: Instant) -> (Sender, Receiver<Memory>) {
    let mut source = Sender::new(E);
    let mut destination = Receiver::new(E, Memory::default());
    let id = destination.probe(now(origin)).unwrap();
    pair.client
        .send_datagram(&Frame::Probe { epoch: E, id })
        .unwrap();
    assert_eq!(
        pair.host.receive_datagram().await.unwrap(),
        Frame::Probe { epoch: E, id }
    );
    pair.host
        .send_snapshot(&source.snapshot(id, 0).unwrap())
        .unwrap();
    let mut assembler = Assembler::new(E);
    loop {
        let Frame::SnapshotPart(part) = pair.client.receive_datagram().await.unwrap() else {
            panic!()
        };
        if let Some(snapshot) = assembler.push(part, now(origin)).unwrap() {
            destination.snapshot(snapshot, now(origin)).unwrap();
            break;
        }
    }
    destination.commit(now(origin)).unwrap();
    (source, destination)
}

pub fn apply_datagram(
    r: &mut Receiver<Memory>,
    assembler: &mut Assembler,
    frame: Frame,
    now: u64,
) -> std::result::Result<(), Fault> {
    match frame {
        Frame::SnapshotPart(part) => {
            if let Some(snapshot) = assembler.push(part, now).unwrap() {
                r.snapshot(snapshot, now)?;
            }
        }
        Frame::Records { epoch, records } => {
            r.records(epoch, &records, now)?;
        }
        _ => panic!("unexpected receiver datagram"),
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub struct Impairment {
    pub loss_percent: u64,
    pub jitter_ms: u64,
    pub duplicate_every: u64,
    pub seed: u64,
}

pub struct Proxy {
    pub address: SocketAddr,
    /// 0 healthy, 1 configured impairment, 2 drop client->host,
    /// 3 drop host->client, 4 drop both directions.
    pub mode: Arc<AtomicU8>,
    pub dropped: Arc<AtomicU64>,
    pub forwarded: Arc<AtomicU64>,
    pub duplicated: Arc<AtomicU64>,
    task: JoinHandle<()>,
}

impl Proxy {
    pub async fn start(host: SocketAddr, profile: Impairment) -> Self {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        let mode = Arc::new(AtomicU8::new(0));
        let dropped = Arc::new(AtomicU64::new(0));
        let forwarded = Arc::new(AtomicU64::new(0));
        let duplicated = Arc::new(AtomicU64::new(0));
        let (m, d, f, dup) = (
            mode.clone(),
            dropped.clone(),
            forwarded.clone(),
            duplicated.clone(),
        );
        let task = tokio::spawn(async move {
            let mut client = None;
            let mut random = profile.seed;
            let mut packet_no = 0;
            let mut scheduled: Vec<(Instant, SocketAddr, Vec<u8>)> = Vec::new();
            let mut buffer = vec![0; 65536];
            loop {
                let deadline = scheduled
                    .iter()
                    .map(|p| p.0)
                    .min()
                    .unwrap_or(Instant::now() + Duration::from_secs(60));
                tokio::select! {
                    received = socket.recv_from(&mut buffer) => {
                        let Ok((len, from)) = received else { break; };
                        let from_host = from == host;
                        let to = if from_host { let Some(to) = client else { continue; }; to }
                            else { client = Some(from); host };
                        let mode = m.load(Ordering::Relaxed);
                        random ^= random << 13; random ^= random >> 7; random ^= random << 17;
                        packet_no += 1;
                        if mode == 4 || (mode == 2 && !from_host) || (mode == 3 && from_host)
                            || (mode == 1 && random % 100 < profile.loss_percent) {
                            d.fetch_add(1, Ordering::Relaxed); continue;
                        }
                        assert!(scheduled.len() < 256, "test proxy queue overflow");
                        let delay = if mode == 1 { 1 + random % (profile.jitter_ms + 1) } else { 0 };
                        scheduled.push((Instant::now() + Duration::from_millis(delay), to, buffer[..len].to_vec()));
                        if mode == 1 && profile.duplicate_every != 0 && packet_no % profile.duplicate_every == 0 {
                            scheduled.push((Instant::now() + Duration::from_millis(delay + 1), to, buffer[..len].to_vec()));
                            dup.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    _ = tokio::time::sleep_until(deadline) => {
                        let now = Instant::now(); let mut index = 0;
                        while index < scheduled.len() {
                            if scheduled[index].0 <= now {
                                let (_, to, bytes) = scheduled.swap_remove(index);
                                socket.send_to(&bytes, to).await.unwrap(); f.fetch_add(1, Ordering::Relaxed);
                            } else { index += 1; }
                        }
                    }
                }
            }
        });
        Self {
            address,
            mode,
            dropped,
            forwarded,
            duplicated,
            task,
        }
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// Keep a public type reference for credential tests without exposing secrets.
pub fn pin(credentials: &Credentials) -> CertificateDer<'static> {
    credentials.certificate.clone()
}
