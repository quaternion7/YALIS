mod support;
use std::{sync::atomic::Ordering, time::Duration};
use support::*;
use tokio::time::{Instant, timeout};
use yalis_core::*;
use yalis_transport::*;
use yalis_wire::*;

#[tokio::test]
async fn mutually_pinned_peers_exchange_all_lanes() {
    timeout(Duration::from_secs(5), async {
        let pair = Pair::direct().await;
        pair.hello().await;
        let origin = Instant::now();
        let (mut source, mut r) = initial(&pair, origin).await;
        let record = source.down(A, 0).unwrap().unwrap();
        let frame = Frame::Records {
            epoch: E,
            records: vec![record],
        };
        let mut writer = pair.host.open_input().await.unwrap();
        writer.send(&frame).await.unwrap();
        let mut reader = pair.client.accept_input().await.unwrap();
        let Frame::Records { epoch, records } = reader.receive().await.unwrap() else {
            panic!()
        };
        r.records(epoch, &records, now(origin)).unwrap();
        pair.host.send_datagram(&frame).unwrap();
        let mut assembler = Assembler::new(E);
        apply_datagram(
            &mut r,
            &mut assembler,
            pair.client.receive_datagram().await.unwrap(),
            now(origin),
        )
        .unwrap();
        assert_eq!(r.backend().log.len(), 1);
        pair.client
            .send_datagram(&Frame::AppliedAck {
                epoch: E,
                history_seq: 1,
            })
            .unwrap();
        assert_eq!(
            pair.host.receive_datagram().await.unwrap(),
            Frame::AppliedAck {
                epoch: E,
                history_seq: 1
            }
        );
        source.acknowledge(E, 1).unwrap();
        assert!(source.journal().is_empty());
        assert!(pair.host.datagram_limit().unwrap() <= DATAGRAM_CAP);
        assert_ne!(
            pair.host_endpoint.local_addr().unwrap(),
            pair.client_endpoint.local_addr().unwrap()
        );
        pair.host.close();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn idle_link_survives_past_the_five_second_transport_timeout() {
    timeout(Duration::from_secs(8), async {
        let pair = Pair::direct().await;
        pair.hello().await;
        tokio::time::sleep(Duration::from_secs(6)).await;
        let frame = Frame::Records {
            epoch: E,
            records: vec![],
        };
        pair.host.send_datagram(&frame).unwrap();
        assert_eq!(pair.client.receive_datagram().await.unwrap(), frame);
        pair.host.close();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn empty_route_buffers_a_tap_across_a_snapshot_hiccup() {
    timeout(Duration::from_secs(3), async {
        let pair = Pair::direct().await;
        let origin = Instant::now();
        let (mut source, mut destination) = initial(&pair, origin).await;
        // Withhold freshness replies beyond the held-input lease, while the
        // transport itself remains connected. The empty route must survive.
        tokio::time::sleep(Duration::from_millis(LEASE_MS + 20)).await;
        destination.tick(now(origin)).unwrap();
        let records = vec![
            source.down(A, now(origin)).unwrap().unwrap(),
            source.up(A, now(origin)).unwrap().unwrap(),
        ];
        let frame = Frame::Records { epoch: E, records };
        let mut writer = pair.host.open_input().await.unwrap();
        writer.send(&frame).await.unwrap();
        let mut reader = pair.client.accept_input().await.unwrap();
        let Frame::Records { epoch, records } = reader.receive().await.unwrap() else {
            panic!("Expected ordered tap history")
        };
        destination.records(epoch, &records, now(origin)).unwrap();
        assert!(destination.backend().log.is_empty());
        let id = destination.probe(now(origin)).unwrap();
        pair.client
            .send_datagram(&Frame::Probe { epoch: E, id })
            .unwrap();
        assert_eq!(
            pair.host.receive_datagram().await.unwrap(),
            Frame::Probe { epoch: E, id }
        );
        pair.host
            .send_snapshot(&source.snapshot(id, now(origin)).unwrap())
            .unwrap();
        let mut assembler = Assembler::new(E);
        while destination.history_seq() != 2 {
            apply_datagram(
                &mut destination,
                &mut assembler,
                pair.client.receive_datagram().await.unwrap(),
                now(origin),
            )
            .unwrap();
        }
        destination.records(epoch, &records, now(origin)).unwrap();
        assert_eq!(
            destination.backend().log,
            records.iter().map(|r| r.change.clone()).collect::<Vec<_>>()
        );
        assert!(destination.injected_held().is_empty());
        assert!(!destination.is_terminal());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn unknown_server_certificate_is_rejected() {
    timeout(Duration::from_secs(5), async {
        let host = credentials();
        let client = credentials();
        let stranger = credentials();
        let server =
            PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), host, pin(&client)).unwrap();
        let client =
            PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), client, pin(&stranger)).unwrap();
        let (client_result, _) = tokio::join!(
            client.connect(server.local_addr().unwrap()),
            server.accept()
        );
        assert!(client_result.is_err());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn unknown_client_certificate_is_rejected_by_listener() {
    timeout(Duration::from_secs(5), async {
        let host = credentials();
        let client = credentials();
        let stranger = credentials();
        let host_pin = pin(&host);
        let server =
            PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), host, pin(&stranger)).unwrap();
        let client = PeerEndpoint::bind("127.0.0.1:0".parse().unwrap(), client, host_pin).unwrap();
        let (_, server_result) = tokio::join!(
            client.connect(server.local_addr().unwrap()),
            server.accept()
        );
        assert!(server_result.is_err());
    })
    .await
    .unwrap();
}

#[test]
fn capability_or_session_mismatch_fails_before_route_preparation() {
    assert!(
        Link::validate_hello(
            &Frame::Hello {
                epoch: E,
                capabilities: 0b111
            },
            E
        )
        .is_err(),
        "A peer without route-phase acknowledgements must fail before capture"
    );
    assert!(
        Link::validate_hello(
            &Frame::Hello {
                epoch: E,
                capabilities: 0
            },
            E
        )
        .is_err()
    );
    assert!(
        Link::validate_hello(
            &Frame::Hello {
                epoch: E,
                capabilities: REQUIRED_CAPABILITIES
            },
            Epoch { route: 2, ..E }
        )
        .is_err()
    );
}

#[tokio::test]
async fn datagrams_release_while_input_stream_application_reader_is_gated() {
    timeout(Duration::from_secs(5), async {
        let pair = Pair::direct().await;
        let origin = Instant::now();
        let (mut source, mut r) = initial(&pair, origin).await;
        let down = source.down(A, 0).unwrap().unwrap();
        let mut writer = pair.host.open_input().await.unwrap();
        writer
            .send(&Frame::Records {
                epoch: E,
                records: vec![down],
            })
            .await
            .unwrap();
        let mut reader = pair.client.accept_input().await.unwrap();
        let Frame::Records { epoch, records } = reader.receive().await.unwrap() else {
            panic!()
        };
        r.records(epoch, &records, now(origin)).unwrap();
        let up = source.up(A, 0).unwrap().unwrap();
        writer
            .send(&Frame::Records {
                epoch: E,
                records: vec![up],
            })
            .await
            .unwrap();
        let mut snapshot = source.snapshot(1, 0).unwrap();
        snapshot.recent.clear(); // Isolate R3 from recent-history repair.
        pair.host.send_snapshot(&snapshot).unwrap();
        let mut assembler = Assembler::new(E);
        apply_datagram(
            &mut r,
            &mut assembler,
            pair.client.receive_datagram().await.unwrap(),
            now(origin),
        )
        .unwrap();
        assert!(r.backend().held.is_empty());
        assert_eq!(r.history_seq(), 1);
        let gate_start = Instant::now();
        while gate_start.elapsed() < Duration::from_millis(200) {
            // Stream read is intentionally absent. Freshness/recent records run.
            let id = r.probe(now(origin)).unwrap();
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
            apply_datagram(
                &mut r,
                &mut assembler,
                pair.client.receive_datagram().await.unwrap(),
                now(origin),
            )
            .unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            r.tick(now(origin)).unwrap();
        }
        assert_eq!(r.history_seq(), 2); // RecentRecords repaired the stalled lane.
        assert_eq!(r.backend().log.len(), 2);
        let Frame::Records { epoch, records } = reader.receive().await.unwrap() else {
            panic!()
        };
        r.records(epoch, &records, now(origin)).unwrap();
        assert_eq!(r.backend().log.len(), 2);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn ten_thousand_short_taps_arrive_once_through_real_quic() {
    timeout(Duration::from_secs(15), async {
        let pair = Pair::direct().await;
        let origin = Instant::now();
        let (mut source, mut r) = initial(&pair, origin).await;
        let mut assembler = Assembler::new(E);
        let mut writer = pair.host.open_input().await.unwrap();
        let mut reader = None;
        let mut id = 1;
        let mut last_probe = 0;
        for batch in 0..625 {
            let mut records = Vec::new();
            for _ in 0..16 {
                records.push(source.down(A, 0).unwrap().unwrap());
                records.push(source.up(A, 0).unwrap().unwrap());
            }
            writer.send(&Frame::Records { epoch: E, records }).await.unwrap();
            if reader.is_none() { reader = Some(pair.client.accept_input().await.unwrap()); }
            if now(origin).saturating_sub(last_probe) >= PROBE_INTERVAL_MS {
                last_probe = now(origin);
                id = r.probe(last_probe).unwrap();
            }
            pair.client.send_datagram(&Frame::Probe { epoch: E, id }).unwrap();
            loop { if let Frame::Probe { id: received, .. } = pair.host.receive_datagram().await.unwrap() { assert_eq!(received, id); break; } }
            pair.host.send_snapshot(&source.snapshot(id, 0).unwrap()).unwrap();
            let target = (batch + 1) * 32;
            let mut fresh_snapshot = false;
            while r.history_seq() < target || !fresh_snapshot {
                tokio::select! {
                    frame = reader.as_mut().unwrap().receive() => {
                        let Frame::Records { epoch, records } = frame.unwrap() else { panic!() };
                        r.records(epoch, &records, now(origin)).unwrap();
                    }
                    frame = pair.client.receive_datagram() => {
                        let frame = frame.unwrap();
                        fresh_snapshot |= matches!(&frame, Frame::SnapshotPart(part) if part.probe == id);
                        apply_datagram(&mut r, &mut assembler, frame, now(origin)).unwrap();
                    }
                }
            }
            source.acknowledge(E, r.history_seq()).unwrap();
        }
        assert_eq!(r.backend().log.len(), 20_000);
        assert!(r.backend().held.is_empty());
        assert!(r.fault().is_none());
        eprintln!("healthy loopback: 10000 synthetic taps, 20000 transitions, elapsed_ms={}, no duplicates/loss; not OS input latency", now(origin));
    }).await.unwrap();
}

async fn impaired_trace(loss: u64, seed: u64) {
    let (host, client) = endpoints();
    let proxy = Proxy::start(
        host.local_addr().unwrap(),
        Impairment {
            loss_percent: loss,
            jitter_ms: 5,
            duplicate_every: 7,
            seed,
        },
    )
    .await;
    let pair = Pair::connect(host, client, Some(proxy.address)).await;
    let origin = Instant::now();
    let (mut source, mut r) = initial(&pair, origin).await;
    proxy.mode.store(1, Ordering::Relaxed);
    let mut all = Vec::new();
    for _ in 0..48 {
        all.push(source.down(A, 0).unwrap().unwrap());
        all.push(source.up(A, 0).unwrap().unwrap());
    }
    let (done, mut finished) = tokio::sync::oneshot::channel();
    let source_task = async {
        let mut writer = pair.host.open_input().await.unwrap();
        for records in all.chunks(32) {
            writer
                .send(&Frame::Records {
                    epoch: E,
                    records: records.to_vec(),
                })
                .await
                .unwrap();
        }
        let mut heartbeat = tokio::time::interval(Duration::from_millis(10));
        let mut probe = 1;
        loop {
            tokio::select! {
                _ = &mut finished => break,
                frame = pair.host.receive_datagram() => match frame.unwrap() {
                    Frame::Probe { id, .. } => { probe = id; pair.host.send_snapshot(&source.snapshot(probe, 0).unwrap()).unwrap(); }
                    Frame::AppliedAck { epoch, history_seq } => source.acknowledge(epoch, history_seq).unwrap(),
                    _ => panic!(),
                },
                _ = heartbeat.tick() => pair.host.send_snapshot(&source.snapshot(probe, 0).unwrap()).unwrap(),
            }
        }
    };
    let destination_task = async {
        let mut reader = pair.client.accept_input().await.unwrap();
        let mut assembler = Assembler::new(E);
        let mut probe_timer = tokio::time::interval(Duration::from_millis(20));
        let mut timer = tokio::time::interval(Duration::from_millis(2));
        loop {
            let result = tokio::select! {
                frame = reader.receive() => {
                    let Frame::Records { epoch, records } = frame.unwrap() else { panic!() };
                    r.records(epoch, &records, now(origin)).map(|_| ())
                }
                frame = pair.client.receive_datagram() => apply_datagram(&mut r, &mut assembler, frame.unwrap(), now(origin)),
                _ = probe_timer.tick() => match r.probe(now(origin)) {
                    Ok(id) => { pair.client.send_datagram(&Frame::Probe { epoch: E, id }).unwrap(); Ok(()) }
                    Err(fault) => Err(fault),
                },
                _ = timer.tick() => r.tick(now(origin)),
            };
            if result.is_err() || r.history_seq() == 96 {
                break;
            }
            pair.client
                .send_datagram(&Frame::AppliedAck {
                    epoch: E,
                    history_seq: r.history_seq(),
                })
                .unwrap();
        }
        done.send(()).unwrap();
    };
    tokio::join!(source_task, destination_task);
    assert!(r.backend().held.is_empty());
    if r.fault().is_none() {
        assert_eq!(r.backend().log.len(), 96);
    } else {
        assert!(r.is_terminal());
    }
    assert!(proxy.forwarded.load(Ordering::Relaxed) > 0);
    eprintln!(
        "UDP proxy seed={seed} loss={loss}% jitter=0..5ms duplicate_every=7 history={} fault={:?} dropped={} duplicated={} elapsed_ms={}",
        r.history_seq(),
        r.fault(),
        proxy.dropped.load(Ordering::Relaxed),
        proxy.duplicated.load(Ordering::Relaxed),
        now(origin)
    );
}

#[tokio::test]
async fn seeded_packet_loss_jitter_duplication_and_reordering() {
    timeout(Duration::from_secs(15), async {
        for (loss, seed) in [(1, 0x101), (5, 0x505), (10, 0x1010)] {
            impaired_trace(loss, seed).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn real_blackout_expires_lease_and_clears_held_state() {
    timeout(Duration::from_secs(5), async {
        let (host, client) = endpoints();
        let proxy = Proxy::start(
            host.local_addr().unwrap(),
            Impairment {
                loss_percent: 0,
                jitter_ms: 0,
                duplicate_every: 0,
                seed: 1,
            },
        )
        .await;
        let pair = Pair::connect(host, client, Some(proxy.address)).await;
        let origin = Instant::now();
        let (mut source, mut r) = initial(&pair, origin).await;
        source.down(A, 0).unwrap();
        pair.host
            .send_snapshot(&source.snapshot(1, 0).unwrap())
            .unwrap();
        let mut assembler = Assembler::new(E);
        apply_datagram(
            &mut r,
            &mut assembler,
            pair.client.receive_datagram().await.unwrap(),
            now(origin),
        )
        .unwrap();
        assert_eq!(r.backend().held.get(&A), Some(&1));
        proxy.mode.store(4, Ordering::Relaxed);
        let deadline = r.lease_deadline().unwrap();
        let mut timer = tokio::time::interval(Duration::from_millis(2));
        while !r.is_terminal() {
            timer.tick().await;
            let _ = r.tick(now(origin));
        }
        assert_eq!(r.fault(), Some(Fault::LeaseExpired));
        assert!(r.backend().held.is_empty());
        eprintln!(
            "blackout: lease_deadline_ms={deadline} observed_cleanup_ms={} (synthetic backend)",
            now(origin)
        );
        proxy.mode.store(0, Ordering::Relaxed);
        assert_eq!(
            r.records(
                E,
                &source.journal().iter().cloned().collect::<Vec<_>>(),
                now(origin)
            ),
            Ok(Effect::Ignored)
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn large_fragmented_snapshot_survives_the_transport_send_queue() {
    timeout(Duration::from_secs(5), async {
        let pair = Pair::direct().await;
        let snapshot = Snapshot {
            epoch: E,
            state_seq: 1,
            event_cut: 1024,
            source_tick: 0,
            probe: 1,
            held: (1..=1024)
                .map(|usage| (Input::Key { page: 12, usage }, usage as u64))
                .collect(),
            recent: vec![],
        };
        assert!(
            fragment(&snapshot, pair.host.datagram_limit().unwrap())
                .unwrap()
                .len()
                > 4
        );
        pair.host.send_snapshot(&snapshot).unwrap();
        let mut assembler = Assembler::new(E);
        loop {
            let Frame::SnapshotPart(part) = pair.client.receive_datagram().await.unwrap() else {
                panic!()
            };
            if let Some(decoded) = assembler.push(part, 0).unwrap() {
                assert_eq!(decoded, snapshot);
                break;
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn asymmetric_packet_loss_cannot_renew_a_lease_with_old_probe_echoes() {
    timeout(Duration::from_secs(5), async {
        for mode in [2, 3] {
            let (host, client) = endpoints();
            let proxy = Proxy::start(host.local_addr().unwrap(), Impairment {
                loss_percent: 0, jitter_ms: 0, duplicate_every: 0, seed: 0x55,
            }).await;
            let pair = Pair::connect(host, client, Some(proxy.address)).await;
            let origin = Instant::now();
            let (mut source, mut r) = initial(&pair, origin).await;
            source.down(A, 0).unwrap();
            pair.host.send_snapshot(&source.snapshot(1, 0).unwrap()).unwrap();
            let mut assembler = Assembler::new(E);
            apply_datagram(&mut r, &mut assembler, pair.client.receive_datagram().await.unwrap(), now(origin)).unwrap();
            proxy.mode.store(mode, Ordering::Relaxed);
            let mut heartbeat = tokio::time::interval(Duration::from_millis(10));
            let mut probes = tokio::time::interval(Duration::from_millis(20));
            let mut timer = tokio::time::interval(Duration::from_millis(2));
            let mut echoed = 1;
            let mut received_snapshots = 0;
            while !r.is_terminal() {
                tokio::select! {
                    frame = pair.client.receive_datagram() => {
                        received_snapshots += 1;
                        let _ = apply_datagram(&mut r, &mut assembler, frame.unwrap(), now(origin));
                    }
                    frame = pair.host.receive_datagram() => {
                        let Frame::Probe { id, .. } = frame.unwrap() else { panic!() };
                        echoed = id;
                    }
                    _ = heartbeat.tick() => pair.host.send_snapshot(&source.snapshot(echoed, 0).unwrap()).unwrap(),
                    _ = probes.tick() => {
                        if let Ok(id) = r.probe(now(origin)) {
                            pair.client.send_datagram(&Frame::Probe { epoch: E, id }).unwrap();
                        }
                    }
                    _ = timer.tick() => { let _ = r.tick(now(origin)); }
                }
            }
            assert_eq!(r.fault(), Some(Fault::LeaseExpired));
            assert!(r.backend().held.is_empty());
            assert!(proxy.dropped.load(Ordering::Relaxed) > 0);
            if mode == 2 { assert!(received_snapshots > 0, "old probe echo train must actually arrive"); }
            eprintln!("asymmetric drop mode={mode}: received_snapshots={received_snapshots} cleanup_ms={} fault={:?}", now(origin), r.fault());
        }
    }).await.unwrap();
}

#[tokio::test]
async fn blocked_clipboard_stream_does_not_block_input_history() {
    timeout(Duration::from_secs(5), async {
        let pair = Pair::direct().await;
        pair.hello().await;
        let (mut auxiliary, _) = pair.host.open_auxiliary().await.unwrap();
        auxiliary.write_all(b"YALISA01").await.unwrap();
        let (_reply, _unread) = pair.client.accept_auxiliary().await.unwrap();
        let sending =
            tokio::spawn(async move { auxiliary.write_all(&vec![0x41; 1024 * 1024]).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let frame = Frame::Records {
            epoch: E,
            records: vec![],
        };
        let mut input = pair.host.open_input().await.unwrap();
        input.send(&frame).await.unwrap();
        let mut receive = pair.client.accept_input().await.unwrap();
        assert_eq!(receive.receive().await.unwrap(), frame);
        assert!(!sending.is_finished());
        sending.abort();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn optional_bulk_backpressure_does_not_block_ui_or_input_streams() {
    use yalis_wire::interaction::*;
    timeout(Duration::from_secs(5), async {
        let pair = Pair::direct().await;
        pair.hello().await;
        let (host, client) = tokio::join!(
            interaction_streams(&pair.host, true),
            interaction_streams(&pair.client, false)
        );
        let mut host = host.unwrap();
        let mut client = client.unwrap();
        let progress = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let sent = progress.clone();
        let bulk = tokio::spawn(async move {
            host.clipboard_send
                .send(&ClipboardData::Start {
                    id: 1,
                    format: ClipboardFormat::Text,
                    size: CLIPBOARD_BYTES,
                })
                .await
                .unwrap();
            use base64::{Engine, engine::general_purpose::STANDARD};
            let data = STANDARD.encode(vec![b'a'; CLIPBOARD_PART_BYTES]);
            for offset in (0..CLIPBOARD_BYTES).step_by(CLIPBOARD_PART_BYTES) {
                host.clipboard_send
                    .send(&ClipboardData::Chunk {
                        id: 1,
                        offset,
                        data: data.clone(),
                    })
                    .await
                    .unwrap();
                sent.fetch_add(1, Ordering::Release);
            }
        });
        while progress.load(Ordering::Acquire) < 8 {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            !bulk.is_finished(),
            "Bulk stream must actually be backpressured"
        );
        // Intentionally leave clipboard_recv unread. UI/control and input
        // retain their own progress; no native input is created by this proof.
        let ui = InteractionControl::MenuCancelled {
            id: 2,
            scope: InteractionScope {
                run: [1; 16],
                revision: 1,
                selection: 0,
            },
        };
        host.control_send.send(&ui).await.unwrap();
        assert_eq!(client.control_recv.receive().await.unwrap(), ui);
        let mut input = pair.host.open_input().await.unwrap();
        let frame = Frame::Records {
            epoch: E,
            records: vec![],
        };
        input.send(&frame).await.unwrap();
        let mut receiver = pair.client.accept_input().await.unwrap();
        assert_eq!(receiver.receive().await.unwrap(), frame);
        bulk.abort();
        let _ = bulk.await;
        drop((host.control_recv, host.control_send, host.clipboard_recv));
        drop(client);
        input.send(&frame).await.unwrap();
        assert_eq!(receiver.receive().await.unwrap(), frame);
        assert!(!pair.host.is_closed() && !pair.client.is_closed());
        pair.host.close();
    })
    .await
    .unwrap();
}
