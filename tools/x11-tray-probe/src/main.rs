#[cfg(target_os = "linux")]
mod native;

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.is_empty() || args == ["--info"] {
        println!(
            "{}",
            serde_json::json!({"component":"x11_tray_probe","creates_window":false,"injects_input":false,"modes":["--inspect","--embed-proof"],"proof_limit_seconds":5})
        );
        return;
    }
    if args != ["--inspect"] && args != ["--embed-proof"] {
        eprintln!("Use --info, --inspect, or --embed-proof.");
        std::process::exit(2);
    }
    #[cfg(target_os = "linux")]
    if let Err(error) = native::run(args == ["--embed-proof"]) {
        eprintln!("X11 tray proof stopped: {error}");
        std::process::exit(4);
    }
    #[cfg(not(target_os = "linux"))]
    std::process::exit(3);
}
