//! Explicit local service activation. Never enable startup, restart a running
//! service, or change connection intent from the configuration app.
use std::{
    io,
    path::Path,
    time::{Duration, Instant},
};
use yalis_service::{DesktopReply, DesktopRequest, desktop_request};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Unknown,
    Missing,
    Stopped,
    Starting,
    Running,
}
pub enum Request {
    Control(Box<DesktopRequest>),
    StartService,
}
impl From<DesktopRequest> for Request {
    fn from(request: DesktopRequest) -> Self {
        Self::Control(Box::new(request))
    }
}
impl Request {
    pub fn is_observation(&self) -> bool {
        matches!(self, Self::Control(request) if request.is_observation())
    }
}
pub struct Failure {
    pub error: io::Error,
    pub state: State,
    pub start_failed: bool,
}
#[derive(Default)]
pub struct Worker {
    state: State,
    checked: Option<Instant>,
}
impl Worker {
    pub fn request(&mut self, path: &Path, request: &Request) -> Result<DesktopReply, Failure> {
        let starting = matches!(request, Request::StartService);
        let result = match request {
            Request::Control(request) => desktop_request(path, request),
            Request::StartService => platform::start().and_then(|()| {
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    match desktop_request(path, &DesktopRequest::Status {}) {
                        Ok(reply) => return Ok(reply),
                        Err(error) if Instant::now() >= deadline => return Err(error),
                        Err(_) => std::thread::sleep(Duration::from_millis(100)),
                    }
                }
            }),
        };
        match result {
            Ok(reply) => {
                self.state = State::Running;
                self.checked = Some(Instant::now());
                Ok(reply)
            }
            Err(error) => {
                if starting
                    || self
                        .checked
                        .is_none_or(|at| at.elapsed() >= Duration::from_secs(1))
                {
                    self.state = platform::state().unwrap_or(State::Unknown);
                    self.checked = Some(Instant::now());
                }
                Err(Failure {
                    error,
                    state: self.state,
                    start_failed: starting,
                })
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::process::Command;

    fn parse_state(output: &str) -> State {
        if output.lines().any(|line| line == "LoadState=not-found") {
            return State::Missing;
        }
        match output
            .lines()
            .find_map(|line| line.strip_prefix("ActiveState="))
        {
            Some("inactive" | "failed") => State::Stopped,
            Some("activating" | "reloading") => State::Starting,
            Some("active") => State::Running,
            _ => State::Unknown,
        }
    }
    pub fn state() -> io::Result<State> {
        let output = Command::new("systemctl")
            .args([
                "--user",
                "show",
                "yalis.service",
                "--property=LoadState",
                "--property=ActiveState",
            ])
            .output()?;
        Ok(parse_state(&String::from_utf8_lossy(&output.stdout)))
    }
    fn start_unit(unit: &str) -> io::Result<()> {
        let output = Command::new("systemctl")
            .args(["--user", "start", unit])
            .output()?;
        if output.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(
                String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            ))
        }
    }
    pub fn start() -> io::Result<()> {
        start_unit("yalis.service")
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn missing_failed_and_running_units_have_distinct_actions() {
            assert_eq!(
                parse_state("ActiveState=inactive\nLoadState=not-found\n"),
                State::Missing
            );
            assert_eq!(
                parse_state("LoadState=loaded\nActiveState=inactive\n"),
                State::Stopped
            );
            assert_eq!(
                parse_state("LoadState=loaded\nActiveState=failed\n"),
                State::Stopped
            );
            assert_eq!(parse_state("ActiveState=activating\n"), State::Starting);
            assert_eq!(parse_state("ActiveState=active\n"), State::Running);
            assert_eq!(parse_state("ActiveState=deactivating\n"), State::Unknown);
        }
        #[test]
        #[ignore = "Starts/stops only an isolated temporary user unit; never the YALIS input service"]
        fn native_manual_start_is_idempotent_and_does_not_enable_startup() {
            let name = format!("yalis-start-check-{}.service", std::process::id());
            let directory = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap())
                .join("systemd/user");
            std::fs::create_dir_all(&directory).unwrap();
            let file = directory.join(&name);
            assert!(!file.exists());
            struct Cleanup(std::path::PathBuf, String);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    let _ = Command::new("systemctl")
                        .args(["--user", "stop", &self.1])
                        .output();
                    let _ = std::fs::remove_file(&self.0);
                    let _ = Command::new("systemctl")
                        .args(["--user", "daemon-reload"])
                        .output();
                }
            }
            std::fs::write(
                &file,
                "[Service]\nExecStart=/usr/bin/sleep 30\n[Install]\nWantedBy=default.target\n",
            )
            .unwrap();
            let _cleanup = Cleanup(file, name.clone());
            assert!(
                Command::new("systemctl")
                    .args(["--user", "daemon-reload"])
                    .status()
                    .unwrap()
                    .success()
            );
            let property = |key: &str| {
                String::from_utf8(
                    Command::new("systemctl")
                        .args(["--user", "show", &name, "--value", "--property", key])
                        .output()
                        .unwrap()
                        .stdout,
                )
                .unwrap()
            };
            let startup = property("UnitFileState");
            assert_eq!(startup.trim(), "disabled");
            start_unit(&name).unwrap();
            let pid = property("MainPID");
            assert_ne!(pid.trim(), "0");
            start_unit(&name).unwrap();
            assert_eq!(property("MainPID"), pid);
            assert_eq!(property("UnitFileState"), startup);
        }
        #[test]
        #[ignore = "Uses the UI Start request against the already-running user service; never stops it"]
        fn native_ui_start_request_reuses_the_running_service_and_preferences() {
            let config = std::env::var_os("XDG_CONFIG_HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| {
                    std::path::PathBuf::from(std::env::var_os("HOME").unwrap()).join(".config")
                })
                .join("yalis");
            let property = |key: &str| {
                String::from_utf8(
                    Command::new("systemctl")
                        .args([
                            "--user",
                            "show",
                            "yalis.service",
                            "--value",
                            "--property",
                            key,
                        ])
                        .output()
                        .unwrap()
                        .stdout,
                )
                .unwrap()
            };
            assert_eq!(state().unwrap(), State::Running);
            let pid = property("MainPID");
            let enabled = property("UnitFileState");
            let preferences = std::fs::read(config.join("settings.toml")).unwrap();
            let reply = Worker::default()
                .request(&config, &Request::StartService)
                .unwrap_or_else(|failure| panic!("UI service start: {}", failure.error));
            assert!(reply.error.is_none());
            assert_eq!(property("MainPID"), pid);
            assert_eq!(property("UnitFileState"), enabled);
            assert_eq!(
                std::fs::read(config.join("settings.toml")).unwrap(),
                preferences
            );
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::{
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        ptr::null,
    };
    use windows_sys::Win32::{
        Foundation::*,
        System::{Com::*, Services::*, SystemInformation::GetSystemDirectoryW, Threading::*},
        UI::{Shell::*, WindowsAndMessaging::SW_HIDE},
    };
    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(Some(0)).collect()
    }
    struct Handle(SC_HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseServiceHandle(self.0);
                }
            }
        }
    }
    fn service(access: u32) -> io::Result<Handle> {
        // SAFETY: Fixed installed service name, minimum SCM access, owned handles.
        unsafe {
            let manager = Handle(OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT));
            if manager.0.is_null() {
                return Err(io::Error::last_os_error());
            }
            let service = Handle(OpenServiceW(manager.0, wide("Yalis").as_ptr(), access));
            if service.0.is_null() {
                Err(io::Error::last_os_error())
            } else {
                Ok(service)
            }
        }
    }
    pub fn state() -> io::Result<State> {
        let service = match service(SERVICE_QUERY_STATUS) {
            Ok(service) => service,
            Err(error) if error.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) => {
                return Ok(State::Missing);
            }
            Err(error) => return Err(error),
        };
        let mut status = SERVICE_STATUS_PROCESS::default();
        let mut needed = 0;
        // SAFETY: Live SCM handle and an exactly sized output buffer.
        if unsafe {
            QueryServiceStatusEx(
                service.0,
                SC_STATUS_PROCESS_INFO,
                (&mut status as *mut SERVICE_STATUS_PROCESS).cast(),
                std::mem::size_of_val(&status) as u32,
                &mut needed,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(match status.dwCurrentState {
            SERVICE_STOPPED => State::Stopped,
            SERVICE_START_PENDING => State::Starting,
            SERVICE_RUNNING => State::Running,
            _ => State::Unknown,
        })
    }
    fn start_direct() -> io::Result<()> {
        let service = service(SERVICE_START)?;
        // SAFETY: Start the existing service with no extra arguments or config changes.
        if unsafe { StartServiceW(service.0, 0, null()) } != 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_SERVICE_ALREADY_RUNNING as i32) {
            Ok(())
        } else {
            Err(error)
        }
    }
    fn start_elevated() -> io::Result<()> {
        let mut directory = [0u16; 32768];
        // SAFETY: System-provided directory, never a PATH/environment-selected executable.
        let length =
            unsafe { GetSystemDirectoryW(directory.as_mut_ptr(), directory.len() as u32) } as usize;
        if length == 0 || length >= directory.len() {
            return Err(io::Error::last_os_error());
        }
        let path =
            std::path::PathBuf::from(String::from_utf16_lossy(&directory[..length])).join("sc.exe");
        match elevate_code(&path, "start Yalis")? {
            0 | ERROR_SERVICE_ALREADY_RUNNING => Ok(()),
            code => Err(io::Error::from_raw_os_error(code as i32)),
        }
    }
    pub(crate) fn elevate(image: &std::path::Path, arguments: &str) -> io::Result<()> {
        match elevate_code(image, arguments)? {
            0 => Ok(()),
            code => Err(io::Error::other(format!(
                "Update preparation failed (exit {code})"
            ))),
        }
    }
    fn elevate_code(image: &std::path::Path, arguments: &str) -> io::Result<u32> {
        // Shell elevation runs on the control worker, which has no COM apartment
        // or message loop of its own. Balance initialization on this same thread.
        let result = unsafe {
            CoInitializeEx(
                null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            )
        };
        if result < 0 {
            return Err(io::Error::other(format!(
                "Elevation initialization failed: {result:#x}"
            )));
        }
        struct Apartment;
        impl Drop for Apartment {
            fn drop(&mut self) {
                unsafe {
                    CoUninitialize();
                }
            }
        }
        let _apartment = Apartment;
        let image = wide(
            image
                .to_str()
                .ok_or_else(|| io::Error::other("Invalid executable path"))?,
        );
        let verb = wide("runas");
        let arguments = wide(arguments);
        let mut launch = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
            lpVerb: verb.as_ptr(),
            lpFile: image.as_ptr(),
            lpParameters: arguments.as_ptr(),
            nShow: SW_HIDE,
            ..Default::default()
        };
        // SAFETY: All argument buffers live through ShellExecute; any UAC consent
        // follows the explicit service-start or update confirmation.
        if unsafe { ShellExecuteExW(&mut launch) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if launch.hProcess.is_null() {
            return Err(io::Error::other("Missing elevated process"));
        }
        let process = unsafe { OwnedHandle::from_raw_handle(launch.hProcess) };
        if unsafe { WaitForSingleObject(process.as_raw_handle(), 30_000) } != WAIT_OBJECT_0 {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Elevated operation timed out",
            ));
        }
        let mut code = 0;
        if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(code)
    }
    pub fn start() -> io::Result<()> {
        if matches!(state()?, State::Running | State::Starting) {
            return Ok(());
        }
        match start_direct() {
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => start_elevated(),
            result => result,
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        #[ignore = "Read/start proof requires the existing Windows Yalis service already running; never stops it"]
        fn native_start_of_running_service_is_idempotent() {
            assert_eq!(state().unwrap(), State::Running);
            start().unwrap();
            assert_eq!(state().unwrap(), State::Running);
        }
    }
}

#[cfg(windows)]
pub(crate) use platform::elevate;
