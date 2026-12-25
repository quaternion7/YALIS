#![cfg_attr(windows, windows_subsystem = "windows")]
use std::{io::Read, time::Duration};
use yalis_audio::{Result, app, invalid, session, tls};
#[tokio::main(worker_threads = 2)]
async fn main() {
    if yalis_build_info::print_if_requested(env!("CARGO_BIN_NAME")) {
        return;
    }
    if let Err(e) = run().await {
        eprintln!(
            "{}",
            serde_json::json!({"event":"audio_failed","error":e.to_string()})
        );
        std::process::exit(1);
    }
}
async fn run() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() == 2 && args[0] == "identity" {
        let certificate = tls::identity(std::path::Path::new(&args[1]))?;
        println!("{}", serde_json::json!({"certificate":certificate}));
        return Ok(());
    }
    #[cfg(all(windows, feature = "native-devices"))]
    if args == ["endpoints"] {
        return yalis_audio::audio::endpoints();
    }
    if args == ["defaults"] {
        #[cfg(windows)]
        {
            return yalis_audio::audio::defaults();
        }
        #[cfg(not(windows))]
        {
            for (query, direction) in [
                ("get-default-sink", "output"),
                ("get-default-source", "input"),
            ] {
                let out = std::process::Command::new("pactl").arg(query).output()?;
                let id = std::str::from_utf8(&out.stdout)?.trim();
                if out.status.success() && valid_endpoint(id, direction) {
                    println!(
                        "{}",
                        serde_json::to_string(&app::Device {
                            id: id.into(),
                            name: "System Default".into(),
                            direction: direction.into()
                        })?
                    );
                }
            }
            return Ok(());
        }
    }
    if args == ["devices"] {
        #[cfg(windows)]
        {
            return yalis_audio::audio::devices();
        }
        #[cfg(not(windows))]
        {
            for (kind, direction) in [("sinks", "output"), ("sources", "input")] {
                let out = std::process::Command::new("pactl")
                    .args(["-f", "json", "list", kind])
                    .output()?;
                if !out.status.success() {
                    return Err(invalid("Audio server unavailable"));
                }
                let sinks: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout)?;
                for sink in sinks {
                    let id = sink["name"].as_str().unwrap_or_default();
                    if !valid_endpoint(id, direction) {
                        continue;
                    }
                    println!(
                        "{}",
                        serde_json::to_string(&app::Device {
                            id: id.into(),
                            name: sink["description"].as_str().unwrap_or(id).into(),
                            direction: direction.into()
                        })?
                    );
                }
            }
            return Ok(());
        }
    }
    if args.len() != 2 || args[0] != "--run" {
        return Err(invalid("Audio worker requires its local controller"));
    }
    let config: app::Run = serde_json::from_slice(&std::fs::read(&args[1])?)?;
    std::fs::create_dir_all(&config.profile)?;
    let _lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(config.profile.join("worker.lock"))?;
    // Rust 1.95's std file locking is unsupported on Android. Use the same
    // kernel advisory lock through rustix; never bypass single-owner exclusion.
    #[cfg(target_os = "android")]
    rustix::fs::flock(&_lock, rustix::fs::FlockOperation::NonBlockingLockExclusive)?;
    #[cfg(not(target_os = "android"))]
    _lock.try_lock()?;
    let mut start = [0];
    std::io::stdin().read_exact(&mut start)?;
    if start != *b"A" {
        return Err(invalid("Invalid audio ownership handshake"));
    }
    tls::identity(&config.profile)?;
    let peer = tls::Peer::bind(config.bind, &config.profile, config.certificate)?;
    eprintln!(
        "{}",
        serde_json::json!({"event":"audio_waiting","port":peer.endpoint.local_addr()?.port()})
    );
    let (send, stop) = tokio::sync::oneshot::channel();
    let _owned_stdin = if config.source == "stdin-owned" {
        Some(send)
    } else {
        std::thread::spawn(move || {
            let _ = std::io::stdin().read(&mut [0]);
            let _ = send.send(());
        });
        None
    };
    #[cfg(target_os = "android")]
    // The media child cannot outlive the APK/shell process that owns its pipes.
    let parent = rustix::process::getppid();
    #[cfg(target_os = "android")]
    if parent.is_none() || parent == Some(rustix::process::Pid::INIT) {
        return Err(invalid("Audio owner unavailable"));
    }
    let parent_closed = async {
        #[cfg(target_os = "android")]
        loop {
            if rustix::process::getppid() != parent {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        #[cfg(not(target_os = "android"))]
        std::future::pending::<()>().await;
    };
    let level = yalis_audio::level::Watch::start(&config.profile);
    let media = async {
        let connection = if let Some(address) = config.peer {
            peer.connect(address).await?
        } else {
            peer.accept().await?
        };
        let hello = tls::Hello::new(config.host)?;
        let remote = hello.exchange(&connection).await?;
        let result = session::run_with_level(
            &connection,
            &hello,
            &remote,
            &config.source,
            &config.sink,
            Duration::from_secs(u32::MAX as u64),
            level.value.clone(),
        )
        .await;
        connection.close(0_u32.into(), b"Audio route ended");
        let summary = result?;
        eprintln!(
            "{}",
            serde_json::json!({"event":"audio_complete","summary":summary})
        );
        Ok::<_, yalis_audio::Error>(())
    };
    let result = tokio::select! {r=media=>r,_=stop=>Ok(()),_=parent_closed=>Ok(())};
    peer.endpoint.close(0_u32.into(), b"Audio controller ended");
    result
}

#[cfg(not(windows))]
fn valid_endpoint(id: &str, direction: &str) -> bool {
    !id.is_empty()
        && !id.starts_with("yalis_")
        && !id.starts_with("YalisProof")
        && !id.starts_with('@')
        && (direction != "input" || !id.ends_with(".monitor"))
}
