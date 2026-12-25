use base64::{Engine, engine::general_purpose::STANDARD};
use std::{fs, path::PathBuf};
use yalis_service::{ConfiguredRole, PeerSettings, SETTINGS_LIMIT, Settings, SwitchKey};

fn settings() -> Settings {
    Settings {
        schema_version: 1,
        role: ConfiguredRole::Client,
        start_automatically: true,
        connect_automatically: false,
        repeat: yalis_service::RepeatSettings::System {},
        switch: vec![SwitchKey { page: 7, usage: 71 }],
        peer: None,
    }
}

struct TestDirectory(PathBuf);
impl TestDirectory {
    fn new() -> Self {
        let mut random = [0; 16];
        getrandom::fill(&mut random).unwrap();
        let path = std::env::temp_dir().join(format!("yalis-settings-{:x?}", random));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for TestDirectory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn invalid_update_preserves_existing_settings_and_private_mode() {
    let directory = TestDirectory::new();
    let path = directory.0.join("settings.toml");
    let mut configured = settings();
    configured.save(&path).unwrap();
    let original = fs::read(&path).unwrap();
    assert!(!original.contains(&b'\r'));
    assert_eq!(Settings::load(&path).unwrap(), configured);
    configured.connect_automatically = true;
    assert!(configured.save(&path).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
    configured.connect_automatically = false;
    configured.start_automatically = false;
    configured.save(&path).unwrap();
    assert_eq!(Settings::load(&path).unwrap(), configured);
    assert_eq!(fs::read_dir(&directory.0).unwrap().count(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn schema_limits_and_unknown_privileged_options_fail_closed() {
    let text = settings().encode().unwrap();
    for text in [
        text.replacen("schema_version = 1", "schema_version = 2", 1),
        format!("worker_command = 'untrusted.exe'\n{text}"),
        format!("model_only = true\n{text}"),
        " ".repeat(SETTINGS_LIMIT + 1),
    ] {
        assert!(Settings::parse(&text).is_err());
    }
    let mut invalid = settings();
    invalid.switch.push(invalid.switch[0]);
    assert!(invalid.validate().is_err());
    invalid.switch.clear();
    assert!(invalid.validate().is_err());
}

#[test]
fn repeat_defaults_remain_compatible_and_custom_values_are_strict() {
    use yalis_service::RepeatSettings;
    let mut configured = settings();
    let text = configured.encode().unwrap();
    let legacy = text.replace("[repeat]\nmode = \"system\"\n", "");
    assert!(!legacy.contains("[repeat]"));
    assert_eq!(
        Settings::parse(&legacy).unwrap().repeat,
        RepeatSettings::System {}
    );
    configured.repeat = RepeatSettings::Custom {
        delay_ms: 200,
        rate_hz: 35,
    };
    assert_eq!(
        Settings::parse(&configured.encode().unwrap()).unwrap(),
        configured
    );
    configured.repeat = RepeatSettings::Custom {
        delay_ms: 200,
        rate_hz: 0,
    };
    assert!(configured.encode().is_err());
    assert!(
        Settings::parse(&text.replace(
            "mode = \"system\"",
            "mode = \"system\"\ncommand = 'bad.exe'"
        ))
        .is_err()
    );
}

#[test]
fn auto_connection_requires_an_explicit_parseable_certificate() {
    let certificate = rcgen::generate_simple_self_signed(vec!["yalis.local".into()]).unwrap();
    let mut configured = settings();
    configured.connect_automatically = true;
    configured.peer = Some(PeerSettings {
        endpoint: "192.0.2.10:24851".parse().unwrap(),
        certificate_der_base64: STANDARD.encode(certificate.cert.der()),
    });
    let text = configured.encode().unwrap();
    assert_eq!(Settings::parse(&text).unwrap(), configured);
    let peer = configured.peer.as_mut().unwrap();
    peer.certificate_der_base64 = STANDARD.encode(b"not a certificate");
    assert!(configured.validate().is_err());
    configured.peer.as_mut().unwrap().certificate_der_base64 =
        STANDARD.encode(certificate.cert.der());
    for endpoint in [
        "0.0.0.0:24851",
        "224.0.0.1:24851",
        "255.255.255.255:24851",
        "127.0.0.1:0",
    ] {
        configured.peer.as_mut().unwrap().endpoint = endpoint.parse().unwrap();
        assert!(configured.validate().is_err());
    }
}
