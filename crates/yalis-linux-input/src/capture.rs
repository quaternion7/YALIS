use crate::{NativeEvent, evdev_to_hid, hid_to_evdev};
use std::collections::BTreeMap;
use yalis_core::{Fault, Input, MAX_HELD};

pub use yalis_runtime::PhysicalInput as PhysicalEvent;

/// Raw evdev frames only. Unlike a synchronizing evdev reader, SYN_DROPPED
/// faults immediately instead of fabricating transitions from a state query.
#[derive(Default)]
pub struct CaptureDecoder {
    frame: Vec<NativeEvent>,
    pressed: BTreeMap<u16, Input>,
    high_horizontal: bool,
    high_vertical: bool,
    failed: bool,
}

impl CaptureDecoder {
    pub fn new(high_horizontal: bool, high_vertical: bool) -> Self {
        Self {
            high_horizontal,
            high_vertical,
            ..Self::default()
        }
    }

    pub fn event(&mut self, event: NativeEvent) -> Result<Vec<PhysicalEvent>, Fault> {
        if self.failed {
            return Err(Fault::CaptureLost);
        }
        let result = if event.kind == 0 && event.code == 3 {
            Err(Fault::CaptureLost)
        } else if event.kind == 0 && event.code == 0 {
            self.finish_frame()
        } else if self.frame.len() >= 512 {
            Err(Fault::Overflow)
        } else {
            self.frame.push(event);
            Ok(Vec::new())
        };
        if result.is_err() {
            self.failed = true;
            self.frame.clear();
        }
        result
    }

    fn finish_frame(&mut self) -> Result<Vec<PhysicalEvent>, Fault> {
        let mut output = Vec::new();
        let mut scan = None;
        for event in std::mem::take(&mut self.frame) {
            match (event.kind, event.code, event.value) {
                (4, 4, value) => {
                    let raw = value as u32;
                    let input = Input::Key {
                        page: (raw >> 16) as u16,
                        usage: raw as u16,
                    };
                    scan = match input {
                        Input::Key { page: 9, usage } => Some(Input::Button(usage)),
                        Input::Key {
                            page: 1 | 7 | 12, ..
                        } => Some(input),
                        _ => None, // Non-HID scans, including PS/2 set scancodes.
                    };
                }
                (1, code, value @ 0..=2) => {
                    let raw_input = scan
                        .take()
                        .or_else(|| self.pressed.get(&code).copied())
                        .or_else(|| evdev_to_hid(code));
                    if value == 2 {
                        continue;
                    }
                    let input = raw_input.ok_or(Fault::Malformed)?;
                    if hid_to_evdev(input).is_none() {
                        return Err(Fault::Malformed);
                    }
                    if value == 1 {
                        if let Some(old) = self.pressed.get(&code) {
                            if *old != input {
                                return Err(Fault::CaptureLost);
                            }
                            continue;
                        }
                        if self.pressed.len() >= MAX_HELD {
                            return Err(Fault::Overflow);
                        }
                        self.pressed.insert(code, input);
                        output.push(PhysicalEvent::Down(input));
                    } else {
                        output.push(PhysicalEvent::Up(
                            self.pressed.remove(&code).unwrap_or(input),
                        ));
                    }
                }
                (1, _, _) => return Err(Fault::Malformed),
                (2, 0, x) => output.push(PhysicalEvent::Motion { x, y: 0 }),
                (2, 1, y) => output.push(PhysicalEvent::Motion { x: 0, y }),
                (2, 11, vertical) => output.push(PhysicalEvent::Wheel {
                    horizontal: 0,
                    vertical,
                }),
                (2, 12, horizontal) => output.push(PhysicalEvent::Wheel {
                    horizontal,
                    vertical: 0,
                }),
                (2, 8, value) if !self.high_vertical => output.push(PhysicalEvent::Wheel {
                    horizontal: 0,
                    vertical: value.checked_mul(120).ok_or(Fault::Overflow)?,
                }),
                (2, 6, value) if !self.high_horizontal => output.push(PhysicalEvent::Wheel {
                    horizontal: value.checked_mul(120).ok_or(Fault::Overflow)?,
                    vertical: 0,
                }),
                (2, 6 | 8, _) => (), // Companion legacy wheel, not another scroll.
                (2, _, _) => return Err(Fault::Malformed),
                _ => (), // Kernel synchronization, timestamps, scan metadata, LEDs.
            }
        }
        Ok(output)
    }
}
