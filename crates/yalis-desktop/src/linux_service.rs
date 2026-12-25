use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::task::JoinHandle;
use yalis_service::*;
#[path = "linux_host.rs"]
mod host;
enum Control {
    Client(ConnectionHandle),
    Host(multi_peer::MultiHandle),
}
impl Control {
    fn update(&self, intent: &ConnectionIntent) -> Result<()> {
        match self {
            Self::Host(handle) => handle.set_connections(&intent.peers)?,
            Self::Client(handle) if intent.wanted() => handle.connect()?,
            Self::Client(handle) => handle.disconnect()?,
        }
        Ok(())
    }
    fn status(&self) -> ConnectionStatus {
        match self {
            Self::Client(handle) => handle.status(),
            Self::Host(handle) => {
                let run = handle.status();
                let want = run.peers.iter().any(|p| p.connect_intent);
                ConnectionStatus {
                    phase: if run.stopped {
                        ConnectionPhase::Stopped
                    } else if run.connected > 0 {
                        ConnectionPhase::Linked
                    } else if want {
                        ConnectionPhase::Connecting
                    } else {
                        ConnectionPhase::Idle
                    },
                    connect_intent: want,
                    last_error: run.last_error,
                }
            }
        }
    }
}
struct Running {
    handle: Control,
    task: JoinHandle<Result<()>>,
    route: Arc<Mutex<String>>,
}
fn start(
    directory: &Path,
    status: Arc<Mutex<DesktopStatus>>,
    log: EventLog,
    quality: Arc<QualityMonitor>,
    features: Arc<FeatureHub>,
    interactions: Arc<InteractionHub>,
    intent: &ConnectionIntent,
) -> Result<Running> {
    let config = PilotConfig::load_application(directory)?;
    if !matches!(config.settings.repeat, RepeatSettings::System {}) {
        return Err("Linux currently requires OS keyboard repeat settings".into());
    }
    drop(
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/uinput")?,
    );
    if config.settings.role == ConfiguredRole::Host {
        return host::start(
            directory,
            config,
            quality,
            features,
            interactions,
            log,
            intent,
        );
    }
    let executable = std::env::current_exe()?
        .parent()
        .ok_or("Missing package directory")?
        .join("yalis-input-worker");
    if !executable.is_file() {
        return Err("YALIS input worker is missing; repair the installation".into());
    }
    let coordinated = config.multi.is_some();
    let (controller, handle) = if let Some(settings) = &config.multi {
        ConnectionController::bind_coordinated_client(
            settings,
            ([0, 0, 0, 0], PILOT_CLIENT_PORT).into(),
            config.credentials,
        )?
    } else {
        ConnectionController::bind(
            &config.settings,
            ([0, 0, 0, 0], PILOT_CLIENT_PORT).into(),
            config.credentials,
        )?
    };
    handle.connect()?;
    let route = Arc::new(Mutex::new("Host".into()));
    let observed = route.clone();
    let task = tokio::spawn(async move {
        controller.run(move|link,mut cancel|{
        let executable=executable.clone();let route=observed.clone();let log=log.clone();let quality=quality.clone();let features=features.clone();let interactions=interactions.clone();
        async move {
            // Each fresh connection starts Host, including its status watch.
            *route.lock().unwrap()="Host".into();
            let mut session=tokio::select!{_=cancel.wait_for(|v|*v)=>return Ok(()),result=async{let spec=WorkerSpec{executable,mode:WorkerMode::Native};if coordinated{ClientSession::start_coordinated(link,spec).await}else{ClientSession::start(link,spec).await}}=>result?};
                session.set_log(log.clone());session.set_quality(quality);session.set_features(features);session.set_interactions(interactions);
            let mut changes=session.route_status();*route.lock().unwrap()=(*changes.borrow_and_update()).into();let monitor=tokio::spawn(async move{while changes.changed().await.is_ok(){*route.lock().unwrap()=(*changes.borrow_and_update()).into();}});
            log.event("session_started","Authenticated peer; initial destination Host");
            let result=session.run_until(async{let _=cancel.wait_for(|v|*v).await;}).await;
            monitor.abort();let _=monitor.await;let detail=session.diagnostics().await;
            if !detail.trim().is_empty(){log.event("worker_diagnostic",detail);}
            if let Err(error)=&result{log.event("session_fault",error.to_string());}
            log.event("session_ended","Owned destination worker reaped");result
        }
    }).await
    });
    status.lock().unwrap().phase = "Connecting".into();
    Ok(Running {
        handle: Control::Client(handle),
        task,
        route,
    })
}
async fn stop(running: &mut Option<Running>) -> Result<()> {
    if let Some(mut runtime) = running.take() {
        match &runtime.handle {
            Control::Client(handle) => {
                let _ = handle.stop();
            }
            Control::Host(handle) => handle.stop(),
        }
        if let Err(error) = finish_controller(&mut runtime.task).await {
            runtime.task.abort();
            let _ = runtime.task.await;
            return Err(error);
        }
    }
    Ok(())
}
async fn set_startup(automatic: bool) -> Result<()> {
    let result = tokio::process::Command::new("systemctl")
        .args([
            "--user",
            if automatic { "enable" } else { "disable" },
            "yalis.service",
        ])
        .output()
        .await?;
    if result.status.success() {
        Ok(())
    } else {
        Err("Could not update YALIS startup; check the installed user service".into())
    }
}
async fn application(directory: PathBuf) -> Result<()> {
    let config = PilotConfig::load_application(&directory)?;
    let log = EventLog::new(&directory.join("logs"), "service")?;
    log.event("service_started", "Linux service; initial destination Host");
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
    owner.status.lock().unwrap().public_identity = pilot_public_identity(&directory)?;
    let _server = LocalControlServer::start(&directory, control)?;
    let mut running: Option<Running> = None;
    let mut intent = ConnectionIntent::for_start(&directory, &configuration);
    let mut connect = intent.wanted();
    owner.connection_intent(&intent);
    let mut previous = String::new();
    let mut next_start = std::time::Instant::now();
    let mut port_wait_logged = false;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut interval = tokio::time::interval(Duration::from_millis(10));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_owner_tick = std::time::Instant::now();
    loop {
        tokio::select! {_=terminate.recv()=>break,_=tokio::signal::ctrl_c()=>break,_=interval.tick()=>()}
        owner
            .quality
            .timing(TimingStage::OwnerLoopGap, last_owner_tick.elapsed());
        last_owner_tick = std::time::Instant::now();
        while let Ok(action) = owner.actions.try_recv() {
            let result = async {
                match action.request {
                    DesktopRequest::Status {}
                    | DesktopRequest::Monitor { .. }
                    | DesktopRequest::Features { .. }
                    | DesktopRequest::Interactions { .. }
                    | DesktopRequest::Audio { .. } => (),
                    DesktopRequest::SetSwitch { change } => {
                        let mut config = owner.status.lock().unwrap().configuration();
                        config.remap_switch(&change)?;
                        config.save(&directory.join("settings.toml"))?;
                        owner.status.lock().unwrap().set_configuration(config);
                        if matches!(running.as_ref().map(|r| &r.handle), Some(Control::Host(_))) {
                            stop(&mut running).await?;
                            next_start = std::time::Instant::now();
                        }
                    }
                    DesktopRequest::Connect {} => {
                        intent.connect_all(&owner.status.lock().unwrap().configuration())?;
                        connect = intent.wanted();
                        next_start = std::time::Instant::now();
                        if let Some(runtime) = &running {
                            runtime.handle.update(&intent)?;
                        }
                        log.event("connect_requested", "Local desktop request");
                    }
                    DesktopRequest::Disconnect {} => {
                        intent.disconnect();
                        connect = false;
                        if let Some(runtime) = &running {
                            runtime.handle.update(&intent)?;
                        } else {
                            owner.publish("Disconnected", "Host", None);
                        }
                        log.event(
                            "disconnect_requested",
                            "Drain owned input; retain network endpoint",
                        );
                    }
                    DesktopRequest::ConnectPeer { peer }
                    | DesktopRequest::DisconnectPeer { peer } => {
                        let connecting =
                            matches!(action.request, DesktopRequest::ConnectPeer { .. });
                        intent.peer(
                            &owner.status.lock().unwrap().configuration(),
                            peer,
                            connecting,
                        )?;
                        connect = intent.wanted();
                        next_start = std::time::Instant::now();
                        if let Some(runtime) = &running {
                            runtime.handle.update(&intent)?;
                        }
                    }
                    request @ (DesktopRequest::Save { .. }
                    | DesktopRequest::SaveConfiguration { .. }) => {
                        let configuration = match request {
                            DesktopRequest::Save { settings } => Configuration::Pair(settings),
                            DesktopRequest::SaveConfiguration { configuration } => configuration,
                            _ => unreachable!(),
                        };
                        let prior = owner.status.lock().unwrap().configuration();
                        if configuration.is_roster_edit_of(&prior) {
                            let settings = configuration.multi().unwrap();
                            configuration.save(&directory.join("settings.toml"))?;
                            let previous_intent = intent.clone();
                            intent.retain_enabled(settings);
                            connect = intent.wanted();
                            let rebind = settings.role == ConfiguredRole::Client
                                && configuration.common().peer != prior.common().peer;
                            if let Some(Control::Host(handle)) = running.as_ref().map(|r| &r.handle)
                            {
                                if let Err(error) = handle.replace_roster(settings.clone()).await {
                                    prior.save(&directory.join("settings.toml"))?;
                                    intent = previous_intent;
                                    connect = intent.wanted();
                                    return Err(error);
                                }
                                handle.set_connections(&intent.peers)?;
                            }
                            owner
                                .status
                                .lock()
                                .unwrap()
                                .set_configuration(configuration);
                            if !connect || rebind {
                                stop(&mut running).await?;
                                next_start = std::time::Instant::now();
                                owner.publish(
                                    if connect {
                                        "Connecting"
                                    } else {
                                        "Disconnected"
                                    },
                                    "Host",
                                    None,
                                );
                            }
                            log.event("roster_saved", "Updated trusted devices and switch order");
                            return Ok(());
                        }
                        if connect
                            || running
                                .as_ref()
                                .is_some_and(|r| r.handle.status().phase != ConnectionPhase::Idle)
                        {
                            return Err("Disconnect before changing settings".into());
                        }
                        stop(&mut running).await?;
                        configuration.validate()?;
                        let previous = owner.status.lock().unwrap().settings.start_automatically;
                        let automatic = configuration.common().start_automatically;
                        if previous != automatic {
                            set_startup(automatic).await?;
                        }
                        if let Err(error) = configuration.save(&directory.join("settings.toml")) {
                            if previous != automatic
                                && let Err(restore) = set_startup(previous).await
                            {
                                return Err(
                                    format!("{error}; startup restore failed: {restore}").into()
                                );
                            }
                            return Err(error);
                        }
                        owner
                            .status
                            .lock()
                            .unwrap()
                            .set_configuration(configuration);
                        log.event(
                            "settings_saved",
                            "Validated local settings; input remains Host",
                        );
                    }
                }
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
            }
            .await;
            owner.connection_intent(&intent);
            let _ = action.reply.try_send(result.map_err(|e| e.to_string()));
        }
        if connect && running.is_none() && std::time::Instant::now() >= next_start {
            match start(
                &directory,
                owner.status.clone(),
                log.clone(),
                owner.quality.clone(),
                owner.features.clone(),
                owner.interactions.clone(),
                &intent,
            ) {
                Ok(runtime) => {
                    running = Some(runtime);
                    port_wait_logged = false;
                }
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::AddrInUse) =>
                {
                    // Quinn's driver can retain a draining socket after its
                    // controller exits. Preserve intent and retry, never use
                    // SO_REUSEPORT or create a second service/input owner.
                    next_start = std::time::Instant::now() + Duration::from_millis(250);
                    owner.publish(
                        "Connecting",
                        "Host",
                        Some(
                            "Waiting for the local YALIS network port; retrying automatically"
                                .into(),
                        ),
                    );
                    if !port_wait_logged {
                        let port = match owner.status.lock().unwrap().settings.role {
                            ConfiguredRole::Host => PILOT_HOST_PORT,
                            ConfiguredRole::Client => PILOT_CLIENT_PORT,
                        };
                        log.event("endpoint_wait", format!("port={port}; {error}"));
                        port_wait_logged = true;
                    }
                }
                Err(error) => {
                    connect = false;
                    owner.publish("Disconnected", "Host", Some(error.to_string()));
                    log.event("runtime_fault", error.to_string());
                }
            }
        }
        if let Some(runtime) = &running {
            if let Control::Host(handle) = &runtime.handle {
                let run = handle.status();
                *runtime.route.lock().unwrap() = match run.focused {
                    Some(multi_peer::Destination::Host) => "Host",
                    Some(multi_peer::Destination::Peer(_)) => "Client",
                    None => "Switching",
                }
                .into();
                if let Some(multi) = &mut owner.status.lock().unwrap().multi {
                    multi.runtime = Some(run);
                }
            }
            let state = runtime.handle.status();
            let route = if state.phase == ConnectionPhase::Linked {
                runtime.route.lock().unwrap().clone()
            } else {
                "Host".into()
            };
            owner.publish(
                match state.phase {
                    ConnectionPhase::Linked => "Connected",
                    ConnectionPhase::Idle => "Disconnected",
                    ConnectionPhase::Stopped => "Stopped",
                    ConnectionPhase::Draining if !connect => "Disconnecting",
                    _ => "Connecting",
                },
                route,
                state.last_error,
            );
            if runtime.task.is_finished() {
                let retry = connect && matches!(runtime.handle, Control::Host(_));
                let result = stop(&mut running).await;
                connect = retry;
                next_start = std::time::Instant::now() + Duration::from_secs(1);
                let detail = result.err().map(|e| e.to_string());
                if let Some(message) = &detail {
                    log.event("runtime_ended", message);
                }
                owner.publish(
                    if retry { "Recovering" } else { "Disconnected" },
                    "Host",
                    detail,
                );
            }
        }
        let current = {
            let s = owner.status.lock().unwrap();
            format!("{} | {} | {}", s.role_name(), s.phase, s.route)
        };
        if current != previous {
            log.event("state", &current);
            previous = current;
        }
    }
    if let Err(error) = intent.save_for_update(&directory) {
        log.event("update_intent_save_failed", error.to_string());
    }
    let result = stop(&mut running).await;
    log.event(
        "service_stopped",
        result
            .as_ref()
            .err()
            .map(ToString::to_string)
            .unwrap_or_else(|| "Owned input cleaned up".into()),
    );
    result
}
pub fn run() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if let [flag, path] = args.as_slice()
        && flag == "--initialize"
    {
        let directory = Path::new(path);
        prepare_pilot_identity(directory)?;
        Settings::initial(ConfiguredRole::Client).save(&directory.join("settings.toml"))?;
        return Ok(());
    }
    let directory = match args.as_slice() {
        [flag, path] if flag == "--state" => PathBuf::from(path),
        _ => return Err("Service requires its installed --state directory".into()),
    };
    let _instance = InstanceLock::acquire(&user_instance_directory()?.join("service.lock"))
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::WouldBlock {
                std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "YALIS service is already running",
                )
            } else {
                error
            }
        })?;
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(application(directory))
}
