#[cfg(target_os = "linux")]
#[path = "../linux_service.rs"]
mod native;
fn main() {
    if yalis_build_info::print_if_requested(env!("CARGO_BIN_NAME")) {
        return;
    }
    #[cfg(target_os = "linux")]
    if let Err(error) = native::run() {
        eprintln!("YALIS service stopped: {error}");
        std::process::exit(1);
    }
}
