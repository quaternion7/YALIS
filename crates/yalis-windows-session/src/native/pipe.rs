//! Event-driven private session IPC. Completion never grants input authority.
use super::owned;
use serde::{Serialize, de::DeserializeOwned};
use std::{
    io,
    os::windows::io::{AsRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Storage::FileSystem::{ReadFile, WriteFile},
    System::{IO::*, Pipes::ConnectNamedPipe, Threading::*},
    UI::WindowsAndMessaging::*,
};

// One full legal frame fits the pipe quota. Byte framing remains unchanged.
pub(super) const PIPE_CAPACITY: u32 = (crate::GUARD_PACKET_LIMIT + 4) as u32;

struct Operation {
    // Both the OVERLAPPED and data allocation stay at stable addresses until
    // completion, including when their PrivatePipe owner moves between threads.
    overlapped: Box<OVERLAPPED>,
    event: OwnedHandle,
    bytes: Vec<u8>,
    pending: bool,
}
impl Operation {
    fn new(size: usize) -> io::Result<Self> {
        // SAFETY: Unnamed non-inheritable manual-reset event owned by this op.
        let event = owned(unsafe { CreateEventW(null(), 1, 0, null()) })?;
        Ok(Self {
            overlapped: Box::new(OVERLAPPED {
                hEvent: event.as_raw_handle(),
                ..Default::default()
            }),
            event,
            bytes: vec![0; size],
            pending: false,
        })
    }
    fn prepare(&mut self) -> io::Result<()> {
        debug_assert!(!self.pending);
        // SAFETY: The previous operation completed before reuse.
        if unsafe { ResetEvent(self.event.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        *self.overlapped = OVERLAPPED {
            hEvent: self.event.as_raw_handle(),
            ..Default::default()
        };
        Ok(())
    }
    fn complete(&mut self, pipe: HANDLE) -> io::Result<Option<usize>> {
        debug_assert!(self.pending);
        let mut count = 0;
        // SAFETY: The operation and its data remain owned and unchanged while
        // pending. A non-waiting completion query never blocks the owner.
        if unsafe { GetOverlappedResult(pipe, &*self.overlapped, &mut count, 0) } != 0 {
            self.pending = false;
            return Ok(Some(count as usize));
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_IO_INCOMPLETE as i32) {
            return Ok(None);
        }
        self.pending = false;
        Err(error)
    }
    fn cancel_and_drain(&mut self, pipe: HANDLE) {
        if self.pending {
            // SAFETY: Cancellation alone does not release kernel references.
            // Drain the exact local NPFS operation before freeing OVERLAPPED,
            // its event or buffer. This also handles completion racing cancel.
            // The independent input guardian retains its own cleanup deadline;
            // no pipe result or delayed cancellation extends input freshness.
            unsafe {
                CancelIoEx(pipe, &*self.overlapped);
                let mut count = 0;
                GetOverlappedResult(pipe, &*self.overlapped, &mut count, 1);
            }
            self.pending = false;
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum PipeOwner {
    Service,
    SessionHelper,
}

pub struct PrivatePipe {
    owner: PipeOwner,
    handle: OwnedHandle,
    read: Operation,
    write: Operation,
    buffer: Vec<u8>,
    failed: bool,
}
// SAFETY: Exclusive &mut access serializes operations. Windows permits an
// overlapped handle to move threads; all kernel-referenced allocations remain
// stable. No raw pointer refers to a thread's stack or capture state.
unsafe impl Send for PrivatePipe {}

impl PipeOwner {
    fn wait(self, event: HANDLE, deadline: Instant) -> io::Result<bool> {
        if let Self::SessionHelper = self {
            return wait_with_messages(event, deadline);
        }
        // The service owns no hooks or windows. Entering the session-zero
        // message queue here can block a completed RPC on unrelated GUI work.
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let timeout = remaining
                .as_nanos()
                .div_ceil(1_000_000)
                .min(u128::from(INFINITE - 1));
            // SAFETY: The pending operation retains its event for this wait.
            match unsafe { WaitForSingleObject(event, timeout as u32) } {
                WAIT_OBJECT_0 => return Ok(true),
                WAIT_TIMEOUT if Instant::now() < deadline => continue,
                WAIT_TIMEOUT => return Ok(false),
                _ => return Err(io::Error::last_os_error()),
            }
        }
    }
}

fn wait_with_messages(event: HANDLE, deadline: Instant) -> io::Result<bool> {
    loop {
        // SAFETY: Borrow this operation's retained event. No capture-state
        // borrow crosses dispatch. Check completion/deadline after each message.
        unsafe {
            match WaitForSingleObject(event, 0) {
                WAIT_OBJECT_0 => return Ok(true),
                WAIT_FAILED => return Err(io::Error::last_os_error()),
                _ => (),
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(false);
            }
            let mut message = MSG::default();
            if PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                if message.message == WM_QUIT {
                    PostQuitMessage(message.wParam as i32);
                    return Err(io::Error::other(
                        "Session owner quit during private pipe wait",
                    ));
                }
                TranslateMessage(&message);
                DispatchMessageW(&message);
                continue;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                continue;
            }
            // Pipe completion wakes immediately, independently of scheduler
            // timer granularity. Timeout only bounds the original caller budget.
            if MsgWaitForMultipleObjectsEx(
                1,
                &event,
                remaining.as_millis().clamp(1, u128::from(u32::MAX)) as u32,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            ) == WAIT_FAILED
            {
                return Err(io::Error::last_os_error());
            }
        }
    }
}

impl PrivatePipe {
    pub(super) fn new(handle: OwnedHandle, owner: PipeOwner) -> io::Result<Self> {
        Ok(Self {
            owner,
            handle,
            read: Operation::new(4096)?,
            write: Operation::new(0)?,
            buffer: Vec::new(),
            failed: false,
        })
    }
    pub(super) fn raw(&self) -> HANDLE {
        self.handle.as_raw_handle()
    }
    fn usable(&self) -> io::Result<()> {
        if self.failed {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "Private session pipe retired",
            ))
        } else {
            Ok(())
        }
    }
    pub(super) fn connect(&mut self, timeout: Duration) -> io::Result<()> {
        self.write.prepare()?;
        // SAFETY: Overlapped PIPE_WAIT server, with retained event/OVERLAPPED.
        let connected = unsafe { ConnectNamedPipe(self.raw(), &mut *self.write.overlapped) };
        if connected != 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_PIPE_CONNECTED as i32) {
            return Ok(());
        }
        if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
            return Err(error);
        }
        self.write.pending = true;
        let deadline = Instant::now() + timeout;
        let result = (|| {
            while self.write.complete(self.handle.as_raw_handle())?.is_none() {
                if !self
                    .owner
                    .wait(self.write.event.as_raw_handle(), deadline)?
                {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "Session helper connection timeout",
                    ));
                }
            }
            Ok(())
        })();
        if result.is_err() {
            self.failed = true;
        }
        result
    }
    pub fn send<T: Serialize>(&mut self, value: &T, timeout: Duration) -> io::Result<()> {
        self.usable()?;
        self.write.bytes = crate::packet(value)?;
        let started = Instant::now();
        let deadline = started + timeout;
        let mut written = 0;
        let result = (|| {
            while written < self.write.bytes.len() {
                self.write.prepare()?;
                let mut count = 0;
                // SAFETY: Overlapped handle, stable owned storage; no mutation
                // or reuse before exact completion, including on timeout.
                let ok = unsafe {
                    WriteFile(
                        self.raw(),
                        self.write.bytes[written..].as_ptr(),
                        (self.write.bytes.len() - written) as u32,
                        &mut count,
                        &mut *self.write.overlapped,
                    )
                };
                if ok == 0 {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                        return Err(error);
                    }
                    self.write.pending = true;
                    loop {
                        if let Some(completed) = self.write.complete(self.handle.as_raw_handle())? {
                            count = completed as u32;
                            break;
                        }
                        if !self
                            .owner
                            .wait(self.write.event.as_raw_handle(), deadline)?
                        {
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                format!(
                                    "Private pipe write timeout; bytes={written}/{}; elapsed_us={}; partial frame not retried",
                                    self.write.bytes.len(),
                                    started.elapsed().as_micros(),
                                ),
                            ));
                        }
                    }
                }
                if count == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "Private session pipe wrote zero bytes",
                    ));
                }
                written += count as usize;
                if written < self.write.bytes.len() && Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "Private session partial frame expired; not retried",
                    ));
                }
            }
            Ok(())
        })();
        // An uncertain write is never replayed or followed by a new frame.
        if result.is_err() {
            self.failed = true;
        }
        result
    }
    pub fn receive<T: DeserializeOwned>(&mut self, timeout: Duration) -> io::Result<T> {
        self.usable()?;
        let started = Instant::now();
        let deadline = started + timeout;
        loop {
            if self.buffer.len() >= 4 {
                let size = u32::from_be_bytes(self.buffer[..4].try_into().unwrap()) as usize;
                if size == 0 || size > crate::GUARD_PACKET_LIMIT {
                    self.failed = true;
                    return Err(io::Error::other("Private session packet limit"));
                }
                if self.buffer.len() >= size + 4 {
                    let value =
                        serde_json::from_slice(&self.buffer[4..size + 4]).map_err(io::Error::other);
                    self.buffer.drain(..size + 4);
                    if value.is_err() {
                        self.failed = true;
                    }
                    return value;
                }
            }
            let completed = if self.read.pending {
                self.read.complete(self.handle.as_raw_handle())
            } else {
                self.read.prepare()?;
                let mut count = 0;
                // SAFETY: Dedicated read storage is not accessed while pending.
                let ok = unsafe {
                    ReadFile(
                        self.raw(),
                        self.read.bytes.as_mut_ptr(),
                        self.read.bytes.len() as u32,
                        &mut count,
                        &mut *self.read.overlapped,
                    )
                };
                if ok != 0 {
                    Ok(Some(count as usize))
                } else {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() == Some(ERROR_IO_PENDING as i32) {
                        self.read.pending = true;
                        Ok(None)
                    } else {
                        Err(error)
                    }
                }
            };
            match completed {
                Ok(Some(0)) => {
                    self.failed = true;
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "Private session pipe closed",
                    ));
                }
                Ok(Some(count)) => {
                    if self.buffer.len() + count > crate::GUARD_PACKET_LIMIT + 4 {
                        self.failed = true;
                        return Err(io::Error::other("Private session buffer limit"));
                    }
                    self.buffer.extend_from_slice(&self.read.bytes[..count]);
                }
                Err(error) => {
                    self.failed = true;
                    return Err(error);
                }
                Ok(None) => {
                    if !self.owner.wait(self.read.event.as_raw_handle(), deadline)? {
                        // Keep the one pending read and any partial frame for
                        // the helper's next idle poll. Never issue a second read.
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!(
                                "Private session read timeout; buffered_bytes={}; expected_frame_bytes={}; elapsed_us={}; budget_us={}",
                                self.buffer.len(),
                                self.buffer
                                    .get(..4)
                                    .map(|header| u32::from_be_bytes(header.try_into().unwrap())
                                        as usize
                                        + 4)
                                    .map_or_else(|| "unknown".into(), |size| size.to_string()),
                                started.elapsed().as_micros(),
                                timeout.as_micros(),
                            ),
                        ));
                    }
                }
            }
        }
    }
}
impl Drop for PrivatePipe {
    fn drop(&mut self) {
        self.read.cancel_and_drain(self.handle.as_raw_handle());
        self.write.cancel_and_drain(self.handle.as_raw_handle());
    }
}
