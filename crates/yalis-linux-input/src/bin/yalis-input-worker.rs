#[cfg(target_os = "linux")]
#[path = "../worker_io.rs"]
mod worker_io;

fn main() {
    if yalis_build_info::print_if_requested(env!("CARGO_BIN_NAME")) {
        return;
    }
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.is_empty() || args == ["--info"] {
        println!(
            r#"{{"component":"yalis-input-worker","creates_input":false,"native_acceptance":false,"ipc":"private inherited stdin/stdout; no listener"}}"#
        );
        return;
    }
    if args != ["--native-client", "--inherited-stdio"]
        && args != ["--model-client", "--inherited-stdio"]
    {
        eprintln!("Use --info. Internal worker execution requires a sink and --inherited-stdio.");
        std::process::exit(2);
    }
    #[cfg(target_os = "linux")]
    {
        if let Err(error) = worker_io::run(args[0] == "--model-client") {
            eprintln!("Input worker stopped: {error}");
            std::process::exit(4);
        }
    }
    #[cfg(not(target_os = "linux"))]
    std::process::exit(3);
}
