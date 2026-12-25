//! Installed service loop. Desktop UI and network IO never own native hooks.
use super::{
    SessionProcess, active_session, client_network::ClientNetwork, pilot_network::PilotNetwork,
};
use std::{
    io,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows_service::{
    service::*,
    service_control_handler::{self, ServiceControlHandlerResult},
};
use yalis_service::*;

/// A latest-state slot keeps filesystem/antivirus latency out of ownership IPC.
/// No input records enter this worker, and slow writes cannot grow a backlog.
struct StatusWriter {
    latest: Arc<Mutex<Option<DesktopStatus>>>,
    timing: Arc<Mutex<Option<String>>>,
    wake: mpsc::SyncSender<()>,
    max_write_us: Arc<AtomicU64>,
}
impl StatusWriter {
    fn start(directory: &Path, log: EventLog) -> Self {
        let path = directory.join("status.json");
        let state_log = log.clone();
        Self::spawn_with_timing(
            move |state| {
                state_log.event(
                    "state",
                    format!(
                        "{} | {} | {} | {}",
                        state.role_name(),
                        state.phase,
                        state.route,
                        state.focus_label()
                    ),
                );
                if let Ok(bytes) = serde_json::to_vec(&state) {
                    let _ = std::fs::write(&path, bytes);
                }
            },
            move |timing| log.event("source_loop_timing", timing),
        )
    }
    #[cfg(test)]
    fn spawn(write: impl FnMut(DesktopStatus) + Send + 'static) -> Self {
        Self::spawn_with_timing(write, |_| {})
    }
    fn spawn_with_timing(
        mut write: impl FnMut(DesktopStatus) + Send + 'static,
        mut write_timing: impl FnMut(String) + Send + 'static,
    ) -> Self {
        let latest = Arc::new(Mutex::new(None::<DesktopStatus>));
        let slot = latest.clone();
        let timing = Arc::new(Mutex::new(None::<String>));
        let timing_slot = timing.clone();
        let max_write_us = Arc::new(AtomicU64::new(0));
        let metric = max_write_us.clone();
        let (wake, receiver) = mpsc::sync_channel(1);
        thread::spawn(move || {
            while receiver.recv().is_ok() {
                let state = slot.lock().unwrap().take();
                if let Some(state) = state {
                    let start = Instant::now();
                    write(state);
                    metric.fetch_max(
                        start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64,
                        Ordering::Relaxed,
                    );
                }
                let timing = timing_slot.lock().unwrap().take();
                if let Some(timing) = timing {
                    write_timing(timing);
                }
            }
        });
        Self {
            latest,
            timing,
            wake,
            max_write_us,
        }
    }
    fn publish(&self, status: DesktopStatus) {
        *self.latest.lock().unwrap() = Some(status);
        let _ = self.wake.try_send(());
    }
    fn publish_timing(&self, timing: String) {
        // One latest sample, same nonblocking worker as status filesystem IO.
        *self.timing.lock().unwrap() = Some(timing);
        let _ = self.wake.try_send(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_blocked_status_write_cannot_block_owner_progress_or_queue_stale_states() {
        let (seen, observed) = mpsc::channel();
        let (release, waiting) = mpsc::channel();
        let mut first = true;
        let writer = StatusWriter::spawn(move |status| {
            seen.send(status.phase).unwrap();
            if first {
                first = false;
                waiting.recv().unwrap();
            }
        });
        let mut state = DesktopStatus::idle(Settings::initial(ConfiguredRole::Host));
        state.phase = "First".into();
        writer.publish(state.clone());
        assert_eq!(
            observed.recv_timeout(Duration::from_secs(1)).unwrap(),
            "First"
        );
        state.phase = "Intermediate".into();
        writer.publish(state.clone());
        state.phase = "Latest".into();
        writer.publish(state);
        assert!(observed.try_recv().is_err());
        release.send(()).unwrap();
        assert_eq!(
            observed.recv_timeout(Duration::from_secs(1)).unwrap(),
            "Latest"
        );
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
fn cleanup(
    network: &mut Option<PilotNetwork>,
    child: &mut Option<SessionProcess>,
    destination: &mut Option<ClientNetwork>,
) -> io::Result<()> {
    let mut result = Ok(());
    if let Some(network) = network {
        network.stop();
        let until = Instant::now() + Duration::from_millis(CONTROLLER_STOP_MS);
        while !network.finished() && Instant::now() < until {
            if let Some(child) = child {
                let exchange = network
                    .requests()
                    .and_then(|requests| child.poll_source(requests))
                    .and_then(|mut reply| network.replies(&mut reply));
                match exchange {
                    Ok(()) => (),
                    Err(error) => {
                        result = Err(error);
                        break;
                    }
                }
            }
            thread::sleep(Duration::from_millis(2));
        }
        if let Err(error) = network.finish() {
            if result.is_ok() {
                result = Err(error);
            }
        }
    }
    network.take();
    if let Some(mut destination) = destination.take() {
        if let Err(error) = destination.stop() {
            if result.is_ok() {
                result = Err(error);
            }
        }
    }
    if let Some(owner) = child.as_mut() {
        if let Err(error) = owner.stop() {
            if result.is_ok() {
                result = Err(error);
            }
        } else {
            child.take();
        }
    }
    result
}
fn startup(executable: &Path, automatic: bool) -> io::Result<()> {
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(io::Error::other)?;
    let service = manager
        .open_service("Yalis", ServiceAccess::CHANGE_CONFIG)
        .map_err(io::Error::other)?;
    service
        .change_config(&ServiceInfo {
            name: "Yalis".into(),
            display_name: "YALIS".into(),
            service_type: ServiceType::OWN_PROCESS,
            start_type: if automatic {
                ServiceStartType::AutoStart
            } else {
                ServiceStartType::OnDemand
            },
            error_control: ServiceErrorControl::Normal,
            executable_path: executable.to_path_buf(),
            launch_arguments: vec!["--service".into(), "--application".into()],
            dependencies: vec![],
            account_name: None,
            account_password: None,
        })
        .map_err(io::Error::other)
}
fn save_configuration(
    directory: &Path,
    executable: &Path,
    owner: &DesktopOwner,
    configuration: Configuration,
) -> io::Result<()> {
    configuration.validate().map_err(io::Error::other)?;
    let previous = owner.status.lock().unwrap().settings.start_automatically;
    let automatic = configuration.common().start_automatically;
    if automatic != previous {
        startup(executable, automatic)?;
    }
    if let Err(error) = configuration.save(&directory.join("settings.toml")) {
        if automatic != previous
            && let Err(restore) = startup(executable, previous)
        {
            return Err(io::Error::other(format!(
                "{error}; startup restore failed: {restore}"
            )));
        }
        return Err(io::Error::other(error));
    }
    owner
        .status
        .lock()
        .unwrap()
        .set_configuration(configuration);
    Ok(())
}
pub fn run(bound: Option<Duration>) -> io::Result<()> {
    let started = Instant::now();
    let (stop, stopped) = mpsc::sync_channel(1);
    let handler = service_control_handler::register("Yalis", move |event| match event {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = stop.try_send(());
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
    let directory = yalis_service::windows_state::protected_directory(&executable)?;
    let config = PilotConfig::load_application(&directory).map_err(io::Error::other)?;
    let log = EventLog::new(&directory.join("logs"), "service")?;
    let status_writer = StatusWriter::start(&directory, log.clone());
    log.event(
        "service_started",
        "Windows service; initial input destination Host",
    );
    let configuration = config
        .multi
        .clone()
        .map(Configuration::Multi)
        .unwrap_or_else(|| Configuration::Pair(config.settings.clone()));
    let (owner, control) = DesktopOwner::new(config.settings.clone());
    owner
        .status
        .lock()
        .unwrap()
        .set_configuration(configuration.clone());
    owner.start_timing(&directory, &log);
    owner.status.lock().unwrap().public_identity =
        pilot_public_identity(&directory).map_err(io::Error::other)?;
    let _server = LocalControlServer::start(&directory, control)?;
    let mut intent = ConnectionIntent::for_start(&directory, &configuration);
    let mut connect = intent.wanted();
    owner.connection_intent(&intent);
    let mut child = None;
    let mut network: Option<PilotNetwork> = None;
    let mut network_connected = false;
    let mut destination: Option<ClientNetwork> = None;
    handler
        .set_service_status(status(ServiceState::Running, 0))
        .map_err(io::Error::other)?;
    let mut previous = String::new();
    let mut ready_since = Instant::now();
    let mut recovering = false;
    let mut retry_at = Instant::now();
    let mut recovery_cause = String::new();
    let mut recovery_notice = String::new();
    let mut recovery_notice_at = Instant::now();
    let mut max_actions_us = 0u128;
    let mut max_owner_poll_us = 0u128;
    let mut max_publish_us = 0u128;
    let mut max_sleep_us = 0u128;
    let mut max_owner_gap_us = 0u128;
    let mut max_source_cycle_us = 0u64;
    let mut source_faults = std::collections::BTreeMap::<u16, u64>::new();
    let mut source_polls = 0u64;
    let mut max_capture_events = 0;
    let mut max_deferred_replies = 0;
    let mut source_input_frames = 0usize;
    let mut source_snapshots = 0usize;
    let mut last_timing = Instant::now();
    let mut last_owner_poll = Instant::now();
    let result = (|| -> io::Result<()> {
        loop {
            if stopped.try_recv().is_ok() || bound.is_some_and(|b| started.elapsed() >= b) {
                break;
            }
            let loop_stage = Instant::now();
            while let Ok(action) = owner.actions.try_recv() {
                let result = (|| -> io::Result<()> {
                    match action.request {
                        DesktopRequest::Status {}
                        | DesktopRequest::Monitor { .. }
                        | DesktopRequest::Features { .. }
                        | DesktopRequest::Interactions { .. }
                        | DesktopRequest::Audio { .. } => (),
                        DesktopRequest::SetSwitch { change } => {
                            let mut config = owner.status.lock().unwrap().configuration();
                            config.remap_switch(&change).map_err(io::Error::other)?;
                            if config
                                .common()
                                .switch
                                .iter()
                                .any(|k| yalis_windows_input::hid_to_windows((*k).into()).is_none())
                            {
                                return Err(io::Error::other(
                                    "Shortcut contains an unsupported Windows key",
                                ));
                            }
                            if change.before == change.after {
                                return Ok(());
                            }
                            cleanup(&mut network, &mut child, &mut destination)?;
                            network_connected = false;
                            owner.publish(
                                if connect {
                                    "Connecting"
                                } else {
                                    "Disconnected"
                                },
                                "Host",
                                None,
                            );
                            save_configuration(&directory, &executable, &owner, config)?;
                            previous.clear();
                        }
                        DesktopRequest::Connect {} => {
                            intent
                                .connect_all(&owner.status.lock().unwrap().configuration())
                                .map_err(io::Error::other)?;
                            connect = intent.wanted();
                            log.event("connect_requested", "Local desktop request");
                        }
                        DesktopRequest::Disconnect {} => {
                            intent.disconnect();
                            connect = false;
                            cleanup(&mut network, &mut child, &mut destination)?;
                            owner.publish("Disconnected", "Host", None);
                            log.event(
                                "disconnected",
                                "Owned input released; initial destination Host",
                            );
                        }
                        DesktopRequest::ConnectPeer { peer }
                        | DesktopRequest::DisconnectPeer { peer } => {
                            let connecting =
                                matches!(action.request, DesktopRequest::ConnectPeer { .. });
                            intent
                                .peer(
                                    &owner.status.lock().unwrap().configuration(),
                                    peer,
                                    connecting,
                                )
                                .map_err(io::Error::other)?;
                            connect = intent.wanted();
                            if !connect {
                                cleanup(&mut network, &mut child, &mut destination)?;
                                owner.publish("Disconnected", "Host", None);
                            }
                        }
                        request @ (DesktopRequest::Save { .. }
                        | DesktopRequest::SaveConfiguration { .. }) => {
                            let configuration = match request {
                                DesktopRequest::Save { settings } => Configuration::Pair(settings),
                                DesktopRequest::SaveConfiguration { configuration } => {
                                    configuration
                                }
                                _ => unreachable!(),
                            };
                            let prior = owner.status.lock().unwrap().configuration();
                            if configuration.is_roster_edit_of(&prior) {
                                let settings = configuration.multi().unwrap();
                                let rebind_client = settings.role == ConfiguredRole::Client
                                    && configuration.common().peer != prior.common().peer;
                                save_configuration(
                                    &directory,
                                    &executable,
                                    &owner,
                                    configuration.clone(),
                                )?;
                                intent.retain_enabled(settings);
                                connect = intent.wanted();
                                if !connect || rebind_client {
                                    cleanup(&mut network, &mut child, &mut destination)?;
                                    network_connected = false;
                                    owner.publish(
                                        if connect {
                                            "Connecting"
                                        } else {
                                            "Disconnected"
                                        },
                                        "Host",
                                        None,
                                    );
                                } else if let Some(host) = &network {
                                    host.replace_roster(settings.clone())?;
                                }
                                previous.clear();
                                log.event(
                                    "roster_saved",
                                    "Updated trusted devices and switch order",
                                );
                                return Ok(());
                            }
                            if connect
                                || child.is_some()
                                || network.is_some()
                                || destination.is_some()
                            {
                                return Err(io::Error::other(
                                    "Disconnect before changing settings",
                                ));
                            }
                            save_configuration(&directory, &executable, &owner, configuration)?;
                            previous.clear();
                            log.event(
                                "settings_saved",
                                "Validated local settings; input remains Host",
                            );
                        }
                    }
                    Ok(())
                })();
                owner.connection_intent(&intent);
                let _ = action.reply.try_send(result.map_err(|e| e.to_string()));
            }
            max_actions_us = max_actions_us.max(loop_stage.elapsed().as_micros());
            let cycle = (|| -> io::Result<()> {
                if recovering {
                    if Instant::now() < retry_at {
                        return Ok(());
                    }
                    // Retain a failed native owner until its exact process and
                    // explicit input cleanup are confirmed. No second injector.
                    cleanup(&mut network, &mut child, &mut destination)?;
                    recovering = false;
                    log.event(
                        "recovery_ready",
                        "Old input owner retired; restart begins on Host",
                    );
                }
                if connect && child.is_none() && destination.is_none() {
                    let config =
                        PilotConfig::load_application(&directory).map_err(io::Error::other)?;
                    if config.settings.role == ConfiguredRole::Client {
                        destination = Some(ClientNetwork::start(
                            config,
                            log.clone(),
                            owner.quality.clone(),
                            owner.features.clone(),
                            owner.interactions.clone(),
                        )?);
                        owner.publish("Connecting", "Host", None);
                        return Ok(());
                    }
                    // Runtime, credentials and socket setup may block. Do this
                    // before creating a native owner, and keep transport
                    // paused until capture has confirmed readiness.
                    let mut config = config;
                    config.settings.connect_automatically = false;
                    let binding = config.settings.switch.clone();
                    network = Some(PilotNetwork::start(
                        config,
                        Some(owner.quality.clone()),
                        Some(owner.features.clone()),
                        Some(owner.interactions.clone()),
                        Some(log.clone()),
                    )?);
                    network_connected = false;
                    let session = active_session()
                        .ok_or_else(|| io::Error::other("No active console session"))?;
                    let process = SessionProcess::spawn(&executable, session, "Default")?;
                    child = Some(process);
                    if network.as_ref().unwrap().coordinated() {
                        child
                            .as_mut()
                            .unwrap()
                            .configure_coordinated_host(binding)?;
                    } else {
                        child
                            .as_mut()
                            .unwrap()
                            .configure_application_host(binding)?;
                    }
                    last_owner_poll = Instant::now();
                    ready_since = Instant::now();
                    owner.publish("Connecting", "Host", None);
                }
                if let Some(destination) = &destination {
                    let (status, route) = destination.status();
                    owner.publish(
                        match status.phase {
                            ConnectionPhase::Linked => "Connected",
                            ConnectionPhase::Idle => "Disconnected",
                            _ => "Connecting",
                        },
                        route,
                        status.last_error,
                    );
                    if destination.finished() {
                        return Err(io::Error::other("Destination controller stopped"));
                    }
                }
                if let Some(process) = &mut child {
                    if active_session() != Some(process.session) {
                        return Err(io::Error::other("Console session changed; input revoked"));
                    }
                    let requests = if let Some(network) = &mut network {
                        network.requests()?
                    } else {
                        Vec::new()
                    };
                    max_owner_gap_us = max_owner_gap_us.max(last_owner_poll.elapsed().as_micros());
                    owner
                        .quality
                        .timing(TimingStage::OwnerLoopGap, last_owner_poll.elapsed());
                    last_owner_poll = Instant::now();
                    let polling = Instant::now();
                    let result = process.poll_source(requests);
                    let elapsed = polling.elapsed();
                    owner.quality.timing(TimingStage::OwnerPoll, elapsed);
                    max_owner_poll_us = max_owner_poll_us.max(elapsed.as_micros());
                    let mut reply = result?;
                    let cycle = Duration::from_micros(reply.source_cycle_us);
                    owner.quality.timing(TimingStage::SourceCycle, cycle);
                    owner.quality.timing(
                        TimingStage::OutsideSourceCycle,
                        elapsed.saturating_sub(cycle),
                    );
                    max_source_cycle_us = max_source_cycle_us.max(reply.source_cycle_us);
                    max_capture_events = max_capture_events.max(reply.captured_events);
                    max_deferred_replies = max_deferred_replies.max(reply.deferred_replies);
                    source_polls += 1;
                    for event in &reply.source {
                        if let crate::SourceReply::Effects {
                            input,
                            snapshots,
                            fault,
                            ..
                        } = event
                        {
                            source_input_frames += input.len();
                            source_snapshots += snapshots.len();
                            if let Some(code) = fault {
                                *source_faults.entry(*code).or_default() += 1;
                            }
                        }
                    }
                    if reply.desktop != "Default" {
                        return Err(io::Error::other("Input desktop changed; input revoked"));
                    }
                    if reply.source_ready && !network_connected {
                        network
                            .as_ref()
                            .ok_or_else(|| io::Error::other("Prepared network missing"))?
                            .apply_intent(&intent)?;
                        network_connected = true;
                    }
                    if let Some(network) = &mut network {
                        network.replies(&mut reply)?;
                        if network_connected {
                            network.apply_intent(&intent)?;
                        }
                        if let Some(multi) = &mut owner.status.lock().unwrap().multi {
                            multi.runtime = network.multi_status();
                        }
                        let status = network.status();
                        let publishing = Instant::now();
                        owner.publish(
                            match status.phase {
                                ConnectionPhase::Linked => "Connected",
                                ConnectionPhase::Idle if !reply.source_ready => "Connecting",
                                ConnectionPhase::Idle => "Disconnected",
                                _ => "Connecting",
                            },
                            match reply.host_phase.as_deref() {
                                Some("Local") => "Host",
                                Some("Remote") => "Client",
                                _ => "Switching",
                            },
                            status.last_error,
                        );
                        max_publish_us = max_publish_us.max(publishing.elapsed().as_micros());
                        if network.finished() {
                            return Err(io::Error::other("Connection controller stopped"));
                        }
                    } else if ready_since.elapsed() > Duration::from_secs(2) {
                        owner.publish("Waiting for input release", "Host", None);
                    }
                    if reply.request_secure_attention {
                        process.send_sas()?;
                    }
                }
                Ok(())
            })();
            if let Err(error) = cycle {
                let detail = if recovering {
                    // Retrying the same retained owner is not a new runtime
                    // failure. Preserve the initiating cause and avoid erasing
                    // it from rotated logs with two identical faults/second.
                    let waiting = error.to_string();
                    if waiting != recovery_notice
                        || recovery_notice_at.elapsed() >= Duration::from_secs(30)
                    {
                        log.event(
                            "recovery_wait",
                            format!("cause={recovery_cause}; cleanup={waiting}"),
                        );
                        recovery_notice = waiting.clone();
                        recovery_notice_at = Instant::now();
                    }
                    format!("{recovery_cause}; recovery pending: {waiting}")
                } else {
                    recovery_cause = error.to_string();
                    let metrics = serde_json::json!({
                        "max_actions_us": max_actions_us, "max_owner_poll_us": max_owner_poll_us,
                        "max_publish_us": max_publish_us, "max_status_write_us": status_writer.max_write_us.load(Ordering::Relaxed),
                        "max_sleep_us": max_sleep_us, "max_owner_gap_us": max_owner_gap_us,
                    });
                    log.event("service_loop_timing", metrics.to_string());
                    log.event("runtime_fault", &recovery_cause);
                    recovery_notice.clear();
                    match cleanup(&mut network, &mut child, &mut destination) {
                        Ok(()) => recovery_cause.clone(),
                        Err(cleanup) => format!("{recovery_cause}; cleanup: {cleanup}"),
                    }
                };
                recovering = true;
                // Keep connection intent. Delay exceeds the old remote route's
                // lease/cleanup window and bounds retries/logging under failure.
                retry_at = Instant::now() + Duration::from_millis(500);
                owner.publish(
                    if connect {
                        "Recovering"
                    } else {
                        "Disconnected"
                    },
                    "Host",
                    Some(detail),
                );
            }
            let current = {
                let state = owner.status.lock().unwrap();
                format!("{} | {} | {}", state.role_name(), state.phase, state.route)
            };
            if current != previous {
                previous = current;
                let snapshot = owner.status.lock().unwrap().clone();
                status_writer.publish(snapshot);
            }
            if last_timing.elapsed() >= Duration::from_secs(5) {
                status_writer.publish_timing(serde_json::json!({
                    "max_owner_gap_us": max_owner_gap_us,
                    "max_owner_poll_us": max_owner_poll_us,
                    "max_source_cycle_us": max_source_cycle_us,
                    "max_capture_events": max_capture_events,
                    "max_deferred_replies": max_deferred_replies,
                    "source_polls": source_polls,
                    "source_input_frames": source_input_frames,
                    "source_snapshots": source_snapshots,
                    "source_fault_codes": source_faults,
                    "max_actions_us": max_actions_us,
                    "max_publish_us": max_publish_us,
                    "max_sleep_us": max_sleep_us,
                    "max_status_write_us": status_writer.max_write_us.swap(0, Ordering::Relaxed),
                }).to_string());
                max_owner_gap_us = 0;
                max_owner_poll_us = 0;
                max_source_cycle_us = 0;
                max_capture_events = 0;
                max_deferred_replies = 0;
                source_polls = 0;
                source_input_frames = 0;
                source_snapshots = 0;
                source_faults.clear();
                max_actions_us = 0;
                max_publish_us = 0;
                max_sleep_us = 0;
                last_timing = Instant::now();
            }
            let sleeping = Instant::now();
            thread::sleep(Duration::from_millis(2));
            max_sleep_us = max_sleep_us.max(sleeping.elapsed().as_micros());
        }
        Ok(())
    })();
    handler
        .set_service_status(status(ServiceState::StopPending, 0))
        .map_err(io::Error::other)?;
    if let Err(error) = intent.save_for_update(&directory) {
        log.event("update_intent_save_failed", error.to_string());
    }
    let cleanup = cleanup(&mut network, &mut child, &mut destination);
    let result = crate::diagnostics::with_cleanup(result, [("native", cleanup)]);
    log.event(
        "service_stopped",
        result
            .as_ref()
            .err()
            .map(ToString::to_string)
            .unwrap_or_else(|| "Owned input cleaned up".into()),
    );
    handler
        .set_service_status(status(
            ServiceState::Stopped,
            if result.is_ok() { 0 } else { 1 },
        ))
        .map_err(io::Error::other)?;
    result
}
