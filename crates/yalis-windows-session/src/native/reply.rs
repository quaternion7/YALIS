use crate::{GuardReply, process::ReceivedReply};
use std::{
    io,
    os::windows::io::AsRawHandle,
    ptr::{null, null_mut},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    System::Threading::{CreateEventW, SetEvent, WaitForSingleObject},
    UI::WindowsAndMessaging::*,
};

/// A guardian reply must wake the hook-owning thread without blocking Windows
/// message delivery. Raw Input callbacks still only enqueue physical events;
/// routing stays in the normal capture loop after the exchange completes.
#[derive(Clone)]
pub(crate) struct ReplyWake(Arc<std::os::windows::io::OwnedHandle>);

impl ReplyWake {
    pub(crate) fn new() -> io::Result<Self> {
        // SAFETY: A new unnamed, non-inheritable auto-reset event is owned here.
        super::owned(unsafe { CreateEventW(null(), 0, 0, null()) })
            .map(|event| Self(Arc::new(event)))
    }

    pub(crate) fn notify(&self) -> io::Result<()> {
        // SAFETY: Arc keeps this event alive across the reply-reader thread.
        if unsafe { SetEvent(self.0.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn receive(
        &self,
        reader: &mpsc::Receiver<ReceivedReply>,
        ready_deadline: Instant,
        observed_deadline: Instant,
    ) -> io::Result<(GuardReply, Instant)> {
        loop {
            // The reader stamps receipt independently. A timely queued reply
            // is not late just because this thread resumed after the RPC budget.
            match reader.try_recv() {
                Ok(reply) => return reply.resolve(ready_deadline, observed_deadline),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "Guardian reply pipe closed",
                    ));
                }
                Err(mpsc::TryRecvError::Empty) => (),
            }
            let remaining = ready_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Guardian RPC expired; no ready reply",
                ));
            }
            // SAFETY: Dispatch on the installing thread, with no capture-buffer
            // borrow alive across the RPC. Callbacks enqueue input/set UI flags;
            // they never invoke the backend or grant route/probe authority.
            // One message per pass keeps the reply/deadline checks independent.
            unsafe {
                let mut message = MSG::default();
                if PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    if message.message == WM_QUIT {
                        PostQuitMessage(message.wParam as i32);
                        return Err(io::Error::other("Capture owner quit during guardian wait"));
                    }
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                    continue;
                }
                let remaining = ready_deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    continue;
                }
                let handle = self.0.as_raw_handle();
                let result = MsgWaitForMultipleObjectsEx(
                    1,
                    &handle,
                    remaining.as_millis().clamp(1, u128::from(u32::MAX)) as u32,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                );
                if result == WAIT_FAILED {
                    return Err(io::Error::last_os_error());
                }
            }
        }
    }

    pub(crate) fn wait_for_exit(&self, process: HANDLE, timeout: Duration) -> io::Result<()> {
        let deadline = Instant::now() + timeout;
        let mut quit = None;
        let result = (|| loop {
            // SAFETY: Borrow the exact retained child handle. TerminateProcess
            // is asynchronous; only a signaled handle authorizes parent rescue.
            match unsafe { WaitForSingleObject(process, 0) } {
                WAIT_OBJECT_0 => return Ok(()),
                WAIT_FAILED => return Err(io::Error::last_os_error()),
                _ => (),
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::other(
                    "Guardian termination unconfirmed; rescue forbidden",
                ));
            }
            // SAFETY: No capture-state borrow crosses message dispatch. Pending
            // SendInput hooks must be serviced even while the child is exiting.
            unsafe {
                let mut message = MSG::default();
                if PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    if message.message == WM_QUIT {
                        quit = Some(message.wParam as i32);
                    } else {
                        TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                    continue;
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    continue;
                }
                match MsgWaitForMultipleObjectsEx(
                    1,
                    &process,
                    remaining.as_millis().clamp(1, u128::from(u32::MAX)) as u32,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                ) {
                    WAIT_OBJECT_0 => return Ok(()),
                    WAIT_FAILED => return Err(io::Error::last_os_error()),
                    _ => (),
                }
            }
        })();
        if let Some(code) = quit {
            // SAFETY: Preserve the owner's quit request after bounded reaping.
            unsafe {
                PostQuitMessage(code);
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use yalis_windows_input::{INJECTION_MARKER, NativeEvent, NativeSink, Win32Sink};

    thread_local! { static INJECTED_SEEN: Cell<u32> = const { Cell::new(0) }; }
    thread_local! { static HOOK_DELIVERED: Cell<usize> = const { Cell::new(0) }; }

    unsafe extern "system" fn count_own_mouse(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: Windows supplies this structure for HC_ACTION. Count only our
        // own marked injection and always pass physical/user input unchanged.
        unsafe {
            if code == HC_ACTION as i32
                && (*(l as *const MSLLHOOKSTRUCT)).dwExtraInfo == INJECTION_MARKER
            {
                INJECTED_SEEN.with(|count| count.set(count.get() + 1));
                HOOK_DELIVERED.with(|event| {
                    if event.get() != 0 {
                        SetEvent(event.get() as HANDLE);
                    }
                });
            }
            CallNextHookEx(null_mut(), code, w, l)
        }
    }

    #[test]
    #[ignore = "Native hook with one-pixel motion and pointer restoration; authorized native check only"]
    fn reply_wait_delivers_an_actual_injected_mouse_hook_callback() {
        let mut origin = POINT::default();
        assert_ne!(unsafe { GetCursorPos(&mut origin) }, 0);
        let mut initial = MSG::default();
        unsafe {
            PeekMessageW(&mut initial, null_mut(), 0, 0, PM_NOREMOVE);
        }
        let hook = unsafe {
            SetWindowsHookExW(
                WH_MOUSE_LL,
                Some(count_own_mouse),
                GetModuleHandleW(null()),
                0,
            )
        };
        assert!(!hook.is_null());
        INJECTED_SEEN.with(|count| count.set(0));
        let delivered = ReplyWake::new().unwrap();
        HOOK_DELIVERED.with(|event| event.set(delivered.0.as_raw_handle() as usize));
        let worker_delivered = delivered.clone();
        let wake = ReplyWake::new().unwrap();
        let notify = wake.clone();
        let (send, reader) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let inserted = Win32Sink.emit(&[NativeEvent::Motion { x: 1, y: 0 }]);
            let result = if inserted.is_ok() {
                // Require a real hook callback before producing a reply. The
                // test cannot pass merely because SendInput accepted a report.
                if unsafe { WaitForSingleObject(worker_delivered.0.as_raw_handle(), 200) }
                    == WAIT_OBJECT_0
                {
                    Ok(())
                } else {
                    Err(io::Error::other("Native hook callback was not serviced"))
                }
            } else {
                inserted
            };
            send.send(ReceivedReply::new(result.map(|()| GuardReply {
                sequence: 1,
                challenge: 1,
                model_only: false,
            })))
            .unwrap();
            notify.notify().unwrap();
        });
        let now = Instant::now();
        let reply = wake.receive(
            &reader,
            now + Duration::from_millis(crate::GUARD_RPC_MS),
            now + Duration::from_millis(yalis_windows_input::NATIVE_IO_BUDGET_MS),
        );
        worker.join().unwrap();
        unsafe {
            UnhookWindowsHookEx(hook);
            SetCursorPos(origin.x, origin.y);
        }
        HOOK_DELIVERED.with(|event| event.set(0));
        let callbacks = INJECTED_SEEN.with(Cell::get);
        eprintln!("Own injected mouse hook callbacks observed: {callbacks}");
        reply.unwrap();
        assert!(
            callbacks > 0,
            "The one-pixel check did not exercise hook delivery"
        );
    }

    #[test]
    fn reply_wait_services_cross_thread_sent_messages_without_input() {
        // A message-only built-in window never appears or changes focus/input.
        let class: Vec<u16> = "STATIC".encode_utf16().chain(Some(0)).collect();
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null(),
            )
        };
        assert!(!hwnd.is_null());
        let wake = ReplyWake::new().unwrap();
        let notify = wake.clone();
        let (send, reader) = mpsc::channel();
        let target = hwnd as usize;
        let worker = std::thread::spawn(move || {
            let mut result = 0;
            // Bounded even if the assertion under test fails to pump messages.
            let ok = unsafe {
                SendMessageTimeoutW(
                    target as HWND,
                    WM_NULL,
                    0,
                    0,
                    SMTO_ABORTIFHUNG,
                    500,
                    &mut result,
                )
            };
            send.send(ReceivedReply::new(if ok == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(GuardReply {
                    sequence: 7,
                    challenge: 9,
                    model_only: true,
                })
            }))
            .unwrap();
            notify.notify().unwrap();
        });
        let deadline = Instant::now() + Duration::from_secs(1);
        let reply = wake.receive(&reader, deadline, deadline);
        worker.join().unwrap();
        unsafe {
            DestroyWindow(hwnd);
        }
        assert_eq!(reply.unwrap().0.sequence, 7);
    }

    #[test]
    fn a_stale_notification_does_not_extend_the_reply_deadline() {
        let wake = ReplyWake::new().unwrap();
        let (_send, reader) = mpsc::channel();
        wake.notify().unwrap();
        assert_eq!(
            wake.receive(
                &reader,
                Instant::now() + Duration::from_millis(10),
                Instant::now() + Duration::from_millis(20)
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::TimedOut
        );
    }

    #[test]
    fn a_queued_timely_reply_is_read_before_declaring_expiry() {
        let wake = ReplyWake::new().unwrap();
        let (send, reader) = mpsc::channel();
        let deadline = Instant::now() - Duration::from_millis(5);
        send.send(ReceivedReply {
            received_at: deadline - Duration::from_millis(1),
            result: Ok(GuardReply {
                sequence: 7,
                challenge: 9,
                model_only: true,
            }),
        })
        .unwrap();
        let result = wake.receive(&reader, deadline, Instant::now() + Duration::from_secs(1));
        assert_eq!(result.unwrap().0.sequence, 7);
    }

    #[test]
    fn termination_confirmation_services_sent_messages_without_input() {
        let class: Vec<u16> = "STATIC".encode_utf16().chain(Some(0)).collect();
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null(),
            )
        };
        assert!(!hwnd.is_null());
        let wake = ReplyWake::new().unwrap();
        let exit = ReplyWake::new().unwrap();
        let worker_exit = exit.clone();
        let target = hwnd as usize;
        let worker = std::thread::spawn(move || {
            let mut value = 0;
            let result = unsafe {
                SendMessageTimeoutW(
                    target as HWND,
                    WM_NULL,
                    0,
                    0,
                    SMTO_ABORTIFHUNG,
                    500,
                    &mut value,
                )
            };
            assert_ne!(
                result, 0,
                "Exit confirmation must pump the owner's messages"
            );
            worker_exit.notify().unwrap();
        });
        let result = wake.wait_for_exit(exit.0.as_raw_handle(), Duration::from_secs(1));
        worker.join().unwrap();
        unsafe {
            DestroyWindow(hwnd);
        }
        result.unwrap();
    }
}
