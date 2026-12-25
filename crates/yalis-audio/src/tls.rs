//! Same exact-leaf mTLS policy as yalis-transport, on a separate audio-only ALPN
//! and endpoint. Input links, keys, ports and congestion windows are not reused.
use crate::*;
use quinn::{
    ClientConfig, Endpoint, ServerConfig, TransportConfig,
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
};
use rustls::{
    RootCertStore,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
};
use serde::{Deserialize, Serialize};
use std::{net::SocketAddr, path::Path, sync::Arc, time::Duration};
pub(crate) const TIMING_ALPN: &[u8] = b"yalis/audio/2";
pub const ALPN: &[u8] = b"yalis/audio/1";
const NAME: &str = "yalis-audio-proof.local";
pub fn identity(root: &Path) -> Result<Vec<u8>> {
    if !root.join("certificate.der").is_file() {
        std::fs::create_dir_all(root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))?;
        }
        let identity = rcgen::generate_simple_self_signed(vec![NAME.into()])?;
        let key = identity.signing_key.serialize_der();
        use std::io::Write;
        for (name, bytes) in [
            ("private-key.p8", key.as_slice()),
            ("certificate.der", identity.cert.der().as_ref()),
        ] {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            options.open(root.join(name))?.write_all(bytes)?;
        }
    }
    Ok(std::fs::read(root.join("certificate.der"))?)
}
pub struct Peer {
    pub endpoint: Endpoint,
    pin: CertificateDer<'static>,
}
impl Peer {
    pub fn bind(address: SocketAddr, root: &Path, pin: Vec<u8>) -> Result<Self> {
        let certificate = CertificateDer::from(std::fs::read(root.join("certificate.der"))?);
        let key = PrivatePkcs8KeyDer::from(std::fs::read(root.join("private-key.p8"))?);
        let pin = CertificateDer::from(pin);
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut roots = RootCertStore::empty();
        roots.add(pin.clone())?;
        let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
            Arc::new(roots.clone()),
            provider.clone(),
        )
        .build()?;
        let mut server = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![certificate.clone()], key.clone_key().into())?;
        server.alpn_protocols = vec![TIMING_ALPN.to_vec(), ALPN.to_vec()];
        server.send_tls13_tickets = 0;
        server.max_early_data_size = 0;
        let mut client = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_root_certificates(roots)
            .with_client_auth_cert(vec![certificate], key.into())?;
        client.alpn_protocols = vec![TIMING_ALPN.to_vec(), ALPN.to_vec()];
        client.enable_early_data = false;
        client.resumption = rustls::client::Resumption::disabled();
        let mut transport = TransportConfig::default();
        transport
            .max_concurrent_bidi_streams(1_u32.into())
            .max_concurrent_uni_streams(0_u32.into())
            .stream_receive_window(4096_u32.into())
            .receive_window(16384_u32.into())
            .send_window(16384)
            .datagram_receive_buffer_size(Some(8192))
            .datagram_send_buffer_size(512)
            .keep_alive_interval(Some(Duration::from_secs(1)))
            .max_idle_timeout(Some(Duration::from_secs(15).try_into()?));
        let transport = Arc::new(transport);
        let mut server = ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(server)?));
        server.transport_config(transport.clone());
        server.migration(false);
        let mut client = ClientConfig::new(Arc::new(QuicClientConfig::try_from(client)?));
        client.transport_config(transport);
        let mut endpoint = Endpoint::server(server, address)?;
        endpoint.set_default_client_config(client);
        Ok(Self { endpoint, pin })
    }
    pub async fn connect(&self, address: SocketAddr) -> Result<quinn::Connection> {
        self.authorize(self.endpoint.connect(address, NAME)?.await?)
    }
    pub async fn accept(&self) -> Result<quinn::Connection> {
        self.authorize(
            self.endpoint
                .accept()
                .await
                .ok_or_else(|| invalid("Audio endpoint stopped"))?
                .await?,
        )
    }
    fn authorize(&self, c: quinn::Connection) -> Result<quinn::Connection> {
        let pin = c
            .peer_identity()
            .and_then(|p| p.downcast::<Vec<CertificateDer<'static>>>().ok())
            .is_some_and(|p| p.first() == Some(&self.pin));
        if !pin || c.max_datagram_size().is_none_or(|n| n < packet::MAX_PACKET) {
            c.close(1_u32.into(), b"Audio peer rejected");
            return Err(invalid("Audio peer pin or datagram limit rejected"));
        }
        Ok(c)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub version: u8,
    pub host: bool,
    pub channels: u8,
    pub run: u64,
}
impl Hello {
    pub fn new(host: bool) -> Result<Self> {
        let mut random = [0; 8];
        getrandom::fill(&mut random).map_err(|error| std::io::Error::other(error.to_string()))?;
        let run = u64::from_ne_bytes(random).max(1);
        Ok(Self {
            version: 1,
            host,
            channels: if host { 1 } else { 2 },
            run,
        })
    }
    pub async fn exchange(&self, c: &quinn::Connection) -> Result<Self> {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (mut tx, mut rx) = if self.host {
                c.accept_bi().await?
            } else {
                c.open_bi().await?
            };
            let bytes = serde_json::to_vec(self)?;
            tx.write_all(&bytes).await?;
            tx.finish()?;
            let remote: Hello = serde_json::from_slice(&rx.read_to_end(256).await?)?;
            if remote.version != 1
                || remote.host == self.host
                || remote.run == 0
                || remote.channels != if remote.host { 1 } else { 2 }
            {
                return Err(invalid("Audio role/format mismatch"));
            }
            Ok(remote)
        })
        .await
        .map_err(|_| invalid("Audio negotiation timed out"))?
    }
}
