use rustls::pki_types::PrivatePkcs8KeyDer;
use std::time::Duration;
use yalis_transport::*;

fn credentials() -> Credentials {
    let c = rcgen::generate_simple_self_signed(vec![PEER_NAME.into()]).unwrap();
    Credentials {
        certificate: c.cert.der().clone(),
        private_key: PrivatePkcs8KeyDer::from(c.signing_key.serialize_der()).into(),
    }
}
#[tokio::test]
async fn registry_rejects_unknown_identity_and_v1_alpn_without_breaking_other_links() {
    tokio::time::timeout(Duration::from_secs(4), async {
        let hc = credentials();
        let a = credentials();
        let b = credentials();
        let outsider = credentials();
        let hp = hc.certificate.clone();
        let old = PeerEndpoint::bind(
            "127.0.0.1:0".parse().unwrap(),
            Credentials {
                certificate: a.certificate.clone(),
                private_key: a.private_key.clone_key(),
            },
            hp.clone(),
        )
        .unwrap();
        let host = PeerEndpoint::bind_registry(
            "127.0.0.1:0".parse().unwrap(),
            hc,
            vec![a.certificate.clone(), b.certificate.clone()],
        )
        .unwrap();
        let ap = PeerEndpoint::bind_registry("127.0.0.1:0".parse().unwrap(), a, vec![hp.clone()])
            .unwrap();
        let bp = PeerEndpoint::bind_registry("127.0.0.1:0".parse().unwrap(), b, vec![hp.clone()])
            .unwrap();
        let bad = PeerEndpoint::bind_registry("127.0.0.1:0".parse().unwrap(), outsider, vec![hp])
            .unwrap();
        let address = host.local_addr().unwrap();
        let (a, accepted) = tokio::join!(ap.connect(address), host.accept());
        let a = a.unwrap();
        let accepted = accepted.unwrap();
        // Separate in-flight accepts; failure cannot consume/close the good link.
        let (attempt, server) = tokio::join!(old.connect(address), host.accept());
        assert!(attempt.is_err() && server.is_err());
        let (attempt, server) = tokio::join!(bad.connect(address), host.accept());
        assert!(attempt.is_err() || server.is_err());
        let (b, other) = tokio::join!(bp.connect(address), host.accept());
        let b = b.unwrap();
        let other = other.unwrap();
        assert!(!a.is_closed() && !accepted.is_closed() && !b.is_closed() && !other.is_closed());
        host.close();
    })
    .await
    .unwrap();
}
