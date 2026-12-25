use base64::{Engine, engine::general_purpose::STANDARD};
use std::{fs, path::PathBuf};
use yalis_service::{multi_peer::*, *};
struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "yalis-configuration-{}",
            PeerId::generate().unwrap()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn peer(id: u8, large: bool) -> TrustedPeer {
    let mut names = vec![yalis_transport::PEER_NAME.to_owned()];
    if large {
        names.extend((0..260).map(|n| format!("test-device-{id}-{n}.example.test")));
    }
    let c = rcgen::generate_simple_self_signed(names).unwrap();
    TrustedPeer {
        id: format!("{id:032x}").parse().unwrap(),
        label: format!("Device {id}"),
        role: ConfiguredRole::Client,
        enabled: true,
        connect_automatically: id == 1,
        connection: PeerSettings {
            endpoint: format!("127.0.0.1:{}", 24193 + u16::from(id))
                .parse()
                .unwrap(),
            certificate_der_base64: STANDARD.encode(c.cert.der().as_ref()),
        },
    }
}
fn multi() -> MultiPeerSettings {
    let mut old = Settings::initial(ConfiguredRole::Host);
    let a = peer(1, false);
    old.peer = Some(a.connection.clone());
    let mut s = MultiPeerSettings::from_legacy(&old, a.id, &a.label).unwrap();
    s.peers[0] = a;
    s.connect_automatically = true;
    let b = peer(2, false);
    s.cycle_order.push(Destination::Peer(b.id));
    s.peers.push(b);
    s
}
#[test]
fn load_never_migrates_and_explicit_upgrade_keeps_one_original_lf_backup_and_identity() {
    let directory = Directory::new();
    let path = directory.0.join("state");
    prepare_pilot_identity(&path).unwrap();
    let config = multi();
    let mut legacy = Settings::initial(ConfiguredRole::Host);
    legacy.peer = Some(config.peers[0].connection.clone());
    let settings = path.join("settings.toml");
    legacy.save(&settings).unwrap();
    let original = fs::read(&settings).unwrap();
    let key = fs::read(path.join("private-key.der")).unwrap();
    let cert = fs::read(path.join("certificate.der")).unwrap();
    assert_eq!(
        Configuration::load(&settings).unwrap(),
        Configuration::Pair(legacy.clone())
    );
    assert_eq!(fs::read(&settings).unwrap(), original);
    assert!(!path.join("settings-v1.backup.toml").exists());
    Configuration::Multi(config.clone())
        .save(&settings)
        .unwrap();
    assert_eq!(
        fs::read(path.join("settings-v1.backup.toml")).unwrap(),
        original
    );
    let mut changed = config.clone();
    changed.cycle_order.swap(0, 2);
    changed.peers[0].label = "Renamed".into();
    Configuration::Multi(changed.clone())
        .save(&settings)
        .unwrap();
    assert_eq!(
        Configuration::load(&settings).unwrap(),
        Configuration::Multi(changed.clone())
    );
    assert_eq!(
        fs::read(path.join("settings-v1.backup.toml")).unwrap(),
        original
    );
    assert_eq!(fs::read(path.join("private-key.der")).unwrap(), key);
    assert_eq!(fs::read(path.join("certificate.der")).unwrap(), cert);
    let loaded = PilotConfig::load_application(&path).unwrap();
    assert_eq!(loaded.multi, Some(changed));
    assert!(PilotConfig::load(&path, ConfiguredRole::Host).is_err());
    let invalid = Configuration::Multi({
        let mut c = config;
        c.peers[1].connection = c.peers[0].connection.clone();
        c
    });
    let before = fs::read(&settings).unwrap();
    assert!(invalid.save(&settings).is_err());
    assert_eq!(fs::read(&settings).unwrap(), before);
}
#[test]
fn manual_connections_preserve_trust_and_automatic_intent_and_downgrade_cannot_revive_it() {
    let mut settings = multi();
    let original = settings.clone();
    let config = Configuration::Multi(settings.clone());
    let mut intent = ConnectionIntent::automatic(&config);
    assert_eq!(
        intent.peers.iter().copied().collect::<Vec<_>>(),
        vec![settings.peers[0].id]
    );
    intent.peer(&config, settings.peers[1].id, true).unwrap();
    intent.peer(&config, settings.peers[0].id, false).unwrap();
    assert_eq!(
        intent.peers.iter().copied().collect::<Vec<_>>(),
        vec![settings.peers[1].id]
    );
    assert_eq!(settings, original);
    intent.disconnect();
    assert!(!intent.wanted());
    intent.connect_all(&config).unwrap();
    assert_eq!(intent.peers.len(), 2);
    assert!(config.into_pair().is_err());
    settings.peers.remove(0);
    settings.cycle_order = vec![Destination::Host, Destination::Peer(settings.peers[0].id)];
    let pair = Configuration::Multi(settings.clone()).into_pair().unwrap();
    assert!(!pair.connect_automatically);
    settings.peers[0].enabled = false;
    assert!(Configuration::Multi(settings.clone()).into_pair().is_err());
    let empty = ConnectionIntent::automatic(&Configuration::Multi(settings));
    assert!(!empty.wanted());
}
#[test]
fn existing_v1_desktop_requests_cannot_truncate_a_multi_roster() {
    let (owner, control) = DesktopOwner::new(Settings::initial(ConfiguredRole::Host));
    owner
        .status
        .lock()
        .unwrap()
        .set_configuration(Configuration::Multi(multi()));
    let settings = owner.status.lock().unwrap().settings.clone();
    let reply = control.dispatch(DesktopRequest::Save { settings });
    assert!(reply.error.unwrap().contains("preserve"));
    assert!(owner.actions.try_recv().is_err());
    let reply = control.dispatch(DesktopRequest::Features {
        poll: FeaturePoll::default(),
    });
    assert!(reply.error.is_none() && reply.features.is_none());
}
#[cfg(unix)]
#[test]
fn private_control_can_publish_a_full_large_roster_and_keeps_input_out_of_its_api() {
    use std::os::unix::fs::PermissionsExt;
    let directory = Directory::new();
    let mut settings = multi();
    settings.peers = (1..=16).map(|id| peer(id, true)).collect();
    settings.cycle_order = std::iter::once(Destination::Host)
        .chain(settings.peers.iter().map(|p| Destination::Peer(p.id)))
        .collect();
    settings.validate().unwrap();
    let (owner, control) = DesktopOwner::new(Settings::initial(ConfiguredRole::Host));
    owner
        .status
        .lock()
        .unwrap()
        .set_configuration(Configuration::Multi(settings.clone()));
    let server = LocalControlServer::start(&directory.0, control).unwrap();
    let reply = desktop_request(&directory.0, &DesktopRequest::Status {}).unwrap();
    assert!(serde_json::to_vec(&reply).unwrap().len() > 64 * 1024);
    assert_eq!(reply.status.multi.unwrap().settings, settings);
    assert!(owner.actions.try_recv().is_err());
    assert_eq!(
        fs::metadata(directory.0.join("control.sock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    drop(server);
}

#[test]
fn multi_ui_mailbox_poll_does_not_enqueue_lifecycle_or_input_actions() {
    use interactions::*;
    let (owner, control) = DesktopOwner::new(Settings::initial(ConfiguredRole::Host));
    owner
        .status
        .lock()
        .unwrap()
        .set_configuration(Configuration::Multi(multi()));
    let attached = owner.interactions.attach().unwrap();
    attached
        .try_control(InteractionControl::ClipboardCancel { id: 7 })
        .unwrap();
    let reply = control.dispatch(DesktopRequest::Interactions {
        poll: InteractionPoll::default(),
    });
    assert!(reply.error.is_none());
    assert!(reply.features.is_none());
    let extra = reply.interactions.unwrap();
    assert_eq!(extra.generation, attached.generation());
    assert_eq!(extra.control.unwrap().0, 1);
    assert!(owner.actions.try_recv().is_err());
}

#[test]
fn installer_handoff_preserves_manual_intent_and_revalidates_devices() {
    let directory = Directory::new();
    let mut settings = multi();
    let config = Configuration::Multi(settings.clone());
    let mut intent = ConnectionIntent::automatic(&config);
    assert!(intent.wanted());
    intent.disconnect();
    intent.save_for_update(&directory.0).unwrap();
    assert!(!directory.0.join("update-intent.json").exists());
    fs::write(directory.0.join("update-request"), "").unwrap();
    intent.save_for_update(&directory.0).unwrap();
    assert!(!ConnectionIntent::for_start(&directory.0, &config).wanted());
    intent.peer(&config, settings.peers[1].id, true).unwrap();
    intent.save_for_update(&directory.0).unwrap();
    assert_eq!(ConnectionIntent::for_start(&directory.0, &config), intent);
    settings.peers[1].enabled = false;
    assert!(!ConnectionIntent::for_start(&directory.0, &Configuration::Multi(settings)).wanted());
    fs::remove_file(directory.0.join("update-request")).unwrap();
    assert_eq!(
        ConnectionIntent::for_start(&directory.0, &config),
        ConnectionIntent::automatic(&config)
    );
}

#[test]
fn switch_change_preserves_other_settings_and_rejects_stale_edits() {
    use yalis_service::{Configuration, ConfiguredRole, Settings, ShortcutChange};
    let original = Settings::initial(ConfiguredRole::Host);
    let mut config = Configuration::Pair(original.clone());
    let change = ShortcutChange {
        id: "1".repeat(32),
        before: vec![[7, 69]],
        after: vec![[7, 224], [7, 66]],
    };
    config.remap_switch(&change).unwrap();
    let mut expected = original;
    expected.switch = config.common().switch.clone();
    assert_eq!(config.common(), expected);
    assert_eq!(
        expected
            .switch
            .iter()
            .map(|k| [k.page, k.usage])
            .collect::<Vec<_>>(),
        change.after
    );
    assert!(config.remap_switch(&change).is_err());
}
