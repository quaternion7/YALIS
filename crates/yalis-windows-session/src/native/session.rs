use super::pipe::{PIPE_CAPACITY, PipeOwner, PrivatePipe};
use super::{input_desktop_name, source::NativeSource};
use crate::{OwnerLease, SessionCommand, SessionStatus, SourceRequest};
use std::{
    io,
    mem::size_of,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    time::{Duration, Instant, SystemTime},
};
use windows_sys::Win32::{
    Foundation::*,
    Security::Authorization::*,
    Security::*,
    Storage::FileSystem::*,
    System::{
        Diagnostics::ToolHelp::*, Pipes::*, RemoteDesktop::*,
        SystemInformation::GetWindowsDirectoryW, Threading::*,
    },
};

fn wide(value: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain(Some(0)).collect()
}
pub(super) fn owned(raw: HANDLE) -> io::Result<OwnedHandle> {
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: Caller transfers one newly created handle into RAII ownership.
        Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
    }
}
pub fn active_session() -> Option<u32> {
    // SAFETY: Read-only console session query.
    let session = unsafe { WTSGetActiveConsoleSessionId() };
    (session != u32::MAX && session != 0).then_some(session)
}
fn session_token(session: u32) -> io::Result<OwnedHandle> {
    // SAFETY: Scoped snapshot/process/token handles; structures use native sizes.
    // Only the OS winlogon image in the exact target session is eligible.
    unsafe {
        let snapshot = owned(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0))?;
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut valid = Process32FirstW(snapshot.as_raw_handle(), &mut entry);
        while valid != 0 {
            let name = String::from_utf16_lossy(
                &entry.szExeFile[..entry
                    .szExeFile
                    .iter()
                    .position(|n| *n == 0)
                    .unwrap_or(entry.szExeFile.len())],
            );
            let mut found = 0;
            if name.eq_ignore_ascii_case("winlogon.exe")
                && ProcessIdToSessionId(entry.th32ProcessID, &mut found) != 0
                && found == session
            {
                let process = owned(OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION,
                    0,
                    entry.th32ProcessID,
                ))?;
                let mut path = [0u16; 32768];
                let mut count = path.len() as u32;
                if QueryFullProcessImageNameW(
                    process.as_raw_handle(),
                    0,
                    path.as_mut_ptr(),
                    &mut count,
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                let mut system = [0u16; 32768];
                let length = GetWindowsDirectoryW(system.as_mut_ptr(), system.len() as u32);
                if length == 0 || length as usize >= system.len() {
                    return Err(io::Error::last_os_error());
                }
                let expected =
                    std::path::PathBuf::from(String::from_utf16_lossy(&system[..length as usize]))
                        .join("System32")
                        .join("winlogon.exe");
                if !String::from_utf16_lossy(&path[..count as usize])
                    .eq_ignore_ascii_case(&expected.to_string_lossy())
                {
                    return Err(io::Error::other("Session token image mismatch"));
                }
                let mut token = null_mut();
                if OpenProcessToken(
                    process.as_raw_handle(),
                    TOKEN_DUPLICATE | TOKEN_QUERY,
                    &mut token,
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                let token = owned(token)?;
                let mut user = [0u64; 64];
                let mut needed = 0;
                if GetTokenInformation(
                    token.as_raw_handle(),
                    TokenUser,
                    user.as_mut_ptr().cast(),
                    (user.len() * 8) as u32,
                    &mut needed,
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                let user = &*(user.as_ptr() as *const TOKEN_USER);
                if IsWellKnownSid(user.User.Sid, WinLocalSystemSid) == 0 {
                    valid = Process32NextW(snapshot.as_raw_handle(), &mut entry);
                    continue;
                }
                let mut duplicate = null_mut();
                if DuplicateTokenEx(
                    token.as_raw_handle(),
                    TOKEN_ALL_ACCESS,
                    null(),
                    SecurityImpersonation,
                    TokenPrimary,
                    &mut duplicate,
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                return owned(duplicate);
            }
            valid = Process32NextW(snapshot.as_raw_handle(), &mut entry);
        }
    }
    Err(io::Error::other(
        "No trusted winlogon token for active session",
    ))
}

#[cfg(test)]
mod pipe_tests {
    use super::*;
    use std::thread;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    fn pair() -> (PrivatePipe, PrivatePipe) {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).unwrap();
        let name = wide(format!(
            r"\\.\pipe\Yalis-test-{:032x}",
            u128::from_le_bytes(random)
        ));
        // SAFETY: Unique local test pipe; handles have one RAII owner. No input,
        // service, privileged session, global setting or desktop is involved.
        unsafe {
            let server = owned(CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                PIPE_CAPACITY,
                PIPE_CAPACITY,
                0,
                null(),
            ))
            .unwrap();
            let client = owned(CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                null_mut(),
            ))
            .unwrap();
            let mut server = PrivatePipe::new(server, PipeOwner::Service).unwrap();
            let client = PrivatePipe::new(client, PipeOwner::SessionHelper).unwrap();
            server.connect(Duration::from_secs(1)).unwrap();
            (server, client)
        }
    }

    #[test]
    fn pending_connection_completes_when_the_peer_opens_without_input() {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).unwrap();
        let name = wide(format!(
            r"\\.\pipe\Yalis-connect-{:032x}",
            u128::from_le_bytes(random)
        ));
        // SAFETY: Unique unprivileged local test pipe; no service or input.
        let handle = owned(unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                PIPE_CAPACITY,
                PIPE_CAPACITY,
                0,
                null(),
            )
        })
        .unwrap();
        let mut server = PrivatePipe::new(handle, PipeOwner::Service).unwrap();
        let peer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            // SAFETY: Open only this test's named pipe, retain its owned handle.
            let handle = owned(unsafe {
                CreateFileW(
                    name.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    null_mut(),
                )
            })
            .unwrap();
            let mut client = PrivatePipe::new(handle, PipeOwner::SessionHelper).unwrap();
            client.send(&42_u64, Duration::from_secs(1)).unwrap();
            assert_eq!(client.receive::<u64>(Duration::from_secs(1)).unwrap(), 17);
        });
        server.connect(Duration::from_secs(1)).unwrap();
        assert_eq!(server.receive::<u64>(Duration::from_secs(1)).unwrap(), 42);
        server.send(&17_u64, Duration::from_secs(1)).unwrap();
        peer.join().unwrap();
    }

    #[test]
    fn service_timeout_leaves_thread_messages_queued_and_read_pending() {
        let (mut server, mut client) = pair();
        let mut message = MSG::default();
        let marker = WM_APP + 18;
        // SAFETY: Create and mark only this test thread's own queue.
        unsafe {
            PeekMessageW(&mut message, null_mut(), marker, marker, PM_NOREMOVE);
            assert_ne!(PostThreadMessageW(GetCurrentThreadId(), marker, 0, 0), 0);
        }
        let result = server.receive::<u64>(Duration::from_millis(10));
        // SAFETY: Remove only the marker posted above.
        let queued = unsafe { PeekMessageW(&mut message, null_mut(), marker, marker, PM_REMOVE) };
        assert_ne!(queued, 0, "Service wait consumed a Windows message");
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        client.send(&42_u64, Duration::from_secs(1)).unwrap();
        assert_eq!(server.receive::<u64>(Duration::from_secs(1)).unwrap(), 42);
    }

    #[test]
    fn private_pipe_wait_services_cross_thread_messages_without_input() {
        unsafe extern "system" fn window(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            if msg == WM_APP + 17 {
                1
            } else {
                // SAFETY: Forward only this hidden test window's messages.
                unsafe { DefWindowProcW(hwnd, msg, w, l) }
            }
        }
        let (mut server, mut client) = pair();
        let class = wide("YalisPrivatePipeProgressProof");
        // SAFETY: A message-only test window; no input, focus or visible surface.
        let hwnd = unsafe {
            let instance = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null());
            let spec = WNDCLASSW {
                lpfnWndProc: Some(window),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                ..Default::default()
            };
            assert!(RegisterClassW(&spec) != 0 || GetLastError() == ERROR_CLASS_ALREADY_EXISTS);
            CreateWindowExW(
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
                null(),
            )
        };
        assert!(!hwnd.is_null());
        let address = hwnd as usize;
        let peer = thread::spawn(move || {
            let mut result = 0;
            // SAFETY: The owner retains the exact window until this thread joins.
            let delivered = unsafe {
                SendMessageTimeoutW(
                    address as HWND,
                    WM_APP + 17,
                    0,
                    0,
                    SMTO_ABORTIFHUNG,
                    100,
                    &mut result,
                )
            };
            if delivered == 0 || result != 1 {
                return Err(io::Error::other(
                    "Private pipe wait blocked its owner's messages",
                ));
            }
            server.send(&42_u64, Duration::from_millis(yalis_core::IPC_IO_MS))
        });
        let received = client.receive::<u64>(Duration::from_millis(200));
        let sent = peer.join().unwrap();
        // SAFETY: No sender remains and this test owns the window.
        unsafe {
            DestroyWindow(hwnd);
        }
        sent.unwrap();
        assert_eq!(received.unwrap(), 42);
    }

    #[test]
    #[ignore = "Native event wake latency measurement; no input or service changes"]
    fn private_completion_wakes_without_polling_delay() {
        let (mut server, mut client) = pair();
        let peer = thread::spawn(move || {
            for _ in 0..32 {
                let sent: u64 = server.receive(Duration::from_secs(1)).unwrap();
                server.send(&sent, Duration::from_secs(1)).unwrap();
            }
        });
        let mut samples = Vec::new();
        for value in 0..32_u64 {
            let started = Instant::now();
            client.send(&value, Duration::from_secs(1)).unwrap();
            assert_eq!(
                client.receive::<u64>(Duration::from_secs(1)).unwrap(),
                value
            );
            samples.push(started.elapsed().as_micros());
            thread::sleep(Duration::from_millis(2));
        }
        peer.join().unwrap();
        samples.sort_unstable();
        eprintln!(
            "Private event wake round trip median_us={}; max_us={}",
            samples[16], samples[31]
        );
        assert!(
            samples[16] < 10_000,
            "Pipe completion still waits for a coarse polling tick"
        );
    }

    #[test]
    fn idle_timeout_preserves_one_pending_read_for_the_next_request() {
        let (mut server, mut client) = pair();
        for _ in 0..16 {
            assert_eq!(
                server.receive::<u64>(Duration::ZERO).unwrap_err().kind(),
                io::ErrorKind::TimedOut
            );
        }
        client.send(&42_u64, Duration::from_secs(1)).unwrap();
        assert_eq!(server.receive::<u64>(Duration::from_secs(1)).unwrap(), 42);
        server.send(&17_u64, Duration::from_secs(1)).unwrap();
        assert_eq!(client.receive::<u64>(Duration::from_secs(1)).unwrap(), 17);
    }

    #[test]
    fn pending_read_cancellation_and_peer_exit_without_input() {
        for _ in 0..64 {
            let (mut server, client) = pair();
            assert_eq!(
                server.receive::<u64>(Duration::ZERO).unwrap_err().kind(),
                io::ErrorKind::TimedOut
            );
            drop(client);
            assert!(server.receive::<u64>(Duration::from_secs(1)).is_err());
            // Drop must cancel/drain before freeing the kernel's read storage.
        }
    }

    #[test]
    fn blocked_write_retires_the_pipe_and_never_retries_the_frame() {
        let (mut server, _client) = pair();
        let payload = vec![255_u8; 65535];
        let mut failed = false;
        for _ in 0..64 {
            if let Err(error) = server.send(&payload, Duration::from_millis(5)) {
                assert_eq!(error.kind(), io::ErrorKind::TimedOut);
                assert!(error.to_string().contains("not retried"));
                failed = true;
                break;
            }
        }
        assert!(failed, "The unread pipe must eventually apply backpressure");
        assert_eq!(
            server
                .send(&42_u64, Duration::from_secs(1))
                .unwrap_err()
                .kind(),
            io::ErrorKind::BrokenPipe
        );
    }

    #[test]
    fn private_read_timeout_reports_progress_without_payloads() {
        let (mut server, _client) = pair();
        let error = server.receive::<SessionStatus>(Duration::ZERO).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        let message = error.to_string();
        assert!(message.contains("buffered_bytes=0; expected_frame_bytes=unknown"));
        assert!(message.contains("elapsed_us="));
        assert!(message.ends_with("budget_us=0"));
    }

    #[test]
    fn large_private_frames_round_trip_without_input() {
        let (mut server, mut client) = pair();
        let receiver = thread::spawn(move || {
            for size in [16, 1024, 20000, 65535, 20000, 16] {
                let received: Vec<u8> = server.receive(Duration::from_secs(2))?;
                assert_eq!(received, vec![255u8; size]);
                server.send(&received, Duration::from_millis(yalis_core::IPC_IO_MS))?;
            }
            Ok::<_, io::Error>(())
        });
        let result = (|| {
            for size in [16, 1024, 20000, 65535, 20000, 16] {
                let payload = vec![255u8; size];
                client.send(&payload, Duration::from_millis(yalis_core::IPC_IO_MS))?;
                assert_eq!(client.receive::<Vec<u8>>(Duration::from_secs(2))?, payload);
            }
            Ok::<_, io::Error>(())
        })();
        let received = receiver.join().unwrap();
        result.unwrap();
        received.unwrap();
    }

    #[test]
    #[ignore = "Native owner/pipe/timer cadence probe; reads desktop name, creates no hooks or input"]
    fn idle_owner_cadence_without_input() {
        owner_cadence(Duration::ZERO);
    }

    #[test]
    #[ignore = "Input-free private pipe proof with deliberate 250 ms owner/helper scheduling stalls"]
    fn owner_cadence_survives_scheduling_stalls_without_input() {
        owner_cadence(Duration::from_millis(250));
    }

    fn owner_cadence(stall: Duration) {
        let (mut server, mut client) = pair();
        let helper = thread::spawn(move || -> io::Result<u128> {
            let mut lease = OwnerLease::new(super::super::uptime_ms());
            let mut max_desktop_us = 0;
            let mut polls = 0;
            loop {
                lease.check(super::super::uptime_ms())?;
                let desktop = Instant::now();
                input_desktop_name()?;
                max_desktop_us = max_desktop_us.max(desktop.elapsed().as_micros());
                match server.receive::<u64>(Duration::from_millis(1)) {
                    Ok(0) => return Ok(max_desktop_us),
                    Ok(echo) => {
                        polls += 1;
                        if polls % 32 == 0 {
                            thread::sleep(stall);
                        }
                        let challenge = lease.receive(echo, super::super::uptime_ms())?;
                        server.send(&challenge, Duration::from_millis(yalis_core::IPC_IO_MS))?;
                    }
                    Err(e) if e.kind() == io::ErrorKind::TimedOut => (),
                    Err(e) => return Err(e),
                }
            }
        });
        let start = Instant::now();
        let mut echo = 1u64;
        let mut max_sleep_us = 0;
        let mut max_rpc_us = 0;
        let mut polls = 0;
        let result = (|| -> io::Result<()> {
            while start.elapsed() < Duration::from_secs(3) {
                let rpc = Instant::now();
                client.send(&echo, Duration::from_millis(yalis_core::IPC_IO_MS))?;
                echo = client.receive(Duration::from_millis(yalis_core::IPC_IO_MS))?;
                max_rpc_us = max_rpc_us.max(rpc.elapsed().as_micros());
                polls += 1;
                if polls % 32 == 0 {
                    thread::sleep(stall);
                }
                let sleeping = Instant::now();
                thread::sleep(Duration::from_millis(2));
                max_sleep_us = max_sleep_us.max(sleeping.elapsed().as_micros());
            }
            client.send(&0u64, Duration::from_millis(yalis_core::IPC_IO_MS))
        })();
        drop(client);
        let helper = helper.join().unwrap();
        eprintln!(
            "Idle owner cadence: stall={stall:?}; polls={polls}; max_rpc_us={max_rpc_us}; max_sleep_us={max_sleep_us}; desktop={helper:?}; result={result:?}"
        );
        result.unwrap();
        helper.unwrap();
    }
}

pub struct SessionProcess {
    process: OwnedHandle,
    pub pipe: PrivatePipe,
    pub session: u32,
    pub desktop: String,
    pub sequence: u64,
    challenge: u64,
    failure_record: PathBuf,
    spawned_at: SystemTime,
    input_configured: bool,
    cleanup_receipt: crate::cleanup::Receipt,
}
impl SessionProcess {
    pub fn spawn(executable: &Path, session: u32, desktop: &str) -> io::Result<Self> {
        if active_session() != Some(session) || !matches!(desktop, "Default" | "Winlogon") {
            return Err(io::Error::other("Unsupported session/desktop"));
        }
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).map_err(io::Error::other)?;
        let suffix: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let name = format!(r"\\.\pipe\Yalis-{suffix}");
        let name_w = wide(&name);
        let directory = crate::cleanup::helper_directory(executable)?;
        crate::cleanup::retain_recent(&directory);
        let cleanup_receipt = crate::cleanup::Receipt::new(&directory, &suffix)?;
        // No guardian can accept input until it first replaces this receipt
        // with pending and then sends Hello on the helper's private pipe.
        cleanup_receipt.write(true)?;
        let sddl = wide("D:P(A;;GA;;;SY)");
        let mut descriptor = null_mut();
        // SAFETY: SDDL is fixed and NUL-terminated. LocalFree owns its result.
        unsafe {
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut descriptor,
                null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let attrs = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            };
            let pipe = CreateNamedPipeW(
                name_w.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                PIPE_CAPACITY,
                PIPE_CAPACITY,
                0,
                &attrs,
            );
            LocalFree(descriptor);
            let pipe = PrivatePipe::new(owned(pipe)?, PipeOwner::Service)?;
            let token = session_token(session)?;
            let image = wide(executable);
            let mut command = wide(format!(
                "\"{}\" --session-helper --pipe {} --service-pid {} --cleanup-id {}",
                executable.display(),
                name,
                GetCurrentProcessId(),
                suffix
            ));
            let mut desktop_w = wide(format!("winsta0\\{desktop}"));
            let startup = STARTUPINFOW {
                cb: size_of::<STARTUPINFOW>() as u32,
                lpDesktop: desktop_w.as_mut_ptr(),
                ..Default::default()
            };
            let mut info = PROCESS_INFORMATION::default();
            // Cross-session launch MUST NOT inherit handles. A local-only ACL
            // pipe plus exact child/server PID verification supplies the channel.
            if CreateProcessAsUserW(
                token.as_raw_handle(),
                image.as_ptr(),
                command.as_mut_ptr(),
                null(),
                null(),
                0,
                CREATE_NO_WINDOW,
                null(),
                null(),
                &startup,
                &mut info,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let process = owned(info.hProcess)?;
            drop(owned(info.hThread)?);
            let mut child = Self {
                process,
                pipe,
                session,
                desktop: desktop.into(),
                sequence: 0,
                challenge: 1,
                failure_record: directory.join("session-failure.json"),
                spawned_at: SystemTime::now(),
                input_configured: false,
                cleanup_receipt,
            };
            child.pipe.connect(Duration::from_secs(5))?;
            let mut pid = 0;
            if GetNamedPipeClientProcessId(child.pipe.raw(), &mut pid) == 0
                || pid != info.dwProcessId
            {
                return Err(io::Error::other("Session pipe client PID mismatch"));
            }
            let status: SessionStatus = child.pipe.receive(Duration::from_secs(5))?;
            if status.sequence != 0 || status.session != session {
                return Err(io::Error::other("Session helper identity mismatch"));
            }
            child.desktop = status.desktop;
            Ok(child)
        }
    }
    fn exchange(&mut self, command: SessionCommand) -> io::Result<SessionStatus> {
        self.exchange_inner(command)
            .map_err(|error| self.failure_context(error))
    }
    fn failure_context(&self, error: io::Error) -> io::Error {
        if !matches!(
            error.kind(),
            io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof | io::ErrorKind::TimedOut
        ) {
            return error;
        }
        // SAFETY: The retained handle identifies only this owned child. Wait
        // after pipe failure, never in a hook or native capture exchange.
        if unsafe {
            WaitForSingleObject(self.process.as_raw_handle(), yalis_core::IPC_IO_MS as u32)
        } != WAIT_OBJECT_0
        {
            return error;
        }
        let cause = (|| -> Option<String> {
            let metadata = std::fs::metadata(&self.failure_record).ok()?;
            if metadata.len() > 4096 || metadata.modified().ok()? < self.spawned_at {
                return None;
            }
            let record: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&self.failure_record).ok()?).ok()?;
            // SAFETY: Read-only PID query on the exact retained process handle.
            let pid = unsafe { GetProcessId(self.process.as_raw_handle()) };
            (record.get("process_id")?.as_u64()? == u64::from(pid))
                .then(|| record.get("cause")?.as_str().map(str::to_owned))?
        })();
        if let Some(cause) = cause {
            io::Error::new(
                error.kind(),
                format!("Session helper stopped: {cause}; IPC: {error}"),
            )
        } else {
            error
        }
    }
    fn exchange_inner(&mut self, command: SessionCommand) -> io::Result<SessionStatus> {
        if matches!(
            &command,
            SessionCommand::ConfigureHost { .. }
                | SessionCommand::ConfigureApplicationHost { .. }
                | SessionCommand::ConfigureCoordinatedHost { .. }
                | SessionCommand::ConfigureClient { .. }
        ) {
            // A failed configure may already have created an injector.
            self.input_configured = true;
        }
        let operation = match &command {
            SessionCommand::ConfigureHost { .. }
            | SessionCommand::ConfigureApplicationHost { .. }
            | SessionCommand::ConfigureCoordinatedHost { .. } => "configure-host",
            SessionCommand::ConfigureClient { .. } => "configure-client",
            SessionCommand::Poll { .. } => "poll-source",
            SessionCommand::PollClient { .. } => "poll-client",
            SessionCommand::Stop { .. } => "stop",
        };
        let context = |error: io::Error| {
            io::Error::new(
                error.kind(),
                format!(
                    "Private session {operation}; sequence={}; {error}",
                    self.sequence
                ),
            )
        };
        self.pipe
            .send(&command, Duration::from_millis(yalis_core::IPC_IO_MS))
            .map_err(context)?;
        let status: SessionStatus = self
            .pipe
            .receive(
                if matches!(
                    command,
                    SessionCommand::ConfigureHost { .. }
                        | SessionCommand::ConfigureApplicationHost { .. }
                        | SessionCommand::ConfigureCoordinatedHost { .. }
                        | SessionCommand::ConfigureClient { .. }
                ) {
                    Duration::from_secs(5)
                } else {
                    Duration::from_millis(yalis_windows_input::NATIVE_IO_BUDGET_MS)
                },
            )
            .map_err(context)?;
        if status.sequence != self.sequence
            || status.session != self.session
            || status.challenge < self.challenge
            || status.challenge == u64::MAX
        {
            return Err(io::Error::other("Session reply mismatch"));
        }
        self.challenge = status.challenge;
        Ok(status)
    }
    fn next_sequence(&mut self) -> io::Result<u64> {
        self.sequence = self
            .sequence
            .checked_add(1)
            .filter(|n| *n < u64::MAX)
            .ok_or_else(|| io::Error::other("Session sequence exhausted"))?;
        Ok(self.sequence)
    }
    pub fn configure_host(
        &mut self,
        binding: Vec<yalis_service::SwitchKey>,
        unattended_startup_check: bool,
    ) -> io::Result<SessionStatus> {
        let sequence = self.next_sequence()?;
        self.exchange(SessionCommand::ConfigureHost {
            sequence,
            echo: self.challenge,
            binding,
            unattended_startup_check,
        })
    }
    pub fn poll(&mut self) -> io::Result<SessionStatus> {
        self.poll_source(Vec::new())
    }
    pub fn configure_application_host(
        &mut self,
        binding: Vec<yalis_service::SwitchKey>,
    ) -> io::Result<SessionStatus> {
        let sequence = self.next_sequence()?;
        self.exchange(SessionCommand::ConfigureApplicationHost {
            sequence,
            echo: self.challenge,
            binding,
        })
    }
    pub fn configure_coordinated_host(
        &mut self,
        binding: Vec<yalis_service::SwitchKey>,
    ) -> io::Result<SessionStatus> {
        let sequence = self.next_sequence()?;
        self.exchange(SessionCommand::ConfigureCoordinatedHost {
            sequence,
            echo: self.challenge,
            binding,
        })
    }
    pub fn poll_source(&mut self, source: Vec<SourceRequest>) -> io::Result<SessionStatus> {
        if source.len() > 64 {
            return Err(io::Error::other("Source command drain limit"));
        }
        let sequence = self.next_sequence()?;
        self.exchange(SessionCommand::Poll {
            sequence,
            echo: self.challenge,
            source,
        })
    }
    pub fn configure_client(
        &mut self,
        repeat: yalis_service::RepeatSettings,
    ) -> io::Result<SessionStatus> {
        let sequence = self.next_sequence()?;
        self.exchange(SessionCommand::ConfigureClient {
            sequence,
            echo: self.challenge,
            repeat,
        })
    }
    pub fn poll_client(&mut self, frames: Vec<yalis_wire::Frame>) -> io::Result<SessionStatus> {
        if frames.len() > 64 {
            return Err(io::Error::other("Destination command limit"));
        }
        let frames = frames
            .iter()
            .map(|f| yalis_wire::encode(f).map_err(io::Error::other))
            .collect::<io::Result<_>>()?;
        let sequence = self.next_sequence()?;
        self.exchange(SessionCommand::PollClient {
            sequence,
            echo: self.challenge,
            frames,
        })
    }
    pub fn stop(&mut self) -> io::Result<()> {
        // SAFETY: The exact owned process handle remains retained across retries.
        if unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) } == WAIT_OBJECT_0 {
            return self.confirm_input_cleanup();
        }
        self.sequence = self.sequence.saturating_add(1);
        let _ = self.pipe.send(
            &SessionCommand::Stop {
                sequence: self.sequence,
                echo: self.challenge,
            },
            Duration::from_millis(yalis_core::IPC_IO_MS),
        );
        // SAFETY: The exact created child handle is retained, not looked up by PID.
        unsafe {
            if WaitForSingleObject(
                self.process.as_raw_handle(),
                (yalis_core::OWNER_STALL_MS + yalis_core::CLEANUP_MS) as u32,
            ) == WAIT_OBJECT_0
            {
                return self.confirm_input_cleanup();
            }
            if TerminateProcess(self.process.as_raw_handle(), 4) == 0 {
                return Err(io::Error::last_os_error());
            }
            if WaitForSingleObject(self.process.as_raw_handle(), yalis_core::IPC_IO_MS as u32)
                != WAIT_OBJECT_0
            {
                return Err(io::Error::other("Session helper termination unconfirmed"));
            }
        }
        self.confirm_input_cleanup()
    }
    fn confirm_input_cleanup(&self) -> io::Result<()> {
        if !self.input_configured {
            return Ok(());
        }
        let confirmed = (|| -> Option<bool> {
            let path = self.failure_record.with_file_name("session-cleanup.json");
            let metadata = std::fs::metadata(&path).ok()?;
            if metadata.len() > 4096 || metadata.modified().ok()? < self.spawned_at {
                return None;
            }
            let record: serde_json::Value =
                serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
            // SAFETY: Query the exact retained child, never a reused PID lookup.
            let pid = unsafe { GetProcessId(self.process.as_raw_handle()) };
            Some(
                record.get("process_id")?.as_u64()? == u64::from(pid)
                    && record.get("confirmed")?.as_bool()?,
            )
        })()
        .unwrap_or(false);
        if confirmed || self.cleanup_receipt.confirmed() {
            Ok(())
        } else {
            Err(io::Error::other(
                "Session input cleanup unconfirmed; recovery pending",
            ))
        }
    }
    pub fn send_sas(&self) -> io::Result<()> {
        use windows_sys::Win32::System::LibraryLoader::*;
        let token = session_token(self.session)?;
        // SAFETY: Only the SCM service calls this for its verified helper/session.
        // Restore impersonation before returning, including load/symbol errors.
        unsafe {
            if ImpersonateLoggedOnUser(token.as_raw_handle()) == 0 {
                return Err(io::Error::last_os_error());
            }
            let dll = LoadLibraryExW(
                wide("sas.dll").as_ptr(),
                null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            );
            let result = if dll.is_null() {
                Err(io::Error::last_os_error())
            } else {
                let address = GetProcAddress(dll, c"SendSAS".as_ptr().cast());
                let result = if let Some(address) = address {
                    let function: unsafe extern "system" fn(i32) = std::mem::transmute(address);
                    function(0);
                    Ok(())
                } else {
                    Err(io::Error::last_os_error())
                };
                FreeLibrary(dll);
                result
            };
            if RevertToSelf() == 0 {
                return Err(io::Error::last_os_error());
            }
            result
        }
    }
}
impl Drop for SessionProcess {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

pub fn run_session_helper() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 7
        || args[0] != "--session-helper"
        || args[1] != "--pipe"
        || args[3] != "--service-pid"
        || args[5] != "--cleanup-id"
        || !args[2].ends_with(&args[6])
    {
        return Err(io::Error::other("Invalid internal session arguments"));
    }
    let expected: u32 = args[4].parse().map_err(io::Error::other)?;
    crate::cleanup::set_context(&args[6])?;
    let name = wide(&args[2]);
    // SAFETY: Open a local service pipe, verify the server PID before reading any
    // commands, use overlapped operations for independent input/guardian clocks.
    let mut pipe = unsafe {
        let handle = owned(CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            null_mut(),
        ))?;
        let mut pid = 0;
        if GetNamedPipeServerProcessId(handle.as_raw_handle(), &mut pid) == 0 || pid != expected {
            return Err(io::Error::other("Session pipe server PID mismatch"));
        }
        let mode = PIPE_READMODE_BYTE | PIPE_WAIT;
        if SetNamedPipeHandleState(handle.as_raw_handle(), &mode, null(), null()) == 0 {
            return Err(io::Error::last_os_error());
        }
        PrivatePipe::new(handle, PipeOwner::SessionHelper)?
    };
    let session = active_session().ok_or_else(|| io::Error::other("No active console session"))?;
    let desktop = input_desktop_name()?;
    let mut status = SessionStatus {
        sequence: 0,
        challenge: 1,
        session,
        desktop,
        captured_events: 0,
        deferred_replies: 0,
        input_authority: false,
        request_secure_attention: false,
        source_ready: false,
        pilot_stopped: false,
        source: Vec::new(),
        host_phase: None,
        destination: Vec::new(),
        source_cycle_us: 0,
    };
    pipe.send(&status, Duration::from_millis(yalis_core::IPC_IO_MS))?;
    let mut lease = OwnerLease::new(super::uptime_ms());
    let mut source: Option<NativeSource> = None;
    let mut destination: Option<super::destination::NativeDestination> = None;
    let mut configuring = false;
    let mut turns = 0u64;
    let mut max_pipe_wait_us = 0u128;
    let mut max_source_cycle_us = 0u128;
    let mut max_destination_cycle_us = 0u128;
    let mut max_turn_us = 0u128;
    let mut last_stage = "owner-check";
    let mut turn = Instant::now();
    let result = (|| loop {
        turn = Instant::now();
        turns = turns.saturating_add(1);
        last_stage = "owner-check";
        lease.check(super::uptime_ms())?;
        let desktop = input_desktop_name()?;
        if desktop != status.desktop {
            if let Some(owner) = source.as_mut() {
                owner.retire()?;
            }
            if let Some(owner) = destination.as_mut() {
                owner.retire()?;
            }
            if let Some(receipt) = crate::cleanup::context() {
                receipt.write(true)?;
            }
            source.take();
            destination.take();
            status.desktop = desktop;
            status.source_ready = false;
            status.input_authority = false;
        }
        // Service ownership first. Input work is driven by its authenticated
        // Poll, once per RPC, instead of polling the guardian both before and
        // after receiving it. Idle waits still dispatch hooks and check leases;
        // a missing owner cannot keep input alive by pumping a local loop.
        last_stage = "owner-receive";
        let waiting = Instant::now();
        let command = pipe.receive::<SessionCommand>(Duration::from_millis(1));
        max_pipe_wait_us = max_pipe_wait_us.max(waiting.elapsed().as_micros());
        match command {
            Ok(command) => {
                if command.sequence() != status.sequence.saturating_add(1) {
                    return Err(io::Error::other("Session command replay or gap"));
                }
                status.challenge = lease.receive(command.echo(), super::uptime_ms())?;
                status.sequence = command.sequence();
                match command {
                    SessionCommand::Stop { .. } => {
                        return Ok(());
                    }
                    SessionCommand::ConfigureHost {
                        binding,
                        unattended_startup_check,
                        ..
                    } => {
                        if source.is_some() || destination.is_some() || status.desktop != "Default"
                        {
                            return Err(io::Error::other(
                                "Pilot source requires one Default-desktop helper",
                            ));
                        }
                        configuring = true;
                        source = Some(NativeSource::new(binding, unattended_startup_check)?);
                        configuring = false;
                        status.challenge = lease.rebase_unarmed(super::uptime_ms())?;
                    }
                    SessionCommand::ConfigureApplicationHost { binding, .. } => {
                        if source.is_some() || destination.is_some() || status.desktop != "Default"
                        {
                            return Err(io::Error::other(
                                "Host requires one active Default-desktop helper",
                            ));
                        }
                        configuring = true;
                        source = Some(NativeSource::application(binding)?);
                        configuring = false;
                        status.challenge = lease.rebase_unarmed(super::uptime_ms())?;
                    }
                    SessionCommand::ConfigureCoordinatedHost { binding, .. } => {
                        if source.is_some() || destination.is_some() || status.desktop != "Default"
                        {
                            return Err(io::Error::other(
                                "Coordinated host requires one Default-desktop helper",
                            ));
                        }
                        configuring = true;
                        source = Some(NativeSource::coordinated_application(binding)?);
                        configuring = false;
                        status.challenge = lease.rebase_unarmed(super::uptime_ms())?;
                    }
                    SessionCommand::ConfigureClient { repeat, .. } => {
                        if source.is_some() || destination.is_some() {
                            return Err(io::Error::other("Input role already configured"));
                        }
                        destination = Some(super::destination::NativeDestination::new(repeat)?);
                        status.challenge = lease.rebase_unarmed(super::uptime_ms())?;
                    }
                    SessionCommand::PollClient { frames, .. } => {
                        if frames.len() > 64 {
                            return Err(io::Error::other("Destination command limit"));
                        }
                        let destination = destination
                            .as_mut()
                            .ok_or_else(|| io::Error::other("Destination not configured"))?;
                        let frames = frames
                            .into_iter()
                            .map(|b| yalis_wire::decode(&b).map_err(io::Error::other))
                            .collect::<io::Result<Vec<_>>>()?;
                        last_stage = "destination-cycle";
                        let work = Instant::now();
                        let output = destination.cycle(frames);
                        max_destination_cycle_us =
                            max_destination_cycle_us.max(work.elapsed().as_micros());
                        for frame in output? {
                            status
                                .destination
                                .push(yalis_wire::encode(&frame).map_err(io::Error::other)?);
                        }
                        status.request_secure_attention |= destination.take_sas();
                    }
                    SessionCommand::Poll {
                        source: requests, ..
                    } => {
                        if let Some(source) = &mut source {
                            last_stage = "source-cycle";
                            let work = Instant::now();
                            let output = source.cycle(requests, true);
                            status.source_cycle_us =
                                work.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
                            max_source_cycle_us =
                                max_source_cycle_us.max(work.elapsed().as_micros());
                            status.source.extend(output?);
                            (status.captured_events, status.deferred_replies) = source.counts();
                            status.source_ready = source.ready();
                            status.input_authority = source.ready();
                            status.pilot_stopped = source.stopped();
                            status.host_phase = source.phase();
                        } else if !requests.is_empty() {
                            return Err(io::Error::other("Source is not configured"));
                        }
                    }
                }
                lease.check(super::uptime_ms())?;
                if status.source.len() > 64 || status.destination.len() > 64 {
                    return Err(io::Error::other("Session source output limit"));
                }
                last_stage = "owner-reply";
                pipe.send(&status, Duration::from_millis(yalis_core::IPC_IO_MS))?;
                status.source.clear();
                status.destination.clear();
                status.request_secure_attention = false;
            }
            Err(error) if error.kind() == io::ErrorKind::TimedOut => (),
            Err(error) => return Err(error),
        }
        max_turn_us = max_turn_us.max(turn.elapsed().as_micros());
    })();
    max_turn_us = max_turn_us.max(turn.elapsed().as_micros());
    // Explicit retirement works after a failed capture cycle too. Drop alone
    // cannot certify guardian death and mirrored release for automatic restart.
    let source_cleanup = source.as_mut().map_or(Ok(()), NativeSource::retire);
    let destination_cleanup = destination
        .as_mut()
        .map_or(Ok(()), super::destination::NativeDestination::retire);
    let startup = result
        .as_ref()
        .err()
        .and_then(crate::process::startup_cleanup);
    let confirmed = (!configuring || startup == Some(true))
        && startup != Some(false)
        && source_cleanup.is_ok()
        && destination_cleanup.is_ok();
    // Publish release proof before capture/guardian Drop writes metrics/logs.
    // Those diagnostics must not turn a completed release into a permanent
    // recovery latch if the service has to reap this helper during teardown.
    if confirmed && let Some(receipt) = crate::cleanup::context() {
        receipt.write(true)?;
    }
    if let Ok(image) = std::env::current_exe()
        && let Ok(directory) = crate::cleanup::helper_directory(&image)
    {
        let record =
            serde_json::json!({ "process_id": std::process::id(), "confirmed": confirmed });
        std::fs::write(
            directory.join("session-cleanup.json"),
            format!("{record}\n"),
        )?;
        let metrics = serde_json::json!({
            "process_id": std::process::id(), "turns": turns,
            "last_stage": last_stage, "max_pipe_wait_us": max_pipe_wait_us,
            "max_source_cycle_us": max_source_cycle_us,
            "max_destination_cycle_us": max_destination_cycle_us,
            "max_turn_us": max_turn_us,
        });
        let _ = std::fs::write(
            directory.join("session-loop-metrics.json"),
            format!("{metrics}\n"),
        );
    }
    source.take();
    destination.take();
    crate::diagnostics::with_cleanup(
        result,
        [
            ("source retirement", source_cleanup),
            ("destination retirement", destination_cleanup),
        ],
    )
}
