//! One consent/enrollment poll, independent media owners for every trusted peer.
use super::*;
use yalis_service::RemoteAudio;

struct Slot {
    profile: PathBuf,
    certificate: Vec<u8>,
    running: Option<Running>,
    retry: Instant,
    last_error: String,
}
impl Slot {
    fn new(profile: PathBuf) -> io::Result<Self> {
        let certificate =
            yalis_audio::tls::identity(&profile).map_err(|e| io::Error::other(e.to_string()))?;
        Ok(Self {
            profile,
            certificate,
            running: None,
            retry: Instant::now(),
            last_error: String::new(),
        })
    }
    fn reconcile(&mut self, config: Option<Run>, view: &mut PeerView, log: &EventLog, id: PeerId) {
        let Some(config) = config else {
            self.running = None;
            return;
        };
        let signature = match serde_json::to_string(&config) {
            Ok(s) => s,
            Err(e) => {
                view.error = Some(e.to_string());
                return;
            }
        };
        if self
            .running
            .as_mut()
            .is_some_and(|r| r.child.try_wait().ok().flatten().is_some())
        {
            self.running = None;
            self.retry = Instant::now() + Duration::from_secs(2);
            view.error = Some("Audio helper stopped; retrying".into());
        }
        if self
            .running
            .as_ref()
            .is_some_and(|r| r.signature != signature)
        {
            self.running = None;
            self.retry = Instant::now();
            log.event(
                "audio_route_reconfigure",
                format!("peer={id}; local selection or endpoint changed"),
            );
        }
        if self.running.is_none() && Instant::now() >= self.retry {
            match launch(&config, signature, log.clone(), id) {
                Ok(r) => {
                    self.running = Some(r);
                    log.event("audio_route_start", format!("peer={id}; input independent"));
                }
                Err(e) => {
                    view.error = Some(e.to_string());
                    self.retry = Instant::now() + Duration::from_secs(3);
                }
            }
        }
        if let Some(r) = &self.running
            && r.ready.load(Ordering::Acquire)
            && let Some((when, output, mic)) = *r.timing.lock().unwrap()
            && when.elapsed() < Duration::from_secs(12)
        {
            view.client_output_ms = output;
            view.host_microphone_ms = mic;
        }
        view.phase = if self
            .running
            .as_ref()
            .is_some_and(|r| r.ready.load(Ordering::Acquire))
        {
            "Streaming"
        } else {
            "Connecting"
        }
        .into();
    }
}

fn plan(
    host: bool,
    prefs: &Route,
    remote: Option<&RemoteAudio>,
    profile: &Path,
    defaults: &[Device],
    view: &mut PeerView,
) -> io::Result<Option<Run>> {
    view.phase = if prefs.enabled() {
        "Waiting for peer"
    } else {
        "Off"
    }
    .into();
    if !prefs.enabled() {
        return Ok(None);
    }
    let Some(remote) = remote.filter(|r| !r.offer.certificate.is_empty()) else {
        return Ok(None);
    };
    view.send = prefs.send && remote.offer.receive;
    view.receive = prefs.receive && remote.offer.send;
    if !view.send && !view.receive {
        view.phase = "Waiting for peer audio settings".into();
        return Ok(None);
    }
    let source = if view.send {
        let id = endpoint(
            if host {
                prefs.input.as_deref()
            } else {
                prefs.output.as_deref()
            },
            if host { "input" } else { "output" },
            defaults,
        )?;
        match (cfg!(windows), host) {
            (true, true) => format!("mic:@{id}"),
            (true, false) => format!("loopback:@{id}"),
            (false, true) => format!("pulse-source:{id}"),
            (false, false) => format!("pulse-monitor:{id}"),
        }
    } else {
        "none".into()
    };
    let sink = if view.receive {
        if host {
            let id = endpoint(prefs.output.as_deref(), "output", defaults)?;
            if cfg!(windows) {
                format!("device:@{id}")
            } else {
                format!("pulse-playback:{id}")
            }
        } else if cfg!(windows) {
            let id = prefs
                .input
                .as_deref()
                .ok_or_else(|| io::Error::other("Missing microphone cable"))?;
            format!("device:@{id}")
        } else {
            "pulse-playback:yalis_audio_mic_sink".into()
        }
    } else {
        "stats".into()
    };
    if host && remote.offer.port == 0 {
        return Ok(None);
    }
    Ok(Some(Run {
        bind: if remote.address.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        }
        .parse()
        .unwrap(),
        host,
        profile: profile.into(),
        certificate: remote.offer.certificate.clone(),
        peer: host.then(|| {
            let mut address = remote.address;
            address.set_port(remote.offer.port);
            address
        }),
        source,
        sink,
    }))
}

fn effective_route(host: bool, route: &Route, microphone_ready: bool) -> Route {
    Route {
        receive: route.receive && (host || microphone_ready),
        ..route.clone()
    }
}

pub(super) fn supervise(directory: PathBuf, stop: Arc<AtomicBool>) -> io::Result<()> {
    let root = root();
    std::fs::create_dir_all(&root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
    }
    let log =
        EventLog::new(&crate::startup::log_directory(), "audio")?.with_limit(16 * 1024 * 1024);
    #[cfg(target_os = "linux")]
    let mut microphone_baseline = None;
    #[cfg(target_os = "linux")]
    if let Ok(probe) = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("worker.lock"))
        && probe.try_lock().is_ok()
    {
        match PulseMic::remove_owned() {
            Ok(before) => microphone_baseline = before,
            Err(e) => log.event("audio_cleanup_deferred", e.to_string()),
        }
    }
    let view = Arc::new(Mutex::new(View::default()));
    let catalog_view = view.clone();
    let catalog_stop = stop.clone();
    let catalog = std::thread::spawn(move || inventory(catalog_stop, catalog_view));
    let mut slots = BTreeMap::<String, Slot>::new();
    let mut receipts = BTreeMap::<String, yalis_service::ShortcutReceipt>::new();
    let mut known_status = None;
    let mut current_status = None;
    #[cfg(target_os = "linux")]
    let mut microphone: Option<PulseMic> = None;
    #[cfg(target_os = "linux")]
    let (mut microphone_retry, mut microphone_check, mut microphone_error) =
        (Instant::now(), Instant::now(), None);
    while !stop.load(Ordering::Acquire) {
        let status = current_status.take().or_else(|| {
            desktop_request(&directory, &DesktopRequest::Status {})
                .ok()
                .map(|r| r.status)
        });
        if let Some(current) = &status {
            known_status = Some(current.clone());
        }
        let prefs = read_preferences(known_status.as_ref());
        let mut global_error = prefs.as_ref().err().map(|e| format!("Audio settings: {e}"));
        let prefs = prefs.unwrap_or_default();
        let levels = read_levels();
        if let Err(error) = &levels {
            global_error = Some(error.to_string());
        }
        let host = known_status
            .as_ref()
            .is_some_and(|s| s.settings.role == ConfiguredRole::Host);
        let peers = known_status.as_ref().map(trusted_peers).unwrap_or_default();
        // A certificate can exist in both roles or be re-paired with a
        // different slot. Retire the old owner before opening its replacement.
        slots.retain(|key, slot| {
            peers.iter().any(|p| {
                p.enabled
                    && p.connection.certificate_der_base64 == *key
                    && slot.profile == level_profile(host, p.id)
            })
        });
        #[cfg(not(target_os = "linux"))]
        let microphone_ready = true;
        #[cfg(target_os = "linux")]
        let microphone_ready = {
            let wanted = !host
                && peers.iter().filter(|p| p.enabled).any(|p| {
                    prefs
                        .peers
                        .get(&p.connection.certificate_der_base64)
                        .is_some_and(|r| r.receive)
                });
            let now = Instant::now();
            let missing = microphone
                .as_ref()
                .is_some_and(|m| now >= microphone_check && !m.present().unwrap_or(false));
            if !wanted || missing {
                if microphone.is_some() {
                    // Stop consumers before removing their target. Otherwise
                    // the audio server may move a live feed onto speakers.
                    for slot in slots.values_mut() {
                        slot.running = None;
                    }
                    microphone = None;
                }
                microphone_error = None;
                microphone_retry = now;
                if !wanted {
                    microphone_baseline = None;
                }
            }
            if now >= microphone_check {
                microphone_check = now + Duration::from_secs(2);
            }
            if wanted && microphone.is_none() && now >= microphone_retry {
                let baseline = microphone_baseline.take();
                match PulseMic::new(&log, baseline.as_ref()) {
                    Ok(m) => {
                        microphone = Some(m);
                        microphone_error = None;
                    }
                    Err(e) => {
                        microphone_error = Some(e.to_string());
                        microphone_retry = now + Duration::from_secs(3);
                    }
                }
            }
            if let Some(error) = &microphone_error {
                global_error = Some(error.clone());
            }
            microphone.is_some()
        };
        let mut planned = BTreeMap::new();
        let inventory = view.lock().unwrap();
        let defaults = inventory.defaults.clone();
        for peer in peers.iter().filter(|p| p.enabled) {
            let key = &peer.connection.certificate_der_base64;
            let route = effective_route(
                host,
                &prefs.peers.get(key).cloned().unwrap_or_default(),
                microphone_ready,
            );
            #[cfg(windows)]
            let (route, waiting) = if host {
                inventory.active.resolve(&route, &defaults)
            } else {
                cable::resolve(&route, &inventory)
            };
            #[cfg(not(windows))]
            let waiting: Option<String> = None;
            planned.insert(key.clone(), (route, waiting));
        }
        let clients = if host {
            peers
                .iter()
                .map(|peer| {
                    let key = &peer.connection.certificate_der_base64;
                    let config = prefs.peers.get(key).cloned().unwrap_or_default();
                    let view = inventory.routes.get(key);
                    let level = |enabled: bool, stream: bool| {
                        if !enabled {
                            0
                        } else if stream && view.is_some_and(|v| v.phase == "Streaming") {
                            2
                        } else {
                            1
                        }
                    };
                    (
                        peer.id.to_string(),
                        yalis_service::DeviceMedia {
                            platform: inventory.platforms.get(key).copied(),
                            routes: [
                                level(config.receive, view.is_some_and(|v| v.receive)),
                                level(config.send, view.is_some_and(|v| v.send)),
                            ],
                        },
                    )
                })
                .collect()
        } else {
            BTreeMap::new()
        };
        let overview = yalis_service::DesktopOverview {
            shortcut: None,
            links: None,
            platform: if cfg!(windows) {
                yalis_service::DesktopPlatform::Windows
            } else {
                yalis_service::DesktopPlatform::LinuxX11
            },
            clients,
        };
        drop(inventory);
        let mut offers = BTreeMap::new();
        let mut states = BTreeMap::new();
        for peer in peers.iter().filter(|p| p.enabled) {
            let key = &peer.connection.certificate_der_base64;
            if !slots.contains_key(key) {
                match Slot::new(level_profile(host, peer.id)) {
                    Ok(slot) => {
                        slots.insert(key.clone(), slot);
                    }
                    Err(e) => {
                        states.insert(
                            key.clone(),
                            PeerView {
                                phase: "Retrying".into(),
                                error: Some(e.to_string()),
                                ..PeerView::default()
                            },
                        );
                        continue;
                    }
                }
            }
            let slot = &slots[key];
            let (route, _) = &planned[key];
            let mut peer_overview = overview.clone();
            if host {
                peer_overview.shortcut = Some(yalis_service::ShortcutControl::Host(
                    receipts.get(key).cloned().unwrap_or_default(),
                ));
            }
            offers.insert(
                key.clone(),
                AudioOffer {
                    desktop: Some(peer_overview),
                    certificate: slot.certificate.clone(),
                    port: if !host {
                        slot.running
                            .as_ref()
                            .map_or(0, |r| r.port.load(Ordering::Acquire))
                    } else {
                        0
                    },
                    send: route.send,
                    receive: route.receive,
                },
            );
        }
        let reply = status.as_ref().and_then(|_| {
            desktop_request(
                &directory,
                &DesktopRequest::Audio {
                    poll: AudioPoll { offers },
                },
            )
            .ok()
        });
        let remotes = reply
            .as_ref()
            .filter(|r| r.error.is_none())
            .and_then(|r| r.audio.as_ref())
            .cloned()
            .unwrap_or_default();
        if let Some(error) = reply.as_ref().and_then(|r| r.error.as_ref()) {
            global_error = Some(error.clone());
        }
        let linked = reply
            .as_ref()
            .is_some_and(|r| r.error.is_none() && r.status.phase == "Connected");
        current_status = reply.as_ref().map(|r| r.status.clone());
        receipts.retain(|key, _| {
            peers
                .iter()
                .any(|p| p.enabled && &p.connection.certificate_der_base64 == key)
        });
        if host && linked {
            for remote in &remotes {
                let Some(yalis_service::ShortcutControl::Change(change)) = remote
                    .offer
                    .desktop
                    .as_ref()
                    .and_then(|d| d.shortcut.as_ref())
                else {
                    continue;
                };
                if receipts
                    .get(&remote.peer)
                    .is_some_and(|r| r.id == change.id)
                {
                    continue;
                }
                let result = (|| -> crate::Result<()> {
                    let status = current_status.as_ref().ok_or("Host status unavailable")?;
                    crate::desktop_view::validate_switch(status, change)?;
                    let reply = desktop_request(
                        &directory,
                        &DesktopRequest::SetSwitch {
                            change: change.clone(),
                        },
                    )?;
                    if let Some(e) = reply.error {
                        return Err(e.into());
                    }
                    Ok(())
                })();
                receipts.insert(
                    remote.peer.clone(),
                    yalis_service::ShortcutReceipt {
                        id: change.id.clone(),
                        error: result.err().map(|e| e.to_string()),
                    },
                );
            }
        }
        for peer in peers.iter().filter(|p| p.enabled) {
            let key = &peer.connection.certificate_der_base64;
            let Some(slot) = slots.get_mut(key) else {
                continue;
            };
            let (route, waiting) = &planned[key];
            let mut state = PeerView::default();
            let remote = if linked {
                remotes.iter().find(|r| r.peer == *key)
            } else {
                None
            };
            if let Ok(levels) = &levels
                && let Err(error) = write_level(&slot.profile, levels.get(key))
            {
                global_error = Some(error.to_string());
            }
            match plan(host, route, remote, &slot.profile, &defaults, &mut state) {
                Ok(config) => slot.reconcile(config, &mut state, &log, peer.id),
                Err(e) => {
                    slot.running = None;
                    state.phase = "Retrying".into();
                    state.error = Some(e.to_string());
                }
            }
            if let Some(message) = waiting {
                if !route.enabled() {
                    state.phase = "Waiting for audio device".into();
                }
                state.error.get_or_insert_with(|| message.clone());
            }
            if let Some(e) = &state.error {
                if slot.last_error != *e {
                    log.event("audio_route_error", format!("peer={}; {e}", peer.id));
                    slot.last_error = e.clone();
                }
            } else {
                slot.last_error.clear();
            }
            states.insert(key.clone(), state);
        }
        {
            let mut v = view.lock().unwrap();
            v.phase = if states.values().any(|s| s.phase == "Streaming") {
                "Streaming"
            } else if states.values().any(|s| s.phase == "Connecting") {
                "Connecting"
            } else if prefs.peers.values().any(Route::enabled) {
                "Waiting for peer"
            } else {
                "Off"
            }
            .into();
            v.error = global_error;
            v.peer = states
                .iter()
                .find(|(_, s)| s.send || s.receive)
                .map(|(k, _)| k.clone());
            v.send = states.values().any(|s| s.send);
            v.receive = states.values().any(|s| s.receive);
            v.platforms.retain(|key, _| {
                peers
                    .iter()
                    .any(|p| &p.connection.certificate_der_base64 == key)
            });
            for remote in &remotes {
                if let Some(info) = &remote.offer.desktop {
                    v.platforms.insert(remote.peer.clone(), info.platform);
                }
            }
            v.shared_clients = if linked && !host {
                remotes
                    .iter()
                    .find_map(|r| r.offer.desktop.as_ref())
                    .map(|info| info.clients.clone())
                    .unwrap_or_default()
            } else {
                BTreeMap::new()
            };
            v.available_peers = remotes.iter().map(|r| r.peer.clone()).collect();
            v.routes = states;
            let _ = write_json(&root.join("status.json"), &*v);
        }
        for _ in 0..5 {
            if stop.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    drop(slots);
    #[cfg(target_os = "linux")]
    drop(microphone);
    let _ = catalog.join();
    let _ = std::fs::remove_file(root.join("status.json"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn remote(key: &str, port: u16, send: bool, receive: bool) -> RemoteAudio {
        RemoteAudio {
            peer: key.into(),
            address: "192.0.2.1:24192".parse().unwrap(),
            offer: AudioOffer {
                desktop: None,
                certificate: vec![port as u8],
                port,
                send,
                receive,
            },
        }
    }
    #[test]
    fn unavailable_virtual_mic_disables_receive_without_losing_output_or_saved_consent() {
        let saved = Route {
            send: true,
            receive: true,
            output: Some("speakers".into()),
            input: Some("cable".into()),
        };
        let waiting = effective_route(false, &saved, false);
        assert!(saved.receive && waiting.send && !waiting.receive);
        let mut state = PeerView::default();
        let link = remote("host", 1001, true, true);
        let run = plan(
            false,
            &waiting,
            Some(&link),
            Path::new("client"),
            &[],
            &mut state,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            run.source,
            if cfg!(windows) {
                "loopback:@speakers"
            } else {
                "pulse-monitor:speakers"
            }
        );
        assert_eq!(run.sink, "stats");
        assert!(state.send && !state.receive);
        let ready = effective_route(false, &saved, true);
        let run = plan(
            false,
            &ready,
            Some(&link),
            Path::new("client"),
            &[],
            &mut state,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            run.sink,
            if cfg!(windows) {
                "device:@cable"
            } else {
                "pulse-playback:yalis_audio_mic_sink"
            }
        );
        assert!(state.receive);
        assert_eq!(effective_route(true, &saved, false), saved);
    }
    #[test]
    fn simultaneous_peers_keep_their_own_pins_endpoints_and_consent() {
        let route = Route {
            send: true,
            receive: true,
            input: Some("microphone".into()),
            output: Some("speakers".into()),
        };
        let mut linux = PeerView::default();
        let mut phone = PeerView::default();
        let a = plan(
            true,
            &route,
            Some(&remote("linux", 1001, true, true)),
            Path::new("linux"),
            &[],
            &mut linux,
        )
        .unwrap()
        .unwrap();
        let b = plan(
            true,
            &route,
            Some(&remote("phone", 1002, true, false)),
            Path::new("phone"),
            &[],
            &mut phone,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            a.source,
            if cfg!(windows) {
                "mic:@microphone"
            } else {
                "pulse-source:microphone"
            }
        );
        assert_eq!(b.source, "none");
        assert_eq!(a.sink, b.sink);
        assert_ne!(a.profile, b.profile);
        assert_ne!(a.certificate, b.certificate);
        assert_ne!(a.peer, b.peer);
        assert!(linux.send && linux.receive);
        assert!(!phone.send && phone.receive);
        // A broken/absent phone cannot modify the other route or its consent.
        assert!(
            plan(true, &route, None, Path::new("phone"), &[], &mut phone)
                .unwrap()
                .is_none()
        );
        assert!(linux.send && linux.receive);
        assert_eq!(
            a.source,
            if cfg!(windows) {
                "mic:@microphone"
            } else {
                "pulse-source:microphone"
            }
        );
    }
}
