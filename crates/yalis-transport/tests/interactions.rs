use rustls::pki_types::PrivatePkcs8KeyDer;
use std::{sync::Arc, time::Duration};
use tokio::time::timeout;
use yalis_transport::*;
use yalis_wire::interaction::*;
use yalis_wire::{Frame, REQUIRED_CAPABILITIES};
fn credentials() -> Credentials {
    let c = rcgen::generate_simple_self_signed(vec![PEER_NAME.into()]).unwrap();
    Credentials {
        certificate: c.cert.der().clone(),
        private_key: PrivatePkcs8KeyDer::from(c.signing_key.serialize_der()).into(),
    }
}
#[tokio::test]
async fn three_v2_streams_bridge_ui_and_failed_extras_leave_input_control_alive() {
    timeout(Duration::from_secs(5), async {
        let h = credentials();
        let c = credentials();
        let hp = h.certificate.clone();
        let cp = c.certificate.clone();
        let host =
            PeerEndpoint::bind_registry("127.0.0.1:0".parse().unwrap(), h, vec![cp]).unwrap();
        let client =
            PeerEndpoint::bind_registry("127.0.0.1:0".parse().unwrap(), c, vec![hp]).unwrap();
        let (h, c) = tokio::join!(host.accept(), client.connect(host.local_addr().unwrap()));
        let h = h.unwrap();
        let c = c.unwrap();
        let (mut input_send, _input_recv) = h.open_control().await.unwrap();
        let epoch = yalis_core::Epoch {
            session: [5; 16],
            route: 0,
        };
        let hello = Frame::Hello {
            epoch,
            capabilities: REQUIRED_CAPABILITIES | INTERACTION_CAPABILITY,
        };
        input_send.send(&hello).await.unwrap();
        let (_reply, mut input_reader) = c.accept_control().await.unwrap();
        assert_eq!(input_reader.receive().await.unwrap(), hello);
        let hub = Arc::new(InteractionHub::default());
        let ui_hub = hub.clone();
        let ui = tokio::spawn(async move { serve_interaction_ui(&c, ui_hub).await });
        let mut streams = interaction_streams(&h, true).await.unwrap();
        let caps = UiCapabilities {
            edges: None,
            selector: true,
            text: true,
            png: false,
            files: false,
            paste_shortcut: None,
        };
        loop {
            let reply = hub
                .poll(InteractionPoll {
                    capabilities: caps,
                    ..InteractionPoll::default()
                })
                .unwrap();
            if reply.generation != 0 {
                break;
            }
            tokio::task::yield_now().await;
        }
        while streams.control_recv.receive().await.unwrap()
            != (InteractionControl::Capabilities { capabilities: caps })
        {}
        let scope = InteractionScope {
            run: [1; 16],
            revision: 1,
            selection: 0,
        };
        let packet = InteractionControl::MenuCancelled { id: 7, scope };
        streams.control_send.send(&packet).await.unwrap();
        loop {
            let reply = hub
                .poll(InteractionPoll {
                    capabilities: caps,
                    ..InteractionPoll::default()
                })
                .unwrap();
            if let Some((id, received)) = reply.control {
                assert_eq!(received, packet);
                hub.poll(InteractionPoll {
                    generation: reply.generation,
                    ack_control: id,
                    sequence_control: 1,
                    control: Some(InteractionControl::MenuReady { id: 7, scope }),
                    capabilities: caps,
                    ..InteractionPoll::default()
                })
                .unwrap();
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(
            streams.control_recv.receive().await.unwrap(),
            InteractionControl::MenuReady { id: 7, scope }
        );
        drop(streams);
        assert!(ui.await.unwrap().is_err());
        assert_eq!(hub.poll(InteractionPoll::default()).unwrap().generation, 0);
        // This original input-control stream remains open throughout the two
        // feature streams. Dropping extras cannot tear it or its QUIC link down.
        input_send.send(&hello).await.unwrap();
        assert_eq!(input_reader.receive().await.unwrap(), hello);
        assert!(!h.is_closed());
        host.close();
        client.close();
    })
    .await
    .unwrap();
}
