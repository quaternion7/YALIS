#![cfg(unix)]
use std::{
    fs,
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
};
use yalis_service::*;
#[test]
fn local_control_is_private_bounded_and_has_no_input_commands() {
    let path = std::env::temp_dir().join(format!("yalis-control-{}", std::process::id()));
    fs::create_dir(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    let settings = Settings {
        schema_version: 1,
        role: ConfiguredRole::Client,
        start_automatically: false,
        connect_automatically: false,
        repeat: RepeatSettings::System {},
        switch: vec![SwitchKey { page: 7, usage: 69 }],
        peer: None,
    };
    let (owner, control) = DesktopOwner::new(settings.clone());
    let server = LocalControlServer::start(&path, control.clone()).unwrap();
    // A second launch must neither unlink the live socket nor take ownership.
    assert!(LocalControlServer::start(&path, control).is_err());
    assert_eq!(
        fs::metadata(path.join("control.sock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        desktop_request(&path, &DesktopRequest::Status {})
            .unwrap()
            .status
            .route,
        "Host"
    );
    owner.quality.connected(true);
    let first = desktop_request(&path, &DesktopRequest::Monitor { enabled: true }).unwrap();
    assert_eq!(first.quality.unwrap().response_delay_us, None);
    owner.quality.record(std::time::Duration::from_millis(250));
    let measured = desktop_request(&path, &DesktopRequest::Monitor { enabled: true }).unwrap();
    assert_eq!(measured.quality.unwrap().response_delay_us, Some(250_000));
    let legacy = desktop_request(&path, &DesktopRequest::Status {}).unwrap();
    assert!(!serde_json::to_string(&legacy).unwrap().contains("quality"));
    desktop_request(&path, &DesktopRequest::Monitor { enabled: false }).unwrap();
    assert!(owner.actions.try_recv().is_err());
    for payload in [
        br#"{"action":"inject","keys":[4]}"#.as_slice(),
        br#"{"action":"Status","input":true}"#.as_slice(),
    ] {
        let mut stream = UnixStream::connect(path.join("control.sock")).unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(1)))
            .unwrap();
        stream
            .write_all(&(payload.len() as u32).to_be_bytes())
            .unwrap();
        stream.write_all(payload).unwrap();
        assert_eq!(stream.read(&mut [0u8; 1]).unwrap(), 0);
    }
    let mut stream = UnixStream::connect(path.join("control.sock")).unwrap();
    stream
        .write_all(&(512 * 1024 + 1u32).to_be_bytes())
        .unwrap();
    assert_eq!(stream.read(&mut [0u8; 1]).unwrap(), 0);
    let mut invalid = settings;
    invalid.connect_automatically = true;
    assert!(
        desktop_request(&path, &DesktopRequest::Save { settings: invalid })
            .unwrap()
            .error
            .is_some()
    );
    assert!(owner.actions.try_recv().is_err());
    assert_eq!(owner.status.lock().unwrap().route, "Host");
    drop(server);
    assert!(!path.join("control.sock").exists());
    fs::remove_dir_all(path).unwrap();
}
