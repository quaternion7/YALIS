use base64::{Engine, engine::general_purpose::STANDARD};
use std::path::PathBuf;
use yalis_service::*;
struct Directory(PathBuf);
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
#[test]
fn explicit_pilot_preparation_preserves_keys_and_check_never_starts_native_input() {
    let mut random = [0; 16];
    getrandom::fill(&mut random).unwrap();
    let root = Directory(
        std::env::temp_dir().join(format!("yalis-pilot-{}", u128::from_le_bytes(random))),
    );
    prepare_pilot_identity(&root.0).unwrap();
    let public = pilot_public_identity(&root.0).unwrap();
    assert_eq!(
        STANDARD.decode(&public).unwrap(),
        std::fs::read(root.0.join("certificate.der")).unwrap()
    );
    let key = std::fs::read(root.0.join("private-key.der")).unwrap();
    assert!(prepare_pilot_identity(&root.0).is_err());
    assert_eq!(key, std::fs::read(root.0.join("private-key.der")).unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(root.0.join("private-key.der"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    let mut settings = Settings {
        schema_version: 1,
        role: ConfiguredRole::Client,
        start_automatically: false,
        connect_automatically: true,
        repeat: RepeatSettings::System {},
        switch: vec![SwitchKey {
            page: 7,
            usage: 0x45,
        }],
        peer: Some(PeerSettings {
            endpoint: "127.0.0.1:24192".parse().unwrap(),
            certificate_der_base64: public,
        }),
    };
    settings.save(&root.0.join("settings.toml")).unwrap();
    PilotConfig::load(&root.0, ConfiguredRole::Client).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_yalis-pilot"))
        .arg("--check")
        .arg(&root.0)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("creates_input=false")
    );
    settings.start_automatically = true;
    settings.save(&root.0.join("settings.toml")).unwrap();
    assert!(PilotConfig::load(&root.0, ConfiguredRole::Client).is_err());
}
