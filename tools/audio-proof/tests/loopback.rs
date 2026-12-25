//! Real loopback QUIC + Opus, with generated tones and metric-only sinks.
use std::{path::PathBuf, time::Duration};
use yalis_audio_proof::{
    session,
    tls::{Hello, Peer},
};
struct Profile(PathBuf);
impl Profile {
    fn new() -> Self {
        let mut id = [0; 16];
        getrandom::fill(&mut id).unwrap();
        let root = std::env::temp_dir().join(format!(
            "yalis-audio-proof-{:032x}",
            u128::from_ne_bytes(id)
        ));
        yalis_audio_proof::tls::identity(&root).unwrap();
        Self(root)
    }
    fn certificate(&self) -> Vec<u8> {
        std::fs::read(self.0.join("certificate.der")).unwrap()
    }
}
impl Drop for Profile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
#[tokio::test]
async fn bidirectional_opus_over_separate_mutually_pinned_quic() {
    let h = Profile::new();
    let c = Profile::new();
    let host = Peer::bind("127.0.0.1:0".parse().unwrap(), &h.0, c.certificate()).unwrap();
    let client = Peer::bind("127.0.0.1:0".parse().unwrap(), &c.0, h.certificate()).unwrap();
    let (hc, cc) = tokio::join!(
        host.accept(),
        client.connect(host.endpoint.local_addr().unwrap())
    );
    let hc = hc.unwrap();
    let cc = cc.unwrap();
    let hh = Hello::new(true).unwrap();
    let ch = Hello::new(false).unwrap();
    let (hr, cr) = tokio::join!(hh.exchange(&hc), ch.exchange(&cc));
    let hr = hr.unwrap();
    let cr = cr.unwrap();
    let (hs, cs) = tokio::join!(
        session::run(&hc, &hh, &hr, "tone", "stats", Duration::from_secs(1)),
        session::run(&cc, &ch, &cr, "tone", "stats", Duration::from_secs(1))
    );
    for summary in [hs.unwrap(), cs.unwrap()] {
        eprintln!(
            "{}",
            serde_json::json!({"event":"loopback_metrics","summary":summary})
        );
        assert!(
            summary.sent > 60 && summary.received_frames > 60,
            "{summary:?}"
        );
        assert!(summary.rms > 0.005 && summary.rms < 0.03, "{summary:?}");
        assert_eq!(summary.decode_errors, 0);
        assert_eq!(summary.invalid_packets, 0);
        assert_eq!(summary.device_errors, 0);
    }
    host.endpoint.close(0u32.into(), b"done");
    client.endpoint.close(0u32.into(), b"done");
}
#[tokio::test]
async fn unrelated_server_pin_cannot_receive_audio() {
    let h = Profile::new();
    let c = Profile::new();
    let unrelated = Profile::new();
    let host = Peer::bind("127.0.0.1:0".parse().unwrap(), &h.0, c.certificate()).unwrap();
    let client = Peer::bind(
        "127.0.0.1:0".parse().unwrap(),
        &c.0,
        unrelated.certificate(),
    )
    .unwrap();
    let (accepted, connected) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(2), host.accept()),
        tokio::time::timeout(
            Duration::from_secs(2),
            client.connect(host.endpoint.local_addr().unwrap())
        )
    );
    assert!(
        matches!(connected, Ok(Err(_))),
        "Unpinned server must fail before source opens"
    );
    assert!(!matches!(accepted, Ok(Ok(_))));
    host.endpoint.close(0u32.into(), b"done");
    client.endpoint.close(0u32.into(), b"done");
}

#[tokio::test]
async fn slow_peer_setup_cannot_receive_a_preroll_audio_backlog() {
    let h = Profile::new();
    let c = Profile::new();
    let host = Peer::bind("127.0.0.1:0".parse().unwrap(), &h.0, c.certificate()).unwrap();
    let client = Peer::bind("127.0.0.1:0".parse().unwrap(), &c.0, h.certificate()).unwrap();
    let (hc, cc) = tokio::join!(
        host.accept(),
        client.connect(host.endpoint.local_addr().unwrap())
    );
    let (hc, cc) = (hc.unwrap(), cc.unwrap());
    let hh = Hello::new(true).unwrap();
    let ch = Hello::new(false).unwrap();
    let (hr, cr) = tokio::join!(hh.exchange(&hc), ch.exchange(&cc));
    let (hr, cr) = (hr.unwrap(), cr.unwrap());
    let duration = Duration::from_millis(400);
    let delayed = async {
        // Simulate the other peer opening a slow native audio device.
        assert!(
            tokio::time::timeout(Duration::from_millis(150), cc.read_datagram())
                .await
                .is_err()
        );
        session::run(&cc, &ch, &cr, "tone", "stats", duration)
            .await
            .unwrap()
    };
    let (first, second) = tokio::join!(
        session::run(&hc, &hh, &hr, "tone", "stats", duration),
        delayed
    );
    assert!(first.unwrap().received_frames > 10);
    assert!(second.received_frames > 10);
    host.endpoint.close(0u32.into(), b"done");
    client.endpoint.close(0u32.into(), b"done");
}

#[tokio::test]
async fn receiver_volume_changes_live_without_affecting_the_other_direction() {
    use std::sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    };
    let h = Profile::new();
    let c = Profile::new();
    let host = Peer::bind("127.0.0.1:0".parse().unwrap(), &h.0, c.certificate()).unwrap();
    let client = Peer::bind("127.0.0.1:0".parse().unwrap(), &c.0, h.certificate()).unwrap();
    let (hc, cc) = tokio::join!(
        host.accept(),
        client.connect(host.endpoint.local_addr().unwrap())
    );
    let (hc, cc) = (hc.unwrap(), cc.unwrap());
    let hh = Hello::new(true).unwrap();
    let ch = Hello::new(false).unwrap();
    let (hr, cr) = tokio::join!(hh.exchange(&hc), ch.exchange(&cc));
    let (hr, cr) = (hr.unwrap(), cr.unwrap());
    let level = Arc::new(AtomicU8::new(0));
    let changed = level.clone();
    let change = async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        changed.store(50, Ordering::Release);
    };
    let (hs, cs, _) = tokio::join!(
        session::run(&hc, &hh, &hr, "tone", "stats", Duration::from_secs(1)),
        session::run_with_level(
            &cc,
            &ch,
            &cr,
            "tone",
            "stats",
            Duration::from_secs(1),
            level
        ),
        change
    );
    let (hs, cs) = (hs.unwrap(), cs.unwrap());
    assert!(hs.received_frames > 60 && cs.received_frames > 60);
    assert!(hs.rms > 0.012 && hs.rms < 0.016, "{hs:?}");
    assert!(cs.rms > 0.004 && cs.rms < 0.008, "{cs:?}");
    assert_eq!(hs.invalid_packets + cs.invalid_packets, 0);
    assert_eq!(hs.decode_errors + cs.decode_errors, 0);
    host.endpoint.close(0_u32.into(), b"done");
    client.endpoint.close(0_u32.into(), b"done");
}
