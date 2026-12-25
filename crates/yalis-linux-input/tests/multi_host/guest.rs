//! Exercise both Linux roles using only private devices in an offline VM.
use super::*;
use std::fs;
use tokio::time::sleep;
use yalis_service::interactions::*;

const FILE: &[u8] = b"test file\0\x01\xff";

async fn wait_for(path: &str, seconds: u64) -> bool {
    timeout(Duration::from_secs(seconds), async {
        while !std::path::Path::new(path).exists() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .is_ok()
}

async fn clipboard(hub: Arc<InteractionHub>) {
    let image = fs::read("/opt/yalis/yalis.png").unwrap();
    let mut poll = InteractionPoll {
        capabilities: UiCapabilities {
            selector: true,
            text: true,
            png: true,
            files: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut packets = std::collections::VecDeque::new();
    loop {
        poll.data = packets.front().cloned();
        let reply = hub.poll(poll.clone()).unwrap();
        poll.generation = reply.generation;
        if poll.data.is_some() && reply.accepted_data == poll.sequence_data {
            packets.pop_front();
        }
        poll.sequence_data = reply.accepted_data + 1;
        if let Some((seq, packet)) = reply.control
            && seq > poll.ack_control
        {
            let payload = match packet {
                InteractionControl::ClipboardRead { id, formats }
                    if std::path::Path::new("offer-file").exists() =>
                {
                    assert!(formats.contains(&ClipboardFormat::File));
                    packets.push_back(ClipboardData::FileOffer {
                        id,
                        path: "/source/vm-example.dat".into(),
                        size: FILE.len() as u64,
                    });
                    None
                }
                InteractionControl::FileChoice { id, copy: true } => {
                    Some((id, ClipboardFormat::File, FILE))
                }
                InteractionControl::ClipboardRead { id, formats }
                    if std::path::Path::new("offer-image").exists() =>
                {
                    assert!(formats.contains(&ClipboardFormat::Png));
                    Some((id, ClipboardFormat::Png, image.as_slice()))
                }
                InteractionControl::ClipboardRead { id, .. } => {
                    if std::path::Path::new("change-focus").exists() {
                        fs::write("request-pending", b"").unwrap();
                        assert!(wait_for("focus-moved", 3).await);
                        sleep(Duration::from_millis(300)).await;
                    } else {
                        println!("YALIS_CHECK clipboard_request=true");
                    }
                    Some((id, ClipboardFormat::Text, b"guest-paste".as_slice()))
                }
                _ => None,
            };
            if let Some((id, format, text)) = payload {
                packets.extend([
                    ClipboardData::Start {
                        id,
                        format,
                        size: text.len(),
                    },
                    ClipboardData::Chunk {
                        id,
                        offset: 0,
                        data: STANDARD.encode(text),
                    },
                    ClipboardData::End { id },
                ]);
            }
            poll.ack_control = seq;
        }
        sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Only the offline YALIS guest. Sends input through its private virtual seat."]
async fn guest_native_client() {
    assert!(
        fs::read_to_string("/proc/cmdline")
            .unwrap()
            .split_whitespace()
            .any(|s| s == "yalis.features=1")
    );
    assert_eq!(
        fs::read_to_string("/etc/hostname").unwrap().trim(),
        "yalis-guest"
    );
    let dir = PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap()).join("yalis");
    prepare_pilot_identity(&dir).unwrap();
    let hc = credentials();
    let mut server = Settings::initial(ConfiguredRole::Host);
    server.connect_automatically = true;
    server.peer = Some(PeerSettings {
        endpoint: "127.0.0.1:24193".parse().unwrap(),
        certificate_der_base64: pilot_public_identity(&dir).unwrap(),
    });
    let config = MultiPeerSettings::from_legacy(&server, id(1), "Guest").unwrap();
    let public = STANDARD.encode(&hc.certificate);
    let (port, endpoint) = source_channel();
    let (mut host, handle) = MultiPeerHost::bind(
        &config,
        "127.0.0.1:0".parse().unwrap(),
        hc,
        port,
        WorkerMode::Native,
    )
    .unwrap();
    let hub = Arc::new(InteractionHub::default());
    host.set_interactions(hub.clone(), None).unwrap();
    let mut client = Settings::initial(ConfiguredRole::Client);
    client.connect_automatically = true;
    client.peer = Some(PeerSettings {
        endpoint: host.local_addr().unwrap(),
        certificate_der_base64: public,
    });
    let cfg =
        Configuration::Multi(MultiPeerSettings::from_legacy(&client, id(2), "Test host").unwrap());
    cfg.save(&dir.join("settings.toml")).unwrap();
    fs::write(dir.join("desktop-preferences.json"),br#"{
        "event_sounds":false,
        "device_edges":[{"target":{"kind":"host"},"enabled":true,"edge":"right","allow_held_key":true,"modifier":"ctrl"}]
    }"#).unwrap();
    let clipboard = tokio::spawn(clipboard(hub.clone()));
    let host = tokio::spawn(host.run());
    let (physical, events) = mpsc::channel(32);
    let (status, mut state) = watch::channel(State {
        phase: HostPhase::Local,
        session: None,
        ack: 0,
        route: 0,
    });
    let (_progress, progressing) = watch::channel(true);
    let source = tokio::spawn(model_source(
        endpoint,
        events,
        status,
        Trace::default(),
        progressing,
        true,
    ));
    let mut service = tokio::process::Command::new("/opt/yalis/yalis-service")
        .arg("--state")
        .arg(&dir)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut network = handle.subscribe();
    until(&mut network, |s| s.connected == 1).await;
    fs::write("paired", b"").unwrap();
    timeout(Duration::from_secs(30), async {
        while !std::path::Path::new("receiver.ready").exists() {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        desktop_request(&dir, &DesktopRequest::Status {})
            .unwrap()
            .status
            .phase,
        "Connected"
    );
    let send = |events| async { physical.send(events).await.unwrap() };
    let down = |key| PhysicalInput::Down(Input::key(key));
    let up = |key| PhysicalInput::Up(Input::key(key));
    send(switch()).await;
    until(&mut state, |s| s.phase == HostPhase::Remote).await;
    sleep(Duration::from_millis(450)).await;
    for key in [4, 5, 5, 6] {
        send(vec![down(key), up(key)]).await;
    }
    send(vec![down(0xe1), down(7), up(7), up(0xe1)]).await;
    until(&mut state, |s| s.ack >= 12).await;
    for input in [
        PhysicalInput::Motion { x: 24, y: 18 },
        PhysicalInput::Down(Input::Button(1)),
        PhysicalInput::Up(Input::Button(1)),
        PhysicalInput::Wheel {
            horizontal: 0,
            vertical: 120,
        },
    ] {
        send(vec![input]).await;
        sleep(Duration::from_millis(90)).await;
    }
    send(vec![down(0xe0), down(0x45), up(0x45), up(0xe0)]).await;
    sleep(Duration::from_millis(1400)).await;
    assert_eq!(state.borrow().phase, HostPhase::Remote);
    send(vec![down(0xe0)]).await;
    for _ in 0..20 {
        if state.borrow().phase != HostPhase::Remote {
            break;
        }
        send(vec![PhysicalInput::Motion { x: 220, y: 0 }]).await;
        sleep(Duration::from_millis(25)).await;
    }
    sleep(Duration::from_millis(300)).await;
    send(vec![up(0xe0)]).await;
    sleep(Duration::from_millis(200)).await;
    let edge = state.borrow().phase == HostPhase::Local;
    println!("YALIS_CHECK ctrl_right_edge={edge}");
    if !edge {
        send(switch()).await;
        until(&mut state, |s| s.phase == HostPhase::Local).await;
    }
    // Direct selection before F12 is released, then tap to go back.
    sleep(Duration::from_millis(250)).await;
    send(vec![down(0x45)]).await;
    sleep(Duration::from_millis(35)).await;
    send(vec![down(0x3b)]).await;
    until(&mut state, |s| s.phase == HostPhase::Remote).await;
    println!("YALIS_CHECK held_f12_f2=true");
    send(vec![up(0x3b), up(0x45)]).await;
    sleep(Duration::from_millis(250)).await;
    send(switch()).await;
    until(&mut state, |s| s.phase == HostPhase::Local).await;
    println!("YALIS_CHECK f12_roundtrip=true");
    if std::env::var_os("YALIS_PLASMA_EXTRAS").is_some() {
        sleep(Duration::from_millis(300)).await;
        send(switch()).await;
        until(&mut state, |s| s.phase == HostPhase::Remote).await;
        sleep(Duration::from_millis(600)).await;
        send(vec![down(0x45)]).await;
        sleep(Duration::from_millis(950)).await;
        send(vec![up(0x45)]).await;
        sleep(Duration::from_millis(200)).await;
        assert_eq!(
            state.borrow().phase,
            HostPhase::Remote,
            "hold switched before Enter"
        );
        send(vec![down(0x28), up(0x28)]).await;
        sleep(Duration::from_millis(850)).await;
        let confirmed = state.borrow().phase == HostPhase::Local;
        println!("YALIS_CHECK selector_enter={confirmed}");
        if confirmed {
            send(switch()).await;
            until(&mut state, |s| s.phase == HostPhase::Remote).await;
        } else {
            send(vec![down(0x29), up(0x29)]).await;
        }
        sleep(Duration::from_millis(750)).await;
        let paste = || vec![down(0xe0), down(0x45), up(0x45), up(0xe0)];
        fs::write("offer-image", b"").unwrap();
        send(paste()).await;
        let image_ok = wait_for("image-matched", 3).await;
        println!("YALIS_CHECK clipboard_png={image_ok}");
        fs::remove_file("offer-image").unwrap();
        sleep(Duration::from_millis(300)).await;
        fs::write("change-focus", b"").unwrap();
        send(paste()).await;
        assert!(wait_for("focus-restored", 6).await);
        fs::write("offer-file", b"").unwrap();
        send(paste()).await;
        let saved = wait_for("vm-saved.dat", 14).await && fs::read("vm-saved.dat").unwrap() == FILE;
        println!("YALIS_CHECK saved_file={saved}");

        // Change the rule while connected. A disabled corner must not fire.
        let gate = dir.join("edge-switching.json");
        fs::write(&gate, br#"{"enabled":false}"#).unwrap();
        fs::write(dir.join("desktop-preferences.json"),br#"{
            "event_sounds":false,
            "device_edges":[{"target":{"kind":"host"},"enabled":true,"edge":"bottom_left","allow_held_key":true,"modifier":"shift"}]
        }"#).unwrap();
        sleep(Duration::from_millis(1200)).await;
        for enabled in [false, true] {
            if enabled {
                fs::write(&gate, br#"{"enabled":true}"#).unwrap();
                sleep(Duration::from_millis(300)).await;
            }
            for _ in 0..8 {
                send(vec![PhysicalInput::Motion { x: 220, y: -130 }]).await;
                sleep(Duration::from_millis(30)).await;
            }
            send(vec![down(0xe5)]).await;
            for _ in 0..14 {
                if state.borrow().phase != HostPhase::Remote {
                    break;
                }
                send(vec![PhysicalInput::Motion { x: -220, y: 130 }]).await;
                sleep(Duration::from_millis(30)).await;
            }
            sleep(Duration::from_millis(400)).await;
            send(vec![up(0xe5)]).await;
            let returned = state.borrow().phase == HostPhase::Local;
            println!("YALIS_CHECK corner_enabled_{enabled}_returned={returned}");
            if returned {
                break;
            }
        }
        // Pause this peer while it owns the route, then allow it back. Only
        // the Host changes intent. The Client must reconnect on its own.
        assert_eq!(state.borrow().phase, HostPhase::Local);
        sleep(Duration::from_millis(300)).await;
        send(switch()).await;
        until(&mut state, |s| s.phase == HostPhase::Remote).await;
        handle.disconnect_peer(id(1));
        until(&mut network, |s| s.connected == 0).await;
        until(&mut state, |s| s.phase == HostPhase::Local).await;
        sleep(Duration::from_millis(800)).await;
        handle.connect_peer(id(1)).unwrap();
        timeout(
            Duration::from_secs(12),
            network.wait_for(|s| s.connected == 1),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(state.borrow().phase, HostPhase::Local);
        assert!(service.try_wait().unwrap().is_none());
        send(switch()).await;
        until(&mut state, |s| s.phase == HostPhase::Remote).await;
        sleep(Duration::from_millis(850)).await;
        send(vec![down(0x1d), up(0x1d)]).await;
        assert!(wait_for("recovered-input", 3).await);
        println!("YALIS_CHECK recovered_input=pass");
    }
    handle.stop();
    host.await.unwrap().unwrap();
    source.await.unwrap();
    clipboard.abort();
    service.kill().await.unwrap();
}

// Drive the packaged Host through disposable evdev devices. Observe both
// uinput destinations independently, not just the coordinator's route flag.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Only the offline YALIS guest. Grabs its own synthetic keyboard/mouse."]
async fn guest_native_host() {
    use evdev::{
        AttributeSet, Device, InputEvent, KeyCode, RelativeAxisCode, uinput::VirtualDevice,
    };
    assert!(
        fs::read_to_string("/proc/cmdline")
            .unwrap()
            .split_whitespace()
            .any(|s| s == "yalis.features=1")
    );
    assert_eq!(
        fs::read_to_string("/etc/hostname").unwrap().trim(),
        "yalis-guest"
    );
    fn nodes() -> Vec<(PathBuf, Device)> {
        evdev::enumerate()
            .filter(|(_, d)| {
                matches!(
                    d.name(),
                    Some("YALIS Virtual Keyboard" | "YALIS Virtual Mouse")
                )
            })
            .map(|(path, d)| {
                d.set_nonblocking(true).unwrap();
                (path, d)
            })
            .collect()
    }
    fn batch(dev: &mut VirtualDevice) {
        dev.emit(&[InputEvent::new(1, 30, 1), InputEvent::new(1, 30, 0)])
            .unwrap();
        dev.emit(&[InputEvent::new(2, 0, 9), InputEvent::new(2, 1, -3)])
            .unwrap();
        dev.emit(&[InputEvent::new(1, 272, 1), InputEvent::new(1, 272, 0)])
            .unwrap();
    }
    fn check(nodes: &mut [(PathBuf, Device)], delivered: bool) {
        assert_eq!(nodes.len(), 2);
        let mut seen = vec![];
        for (_, dev) in nodes {
            loop {
                match dev.fetch_events() {
                    Ok(events) => seen.extend(
                        events
                            .filter(|e| matches!(e.event_type().0, 1 | 2))
                            .map(|e| (e.event_type().0, e.code(), e.value())),
                    ),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("{e}"),
                }
            }
        }
        seen.sort();
        let expected = vec![
            (1, 30, 0),
            (1, 30, 1),
            (1, 272, 0),
            (1, 272, 1),
            (2, 0, 9),
            (2, 1, -3),
        ];
        if delivered {
            assert_eq!(seen, expected);
        } else {
            assert!(seen.is_empty(), "{seen:?}");
        }
    }
    let mut keys = AttributeSet::<KeyCode>::new();
    for k in [
        KeyCode::KEY_A,
        KeyCode::KEY_ENTER,
        KeyCode::KEY_F12,
        KeyCode::KEY_LEFTCTRL,
        KeyCode::BTN_LEFT,
    ] {
        keys.insert(k);
    }
    let mut axes = AttributeSet::<RelativeAxisCode>::new();
    axes.insert(RelativeAxisCode::REL_X);
    axes.insert(RelativeAxisCode::REL_Y);
    let mut dev = VirtualDevice::builder()
        .unwrap()
        .name("Guest test seat")
        .with_keys(&keys)
        .unwrap()
        .with_relative_axes(&axes)
        .unwrap()
        .build()
        .unwrap();
    let path = dev
        .enumerate_dev_nodes_blocking()
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    // devtmpfs exposes the synthetic seat before udev grants input access.
    assert!(
        std::process::Command::new("udevadm")
            .args(["settle", "--timeout=5"])
            .status()
            .unwrap()
            .success()
    );
    let config = std::env::current_dir().unwrap().join("test-host");
    fs::create_dir(&config).unwrap();
    let dir = config.join("yalis");
    prepare_pilot_identity(&dir).unwrap();
    fs::write(dir.join("host-inputs"), path.to_str().unwrap()).unwrap();
    let cc = credentials();
    let mut settings = Settings::initial(ConfiguredRole::Host);
    settings.connect_automatically = true;
    settings.peer = Some(PeerSettings {
        endpoint: "127.0.0.1:24193".parse().unwrap(),
        certificate_der_base64: STANDARD.encode(&cc.certificate),
    });
    Configuration::Multi(MultiPeerSettings::from_legacy(&settings, id(1), "Guest Client").unwrap())
        .save(&dir.join("settings.toml"))
        .unwrap();
    let hc = PilotConfig::load_application(&dir).unwrap().credentials;
    let ep =
        PeerEndpoint::bind_registry("127.0.0.1:24193".parse().unwrap(), cc, vec![hc.certificate])
            .unwrap();
    let mut service = tokio::process::Command::new("/opt/yalis/yalis-service")
        .arg("--state")
        .arg(&dir)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    sleep(Duration::from_millis(700)).await;
    let mut local = nodes();
    let info = desktop_request(&dir, &DesktopRequest::Status {})
        .unwrap()
        .status;
    assert_eq!(local.len(), 2, "{} {:?}", info.phase, info.error);
    let link = ep
        .connect("127.0.0.1:24192".parse().unwrap())
        .await
        .unwrap();
    let mut client = ClientSession::start_coordinated(
        link.clone(),
        WorkerSpec {
            executable: "/opt/yalis/yalis-input-worker".into(),
            mode: WorkerMode::Native,
        },
    )
    .await
    .unwrap();
    client.set_interactions(Arc::new(InteractionHub::default()));
    let mut route = client.route_status();
    let task = tokio::spawn(async move { client.run().await });
    sleep(Duration::from_millis(600)).await;
    let mut remote: Vec<_> = nodes()
        .into_iter()
        .filter(|(path, _)| !local.iter().any(|(p, _)| p == path))
        .collect();
    for dst in ["Host", "Client", "Host"] {
        if *route.borrow() != dst {
            dev.emit(&[InputEvent::new(1, 88, 1), InputEvent::new(1, 88, 0)])
                .unwrap();
            until(&mut route, |s| *s == dst).await;
            sleep(Duration::from_millis(100)).await;
        }
        batch(&mut dev);
        sleep(Duration::from_millis(190)).await;
        check(&mut local, dst == "Host");
        check(&mut remote, dst == "Client");
        println!("YALIS_CHECK native_host_route={dst} key_click_motion=exact other_route=empty");
    }
    fs::write(dir.join("desktop-preferences.json"),br#"{
        "event_sounds":false,
        "device_edges":[{"target":{"kind":"peer","id":"00000000000000000000000000000001"},"enabled":true,"edge":"bottom_left","allow_held_key":true,"modifier":"ctrl"}]
    }"#).unwrap();
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let mut tray = tokio::process::Command::new("/opt/yalis/yalis")
        .env("XDG_CONFIG_HOME", &config)
        .env("GDK_BACKEND", if wayland { "wayland" } else { "x11" })
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    sleep(Duration::from_secs(3)).await;
    assert!(tray.try_wait().unwrap().is_none());
    let xdo = |args: &[&str]| {
        assert!(
            std::process::Command::new("xdotool")
                .args(args)
                .status()
                .unwrap()
                .success()
        )
    };
    // Xvfb has no libinput seat. Its pointer and modifier must be set on X.
    // KWin receives the events through the selected evdev device.
    if wayland {
        dev.emit(&[InputEvent::new(1, 29, 1)]).unwrap();
    } else {
        xdo(&["mousemove", "320", "240", "keydown", "Control_L"]);
    }
    sleep(Duration::from_millis(300)).await;
    assert_eq!(*route.borrow(), "Host");
    if wayland {
        for _ in 0..6 {
            dev.emit(&[InputEvent::new(2, 0, -500), InputEvent::new(2, 1, 500)])
                .unwrap();
            sleep(Duration::from_millis(12)).await;
        }
    } else {
        xdo(&["mousemove", "0", "10000"]);
    }
    until(&mut route, |dst| *dst == "Client").await;
    if wayland {
        dev.emit(&[InputEvent::new(1, 29, 0)]).unwrap();
    } else {
        xdo(&["keyup", "Control_L", "mousemove", "320", "240"]);
    }
    sleep(Duration::from_millis(200)).await;
    dev.emit(&[InputEvent::new(1, 88, 1), InputEvent::new(1, 88, 0)])
        .unwrap();
    until(&mut route, |dst| *dst == "Host").await;
    println!("YALIS_CHECK native_host_ctrl_corner=pass evdev_pointer={wayland}");
    tray.kill().await.unwrap();
    service.kill().await.unwrap();
    let mut reader = evdev::raw_stream::RawDevice::open(path).unwrap();
    reader.grab().unwrap();
    reader.ungrab().unwrap();
    println!("YALIS_CHECK native_host_grab_after_exit=released");
    link.close();
    let _ = timeout(Duration::from_secs(3), task).await;
}
