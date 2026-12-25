use std::{collections::BTreeMap, net::SocketAddr, path::PathBuf, time::Duration};
use yalis_audio_proof::{Result, audio, invalid, session, tls};

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let Some(command) = args.next() else {
        return Err(invalid(
            "Commands: identity, devices, listen, connect. See tools/audio-proof/README.md",
        ));
    };
    let mut options = BTreeMap::new();
    while let Some(key) = args.next() {
        if ![
            "--profile",
            "--peer-cert",
            "--bind",
            "--peer",
            "--source",
            "--sink",
            "--seconds",
            "--role",
        ]
        .contains(&key.as_str())
        {
            return Err(invalid("Unknown audio proof option"));
        }
        if options
            .insert(
                key,
                args.next().ok_or_else(|| invalid("Missing option value"))?,
            )
            .is_some()
        {
            return Err(invalid("Duplicate option"));
        }
    }
    if command == "devices" && options.is_empty() {
        return audio::devices();
    }
    let root = PathBuf::from(
        options
            .remove("--profile")
            .ok_or_else(|| invalid("Explicit private proof profile required"))?,
    );
    if command == "identity" && options.is_empty() {
        let certificate = tls::identity(&root)?;
        eprintln!(
            "Public certificate: {} ({} bytes); keep private-key.p8 local",
            root.join("certificate.der").display(),
            certificate.len()
        );
        return Ok(());
    }
    let listen = match command.as_str() {
        "listen" => true,
        "connect" => false,
        _ => return Err(invalid("Unknown command or inappropriate options")),
    };
    let host = match options.remove("--role").as_deref() {
        None => listen,
        Some("host") => true,
        Some("client") => false,
        _ => return Err(invalid("Audio role must be host or client")),
    };
    let pin = std::fs::read(
        options
            .remove("--peer-cert")
            .ok_or_else(|| invalid("Exact peer certificate required"))?,
    )?;
    let bind: SocketAddr = options
        .remove("--bind")
        .unwrap_or_else(|| "127.0.0.1:0".into())
        .parse()?;
    let address = options
        .remove("--peer")
        .map(|s| s.parse::<SocketAddr>())
        .transpose()?;
    if listen == address.is_some() {
        return Err(invalid("Only connect requires --peer"));
    }
    let seconds: u64 = options
        .remove("--seconds")
        .unwrap_or_else(|| "15".into())
        .parse()?;
    if !(1..=120).contains(&seconds) {
        return Err(invalid("Proof must last 1..120 seconds"));
    }
    let source = options.remove("--source").unwrap_or_else(|| "tone".into());
    let sink = options.remove("--sink").unwrap_or_else(|| "stats".into());
    let peer = tls::Peer::bind(bind, &root, pin)?;
    eprintln!(
        "{}",
        serde_json::json!({"event":"audio_listening","address":peer.endpoint.local_addr()?.to_string(),"host":host,"source":source,"sink":sink,"seconds":seconds})
    );
    let connection = tokio::time::timeout(Duration::from_secs(30), async {
        if let Some(address) = address {
            peer.connect(address).await
        } else {
            peer.accept().await
        }
    })
    .await
    .map_err(|_| invalid("Audio peer wait expired"))??;
    let hello = tls::Hello::new(host)?;
    let remote = hello.exchange(&connection).await?;
    eprintln!(
        "{}",
        serde_json::json!({"event":"audio_connected","host":host})
    );
    let result = session::run(
        &connection,
        &hello,
        &remote,
        &source,
        &sink,
        Duration::from_secs(seconds),
    )
    .await;
    connection.close(0_u32.into(), b"Finite audio proof complete");
    peer.endpoint
        .close(0_u32.into(), b"Finite audio proof complete");
    let summary = result?;
    eprintln!(
        "{}",
        serde_json::json!({"event":"audio_complete","summary":summary})
    );
    if summary.received_frames == 0
        || summary.device_errors > 0
        || summary.elapsed_ms + 500 < seconds * 1000
    {
        return Err(invalid(
            "Audio proof has no received frames, a device failed, or the peer ended early",
        ));
    }
    Ok(())
}
