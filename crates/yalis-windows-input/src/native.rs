//! Audited FFI boundary. The caller must place this sink on the intended input
//! desktop, with an appropriate token. It grants no session/privilege authority.
use crate::{KeyCode, NativeEvent, NativeSink, RepeatSettings, RepeatTiming};
use std::{io, mem::size_of};
use windows_sys::Win32::UI::{
    Accessibility::FILTERKEYS,
    Input::KeyboardAndMouse::*,
    WindowsAndMessaging::{
        FKF_FILTERKEYSON, GetCursorPos, GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
        SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SPI_GETFILTERKEYS, SPI_GETKEYBOARDDELAY,
        SPI_GETKEYBOARDSPEED, SystemParametersInfoW,
    },
};

/// Extra-info marker prevents our future source hooks from recapturing injection.
/// It is an origin hint, never authentication or a substitute for device tracking.
pub const INJECTION_MARKER: usize = 0x59414c49;

/// Call from the destination user's session/helper, not SYSTEM's Session 0.
/// Read-only, no windows, capture, injection, settings or policy changes.
pub fn destination_repeat(settings: RepeatSettings) -> io::Result<RepeatTiming> {
    settings.validate()?;
    let mut filter = FILTERKEYS {
        cbSize: size_of::<FILTERKEYS>() as u32,
        ..Default::default()
    };
    // SAFETY: GET operation with a correctly sized, writable structure.
    if unsafe {
        SystemParametersInfoW(
            SPI_GETFILTERKEYS,
            filter.cbSize,
            (&mut filter as *mut FILTERKEYS).cast(),
            0,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if filter.dwFlags & FKF_FILTERKEYSON != 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "FilterKeys timing requires a separate supported path",
        ));
    }
    if let RepeatSettings::Custom { delay_ms, rate_hz } = settings {
        return RepeatTiming::custom(delay_ms, rate_hz);
    }
    let mut delay = 0_u32;
    let mut speed = 0_u32;
    // SAFETY: GET operations write u32 values to live stack storage.
    unsafe {
        if SystemParametersInfoW(SPI_GETKEYBOARDDELAY, 0, (&mut delay as *mut u32).cast(), 0) == 0
            || SystemParametersInfoW(SPI_GETKEYBOARDSPEED, 0, (&mut speed as *mut u32).cast(), 0)
                == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    RepeatTiming::windows(delay, speed)
}

fn mouse(flags: u32, x: i32, y: i32, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: x,
                dy: y,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: INJECTION_MARKER,
            },
        },
    }
}

/// No driver dependency and no hooks. Construction has no native side effect.
/// SecureAttention is rejected until an authenticated service broker is wired.
#[derive(Default)]
pub struct Win32Sink;

impl NativeSink for Win32Sink {
    fn emit(&mut self, events: &[NativeEvent]) -> io::Result<()> {
        let mut inputs = Vec::with_capacity(events.len());
        let mut pixel_cursor = None;
        for event in events {
            match *event {
                NativeEvent::MotionPixels { x, y } => {
                    // SAFETY: Read-only desktop geometry and cursor snapshot.
                    // Absolute virtual-desktop injection avoids applying source
                    // pointer acceleration a second time to hook pixel deltas.
                    unsafe {
                        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
                        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
                        let width = GetSystemMetrics(SM_CXVIRTUALSCREEN);
                        let height = GetSystemMetrics(SM_CYVIRTUALSCREEN);
                        if width <= 0 || height <= 0 {
                            return Err(io::Error::other("Invalid pointer desktop geometry"));
                        }
                        let mut point = pixel_cursor.unwrap_or_default();
                        if pixel_cursor.is_none() && GetCursorPos(&mut point) == 0 {
                            return Err(io::Error::last_os_error());
                        }
                        let px = (i64::from(point.x) + i64::from(x) - i64::from(left))
                            .clamp(0, i64::from(width) - 1);
                        let py = (i64::from(point.y) + i64::from(y) - i64::from(top))
                            .clamp(0, i64::from(height) - 1);
                        point.x = (px + i64::from(left)) as i32;
                        point.y = (py + i64::from(top)) as i32;
                        pixel_cursor = Some(point);
                        let nx = (px * 65536 / i64::from(width) + 32768 / i64::from(width))
                            .clamp(0, 65535) as i32;
                        let ny = (py * 65536 / i64::from(height) + 32768 / i64::from(height))
                            .clamp(0, 65535) as i32;
                        inputs.push(mouse(
                            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                            nx,
                            ny,
                            0,
                        ));
                    }
                }
                NativeEvent::Key { code, down } => {
                    let (vk, scan, mut flags) = match code {
                        KeyCode::Scan { code, extended } => (
                            0,
                            code,
                            KEYEVENTF_SCANCODE | if extended { KEYEVENTF_EXTENDEDKEY } else { 0 },
                        ),
                        KeyCode::Virtual(vk) => (vk, 0, 0),
                    };
                    if !down {
                        flags |= KEYEVENTF_KEYUP;
                    }
                    inputs.push(INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: vk,
                                wScan: scan,
                                dwFlags: flags,
                                time: 0,
                                dwExtraInfo: INJECTION_MARKER,
                            },
                        },
                    });
                }
                NativeEvent::Button { button, down } => {
                    let (flags, data) = match (button, down) {
                        (1, true) => (MOUSEEVENTF_LEFTDOWN, 0),
                        (1, false) => (MOUSEEVENTF_LEFTUP, 0),
                        (2, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
                        (2, false) => (MOUSEEVENTF_RIGHTUP, 0),
                        (3, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
                        (3, false) => (MOUSEEVENTF_MIDDLEUP, 0),
                        (4 | 5, _) => (
                            if down {
                                MOUSEEVENTF_XDOWN
                            } else {
                                MOUSEEVENTF_XUP
                            },
                            u32::from(button - 3),
                        ),
                        _ => {
                            return Err(io::Error::new(
                                io::ErrorKind::Unsupported,
                                "Unsupported Windows mouse button",
                            ));
                        }
                    };
                    inputs.push(mouse(flags, 0, 0, data));
                }
                NativeEvent::Motion { x, y } => inputs.push(mouse(
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_MOVE_NOCOALESCE,
                    x,
                    y,
                    0,
                )),
                NativeEvent::Wheel {
                    horizontal,
                    vertical,
                } => {
                    if horizontal != 0 {
                        inputs.push(mouse(MOUSEEVENTF_HWHEEL, 0, 0, horizontal as u32));
                    }
                    if vertical != 0 {
                        inputs.push(mouse(MOUSEEVENTF_WHEEL, 0, 0, vertical as u32));
                    }
                }
                NativeEvent::SecureAttention => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "Secure attention requires the authenticated YALIS service broker",
                    ));
                }
            }
        }
        if inputs.is_empty() {
            return Ok(());
        }
        let count = u32::try_from(inputs.len())
            .map_err(|_| io::Error::other("Windows input batch limit"))?;
        // SAFETY: The initialized INPUT array remains alive throughout this
        // synchronous call. Never retry a partial/zero write or infer UIPI success.
        let inserted = unsafe { SendInput(count, inputs.as_ptr(), size_of::<INPUT>() as i32) };
        if inserted != count {
            return Err(io::Error::other(format!(
                "SendInput inserted {inserted}/{count}; batch not retried; {}",
                io::Error::last_os_error()
            )));
        }
        Ok(())
    }
}
