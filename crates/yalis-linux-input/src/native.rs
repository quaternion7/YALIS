use crate::{
    CaptureDecoder, DeviceKind, NativeEvent, NativeSink, PhysicalEvent, hid_to_evdev,
    supported_inputs,
};
use evdev::{RelativeAxisCode, raw_stream::RawDevice};
use input_linux::{EventKind, InputId, Key, RelativeAxis, UInputHandle, sys};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use std::{
    fs::{File, OpenOptions},
    io,
    os::{fd::AsFd, unix::fs::OpenOptionsExt},
    path::Path,
};
use yalis_core::MAX_RECORDS;

pub const KEYBOARD_NAME: &str = "YALIS Virtual Keyboard";
pub const MOUSE_NAME: &str = "YALIS Virtual Mouse";

fn open_device(kind: DeviceKind) -> io::Result<UInputHandle<File>> {
    // Nonblocking writes keep device backpressure from wedging the input loop.
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(OFlags::NONBLOCK.bits() as i32)
        .open("/dev/uinput")?;
    let device = UInputHandle::new(file);
    device.set_evbit(EventKind::Key)?;
    // input-linux-sys 0.9 encodes UI_SET_PHYS with sizeof(char), while Linux
    // requires sizeof(char *). Omit this optional metadata rather than send
    // the invalid ioctl. RawCapture also rejects our virtual devices by name.
    for input in supported_inputs()
        .filter(|i| matches!(i, yalis_core::Input::Button(_)) == (kind == DeviceKind::Mouse))
    {
        let code = hid_to_evdev(input).expect("supported mapping");
        device.set_keybit(Key::from_code(code).map_err(io::Error::from)?)?;
    }
    if kind == DeviceKind::Keyboard {
        // The kernel/X11 owns repeat. No repeat interval or global OS setting is
        // copied from the sender or changed here, and no value=2 is injected.
        device.set_evbit(EventKind::Autorepeat)?;
    } else {
        device.set_evbit(EventKind::Relative)?;
        for axis in [
            RelativeAxis::X,
            RelativeAxis::Y,
            RelativeAxis::Wheel,
            RelativeAxis::HorizontalWheel,
            RelativeAxis::WheelHiRes,
            RelativeAxis::HorizontalWheelHiRes,
        ] {
            device.set_relbit(axis)?;
        }
    }
    let (name, product) = if kind == DeviceKind::Keyboard {
        (KEYBOARD_NAME, 0x5941)
    } else {
        (MOUSE_NAME, 0x5942)
    };
    device.create(
        &InputId {
            bustype: sys::BUS_VIRTUAL,
            vendor: 0x1209,
            product,
            version: 1,
        },
        name.as_bytes(),
        0,
        &[],
    )?;
    Ok(device)
}

/// Explicit construction creates OS devices. Keep this inside the supervised
/// input worker; dropping its FDs destroys both virtual devices.
pub struct UinputSink {
    keyboard: Option<UInputHandle<File>>,
    mouse: Option<UInputHandle<File>>,
}

impl UinputSink {
    pub fn create() -> io::Result<Self> {
        let keyboard = open_device(DeviceKind::Keyboard)?;
        let mouse = open_device(DeviceKind::Mouse)?;
        Ok(Self {
            keyboard: Some(keyboard),
            mouse: Some(mouse),
        })
    }
}

impl NativeSink for UinputSink {
    fn emit(&mut self, kind: DeviceKind, events: &[NativeEvent]) -> io::Result<()> {
        let device = match kind {
            DeviceKind::Keyboard => &self.keyboard,
            DeviceKind::Mouse => &self.mouse,
        };
        let device = device
            .as_ref()
            .ok_or_else(|| io::Error::other("Native input device retired"))?;
        let events: Vec<_> = events
            .iter()
            .map(|event| sys::input_event {
                time: sys::timeval {
                    tv_sec: 0,
                    tv_usec: 0,
                },
                type_: event.kind,
                code: event.code,
                value: event.value,
            })
            .collect();
        let count = device.write(&events)?;
        if count != events.len() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "Partial native frame; input epoch must fault",
            ));
        }
        Ok(())
    }

    fn retire(&mut self) {
        for device in [&mut self.keyboard, &mut self.mouse] {
            if let Some(device) = device.take() {
                let _ = device.dev_destroy();
            }
        }
    }
}

impl Drop for UinputSink {
    fn drop(&mut self) {
        self.retire();
    }
}

/// Raw reader. Only the Host seat owner may request exclusive delivery.
pub struct RawCapture {
    device: RawDevice,
    decoder: CaptureDecoder,
    failed: bool,
}

impl RawCapture {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let device = RawDevice::open(path)?;
        if device
            .physical_path()
            .is_some_and(|p| p.starts_with("yalis/"))
            || device
                .name()
                .is_some_and(|n| n.starts_with("YALIS Virtual "))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Cannot capture a YALIS virtual device",
            ));
        }
        let flags = fcntl_getfl(&device)?;
        fcntl_setfl(&device, flags | OFlags::NONBLOCK)?;
        let axes = device.supported_relative_axes();
        let decoder = CaptureDecoder::new(
            axes.is_some_and(|a| a.contains(RelativeAxisCode::REL_HWHEEL_HI_RES)),
            axes.is_some_and(|a| a.contains(RelativeAxisCode::REL_WHEEL_HI_RES)),
        );
        Ok(Self {
            device,
            decoder,
            failed: false,
        })
    }

    /// A grab is tied to this file descriptor. Dropping it, including on
    /// partial seat setup or process exit, returns the device to the OS.
    pub fn grab_idle(&mut self) -> io::Result<()> {
        if self.device.get_key_state()?.iter().next().is_some() {
            return Err(io::Error::other(
                "Release held keys and buttons before connecting",
            ));
        }
        self.device.grab()?;
        // Reject a down across the ownership boundary. Never synthesize
        // events from a key state query or replay pre-grab input.
        if self.device.get_key_state()?.iter().next().is_some() || !self.drain()?.is_empty() {
            return Err(io::Error::other("Input changed during Host setup"));
        }
        Ok(())
    }
    pub fn capabilities(&self) -> (bool, bool) {
        use evdev::KeyCode;
        let key = |k| self.device.supported_keys().is_some_and(|s| s.contains(k));
        let relative = self.device.supported_relative_axes().is_some_and(|axes| {
            axes.contains(RelativeAxisCode::REL_X) && axes.contains(RelativeAxisCode::REL_Y)
        });
        (
            key(KeyCode::KEY_A) && key(KeyCode::KEY_ENTER),
            relative && key(KeyCode::BTN_LEFT),
        )
    }

    /// Bounded drain; WouldBlock means the raw queue was completely sampled.
    /// Never use a state query after SYN_DROPPED to claim missing taps survived.
    pub fn drain(&mut self) -> io::Result<Vec<PhysicalEvent>> {
        if self.failed {
            return Err(io::Error::other("Capture already faulted"));
        }
        let result = self.drain_inner();
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    fn drain_inner(&mut self) -> io::Result<Vec<PhysicalEvent>> {
        let mut output = Vec::new();
        let mut count = 0;
        loop {
            match self.device.fetch_events() {
                Ok(events) => {
                    let mut any = false;
                    for event in events {
                        any = true;
                        count += 1;
                        if count > MAX_RECORDS {
                            return Err(io::Error::other("Capture drain limit exceeded"));
                        }
                        output.extend(
                            self.decoder
                                .event(NativeEvent::new(
                                    event.event_type().0,
                                    event.code(),
                                    event.value(),
                                ))
                                .map_err(io::Error::other)?,
                        );
                    }
                    if !any {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "Input device disconnected",
                        ));
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(output),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

impl AsFd for RawCapture {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.device.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Creates native keyboard/mouse devices; requires /dev/uinput access"]
    fn native_devices_create_and_disappear_without_input() -> io::Result<()> {
        let sink = UinputSink::create()?;
        let keyboard = sink.keyboard.as_ref().unwrap().sys_path()?;
        let mouse = sink.mouse.as_ref().unwrap().sys_path()?;
        assert_eq!(
            std::fs::read_to_string(keyboard.join("name"))?.trim(),
            KEYBOARD_NAME
        );
        assert_eq!(
            std::fs::read_to_string(mouse.join("name"))?.trim(),
            MOUSE_NAME
        );
        drop(sink);
        assert!(
            !keyboard.exists(),
            "Virtual keyboard survived sink destruction"
        );
        assert!(!mouse.exists(), "Virtual mouse survived sink destruction");
        Ok(())
    }
}
