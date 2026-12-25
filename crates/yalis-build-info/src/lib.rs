//! Read-only build identity for the desktop binaries and their packager.

pub fn print_if_requested(binary: &str) -> bool {
    if !std::env::args_os()
        .skip(1)
        .eq([std::ffi::OsStr::new("--version")])
    {
        return false;
    }
    println!(
        "{binary} {} {} {} {}",
        env!("CARGO_PKG_VERSION"),
        option_env!("YALIS_BUILD_REVISION").unwrap_or("unversioned"),
        env!("YALIS_TARGET"),
        env!("YALIS_PROFILE")
    );
    true
}

/// Native target used to select a compatible release asset.
pub const TARGET: &str = env!("YALIS_TARGET");
