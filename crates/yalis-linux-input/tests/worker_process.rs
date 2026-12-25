#![cfg(target_os = "linux")]

use std::{
    io::{self, Read, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use yalis_core::{Epoch, Input, Sender};
use yalis_runtime::{WorkerInbox, worker_frame};
use yalis_wire::{Frame, REQUIRED_CAPABILITIES, fragment};

struct Worker {
    child: Child,
    input: Option<ChildStdin>,
    output: mpsc::Receiver<Frame>,
}
impl Worker {
    fn spawn() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_yalis-input-worker"))
            .args(["--model-client", "--inherited-stdio"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let mut stdout = child.stdout.take().unwrap();
        let (send, output) = mpsc::channel();
        std::thread::spawn(move || {
            let mut inbox = WorkerInbox::default();
            let mut bytes = [0; 4096];
            while let Ok(count) = stdout.read(&mut bytes) {
                if count == 0 {
                    break;
                }
                for frame in inbox.push(&bytes[..count]).unwrap() {
                    if send.send(frame).is_err() {
                        return;
                    }
                }
            }
        });
        Self {
            child,
            input,
            output,
        }
    }
    fn send(&mut self, frame: Frame) {
        self.input
            .as_mut()
            .unwrap()
            .write_all(&worker_frame(&frame).unwrap())
            .unwrap();
    }
    fn matching(&self, predicate: impl Fn(&Frame) -> bool) -> Frame {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let message = self
                .output
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("Worker response deadline");
            if predicate(&message) {
                return message;
            }
        }
    }
    fn stop(&mut self) -> String {
        self.input.take();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            assert!(Instant::now() < deadline, "Worker exit deadline");
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut stderr = String::new();
        self.child
            .stderr
            .as_mut()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        stderr
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn epoch() -> Epoch {
    Epoch {
        session: [17; 16],
        route: 1,
    }
}
fn hold(worker: &mut Worker) {
    worker.send(Frame::Hello {
        epoch: Epoch {
            route: 0,
            ..epoch()
        },
        capabilities: REQUIRED_CAPABILITIES,
    });
    worker.send(Frame::Prepare(epoch()));
    let Frame::Probe { id, .. } = worker.matching(|f| matches!(f, Frame::Probe { .. })) else {
        unreachable!()
    };
    let mut sender = Sender::new(epoch());
    for frame in fragment(&sender.snapshot(id, 1).unwrap(), 1000).unwrap() {
        worker.send(frame);
    }
    worker.matching(|f| matches!(f, Frame::Ready(_)));
    worker.send(Frame::Commit(epoch()));
    let down = sender.down(Input::key(4), 2).unwrap().unwrap();
    worker.send(Frame::Records {
        epoch: epoch(),
        records: vec![down],
    });
    worker.matching(|f| matches!(f, Frame::AppliedAck { history_seq: 1, .. }));
}

#[test]
fn live_worker_expires_input_when_service_stops_answering() {
    let mut worker = Worker::spawn();
    hold(&mut worker);
    let started = Instant::now();
    worker.matching(|f| matches!(f, Frame::Fault { code: 6, .. }));
    // Scheduling tolerance for a process regression, not a native cleanup claim.
    assert!(started.elapsed() < Duration::from_millis(500));
    let trace = worker.stop();
    assert!(
        trace.contains("\"model_only\":true")
            && trace.contains("\"downs\":1")
            && trace.contains("\"ups\":1")
            && trace.contains("\"held_after_cleanup\":0"),
        "{trace}"
    );
}

#[test]
fn service_pipe_close_releases_owned_model_input() {
    let mut worker = Worker::spawn();
    hold(&mut worker);
    let trace = worker.stop();
    assert!(
        trace.contains("\"downs\":1")
            && trace.contains("\"ups\":1")
            && trace.contains("\"held_after_cleanup\":0"),
        "{trace}"
    );
}

#[test]
fn default_and_incomplete_native_commands_never_open_devices() -> io::Result<()> {
    let default = Command::new(env!("CARGO_BIN_EXE_yalis-input-worker")).output()?;
    assert!(default.status.success());
    assert!(String::from_utf8_lossy(&default.stdout).contains("\"creates_input\":false"));
    let incomplete = Command::new(env!("CARGO_BIN_EXE_yalis-input-worker"))
        .arg("--native-client")
        .output()?;
    assert_eq!(incomplete.status.code(), Some(2));
    let wrong_ipc = Command::new(env!("CARGO_BIN_EXE_yalis-input-worker"))
        .args(["--native-client", "--inherited-stdio"])
        .stdin(Stdio::null())
        .output()?;
    assert_eq!(wrong_ipc.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&wrong_ipc.stderr).contains("private inherited pipes"));
    Ok(())
}
