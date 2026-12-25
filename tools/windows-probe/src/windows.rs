//! The only module permitted to use unsafe FFI in this development tool.
//! All HWND state lives on the message-loop thread. No callback borrows the
//! state across a Win32 call that may reenter the window procedure.

use serde::Serialize;
use std::{
    ffi::c_void,
    io,
    ptr::{null, null_mut},
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::{COLOR_WINDOW, HBRUSH},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE},
        WindowsAndMessaging::*,
    },
};
use yalis_windows_probe::{End, OBSERVATION_LIMIT_MS, RepeatAudit};

#[derive(Serialize)]
struct Settings {
    keyboard_delay_setting: u32,
    keyboard_speed_setting: u32,
}

fn settings() -> io::Result<Settings> {
    let mut delay = 0_u32;
    let mut speed = 0_u32;
    // SAFETY: Each API writes a u32 into valid live storage. GET actions only;
    // no settings, keyboard state, input capture, or window focus are changed.
    unsafe {
        if SystemParametersInfoW(SPI_GETKEYBOARDDELAY, 0, (&mut delay as *mut u32).cast(), 0) == 0
            || SystemParametersInfoW(SPI_GETKEYBOARDSPEED, 0, (&mut speed as *mut u32).cast(), 0)
                == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(Settings {
        keyboard_delay_setting: delay,
        keyboard_speed_setting: speed,
    })
}

struct State {
    started: Instant,
    audit: RepeatAudit,
    end: Option<End>,
    focused: bool,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Pure state handling; no calls that might reenter this procedure.
fn handle(state: &mut State, message: u32, key: WPARAM, flags: LPARAM) -> bool {
    let elapsed = state.started.elapsed().as_millis() as u64;
    match message {
        WM_SETFOCUS => {
            state.focused = true;
        }
        WM_KILLFOCUS if state.focused => {
            state.end.get_or_insert(End::FocusLost);
            return true;
        }
        WM_KEYDOWN | WM_SYSKEYDOWN if key == usize::from(VK_ESCAPE) => {
            state.end.get_or_insert(End::Escape);
            return true;
        }
        WM_KEYDOWN | WM_SYSKEYDOWN if key == 0x41 => state.audit.down(flags as u32, elapsed),
        WM_KEYUP | WM_SYSKEYUP if key == 0x41 => {
            state.audit.up(flags as u32, elapsed);
            state.end.get_or_insert(End::Released);
            return true;
        }
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => state.audit.unrelated_messages += 1,
        WM_TIMER => {
            state.end.get_or_insert(End::TimedOut);
            return true;
        }
        WM_CLOSE => {
            state.end.get_or_insert(End::Closed);
            return true;
        }
        _ => {}
    }
    false
}

unsafe extern "system" fn procedure(
    hwnd: HWND,
    message: u32,
    key: WPARAM,
    flags: LPARAM,
) -> LRESULT {
    // SAFETY: Windows calls this ABI on the creating thread. The Box<State>
    // remains alive until the message loop has ended and the HWND is destroyed.
    unsafe {
        if message == WM_NCCREATE {
            let create = &*(flags as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        if message == WM_NCDESTROY {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            return DefWindowProcW(hwnd, message, key, flags);
        }
        if message == WM_DESTROY {
            PostQuitMessage(0);
            return 0;
        }
        let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
        let close = !pointer.is_null() && handle(&mut *pointer, message, key, flags);
        // handle's exclusive borrow ends before any potentially reentrant call.
        if close {
            DestroyWindow(hwnd);
            return 0;
        }
        if matches!(message, WM_KEYDOWN | WM_KEYUP | WM_CHAR) {
            return 0;
        }
        DefWindowProcW(hwnd, message, key, flags)
    }
}

fn observe(settings: Settings) -> Result<(), Box<dyn std::error::Error>> {
    let class = wide("YalisRepeatObserver");
    let title = wide("YALIS repeat observer: hold A for one second, then release");
    let text = wide(
        "Hold A for about one second, then release it.\nThe window closes on release, Escape, loss of focus, or after 15 seconds.\nThis developer probe prints aggregate counts only.",
    );
    let label = wide("STATIC");
    let mut state = Box::new(State {
        started: Instant::now(),
        audit: RepeatAudit::default(),
        end: None,
        focused: false,
    });
    // SAFETY: All strings are NUL-terminated and live through creation. Native
    // state is owned by this thread; window destruction precedes freeing it.
    unsafe {
        if GetAsyncKeyState(0x41) < 0 {
            return Err("release A before starting the observer".into());
        }
        let instance = GetModuleHandleW(null());
        if instance.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let wc = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: (COLOR_WINDOW + 1) as HBRUSH,
            ..std::mem::zeroed()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            700,
            200,
            null_mut(),
            null_mut(),
            instance,
            (&mut *state as *mut State).cast::<c_void>(),
        );
        if hwnd.is_null() {
            let error = io::Error::last_os_error();
            UnregisterClassW(class.as_ptr(), instance);
            return Err(error.into());
        }
        CreateWindowExW(
            0,
            label.as_ptr(),
            text.as_ptr(),
            WS_CHILD | WS_VISIBLE,
            15,
            20,
            650,
            100,
            hwnd,
            null_mut(),
            instance,
            null(),
        );
        if SetTimer(hwnd, 1, OBSERVATION_LIMIT_MS as u32, None) == 0 {
            let error = io::Error::last_os_error();
            DestroyWindow(hwnd);
            UnregisterClassW(class.as_ptr(), instance);
            return Err(error.into());
        }
        ShowWindow(hwnd, SW_SHOWNORMAL);
        SetForegroundWindow(hwnd);
        let mut message = std::mem::zeroed();
        loop {
            let result = GetMessageW(&mut message, null_mut(), 0, 0);
            if result <= 0 {
                if result < 0 {
                    state.end.get_or_insert(End::MessageLoopError);
                }
                break;
            }
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        if IsWindow(hwnd) != 0 {
            DestroyWindow(hwnd);
        }
        UnregisterClassW(class.as_ptr(), instance);
    }
    #[derive(Serialize)]
    struct Observation<'a> {
        kind: &'static str,
        settings: Settings,
        end: End,
        audit: &'a RepeatAudit,
        balanced_hold: bool,
        native_origin_attested: bool,
    }
    let report = Observation {
        kind: "focused_repeat_observation",
        settings,
        end: state.end.unwrap_or(End::Closed),
        audit: &state.audit,
        balanced_hold: state.audit.balanced_hold(),
        native_origin_attested: false,
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

pub fn run(interactive: bool) -> Result<(), Box<dyn std::error::Error>> {
    let settings = settings()?;
    if interactive {
        return observe(settings);
    }
    #[derive(Serialize)]
    struct Info {
        kind: &'static str,
        read_only: bool,
        settings: Settings,
        backend_verified: bool,
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&Info {
            kind: "windows_keyboard_settings",
            read_only: true,
            settings,
            backend_verified: false,
        })?
    );
    Ok(())
}
