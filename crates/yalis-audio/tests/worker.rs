//! Real helper lifecycle, synthetic media only: no capture, playback or modules.
use std::{
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};
use yalis_audio::{
    app::Run,
    session,
    tls::{self, Hello},
};
struct Owned(Child);
impl Drop for Owned {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct Profile(PathBuf);
impl Drop for Profile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn controller_pipe_owns_helper_and_duplicate_cannot_take_over() {
    controller_lifetime("none").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pcm_pipe_eof_retires_helper_without_competing_reader() {
    controller_lifetime("stdin-owned").await;
}
async fn controller_lifetime(source: &str) {
    let mut random = [0; 16];
    getrandom::fill(&mut random).unwrap();
    let profile = Profile(std::env::temp_dir().join(format!(
        "yalis-audio-worker-{:032x}",
        u128::from_ne_bytes(random)
    )));
    let local = profile.0.join("local");
    let remote = profile.0.join("remote");
    let local_cert = tls::identity(&local).unwrap();
    let remote_cert = tls::identity(&remote).unwrap();
    let peer = tls::Peer::bind("127.0.0.1:0".parse().unwrap(), &remote, local_cert).unwrap();
    let config = Run {
        bind: "127.0.0.1:0".parse().unwrap(),
        host: false,
        profile: local,
        certificate: remote_cert,
        peer: None,
        source: source.into(),
        sink: "stats".into(),
    };
    let path = profile.0.join("run.json");
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    let mut child = Owned(
        Command::new(env!("CARGO_BIN_EXE_yalis-audio-worker"))
            .arg("--run")
            .arg(&path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let (tx, rx) = std::sync::mpsc::channel();
    child.0.stdin.as_mut().unwrap().write_all(b"A").unwrap();
    let stderr = child.0.stderr.take().unwrap();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    let line = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(ready["event"], "audio_waiting");
    let port = ready["port"].as_u64().unwrap();
    let link = peer
        .connect(format!("127.0.0.1:{port}").parse().unwrap())
        .await
        .unwrap();
    let hello = Hello::new(true).unwrap();
    let other = hello.exchange(&link).await.unwrap();
    let mut duplicate = Owned(
        Command::new(env!("CARGO_BIN_EXE_yalis-audio-worker"))
            .arg("--run")
            .arg(&path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let duplicate_check = async {
        loop {
            if let Some(status) = duplicate.0.try_wait().unwrap() {
                assert!(!status.success());
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(3), duplicate_check)
        .await
        .unwrap();
    let stop = async {
        tokio::time::sleep(Duration::from_millis(250)).await;
        child.0.stdin.take();
        loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                // PCM EOF is an adapter failure; either exit retires ownership.
                assert!(status.success() || source == "stdin-owned");
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let media = session::run(
        &link,
        &hello,
        &other,
        "tone",
        "stats",
        Duration::from_secs(3),
    );
    let (result, stopped) = tokio::join!(media, tokio::time::timeout(Duration::from_secs(3), stop));
    stopped.unwrap();
    let result = result.unwrap();
    assert!(result.sent > 5);
    assert!(result.elapsed_ms < 2_500);
    reader.join().unwrap();
    assert!(rx.try_iter().any(|s| s.contains("audio_media_ready")));
    peer.endpoint.close(0_u32.into(), b"test complete");
}
