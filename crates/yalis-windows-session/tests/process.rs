use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use yalis_windows_input::{KeyCode, NativeEvent};
use yalis_windows_session::*;
use {
    std::{cell::RefCell, rc::Rc},
    yalis_windows_input::NativeSink,
};
const BIN: &str = env!("CARGO_BIN_EXE_yalis-windows-session");
#[cfg(windows)]
#[test]
fn service_launch_arguments_reach_private_pipe_validation() {
    let directory =
        std::env::temp_dir().join(format!("yalis-helper-dispatch-{}", std::process::id()));
    std::fs::create_dir_all(directory.join("state")).unwrap();
    let executable = directory.join("yalis-windows-session.exe");
    std::fs::copy(BIN, &executable).unwrap();
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce).unwrap();
    let id: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
    // A nonexistent private pipe exercises actual CLI dispatch/parser/startup,
    // without opening a capture actor or creating any native input injector.
    let output = Command::new(executable)
        .args([
            "--session-helper",
            "--pipe",
            &format!(r"\\.\pipe\Yalis-{id}"),
            "--service-pid",
            &std::process::id().to_string(),
            "--cleanup-id",
            &id,
        ])
        .output()
        .unwrap();
    std::fs::remove_dir_all(directory).unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("os error 2"),
        "Expected missing private pipe, got: {error}"
    );
}
fn key(down: bool) -> NativeEvent {
    NativeEvent::Key {
        code: KeyCode::Scan {
            code: 0x1e,
            extended: false,
        },
        down,
    }
}
#[test]
fn defaults_and_incomplete_internal_modes_do_not_create_input() {
    for args in [
        vec![],
        vec!["--info"],
        vec!["--guard-native"],
        vec!["--prove-api-repeat"],
        vec!["--prove-source-capture"],
        vec!["--session-helper"],
    ] {
        let output = Command::new(BIN).args(&args).output().unwrap();
        if args.len() == 1 && args[0] != "--info" {
            assert!(!output.status.success());
        } else {
            assert!(
                String::from_utf8(output.stdout)
                    .unwrap()
                    .contains("\"creates_input\":false")
            );
        }
    }
}
#[test]
fn actual_guard_process_releases_on_owner_eof_and_owner_stall() {
    let directory =
        std::env::temp_dir().join(format!("yalis-guardian-retirement-{}", std::process::id()));
    std::fs::create_dir_all(directory.join("state")).unwrap();
    let executable = directory.join(std::path::Path::new(BIN).file_name().unwrap());
    std::fs::copy(BIN, &executable).unwrap();
    let id = "0123456789abcdef0123456789abcdef";
    let receipt = cleanup::Receipt::new(&directory.join("state"), id).unwrap();
    for close in [true, false] {
        let mut child = Command::new(&executable)
            .args(["--guard-model", "--inherited-stdio", "--cleanup-id", id])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        let hello: GuardReply = read_packet(&mut output).unwrap();
        assert!(hello.model_only);
        assert!(
            !receipt.confirmed(),
            "Guardian must arm pending before Hello"
        );
        input
            .write_all(
                &packet(&GuardRequest {
                    sequence: 1,
                    echo: hello.challenge,
                    events: vec![key(true)],
                })
                .unwrap(),
            )
            .unwrap();
        assert_eq!(read_packet::<GuardReply>(&mut output).unwrap().sequence, 1);
        let mut input = Some(input);
        if close {
            input.take();
        }
        let started = Instant::now();
        loop {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            if started.elapsed() > Duration::from_millis(yalis_core::OWNER_STALL_MS + 500) {
                child.kill().unwrap();
                panic!("Model guard did not stop");
            }
            thread::sleep(Duration::from_millis(2));
        }
        let mut text = String::new();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert!(text.contains("\"downs\":1,\"ups\":1"), "{text}");
        assert!(
            receipt.confirmed(),
            "Independent guardian release must unblock helper recovery"
        );
        drop(input);
    }
    std::fs::remove_dir_all(directory).unwrap();
}
#[derive(Clone, Default)]
struct Rescue(Rc<RefCell<Vec<NativeEvent>>>);
impl NativeSink for Rescue {
    fn emit(&mut self, e: &[NativeEvent]) -> std::io::Result<()> {
        self.0.borrow_mut().extend(e);
        Ok(())
    }
}
#[test]
fn model_guard_polling_and_shutdown_confirm_the_owned_process_exit() {
    let (link, hello) = ProcessLink::spawn(std::path::Path::new(BIN), true).unwrap();
    let rescue = Rescue::default();
    let mut parent = GuardedSink::new(link, rescue.clone(), hello).unwrap();
    parent.emit(&[key(true)]).unwrap();
    for _ in 0..128 {
        parent.poll().unwrap();
    }
    parent.shutdown().unwrap();
    assert_eq!(rescue.0.borrow().as_slice(), &[key(false)]);
    assert!(parent.poll().is_err());
}
#[cfg(target_os = "linux")]
#[test]
fn a_frozen_owned_injector_is_killed_before_parent_rescue() {
    let (link, hello) = ProcessLink::spawn(std::path::Path::new(BIN), true).unwrap();
    let pid = link.id();
    let rescue = Rescue::default();
    let mut parent = GuardedSink::new(link, rescue.clone(), hello).unwrap();
    parent.emit(&[key(true)]).unwrap();
    assert!(
        Command::new("kill")
            .args(["-STOP", &pid.to_string()])
            .status()
            .unwrap()
            .success()
    );
    assert!(parent.poll().is_err());
    assert_eq!(rescue.0.borrow().as_slice(), &[key(false)]);
    assert!(parent.is_failed());
}
