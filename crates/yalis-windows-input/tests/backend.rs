use std::{
    cell::{Cell, RefCell},
    io,
    rc::Rc,
};
use yalis_core::{Backend, Change, Epoch, Held, Input, Record, Snapshot};
use yalis_runtime::ClientWorker;
use yalis_windows_input::*;
use yalis_wire::{Frame, fragment};

#[derive(Clone, Default)]
struct ManualClock(Rc<Cell<u64>>);
impl Clock for ManualClock {
    fn now_us(&self) -> u64 {
        self.0.get()
    }
}
impl ManualClock {
    fn set(&self, ms: u64) {
        self.0.set(ms * 1000);
    }
}

#[derive(Default)]
struct Trace {
    events: Vec<NativeEvent>,
    fail_after: Option<usize>,
}
#[derive(Clone, Default)]
struct Sink(Rc<RefCell<Trace>>);
impl NativeSink for Sink {
    fn emit(&mut self, events: &[NativeEvent]) -> io::Result<()> {
        let mut trace = self.0.borrow_mut();
        if let Some(count) = trace.fail_after.take() {
            trace.events.extend(events.iter().take(count));
            return Err(io::Error::other("Injected partial insertion"));
        }
        trace.events.extend(events);
        Ok(())
    }
}

fn down(usage: u16, press: u64) -> Change {
    Change::Down {
        input: Input::key(usage),
        press,
    }
}
fn up(usage: u16, press: u64) -> Change {
    Change::Up {
        input: Input::key(usage),
        press,
    }
}
fn key(usage: u16, down: bool) -> NativeEvent {
    NativeEvent::Key {
        code: hid_to_windows(Input::key(usage)).unwrap(),
        down,
    }
}
fn setup(delay: u32, rate: u16) -> (WindowsBackend<Sink, ManualClock>, ManualClock, Sink) {
    let clock = ManualClock::default();
    let sink = Sink::default();
    (
        WindowsBackend::new(
            sink.clone(),
            clock.clone(),
            RepeatTiming::custom(delay, rate).unwrap(),
        ),
        clock,
        sink,
    )
}

#[test]
fn ordinary_scheduler_delays_are_not_the_cleanup_deadline() {
    struct DelayedSink {
        trace: Sink,
        clock: ManualClock,
        delay_ms: u64,
    }
    impl NativeSink for DelayedSink {
        fn emit(&mut self, events: &[NativeEvent]) -> io::Result<()> {
            self.trace.emit(events)?;
            self.clock.set(self.clock.now_us() / 1000 + self.delay_ms);
            Ok(())
        }
    }
    for (delay_ms, accepted) in [
        (27, true),
        (251, true),
        (NATIVE_IO_BUDGET_MS - 1, true),
        (NATIVE_IO_BUDGET_MS, false),
    ] {
        let clock = ManualClock::default();
        let trace = Sink::default();
        let mut backend = WindowsBackend::new(
            DelayedSink {
                trace: trace.clone(),
                clock: clock.clone(),
                delay_ms,
            },
            clock,
            RepeatTiming::custom(200, 25).unwrap(),
        );
        assert_eq!(backend.apply(&[down(4, 1)]).is_ok(), accepted);
        if accepted {
            backend.apply(&[up(4, 1)]).unwrap();
        }
        assert_eq!(
            trace.0.borrow().events,
            vec![key(4, true), key(4, false)],
            "A slow call must never retry a down or lose its owned release"
        );
    }
}

#[test]
fn physical_mapping_preserves_extended_keys_modifier_sides_and_pause() {
    assert_eq!(
        hid_to_windows(Input::key(0xe0)),
        Some(KeyCode::Scan {
            code: 0x1d,
            extended: false
        })
    );
    assert_eq!(
        hid_to_windows(Input::key(0xe4)),
        Some(KeyCode::Scan {
            code: 0x1d,
            extended: true
        })
    );
    assert_ne!(
        hid_to_windows(Input::key(0x28)),
        hid_to_windows(Input::key(0x58))
    );
    assert_eq!(
        hid_to_windows(Input::key(0x48)),
        Some(KeyCode::Virtual(0x13))
    );
    assert_eq!(
        hid_to_windows(Input::key(0x64)),
        Some(KeyCode::Scan {
            code: 0x56,
            extended: false
        })
    );
    for usage in [
        0xe0, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0x39, 0x46, 0x47, 0x48, 0x53, 0x65,
    ] {
        assert!(hid_to_windows(Input::key(usage)).is_some());
        assert!(!is_repeatable(Input::key(usage)));
    }
    assert!(
        hid_to_windows(Input::Key {
            page: 0xff00,
            usage: 1
        })
        .is_none()
    );
}

#[test]
fn windows_settings_and_custom_ranges_produce_destination_timing() {
    assert_eq!(RepeatTiming::windows(0, 0).unwrap().delay_us(), 250_000);
    assert_eq!(RepeatTiming::windows(0, 0).unwrap().interval_us(), 400_000);
    assert_eq!(RepeatTiming::windows(3, 31).unwrap().delay_us(), 1_000_000);
    assert_eq!(RepeatTiming::windows(3, 31).unwrap().interval_us(), 33_333);
    assert!(RepeatTiming::windows(4, 0).is_err());
    assert!(RepeatTiming::windows(0, 32).is_err());
    for (delay, rate) in [(0, 30), (5001, 30), (250, 0), (250, 1001)] {
        assert!(RepeatTiming::custom(delay, rate).is_err());
    }
}

#[test]
fn late_wakes_skip_missed_repeats_and_setting_changes_affect_next_press() {
    let (mut backend, clock, sink) = setup(200, 25);
    backend.apply(&[down(4, 1)]).unwrap();
    backend.set_timing(RepeatTiming::custom(500, 10).unwrap());
    clock.set(199);
    backend.poll().unwrap();
    assert_eq!(sink.0.borrow().events.len(), 1);
    clock.set(200);
    backend.poll().unwrap();
    assert_eq!(sink.0.borrow().events.len(), 2);
    clock.set(1000);
    backend.poll().unwrap();
    backend.poll().unwrap();
    assert_eq!(sink.0.borrow().events.len(), 3); // one repeat, no 20-tick burst
    backend.apply(&[up(4, 1), down(4, 3)]).unwrap();
    clock.set(1499);
    backend.poll().unwrap();
    assert_eq!(sink.0.borrow().events.len(), 5);
    clock.set(1500);
    backend.poll().unwrap();
    assert_eq!(sink.0.borrow().events.len(), 6);
    backend.release_all().unwrap();
    clock.set(1600);
    backend.poll().unwrap();
    assert_eq!(sink.0.borrow().events.last(), Some(&key(4, false)));
}

#[test]
fn modifiers_do_not_restart_repeat_and_releasing_other_keys_keeps_it() {
    let (mut backend, clock, sink) = setup(100, 25);
    backend.apply(&[down(4, 1)]).unwrap();
    clock.set(50);
    backend.apply(&[down(0xe1, 2)]).unwrap();
    clock.set(100);
    backend.poll().unwrap();
    assert_eq!(sink.0.borrow().events.last(), Some(&key(4, true)));
    backend.apply(&[down(5, 3)]).unwrap();
    clock.set(150);
    backend.apply(&[up(4, 1)]).unwrap();
    clock.set(200);
    backend.poll().unwrap();
    assert_eq!(sink.0.borrow().events.last(), Some(&key(5, true)));
    backend.apply(&[up(5, 3)]).unwrap();
    let before = sink.0.borrow().events.len();
    clock.set(500);
    backend.poll().unwrap();
    assert_eq!(sink.0.borrow().events.len(), before);
}

#[test]
fn native_aliases_short_taps_and_mouse_order_are_preserved() {
    let (mut backend, _, sink) = setup(200, 30);
    backend
        .apply(&[down(0x31, 1), down(0x32, 2), up(0x31, 1)])
        .unwrap();
    assert_eq!(sink.0.borrow().events.as_slice(), &[key(0x31, true)]);
    backend
        .apply(&[
            up(0x32, 2),
            down(4, 4),
            up(4, 4),
            Change::Motion { x: 12, y: -9 },
            Change::Down {
                input: Input::Button(1),
                press: 7,
            },
            Change::Wheel {
                horizontal: -15,
                vertical: 30,
            },
            Change::Up {
                input: Input::Button(1),
                press: 7,
            },
        ])
        .unwrap();
    assert_eq!(
        &sink.0.borrow().events[1..],
        &[
            key(0x32, false),
            key(4, true),
            key(4, false),
            NativeEvent::Motion { x: 12, y: -9 },
            NativeEvent::Button {
                button: 1,
                down: true
            },
            NativeEvent::Wheel {
                horizontal: -15,
                vertical: 30
            },
            NativeEvent::Button {
                button: 1,
                down: false
            }
        ]
    );
    assert!(backend.held().is_empty());
}

#[test]
fn invalid_batches_have_no_effect_and_partial_writes_cleanup_without_retry() {
    let (mut backend, clock, sink) = setup(200, 30);
    assert!(backend.apply(&[down(4, 1), up(4, 9)]).is_err());
    assert!(sink.0.borrow().events.is_empty());
    sink.0.borrow_mut().fail_after = Some(1);
    assert!(backend.apply(&[down(4, 1), up(4, 1), down(5, 3)]).is_err());
    assert_eq!(
        sink.0.borrow().events.as_slice(),
        &[key(4, true), key(4, false), key(5, false)]
    );
    assert!(backend.is_failed());
    assert_eq!(backend.failure_reason(), Some("Injected partial insertion"));
    assert!(backend.held().is_empty());
    clock.set(1000);
    assert!(backend.poll().is_err());
    assert!(backend.apply(&[down(6, 4)]).is_err());
    assert_eq!(backend.failure_reason(), Some("Injected partial insertion"));
}

#[test]
fn secure_attention_is_a_distinct_broker_operation_and_never_typematic() {
    let (mut backend, clock, sink) = setup(100, 25);
    backend
        .apply(&[down(0xe0, 1), down(0xe2, 2), down(0x4c, 3)])
        .unwrap();
    clock.set(500);
    backend.poll().unwrap();
    backend.apply(&[up(0x4c, 3)]).unwrap();
    assert_eq!(
        sink.0.borrow().events.as_slice(),
        &[
            key(0xe0, true),
            key(0xe2, true),
            NativeEvent::SecureAttention
        ]
    );
    backend.release_all().unwrap();
}

fn epoch() -> Epoch {
    Epoch {
        session: [9; 16],
        route: 1,
    }
}
fn prepared(
    delay: u32,
) -> (
    ClientWorker<WindowsBackend<Sink, ManualClock>>,
    ManualClock,
    Sink,
) {
    let (backend, clock, sink) = setup(delay, 100);
    let mut actor = ClientWorker::new(epoch().session, backend).unwrap();
    let probe = actor
        .receive(Frame::Prepare(epoch()), 0)
        .iter()
        .find_map(|f| {
            if let Frame::Probe { id, .. } = f {
                Some(*id)
            } else {
                None
            }
        })
        .unwrap();
    let snapshot = Snapshot {
        epoch: epoch(),
        state_seq: 1,
        event_cut: 0,
        source_tick: 0,
        probe,
        held: Held::new(),
        recent: vec![],
    };
    for part in fragment(&snapshot, 1000).unwrap() {
        actor.receive(part, 0);
    }
    actor.receive(Frame::Commit(epoch()), 0);
    assert!(!actor.is_local());
    clock.set(1);
    actor.receive(
        Frame::Records {
            epoch: epoch(),
            records: vec![Record {
                seq: 1,
                source_tick: 1,
                change: down(4, 1),
            }],
        },
        1,
    );
    (actor, clock, sink)
}

#[test]
fn runtime_dedup_does_not_reset_repeat_and_drained_release_wins() {
    let (mut actor, clock, sink) = prepared(10);
    clock.set(10);
    actor.receive(
        Frame::Records {
            epoch: epoch(),
            records: vec![Record {
                seq: 1,
                source_tick: 1,
                change: down(4, 1),
            }],
        },
        10,
    );
    clock.set(11);
    actor.poll_backend(11);
    assert_eq!(
        sink.0.borrow().events.as_slice(),
        &[key(4, true), key(4, true)]
    );
    clock.set(21);
    actor.receive(
        Frame::Records {
            epoch: epoch(),
            records: vec![Record {
                seq: 2,
                source_tick: 21,
                change: up(4, 1),
            }],
        },
        21,
    );
    actor.poll_backend(21);
    assert_eq!(
        sink.0.borrow().events.as_slice(),
        &[key(4, true), key(4, true), key(4, false)]
    );
}

#[test]
fn runtime_lease_expiry_precedes_simultaneous_repeat_deadline() {
    let (mut actor, clock, sink) = prepared((yalis_core::LEASE_MS - 1).try_into().unwrap());
    clock.set(yalis_core::LEASE_MS);
    let output = actor.poll_backend(yalis_core::LEASE_MS);
    assert!(output.iter().any(|f| matches!(f, Frame::Fault { .. })));
    assert_eq!(
        sink.0.borrow().events.as_slice(),
        &[key(4, true), key(4, false)]
    );
    assert!(actor.backend().held().is_empty());
}

#[test]
fn fresh_snapshot_early_release_cancels_repeat_before_delayed_terminal_up() {
    let (mut actor, clock, sink) = prepared(10);
    clock.set(11);
    let probe = actor
        .tick(20)
        .iter()
        .find_map(|f| {
            if let Frame::Probe { id, .. } = f {
                Some(*id)
            } else {
                None
            }
        })
        .unwrap();
    clock.set(21);
    let snapshot = Snapshot {
        epoch: epoch(),
        state_seq: 2,
        event_cut: 2,
        source_tick: 21,
        probe,
        held: Held::new(),
        recent: vec![],
    };
    for part in fragment(&snapshot, 1000).unwrap() {
        actor.receive(part, 21);
    }
    actor.poll_backend(21);
    assert_eq!(
        sink.0.borrow().events.as_slice(),
        &[key(4, true), key(4, false)]
    );
    clock.set(22);
    actor.receive(
        Frame::Records {
            epoch: epoch(),
            records: vec![Record {
                seq: 2,
                source_tick: 21,
                change: up(4, 1),
            }],
        },
        22,
    );
    actor.poll_backend(22);
    assert_eq!(sink.0.borrow().events.len(), 2);
}
