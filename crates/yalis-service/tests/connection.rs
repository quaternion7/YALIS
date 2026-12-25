use base64::{Engine, engine::general_purpose::STANDARD};
use rustls::pki_types::PrivatePkcs8KeyDer;
use std::time::Duration;
use tokio::{
    sync::{mpsc, watch},
    time::timeout,
};
use yalis_service::{
    ConfiguredRole, ConnectionController, ConnectionPhase, ConnectionStatus, PeerSettings, Result,
    SessionCleanupFailure, Settings, SwitchKey,
};
use yalis_transport::{Credentials, Link, PEER_NAME, PeerEndpoint};

fn credentials() -> Credentials {
    let generated = rcgen::generate_simple_self_signed(vec![PEER_NAME.into()]).unwrap();
    Credentials {
        certificate: generated.cert.der().clone(),
        private_key: PrivatePkcs8KeyDer::from(generated.signing_key.serialize_der()).into(),
    }
}

fn settings(role: ConfiguredRole, pin: &[u8], address: &str, auto: bool) -> Settings {
    Settings {
        schema_version: 1,
        role,
        // This controls OS registration, not connection intent.
        start_automatically: false,
        connect_automatically: auto,
        repeat: yalis_service::RepeatSettings::System {},
        switch: vec![SwitchKey { page: 7, usage: 71 }],
        peer: Some(PeerSettings {
            endpoint: address.parse().unwrap(),
            certificate_der_base64: STANDARD.encode(pin),
        }),
    }
}

async fn phase(status: &mut watch::Receiver<ConnectionStatus>, expected: ConnectionPhase) {
    timeout(Duration::from_secs(3), async {
        loop {
            if status.borrow_and_update().phase == expected {
                return;
            }
            status.changed().await.unwrap();
        }
    })
    .await
    .expect("Connection phase deadline");
}

async fn observe_session(
    link: Link,
    mut cancel: watch::Receiver<bool>,
    observed: mpsc::Sender<Link>,
) -> Result<()> {
    // Transport/lifecycle proof only: no native devices or routing actor.
    observed.send(link.clone()).await.unwrap();
    tokio::select! {
        _=cancel.wait_for(|stop|*stop)=>(),
        _=link.closed()=>(),
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pinned_link_retries_only_with_intent_and_restarts_after_fast_disconnect_connect() {
    timeout(Duration::from_secs(15), async {
        let host = credentials();
        let client = credentials();
        let hp = host.certificate.clone();
        let cp = client.certificate.clone();
        let (host, host_handle) = ConnectionController::bind(
            &settings(ConfiguredRole::Host, &cp, "127.0.0.1:1", true),
            "127.0.0.1:0".parse().unwrap(),
            host,
        )
        .unwrap();
        let (client, client_handle) = ConnectionController::bind(
            &settings(
                ConfiguredRole::Client,
                &hp,
                &host.local_addr().unwrap().to_string(),
                false,
            ),
            "127.0.0.1:0".parse().unwrap(),
            client,
        )
        .unwrap();
        let mut status = client_handle.subscribe();
        let (host_seen, mut host_links) = mpsc::channel(8);
        let (client_seen, mut client_links) = mpsc::channel(8);
        let mut host_task = tokio::spawn(
            host.run(move |link, cancel| observe_session(link, cancel, host_seen.clone())),
        );
        let mut client_task = tokio::spawn(
            client.run(move |link, cancel| observe_session(link, cancel, client_seen.clone())),
        );
        phase(&mut status, ConnectionPhase::Idle).await;
        assert!(!status.borrow().connect_intent);
        client_handle.connect().unwrap();
        let first_client = client_links.recv().await.unwrap();
        let first_host = host_links.recv().await.unwrap();
        phase(&mut status, ConnectionPhase::Linked).await;

        // Involuntary link loss preserves intent and gets a fresh session.
        first_host.close();
        timeout(Duration::from_secs(1), first_client.closed())
            .await
            .unwrap();
        let _second_client = client_links.recv().await.unwrap();
        let _second_host = host_links.recv().await.unwrap();
        phase(&mut status, ConnectionPhase::Linked).await;
        assert!(status.borrow().connect_intent);

        // Manual disconnect survives more than the retry interval.
        client_handle.disconnect().unwrap();
        phase(&mut status, ConnectionPhase::Idle).await;
        assert!(!status.borrow().connect_intent);
        assert!(
            timeout(Duration::from_millis(400), client_links.recv())
                .await
                .is_err()
        );
        client_handle.connect().unwrap();
        let third_client = client_links.recv().await.unwrap();
        let _third_host = host_links.recv().await.unwrap();
        phase(&mut status, ConnectionPhase::Linked).await;

        // A latest-value channel must not erase the intervening Disconnect.
        client_handle.disconnect().unwrap();
        client_handle.connect().unwrap();
        timeout(Duration::from_secs(1), third_client.closed())
            .await
            .unwrap();
        let _fourth_client = client_links.recv().await.unwrap();
        let _fourth_host = host_links.recv().await.unwrap();
        phase(&mut status, ConnectionPhase::Linked).await;

        client_handle.stop().unwrap();
        yalis_service::finish_controller(&mut client_task)
            .await
            .unwrap();
        assert_eq!(client_handle.status().phase, ConnectionPhase::Stopped);
        assert!(!client_handle.status().connect_intent);
        assert!(client_handle.connect().is_err());
        host_handle.stop().unwrap();
        yalis_service::finish_controller(&mut host_task)
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalled_or_failed_cleanup_stops_instead_of_reconnecting() {
    timeout(Duration::from_secs(8), async {
        for stall in [true, false] {
            let host = credentials();
            let client = credentials();
            let hp = host.certificate.clone();
            let cp = client.certificate.clone();
            let (controller, handle) = ConnectionController::bind(
                &settings(ConfiguredRole::Host, &cp, "127.0.0.1:1", true),
                "127.0.0.1:0".parse().unwrap(),
                host,
            )
            .unwrap();
            let address = controller.local_addr().unwrap();
            let peer = PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), client, hp).unwrap();
            let mut status = handle.subscribe();
            let task = tokio::spawn(controller.run(move |_link, mut cancel| async move {
                let _ = cancel.wait_for(|stop| *stop).await;
                if stall {
                    std::future::pending().await
                } else {
                    Err(SessionCleanupFailure::new("Owned worker could not be reaped").into())
                }
            }));
            let link = peer.connect(address).await.unwrap();
            phase(&mut status, ConnectionPhase::Linked).await;
            handle.disconnect().unwrap();
            let error = timeout(
                Duration::from_millis(yalis_core::OWNER_STALL_MS + 1000),
                task,
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
            assert!(error.to_string().contains(if stall {
                "cleanup deadline expired"
            } else {
                "worker cleanup failed"
            }));
            assert_eq!(handle.status().phase, ConnectionPhase::Stopped);
            assert!(!handle.status().connect_intent);
            assert!(handle.connect().is_err());
            timeout(Duration::from_secs(1), link.closed())
                .await
                .unwrap();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn dropping_all_desktop_handles_does_not_stop_the_controller() {
    let own = credentials();
    let peer = credentials();
    let (controller, handle) = ConnectionController::bind(
        &settings(
            ConfiguredRole::Host,
            &peer.certificate,
            "127.0.0.1:1",
            false,
        ),
        "127.0.0.1:0".parse().unwrap(),
        own,
    )
    .unwrap();
    let mut status = handle.subscribe();
    drop(handle);
    let task = tokio::spawn(controller.run(|_link, _cancel| std::future::pending()));
    // A change here would be an incorrect shutdown triggered by sender loss.
    assert!(
        timeout(Duration::from_millis(30), async {
            loop {
                if status.borrow_and_update().phase == ConnectionPhase::Stopped {
                    return;
                }
                status.changed().await.unwrap();
            }
        })
        .await
        .is_err()
    );
    assert!(!task.is_finished());
    task.abort(); // Only this test's idle controller; no native worker exists.
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(status.borrow().phase, ConnectionPhase::Stopped);
}
