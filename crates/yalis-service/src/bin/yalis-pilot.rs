use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::time::Duration;
use yalis_service::*;

#[cfg(target_os = "linux")]
async fn client(directory: &Path) -> Result<()> {
    let config = PilotConfig::load(directory, ConfiguredRole::Client)?;
    // Opening the control node creates no virtual device or input reports.
    // Permissions alone do not detect a stale node after a kernel upgrade.
    let device = std::fs::OpenOptions::new().read(true).write(true).open("/dev/uinput")
        .map_err(|error| std::io::Error::other(format!(
            "Linux native input unavailable: {error}. Load the stock uinput module for the running kernel; a stale /dev/uinput node is insufficient."
        )))?;
    drop(device);
    let worker = std::env::current_exe()?
        .parent()
        .ok_or("Missing pilot package directory")?
        .join("yalis-input-worker");
    if !worker.is_file() {
        return Err("Build/stage the package-owned Linux input worker first".into());
    }
    let (controller, handle) = ConnectionController::bind(
        &config.settings,
        ([0, 0, 0, 0], PILOT_CLIENT_PORT).into(),
        config.credentials,
    )?;
    println!(
        "YALIS client waiting for the pinned Windows host; no route until its physical switch binding."
    );
    let mut observed = handle.subscribe();
    let diagnostics = tokio::spawn(async move {
        while observed.changed().await.is_ok() {
            let status = observed.borrow_and_update().clone();
            println!(
                "Connection: {:?}; error={}",
                status.phase,
                status.last_error.as_deref().unwrap_or("none")
            );
        }
    });
    let stop = handle.clone();
    let deadline = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(PILOT_WAIT_SECONDS)).await;
        let _ = stop.stop();
    });
    let signal = handle.clone();
    let interrupt = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = signal.stop();
        }
    });
    let result=controller.run(move |link,mut cancel| {
        let worker=worker.clone();
        async move {
            let mut session=tokio::select! {
                _=cancel.wait_for(|v|*v)=>return Ok(()),
                session=ClientSession::start(link,WorkerSpec {executable:worker,mode:WorkerMode::Native})=>session?,
            };
            session.run_until(async {let _=cancel.wait_for(|v|*v).await;}).await
        }
    }).await;
    deadline.abort();
    interrupt.abort();
    diagnostics.abort();
    result
}
fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [] => {
            println!("YALIS development pilot; default creates no input. Use --check <directory>.");
            Ok(())
        }
        [command, directory] if command == "--prepare-identity" => {
            prepare_pilot_identity(Path::new(directory))
        }
        [command, directory] if command == "--public-identity" => {
            println!("{}", pilot_public_identity(Path::new(directory))?);
            Ok(())
        }
        [command, directory] if command == "--check" => {
            let settings = Settings::load(&PathBuf::from(directory).join("settings.toml"))?;
            PilotConfig::load(Path::new(directory), settings.role)?;
            println!(
                "Pilot configuration and pinned identity valid; creates_input=false; installs_service=false"
            );
            Ok(())
        }
        [command, directory, interactive]
            if command == "--client" && interactive == "--interactive" =>
        {
            #[cfg(target_os = "linux")]
            {
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()?
                    .block_on(client(Path::new(directory)))
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = directory;
                Err("This pilot client targets Linux X11".into())
            }
        }
        _ => Err(
            "Invalid pilot command; native client requires --client <directory> --interactive"
                .into(),
        ),
    }
}
fn main() {
    if let Err(error) = run() {
        eprintln!("YALIS pilot stopped: {error}");
        std::process::exit(2);
    }
}
