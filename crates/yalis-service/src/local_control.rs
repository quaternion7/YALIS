//! OS-restricted local control. This channel never carries captured input.
use crate::{DesktopControl, DesktopReply, DesktopRequest};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    io::{self, Read, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
const LIMIT: usize = 512 * 1024;
fn write_json(writer: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    if bytes.len() > LIMIT {
        return Err(io::Error::other("Local control packet limit"));
    }
    writer.write_all(&(bytes.len() as u32).to_be_bytes())?;
    writer.write_all(&bytes)
}
fn read_json<T: DeserializeOwned>(reader: &mut impl Read) -> io::Result<T> {
    let mut size = [0; 4];
    reader.read_exact(&mut size)?;
    let size = u32::from_be_bytes(size) as usize;
    if size == 0 || size > LIMIT {
        return Err(io::Error::other("Local control packet limit"));
    }
    let mut bytes = vec![0; size];
    reader.read_exact(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

pub struct LocalControlServer {
    stop: Arc<AtomicBool>,
    task: Option<thread::JoinHandle<()>>,
}
impl LocalControlServer {
    pub fn start(directory: &Path, control: DesktopControl) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready, received) = std::sync::mpsc::sync_channel(1);
        let path = directory.to_path_buf();
        let ended = stop.clone();
        let task = thread::spawn(move || {
            if let Err(error) = platform::serve(&path, control, ended, ready) {
                eprintln!("Local control stopped: {error}");
            }
        });
        received
            .recv_timeout(Duration::from_secs(3))
            .map_err(io::Error::other)??;
        Ok(Self {
            stop,
            task: Some(task),
        })
    }
}
impl Drop for LocalControlServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }
}
pub fn desktop_request(directory: &Path, request: &DesktopRequest) -> io::Result<DesktopReply> {
    platform::request(directory, request)
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::{
        fs,
        os::unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
        },
        sync::mpsc::SyncSender,
    };
    pub fn serve(
        path: &Path,
        control: DesktopControl,
        stop: Arc<AtomicBool>,
        ready: SyncSender<io::Result<()>>,
    ) -> io::Result<()> {
        let _owner = match crate::InstanceLock::acquire(&path.join("service.lock")) {
            Ok(owner) => owner,
            Err(error) => {
                let _ = ready.send(Err(if error.kind() == io::ErrorKind::WouldBlock {
                    io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "YALIS service already running",
                    )
                } else {
                    error
                }));
                return Ok(());
            }
        };
        let socket = path.join("control.sock");
        if socket.exists() {
            if UnixStream::connect(&socket).is_ok() {
                let _ = ready.send(Err(io::Error::other("YALIS service already running")));
                return Ok(());
            }
            fs::remove_file(&socket)?;
        }
        let listener = UnixListener::bind(&socket)?;
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let _ = ready.send(Ok(()));
        let result = (|| {
            while !stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_read_timeout(Some(Duration::from_millis(500)))?;
                        stream.set_write_timeout(Some(Duration::from_millis(500)))?;
                        if let Ok(request) = read_json::<DesktopRequest>(&mut stream) {
                            let _ = write_json(&mut stream, &control.dispatch(request));
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10))
                    }
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        })();
        let _ = fs::remove_file(socket);
        result
    }
    pub fn request(directory: &Path, request: &DesktopRequest) -> io::Result<DesktopReply> {
        let mut stream = UnixStream::connect(directory.join("control.sock"))?;
        stream.set_read_timeout(Some(Duration::from_secs(4)))?;
        stream.set_write_timeout(Some(Duration::from_secs(1)))?;
        write_json(&mut stream, request)?;
        read_json(&mut stream)
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::{
        ffi::OsStr,
        os::windows::{
            ffi::OsStrExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
        },
        ptr::{null, null_mut},
        sync::mpsc::SyncSender,
        time::Instant,
    };
    use windows_sys::Win32::{
        Foundation::*,
        Security::{Authorization::*, *},
        Storage::FileSystem::*,
        System::{Pipes::*, RemoteDesktop::*, Threading::*},
    };
    fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain(Some(0)).collect()
    }
    fn owned(raw: HANDLE) -> io::Result<OwnedHandle> {
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
        }
    }
    fn name() -> Vec<u16> {
        wide(r"\\.\pipe\YalisDesktop")
    }
    fn verify_service(pid: u32) -> io::Result<()> {
        use windows_sys::Win32::System::Services::*;
        // SAFETY: SCM authenticates the kernel-reported pipe server PID. Query
        // configuration/status access is available to ordinary desktop users;
        // opening a SYSTEM process/token is deliberately unnecessary.
        unsafe {
            let manager = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
            if manager.is_null() {
                return Err(io::Error::last_os_error());
            }
            let service = OpenServiceW(
                manager,
                wide("Yalis").as_ptr(),
                SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG,
            );
            if service.is_null() {
                let error = io::Error::last_os_error();
                CloseServiceHandle(manager);
                return Err(error);
            }
            let result = (|| -> io::Result<()> {
                let mut status = SERVICE_STATUS_PROCESS::default();
                let mut needed = 0;
                if QueryServiceStatusEx(
                    service,
                    SC_STATUS_PROCESS_INFO,
                    (&mut status as *mut SERVICE_STATUS_PROCESS).cast(),
                    std::mem::size_of_val(&status) as u32,
                    &mut needed,
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                if status.dwProcessId != pid
                    || status.dwServiceType != SERVICE_WIN32_OWN_PROCESS
                    || status.dwCurrentState != SERVICE_RUNNING
                {
                    return Err(io::Error::other(
                        "Local control server is not the running installed service",
                    ));
                }
                QueryServiceConfigW(service, null_mut(), 0, &mut needed);
                if needed == 0 || needed > LIMIT as u32 {
                    return Err(io::Error::other("Service configuration size limit"));
                }
                let mut buffer =
                    vec![0usize; (needed as usize).div_ceil(std::mem::size_of::<usize>())];
                let pointer = buffer.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
                if QueryServiceConfigW(service, pointer, needed, &mut needed) == 0 {
                    return Err(io::Error::last_os_error());
                }
                let config = &*pointer;
                let string = |pointer: *const u16| -> io::Result<String> {
                    let start = buffer.as_ptr() as usize;
                    let end = start + std::mem::size_of_val(buffer.as_slice());
                    let address = pointer as usize;
                    if address < start || address >= end || address % 2 != 0 {
                        return Err(io::Error::other("Invalid service configuration string"));
                    }
                    let units = std::slice::from_raw_parts(pointer, (end - address) / 2);
                    let length = units.iter().position(|unit| *unit == 0).ok_or_else(|| {
                        io::Error::other("Unterminated service configuration string")
                    })?;
                    String::from_utf16(&units[..length]).map_err(io::Error::other)
                };
                let expected = std::env::current_exe()?
                    .parent()
                    .ok_or_else(|| io::Error::other("Missing package directory"))?
                    .join("yalis-windows-session.exe");
                let command = format!("\"{}\" --service --application", expected.display());
                if !string(config.lpBinaryPathName)?.eq_ignore_ascii_case(&command)
                    || !string(config.lpServiceStartName)?.eq_ignore_ascii_case("LocalSystem")
                {
                    return Err(io::Error::other("Installed service image/account mismatch"));
                }
                Ok(())
            })();
            CloseServiceHandle(service);
            CloseServiceHandle(manager);
            result
        }
    }
    fn verify(pid: u32, server: bool) -> io::Result<()> {
        if server {
            return verify_service(pid);
        }
        // SAFETY: SYSTEM queries the exact connected interactive client, not
        // a name or PID supplied in its request.
        unsafe {
            let process = owned(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid))?;
            let mut image = [0u16; 32768];
            let mut length = image.len() as u32;
            if QueryFullProcessImageNameW(
                process.as_raw_handle(),
                0,
                image.as_mut_ptr(),
                &mut length,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let expected = std::env::current_exe()?
                .parent()
                .ok_or_else(|| io::Error::other("Missing package directory"))?
                .join("yalis.exe");
            if !String::from_utf16_lossy(&image[..length as usize])
                .eq_ignore_ascii_case(&expected.to_string_lossy())
            {
                return Err(io::Error::other("Local control peer image mismatch"));
            }
            let mut session = 0;
            if ProcessIdToSessionId(pid, &mut session) == 0
                || session != WTSGetActiveConsoleSessionId()
            {
                return Err(io::Error::other("Local control peer session mismatch"));
            }
            Ok(())
        }
    }
    struct Pipe<'a> {
        handle: &'a OwnedHandle,
        deadline: Instant,
    }
    impl Read for Pipe<'_> {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            loop {
                let mut count = 0;
                if unsafe {
                    ReadFile(
                        self.handle.as_raw_handle(),
                        bytes.as_mut_ptr(),
                        bytes.len() as u32,
                        &mut count,
                        null_mut(),
                    )
                } != 0
                {
                    return Ok(count as usize);
                }
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_NO_DATA as i32) {
                    return Err(error);
                }
                if Instant::now() >= self.deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "Local control read timeout",
                    ));
                }
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
    impl Write for Pipe<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let mut count = 0;
            if unsafe {
                WriteFile(
                    self.handle.as_raw_handle(),
                    bytes.as_ptr(),
                    bytes.len() as u32,
                    &mut count,
                    null_mut(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(count as usize)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    pub fn serve(
        _: &Path,
        control: DesktopControl,
        stop: Arc<AtomicBool>,
        ready: SyncSender<io::Result<()>>,
    ) -> io::Result<()> {
        unsafe {
            let mut descriptor = null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide("D:P(A;;GA;;;SY)(A;;GRGW;;;BA)(A;;GRGW;;;IU)").as_ptr(),
                1,
                &mut descriptor,
                null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let attrs = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            };
            let raw = CreateNamedPipeW(
                name().as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                (LIMIT + 4) as u32,
                (LIMIT + 4) as u32,
                0,
                &attrs,
            );
            LocalFree(descriptor);
            let handle = owned(raw)?;
            let _ = ready.send(Ok(()));
            while !stop.load(Ordering::Acquire) {
                let connected = ConnectNamedPipe(handle.as_raw_handle(), null_mut());
                let error = GetLastError();
                if connected == 0 && error != ERROR_PIPE_CONNECTED {
                    if error != ERROR_PIPE_LISTENING && error != ERROR_NO_DATA {
                        return Err(io::Error::from_raw_os_error(error as i32));
                    }
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
                let mut pid = 0;
                if GetNamedPipeClientProcessId(handle.as_raw_handle(), &mut pid) != 0
                    && verify(pid, false).is_ok()
                {
                    let mut pipe = Pipe {
                        handle: &handle,
                        deadline: Instant::now() + Duration::from_millis(500),
                    };
                    if let Ok(request) = read_json::<DesktopRequest>(&mut pipe) {
                        let _ = write_json(&mut pipe, &control.dispatch(request));
                    }
                    // Keep reply available until consumed, without FlushFileBuffers
                    // (which could block the service on a stalled UI).
                    let until = Instant::now() + Duration::from_millis(500);
                    while Instant::now() < until {
                        let mut pending = 0;
                        if PeekNamedPipe(
                            pipe.handle.as_raw_handle(),
                            null_mut(),
                            0,
                            null_mut(),
                            &mut pending,
                            null_mut(),
                        ) == 0
                        {
                            break;
                        }
                        // Peek measures inbound data only; the client closes as soon
                        // as its full reply has been read. This wait is UI-only.
                        thread::sleep(Duration::from_millis(2));
                    }
                    DisconnectNamedPipe(pipe.handle.as_raw_handle());
                    continue;
                }
                DisconnectNamedPipe(handle.as_raw_handle());
            }
        }
        Ok(())
    }
    pub fn request(_: &Path, request: &DesktopRequest) -> io::Result<DesktopReply> {
        unsafe {
            let deadline = Instant::now() + Duration::from_secs(1);
            let handle = loop {
                let raw = CreateFileW(
                    name().as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    null(),
                    OPEN_EXISTING,
                    0,
                    null_mut(),
                );
                if raw != INVALID_HANDLE_VALUE && !raw.is_null() {
                    break owned(raw)?;
                }
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_PIPE_BUSY as i32)
                    || Instant::now() >= deadline
                {
                    return Err(error);
                }
                WaitNamedPipeW(name().as_ptr(), 50);
            };
            let mut pid = 0;
            if GetNamedPipeServerProcessId(handle.as_raw_handle(), &mut pid) == 0 {
                return Err(io::Error::last_os_error());
            }
            verify(pid, true).map_err(|error| {
                io::Error::new(error.kind(), format!("Verify installed service: {error}"))
            })?;
            let mode = PIPE_READMODE_BYTE | PIPE_NOWAIT;
            if SetNamedPipeHandleState(handle.as_raw_handle(), &mode, null(), null()) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut pipe = Pipe {
                handle: &handle,
                deadline: Instant::now() + Duration::from_secs(4),
            };
            write_json(&mut pipe, request)?;
            read_json(&mut pipe)
        }
    }
}
