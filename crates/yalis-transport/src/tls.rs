use std::{net::SocketAddr, sync::Arc, time::Duration};

use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{ClientConfig, Endpoint, ServerConfig, TransportConfig};
use rustls::{
    RootCertStore,
    pki_types::{CertificateDer, PrivateKeyDer},
};

use crate::{Link, Result, invalid};

pub const ALPN: &[u8] = b"yalis/1";
pub const MULTI_ALPN: &[u8] = b"yalis/2";
pub const MAX_PINNED_PEERS: usize = 16;
pub const PEER_NAME: &str = "yalis.local";

pub struct Credentials {
    pub certificate: CertificateDer<'static>,
    pub private_key: PrivateKeyDer<'static>,
}

/// Both endpoints can listen or dial. These credentials must be provisioned
/// explicitly; no system CA store, implicit TOFU, anonymous mode, or 0-RTT.
pub struct PeerEndpoint {
    endpoint: Endpoint,
    pins: Vec<CertificateDer<'static>>,
    registry_identity: Option<Credentials>,
}

impl PeerEndpoint {
    pub fn bind(
        address: SocketAddr,
        credentials: Credentials,
        peer: CertificateDer<'static>,
    ) -> Result<Self> {
        Self::bind_pins(address, credentials, vec![peer], ALPN)
    }

    /// Version-separated listener/dialer for a bounded exact-pin registry.
    /// Application admission still checks the selected device and role.
    pub fn bind_registry(
        address: SocketAddr,
        credentials: Credentials,
        peers: Vec<CertificateDer<'static>>,
    ) -> Result<Self> {
        if peers.is_empty() || peers.len() > MAX_PINNED_PEERS {
            return Err(invalid("Peer pin registry limit"));
        }
        Self::bind_pins(address, credentials, peers, MULTI_ALPN)
    }
    fn bind_pins(
        address: SocketAddr,
        credentials: Credentials,
        peers: Vec<CertificateDer<'static>>,
        alpn: &[u8],
    ) -> Result<Self> {
        let (server, client) = Self::configs(&credentials, &peers, alpn)?;
        let mut endpoint = Endpoint::server(server, address)?;
        endpoint.set_default_client_config(client);
        Ok(Self {
            endpoint,
            pins: peers,
            registry_identity: (alpn == MULTI_ALPN).then_some(credentials),
        })
    }

    /// Future handshakes use the new pins. Existing sessions retain their
    /// original TLS identity for the coordinator's admission check.
    pub fn replace_registry(&mut self, peers: Vec<CertificateDer<'static>>) -> Result<()> {
        let credentials = self
            .registry_identity
            .as_ref()
            .ok_or_else(|| invalid("Expected registry endpoint"))?;
        if peers.len() > MAX_PINNED_PEERS {
            return Err(invalid("Peer pin registry limit"));
        }
        if peers == self.pins {
            return Ok(());
        }
        if peers.is_empty() {
            self.endpoint.set_server_config(None);
        } else {
            let (server, client) = Self::configs(credentials, &peers, MULTI_ALPN)?;
            self.endpoint.set_server_config(Some(server));
            self.endpoint.set_default_client_config(client);
        }
        self.pins = peers;
        Ok(())
    }

    fn configs(
        credentials: &Credentials,
        peers: &[CertificateDer<'static>],
        alpn: &[u8],
    ) -> Result<(ServerConfig, ClientConfig)> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut roots = RootCertStore::empty();
        for peer in peers {
            roots.add(peer.clone())?;
        }
        let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
            Arc::new(roots.clone()),
            provider.clone(),
        )
        .build()?;
        let mut server_tls = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_client_cert_verifier(verifier)
            .with_single_cert(
                vec![credentials.certificate.clone()],
                credentials.private_key.clone_key(),
            )?;
        server_tls.alpn_protocols = vec![alpn.to_vec()];
        server_tls.max_early_data_size = 0;
        server_tls.send_tls13_tickets = 0;
        let mut client_tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_root_certificates(roots)
            .with_client_auth_cert(
                vec![credentials.certificate.clone()],
                credentials.private_key.clone_key(),
            )?;
        client_tls.alpn_protocols = vec![alpn.to_vec()];
        client_tls.enable_early_data = false;
        client_tls.resumption = rustls::client::Resumption::disabled();
        let mut transport = TransportConfig::default();
        transport
            .max_concurrent_bidi_streams(if alpn == MULTI_ALPN { 3_u32 } else { 2_u32 }.into())
            .max_concurrent_uni_streams(1_u32.into())
            .stream_receive_window((256 * 1024_u32).into())
            .receive_window((512 * 1024_u32).into())
            .send_window(256 * 1024)
            .datagram_receive_buffer_size(Some(64 * 1024))
            // A whole maximum fragmented state must fit without evicting its
            // own first parts before Quinn gets a chance to transmit them.
            .datagram_send_buffer_size(64 * 1024)
            // Local routing can leave both application lanes idle indefinitely.
            // Transport PINGs preserve the link but grant no input freshness.
            .keep_alive_interval(Some(Duration::from_secs(1)))
            .max_idle_timeout(Some(Duration::from_secs(5).try_into()?));
        let transport = Arc::new(transport);
        let mut server =
            ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(server_tls)?));
        server.transport_config(transport.clone());
        server.migration(false);
        let mut client = ClientConfig::new(Arc::new(QuicClientConfig::try_from(client_tls)?));
        client.transport_config(transport);
        Ok((server, client))
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.endpoint.local_addr()?)
    }

    /// Permanent shutdown, including pending handshakes and retained links.
    pub fn close(&self) {
        self.endpoint.close(0_u32.into(), b"YALIS endpoint stopped");
    }

    pub async fn connect(&self, address: SocketAddr) -> Result<Link> {
        let connection = self.endpoint.connect(address, PEER_NAME)?.await?;
        self.authorize(connection)
    }

    pub async fn accept(&self) -> Result<Link> {
        self.accept_pending().await?.finish().await
    }

    /// Dequeue without awaiting a handshake, so one slow newcomer cannot
    /// block another peer or the capture owner. Callers bound concurrent setup.
    pub async fn accept_pending(&self) -> Result<PendingPeer> {
        let incoming = self
            .endpoint
            .accept()
            .await
            .ok_or_else(|| invalid("endpoint closed"))?;
        Ok(PendingPeer {
            incoming,
            pins: self.pins.clone(),
        })
    }

    fn authorize(&self, connection: quinn::Connection) -> Result<Link> {
        authorize(&self.pins, connection)
    }
}

pub struct PendingPeer {
    incoming: quinn::Incoming,
    pins: Vec<CertificateDer<'static>>,
}
impl PendingPeer {
    pub async fn finish(self) -> Result<Link> {
        authorize(&self.pins, self.incoming.await?)
    }
}
fn authorize(pins: &[CertificateDer<'static>], connection: quinn::Connection) -> Result<Link> {
    let verified = connection
        .peer_identity()
        .and_then(|id| id.downcast::<Vec<CertificateDer<'static>>>().ok())
        .is_some_and(|certs| certs.first().is_some_and(|leaf| pins.contains(leaf)));
    if !verified {
        connection.close(1_u32.into(), b"peer certificate mismatch");
        return Err(invalid("peer certificate mismatch"));
    }
    if connection.max_datagram_size().is_none_or(|n| n < 64) {
        connection.close(1_u32.into(), b"DATAGRAM support required");
        return Err(invalid("DATAGRAM support required"));
    }
    Ok(Link::new(connection))
}
