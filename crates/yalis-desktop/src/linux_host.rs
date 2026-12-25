//! Linux Host. A single capture owner feeds the same coordinator as Windows.
//! Only explicitly selected event devices are ever grabbed. Their descriptors
//! live on the capture thread and the kernel releases them on process exit.
use super::*;
use std::{fs, io, time::Instant};
use yalis_linux_input::{LinuxBackend, RawCapture, UinputSink};
use yalis_runtime::{HostEffects, HostWorker};
use yalis_service::multi_peer::{CaptureState, MultiHandle, MultiPeerHost};

fn event_path(path: &Path) -> bool {
    path.parent() == Some(Path::new("/dev/input"))
        && path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix("event"))
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

fn selected(directory: &Path) -> Result<Vec<PathBuf>> {
    let file = directory.join("host-inputs");
    let config = fs::read_to_string(&file)
        .map_err(|e| format!("Select a keyboard and mouse in {}: {e}", file.display()))?;
    let mut paths = Vec::new();
    for value in config
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
    {
        let path = Path::new(value);
        if !path.starts_with("/dev/input") || paths.len() >= 8 {
            return Err("Expected up to eight /dev/input paths in host-inputs".into());
        }
        let path = fs::canonicalize(path)?;
        if !event_path(&path) || paths.contains(&path) {
            return Err("Expected distinct Linux event devices".into());
        }
        paths.push(path);
    }
    if paths.is_empty() {
        return Err("Select a keyboard and mouse in host-inputs".into());
    }
    Ok(paths)
}

fn open_devices(paths: &[PathBuf]) -> Result<Vec<RawCapture>> {
    let (mut keyboard, mut mouse) = (false, false);
    let mut inputs = Vec::new();
    for path in paths {
        let input = RawCapture::open(path)
            .map_err(|e| format!("Cannot read Host input {}: {e}", path.display()))?;
        let (keys, pointer) = input.capabilities();
        if !keys && !pointer {
            return Err("Select a keyboard or relative mouse, not a touch device".into());
        }
        keyboard |= keys;
        mouse |= pointer;
        inputs.push(input);
    }
    if !keyboard || !mouse {
        return Err("Host requires both a keyboard and a relative mouse".into());
    }
    Ok(inputs)
}

fn emit(source: &SourceEndpoint, effects: HostEffects) -> Result<()> {
    if !effects.control.is_empty()
        || !effects.input.is_empty()
        || !effects.snapshots.is_empty()
        || effects.fault.is_some()
    {
        source
            .events
            .try_send(SourceEvent::Effects(effects))
            .map_err(|_| io::Error::other("Host event queue unavailable"))?;
    }
    Ok(())
}

fn capture(
    mut source: SourceEndpoint,
    status: MultiHandle,
    paths: Vec<PathBuf>,
    binding: Vec<SwitchKey>,
    features: Arc<FeatureHub>,
    log: EventLog,
) -> Result<()> {
    let mut host = HostWorker::new_coordinated(
        LinuxBackend::new(UinputSink::create()?),
        binding.into_iter().map(Into::into),
    )?;
    host.enable_selector()?;
    let connections = status.subscribe();
    let mut state = CaptureState::default();
    let start = Instant::now();
    let mut inputs = Vec::new();
    let mut permission_check = Instant::now();
    let mut next = Instant::now();
    loop {
        if source.commands.is_closed() || source.events.is_closed() {
            return Ok(());
        }
        let linked = connections.borrow().connected > 0;
        if !linked && !inputs.is_empty() {
            // Rebuild the local owner and its physical press ledger after loss
            // of the last peer. No reconnect attempt holds an exclusive grab.
            return Err("Last Host peer disconnected; releasing Linux input".into());
        }
        if linked && inputs.is_empty() && start.elapsed() >= Duration::from_millis(350) {
            let mut devices = open_devices(&paths)?;
            for input in &mut devices {
                input.grab_idle()?;
            }
            inputs = devices;
            log.event(
                "host_capture_ready",
                "Selected keyboard and pointer acquired",
            );
        }
        if !inputs.is_empty() && Instant::now() >= permission_check {
            // A seat ACL can be revoked without closing our existing descriptor.
            for path in &paths {
                fs::File::open(path)?;
            }
            permission_check = Instant::now() + Duration::from_millis(200);
        }
        let now = start.elapsed().as_millis() as u64;
        for (i, dev) in inputs.iter_mut().enumerate() {
            for input in dev.drain()? {
                emit(&source, host.physical(i as u64 + 1, input, now))?;
            }
        }
        let mut commands = Vec::new();
        let mut probe = None;
        for _ in 0..64 {
            match source.commands.try_recv() {
                Ok(SourceCommand::Coordinate {
                    request,
                    activation,
                    instruction,
                }) => commands.push((request, activation, instruction)),
                Ok(SourceCommand::Receive(frame)) => {
                    if host.current_session() == Some(frame.epoch().session) {
                        emit(&source, host.receive(frame, now))?;
                    }
                }
                Ok(SourceCommand::Probe { id }) => probe = Some(id),
                Ok(_) => return Err("Unexpected legacy Host command".into()),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => return Ok(()),
            }
        }
        emit(&source, host.complete_capture_cycle(now))?;
        emit(&source, host.poll_backend(now))?;
        let mut reports = state.poll(&mut host, true)?;
        let mut effects = Vec::new();
        for (request, activation, command) in commands {
            let (e, r) = state.apply(&mut host, request, activation, command, now)?;
            effects.extend(e);
            reports.extend(r);
        }
        effects.push(host.poll_backend(now));
        reports.extend(state.poll(&mut host, true)?);
        for report in reports {
            source
                .events
                .try_send(SourceEvent::Coordinate(report))
                .map_err(|_| "Host report queue unavailable")?;
        }
        for e in effects {
            emit(&source, e)?;
        }
        features.set_host_modifiers(yalis_linux_input::modifier_mask(host.backend().held()));
        if let Some(id) = probe {
            source
                .events
                .try_send(SourceEvent::Progress { id })
                .map_err(|_| "Host progress queue unavailable")?;
        }
        next += Duration::from_millis(2);
        let current = Instant::now();
        if next > current {
            std::thread::sleep(next - current);
        } else {
            next = current;
        }
    }
}

pub(super) fn start(
    directory: &Path,
    config: PilotConfig,
    quality: Arc<QualityMonitor>,
    features: Arc<FeatureHub>,
    hub: Arc<InteractionHub>,
    log: EventLog,
    intent: &ConnectionIntent,
) -> Result<Running> {
    let settings = config
        .multi
        .ok_or("Pair the Linux Host using Devices before connecting")?;
    let paths = selected(directory)?;
    drop(open_devices(&paths)?);
    let (port, source) = source_channel();
    let (mut network, handle) = MultiPeerHost::bind(
        &settings,
        ([0, 0, 0, 0], PILOT_HOST_PORT).into(),
        config.credentials,
        port,
        WorkerMode::Native,
    )?;
    network.set_quality(quality);
    network.set_interactions(hub, Some(log.clone()))?;
    handle.set_connections(&intent.peers)?;
    let status = handle.clone();
    let task = tokio::spawn(async move {
        let mut reader = tokio::task::spawn_blocking(move || {
            capture(source, status, paths, settings.switch, features, log)
        });
        let run = network.run();
        tokio::pin!(run);
        tokio::select! {
            result=&mut reader=>result?,
            result=&mut run=>{reader.await??;result}
        }
    });
    Ok(Running {
        handle: Control::Host(handle),
        task,
        route: Arc::new(Mutex::new("Host".into())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_direct_event_nodes_are_valid() {
        assert!(event_path(Path::new("/dev/input/event13")));
        for name in [
            "/tmp/event0",
            "/dev/input/mice",
            "/dev/input/event",
            "/dev/input/event-1",
            "/dev/input/sub/event1",
        ] {
            assert!(!event_path(Path::new(name)));
        }
    }
}
