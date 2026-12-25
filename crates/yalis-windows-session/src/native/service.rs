use super::{SessionProcess, active_session, pilot_network::PilotNetwork};
use std::{ffi::OsString, io, sync::mpsc, thread, time::Duration};
use windows_service::{
    define_windows_service,
    service::*,
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
};
use yalis_service::{ConfiguredRole, PilotConfig};

const NAME: &str = "Yalis";
define_windows_service!(entry, service_main);
pub fn run_service() -> io::Result<()> {
    service_dispatcher::start(NAME, entry).map_err(io::Error::other)
}
fn service_main(arguments: Vec<OsString>) {
    if std::env::args().any(|a| a == "--application") {
        let bound = arguments
            .iter()
            .find_map(|a| {
                a.to_str()
                    .and_then(|s| s.strip_prefix("--bounded-test-seconds="))
                    .and_then(|s| s.parse::<u64>().ok())
            })
            .filter(|n| (1..=120).contains(n))
            .map(Duration::from_secs);
        if let Err(error) = super::application::run(bound) {
            eprintln!("YALIS service stopped: {error}");
            if let Ok(executable) = std::env::current_exe()
                && let Ok(state) = yalis_service::windows_state::protected_directory(&executable)
                && let Ok(log) = yalis_service::EventLog::new(&state.join("logs"), "service")
            {
                log.event("fatal_service_error", error.to_string());
            }
        }
        return;
    }
    let unattended_startup_check = arguments
        .iter()
        .any(|argument| argument == "--pilot-startup-check");
    if let Err(error) = service_loop(unattended_startup_check) {
        eprintln!("YALIS service stopped: {error}");
        if let Ok(executable) = std::env::current_exe()
            && let Some(package) = executable.parent()
        {
            let directory = package.join("pilot");
            if directory.is_dir() {
                let _ = std::fs::write(directory.join("service-error.log"), format!("{error}\n"));
            }
        }
    }
}
fn status(state: ServiceState, code: u32) -> ServiceStatus {
    ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: if state == ServiceState::Running {
            ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
        } else {
            ServiceControlAccept::empty()
        },
        exit_code: ServiceExitCode::Win32(code),
        checkpoint: 0,
        wait_hint: Duration::from_secs(2),
        process_id: None,
    }
}
fn service_loop(unattended_startup_check: bool) -> io::Result<()> {
    let (tx, rx) = mpsc::sync_channel(1);
    let handler = service_control_handler::register(NAME, move |event| match event {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = tx.try_send(());
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    })
    .map_err(io::Error::other)?;
    handler
        .set_service_status(status(ServiceState::StartPending, 0))
        .map_err(io::Error::other)?;
    let executable = std::env::current_exe()?;
    handler
        .set_service_status(status(ServiceState::Running, 0))
        .map_err(io::Error::other)?;
    let mut child: Option<SessionProcess> = None;
    let mut network: Option<PilotNetwork> = None;
    let mut desktop = "Default".to_string();
    let result = (|| {
        let directory = executable
            .parent()
            .ok_or_else(|| io::Error::other("Missing service package directory"))?
            .join("pilot");
        let mut config = if directory.join("settings.toml").exists() {
            Some(PilotConfig::load(&directory, ConfiguredRole::Host).map_err(io::Error::other)?)
        } else {
            None
        };
        let pilot = config.is_some();
        if unattended_startup_check && !pilot {
            return Err(io::Error::other(
                "Startup check requires the protected pilot configuration",
            ));
        }
        let binding = config.as_ref().map(|c| c.settings.switch.clone());
        loop {
            if rx.try_recv().is_ok() {
                return Ok(());
            }
            let session = active_session();
            if child.as_ref().is_some_and(|c| Some(c.session) != session) {
                if pilot {
                    return Err(io::Error::other(
                        "Console session changed; bounded pilot stops",
                    ));
                }
                if let Some(mut old) = child.take() {
                    old.stop()?;
                }
                thread::sleep(Duration::from_millis(100));
                desktop = "Default".into();
            }
            if child.is_none()
                && let Some(session) = session
            {
                let mut process = SessionProcess::spawn(&executable, session, &desktop)
                    .map_err(|e| io::Error::other(format!("Start console helper: {e}")))?;
                if process.desktop != desktop {
                    if pilot {
                        return Err(io::Error::other(
                            "Pilot requires the active Default desktop",
                        ));
                    }
                    if !matches!(process.desktop.as_str(), "Default" | "Winlogon") {
                        return Err(io::Error::other("Unsupported input desktop"));
                    }
                    desktop = process.desktop.clone();
                    process.stop()?;
                    thread::sleep(Duration::from_millis(100));
                    continue;
                }
                if let Some(binding) = &binding {
                    process
                        .configure_host(binding.clone(), unattended_startup_check)
                        .map_err(|e| io::Error::other(format!("Prepare native source: {e}")))?;
                }
                child = Some(process);
            }
            if let Some(process) = &mut child {
                let requests = if let Some(network) = &mut network {
                    network.requests()?
                } else {
                    Vec::new()
                };
                let mut reply = process
                    .poll_source(requests)
                    .map_err(|e| io::Error::other(format!("Poll console helper: {e}")))?;
                if let Some(network) = &mut network {
                    network.replies(&mut reply)?;
                }
                if reply.desktop != desktop {
                    if pilot {
                        return Err(io::Error::other(
                            "Input desktop changed; bounded pilot stops",
                        ));
                    }
                    if !matches!(reply.desktop.as_str(), "Default" | "Winlogon") {
                        return Err(io::Error::other("Unsupported input desktop"));
                    }
                    desktop = reply.desktop;
                    if let Some(mut old) = child.take() {
                        old.stop()?;
                    }
                    thread::sleep(Duration::from_millis(100));
                    continue;
                }
                if reply.pilot_stopped {
                    return Ok(());
                }
                if reply.source_ready
                    && network.is_none()
                    && let Some(config) = config.take()
                {
                    network = Some(PilotNetwork::start(config, None, None, None, None)?);
                }
                if network.as_ref().is_some_and(|n| n.finished()) {
                    return Err(io::Error::other(
                        "Pilot network stopped; inspect service diagnostics",
                    ));
                }
                if reply.request_secure_attention {
                    process.send_sas()?;
                }
            }
            thread::sleep(Duration::from_millis(2));
        }
    })();
    handler
        .set_service_status(status(ServiceState::StopPending, 0))
        .map_err(io::Error::other)?;
    let network_cleanup = (|| {
        if let Some(network) = &mut network {
            network.stop();
            let until = super::uptime_ms().saturating_add(yalis_service::CONTROLLER_STOP_MS);
            while !network.finished() && super::uptime_ms() < until {
                if let Some(child) = &mut child {
                    let mut reply = child.poll_source(network.requests()?)?;
                    network.replies(&mut reply)?;
                }
                thread::sleep(Duration::from_millis(2));
            }
            network.finish()?;
        }
        Ok(())
    })();
    let cleanup = if let Some(mut child) = child.take() {
        child.stop()
    } else {
        Ok(())
    };
    // A healthy injector outlives a forcibly stopped session owner long enough
    // to expire its own lease. Native deadlines still require measured proof.
    thread::sleep(Duration::from_millis(100));
    let result = crate::diagnostics::with_cleanup(
        result,
        [("network", network_cleanup), ("session", cleanup)],
    );
    // SCM may terminate the process as soon as Stopped is reported. Persist the
    // failure first; service_main's stderr is not attached to the launcher.
    if let Err(error) = &result {
        let directory = executable.parent().map(|p| p.join("pilot"));
        if let Some(directory) = directory.filter(|p| p.is_dir()) {
            let _ = std::fs::write(directory.join("service-error.log"), format!("{error}\n"));
        }
    }
    handler
        .set_service_status(status(
            ServiceState::Stopped,
            if result.is_ok() { 0 } else { 1 },
        ))
        .map_err(io::Error::other)?;
    result
}
