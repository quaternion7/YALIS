use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use yalis_android::{Error, receive_link};
use yalis_core::{Backend, Change, Epoch, Input, Sender};
use yalis_transport::{Credentials, PeerEndpoint};
use yalis_wire::{Frame, REQUIRED_CAPABILITIES};

struct Observed {
    held: Arc<AtomicBool>,
    pressed: Arc<AtomicBool>,
}
impl Backend for Observed {
    type Error = std::io::Error;
    fn apply(&mut self, operations: &[Change]) -> std::io::Result<()> {
        for operation in operations {
            match operation {
                Change::Down { .. } => {
                    self.held.store(true, Ordering::Release);
                    self.pressed.store(true, Ordering::Release);
                }
                Change::Up { .. } => self.held.store(false, Ordering::Release),
                _ => {}
            }
        }
        Ok(())
    }
    fn release_all(&mut self) -> std::io::Result<()> {
        self.held.store(false, Ordering::Release);
        Ok(())
    }
}
fn identity() -> Credentials {
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["yalis.local".to_owned()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    Credentials {
        certificate: cert.der().clone(),
        private_key: rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
    }
}

async fn prove(multi: bool, extras: bool) -> Result<(), Error> {
    let a = identity();
    let b = identity();
    let a_cert = a.certificate.clone();
    let b_cert = b.certificate.clone();
    let host = if multi {
        PeerEndpoint::bind_registry("127.0.0.1:0".parse()?, a, vec![b_cert])?
    } else {
        PeerEndpoint::bind("127.0.0.1:0".parse()?, a, b_cert)?
    };
    let phone = if multi {
        PeerEndpoint::bind_registry("127.0.0.1:0".parse()?, b, vec![a_cert])?
    } else {
        PeerEndpoint::bind("127.0.0.1:0".parse()?, b, a_cert)?
    };
    let stop = AtomicBool::new(false);
    let held = Arc::new(AtomicBool::new(false));
    let pressed = Arc::new(AtomicBool::new(false));
    let mut backend = Observed {
        held: held.clone(),
        pressed: pressed.clone(),
    };
    let host_task = async {
        let link = host.accept().await?;
        if multi {
            let (mut tx, mut rx) = link.open_auxiliary().await?;
            tx.write_all(&[b'Y', b'M', b'P', 2, 0, 0, 0, 0]).await?;
            tx.finish()?;
            let mut response = [0; 8];
            rx.read_exact(&mut response).await?;
            assert_eq!(response, [b'Y', b'M', b'P', 2, 1, 0, 0, 0]);
        }
        let epoch = Epoch {
            session: [7; 16],
            route: 1,
        };
        let (mut tx, mut rx) = link.open_control().await?;
        let hello = Frame::Hello {
            epoch: Epoch { route: 0, ..epoch },
            capabilities: REQUIRED_CAPABILITIES
                | if extras {
                    yalis_wire::interaction::INTERACTION_CAPABILITY
                } else {
                    0
                },
        };
        tx.send(&hello).await?;
        assert_eq!(rx.receive().await?, hello);
        if extras {
            // Only optional UI streams are deliberately retired. Native input
            // and freshness must still work on the same primary connection.
            let streams = yalis_transport::interaction_streams(&link, true).await?;
            drop(streams);
        }
        let mut input = link.open_input().await?;
        tx.send(&Frame::Prepare(epoch)).await?;
        let mut sender = Sender::new(epoch);
        let started = tokio::time::Instant::now();
        let mut blackhole = false;
        loop {
            tokio::select! {
                frame = rx.receive() => match frame? {
                    Frame::Ready(e) => { assert_eq!(e, epoch); tx.send(&Frame::Commit(epoch)).await?; }
                    Frame::Commit(e) => {
                        assert_eq!(e, epoch);
                        let record = sender.down(Input::key(4), started.elapsed().as_millis() as u64)?.unwrap();
                        input.send(&Frame::Records { epoch, records: vec![record] }).await?;
                    }
                    Frame::Fault { code, .. } => {
                        assert!(blackhole); assert_eq!(code, 6);
                        assert!(pressed.load(Ordering::Acquire)); assert!(!held.load(Ordering::Acquire));
                        assert!(!link.is_closed(), "Held-input expiry should not close the QUIC connection");
                        stop.store(true, Ordering::Release); break;
                    }
                    other => panic!("Unexpected control: {other:?}"),
                },
                frame = link.receive_datagram() => match frame? {
                    Frame::Probe { id, .. } if !blackhole => link.send_snapshot(&sender.snapshot(id, started.elapsed().as_millis() as u64)?)?,
                    Frame::AppliedAck { history_seq: 1, .. } => blackhole = true,
                    _ => {}
                }
            }
        }
        Ok::<_, Error>(())
    };
    let client_task = async {
        let link = phone.connect(host.local_addr()?).await?;
        if extras {
            yalis_android::receive_link_with_interactions(
                link,
                multi,
                &mut backend,
                &stop,
                Some(Arc::new(yalis_transport::InteractionHub::default())),
            )
            .await
        } else {
            receive_link(link, multi, &mut backend, &stop).await
        }
    };
    let (host_result, phone_result) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(host_task, client_task)
    })
    .await?;
    host_result?;
    phone_result?;
    Ok(())
}

#[tokio::test]
async fn pair_client_applies_input_and_releases_on_freshness_loss_without_link_drop() {
    prove(false, false).await.unwrap();
}
#[tokio::test]
async fn multi_client_negotiates_and_releases_on_freshness_loss_without_link_drop() {
    prove(true, false).await.unwrap();
}

struct SlowInput {
    applied: Arc<Mutex<Vec<Change>>>,
}
impl Backend for SlowInput {
    type Error = std::io::Error;
    fn apply(&mut self, changes: &[Change]) -> std::io::Result<()> {
        // Model the measured blocking guardian RPC on the phone's single-thread
        // runtime. No real devices or input are used by this regression.
        std::thread::sleep(Duration::from_millis(1));
        self.applied.lock().unwrap().extend_from_slice(changes);
        Ok(())
    }
    fn release_all(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test(flavor = "current_thread")]
async fn slow_native_writes_preserve_typing_and_freshness_during_input_bursts() {
    let a = identity();
    let b = identity();
    let a_cert = a.certificate.clone();
    let b_cert = b.certificate.clone();
    let host = PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), a, b_cert).unwrap();
    let phone = PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), b, a_cert).unwrap();
    let stop = AtomicBool::new(false);
    let applied = Arc::new(Mutex::new(Vec::new()));
    let mut backend = SlowInput {
        applied: applied.clone(),
    };
    let host_task = async {
        let link = host.accept().await?;
        let epoch = Epoch {
            session: [9; 16],
            route: 1,
        };
        let (mut tx, mut rx) = link.open_control().await?;
        let hello = Frame::Hello {
            epoch: Epoch { route: 0, ..epoch },
            capabilities: REQUIRED_CAPABILITIES,
        };
        tx.send(&hello).await?;
        assert_eq!(rx.receive().await?, hello);
        let mut input = link.open_input().await?;
        tx.send(&Frame::Prepare(epoch)).await?;
        let started = tokio::time::Instant::now();
        let mut sender = Sender::new(epoch);
        let mut expected = Vec::new();
        let mut bursts = 0;
        let mut probes = 0;
        let mut final_seq = 0;
        let mut final_sent_at = started;
        loop {
            let send_burst = tokio::select! {
                frame = rx.receive() => match frame? {
                    Frame::Ready(e) => { assert_eq!(e, epoch); tx.send(&Frame::Commit(epoch)).await?; false }
                    Frame::Commit(e) => { assert_eq!(e, epoch); true }
                    Frame::Fault { code, .. } => panic!("Input burst expired route: code={code}"),
                    other => panic!("Unexpected control: {other:?}"),
                },
                frame = link.receive_datagram() => match frame? {
                    Frame::Probe { id, .. } => {
                        probes += 1;
                        link.send_snapshot(&sender.snapshot(id, started.elapsed().as_millis() as u64)?)?;
                        false
                    }
                    Frame::AppliedAck { history_seq, .. } => {
                        // An ACK may never run ahead of successful native writes.
                        assert!(applied.lock().unwrap().len() >= history_seq as usize);
                        sender.acknowledge(epoch, history_seq)?;
                        if final_seq != 0 && history_seq == final_seq {
                            assert!(final_sent_at.elapsed() < Duration::from_millis(150), "Source pending-age budget exceeded");
                            if bursts == 4 { break; }
                            true
                        } else { false }
                    }
                    other => panic!("Unexpected datagram: {other:?}"),
                }
            };
            if send_burst {
                let now = started.elapsed().as_millis() as u64;
                let mut records = Vec::new();
                // A held modifier keeps the freshness lease safety-relevant;
                // repeated taps expose missing letters instead of only motion.
                records.push(sender.down(Input::key(0xe0), now)?.unwrap());
                for _ in 0..40 {
                    records.push(sender.down(Input::key(4), now)?.unwrap());
                    records.push(sender.motion(2, -1, now)?);
                    records.push(sender.wheel(0, 120, now)?);
                    records.push(sender.up(Input::key(4), now)?.unwrap());
                    records.push(sender.motion(-2, 1, now)?);
                }
                records.push(sender.up(Input::key(0xe0), now)?.unwrap());
                final_seq = sender.event_cut();
                final_sent_at = tokio::time::Instant::now();
                bursts += 1;
                for record in records {
                    expected.push(record.change.clone());
                    input
                        .send(&Frame::Records {
                            epoch,
                            records: vec![record],
                        })
                        .await?;
                }
            }
        }
        assert!(
            probes >= 2,
            "Freshness must keep progressing during native input"
        );
        assert_eq!(
            *applied.lock().unwrap(),
            expected,
            "Every typed transition and motion must retain its order"
        );
        assert_eq!(expected.len(), 808);
        stop.store(true, Ordering::Release);
        Ok::<_, Error>(())
    };
    let phone_task = async {
        let link = phone.connect(host.local_addr()?).await?;
        receive_link(link, false, &mut backend, &stop).await
    };
    let (host_result, phone_result) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(host_task, phone_task)
    })
    .await
    .unwrap();
    host_result.unwrap();
    phone_result.unwrap();
}

#[tokio::test]
async fn retired_optional_surface_does_not_disrupt_input_or_freshness_cleanup() {
    prove(true, true).await.unwrap();
}
