use std::collections::BTreeSet;
use yalis_core::*;

const EPOCH: Epoch = Epoch {
    session: [42; 16],
    route: 1,
};
const A: Input = Input::key(4);
const B: Input = Input::key(5);
const SHIFT: Input = Input::key(225);

#[derive(Default)]
struct MemoryBackend {
    held: Held,
    log: Vec<Change>,
    batches: Vec<usize>,
    fail: bool,
    fail_cleanup: bool,
}

impl Backend for MemoryBackend {
    type Error = ();
    fn apply(&mut self, operations: &[Change]) -> Result<(), ()> {
        self.batches.push(operations.len());
        for op in operations {
            match *op {
                Change::Down { input, press } => assert!(self.held.insert(input, press).is_none()),
                Change::Up { input, press } => assert_eq!(self.held.remove(&input), Some(press)),
                _ => {}
            }
            self.log.push(op.clone());
            if self.fail {
                return Err(());
            }
        }
        Ok(())
    }
    fn release_all(&mut self) -> Result<(), ()> {
        if self.fail_cleanup {
            return Err(());
        }
        for (input, press) in std::mem::take(&mut self.held) {
            self.log.push(Change::Up { input, press });
        }
        Ok(())
    }
}

fn rec(seq: u64, change: Change) -> Record {
    Record {
        seq,
        source_tick: seq,
        change,
    }
}
fn down(seq: u64, input: Input) -> Record {
    rec(seq, Change::Down { input, press: seq })
}
fn up(seq: u64, input: Input, press: u64) -> Record {
    rec(seq, Change::Up { input, press })
}
fn state(state_seq: u64, cut: u64, held: &[(Input, u64)], recent: Vec<Record>) -> Snapshot {
    Snapshot {
        epoch: EPOCH,
        state_seq,
        event_cut: cut,
        source_tick: cut,
        probe: 1,
        held: held.iter().copied().collect(),
        recent,
    }
}
fn ready() -> Receiver<MemoryBackend> {
    let mut r = Receiver::new(EPOCH, MemoryBackend::default());
    assert_eq!(r.commit(0), Err(Fault::NotReady));
    assert_eq!(r.probe(0).unwrap(), 1);
    r.snapshot(state(1, 0, &[], vec![]), 0).unwrap();
    r.commit(0).unwrap();
    r
}

#[test]
fn delayed_up_is_released_by_snapshot_once() {
    let mut r = ready();
    r.records(EPOCH, &[down(1, A)], 1).unwrap();
    r.snapshot(state(2, 2, &[], vec![]), 2).unwrap();
    assert!(r.injected_held().is_empty());
    assert_eq!(r.history_held().get(&A), Some(&1));
    assert_eq!(r.history_seq(), 1);
    r.records(EPOCH, &[up(2, A, 1), down(1, A)], 3).unwrap();
    assert_eq!(r.history_seq(), 2);
    assert_eq!(r.backend().log, vec![down(1, A).change, up(2, A, 1).change]);
}

#[test]
fn unseen_tap_waits_for_its_up_then_uses_one_batch() {
    let mut r = ready();
    r.snapshot(state(2, 2, &[], vec![]), 1).unwrap();
    r.records(EPOCH, &[down(1, A)], 2).unwrap();
    assert_eq!(r.catch_up_barrier(), Some(2));
    assert!(r.backend().log.is_empty());
    r.records(EPOCH, &[up(2, A, 1)], 3).unwrap();
    assert_eq!(r.backend().batches, [2]);
    assert_eq!(r.backend().log, [down(1, A).change, up(2, A, 1).change]);
}

#[test]
fn contiguous_history_batches_native_writes_without_skipping_changes() {
    let mut r = ready();
    let mut records = vec![down(1, SHIFT), down(2, A), up(3, A, 2), up(4, SHIFT, 1)];
    records.extend((5..=100).map(|seq| rec(seq, Change::Motion { x: 1, y: -1 })));
    r.records(EPOCH, &records, 1).unwrap();
    assert_eq!(r.history_seq(), 100);
    assert_eq!(r.backend().batches, [32, 32, 32, 4]);
    assert_eq!(
        r.backend().log,
        records.into_iter().map(|r| r.change).collect::<Vec<_>>()
    );
}

#[test]
fn native_batch_stops_before_an_incomplete_unseen_tap() {
    let mut r = ready();
    r.snapshot(state(2, 4, &[], vec![]), 1).unwrap();
    let first = rec(1, Change::Motion { x: 1, y: 0 });
    let middle = rec(3, Change::Motion { x: 2, y: 0 });
    r.records(EPOCH, &[first.clone(), down(2, A), middle.clone()], 2)
        .unwrap();
    assert_eq!(r.history_seq(), 1);
    assert_eq!(r.catch_up_barrier(), Some(4));
    assert_eq!(r.backend().log, [first.change]);
    r.records(EPOCH, &[up(4, A, 2)], 3).unwrap();
    assert_eq!(r.backend().batches, [1, 3]);
    assert_eq!(
        r.backend().log[1..],
        [down(2, A).change, middle.change, up(4, A, 2).change]
    );
}

#[test]
fn partial_native_batch_failure_never_acknowledges_uncommitted_history() {
    let mut r = Receiver::new(
        EPOCH,
        MemoryBackend {
            fail: true,
            ..Default::default()
        },
    );
    r.probe(0).unwrap();
    r.snapshot(state(1, 0, &[], vec![]), 0).unwrap();
    r.commit(0).unwrap();
    assert_eq!(
        r.records(EPOCH, &[down(1, SHIFT), down(2, A)], 1),
        Err(Fault::Backend)
    );
    assert_eq!(r.history_seq(), 0);
    assert!(r.backend().held.is_empty());
    assert_eq!(r.backend().batches, [2]);
}

#[test]
fn catch_up_barrier_is_fixed_when_new_snapshots_arrive() {
    let mut r = ready();
    r.snapshot(state(2, 2, &[], vec![]), 1).unwrap();
    r.records(EPOCH, &[down(1, A)], 2).unwrap();
    r.snapshot(state(3, 4, &[], vec![]), 3).unwrap();
    assert_eq!(r.catch_up_barrier(), Some(2));
    r.records(EPOCH, &[up(2, A, 1)], 4).unwrap();
    assert_eq!(r.history_seq(), 2);
    assert_eq!(r.backend().batches, [2]);
}

#[test]
fn snapshot_tail_is_applied_before_fast_release() {
    let mut r = ready();
    r.records(EPOCH, &[down(1, SHIFT)], 1).unwrap();
    let tail = vec![down(2, A), up(3, SHIFT, 1)];
    r.snapshot(state(2, 3, &[(A, 2)], tail.clone()), 2).unwrap();
    assert_eq!(
        r.backend().log,
        [
            down(1, SHIFT).change,
            tail[0].change.clone(),
            tail[1].change.clone()
        ]
    );
    assert_eq!(r.injected_held().get(&A), Some(&2));
}

#[test]
fn dependent_action_after_early_release_faults_instead_of_guessing() {
    for change in [
        down(2, A).change,
        Change::Motion { x: 3, y: 1 },
        Change::Wheel {
            horizontal: 0,
            vertical: 120,
        },
    ] {
        let mut r = ready();
        r.records(EPOCH, &[down(1, SHIFT)], 1).unwrap();
        // The missing action at 2 happened with Shift held. Snapshot omits Shift.
        let held = if matches!(change, Change::Down { .. }) {
            vec![(A, 2)]
        } else {
            vec![]
        };
        r.snapshot(state(2, 3, &held, vec![]), 2).unwrap();
        assert_eq!(
            r.records(EPOCH, &[rec(2, change)], 3),
            Err(Fault::HistoricalContext)
        );
        assert_eq!(
            r.backend().log,
            [down(1, SHIFT).change, up(3, SHIFT, 1).change]
        );
        assert!(r.backend().held.is_empty());
    }
}

#[test]
fn old_press_cannot_release_new_press() {
    let mut r = ready();
    r.records(EPOCH, &[down(1, A)], 1).unwrap();
    r.snapshot(state(2, 3, &[(A, 3)], vec![]), 2).unwrap();
    r.records(EPOCH, &[down(3, A), up(2, A, 1)], 3).unwrap();
    r.records(EPOCH, &[up(2, A, 1), down(1, A)], 4).unwrap();
    assert_eq!(r.injected_held().get(&A), Some(&3));
    assert_eq!(r.backend().log.len(), 3);
}

#[test]
fn identical_stream_and_datagram_records_are_idempotent() {
    let mut r = ready();
    let records = vec![
        down(1, A),
        rec(2, Change::Motion { x: -17, y: 21 }),
        rec(
            3,
            Change::Wheel {
                horizontal: 15,
                vertical: -120,
            },
        ),
        up(4, A, 1),
    ];
    r.records(EPOCH, &records, 1).unwrap();
    r.records(EPOCH, &records, 2).unwrap();
    r.snapshot(state(2, 4, &[], records.clone()), 3).unwrap();
    assert_eq!(
        r.backend().log,
        records.into_iter().map(|r| r.change).collect::<Vec<_>>()
    );
}

#[test]
fn contradictory_record_and_state_fault_and_release() {
    let mut r = ready();
    r.records(EPOCH, &[down(1, A)], 1).unwrap();
    assert_eq!(r.records(EPOCH, &[down(1, B)], 2), Err(Fault::Conflict));
    assert!(r.backend().held.is_empty());
    let mut r = ready();
    r.records(EPOCH, &[down(1, A)], 1).unwrap();
    assert_eq!(
        r.snapshot(state(2, 1, &[], vec![]), 2),
        Err(Fault::SnapshotContradiction)
    );
    assert!(r.backend().held.is_empty());
}

#[test]
fn snapshot_never_authorizes_new_down_or_advances_history() {
    let mut r = ready();
    r.snapshot(state(2, 1, &[(A, 1)], vec![]), 1).unwrap();
    assert_eq!(r.history_seq(), 0);
    assert!(r.backend().log.is_empty());
    r.records(EPOCH, &[down(1, A)], 2).unwrap();
    assert_eq!(r.backend().log, [down(1, A).change]);
}

#[test]
fn lease_uses_probe_send_time_not_reply_arrival_or_new_sequence() {
    let mut r = ready();
    r.records(EPOCH, &[down(1, A)], 1).unwrap();
    r.snapshot(state(2, 1, &[(A, 1)], vec![]), LEASE_MS - 20)
        .unwrap();
    assert_eq!(r.lease_deadline(), Some(LEASE_MS));
    r.snapshot(state(3, 1, &[(A, 1)], vec![]), LEASE_MS - 1)
        .unwrap();
    assert_eq!(r.tick(LEASE_MS), Err(Fault::LeaseExpired));
    assert!(r.backend().held.is_empty());
    assert_eq!(
        r.records(EPOCH, &[down(2, B)], LEASE_MS + 1),
        Ok(Effect::Ignored)
    );
}

#[test]
fn fresh_probe_can_renew_but_old_snapshot_cannot_roll_back() {
    let mut r = ready();
    let probe = r.probe(20).unwrap();
    let mut fresh = state(3, 0, &[], vec![]);
    fresh.probe = probe;
    r.snapshot(fresh, 21).unwrap();
    assert_eq!(r.lease_deadline(), Some(20 + LEASE_MS));
    assert_eq!(
        r.snapshot(state(2, 0, &[], vec![]), 22),
        Ok(Effect::Ignored)
    );
    assert_eq!(r.lease_deadline(), Some(20 + LEASE_MS));
    assert_eq!(r.tick(20 + LEASE_MS), Ok(())); // Grace, not renewed authority.
    assert_eq!(r.lease_deadline(), Some(20 + LEASE_MS));
    assert_eq!(r.tick(20 + IDLE_ROUTE_MS), Err(Fault::LeaseExpired));
}

#[test]
fn gap_faults_even_when_freshness_remains_healthy() {
    let mut r = ready();
    r.snapshot(state(2, 2, &[], vec![]), 1).unwrap();
    for now in (20..=GAP_MS).step_by(20) {
        let probe = r.probe(now).unwrap();
        let mut snapshot = state(now, 2, &[], vec![]);
        snapshot.probe = probe;
        r.snapshot(snapshot, now).unwrap();
    }
    assert_eq!(r.tick(1 + GAP_MS), Err(Fault::GapExpired));
}

#[test]
fn a_new_gap_does_not_inherit_a_repaired_gaps_deadline() {
    let mut r = ready();
    r.snapshot(state(2, 2, &[], vec![]), 1).unwrap();
    r.records(EPOCH, &[down(1, A)], 2).unwrap();
    for now in [20, 40, 60, 80, 100] {
        let probe = r.probe(now).unwrap();
        let mut snapshot = state(now, if now == 100 { 4 } else { 2 }, &[], vec![]);
        snapshot.probe = probe;
        r.snapshot(snapshot, now).unwrap();
    }
    r.records(EPOCH, &[up(2, A, 1)], 110).unwrap();
    assert_eq!(r.history_seq(), 2);
    let probe = r.probe(120).unwrap();
    let mut snapshot = state(120, 4, &[], vec![]);
    snapshot.probe = probe;
    r.snapshot(snapshot, 120).unwrap();
    for now in (140..=GAP_MS).step_by(20) {
        let probe = r.probe(now).unwrap();
        let mut snapshot = state(now, 4, &[], vec![]);
        snapshot.probe = probe;
        r.snapshot(snapshot, now).unwrap();
    }
    // Cross the first gap's deadline; gap 3/4 was only first known at 100.
    r.tick(1 + GAP_MS).unwrap();
    r.records(EPOCH, &[down(3, A), up(4, A, 3)], GAP_MS + 50)
        .unwrap();
    assert_eq!(r.history_seq(), 4);
    assert_eq!(r.backend().log.len(), 4);
}

#[test]
fn newer_heartbeats_cannot_erase_first_evidence_of_an_older_gap() {
    let mut r = ready();
    r.snapshot(state(2, 4, &[], vec![]), 1).unwrap();
    r.records(EPOCH, &[down(1, A)], 2).unwrap();
    for now in (20..=GAP_MS).step_by(20) {
        let probe = r.probe(now).unwrap();
        let mut snapshot = state(now, 4, &[], vec![]);
        snapshot.probe = probe;
        r.snapshot(snapshot, now).unwrap();
    }
    r.records(EPOCH, &[up(2, A, 1)], GAP_MS).unwrap();
    // Missing 3 was already covered by the cut=4 snapshot at t=1.
    assert_eq!(r.tick(1 + GAP_MS), Err(Fault::GapExpired));
}

#[test]
fn old_identity_and_terminal_traffic_are_ignored() {
    let mut r = ready();
    let old = Epoch { route: 2, ..EPOCH };
    assert_eq!(r.records(old, &[down(1, A)], 1), Ok(Effect::Ignored));
    r.abort(Fault::Disconnected);
    assert_eq!(r.records(EPOCH, &[down(1, A)], 2), Ok(Effect::Ignored));
    assert_eq!(r.commit(2), Err(Fault::Disconnected));
}

#[test]
fn route_close_waits_for_final_history_and_cannot_rearm() {
    let mut r = ready();
    r.close(EPOCH, 2, 1).unwrap();
    assert!(!r.is_terminal());
    r.records(EPOCH, &[down(1, A), up(2, A, 1)], 2).unwrap();
    assert!(r.is_terminal());
    assert_eq!(r.fault(), None);
    assert_eq!(r.backend().log.len(), 2);
    assert_eq!(r.commit(3), Err(Fault::NotReady));
    assert_eq!(r.records(EPOCH, &[down(3, A)], 3), Ok(Effect::Ignored));
}

#[test]
fn malformed_lifetimes_and_queue_overflow_fail_boundedly() {
    let mut r = ready();
    assert_eq!(r.records(EPOCH, &[up(2, A, 2)], 1), Err(Fault::Malformed));
    let mut r = ready();
    let records: Vec<_> = (2..MAX_RECORDS as u64 + 3)
        .map(|seq| rec(seq, Change::Motion { x: 1, y: 0 }))
        .collect();
    assert_eq!(r.records(EPOCH, &records, 1), Err(Fault::Overflow));
    assert_eq!(r.pending_len(), 0);
}

#[test]
fn incremental_out_of_order_queue_overflow_releases_an_existing_hold() {
    let mut r = ready();
    r.records(EPOCH, &[down(1, A)], 1).unwrap();
    for seq in 3..MAX_RECORDS as u64 + 3 {
        r.records(EPOCH, &[rec(seq, Change::Motion { x: 1, y: 0 })], 2)
            .unwrap();
    }
    assert_eq!(r.pending_len(), MAX_RECORDS);
    assert_eq!(
        r.records(
            EPOCH,
            &[rec(MAX_RECORDS as u64 + 3, Change::Motion { x: 1, y: 0 })],
            3
        ),
        Err(Fault::Overflow)
    );
    assert!(r.backend().held.is_empty());
    assert_eq!(r.pending_len(), 0);
}

#[test]
fn snapshot_cut_cannot_move_backwards_as_state_sequence_advances() {
    let mut r = ready();
    r.snapshot(state(3, 2, &[], vec![]), 1).unwrap();
    assert_eq!(
        r.snapshot(state(4, 1, &[(A, 1)], vec![]), 2),
        Err(Fault::SnapshotContradiction)
    );
}

#[test]
fn unissued_probe_and_invalid_lifetime_never_authorize_state() {
    let mut r = ready();
    r.records(EPOCH, &[down(1, A)], 1).unwrap();
    let mut snapshot = state(2, 2, &[], vec![]);
    snapshot.probe = 900;
    assert_eq!(r.snapshot(snapshot, 2), Ok(Effect::Ignored));
    assert_eq!(r.injected_held().get(&A), Some(&1));
    let invalid = state(2, 2, &[(A, 3)], vec![]);
    assert_eq!(r.snapshot(invalid, 3), Err(Fault::Malformed));
    assert!(r.backend().held.is_empty());
}

#[test]
fn partial_backend_failure_cleans_owned_state_and_reports_failure() {
    let mut r = Receiver::new(
        EPOCH,
        MemoryBackend {
            fail: true,
            ..Default::default()
        },
    );
    r.probe(0).unwrap();
    r.snapshot(state(1, 0, &[], vec![]), 0).unwrap();
    r.commit(0).unwrap();
    assert_eq!(r.records(EPOCH, &[down(1, A)], 1), Err(Fault::Backend));
    assert!(r.backend().held.is_empty());
    assert!(!r.cleanup_failed());
}

#[test]
fn cleanup_failure_is_not_reported_as_success() {
    let mut r = Receiver::new(
        EPOCH,
        MemoryBackend {
            fail_cleanup: true,
            ..Default::default()
        },
    );
    r.abort(Fault::Disconnected);
    assert!(r.cleanup_failed());
}

#[test]
fn clock_regression_or_suspend_invalidates_epoch() {
    let mut r = ready();
    r.tick(10).unwrap();
    assert_eq!(r.tick(9), Err(Fault::ClockRegressed));
    let mut r = ready();
    r.records(EPOCH, &[down(1, A)], 1).unwrap();
    r.abort(Fault::Suspended);
    assert!(r.backend().held.is_empty());
}

#[test]
fn source_repeat_is_filtered_and_close_appends_terminal_ups() {
    let mut s = Sender::new(EPOCH);
    assert_eq!(s.down(A, 1).unwrap(), Some(down(1, A)));
    assert!(s.down(A, 2).unwrap().is_none());
    let (last, snapshot) = s.close(1, 3).unwrap();
    assert_eq!(last, 2);
    assert!(snapshot.held.is_empty());
    assert_eq!(snapshot.recent.len(), 2);
    assert!(s.snapshot(1, 4).is_err());
}

#[test]
fn capture_overflow_cannot_be_repaired_by_a_cached_state_snapshot() {
    let mut s = Sender::new(EPOCH);
    s.down(A, 1).unwrap();
    s.capture_lost();
    assert_eq!(s.snapshot(1, 2), Err(Fault::CaptureLost));
}

#[test]
fn journal_is_bounded_and_reclaimed_only_by_application_ack() {
    let mut s = Sender::new(EPOCH);
    for tick in 0..MAX_RECORDS as u64 {
        s.motion(1, 0, tick).unwrap();
    }
    assert_eq!(s.motion(1, 0, MAX_RECORDS as u64), Err(Fault::Overflow));
    let mut s = Sender::new(EPOCH);
    s.down(A, 1).unwrap();
    s.acknowledge(EPOCH, 1).unwrap();
    assert!(s.journal().is_empty());
    assert_eq!(s.held().get(&A), Some(&1));
    assert_eq!(s.acknowledge(EPOCH, 2), Err(Fault::InvalidHistory));
}

#[test]
fn generated_channel_interleavings_never_duplicate_or_resurrect_lifetimes() {
    // Reproducible seeds; snapshots/stream/recent records can arrive in any order.
    // This trace contains separate taps; all schedules must preserve all taps.
    for seed in 1..=100_u64 {
        let mut source = Sender::new(EPOCH);
        source.snapshot(1, 0).unwrap(); // Initial empty state consumed sequence 1.
        let mut snapshots = Vec::new();
        for tick in 1..=80 {
            if tick % 2 == 1 {
                source.down(A, tick).unwrap();
            } else {
                source.up(A, tick).unwrap();
            }
            snapshots.push(source.snapshot(1, tick).unwrap());
        }
        let records: Vec<_> = source.journal().iter().cloned().collect();
        let mut messages: Vec<_> = records
            .iter()
            .cloned()
            .map(Ok)
            .chain(snapshots.into_iter().map(Err))
            .collect();
        let mut random = seed;
        for i in (1..messages.len()).rev() {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            messages.swap(i, random as usize % (i + 1));
        }
        let mut r = ready();
        for message in messages {
            let result = match message {
                Ok(record) => r.records(EPOCH, &[record.clone(), record], 1),
                Err(snapshot) => r.snapshot(snapshot, 1),
            };
            assert!(result.is_ok(), "seed {seed}: {result:?}");
            assert_eq!(r.backend().held, *r.injected_held());
            assert!(r.pending_len() <= MAX_RECORDS);
            if r.is_terminal() {
                assert!(r.backend().held.is_empty());
            }
        }
        if !r.is_terminal() {
            r.records(EPOCH, &records, 2).unwrap();
            assert_eq!(r.history_seq(), 80, "seed {seed}");
            assert_eq!(r.backend().log.len(), 80, "seed {seed}");
        }
        let mut downs = BTreeSet::new();
        let mut ups = BTreeSet::new();
        for op in &r.backend().log {
            match op {
                Change::Down { input, press } => {
                    assert!(downs.insert((*input, *press)), "seed {seed}")
                }
                Change::Up { input, press } => {
                    assert!(downs.contains(&(*input, *press)), "seed {seed}");
                    assert!(ups.insert((*input, *press)), "seed {seed}");
                }
                _ => {}
            }
        }
    }
}

#[test]
fn empty_route_survives_hiccup_but_buffers_input_until_fresh_echo() {
    let mut r = ready();
    let now = LEASE_MS + 20;
    r.tick(now).unwrap();
    assert!(!r.is_terminal());
    let tap = [down(1, A), up(2, A, 1)];
    r.records(EPOCH, &tap, now + 1).unwrap();
    assert!(r.backend().log.is_empty());
    assert_eq!(r.history_seq(), 0);
    // An old echo cannot turn grace into input authority.
    assert_eq!(
        r.snapshot(state(2, 2, &[], tap.to_vec()), now + 2).unwrap(),
        Effect::Ignored
    );
    assert!(r.backend().log.is_empty());
    let probe = r.probe(now + 3).unwrap();
    let mut fresh = state(3, 2, &[], tap.to_vec());
    fresh.probe = probe;
    r.snapshot(fresh, now + 10).unwrap();
    r.records(EPOCH, &tap, now + 11).unwrap();
    assert_eq!(
        r.backend().log,
        vec![tap[0].change.clone(), tap[1].change.clone()]
    );
    assert_eq!(r.history_seq(), 2);
    assert!(!r.is_terminal());
    // A new hold still expires from challenge issue, not reply arrival.
    r.records(EPOCH, &[down(3, B)], now + 12).unwrap();
    assert_eq!(r.tick(now + 3 + LEASE_MS), Err(Fault::LeaseExpired));
    assert!(r.backend().held.is_empty());
}

#[test]
fn empty_route_grace_is_bounded_without_replies() {
    let mut r = ready();
    r.tick(IDLE_ROUTE_MS - 1).unwrap();
    assert_eq!(r.tick(IDLE_ROUTE_MS), Err(Fault::LeaseExpired));
}
