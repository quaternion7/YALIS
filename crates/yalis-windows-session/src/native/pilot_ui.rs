use std::{
    io,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::*, Graphics::Gdi::*, System::LibraryLoader::GetModuleHandleW,
    UI::WindowsAndMessaging::*,
};
#[derive(Default)]
struct State {
    start: bool,
    stop: bool,
}
pub struct PilotUi {
    hwnd: HWND,
    state: Box<State>,
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: State is boxed until after DestroyWindow, on this window's thread.
    unsafe {
        if msg == WM_NCCREATE {
            let create = &*(l as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
        if msg == WM_NCDESTROY {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        }
        if !pointer.is_null() {
            match msg {
                WM_COMMAND if w & 0xffff == 1 => {
                    (*pointer).start = true;
                    return 0;
                }
                WM_COMMAND if w & 0xffff == 2 => {
                    (*pointer).stop = true;
                    return 0;
                }
                WM_CLOSE => {
                    (*pointer).stop = true;
                    return 0;
                }
                _ => (),
            }
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
}
impl PilotUi {
    pub fn open() -> io::Result<Self> {
        let mut state = Box::<State>::default();
        // SAFETY: Fixed native controls, state remains owned until window teardown.
        unsafe {
            let instance = GetModuleHandleW(null());
            let class = wide("YalisPilotControl");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                hbrBackground: (COLOR_WINDOW + 1) as HBRUSH,
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(io::Error::last_os_error());
            }
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                wide("YALIS pilot: waiting for Start").as_ptr(),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                590,
                200,
                null_mut(),
                null_mut(),
                instance,
                (&mut *state as *mut State).cast(),
            );
            if hwnd.is_null() {
                return Err(io::Error::last_os_error());
            }
            let ui = Self { hwnd, state };
            let label=CreateWindowExW(0,wide("STATIC").as_ptr(),wide("Click Start when both machines are ready.\nThe initial route is Windows. Use the configured switch (F12 in this pilot).\nThe pilot stops automatically after two minutes.").as_ptr(),WS_CHILD|WS_VISIBLE,15,15,550,70,hwnd,null_mut(),instance,null());
            let start = CreateWindowExW(
                0,
                wide("BUTTON").as_ptr(),
                wide("Start pilot").as_ptr(),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP,
                15,
                100,
                160,
                32,
                hwnd,
                1usize as HMENU,
                instance,
                null(),
            );
            let stop = CreateWindowExW(
                0,
                wide("BUTTON").as_ptr(),
                wide("Stop pilot").as_ptr(),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP,
                195,
                100,
                160,
                32,
                hwnd,
                2usize as HMENU,
                instance,
                null(),
            );
            if label.is_null() || start.is_null() || stop.is_null() {
                return Err(io::Error::last_os_error());
            }
            ShowWindow(hwnd, SW_SHOWNORMAL);
            SetForegroundWindow(hwnd);
            Ok(ui)
        }
    }
    pub fn pump(&mut self) -> io::Result<()> {
        // SAFETY: Bounded dispatch on the window-owning thread, no state borrow
        // crosses dispatch. Native capture also drains this same thread queue.
        unsafe {
            let mut msg = MSG::default();
            let mut count = 0;
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.message == WM_QUIT || count >= 64 {
                    return Err(io::Error::other("Pilot UI message limit"));
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
                count += 1;
            }
        }
        Ok(())
    }
    pub fn start_requested(&self) -> bool {
        self.state.start
    }
    pub fn request_start_for_proof(&mut self) {
        self.state.start = true;
        self.title("YALIS unattended 15-second startup check");
    }
    pub fn stopped(&self) -> bool {
        self.state.stop
    }
    pub fn title(&self, text: &str) {
        // SAFETY: This is our own window/thread, so no cross-process wait.
        unsafe {
            SetWindowTextW(self.hwnd, wide(text).as_ptr());
        }
    }
}
impl Drop for PilotUi {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.hwnd);
        }
    }
}
