//! Native tray owner. Never initializes a graphics API or launches an input service.
//! The replaceable rendering child has no tray, sound player, or service ownership.
use crate::{preferences, recovery::Recovery, sound, startup, tray};
use std::{
    io::{self, Read, Write},
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Child, Command, Stdio},
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{Diagnostics::Debug::*, ErrorReporting::*, JobObjects::*, Threading::*},
    UI::WindowsAndMessaging::*,
};
use yalis_service::{DesktopRequest, EventLog, desktop_request};

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}
fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: This function receives newly created, non-inheritable handles.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
}
fn event(name: &str) -> io::Result<OwnedHandle> {
    // SAFETY: Valid terminated name, auto-reset event, default user DACL.
    owned(unsafe { CreateEventW(null(), 0, 0, wide(name).as_ptr()) })
}
fn signaled(event: &OwnedHandle) -> io::Result<bool> {
    // SAFETY: The handle remains owned and valid for the zero-time wait.
    match unsafe { WaitForSingleObject(event.as_raw_handle(), 0) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => Err(io::Error::last_os_error()),
    }
}
fn signal(event: &OwnedHandle) -> io::Result<()> {
    // SAFETY: Live event handle.
    if unsafe { SetEvent(event.as_raw_handle()) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
struct Instance(OwnedHandle);
impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: The main thread releases the mutex it acquired in run().
        unsafe {
            ReleaseMutex(self.0.as_raw_handle());
        }
    }
}

pub fn quit() -> io::Result<()> {
    signal(&event(r"Local\Yalis.Desktop.Quit")?)
}

pub fn hide() -> io::Result<()> {
    signal(&event(r"Local\Yalis.Desktop.Hide")?)
}

struct Renderer {
    child: Child,
    _job: OwnedHandle,
    started: Instant,
    visible: bool,
    focus_pending: bool,
}
/// Audio never outlives its interactive controller, including a controller crash.
pub struct AudioJob {
    _handle: OwnedHandle,
}
#[cfg(test)]
#[test]
fn audio_job_stops_its_child_when_the_controller_drops() {
    let mut child = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::In.ReadLine() | Out-Null",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .unwrap();
    let job = match AudioJob::attach(&child) {
        Ok(job) => job,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("Audio job assignment failed: {e}")
        }
    };
    drop(job);
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            panic!("Audio job did not terminate its child");
        }
        thread::sleep(Duration::from_millis(10));
    }
}
impl AudioJob {
    pub fn attach(child: &Child) -> io::Result<Self> {
        // SAFETY: Unnamed non-inheritable job, assigned only our gated child.
        let job = owned(unsafe { CreateJobObjectW(null(), null()) })?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: Live owned handles and correctly sized information buffer.
        if unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        } == 0
            || unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { _handle: job })
    }
}
impl Renderer {
    fn start(path: &std::path::Path, log: &EventLog) -> io::Result<Self> {
        // SAFETY: Unnamed job with a non-inheritable handle, owned only here.
        let job = owned(unsafe { CreateJobObjectW(null(), null()) })?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // The verified update runner must survive closing the old renderer.
        // Ordinary children still inherit this job and die with the renderer.
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        // SAFETY: Buffer exactly matches JobObjectExtendedLimitInformation.
        if unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let stderr = match renderer_stderr() {
            Ok(file) => Stdio::from(file),
            Err(error) => {
                log.event("renderer_stderr_unavailable", error.to_string());
                Stdio::null()
            }
        };
        let child = Command::new(std::env::current_exe()?)
            .arg("--renderer")
            .arg("--state")
            .arg(path)
            .env("YALIS_RENDERER_OWNER", std::process::id().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(stderr)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        let mut renderer = Self {
            child,
            _job: job,
            started: Instant::now(),
            visible: true,
            focus_pending: true,
        };
        // The child waits for our pipe byte before touching a graphics API.
        // Assignment failure kills that exact child; it never runs uncontained.
        // SAFETY: Both handles are valid and owned for this call.
        if unsafe {
            AssignProcessToJobObject(
                renderer._job.as_raw_handle(),
                renderer.child.as_raw_handle(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        renderer
            .child
            .stdin
            .as_mut()
            .ok_or_else(|| io::Error::other("Missing renderer pipe"))?
            .write_all(b"R")?;
        Ok(renderer)
    }
    fn window(&self) -> HWND {
        let mut found = Window {
            pid: self.child.id(),
            hwnd: null_mut(),
        };
        // SAFETY: Callback borrows this stack value only for synchronous enumeration.
        unsafe {
            EnumWindows(Some(find_window), (&mut found as *mut Window) as LPARAM);
        }
        found.hwnd
    }
    fn hide(&mut self) {
        self.focus_pending = false;
        self.visible = false;
        let hwnd = self.window();
        if !hwnd.is_null() {
            // SAFETY: Exact owned renderer window. Never wait on its GUI thread.
            unsafe {
                ShowWindowAsync(hwnd, SW_HIDE);
            }
        }
    }
    fn observe_window(&mut self) {
        let hwnd = self.window();
        if !hwnd.is_null() {
            // SAFETY: No synchronous messages to a possibly hung rendering thread.
            unsafe {
                if self.focus_pending {
                    ShowWindowAsync(hwnd, SW_RESTORE);
                    SetForegroundWindow(hwnd);
                    // Showing is asynchronous. Keep Open intent through a crash
                    // before the first frame or while restoring a hidden window.
                    if IsWindowVisible(hwnd) != 0 {
                        self.focus_pending = false;
                    }
                }
                self.visible = self.focus_pending || IsWindowVisible(hwnd) != 0;
            }
        }
    }
}
fn renderer_stderr() -> io::Result<std::fs::File> {
    let path = startup::log_directory().join("renderer-stderr.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() >= 1024 * 1024) {
        let previous = path.with_extension("previous.log");
        match std::fs::remove_file(&previous) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        std::fs::rename(&path, previous)?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
}
impl Drop for Renderer {
    fn drop(&mut self) {
        // Give the UI a bounded chance to flush local preferences normally.
        if let Some(mut pipe) = self.child.stdin.take() {
            let _ = pipe.write_all(b"Q");
        }
        // SAFETY: Wait on the owned child, never a synchronous GUI message.
        if unsafe { WaitForSingleObject(self.child.as_raw_handle(), 1500) } == WAIT_OBJECT_0 {
            return;
        }
        // Exact owned process handle, never a PID lookup or a service operation.
        let _ = self.child.kill();
        // SAFETY: Bounded wait; closing the job also kills any surviving child.
        unsafe {
            WaitForSingleObject(self.child.as_raw_handle(), 3000);
        }
    }
}
struct Window {
    pid: u32,
    hwnd: HWND,
}
unsafe extern "system" fn find_window(hwnd: HWND, parameter: LPARAM) -> i32 {
    // SAFETY: EnumWindows passes valid HWNDs; parameter is its live stack context.
    unsafe {
        let found = &mut *(parameter as *mut Window);
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid != found.pid {
            return 1;
        }
        let mut title = [0u16; 32];
        let count = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
        if count == 5 && title[..5] == wide("YALIS")[..5] {
            found.hwnd = hwnd;
            return 0;
        }
        1
    }
}

static RENDERER_STOPPING: AtomicBool = AtomicBool::new(false);
pub fn renderer_stopping() -> bool {
    RENDERER_STOPPING.load(Ordering::Acquire)
}

/// Internal entry point, not an alternate public launch mode.
pub fn renderer_entry() -> io::Result<()> {
    if std::env::var("YALIS_RENDERER_OWNER")
        .ok()
        .and_then(|p| p.parse::<u32>().ok())
        .is_none()
    {
        return Err(io::Error::other("Renderer requires its native controller"));
    }
    let mut byte = [0];
    io::stdin().read_exact(&mut byte)?;
    if byte != *b"R" {
        return Err(io::Error::other("Invalid renderer ownership handshake"));
    }
    thread::spawn(|| {
        let _ = io::stdin().read_exact(&mut [0]);
        RENDERER_STOPPING.store(true, Ordering::Release);
    });
    // Keep WER/local dumps, but do not let a crash dialog block process recovery.
    // SAFETY: This changes only the rendering child's error mode.
    unsafe {
        SetErrorMode(GetErrorMode() | SEM_FAILCRITICALERRORS);
        let result = WerSetFlags(WER_FAULT_REPORTING_NO_UI);
        if result < 0
            && let Ok(log) = EventLog::new(&startup::log_directory(), "desktop")
        {
            log.event("renderer_wer_flags_failed", format!("hresult={result:#x}"));
        }
    }
    Ok(())
}

pub fn run(path: PathBuf, minimized: bool) -> io::Result<()> {
    // Create events before acquiring the mutex so a simultaneous second launch
    // can queue Open even before the owner's tray is ready. Local = this session.
    let open = event(r"Local\Yalis.Desktop.Open")?;
    let quit = event(r"Local\Yalis.Desktop.Quit")?;
    let hide = event(r"Local\Yalis.Desktop.Hide")?;
    // SAFETY: Valid terminated name and no inheritable handles.
    let mutex = owned(unsafe { CreateMutexW(null(), 0, wide(r"Local\Yalis.Desktop").as_ptr()) })?;
    // SAFETY: Zero-time ownership acquisition on the main thread.
    match unsafe { WaitForSingleObject(mutex.as_raw_handle(), 0) } {
        WAIT_OBJECT_0 | WAIT_ABANDONED => (),
        WAIT_TIMEOUT => {
            if !minimized {
                signal(&open)?;
            }
            return Ok(());
        }
        _ => return Err(io::Error::last_os_error()),
    }
    let _instance = Instance(mutex);
    let log = EventLog::new(&startup::log_directory(), "desktop-controller")?;
    log.event(
        "controller_started",
        format!(
            "pid={}; renderer=glow; minimized={minimized}",
            std::process::id()
        ),
    );
    let _features = crate::desktop_features::Agent::start(path.clone(), Some(log.clone()));
    let _audio = crate::audio::Agent::start(path.clone(), Some(log.clone()));
    let tray = tray::Tray::start_with_wake(Arc::new(|| {}));
    let mut tray_logged = false;
    let mut sounds = sound::Sounds::start(
        Some(log.clone()),
        &preferences::Preferences::load(&preferences::path()).unwrap_or_default(),
    );
    // All service IPC is off the controller's event/process-supervision loop.
    let (requests, receive) = mpsc::sync_channel(4);
    let (send, replies) = mpsc::sync_channel(4);
    let directory = path.clone();
    thread::spawn(move || {
        while let Ok(request) = receive.recv() {
            if send.send(desktop_request(&directory, &request)).is_err() {
                break;
            }
        }
    });
    let mut pending = false;
    let mut action = None;
    let mut next_poll = Instant::now();
    let mut renderer: Option<Renderer> = None;
    let mut recovery = Recovery::new(Instant::now());
    let mut wanted = !minimized;
    let mut service_available = None;
    loop {
        if signaled(&quit)? {
            break;
        }
        if signaled(&open)? {
            log.event(
                "ui_open_requested",
                "Existing controller reused; no service launch",
            );
            wanted = true;
            if let Some(child) = &mut renderer {
                child.focus_pending = true;
            }
        }
        if signaled(&hide)? {
            wanted = false;
            if let Some(child) = &mut renderer {
                child.hide();
            }
            log.event("ui_hidden", "Close to tray; input service left running");
        }
        if tray.available() && !tray_logged {
            log.event("tray_ready", "Native tray independent of rendering process");
            tray_logged = true;
        }
        while let Some(request) = tray.action() {
            match request {
                tray::Action::Open => {
                    wanted = true;
                    if let Some(child) = &mut renderer {
                        child.focus_pending = true;
                    }
                }
                tray::Action::Quit => {
                    log.event(
                        "controller_stopped",
                        "Quit tray; input service left running",
                    );
                    return Ok(());
                }
                tray::Action::Connect => action = Some(DesktopRequest::Connect {}),
                tray::Action::Disconnect => action = Some(DesktopRequest::Disconnect {}),
                tray::Action::DisplayChanged { width, height } => {
                    log.event(
                        "display_changed",
                        format!(
                            "width={width}; height={height}; renderer_pid={:?}",
                            renderer.as_ref().map(|r| r.child.id())
                        ),
                    );
                }
            }
        }
        while let Ok(reply) = replies.try_recv() {
            pending = false;
            match reply {
                Ok(reply) => {
                    if service_available != Some(true) {
                        log.event("control_connected", "Attached to existing input service");
                    }
                    service_available = Some(true);
                    tray.status(tray::Presentation::from_status(Some(&reply.status)));
                    if let Some(error) = reply.error {
                        log.event("control_request_failed", error);
                    }
                    if let Ok(prefs) = preferences::Preferences::load(&preferences::path()) {
                        sounds.configure(&prefs);
                    }
                    sounds.observe(Some(&reply.status));
                }
                Err(error) => {
                    if service_available != Some(false) {
                        log.event("control_unavailable", error.to_string());
                    }
                    service_available = Some(false);
                    tray.status(tray::Presentation::from_status(None));
                    sounds.observe(None);
                }
            }
        }
        let now = Instant::now();
        if !pending && (action.is_some() || now >= next_poll) {
            let request = action.take().unwrap_or(DesktopRequest::Status {});
            pending = requests.try_send(request).is_ok();
            next_poll = now + Duration::from_millis(250);
        }
        if let Some(child) = &mut renderer {
            if let Some(exit) = child.child.try_wait()? {
                let uptime = now.duration_since(child.started);
                wanted = wanted && (child.visible || child.focus_pending);
                let delay = recovery.failed(now, uptime);
                log.event(
                    "renderer_exited",
                    format!(
                        "pid={}; code={:?}; uptime_ms={}; reopen={wanted}; retry_ms={}",
                        child.child.id(),
                        exit.code(),
                        uptime.as_millis(),
                        delay.as_millis()
                    ),
                );
                renderer = None;
            } else {
                child.observe_window();
                if !wanted && child.visible {
                    child.hide();
                }
            }
        }
        if renderer.is_none() && wanted && recovery.ready(now) {
            match Renderer::start(&path, &log) {
                Ok(child) => {
                    log.event(
                        "renderer_started",
                        format!("pid={}; service_untouched=true", child.child.id()),
                    );
                    renderer = Some(child);
                }
                Err(error) => {
                    let delay = recovery.failed(now, Duration::ZERO);
                    log.event(
                        "renderer_start_failed",
                        format!("error={error}; retry_ms={}", delay.as_millis()),
                    );
                }
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    log.event(
        "controller_stopped",
        "Quit requested; input service left running",
    );
    Ok(())
}
