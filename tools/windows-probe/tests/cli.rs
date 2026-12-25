use std::process::Command;

#[test]
fn incomplete_or_ambiguous_interactive_requests_are_rejected() {
    for args in [
        vec!["--observe-repeat"],
        vec!["--interactive"],
        vec!["--observe-repeat", "--interactive", "--extra"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_yalis-windows-probe"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
    }
}

#[cfg(windows)]
#[test]
fn info_mode_reads_settings_without_attesting_an_input_backend() {
    let output = Command::new(env!("CARGO_BIN_EXE_yalis-windows-probe"))
        .arg("--info")
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["read_only"], true);
    assert_eq!(value["backend_verified"], false);
    assert!(
        value["settings"]["keyboard_delay_setting"]
            .as_u64()
            .unwrap()
            <= 3
    );
    assert!(
        value["settings"]["keyboard_speed_setting"]
            .as_u64()
            .unwrap()
            <= 31
    );
}
