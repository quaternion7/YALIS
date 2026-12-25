//! F12 is reserved by RegisterHotKey. Observe only YALIS-marked destination
//! keyboard events on a dedicated message thread; never block its callback.
use super::{Modifier, Position};
use std::{
    cell::Cell,
    io,
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use yalis_service::SwitchKey;
struct Shortcut {
    binding: AtomicU32,
    focused: AtomicBool,
    pressed: AtomicBool,
    held: AtomicBool,
    stop: AtomicBool,
}
struct Callback {
    shared: Arc<Shortcut>,
    consumed: Cell<[u64; 4]>,
}
impl Callback {
    fn key(&self, event: &KBDLLHOOKSTRUCT, mods: u32) -> bool {
        if event.vkCode >= 256 || event.dwExtraInfo != yalis_windows_input::INJECTION_MARKER {
            return false;
        }
        let index = event.vkCode as usize / 64;
        let bit = 1u64 << (event.vkCode % 64);
        let mut consumed = self.consumed.get();
        if event.flags & LLKHF_UP != 0 {
            let blocked = consumed[index] & bit != 0;
            consumed[index] &= !bit;
            self.consumed.set(consumed);
            self.shared
                .held
                .store(consumed.iter().any(|bits| *bits != 0), Ordering::Release);
            return blocked;
        }
        let binding = self.shared.binding.load(Ordering::Acquire);
        if self.shared.focused.load(Ordering::Acquire)
            && event.vkCode == binding & 0xffff
            && mods == binding >> 16
        {
            if consumed[index] & bit == 0 {
                self.shared.pressed.store(true, Ordering::Release);
            }
            consumed[index] |= bit;
            self.consumed.set(consumed);
            self.shared.held.store(true, Ordering::Release);
            return true;
        }
        // Keep consuming repeats of a shortcut whose modifiers were
        // released first; its original destination never received Down.
        consumed[index] & bit != 0
    }
}
thread_local! {static CALLBACK:Cell<*const Callback>=const{Cell::new(null())};}
fn modifiers() -> u32 {
    // SAFETY: Read-only state. The callback runs on the ordinary input desktop.
    unsafe {
        u32::from(GetAsyncKeyState(VK_CONTROL as i32) < 0) * MOD_CONTROL
            | u32::from(GetAsyncKeyState(VK_SHIFT as i32) < 0) * MOD_SHIFT
            | u32::from(GetAsyncKeyState(VK_MENU as i32) < 0) * MOD_ALT
            | u32::from(
                GetAsyncKeyState(VK_LWIN as i32) < 0 || GetAsyncKeyState(VK_RWIN as i32) < 0,
            ) * MOD_WIN
    }
}
unsafe extern "system" fn keyboard(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: Windows supplies a KBDLLHOOKSTRUCT for HC_ACTION. The dedicated
    // thread owns the TLS context until UnhookWindowsHookEx has completed.
    unsafe {
        if code == HC_ACTION as i32 {
            let event = &*(l as *const KBDLLHOOKSTRUCT);
            if event.dwExtraInfo != yalis_windows_input::INJECTION_MARKER {
                return CallNextHookEx(null_mut(), code, w, l);
            }
            let blocked = CALLBACK.with(|slot| {
                slot.get()
                    .as_ref()
                    .is_some_and(|context| context.key(event, modifiers()))
            });
            if blocked {
                return 1;
            }
        }
        CallNextHookEx(null_mut(), code, w, l)
    }
}
pub struct Desktop {
    shortcut: Arc<Shortcut>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Desktop {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            shortcut: Arc::new(Shortcut {
                binding: AtomicU32::new(0),
                focused: AtomicBool::new(false),
                pressed: AtomicBool::new(false),
                held: AtomicBool::new(false),
                stop: AtomicBool::new(false),
            }),
            thread: None,
        })
    }
    pub fn disable_shortcut(&mut self) -> io::Result<()> {
        self.shortcut.focused.store(false, Ordering::Release);
        if self.thread.is_some() {
            *self = Self::new()?;
        }
        Ok(())
    }
    fn with_hook() -> io::Result<Self> {
        let shortcut = Arc::new(Shortcut {
            binding: AtomicU32::new(0),
            focused: AtomicBool::new(false),
            pressed: AtomicBool::new(false),
            held: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        });
        let shared = shortcut.clone();
        let (ready, received) = mpsc::sync_channel(1);
        let thread = thread::spawn(move || {
            let context = Callback {
                shared,
                consumed: Cell::new([0; 4]),
            };
            CALLBACK.with(|slot| slot.set(&context));
            // SAFETY: Static callback and live module. Context stays on this
            // thread's stack through unhook; callbacks allocate and lock nothing.
            let hook = unsafe {
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), GetModuleHandleW(null()), 0)
            };
            if hook.is_null() {
                let _ = ready.send(Err(io::Error::last_os_error()));
                CALLBACK.with(|slot| slot.set(null()));
                return;
            }
            if ready.send(Ok(())).is_ok() {
                while !context.shared.stop.load(Ordering::Acquire) {
                    let mut message = MSG::default();
                    while unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } != 0 {
                        unsafe {
                            TranslateMessage(&message);
                            DispatchMessageW(&message);
                        }
                    }
                    // Wake immediately for sent hook callbacks; a polling Sleep
                    // would add a scheduler tick to ordinary keyboard delivery.
                    unsafe {
                        MsgWaitForMultipleObjectsEx(
                            0,
                            null(),
                            50,
                            QS_ALLINPUT,
                            MWMO_INPUTAVAILABLE,
                        );
                    }
                }
            }
            unsafe {
                UnhookWindowsHookEx(hook);
            }
            CALLBACK.with(|slot| slot.set(null()));
        });
        match received.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(())) => Ok(Self {
                shortcut,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                shortcut.stop.store(true, Ordering::Release);
                Err(e)
            }
            Err(e) => {
                shortcut.stop.store(true, Ordering::Release);
                Err(io::Error::other(e))
            }
        }
    }
    pub fn focused(&self, focused: bool) {
        self.shortcut.focused.store(focused, Ordering::Release);
    }
    pub fn shortcut(&mut self, keys: &[SwitchKey]) -> io::Result<()> {
        let mut mods = 0;
        let mut vk = 0;
        for key in keys {
            match key.usage {
                0xe0 | 0xe4 => mods |= MOD_CONTROL,
                0xe1 | 0xe5 => mods |= MOD_SHIFT,
                0xe2 | 0xe6 => mods |= MOD_ALT,
                0xe3 | 0xe7 => mods |= MOD_WIN,
                _ => {
                    let native = yalis_windows_input::hid_to_windows((*key).into())
                        .ok_or_else(|| io::Error::other("Unsupported paste shortcut"))?;
                    vk = match native {
                        yalis_windows_input::KeyCode::Virtual(v) => u32::from(v),
                        yalis_windows_input::KeyCode::Scan { code, extended } => {
                            // SAFETY: Read-only physical scan-code mapping.
                            unsafe {
                                MapVirtualKeyW(
                                    u32::from(code) | if extended { 0xe000 } else { 0 },
                                    MAPVK_VSC_TO_VK_EX,
                                )
                            }
                        }
                    };
                }
            }
        }
        if vk == 0 {
            return Err(io::Error::other("Unsupported paste shortcut"));
        }
        if self.thread.is_none() {
            *self = Self::with_hook()?;
        }
        self.shortcut
            .binding
            .store(vk | (mods << 16), Ordering::Release);
        Ok(())
    }
    pub fn drain(&mut self) -> io::Result<bool> {
        Ok(self.shortcut.pressed.swap(false, Ordering::AcqRel))
    }
    pub fn focus_target(&self) -> io::Result<u64> {
        Ok(unsafe { GetForegroundWindow() } as usize as u64)
    }
    pub fn position(&self) -> io::Result<Position> {
        let mut p = POINT::default();
        if unsafe { GetCursorPos(&mut p) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Position {
            x: p.x,
            y: p.y,
            left: unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) },
            top: unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) },
            width: unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) },
            height: unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) },
        })
    }
    pub fn modifier(&self, key: Modifier) -> io::Result<bool> {
        Ok(match key {
            Modifier::None => true,
            Modifier::Ctrl => modifiers() & MOD_CONTROL != 0,
            Modifier::Shift => modifiers() & MOD_SHIFT != 0,
            Modifier::Alt => modifiers() & MOD_ALT != 0,
            Modifier::Super => modifiers() & MOD_WIN != 0,
        })
    }
    pub fn keys_released(&self) -> io::Result<bool> {
        Ok(!self.shortcut.held.load(Ordering::Acquire)
            && (1..=255).all(|key| (unsafe { GetAsyncKeyState(key) }) >= 0))
    }
}
impl Drop for Desktop {
    fn drop(&mut self) {
        self.shortcut.focused.store(false, Ordering::Release);
        self.shortcut.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn passive_multi_device_agent_has_no_global_keyboard_hook() {
        let mut desktop = Desktop::new().unwrap();
        assert!(desktop.thread.is_none());
        desktop.disable_shortcut().unwrap();
        assert!(desktop.thread.is_none());
    }
    #[test]
    fn shortcut_consumes_only_its_marked_chord_once_and_balances_release() {
        let shared = Arc::new(Shortcut {
            binding: AtomicU32::new(u32::from(VK_F12) | (MOD_CONTROL << 16)),
            focused: AtomicBool::new(true),
            pressed: AtomicBool::new(false),
            held: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        });
        let callback = Callback {
            shared: shared.clone(),
            consumed: Cell::new([0; 4]),
        };
        let mut key = KBDLLHOOKSTRUCT {
            vkCode: u32::from(VK_F12),
            dwExtraInfo: yalis_windows_input::INJECTION_MARKER,
            ..Default::default()
        };
        assert!(!callback.key(&key, MOD_CONTROL | MOD_SHIFT));
        assert!(callback.key(&key, MOD_CONTROL));
        assert!(shared.pressed.swap(false, Ordering::AcqRel));
        assert!(shared.held.load(Ordering::Acquire));
        assert!(callback.key(&key, MOD_CONTROL));
        assert!(!shared.pressed.load(Ordering::Acquire));
        shared.focused.store(false, Ordering::Release);
        key.flags = LLKHF_UP;
        assert!(callback.key(&key, 0));
        assert!(!shared.held.load(Ordering::Acquire));
        assert!(!callback.key(&key, 0));
        key.flags = 0;
        key.dwExtraInfo = 0;
        shared.focused.store(true, Ordering::Release);
        assert!(!callback.key(&key, MOD_CONTROL));
    }
}
