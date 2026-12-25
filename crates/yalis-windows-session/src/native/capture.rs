use crate::{CaptureBuffer, Captured, raw_key_code};
use std::{
    cell::{Cell, UnsafeCell},
    io,
    marker::PhantomData,
    mem::size_of,
    ptr::{null, null_mut},
    rc::Rc,
    sync::mpsc::{SyncSender, sync_channel},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{
        LibraryLoader::GetModuleHandleW, StationsAndDesktops::*, SystemInformation::GetTickCount64,
        Threading::GetCurrentThreadId,
    },
    UI::{Input::*, WindowsAndMessaging::*},
};
use yalis_core::{MAX_RECORDS, OWNER_STALL_MS};
use yalis_windows_input::INJECTION_MARKER;

thread_local! {static GATE:Cell<(bool,u64,bool)>=const{Cell::new((false,0,false))};}
thread_local! {static ACTIVE_RAW:Cell<(u64,u64)>=const{Cell::new((0,0))};}
thread_local! {static ABSOLUTE_PACKETS: Cell<u64> = const { Cell::new(0) };}

// Sandbox, remote desktops and tablets can report positions instead of deltas.
// Discard only the coordinates. The packet can still release a held button.
fn relative_motion(mouse: &RAWMOUSE) -> (i32, i32) {
    if mouse.usFlags & MOUSE_MOVE_ABSOLUTE != 0 {
        ABSOLUTE_PACKETS.with(|count| count.set(count.get().saturating_add(1)));
        (0, 0)
    } else {
        (mouse.lLastX, mouse.lLastY)
    }
}

pub(super) fn suppress() -> bool {
    GATE.with(|gate| {
        let (enabled, deadline, failed) = gate.get();
        // SAFETY: Read-only uptime, callable from an input hook.
        if enabled && unsafe { GetTickCount64() } >= deadline {
            gate.set((false, 0, true));
            false
        } else {
            enabled && !failed
        }
    })
}
pub(super) fn gate_failed() {
    GATE.with(|gate| gate.set((false, 0, true)));
}
fn renew_gate(now: u64) -> io::Result<()> {
    GATE.with(|gate| {
        let (enabled, deadline, failed) = gate.get();
        if failed || enabled && now >= deadline {
            gate.set((false, 0, true));
            return Err(io::Error::other(
                "Capture cycle expired; stale hooks cannot be rearmed",
            ));
        }
        gate.set((true, now.saturating_add(OWNER_STALL_MS), false));
        Ok(())
    })
}
fn raw(raw: &RAWINPUT, buffer: &mut CaptureBuffer) -> io::Result<()> {
    let device = raw.header.hDevice as usize as u64;
    if device == 0 {
        return Ok(());
    } // synthetic input has no physical owner
    let map = |_| io::Error::other("Raw Input capture lost or unsupported input");
    // SAFETY: Union member selected from the copied native header's type.
    unsafe {
        match raw.header.dwType {
            RIM_TYPEKEYBOARD => {
                let key = raw.data.keyboard;
                if key.ExtraInformation as usize == INJECTION_MARKER || key.VKey == 255 {
                    return Ok(());
                }
                let code = match raw_key_code(key.MakeCode, key.Flags, key.VKey) {
                    Ok(Some(code)) if yalis_windows_input::windows_to_hid(code).is_some() => code,
                    Ok(None) => return Ok(()),
                    _ => {
                        super::hooks::unsupported_raw_key(key.MakeCode, key.Flags, key.VKey);
                        return Ok(());
                    }
                };
                buffer.key(device, code, key.Flags & 1 == 0).map_err(map)?;
            }
            RIM_TYPEMOUSE => {
                let mouse = raw.data.mouse;
                if mouse.ulExtraInformation as usize == INJECTION_MARKER {
                    return Ok(());
                }
                let (x, y) = relative_motion(&mouse);
                if x != 0 || y != 0 {
                    buffer.motion(device, x, y).map_err(map)?;
                }
                let flags = mouse.Anonymous.Anonymous.usButtonFlags;
                for (button, down, up) in [
                    (1, 1, 2),
                    (2, 4, 8),
                    (3, 16, 32),
                    (4, 64, 128),
                    (5, 256, 512),
                ] {
                    if flags & down != 0 {
                        buffer.button(device, button, true).map_err(map)?;
                    }
                    if flags & up != 0 {
                        buffer.button(device, button, false).map_err(map)?;
                    }
                }
                if flags & 0xc00 == 0xc00 {
                    return Err(io::Error::other("Ambiguous combined raw wheel packet"));
                }
                let value = i32::from(mouse.Anonymous.Anonymous.usButtonData as i16);
                if flags & 0x400 != 0 {
                    buffer.wheel(device, 0, value).map_err(map)?;
                }
                if flags & 0x800 != 0 {
                    buffer.wheel(device, value, 0).map_err(map)?;
                }
            }
            _ => return Err(io::Error::other("Unexpected Raw Input device class")),
        }
    }
    Ok(())
}
unsafe extern "system" fn window(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: Box<UnsafeCell<CaptureBuffer>> lives through DestroyWindow on this thread.
    // Native reads happen before borrowing it; no mutable borrow crosses a call
    // capable of re-entering this window procedure.
    unsafe {
        if msg == WM_NCCREATE {
            let create = &*(l as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CaptureBuffer;
        if msg == WM_NCDESTROY {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        }
        if !pointer.is_null() && msg == WM_INPUT {
            let mut data = RAWINPUT::default();
            let mut size = size_of::<RAWINPUT>() as u32;
            let count = GetRawInputData(
                l as HRAWINPUT,
                RID_INPUT,
                (&mut data as *mut RAWINPUT).cast(),
                &mut size,
                size_of::<RAWINPUTHEADER>() as u32,
            );
            if count != u32::MAX
                && data.header.hDevice as usize != 0
                && GATE.with(|gate| gate.get().0)
            {
                ACTIVE_RAW.with(|counts| {
                    let (keyboard, mouse) = counts.get();
                    counts.set(match data.header.dwType {
                        RIM_TYPEKEYBOARD
                            if data.data.keyboard.ExtraInformation as usize != INJECTION_MARKER =>
                        {
                            (keyboard.saturating_add(1), mouse)
                        }
                        RIM_TYPEMOUSE
                            if data.data.mouse.ulExtraInformation as usize != INJECTION_MARKER =>
                        {
                            (keyboard, mouse.saturating_add(1))
                        }
                        _ => (keyboard, mouse),
                    });
                });
                if data.header.dwType == RIM_TYPEMOUSE
                    && data.data.mouse.ulExtraInformation as usize != INJECTION_MARKER
                {
                    let mouse = data.data.mouse;
                    let (x, y) = relative_motion(&mouse);
                    super::hooks::raw_mouse(
                        x,
                        y,
                        mouse.Anonymous.Anonymous.usButtonFlags,
                        mouse.Anonymous.Anonymous.usButtonData as i16 as i32,
                    );
                }
            }
            if count == u32::MAX
                || count < size_of::<RAWINPUTHEADER>() as u32
                || size > size_of::<RAWINPUT>() as u32
                || (!GATE.with(|gate| gate.get().0) && raw(&data, &mut *pointer).is_err())
            {
                (*pointer).fail();
                GATE.with(|g| g.set((false, 0, true)));
            }
        }
        if !pointer.is_null()
            && msg == WM_INPUT_DEVICE_CHANGE
            && w == GIDC_REMOVAL as usize
            && ((*pointer).held_count() != 0 || (*pointer).removed(l as u64).is_err())
        {
            GATE.with(|g| g.set((false, 0, true)));
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
}

pub fn input_desktop_name() -> io::Result<String> {
    // SAFETY: Scoped desktop handle, fixed bounded UTF-16 output storage.
    unsafe {
        let desktop = OpenInputDesktop(0, false as i32, DESKTOP_READOBJECTS);
        if desktop.is_null() {
            return Err(io::Error::last_os_error());
        }
        let result = desktop_name(desktop);
        CloseDesktop(desktop);
        result
    }
}
fn desktop_name(desktop: HDESK) -> io::Result<String> {
    let mut name = [0u16; 256];
    let mut needed = 0;
    // SAFETY: The handle is borrowed and output buffer is correctly sized.
    if unsafe {
        GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            (name.len() * 2) as u32,
            &mut needed,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    String::from_utf16(&name[..name.iter().position(|c| *c == 0).unwrap_or(name.len())])
        .map_err(io::Error::other)
}

pub fn validate_input_desktop() -> io::Result<()> {
    // SAFETY: Read-only query of the calling thread's borrowed desktop handle.
    let current = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
    if desktop_name(current)? != input_desktop_name()? {
        return Err(io::Error::other(
            "Helper is not on the active input desktop",
        ));
    }
    Ok(())
}

pub struct WindowsCapture {
    hwnd: HWND,
    keyboard: HHOOK,
    mouse: HHOOK,
    buffer: Box<UnsafeCell<CaptureBuffer>>,
    hooks: Box<UnsafeCell<super::hooks::HookQueue>>,
    desktop: String,
    diagnostics: Option<SyncSender<String>>,
    _thread_bound: PhantomData<Rc<()>>,
}
impl WindowsCapture {
    fn diagnostics() -> Option<SyncSender<String>> {
        let executable = std::env::current_exe().ok()?;
        let directory = crate::cleanup::helper_directory(&executable).ok()?;
        if !directory.is_dir() {
            return None;
        }
        let log = yalis_service::EventLog::new(&directory.join("logs"), "capture").ok()?;
        let (sender, receiver) = sync_channel::<String>(32);
        std::thread::Builder::new()
            .name("capture-diagnostics".into())
            .spawn(move || {
                while let Ok(warning) = receiver.recv() {
                    log.event("unsupported_input", warning);
                }
            })
            .ok()?;
        Some(sender)
    }
    /// Opens passive Raw Input observation and an ordered hook queue. Delivery remains local
    /// until explicitly armed by the native routing loop, never by a network callback.
    pub fn open() -> io::Result<Self> {
        if !super::hooks::HookQueue::available() {
            return Err(io::Error::other("One capture owner per thread"));
        }
        let desktop = input_desktop_name()?;
        // SAFETY: Read-only thread/desktop queries, then creation on this thread.
        unsafe {
            if desktop_name(GetThreadDesktop(GetCurrentThreadId()))? != desktop {
                return Err(io::Error::other(
                    "Capture thread is not on the input desktop",
                ));
            }
            let class: Vec<u16> = "YalisRawCapture".encode_utf16().chain(Some(0)).collect();
            let instance = GetModuleHandleW(null());
            let wc = WNDCLASSW {
                lpfnWndProc: Some(window),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(io::Error::last_os_error());
            }
            let buffer = Box::new(UnsafeCell::new(CaptureBuffer::default()));
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                class.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                instance,
                buffer.get().cast(),
            );
            if hwnd.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut capture = Self {
                hwnd,
                keyboard: null_mut(),
                mouse: null_mut(),
                buffer,
                hooks: Box::new(UnsafeCell::new(super::hooks::HookQueue::new())),
                desktop,
                diagnostics: Self::diagnostics(),
                _thread_bound: PhantomData,
            };
            let devices = [
                RAWINPUTDEVICE {
                    usUsagePage: 1,
                    usUsage: 6,
                    dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
                    hwndTarget: hwnd,
                },
                RAWINPUTDEVICE {
                    usUsagePage: 1,
                    usUsage: 2,
                    dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
                    hwndTarget: hwnd,
                },
            ];
            if RegisterRawInputDevices(devices.as_ptr(), 2, size_of::<RAWINPUTDEVICE>() as u32) == 0
            {
                return Err(io::Error::last_os_error());
            }
            (&mut *capture.hooks.get()).bind()?;
            capture.keyboard =
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(super::hooks::keyboard), instance, 0);
            capture.mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(super::hooks::mouse), instance, 0);
            if capture.keyboard.is_null() || capture.mouse.is_null() {
                return Err(io::Error::last_os_error());
            }
            GATE.with(|g| g.set((false, 0, false)));
            ACTIVE_RAW.with(|counts| counts.set((0, 0)));
            ABSOLUTE_PACKETS.with(|count| count.set(0));
            Ok(capture)
        }
    }
    pub fn suppress_for_cycle(&mut self) -> io::Result<()> {
        if unsafe { (&*self.buffer.get()).is_failed() } || GATE.with(|g| g.get().2) {
            return Err(io::Error::other("Capture gate failed"));
        }
        if !GATE.with(|g| g.get().0) && unsafe { (&*self.buffer.get()).held_count() } != 0 {
            return Err(io::Error::other(
                "Release physical input before adopting capture",
            ));
        }
        // SAFETY: Read-only uptime. Only this live, drained input loop may arm it.
        renew_gate(unsafe { GetTickCount64() })
    }
    pub fn switch_binding(&mut self, binding: Vec<yalis_windows_input::KeyCode>) {
        // SAFETY: Owner thread, outside callbacks or a native call.
        unsafe {
            (&mut *self.hooks.get()).switch_binding(binding);
        }
    }
    pub fn begin_edge(&mut self) -> bool {
        // SAFETY: Owner thread, outside callbacks, no native call/reentry.
        unsafe { (&mut *self.hooks.get()).begin_edge() }
    }
    pub fn local_mouse(&mut self, local: bool) {
        // SAFETY: Owner thread, outside callbacks or a native call.
        unsafe {
            (&mut *self.hooks.get()).local_mouse(local);
        }
    }
    pub fn drained(&self) -> bool {
        // SAFETY: Owner thread, outside callbacks.
        unsafe { (&*self.hooks.get()).drained() }
    }
    pub fn local_delivery(&mut self) {
        GATE.with(|g| g.set((false, 0, false)));
    }
    pub fn pump(&mut self) -> io::Result<Vec<Captured>> {
        let expired = GATE.with(|g| {
            let (armed, deadline, _) = g.get();
            armed && unsafe { GetTickCount64() } >= deadline
        });
        if expired {
            // SAFETY: Exclusive access on the owner thread, outside callbacks.
            unsafe {
                (&mut *self.buffer.get()).fail();
            }
            self.local_delivery();
            return Err(io::Error::other(
                "Capture cycle expired; stale hooks cannot be rearmed",
            ));
        }
        if input_desktop_name()? != self.desktop {
            self.local_delivery();
            return Err(io::Error::other(
                "Input desktop changed; route must close before helper replacement",
            ));
        }
        // SAFETY: Bounded dispatch on the creating thread; no state borrow lives
        // across DispatchMessageW. Window callbacks only append normalized data.
        unsafe {
            let mut message = MSG::default();
            let mut count = 0;
            while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                if message.message == WM_QUIT || count >= MAX_RECORDS {
                    (&mut *self.buffer.get()).fail();
                    break;
                }
                TranslateMessage(&message);
                DispatchMessageW(&message);
                count += 1;
            }
        }
        // SAFETY: Normalize outside message dispatch. UnsafeCell keeps callback
        // state interior-mutable without a mutable borrow across reentrant FFI.
        unsafe {
            (&mut *self.hooks.get()).drain(&mut *self.buffer.get())?;
        }
        // File writes never run in callbacks or on the capture/guardian loop.
        // Diagnostic backpressure must not revoke otherwise valid input.
        for warning in unsafe { (&mut *self.hooks.get()).warnings() } {
            if let Some(sender) = &self.diagnostics {
                let _ = sender.try_send(warning);
            }
        }
        if unsafe { (&*self.buffer.get()).is_failed() } || GATE.with(|g| g.get().2) {
            self.local_delivery();
            return Err(io::Error::other("Raw capture or suppression lease failed"));
        }
        // SAFETY: No callback can run during this allocation-only drain.
        Ok(unsafe { (&mut *self.buffer.get()).drain().collect() })
    }
}
impl Drop for WindowsCapture {
    fn drop(&mut self) {
        self.local_delivery();
        if let Ok(executable) = std::env::current_exe()
            && let Ok(directory) = crate::cleanup::helper_directory(&executable)
        {
            if directory.is_dir()
                && let Ok(log) = yalis_service::EventLog::new(&directory.join("logs"), "capture")
            {
                let (keyboard, mouse) = ACTIVE_RAW.with(Cell::get);
                let absolute = ABSOLUTE_PACKETS.with(Cell::get);
                // SAFETY: The owner is shutting down outside native callbacks.
                let motion = unsafe { (&*self.hooks.get()).summary() };
                log.event(
                    "capture_summary",
                    format!(
                        "active_raw_keyboard_packets={keyboard}; active_raw_mouse_packets={mouse}; absolute_packets={absolute}; {motion}"
                    ),
                );
            }
        }
        // SAFETY: Unbind the exact live box before removing native hooks.
        unsafe {
            (&*self.hooks.get()).unbind();
        }
        // SAFETY: Release resources on their owning thread before dropping the box.
        unsafe {
            if !self.keyboard.is_null() {
                UnhookWindowsHookEx(self.keyboard);
            }
            if !self.mouse.is_null() {
                UnhookWindowsHookEx(self.mouse);
            }
            let devices = [
                RAWINPUTDEVICE {
                    usUsagePage: 1,
                    usUsage: 6,
                    dwFlags: RIDEV_REMOVE,
                    hwndTarget: null_mut(),
                },
                RAWINPUTDEVICE {
                    usUsagePage: 1,
                    usUsage: 2,
                    dwFlags: RIDEV_REMOVE,
                    hwndTarget: null_mut(),
                },
            ];
            RegisterRawInputDevices(devices.as_ptr(), 2, size_of::<RAWINPUTDEVICE>() as u32);
            DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn absolute_reports_preserve_buttons_and_wheel_without_inventing_motion() {
        use yalis_core::Input;
        use yalis_runtime::PhysicalInput;

        let mut input = RAWINPUT::default();
        input.header.dwType = RIM_TYPEMOUSE;
        input.header.hDevice = 1usize as _;
        let mut buffer = CaptureBuffer::default();
        let mut mouse = RAWMOUSE {
            usFlags: MOUSE_MOVE_ABSOLUTE | MOUSE_VIRTUAL_DESKTOP,
            lLastX: 50000,
            lLastY: 31000,
            ..Default::default()
        };
        for flags in [1, 0, 2, 0x400] {
            mouse.Anonymous.Anonymous = RAWMOUSE_0_0 {
                usButtonFlags: flags,
                usButtonData: 120,
            };
            input.data.mouse = mouse;
            raw(&input, &mut buffer).unwrap();
        }
        assert_eq!(buffer.held_count(), 0);
        assert!(!buffer.is_failed());
        assert_eq!(
            buffer.drain().map(|event| event.input).collect::<Vec<_>>(),
            [
                PhysicalInput::Down(Input::Button(1)),
                PhysicalInput::Up(Input::Button(1)),
                PhysicalInput::Wheel {
                    horizontal: 0,
                    vertical: 120
                }
            ]
        );
        mouse.usFlags = 0;
        assert_eq!(relative_motion(&mouse), (50000, 31000));
    }

    #[test]
    fn a_late_backend_return_cannot_rearm_expired_capture() {
        GATE.with(|gate| gate.set((true, 80, false)));
        assert!(renew_gate(80).is_err());
        assert!(renew_gate(81).is_err());
        assert_eq!(GATE.with(Cell::get), (false, 0, true));
        GATE.with(|gate| gate.set((false, 0, false)));
        renew_gate(100).unwrap();
        assert_eq!(GATE.with(Cell::get), (true, 100 + OWNER_STALL_MS, false));
        GATE.with(|gate| gate.set((false, 0, false)));
    }

    #[test]
    #[ignore = "Native cursor warps with restoration; authorized capture regression only"]
    fn cursor_warp_capture_stays_usable() {
        let mut origin = POINT::default();
        assert_ne!(unsafe { GetCursorPos(&mut origin) }, 0);
        struct Restore(POINT);
        impl Drop for Restore {
            fn drop(&mut self) {
                unsafe {
                    SetCursorPos(self.0.x, self.0.y);
                }
            }
        }
        let _restore = Restore(origin);
        let mut capture = WindowsCapture::open().unwrap();
        capture.pump().unwrap();
        capture.suppress_for_cycle().unwrap();
        capture.local_mouse(false);
        assert_ne!(unsafe { SetCursorPos(origin.x + 1, origin.y) }, 0);
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(160) {
            capture.pump().unwrap();
            capture.suppress_for_cycle().unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
