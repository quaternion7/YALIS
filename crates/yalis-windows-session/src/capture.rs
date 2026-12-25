use std::collections::{BTreeMap, VecDeque};
use yalis_core::{Fault, Input, MAX_HELD, MAX_RECORDS};
use yalis_runtime::PhysicalInput;
use yalis_windows_input::{KeyCode, windows_to_hid};

/// Raw keyboard normalization uses physical scans. Media VKs and E1 Pause have
/// dedicated identities; never infer ordinary characters from a virtual key.
pub fn raw_key_code(make: u16, flags: u16, vk: u16) -> Result<Option<KeyCode>, Fault> {
    if vk == 255 {
        return Ok(None);
    }
    if vk == 0x13 || (0xad..=0xb3).contains(&vk) || make == 0 {
        return Ok(Some(KeyCode::Virtual(vk)));
    }
    if flags & 4 != 0 {
        return Err(Fault::CaptureLost);
    }
    Ok(Some(KeyCode::Scan {
        code: make,
        // Windows hooks can mark Num Lock and Right Shift extended despite
        // their unprefixed set-1 positions. Pause is distinguished above.
        extended: flags & 2 != 0 && !matches!((make, vk), (0x45, 0x90) | (0x36, 0x10 | 0xa1)),
    }))
}

/// Windows decorates AltGr/numpad modifier records with SCANCODE_SIMULATED.
/// These are source-OS translations, not additional physical Ctrl/Shift keys.
/// The destination OS owns AltGr and keypad behavior for the real keys.
pub fn hook_key_code(make: u16, flags: u16, vk: u16) -> Result<Option<KeyCode>, Fault> {
    if matches!(
        (make, vk),
        (0x21d, 0x11 | 0xa2) | (0x22a, 0x10 | 0xa0) | (0x236, 0x10 | 0xa1)
    ) {
        return Ok(None);
    }
    raw_key_code(make, flags, vk)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Captured {
    pub device: u64,
    pub input: PhysicalInput,
    pub delivered_locally: bool,
}

/// Normalized physical input with bounded ownership and ordering. Native
/// Windows hooks use a logical seat; passive Raw Input can supply device IDs.
#[derive(Default)]
pub struct CaptureBuffer {
    held: BTreeMap<(u64, KeyCode), Input>,
    buttons: BTreeMap<(u64, u16), ()>,
    queue: VecDeque<Captured>,
    failed: bool,
}
impl CaptureBuffer {
    pub fn is_failed(&self) -> bool {
        self.failed
    }
    pub fn held_count(&self) -> usize {
        self.held.len() + self.buttons.len()
    }
    pub fn drain(&mut self) -> impl Iterator<Item = Captured> + '_ {
        self.queue.drain(..)
    }
    pub fn fail(&mut self) -> Fault {
        self.failed = true;
        self.queue.clear();
        Fault::CaptureLost
    }
    fn enqueue(&mut self, device: u64, input: PhysicalInput) -> Result<(), Fault> {
        if self.failed {
            return Err(Fault::CaptureLost);
        }
        if device == 0 || self.queue.len() >= MAX_RECORDS {
            return Err(self.fail());
        }
        self.queue.push_back(Captured {
            device,
            input,
            delivered_locally: false,
        });
        Ok(())
    }
    pub fn key(&mut self, device: u64, code: KeyCode, down: bool) -> Result<(), Fault> {
        if self.failed {
            return Err(Fault::CaptureLost);
        }
        let input = windows_to_hid(code).ok_or_else(|| self.fail())?;
        let key = (device, code);
        if down {
            if self.held.contains_key(&key) {
                return Ok(());
            } // physical typematic
            if self.held_count() >= MAX_HELD {
                return Err(self.fail());
            }
            self.held.insert(key, input);
            self.enqueue(device, PhysicalInput::Down(input))
        } else if let Some(input) = self.held.remove(&key) {
            self.enqueue(device, PhysicalInput::Up(input))
        } else {
            Ok(())
        }
    }
    pub fn button(&mut self, device: u64, button: u16, down: bool) -> Result<(), Fault> {
        self.button_delivery(device, button, down, false)
    }
    pub fn button_delivery(
        &mut self,
        device: u64,
        button: u16,
        down: bool,
        native: bool,
    ) -> Result<(), Fault> {
        if self.failed || !(1..=5).contains(&button) {
            return Err(self.fail());
        }
        let key = (device, button);
        if down {
            if self.buttons.contains_key(&key) {
                return Ok(());
            }
            if self.held_count() >= MAX_HELD {
                return Err(self.fail());
            }
            self.buttons.insert(key, ());
            self.enqueue(device, PhysicalInput::Down(Input::Button(button)))?;
            self.queue.back_mut().unwrap().delivered_locally = native;
            Ok(())
        } else if self.buttons.remove(&key).is_some() {
            self.enqueue(device, PhysicalInput::Up(Input::Button(button)))?;
            self.queue.back_mut().unwrap().delivered_locally = native;
            Ok(())
        } else {
            Ok(())
        }
    }
    pub fn motion(&mut self, device: u64, x: i32, y: i32) -> Result<(), Fault> {
        self.enqueue(device, PhysicalInput::Motion { x, y })
    }
    pub fn wheel(&mut self, device: u64, horizontal: i32, vertical: i32) -> Result<(), Fault> {
        self.enqueue(
            device,
            PhysicalInput::Wheel {
                horizontal,
                vertical,
            },
        )
    }
    pub fn removed(&mut self, device: u64) -> Result<(), Fault> {
        if self.held.keys().any(|(d, _)| *d == device)
            || self.buttons.keys().any(|(d, _)| *d == device)
        {
            Err(self.fail())
        } else {
            Ok(())
        }
    }
}
