use std::collections::BTreeMap;
use yalis_core::{Backend, Change, Epoch, Fault, Input, MAX_RECORDS};
use yalis_runtime::*;
use yalis_wire::{Frame, fragment};

#[derive(Default)]
struct Trace {
    held: BTreeMap<Input, u64>,
    changes: Vec<Change>,
}
impl Backend for Trace {
    type Error = ();
    fn apply(&mut self, changes: &[Change]) -> Result<(), ()> {
        for change in changes {
            match *change {
                Change::Down { input, press } => assert!(self.held.insert(input, press).is_none()),
                Change::Up { input, press } => assert_eq!(self.held.remove(&input), Some(press)),
                _ => (),
            }
            self.changes.push(change.clone());
        }
        Ok(())
    }
    fn release_all(&mut self) -> Result<(), ()> {
        for (input, press) in std::mem::take(&mut self.held) {
            self.changes.push(Change::Up { input, press });
        }
        Ok(())
    }
}
fn host() -> HostWorker<Trace> {
    let mut host = HostWorker::new(Trace::default(), [Input::key(0x45)]).unwrap();
    host.attach([21; 16]).unwrap();
    host
}
fn press_switch(host: &mut HostWorker<Trace>, now: u64) -> HostEffects {
    let effects = host.physical(1, PhysicalInput::Down(Input::key(0x45)), now);
    host.physical(1, PhysicalInput::Up(Input::key(0x45)), now);
    effects
}
fn prepare(host: &mut HostWorker<Trace>, client: &mut ClientWorker<Trace>) -> Frame {
    let effects = press_switch(host, 1);
    let prepare = effects.control[0].clone();
    let probe = client
        .receive(prepare, 2)
        .into_iter()
        .find(|f| matches!(f, Frame::Probe { .. }))
        .unwrap();
    let effects = host.receive(probe, 3);
    assert!(effects.needs_capture_barrier && effects.snapshots.is_empty());
    let snapshot = host.complete_capture_cycle(3).snapshots.remove(0);
    let ready = fragment(&snapshot, 1000)
        .unwrap()
        .into_iter()
        .flat_map(|f| client.receive(f, 4))
        .find(|f| matches!(f, Frame::Ready(_)))
        .unwrap();
    let effects = host.receive(ready, 5);
    assert!(effects.input.is_empty());
    effects.control[0].clone()
}
fn remote() -> (HostWorker<Trace>, ClientWorker<Trace>) {
    let mut host = host();
    let mut client = ClientWorker::new([21; 16], Trace::default()).unwrap();
    let commit = prepare(&mut host, &mut client);
    let ack = client
        .receive(commit, 6)
        .into_iter()
        .find(|f| matches!(f, Frame::Commit(_)))
        .unwrap();
    host.receive(ack, 7);
    assert_eq!(host.phase(), HostPhase::Remote);
    (host, client)
}

#[test]
fn commit_echo_gates_transition_history_and_preserves_a_completed_tap() {
    let mut host = host();
    let mut client = ClientWorker::new([21; 16], Trace::default()).unwrap();
    let commit = prepare(&mut host, &mut client);
    assert_eq!(host.phase(), HostPhase::Committing);
    assert!(
        host.physical(1, PhysicalInput::Down(Input::key(4)), 6)
            .input
            .is_empty()
    );
    assert!(
        host.physical(1, PhysicalInput::Up(Input::key(4)), 6)
            .input
            .is_empty()
    );
    assert!(host.backend().changes.is_empty());
    let ack = client
        .receive(commit, 6)
        .into_iter()
        .find(|f| matches!(f, Frame::Commit(_)))
        .unwrap();
    let effects = host.receive(ack, 7);
    assert_eq!(host.pending_len(), 0);
    for input in effects.input {
        client.receive(input, 8);
    }
    assert_eq!(client.backend().changes.len(), 2);
    assert!(client.backend().held.is_empty());
}

#[test]
fn probes_and_timers_cannot_sample_a_cached_capture_state() {
    let (mut host, _client) = remote();
    let epoch = host.epoch().unwrap();
    let requested = host.receive(Frame::Probe { epoch, id: 2 }, 10);
    assert!(requested.needs_capture_barrier && requested.snapshots.is_empty());
    assert!(host.tick(11).snapshots.is_empty());
    let sampled = host.complete_capture_cycle(12);
    assert_eq!(sampled.snapshots[0].probe, 2);
    assert!(host.tick(30).snapshots.is_empty());
    let failed = host.capture_lost(31);
    assert_eq!(failed.fault, Some(Fault::CaptureLost));
    assert!(host.complete_capture_cycle(32).snapshots.is_empty());
    assert!(!host.usable());
}

#[test]
fn delayed_capture_response_preserves_a_chord_and_click_without_recovery() {
    let (mut host, mut client) = remote();
    let mut expected = Vec::new();
    // Real measurements include 114 ms network spikes and 67 ms destination
    // helper work. Model a delayed end-to-end freshness response while holding
    // Meta+Enter and a mouse button; no actual native input is created.
    for (now, input) in [
        (8, Input::key(0xe3)),
        (10, Input::key(0x28)),
        (12, Input::Button(1)),
    ] {
        let effects = host.physical(1, PhysicalInput::Down(input), now);
        assert!(effects.fault.is_none());
        for frame in effects.input {
            if let Frame::Records { records, .. } = &frame {
                expected.extend(records.iter().map(|r| r.change.clone()));
            }
            assert!(
                client
                    .receive(frame, now + 1)
                    .iter()
                    .all(|f| !matches!(f, Frame::Fault { .. }))
            );
        }
    }
    let probe = client
        .tick(22)
        .into_iter()
        .find(|f| matches!(f, Frame::Probe { .. }))
        .unwrap();
    assert!(host.receive(probe, 24).fault.is_none());
    // The old 80 ms cutoff expired here, even with a healthy capture barrier
    // and eventual exact ordered delivery. New traffic cannot bypass the bound.
    assert!(host.poll_backend(180).fault.is_none());
    for snapshot in host.complete_capture_cycle(185).snapshots {
        for part in fragment(&snapshot, 1000).unwrap() {
            for response in client.receive(part, 200) {
                assert!(!matches!(response, Frame::Fault { .. }));
                assert!(host.receive(response, 202).fault.is_none());
            }
        }
    }
    assert_eq!(client.backend().held.len(), 3);
    for (now, input) in [
        (203, Input::Button(1)),
        (205, Input::key(0x28)),
        (207, Input::key(0xe3)),
    ] {
        let effects = host.physical(1, PhysicalInput::Up(input), now);
        assert!(effects.fault.is_none());
        for frame in effects.input {
            if let Frame::Records { records, .. } = &frame {
                expected.extend(records.iter().map(|r| r.change.clone()));
            }
            assert!(
                client
                    .receive(frame, now + 1)
                    .iter()
                    .all(|f| !matches!(f, Frame::Fault { .. }))
            );
        }
    }
    assert_eq!(host.phase(), HostPhase::Remote);
    assert!(client.backend().held.is_empty());
    assert_eq!(client.backend().changes, expected);
    assert_eq!(expected.len(), 6);
}

#[test]
fn repeated_client_edge_requests_cannot_switch_back_after_returning_local() {
    let (mut host, mut client) = remote();
    let closing = host.edge_switch(true, 10);
    assert_eq!(host.phase(), HostPhase::Closing);
    assert!(host.edge_switch(true, 11).control.is_empty());
    let mut replies = Vec::new();
    for snapshot in closing.snapshots {
        for part in fragment(&snapshot, 1000).unwrap() {
            replies.extend(client.receive(part, 12));
        }
    }
    for frame in closing.input.into_iter().chain(closing.control) {
        replies.extend(client.receive(frame, 13));
    }
    for reply in replies {
        host.receive(reply, 14);
    }
    assert_eq!(host.phase(), HostPhase::Local);
    assert!(host.edge_switch(true, 15).control.is_empty());
    assert_eq!(host.phase(), HostPhase::Local);
}

#[test]
fn close_overtakes_stream_but_local_input_waits_for_close_echo() {
    let (mut host, mut client) = remote();
    for frame in host
        .physical(1, PhysicalInput::Down(Input::key(4)), 8)
        .input
    {
        client.receive(frame, 8);
    }
    let mut closing = press_switch(&mut host, 10);
    let close = closing.control.remove(0);
    assert!(
        client
            .receive(close.clone(), 10)
            .iter()
            .all(|f| !matches!(f, Frame::Close { .. }))
    );
    assert_eq!(host.phase(), HostPhase::Closing);
    assert!(
        host.physical(1, PhysicalInput::Down(Input::key(5)), 11)
            .input
            .is_empty()
    );
    assert!(host.backend().held.is_empty());
    for mut snapshot in closing.snapshots {
        snapshot.recent.clear();
        for part in fragment(&snapshot, 1000).unwrap() {
            client.receive(part, 11);
        }
    }
    let mut output = Vec::new();
    for frame in closing.input {
        output.extend(client.receive(frame, 12));
    }
    assert!(client.backend().held.is_empty());
    let ack = output
        .iter()
        .find(|f| matches!(f, Frame::AppliedAck { .. }))
        .unwrap()
        .clone();
    host.receive(ack, 13);
    assert_eq!(host.phase(), HostPhase::Closing);
    let echo = output
        .into_iter()
        .find(|f| matches!(f, Frame::Close { .. }))
        .unwrap();
    host.receive(echo, 14);
    assert_eq!(host.phase(), HostPhase::Local);
    assert_eq!(host.backend().held.len(), 1);
    host.physical(1, PhysicalInput::Up(Input::key(5)), 15);
    assert!(host.backend().held.is_empty());
    assert!(client.receive(close.clone(), 16).contains(&close));
    // A was physically held at the switch and cannot migrate into Local.
    host.physical(1, PhysicalInput::Up(Input::key(4)), 17);
    assert!(host.backend().held.is_empty());
}

#[test]
fn silent_peer_returns_local_after_bounded_recovery_without_old_holds() {
    let (mut host, mut client) = remote();
    for frame in host
        .physical(1, PhysicalInput::Down(Input::key(4)), 8)
        .input
    {
        client.receive(frame, 8);
    }
    let expiry = 2 + yalis_core::LEASE_MS;
    let retired = expiry + 1 + yalis_core::LEASE_MS + yalis_core::CLEANUP_MS;
    client.tick(expiry);
    assert!(client.backend().held.is_empty());
    let fault = host.tick(expiry + 1);
    assert_eq!(fault.fault, Some(Fault::Disconnected));
    assert_eq!(host.phase(), HostPhase::Recovering);
    host.physical(1, PhysicalInput::Down(Input::key(5)), expiry + 8);
    let epoch = host.epoch().unwrap();
    host.receive(Frame::Fault { epoch, code: 15 }, expiry + 9);
    assert_eq!(host.pending_len(), 1);
    host.disconnected(expiry + 10); // Actual transport loss cancels automatic route recovery.
    host.tick(retired - 1);
    assert!(host.backend().held.is_empty());
    host.tick(retired);
    assert_eq!(host.phase(), HostPhase::Local);
    assert!(host.backend().held.contains_key(&Input::key(5)));
    host.physical(1, PhysicalInput::Up(Input::key(4)), retired + 1);
    assert!(!host.backend().held.contains_key(&Input::key(4)));
}

#[test]
fn bounded_transition_overflow_and_late_control_cannot_reopen_input() {
    let mut host = host();
    press_switch(&mut host, 1);
    let epoch = host.epoch().unwrap();
    for _ in 0..MAX_RECORDS {
        assert!(
            host.physical(1, PhysicalInput::Motion { x: 1, y: 0 }, 2)
                .fault
                .is_none()
        );
    }
    let failed = host.physical(1, PhysicalInput::Motion { x: 1, y: 0 }, 2);
    assert_eq!(failed.fault, Some(Fault::Overflow));
    assert_eq!(host.pending_len(), 0);
    assert_eq!(host.phase(), HostPhase::Recovering);
    host.receive(Frame::Ready(epoch), 3);
    host.receive(Frame::Commit(epoch), 4);
    assert_eq!(host.phase(), HostPhase::Recovering);
    let retired = 2 + yalis_core::LEASE_MS + yalis_core::CLEANUP_MS;
    host.tick(retired);
    assert_eq!(host.phase(), HostPhase::Local);
    assert!(host.backend().changes.is_empty());
    assert!(
        host.receive(Frame::Commit(epoch), retired + 1)
            .input
            .is_empty()
    );
}

#[test]
fn disconnect_reconnect_stays_local_and_rejected_switch_balances_prefix() {
    let mut host = HostWorker::new(Trace::default(), [Input::key(0xe0), Input::key(0x45)]).unwrap();
    host.physical(1, PhysicalInput::Down(Input::key(0xe0)), 1);
    assert_eq!(host.backend().held.len(), 1);
    let effects = host.physical(1, PhysicalInput::Down(Input::key(0x45)), 2);
    assert_eq!(effects.fault, Some(Fault::NotReady));
    assert!(host.backend().held.is_empty());
    host.physical(1, PhysicalInput::Up(Input::key(0xe0)), 3);
    host.physical(1, PhysicalInput::Up(Input::key(0x45)), 3);
    host.attach([1; 16]).unwrap();
    assert_eq!(host.phase(), HostPhase::Local);
    host.physical(1, PhysicalInput::Down(Input::key(4)), 4);
    host.disconnected(5);
    assert!(host.backend().held.contains_key(&Input::key(4)));
    host.attach([2; 16]).unwrap();
    assert_eq!(host.phase(), HostPhase::Local);
    assert_eq!(host.epoch(), None::<Epoch>);
    host.physical(1, PhysicalInput::Up(Input::key(4)), 6);
    assert!(host.backend().held.is_empty());
}

#[test]
fn mouse_only_hiccup_resumes_same_route_without_a_switch() {
    let (mut host, mut client) = remote();
    let epoch = host.epoch().unwrap();
    let now = yalis_core::LEASE_MS + 20;
    assert!(host.tick(now).fault.is_none());
    assert!(
        client
            .tick(now)
            .iter()
            .all(|f| !matches!(f, Frame::Fault { .. }))
    );
    for frame in host
        .physical(1, PhysicalInput::Motion { x: 12, y: 0 }, now + 1)
        .input
    {
        client.receive(frame, now + 1);
    }
    assert!(client.backend().changes.is_empty());
    let probe = client
        .tick(now + 21)
        .into_iter()
        .find(|f| matches!(f, Frame::Probe { .. }))
        .unwrap();
    host.receive(probe, now + 22);
    for snapshot in host.complete_capture_cycle(now + 22).snapshots {
        for part in fragment(&snapshot, 1000).unwrap() {
            client.receive(part, now + 23);
        }
    }
    assert_eq!(host.epoch(), Some(epoch));
    assert_eq!(client.active_epoch(), Some(epoch));
    assert_eq!(host.phase(), HostPhase::Remote);
    assert_eq!(
        client.backend().changes,
        vec![Change::Motion { x: 12, y: 0 }]
    );
}

#[test]
fn high_rate_motion_does_not_flood_full_state_snapshots() {
    let (mut host, _) = remote();
    let epoch = host.epoch().unwrap();
    let mut snapshots = 0;
    let mut records = 0;
    let mut probe = 1;
    for now in 8..508 {
        if now % 20 == 0 {
            probe += 1;
            host.receive(Frame::Probe { epoch, id: probe }, now);
        }
        let effects = host.physical(1, PhysicalInput::Motion { x: 1, y: 0 }, now);
        assert!(effects.fault.is_none());
        for frame in effects.input {
            let Frame::Records { records: batch, .. } = frame else {
                panic!("Expected history")
            };
            records += batch.len();
            host.receive(
                Frame::AppliedAck {
                    epoch,
                    history_seq: batch.last().unwrap().seq,
                },
                now,
            );
        }
        snapshots += host.complete_capture_cycle(now).snapshots.len();
    }
    assert_eq!(records, 500, "Motion history must remain lossless");
    assert!(
        snapshots <= 65,
        "500 ms of motion produced {snapshots} full snapshots"
    );
    assert_eq!(host.phase(), HostPhase::Remote);
}

#[test]
fn held_state_changes_still_publish_immediately_between_heartbeats() {
    let (mut host, _) = remote();
    assert!(host.complete_capture_cycle(8).snapshots.is_empty());
    host.physical(1, PhysicalInput::Down(Input::key(4)), 9);
    let down = host.complete_capture_cycle(9).snapshots;
    assert_eq!(down.len(), 1);
    assert!(down[0].held.contains_key(&Input::key(4)));
    host.physical(1, PhysicalInput::Up(Input::key(4)), 10);
    let up = host.complete_capture_cycle(10).snapshots;
    assert_eq!(up.len(), 1);
    assert!(up[0].held.is_empty());
}

#[test]
fn delayed_control_handshake_can_finish_while_freshness_stays_live() {
    let mut host = host();
    let mut client = ClientWorker::new([21; 16], Trace::default()).unwrap();
    let prepare = press_switch(&mut host, 1).control.remove(0);
    let mut outgoing = client.receive(prepare, 2);
    let mut ready = None;
    for now in (3..144).step_by(20) {
        for frame in outgoing.drain(..) {
            if matches!(frame, Frame::Probe { .. }) {
                assert!(host.receive(frame, now).fault.is_none());
            }
        }
        for snapshot in host.complete_capture_cycle(now).snapshots {
            for part in fragment(&snapshot, 1000).unwrap() {
                for reply in client.receive(part, now + 1) {
                    if matches!(reply, Frame::Ready(_)) {
                        ready = Some(reply);
                    }
                }
            }
        }
        outgoing = client.tick(now + 19);
        assert!(outgoing.iter().all(|f| !matches!(f, Frame::Fault { .. })));
        assert_eq!(host.phase(), HostPhase::Preparing);
        assert!(client.backend().changes.is_empty());
    }
    // Reliable control was delayed, while independent probe/state traffic lived.
    let effects = host.receive(ready.unwrap(), 164);
    assert!(effects.fault.is_none());
    let commit = effects
        .control
        .into_iter()
        .find(|f| matches!(f, Frame::Commit(_)))
        .unwrap();
    let ack = client
        .receive(commit, 165)
        .into_iter()
        .find(|f| matches!(f, Frame::Commit(_)))
        .unwrap();
    assert!(host.receive(ack, 166).fault.is_none());
    assert_eq!(host.phase(), HostPhase::Remote);
    assert!(!client.is_local());
    assert!(client.backend().changes.is_empty());
}

#[test]
fn stalled_opening_still_ends_at_its_separate_deadline() {
    let mut host = host();
    let prepare = press_switch(&mut host, 1).control.remove(0);
    let mut client = ClientWorker::new([21; 16], Trace::default()).unwrap();
    client.receive(prepare, 2);
    assert!(host.tick(yalis_core::SWITCH_OPEN_MS).fault.is_none());
    assert_eq!(
        host.tick(yalis_core::SWITCH_OPEN_MS + 1).fault,
        Some(Fault::NotReady)
    );
    assert!(
        client
            .tick(yalis_core::SWITCH_OPEN_MS + 1)
            .iter()
            .all(|f| !matches!(f, Frame::Fault { .. }))
    );
    assert!(
        client
            .tick(yalis_core::SWITCH_OPEN_MS + 2)
            .iter()
            .any(|f| matches!(f, Frame::Fault { code: 14, .. }))
    );
    assert!(client.backend().changes.is_empty());
}

#[test]
fn expired_hold_reopens_a_fresh_epoch_on_the_same_session_without_old_input() {
    let (mut host, mut client) = remote();
    let old = host.epoch().unwrap();
    let expired = 2 + yalis_core::LEASE_MS;
    let reopening = expired + yalis_core::LEASE_MS + yalis_core::CLEANUP_MS;
    for frame in host
        .physical(1, PhysicalInput::Down(Input::key(4)), 8)
        .input
    {
        client.receive(frame, 8);
    }
    let fault = client
        .tick(expired)
        .into_iter()
        .find(|f| matches!(f, Frame::Fault { code: 6, .. }))
        .unwrap();
    assert!(client.backend().held.is_empty());
    assert_eq!(
        host.receive(fault, expired).fault,
        Some(Fault::LeaseExpired)
    );
    // Recovery input must neither leak to Local nor migrate to the new epoch.
    host.physical(1, PhysicalInput::Down(Input::key(5)), expired + 8);
    host.physical(1, PhysicalInput::Motion { x: 12, y: 0 }, expired + 9);
    assert!(host.backend().changes.is_empty());
    let prepare = host
        .tick(reopening)
        .control
        .into_iter()
        .find(|f| matches!(f, Frame::Prepare(_)))
        .unwrap();
    let fresh = prepare.epoch();
    assert_eq!(fresh.session, old.session);
    assert_eq!(fresh.route, old.route + 1);
    let probe = client
        .receive(prepare, reopening + 1)
        .into_iter()
        .find(|f| matches!(f, Frame::Probe { .. }))
        .unwrap();
    host.receive(probe, reopening + 2);
    let mut ready = None;
    for snapshot in host.complete_capture_cycle(reopening + 2).snapshots {
        assert!(snapshot.held.is_empty());
        for part in fragment(&snapshot, 1000).unwrap() {
            ready = client
                .receive(part, reopening + 3)
                .into_iter()
                .find(|f| matches!(f, Frame::Ready(_)))
                .or(ready);
        }
    }
    let commit = host
        .receive(ready.unwrap(), reopening + 4)
        .control
        .remove(0);
    let echo = client
        .receive(commit, reopening + 5)
        .into_iter()
        .find(|f| matches!(f, Frame::Commit(_)))
        .unwrap();
    host.receive(echo, reopening + 6);
    assert_eq!(host.phase(), HostPhase::Remote);
    assert_eq!(client.active_epoch(), Some(fresh));
    assert!(
        host.receive(
            Frame::Fault {
                epoch: old,
                code: 6
            },
            reopening + 7
        )
        .fault
        .is_none()
    );
    for usage in [4, 5] {
        assert!(
            host.physical(1, PhysicalInput::Up(Input::key(usage)), reopening + 7)
                .input
                .is_empty()
        );
    }
    for frame in host
        .physical(1, PhysicalInput::Down(Input::key(4)), reopening + 8)
        .input
    {
        client.receive(frame, reopening + 8);
    }
    assert_eq!(client.backend().held.len(), 1);
    assert_eq!(client.backend().changes.len(), 3); // old down/up, fresh down
    assert!(host.backend().changes.is_empty());
}

#[test]
fn switch_during_automatic_recovery_cancels_remote_intent() {
    let (mut host, _) = remote();
    let epoch = host.epoch().unwrap();
    host.receive(Frame::Fault { epoch, code: 6 }, 50);
    assert_eq!(host.phase(), HostPhase::Recovering);
    assert!(press_switch(&mut host, 60).fault.is_none());
    let recovered = host.tick(50 + yalis_core::LEASE_MS + yalis_core::CLEANUP_MS);
    assert_eq!(host.phase(), HostPhase::Local);
    assert!(recovered.control.is_empty());
}

#[test]
fn route_recovery_never_softens_native_or_protocol_failures() {
    for fault in [
        Fault::Backend,
        Fault::CaptureLost,
        Fault::Malformed,
        Fault::Conflict,
        Fault::ClockRegressed,
        Fault::Overflow,
        Fault::SnapshotContradiction,
    ] {
        assert!(!recoverable_route_fault(fault));
    }
    let (mut host, _) = remote();
    host.capture_lost(50);
    assert!(!host.usable());
    assert!(host.tick(150).control.is_empty());
}

#[test]
fn clipboard_paste_uses_balanced_input_and_requires_idle_current_route() {
    let mut local = host();
    local.physical(1, PhysicalInput::Down(Input::key(4)), 1);
    let before = local.backend().changes.len();
    local.paste(false, 0, 2);
    assert_eq!(local.backend().changes.len(), before);
    local.physical(1, PhysicalInput::Up(Input::key(4)), 3);
    let before = local.backend().changes.len();
    local.paste(false, 0, 4);
    assert_eq!(local.backend().changes.len(), before + 4);
    assert!(local.backend().held.is_empty());
    let (mut host, mut client) = remote();
    let epoch = host.epoch().unwrap();
    assert!(host.paste(true, epoch.route + 1, 8).input.is_empty());
    let effects = host.paste(true, epoch.route, 9);
    assert_eq!(
        effects
            .input
            .iter()
            .map(|frame| match frame {
                Frame::Records { records, .. } => records.len(),
                _ => 0,
            })
            .sum::<usize>(),
        4
    );
    for frame in effects.input {
        client.receive(frame, 10);
    }
    assert_eq!(client.backend().changes.len(), 4);
    assert!(client.backend().held.is_empty());
    assert!(host.paste(false, 0, 11).input.is_empty());
}

#[test]
fn selector_balances_holds_and_passes_only_ready_pointer_motion_until_resume() {
    let mut h = HostWorker::new_coordinated(Trace::default(), [Input::key(0x45)]).unwrap();
    h.enable_selector().unwrap();
    h.physical(1, PhysicalInput::Down(Input::key(4)), 1);
    h.physical(1, PhysicalInput::Down(Input::key(0x45)), 2);
    assert!(h.capture_held());
    assert!(h.backend().held.is_empty());
    assert_eq!(h.switch_activation(), 1);
    // Input while classifying a hold must never be replayed into an app later.
    h.physical(1, PhysicalInput::Down(Input::key(5)), 20);
    h.physical(1, PhysicalInput::Up(Input::key(5)), 21);
    h.tick(302);
    assert_eq!(h.pending_len(), 0);
    assert_eq!(h.take_selector_actions(), vec![(1, SelectorAction::Open)]);
    h.physical(1, PhysicalInput::Up(Input::key(0x45)), 303);
    h.physical(1, PhysicalInput::Motion { x: 1, y: 2 }, 304);
    assert_eq!(h.backend().changes.len(), 2); // Only old A down/up.
    assert!(!h.selector_ready(0));
    assert!(h.selector_ready(1));
    h.physical(1, PhysicalInput::Motion { x: 3, y: 4 }, 305);
    h.physical(1, PhysicalInput::Down(Input::Button(1)), 306);
    h.physical(1, PhysicalInput::Up(Input::Button(1)), 307);
    h.physical(1, PhysicalInput::Down(Input::key(0x26)), 308);
    assert_eq!(
        h.take_selector_actions(),
        vec![(1, SelectorAction::PointerConfirm)]
    );
    assert_eq!(h.backend().changes.len(), 3);
    assert_eq!(h.backend().changes[2], Change::Motion { x: 3, y: 4 });
    h.coordinated_resume(309); // Also covers missing UI / same-device cancel.
    h.physical(1, PhysicalInput::Up(Input::key(0x26)), 310);
    h.physical(1, PhysicalInput::Up(Input::key(4)), 311);
    assert_eq!(h.backend().changes.len(), 3);
    h.physical(1, PhysicalInput::Down(Input::key(6)), 312);
    h.physical(1, PhysicalInput::Up(Input::key(6)), 313);
    assert_eq!(h.backend().changes.len(), 5);
    assert!(h.backend().held.is_empty());
}

#[test]
fn rapid_selector_taps_reserve_distinct_source_generations_before_release() {
    let mut h = HostWorker::new_coordinated(Trace::default(), [Input::key(0x45)]).unwrap();
    h.enable_selector().unwrap();
    h.physical(1, PhysicalInput::Down(Input::key(0x45)), 1);
    assert_eq!(h.switch_activation(), 1);
    assert!(h.take_selector_actions().is_empty());
    h.physical(1, PhysicalInput::Up(Input::key(0x45)), 2);
    h.physical(1, PhysicalInput::Down(Input::key(0x45)), 3);
    assert_eq!(h.switch_activation(), 2);
    h.physical(1, PhysicalInput::Up(Input::key(0x45)), 4);
    assert_eq!(
        h.take_selector_actions(),
        vec![
            (1, SelectorAction::TogglePrevious),
            (2, SelectorAction::TogglePrevious)
        ]
    );
    assert!(h.backend().changes.is_empty());
}

#[test]
fn coordinated_paste_cannot_be_buffered_into_a_modal_gate_or_future_destination() {
    let mut h = HostWorker::new_coordinated(Trace::default(), [Input::key(0x45)]).unwrap();
    h.enable_selector().unwrap();
    h.physical(1, PhysicalInput::Down(Input::key(0x45)), 1);
    h.physical(1, PhysicalInput::Up(Input::key(0x45)), 2);
    assert!(!h.can_paste(false, 0));
    assert!(h.paste(false, 0, 3).input.is_empty());
    assert_eq!(h.pending_len(), 0);
    assert!(h.backend().changes.is_empty());
    h.coordinated_resume(4);
    assert!(h.can_paste(false, 0));
    h.paste(false, 0, 5);
    assert_eq!(h.backend().changes.len(), 4);
    assert!(h.backend().held.is_empty());
}

#[test]
fn source_clipboard_shortcut_is_consumed_once_and_balances_modifiers() {
    let mut h = HostWorker::new_coordinated(Trace::default(), [Input::key(0x45)]).unwrap();
    h.enable_selector().unwrap();
    assert!(
        h.configure_paste_shortcut(Some(yalis_wire::interaction::PasteShortcut {
            key: 0x45,
            modifiers: 1
        }))
    );
    h.physical(1, PhysicalInput::Down(Input::key(0xe0)), 1);
    h.physical(1, PhysicalInput::Down(Input::key(0x45)), 2);
    h.physical(1, PhysicalInput::Down(Input::key(0x45)), 3);
    let intents = h.take_selector_intents();
    assert_eq!(intents.len(), 1);
    assert_eq!(intents[0].action, SelectorAction::Paste);
    assert_eq!(intents[0].activation, 0);
    assert!(intents[0].gesture > 0);
    h.physical(1, PhysicalInput::Up(Input::key(0x45)), 4);
    h.physical(1, PhysicalInput::Up(Input::key(0xe0)), 5);
    h.coordinated_resume(6);
    assert_eq!(h.backend().changes.len(), 2);
    assert!(h.backend().held.is_empty());
    h.physical(1, PhysicalInput::Down(Input::key(0x45)), 7);
    h.physical(1, PhysicalInput::Up(Input::key(0x45)), 8);
    assert_eq!(
        h.take_selector_actions(),
        vec![(1, SelectorAction::TogglePrevious)]
    );
}

#[test]
fn edge_toggle_is_nonmodal_once_per_press_and_preserves_game_input() {
    let mut h = HostWorker::new_coordinated(Trace::default(), [Input::key(0x45)]).unwrap();
    h.enable_selector().unwrap();
    assert!(
        h.configure_edge_shortcut(Some(yalis_wire::interaction::PasteShortcut {
            key: 0x44,
            modifiers: 1
        }))
    );
    h.physical(1, PhysicalInput::Down(Input::key(0x1a)), 1); // W stays held.
    h.physical(1, PhysicalInput::Down(Input::key(0xe0)), 2);
    for time in 3..6 {
        h.physical(1, PhysicalInput::Down(Input::key(0x44)), time);
    }
    let intents = h.take_selector_intents();
    assert_eq!(intents.len(), 1);
    assert_eq!(intents[0].action, SelectorAction::ToggleEdges);
    assert_eq!(intents[0].activation, 0);
    assert!(intents[0].gesture > 0);
    assert_eq!(h.switch_activation(), 0);
    assert!(!h.capture_held());
    assert!(h.backend().held.contains_key(&Input::key(0x1a)));
    assert!(!h.backend().held.contains_key(&Input::key(0x44)));
    h.physical(1, PhysicalInput::Motion { x: 20, y: 4 }, 6);
    assert_eq!(
        h.backend().changes.last(),
        Some(&Change::Motion { x: 20, y: 4 })
    );
    h.physical(1, PhysicalInput::Up(Input::key(0x44)), 7);
    h.physical(1, PhysicalInput::Down(Input::key(0x44)), 8);
    assert_eq!(h.take_selector_intents().len(), 1);
    h.physical(1, PhysicalInput::Up(Input::key(0x44)), 9);
    h.physical(1, PhysicalInput::Up(Input::key(0xe0)), 10);
    h.physical(1, PhysicalInput::Up(Input::key(0x1a)), 11);
    assert!(h.backend().held.is_empty());
    assert_eq!(h.phase(), HostPhase::Local);
    assert_eq!(h.pending_len(), 0);
}
#[test]
fn paste_during_a_busy_handoff_does_not_leave_a_buffered_modifier_held() {
    let mut h = HostWorker::new_coordinated(Trace::default(), [Input::key(0x45)]).unwrap();
    h.enable_selector().unwrap();
    h.configure_paste_shortcut(Some(yalis_wire::interaction::PasteShortcut {
        key: 0x45,
        modifiers: 1,
    }));
    h.coordinated_barrier(0, 0);
    for (i, event) in [
        PhysicalInput::Down(Input::key(0xe0)),
        PhysicalInput::Down(Input::key(0x45)),
        PhysicalInput::Up(Input::key(0x45)),
        PhysicalInput::Up(Input::key(0xe0)),
    ]
    .into_iter()
    .enumerate()
    {
        h.physical(1, event, i as u64 + 1);
    }
    assert!(h.take_selector_intents().is_empty());
    assert_eq!(h.pending_len(), 2);
    h.coordinated_resume(5);
    assert_eq!(h.backend().changes.len(), 2);
    assert!(h.backend().held.is_empty());
}

#[test]
fn selector_chord_releases_on_primary_and_confirms_with_modifier_still_held() {
    let mut h = HostWorker::new_coordinated(Trace::default(), [Input::key(0xe0), Input::key(0x45)])
        .unwrap();
    h.enable_selector().unwrap();
    h.physical(1, PhysicalInput::Down(Input::key(0xe0)), 1);
    h.physical(1, PhysicalInput::Down(Input::key(0x45)), 2);
    h.tick(302);
    assert_eq!(h.take_selector_actions(), vec![(1, SelectorAction::Open)]);
    h.physical(1, PhysicalInput::Up(Input::key(0x45)), 303);
    h.physical(1, PhysicalInput::Down(Input::key(0x45)), 304);
    h.physical(1, PhysicalInput::Down(Input::key(0x45)), 305);
    assert_eq!(
        h.take_selector_actions(),
        vec![(1, SelectorAction::Confirm)]
    );
    h.coordinated_resume(306);
    h.physical(1, PhysicalInput::Up(Input::key(0x45)), 307);
    h.physical(1, PhysicalInput::Down(Input::key(0x45)), 308);
    h.physical(1, PhysicalInput::Up(Input::key(0x45)), 309);
    assert_eq!(
        h.take_selector_actions(),
        vec![(2, SelectorAction::TogglePrevious)]
    );
    h.coordinated_resume(310);
    h.physical(1, PhysicalInput::Up(Input::key(0xe0)), 311);
    assert!(h.backend().held.is_empty());
    assert_eq!(h.backend().changes.len(), 2); // Balanced pre-menu Ctrl only.
}

#[test]
fn clipboard_picker_confirms_with_f12_while_ctrl_remains_held() {
    let mut h = HostWorker::new_coordinated(Trace::default(), [Input::key(0x45)]).unwrap();
    h.enable_selector().unwrap();
    h.configure_paste_shortcut(Some(yalis_wire::interaction::PasteShortcut {
        key: 0x45,
        modifiers: 1,
    }));
    h.physical(1, PhysicalInput::Down(Input::key(0xe0)), 1);
    h.physical(1, PhysicalInput::Down(Input::key(0x45)), 2);
    assert_eq!(h.take_selector_actions(), vec![(0, SelectorAction::Paste)]);
    h.physical(1, PhysicalInput::Up(Input::key(0x45)), 3);
    h.physical(1, PhysicalInput::Down(Input::key(0x45)), 4);
    assert_eq!(
        h.take_selector_actions(),
        vec![(0, SelectorAction::Confirm)]
    );
    h.physical(1, PhysicalInput::Down(Input::Button(1)), 5);
    assert!(h.take_selector_actions().is_empty());
}

#[test]
fn only_clipboard_picker_consumes_pointer_click_as_a_confirmation() {
    let mut h = HostWorker::new_coordinated(Trace::default(), [Input::key(0x45)]).unwrap();
    h.enable_selector().unwrap();
    h.coordinated_modal(1);
    h.physical(1, PhysicalInput::Down(Input::Button(1)), 2);
    h.physical(1, PhysicalInput::Down(Input::Button(1)), 3);
    assert_eq!(
        h.take_selector_actions(),
        vec![(0, SelectorAction::PointerConfirm)]
    );
    assert!(h.backend().changes.is_empty());
}

#[test]
fn fast_number_chord_never_leaks_or_toggles_again_on_release() {
    let mut h = HostWorker::new_coordinated(Trace::default(), [Input::key(0x45)]).unwrap();
    h.enable_selector().unwrap();
    h.physical(1, PhysicalInput::Down(Input::key(0x45)), 1);
    h.physical(1, PhysicalInput::Down(Input::key(0x1f)), 25);
    assert_eq!(
        h.take_selector_actions(),
        vec![(1, SelectorAction::FastChoose { index: 1 })]
    );
    h.physical(1, PhysicalInput::Down(Input::key(0x1f)), 30);
    h.coordinated_resume(31);
    h.physical(1, PhysicalInput::Up(Input::key(0x1f)), 32);
    h.physical(1, PhysicalInput::Up(Input::key(0x45)), 33);
    h.tick(500);
    assert!(h.take_selector_actions().is_empty());
    assert!(h.backend().changes.is_empty());
    assert!(!h.capture_held());
    h.physical(1, PhysicalInput::Down(Input::key(4)), 501);
    h.physical(1, PhysicalInput::Up(Input::key(4)), 502);
    assert_eq!(h.backend().changes.len(), 2);
}
