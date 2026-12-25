use super::*;
use std::{
    cell::RefCell,
    ptr::{null, null_mut},
    rc::Rc,
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{
        LibraryLoader::GetModuleHandleW, StationsAndDesktops::*, Threading::GetCurrentThreadId,
    },
    UI::{HiDpi::*, WindowsAndMessaging::*},
};
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}
struct Data {
    controller: Rc<RefCell<Controller>>,
    view: Option<View>,
    row: i32,
    header: i32,
    first: usize,
    rows: usize,
    font: HFONT,
    failed: bool,
    geometry_dirty: bool,
}
pub struct Popup {
    window: HWND,
    data: Box<Data>,
    controller: Rc<RefCell<Controller>>,
    shown: Option<(u64, InteractionScope)>,
    old_dpi: DPI_AWARENESS_CONTEXT,
}
fn desktop_available() -> bool {
    // SAFETY: Read names only, without switching desktops or granting access.
    unsafe {
        let input = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if input.is_null() {
            return false;
        }
        let name = |desktop: HDESK| {
            let mut text = [0u16; 128];
            let mut bytes = 0;
            if GetUserObjectInformationW(
                desktop,
                UOI_NAME,
                text.as_mut_ptr().cast(),
                (text.len() * 2) as u32,
                &mut bytes,
            ) == 0
            {
                return false;
            }
            let count = text.iter().position(|c| *c == 0).unwrap_or(text.len());
            String::from_utf16_lossy(&text[..count]).eq_ignore_ascii_case("Default")
        };
        let available = name(input) && name(GetThreadDesktop(GetCurrentThreadId()));
        CloseDesktop(input);
        available
    }
}
unsafe extern "system" fn window(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: Popup retains the boxed state until DestroyWindow has returned.
    unsafe {
        if msg == WM_NCCREATE {
            let create = &*(l as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        let data = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Data).as_mut();
        if let Some(data) = data {
            match msg {
                WM_DISPLAYCHANGE | WM_DPICHANGED => {
                    data.geometry_dirty = true;
                    return 0;
                }
                WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
                WM_ERASEBKGND => return 1,
                WM_CLOSE => {
                    data.controller.borrow_mut().cancel();
                    ShowWindow(hwnd, SW_HIDE);
                    return 0;
                }
                WM_MOUSEMOVE => {
                    let x = (l as u32 & 0xffff) as i16 as i32;
                    let y = ((l as u32 >> 16) & 0xffff) as i16 as i32;
                    if x >= 0 && y >= data.header {
                        let offset = ((y - data.header) / data.row) as usize;
                        if offset < data.rows {
                            data.controller.borrow_mut().hover(data.first + offset);
                        }
                    }
                    return 0;
                }
                WM_PAINT => {
                    let mut paint = PAINTSTRUCT::default();
                    let dc = BeginPaint(hwnd, &mut paint);
                    if dc.is_null() || !draw(hwnd, dc, data) {
                        data.failed = true;
                    }
                    EndPaint(hwnd, &paint);
                    return 0;
                }
                _ => (),
            }
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
}
unsafe fn fill(dc: HDC, rect: &RECT, color: COLORREF) -> bool {
    // SAFETY: Temporary brush is deleted after the synchronous fill.
    unsafe {
        let brush = CreateSolidBrush(color);
        if brush.is_null() {
            return false;
        }
        let ok = FillRect(dc, rect, brush);
        DeleteObject(brush);
        ok != 0
    }
}
unsafe fn text(dc: HDC, value: &str, rect: &mut RECT, color: COLORREF) {
    // SAFETY: DrawText borrows initialized UTF-16 only for this call.
    unsafe {
        let value = wide(value);
        SetTextColor(dc, color);
        DrawTextW(
            dc,
            value.as_ptr(),
            (value.len() - 1) as i32,
            rect,
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    }
}
unsafe fn draw(hwnd: HWND, dc: HDC, data: &Data) -> bool {
    // SAFETY: Paint DC/window belong to this UI thread. No input API is used.
    unsafe {
        let mut client = RECT::default();
        if GetClientRect(hwnd, &mut client) == 0 {
            return false;
        }
        if !fill(dc, &client, 0x201811) {
            return false;
        }
        SetBkMode(dc, TRANSPARENT as i32);
        let old = SelectObject(dc, data.font);
        let Some(view) = &data.view else {
            SelectObject(dc, old);
            return true;
        };
        let pad = data.row / 3;
        text(
            dc,
            if view.kind == MenuKind::Devices {
                "Switch device"
            } else {
                "Paste clipboard from"
            },
            &mut RECT {
                left: pad,
                top: 0,
                right: client.right - pad,
                bottom: data.header,
            },
            0xf0ebe6,
        );
        for (slot, (index, entry)) in view
            .entries
            .iter()
            .enumerate()
            .skip(data.first)
            .take(data.rows)
            .enumerate()
        {
            let top = data.header + slot as i32 * data.row;
            let rect = RECT {
                left: 6,
                top,
                right: client.right - 6,
                bottom: top + data.row,
            };
            if view.selected == Some(index) && !fill(dc, &rect, 0x634523) {
                SelectObject(dc, old);
                return false;
            }
            let color = if entry.ready { 0xf0ebe6 } else { 0x8a8077 };
            text(
                dc,
                &if index < 9 {
                    (index + 1).to_string()
                } else {
                    String::new()
                },
                &mut RECT {
                    left: pad,
                    top,
                    right: pad + data.row,
                    bottom: top + data.row,
                },
                color,
            );
            let current = view.focused.as_ref() == Some(&entry.target);
            let status = if current {
                "Current"
            } else if !entry.ready {
                "Unavailable"
            } else {
                ""
            };
            text(
                dc,
                &entry.label,
                &mut RECT {
                    left: pad + data.row,
                    top,
                    right: client.right - pad - data.row * 3,
                    bottom: top + data.row,
                },
                color,
            );
            text(
                dc,
                status,
                &mut RECT {
                    left: client.right - pad - data.row * 3,
                    top,
                    right: client.right - pad,
                    bottom: top + data.row,
                },
                if current { 0x70c440 } else { 0xb4a89a },
            );
        }
        text(
            dc,
            "Enter or click · 1-9 / F1-F9 · Esc cancels",
            &mut RECT {
                left: pad,
                top: data.header + data.rows as i32 * data.row,
                right: client.right - pad,
                bottom: client.bottom,
            },
            0xb4a89a,
        );
        SelectObject(dc, old);
        true
    }
}
impl Popup {
    pub fn new() -> io::Result<Self> {
        // SAFETY: Thread-local DPI context; window is a no-activate tool popup.
        unsafe {
            let old_dpi = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let instance = GetModuleHandleW(null());
            let class = wide("YalisInputSelector");
            let spec = WNDCLASSW {
                lpfnWndProc: Some(window),
                hInstance: instance,
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                lpszClassName: class.as_ptr(),
                ..Default::default()
            };
            if RegisterClassW(&spec) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                SetThreadDpiAwarenessContext(old_dpi);
                return Err(io::Error::last_os_error());
            }
            let controller = Rc::new(RefCell::new(Controller::new(broker().clone())));
            let font = CreateFontW(
                -16,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                CLEARTYPE_QUALITY as u32,
                DEFAULT_PITCH as u32,
                wide("Segoe UI").as_ptr(),
            );
            if font.is_null() {
                SetThreadDpiAwarenessContext(old_dpi);
                return Err(io::Error::last_os_error());
            }
            let mut data = Box::new(Data {
                controller: controller.clone(),
                view: None,
                row: 34,
                header: 40,
                first: 0,
                rows: 0,
                font,
                failed: false,
                geometry_dirty: false,
            });
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.as_ptr(),
                class.as_ptr(),
                WS_POPUP | WS_BORDER,
                0,
                0,
                360,
                160,
                null_mut(),
                null_mut(),
                instance,
                (&mut *data as *mut Data).cast(),
            );
            if hwnd.is_null() {
                DeleteObject(font);
                SetThreadDpiAwarenessContext(old_dpi);
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                window: hwnd,
                data,
                controller,
                shown: None,
                old_dpi,
            })
        }
    }
    fn hit(&self) -> Option<usize> {
        self.shown?;
        // SAFETY: Borrow only our live window and read the system pointer.
        unsafe {
            let mut p = POINT::default();
            if GetCursorPos(&mut p) == 0 || ScreenToClient(self.window, &mut p) == 0 {
                return None;
            }
            let mut rect = RECT::default();
            GetClientRect(self.window, &mut rect);
            if p.x < 0 || p.x >= rect.right || p.y < self.data.header {
                return None;
            }
            let offset = ((p.y - self.data.header) / self.data.row) as usize;
            (offset < self.data.rows).then_some(self.data.first + offset)
        }
    }
    pub fn pump(&mut self) -> io::Result<()> {
        if self.data.geometry_dirty {
            self.shown = None;
            self.data.view = None;
            self.data.geometry_dirty = false;
        }
        if self.data.failed {
            return Err(io::Error::other("Selector paint failed"));
        }
        if !desktop_available() {
            self.controller.borrow().available(false);
            self.controller.borrow_mut().pump(None);
            self.controller.borrow_mut().cancel();
            self.data.view = None;
            self.shown = None;
            unsafe { ShowWindow(self.window, SW_HIDE) };
            return Ok(());
        }
        self.controller.borrow().available(true);
        let hit = self.hit();
        self.controller.borrow_mut().pump(hit);
        let Some(view) = self.controller.borrow().view() else {
            unsafe { ShowWindow(self.window, SW_HIDE) };
            self.data.view = None;
            self.shown = None;
            return Ok(());
        };
        // SAFETY: Geometry/paint stays on this window's owning UI thread.
        unsafe {
            if self.shown != Some((view.id, view.scope)) {
                let mut p = POINT::default();
                GetCursorPos(&mut p);
                let monitor = MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST);
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(monitor, &mut info) == 0 {
                    return Err(io::Error::last_os_error());
                }
                if SetWindowPos(
                    self.window,
                    HWND_TOPMOST,
                    p.x,
                    p.y,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOSIZE,
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                let dpi = GetDpiForWindow(self.window).max(96);
                let scale = |v: i32| v * dpi as i32 / 96;
                self.data.row = scale(34);
                self.data.header = scale(40);
                self.data.first = 0;
                let font = CreateFontW(
                    -scale(16),
                    0,
                    0,
                    0,
                    400,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET as u32,
                    OUT_DEFAULT_PRECIS as u32,
                    CLIP_DEFAULT_PRECIS as u32,
                    CLEARTYPE_QUALITY as u32,
                    DEFAULT_PITCH as u32,
                    wide("Segoe UI").as_ptr(),
                );
                if font.is_null() {
                    return Err(io::Error::last_os_error());
                }
                DeleteObject(self.data.font);
                self.data.font = font;
                let area = info.rcWork;
                if area.right <= area.left || area.bottom <= area.top {
                    return Err(io::Error::other("Selector display area unavailable"));
                }
                let width = scale(380).min(area.right - area.left);
                self.data.rows = view.entries.len().min(
                    ((area.bottom - area.top) * 4 / 5 - self.data.header - scale(30))
                        .max(self.data.row) as usize
                        / self.data.row as usize,
                );
                let height = self.data.header + self.data.rows as i32 * self.data.row + scale(30);
                let (x, y) = if view.kind == MenuKind::Devices {
                    (
                        area.left + (area.right - area.left - width) / 2,
                        area.top + (area.bottom - area.top - height) / 2,
                    )
                } else {
                    (p.x, p.y + scale(10))
                };
                if SetWindowPos(
                    self.window,
                    HWND_TOPMOST,
                    x.clamp(area.left, (area.right - width).max(area.left)),
                    y.clamp(area.top, (area.bottom - height).max(area.top)),
                    width,
                    height,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                self.shown = Some((view.id, view.scope));
            }
            if let Some(selected) = view.selected {
                if selected < self.data.first {
                    self.data.first = selected;
                } else if selected >= self.data.first + self.data.rows {
                    self.data.first = selected + 1 - self.data.rows;
                }
            }
            if self.data.view.as_ref() != Some(&view) {
                self.data.view = Some(view);
                InvalidateRect(self.window, null(), 0);
                UpdateWindow(self.window);
            }
            if self.data.failed || IsWindowVisible(self.window) == 0 {
                return Err(io::Error::other("Selector could not be displayed"));
            }
            self.controller.borrow_mut().ready();
        }
        Ok(())
    }
}
impl Drop for Popup {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.window);
            DeleteObject(self.data.font);
            SetThreadDpiAwarenessContext(self.old_dpi);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Requires an interactive Windows desktop; creates one hidden window"]
    fn native_popup_creates_and_pumps_without_focus_change() {
        let before = unsafe { GetForegroundWindow() };
        let mut popup = Popup::new().expect("Create native selector window");
        assert_ne!(popup.window, null_mut());
        for _ in 0..3 {
            popup.pump().expect("Pump hidden selector");
        }
        assert!(broker().available());
        assert_eq!(unsafe { GetForegroundWindow() }, before);
        assert_eq!(unsafe { IsWindowVisible(popup.window) }, 0);
    }
}
