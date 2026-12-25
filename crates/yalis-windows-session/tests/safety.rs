use std::{cell::RefCell, io, rc::Rc, time::Duration};
use yalis_windows_input::{Control, KeyCode, NativeEvent, NativeSink};
use yalis_windows_session::*;

#[test]
fn generated_altgr_and_keypad_modifiers_are_not_physical_input() {
    for (scan, vk) in [(0x21d, 0xa2), (0x22a, 0xa0), (0x236, 0xa1)] {
        for flags in [0, 1, 2, 3] {
            assert_eq!(hook_key_code(scan, flags, vk).unwrap(), None);
        }
    }
    for (scan, vk, extended) in [
        (0x1d, 0xa2, false),
        (0x2a, 0xa0, false),
        (0x36, 0xa1, false),
        (0x38, 0xa5, true),
    ] {
        assert_eq!(
            hook_key_code(scan, if extended { 2 } else { 0 }, vk).unwrap(),
            Some(KeyCode::Scan {
                code: scan,
                extended
            })
        );
    }
    assert!(
        yalis_windows_input::windows_to_hid(hook_key_code(0x21e, 0, 0x41).unwrap().unwrap())
            .is_none(),
        "Unknown high scan bits must not be stripped into an ordinary key"
    );
}

#[test]
fn hook_aliases_preserve_num_lock_and_right_shift_without_changing_pause() {
    use yalis_core::Input;
    use yalis_windows_input::windows_to_hid;
    for flags in [0, 1, 2, 3] {
        assert_eq!(
            windows_to_hid(hook_key_code(0x45, flags, 0x90).unwrap().unwrap()),
            Some(Input::key(0x53))
        );
        for vk in [0x10, 0xa1] {
            assert_eq!(
                windows_to_hid(hook_key_code(0x36, flags, vk).unwrap().unwrap()),
                Some(Input::key(0xe5))
            );
        }
    }
    assert_eq!(
        windows_to_hid(hook_key_code(0x45, 0, 0x13).unwrap().unwrap()),
        Some(Input::key(0x48))
    );
    assert!(
        windows_to_hid(hook_key_code(0x45, 2, 0x41).unwrap().unwrap()).is_none(),
        "The alias is specific to Num Lock, not every extended scan 0x45"
    );
}

#[derive(Clone, Default)]
struct Sink(Rc<RefCell<Vec<NativeEvent>>>);
impl NativeSink for Sink {
    fn emit(&mut self, events: &[NativeEvent]) -> io::Result<()> {
        self.0.borrow_mut().extend(events);
        Ok(())
    }
}
fn key(down: bool) -> NativeEvent {
    NativeEvent::Key {
        code: KeyCode::Scan {
            code: 0x1e,
            extended: false,
        },
        down,
    }
}
fn request(sequence: u64, echo: u64, events: Vec<NativeEvent>) -> GuardRequest {
    GuardRequest {
        sequence,
        echo,
        events,
    }
}

#[test]
fn delayed_echo_cannot_extend_guard_lease_from_arrival_time() {
    let sink = Sink::default();
    let mut guard = Guardian::new(sink.clone(), 0, true);
    guard.receive(request(1, 1, vec![key(true)]), 1).unwrap();
    let reply = guard.receive(request(2, 1, vec![]), 70).unwrap();
    assert_eq!(reply.challenge, 2);
    assert!(guard.tick(yalis_core::OWNER_STALL_MS - 1).is_ok());
    assert!(guard.tick(yalis_core::OWNER_STALL_MS).is_err());
    assert_eq!(sink.0.borrow().as_slice(), &[key(true), key(false)]);
    assert!(
        guard
            .receive(
                request(3, 2, vec![key(true)]),
                yalis_core::OWNER_STALL_MS + 1
            )
            .is_err()
    );
    assert_eq!(sink.0.borrow().len(), 2);
}
#[test]
fn a_live_challenge_advances_deadline_and_replays_fault() {
    let mut guard = Guardian::new(Sink::default(), 0, true);
    guard.receive(request(1, 1, vec![key(true)]), 1).unwrap();
    let reply = guard.receive(request(2, 1, vec![]), 20).unwrap();
    guard
        .receive(request(3, reply.challenge, vec![]), 21)
        .unwrap();
    assert!(guard.tick(20 + yalis_core::OWNER_STALL_MS - 1).is_ok());
    assert!(guard.tick(20 + yalis_core::OWNER_STALL_MS).is_err());
    let mut guard = Guardian::new(Sink::default(), 0, true);
    guard.receive(request(1, 1, vec![key(true)]), 1).unwrap();
    assert!(guard.receive(request(1, 1, vec![]), 2).is_err());
    assert!(guard.owned().is_empty());
}
struct FailedNative {
    sink: Sink,
    first: bool,
}
impl NativeSink for FailedNative {
    fn emit(&mut self, events: &[NativeEvent]) -> io::Result<()> {
        if self.first {
            self.first = false;
            self.sink.emit(&events[..1])?;
            return Err(io::Error::other("Partial native insertion"));
        }
        self.sink.emit(events)
    }
}
#[test]
fn guardian_journals_all_possible_downs_before_partial_native_failure() {
    let sink = Sink::default();
    let mut guard = Guardian::new(
        FailedNative {
            sink: sink.clone(),
            first: true,
        },
        0,
        true,
    );
    let second = NativeEvent::Button {
        button: 1,
        down: true,
    };
    assert!(
        guard
            .receive(request(1, 1, vec![key(true), second]), 1)
            .is_err()
    );
    assert_eq!(
        sink.0.borrow().as_slice(),
        &[
            key(true),
            key(false),
            NativeEvent::Button {
                button: 1,
                down: false
            }
        ]
    );
    assert!(guard.owned().is_empty());
}
struct Link {
    fail: bool,
    kill_fails: bool,
    order: Rc<RefCell<Vec<&'static str>>>,
}
impl GuardLink for Link {
    fn exchange(&mut self, r: GuardRequest, _: Duration) -> io::Result<GuardReply> {
        if self.fail {
            return Err(io::Error::other("Frozen injector"));
        }
        Ok(GuardReply {
            sequence: r.sequence,
            challenge: 1,
            model_only: true,
        })
    }
    fn terminate(&mut self, _: Duration) -> io::Result<()> {
        self.order.borrow_mut().push("terminate");
        if self.kill_fails {
            Err(io::Error::other("Termination unconfirmed"))
        } else {
            Ok(())
        }
    }
}
#[test]
fn scheduling_margin_only_applies_to_empty_polls_without_owned_input() {
    struct BudgetLink(Rc<RefCell<Vec<Duration>>>);
    impl GuardLink for BudgetLink {
        fn exchange(&mut self, request: GuardRequest, timeout: Duration) -> io::Result<GuardReply> {
            self.0.borrow_mut().push(timeout);
            Ok(GuardReply {
                sequence: request.sequence,
                challenge: 1,
                model_only: true,
            })
        }
        fn terminate(&mut self, _: Duration) -> io::Result<()> {
            Ok(())
        }
    }
    let budgets = Rc::new(RefCell::new(Vec::new()));
    let hello = Guardian::new(Sink::default(), 0, true).hello();
    let mut parent = GuardedSink::new(BudgetLink(budgets.clone()), Sink::default(), hello).unwrap();
    let button = |down| NativeEvent::Button { button: 1, down };
    parent.poll().unwrap();
    parent.emit(&[NativeEvent::Motion { x: 1, y: 0 }]).unwrap();
    parent.emit(&[key(true), button(true)]).unwrap();
    parent.poll().unwrap();
    parent.emit(&[key(false)]).unwrap();
    parent.poll().unwrap();
    parent.emit(&[button(false)]).unwrap();
    parent.poll().unwrap();
    assert_eq!(
        *budgets.borrow(),
        [750, 500, 500, 500, 500, 500, 500, 750].map(Duration::from_millis)
    );
}

struct Rescue {
    sink: Sink,
    order: Rc<RefCell<Vec<&'static str>>>,
}
impl NativeSink for Rescue {
    fn emit(&mut self, e: &[NativeEvent]) -> io::Result<()> {
        self.order.borrow_mut().push("release");
        self.sink.emit(e)
    }
}
#[test]
fn rescue_requires_confirmed_injector_death_and_never_retries_a_down() {
    for kill_fails in [false, true] {
        let order = Rc::<RefCell<Vec<_>>>::default();
        let sink = Sink::default();
        let link = Link {
            fail: true,
            kill_fails,
            order: order.clone(),
        };
        let mut parent = GuardedSink::new(
            link,
            Rescue {
                sink: sink.clone(),
                order: order.clone(),
            },
            GuardReply {
                sequence: 0,
                challenge: 1,
                model_only: true,
            },
        )
        .unwrap();
        assert!(parent.emit(&[key(true)]).is_err());
        assert!(parent.is_failed());
        if kill_fails {
            assert!(sink.0.borrow().is_empty());
            assert_eq!(order.borrow().as_slice(), &["terminate"]);
        } else {
            assert_eq!(sink.0.borrow().as_slice(), &[key(false)]);
            assert_eq!(order.borrow().as_slice(), &["terminate", "release"]);
        }
        assert!(parent.emit(&[key(true)]).is_err());
    }
}
#[test]
fn private_codec_is_bounded_and_unknown_service_commands_are_rejected() {
    let data = packet(&request(1, 1, vec![key(true)])).unwrap();
    assert_eq!(
        read_packet::<GuardRequest>(&mut data.as_slice())
            .unwrap()
            .events,
        vec![key(true)]
    );
    assert!(
        read_packet::<GuardRequest>(&mut (GUARD_PACKET_LIMIT as u32 + 1).to_be_bytes().as_slice())
            .is_err()
    );
    assert!(
        serde_json::from_str::<SessionCommand>(
            r#"{"kind":"Poll","sequence":1,"command":"bad.exe"}"#
        )
        .is_err()
    );
    assert!(serde_json::from_str::<SessionCommand>(r#"{"kind":"Execute","sequence":1}"#).is_err());
    assert!(next_owned(&Default::default(), &[NativeEvent::SecureAttention]).is_err());
    assert!(
        next_owned(
            &Default::default(),
            &[NativeEvent::Key {
                code: KeyCode::Virtual(0),
                down: true
            }]
        )
        .is_err()
    );
}
#[test]
fn capture_keeps_device_ownership_filters_repeats_and_preserves_discrete_order() {
    use yalis_runtime::PhysicalInput;
    let mut buffer = CaptureBuffer::default();
    let code = KeyCode::Scan {
        code: 0x1e,
        extended: false,
    };
    buffer.key(1, code, true).unwrap();
    buffer.key(1, code, true).unwrap();
    buffer.key(2, code, true).unwrap();
    buffer.key(1, code, false).unwrap();
    buffer.motion(3, 12, -4).unwrap();
    buffer.button(3, 1, true).unwrap();
    buffer.wheel(3, -15, 30).unwrap();
    buffer.button(3, 1, false).unwrap();
    let events: Vec<_> = buffer.drain().collect();
    assert_eq!(events.len(), 7);
    assert_eq!(
        (events[0].device, events[1].device, events[2].device),
        (1, 2, 1)
    );
    assert_eq!(events[3].input, PhysicalInput::Motion { x: 12, y: -4 });
    assert_eq!(
        events[5].input,
        PhysicalInput::Wheel {
            horizontal: -15,
            vertical: 30
        }
    );
    assert_eq!(buffer.held_count(), 1);
    assert!(buffer.removed(2).is_err());
    assert!(buffer.is_failed());
}
#[test]
fn capture_overflow_and_unmappable_keys_fail_without_snapshot_repair() {
    let mut buffer = CaptureBuffer::default();
    for _ in 0..yalis_core::MAX_RECORDS {
        buffer.motion(1, 1, 0).unwrap();
    }
    assert!(buffer.motion(1, 1, 0).is_err());
    assert_eq!(buffer.drain().count(), 0);
    assert!(buffer.motion(1, 1, 0).is_err());
    let mut buffer = CaptureBuffer::default();
    assert!(buffer.key(1, KeyCode::Virtual(0), true).is_err());
    assert!(buffer.is_failed());
}

#[test]
fn raw_media_scans_and_pause_preserve_their_system_key_identity() {
    assert_eq!(
        raw_key_code(0x20, 2, 0xad).unwrap(),
        Some(KeyCode::Virtual(0xad))
    );
    assert_eq!(
        raw_key_code(0x1d, 4, 0x13).unwrap(),
        Some(KeyCode::Virtual(0x13))
    );
    assert_eq!(
        raw_key_code(0x1e, 0, 0x41).unwrap(),
        Some(KeyCode::Scan {
            code: 0x1e,
            extended: false
        })
    );
    assert_eq!(raw_key_code(0x2a, 2, 255).unwrap(), None);
    assert!(raw_key_code(0x1d, 4, 0x41).is_err());
}
#[test]
fn every_forward_scan_mapping_has_a_canonical_inverse() {
    for usage in 1..=255 {
        let input = yalis_core::Input::key(usage);
        if let Some(code) = yalis_windows_input::hid_to_windows(input) {
            let canonical = yalis_windows_input::windows_to_hid(code).unwrap();
            assert_eq!(yalis_windows_input::hid_to_windows(canonical), Some(code));
        }
    }
    let _ = Control::Button(1);
}

#[test]
fn raw_source_to_host_balances_local_repeat_and_switch_boundary() {
    use std::cell::Cell;
    use yalis_runtime::HostWorker;
    use yalis_windows_input::{Clock, RepeatTiming, WindowsBackend};
    #[derive(Clone)]
    struct Time(Rc<Cell<u64>>);
    impl Clock for Time {
        fn now_us(&self) -> u64 {
            self.0.get() * 1000
        }
    }
    let time = Time(Rc::new(Cell::new(0)));
    let sink = Sink::default();
    let backend = WindowsBackend::new(
        sink.clone(),
        time.clone(),
        RepeatTiming::custom(20, 50).unwrap(),
    );
    let mut host = HostWorker::new(backend, [yalis_core::Input::key(0x45)]).unwrap();
    host.attach([1; 16]).unwrap();
    let mut raw = CaptureBuffer::default();
    let a = KeyCode::Scan {
        code: 0x1e,
        extended: false,
    };
    raw.key(1, a, true).unwrap();
    raw.key(1, a, true).unwrap();
    for e in raw.drain() {
        host.physical(e.device, e.input, 0);
    }
    time.0.set(20);
    host.poll_backend(20);
    assert_eq!(sink.0.borrow().as_slice(), &[key(true), key(true)]);
    time.0.set(21);
    raw.key(
        1,
        KeyCode::Scan {
            code: 0x58,
            extended: false,
        },
        true,
    )
    .unwrap();
    let effects = raw
        .drain()
        .map(|e| host.physical(e.device, e.input, 21))
        .next()
        .unwrap();
    assert!(
        effects
            .control
            .iter()
            .any(|f| matches!(f, yalis_wire::Frame::Prepare(_)))
    );
    assert_eq!(sink.0.borrow().last(), Some(&key(false)));
    time.0.set(30);
    raw.key(1, a, false).unwrap();
    for e in raw.drain() {
        host.physical(e.device, e.input, 30);
    }
    host.poll_backend(30);
    assert_eq!(sink.0.borrow().len(), 3);
}

#[test]
fn guard_mode_must_be_explicit_and_cannot_change_after_input() {
    assert!(serde_json::from_str::<GuardReply>(r#"{"sequence":0,"challenge":1}"#).is_err());
    struct ChangedMode;
    impl GuardLink for ChangedMode {
        fn exchange(&mut self, r: GuardRequest, _: Duration) -> io::Result<GuardReply> {
            Ok(GuardReply {
                sequence: r.sequence,
                challenge: 1,
                model_only: true,
            })
        }
        fn terminate(&mut self, _: Duration) -> io::Result<()> {
            Ok(())
        }
    }
    let rescue = Sink::default();
    let mut parent = GuardedSink::new(
        ChangedMode,
        rescue.clone(),
        GuardReply {
            sequence: 0,
            challenge: 1,
            model_only: false,
        },
    )
    .unwrap();
    assert!(parent.emit(&[key(true)]).is_err());
    assert!(parent.is_failed());
    assert_eq!(rescue.0.borrow().as_slice(), &[key(false)]);
}
