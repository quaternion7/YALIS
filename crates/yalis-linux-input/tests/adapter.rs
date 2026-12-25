use std::io;
use yalis_core::{Backend, Change, Fault, Input};
use yalis_linux_input::*;

#[derive(Default)]
struct Recorder {
    frames: Vec<(DeviceKind, Vec<NativeEvent>)>,
    fail_at: Option<usize>,
    retired: bool,
}
impl NativeSink for Recorder {
    fn emit(&mut self, device: DeviceKind, events: &[NativeEvent]) -> io::Result<()> {
        self.frames.push((device, events.to_vec()));
        if self.fail_at == Some(self.frames.len()) {
            return Err(io::Error::other("Simulated partial device write"));
        }
        Ok(())
    }
    fn retire(&mut self) {
        self.retired = true;
    }
}
fn down(input: Input, press: u64) -> Change {
    Change::Down { input, press }
}
fn up(input: Input, press: u64) -> Change {
    Change::Up { input, press }
}
fn frame(
    decoder: &mut CaptureDecoder,
    events: &[NativeEvent],
) -> Result<Vec<PhysicalEvent>, Fault> {
    let mut output = Vec::new();
    for event in events.iter().copied().chain([NativeEvent::SYN]) {
        output.extend(decoder.event(event)?);
    }
    Ok(output)
}

#[test]
fn physical_mapping_keeps_modifiers_keypad_and_system_keys_distinct() {
    assert_eq!(hid_to_evdev(Input::key(0x04)), Some(30));
    assert_eq!(hid_to_evdev(Input::key(0xe0)), Some(29));
    assert_eq!(hid_to_evdev(Input::key(0xe4)), Some(97));
    assert_eq!(hid_to_evdev(Input::key(0xe3)), Some(125));
    assert_eq!(hid_to_evdev(Input::key(0xe7)), Some(126));
    assert_eq!(hid_to_evdev(Input::key(0x28)), Some(28));
    assert_eq!(hid_to_evdev(Input::key(0x58)), Some(96));
    assert_eq!(hid_to_evdev(Input::key(0x68)), Some(183));
    assert_eq!(hid_to_evdev(Input::key(0x73)), Some(194));
    assert_eq!(
        hid_to_evdev(Input::Key {
            page: 12,
            usage: 0xe9
        }),
        Some(115)
    );
    assert_eq!(hid_to_evdev(Input::key(0xffff)), None);
    for input in supported_inputs() {
        let code = hid_to_evdev(input).unwrap();
        assert_eq!(hid_to_evdev(evdev_to_hid(code).unwrap()), Some(code));
    }
}

#[test]
fn tap_drag_and_wheel_keep_native_frame_order_without_app_repeat() {
    let mut backend = LinuxBackend::new(Recorder::default());
    backend
        .apply(&[
            down(Input::key(0xe1), 1),
            down(Input::key(4), 2),
            up(Input::key(4), 2),
            down(Input::Button(1), 4),
            Change::Motion { x: 12, y: -9 },
            up(Input::Button(1), 4),
            Change::Wheel {
                horizontal: -30,
                vertical: 60,
            },
            Change::Wheel {
                horizontal: -90,
                vertical: 60,
            },
            up(Input::key(0xe1), 1),
        ])
        .unwrap();
    let frames = &backend.sink().frames;
    assert_eq!(frames.len(), 9);
    assert_eq!(
        frames[1],
        (
            DeviceKind::Keyboard,
            vec![NativeEvent::new(1, 30, 1), NativeEvent::SYN]
        )
    );
    assert_eq!(
        frames[2],
        (
            DeviceKind::Keyboard,
            vec![NativeEvent::new(1, 30, 0), NativeEvent::SYN]
        )
    );
    assert_eq!(
        frames[4].1,
        [
            NativeEvent::new(2, 0, 12),
            NativeEvent::new(2, 1, -9),
            NativeEvent::SYN
        ]
    );
    assert_eq!(
        frames[7].1,
        [
            NativeEvent::new(2, 12, -90),
            NativeEvent::new(2, 6, -1),
            NativeEvent::new(2, 11, 60),
            NativeEvent::new(2, 8, 1),
            NativeEvent::SYN
        ]
    );
    assert!(
        !frames
            .iter()
            .flat_map(|f| &f.1)
            .any(|e| e.kind == 1 && e.value == 2)
    );
    assert!(backend.held().is_empty());
}

#[test]
fn aliased_hid_positions_do_not_release_another_held_position() {
    let mut backend = LinuxBackend::new(Recorder::default());
    backend
        .apply(&[
            down(Input::key(0x31), 1),
            down(Input::key(0x32), 2),
            up(Input::key(0x31), 1),
        ])
        .unwrap();
    assert_eq!(backend.sink().frames.len(), 1);
    assert_eq!(backend.held().get(&Input::key(0x32)), Some(&2));
    backend.apply(&[up(Input::key(0x32), 2)]).unwrap();
    assert_eq!(
        backend.sink().frames[1].1,
        [NativeEvent::new(1, 43, 0), NativeEvent::SYN]
    );
}

#[test]
fn invalid_late_operation_does_not_partially_inject_a_batch() {
    let mut backend = LinuxBackend::new(Recorder::default());
    assert!(
        backend
            .apply(&[down(Input::key(4), 1), up(Input::key(4), 99)])
            .is_err()
    );
    assert!(backend.sink().frames.is_empty());
    assert!(backend.held().is_empty());
    assert!(
        backend
            .apply(&[down(Input::key(4), 1), down(Input::key(0xffff), 2)])
            .is_err()
    );
    assert!(backend.sink().frames.is_empty());
}

#[test]
fn partial_write_clears_every_possible_down_and_retires_devices() {
    let mut backend = LinuxBackend::new(Recorder {
        fail_at: Some(2),
        ..Recorder::default()
    });
    assert!(
        backend
            .apply(&[down(Input::key(0xe0), 1), down(Input::key(4), 2)])
            .is_err()
    );
    assert!(backend.is_failed() && backend.sink().retired);
    for code in [29, 30] {
        assert!(
            backend
                .sink()
                .frames
                .iter()
                .skip(2)
                .any(|f| f.1 == [NativeEvent::new(1, code, 0), NativeEvent::SYN])
        );
    }
    assert!(backend.held().is_empty());
    assert!(backend.apply(&[down(Input::key(4), 3)]).is_err());
}

#[test]
fn capture_filters_repeat_retains_raw_hid_and_avoids_double_wheel() {
    let mut decoder = CaptureDecoder::new(true, true);
    assert_eq!(
        frame(
            &mut decoder,
            &[NativeEvent::new(4, 4, 0x70032), NativeEvent::new(1, 43, 1)]
        )
        .unwrap(),
        [PhysicalEvent::Down(Input::key(0x32))]
    );
    assert!(
        frame(
            &mut decoder,
            &[NativeEvent::new(4, 4, 0x70032), NativeEvent::new(1, 43, 2)]
        )
        .unwrap()
        .is_empty()
    );
    assert_eq!(
        frame(
            &mut decoder,
            &[
                NativeEvent::new(1, 43, 0),
                NativeEvent::new(2, 8, 1),
                NativeEvent::new(2, 11, 120),
                NativeEvent::new(2, 6, -1),
                NativeEvent::new(2, 12, -120)
            ]
        )
        .unwrap(),
        [
            PhysicalEvent::Up(Input::key(0x32)),
            PhysicalEvent::Wheel {
                horizontal: 0,
                vertical: 120
            },
            PhysicalEvent::Wheel {
                horizontal: -120,
                vertical: 0
            }
        ]
    );
    let mut legacy = CaptureDecoder::default();
    assert_eq!(
        frame(&mut legacy, &[NativeEvent::new(2, 8, -2)]).unwrap(),
        [PhysicalEvent::Wheel {
            horizontal: 0,
            vertical: -240
        }]
    );
}

#[test]
fn dropped_capture_and_frame_overflow_are_terminal() {
    let mut decoder = CaptureDecoder::default();
    assert!(
        decoder
            .event(NativeEvent::new(1, 30, 1))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        decoder.event(NativeEvent::new(0, 3, 0)),
        Err(Fault::CaptureLost)
    );
    assert_eq!(decoder.event(NativeEvent::SYN), Err(Fault::CaptureLost));
    let mut decoder = CaptureDecoder::default();
    for _ in 0..512 {
        decoder.event(NativeEvent::new(2, 0, 1)).unwrap();
    }
    assert_eq!(
        decoder.event(NativeEvent::new(2, 0, 1)),
        Err(Fault::Overflow)
    );
    assert_eq!(decoder.event(NativeEvent::SYN), Err(Fault::CaptureLost));
}

#[test]
fn raw_hid_identity_wins_over_remapped_evdev_code_and_unknown_hid_faults() {
    let mut decoder = CaptureDecoder::default();
    assert_eq!(
        frame(
            &mut decoder,
            &[NativeEvent::new(4, 4, 0x70004), NativeEvent::new(1, 48, 1)]
        )
        .unwrap(),
        [PhysicalEvent::Down(Input::key(4))]
    );
    assert_eq!(
        frame(&mut decoder, &[NativeEvent::new(1, 48, 0)]).unwrap(),
        [PhysicalEvent::Up(Input::key(4))]
    );
    assert_eq!(
        frame(
            &mut decoder,
            &[NativeEvent::new(4, 4, 0x7ffff), NativeEvent::new(1, 30, 1)]
        ),
        Err(Fault::Malformed)
    );
}
