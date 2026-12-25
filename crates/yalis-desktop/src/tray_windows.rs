use super::*;
use std::{
    cell::UnsafeCell,
    io,
    ptr::{null, null_mut},
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Shell::*, WindowsAndMessaging::*},
};
fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.as_ref().encode_wide().chain(Some(0)).collect()
}
struct State {
    send: mpsc::SyncSender<Action>,
    wake: Wake,
    status: Arc<Mutex<Presentation>>,
}
const CALLBACK: u32 = WM_APP + 1;
unsafe extern "system" fn window(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let create = &*(l as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State;
        if !pointer.is_null() && msg == WM_DISPLAYCHANGE {
            let state = &*pointer;
            let _ = state.send.try_send(Action::DisplayChanged {
                width: l as u16,
                height: (l as usize >> 16) as u16,
            });
            (state.wake)();
        }
        if msg == WM_NCDESTROY {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        }
        if !pointer.is_null() && msg == CALLBACK {
            let state = &*pointer;
            if l as u32 == WM_LBUTTONUP || l as u32 == WM_LBUTTONDBLCLK {
                let _ = state.send.try_send(Action::Open);
                (state.wake)();
            }
            if l as u32 == WM_RBUTTONUP {
                let menu = CreatePopupMenu();
                AppendMenuW(menu, MF_STRING, 1, wide("Open YALIS").as_ptr());
                if let Some(disconnect) = state.status.lock().unwrap().disconnect {
                    AppendMenuW(
                        menu,
                        MF_STRING,
                        if disconnect { 3 } else { 2 },
                        wide(if disconnect { "Disconnect" } else { "Connect" }).as_ptr(),
                    );
                }
                AppendMenuW(menu, MF_SEPARATOR, 0, null());
                AppendMenuW(menu, MF_STRING, 4, wide("Quit tray").as_ptr());
                SetMenuDefaultItem(menu, 1, 0);
                let mut point = POINT::default();
                GetCursorPos(&mut point);
                SetForegroundWindow(hwnd);
                let choice = TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_RIGHTBUTTON,
                    point.x,
                    point.y,
                    0,
                    hwnd,
                    null(),
                );
                DestroyMenu(menu);
                let action = match choice {
                    1 => Some(Action::Open),
                    2 => Some(Action::Connect),
                    3 => Some(Action::Disconnect),
                    4 => Some(Action::Quit),
                    _ => None,
                };
                if let Some(action) = action {
                    let _ = state.send.try_send(action);
                    (state.wake)();
                }
            }
            return 0;
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
}
pub fn run(
    send: mpsc::SyncSender<Action>,
    wake: Wake,
    status: Arc<Mutex<Presentation>>,
    stop: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
) -> io::Result<()> {
    unsafe {
        let state = Box::new(UnsafeCell::new(State {
            send,
            wake,
            status: status.clone(),
        }));
        let class = wide("YalisTray");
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
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            wide("YALIS").as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            state.get().cast(),
        );
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let off = create_icon(0)?;
        let on = match create_icon(1) {
            Ok(icon) => icon,
            Err(error) => {
                DestroyIcon(off);
                DestroyWindow(hwnd);
                return Err(error);
            }
        };
        let focused = match create_icon(2) {
            Ok(icon) => icon,
            Err(error) => {
                DestroyIcon(off);
                DestroyIcon(on);
                DestroyWindow(hwnd);
                return Err(error);
            }
        };
        let icons = [off, on, focused];
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: CALLBACK,
            hIcon: icons[0],
            ..Default::default()
        };
        data.szTip[0..5].copy_from_slice(&wide("YALIS")[0..5]);
        if Shell_NotifyIconW(NIM_ADD, &data) == 0 {
            for icon in icons {
                DestroyIcon(icon);
            }
            DestroyWindow(hwnd);
            return Err(io::Error::last_os_error());
        }
        ready.store(true, Ordering::Release);
        let mut popup = crate::popup::Popup::new().ok();
        let mut retry_popup = std::time::Instant::now();
        let mut last = Presentation::default();
        while !stop.load(Ordering::Acquire) {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            if let Some(active) = &mut popup
                && active.pump().is_err()
            {
                popup = None;
                retry_popup = std::time::Instant::now() + Duration::from_secs(1);
            }
            if popup.is_none() && std::time::Instant::now() >= retry_popup {
                popup = crate::popup::Popup::new().ok();
                retry_popup = std::time::Instant::now() + Duration::from_secs(1);
            }
            let current = status.lock().unwrap().clone();
            if current != last {
                data.hIcon = icons[current.icon_state()];
                data.szTip.fill(0);
                for (i, c) in current.title.encode_utf16().take(127).enumerate() {
                    data.szTip[i] = c;
                }
                Shell_NotifyIconW(NIM_MODIFY, &data);
                last = current;
            }
            thread::sleep(Duration::from_millis(10));
        }
        ready.store(false, Ordering::Release);
        Shell_NotifyIconW(NIM_DELETE, &data);
        for icon in icons {
            DestroyIcon(icon);
        }
        DestroyWindow(hwnd);
        Ok(())
    }
}

fn create_icon(state: usize) -> io::Result<HICON> {
    let image = super::icon(state);
    let pixels: Vec<u8> = image
        .pixels()
        .flat_map(|p| {
            let [r, g, b, a] = p.0;
            let premultiply = |c: u8| (u16::from(c) * u16::from(a) / 255) as u8;
            [premultiply(b), premultiply(g), premultiply(r), a]
        })
        .collect();
    // SAFETY: Top-down 32-bit DIB with exactly 24*24 initialized BGRA pixels.
    // CreateIconIndirect copies both bitmaps; all temporary GDI handles close.
    unsafe {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: 24,
                biHeight: -24,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = null_mut();
        let color = CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if color.is_null() {
            return Err(io::Error::last_os_error());
        }
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast(), pixels.len());
        let mask_bits = [0_u8; 24 * 4];
        let mask = CreateBitmap(24, 24, 1, 1, mask_bits.as_ptr().cast());
        if mask.is_null() {
            DeleteObject(color);
            return Err(io::Error::last_os_error());
        }
        let icon = CreateIconIndirect(&ICONINFO {
            fIcon: 1,
            hbmMask: mask,
            hbmColor: color,
            ..Default::default()
        });
        DeleteObject(color);
        DeleteObject(mask);
        if icon.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(icon)
        }
    }
}
