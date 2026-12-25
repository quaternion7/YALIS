//! FFI stays here; private helper protocols and failure models are safe Rust.
mod application;
mod capture;
mod client_network;
mod coordinated_network;
mod destination;
mod hooks;
mod host;
mod pilot_network;
mod pilot_ui;
mod pipe;
mod proof;
mod reply;
mod service;
mod session;
mod source;
pub use capture::*;
pub use coordinated_network::CoordinatedNetwork;
pub use destination::run_proxy as run_destination_proxy;
pub use host::*;
pub use proof::*;
pub(crate) use reply::ReplyWake;
pub use service::*;
pub use session::*;

pub fn uptime_ms() -> u64 {
    // SAFETY: Read-only uptime includes suspend, unlike a wall clock.
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}

pub fn validate_private_stdio() -> std::io::Result<()> {
    use windows_sys::Win32::{
        Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType},
        System::Console::{GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
    };
    // SAFETY: Borrow the standard handles without taking or closing ownership.
    unsafe {
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE] {
            if GetFileType(GetStdHandle(which)) != FILE_TYPE_PIPE {
                return Err(std::io::Error::other(
                    "Session helper requires inherited private pipes",
                ));
            }
        }
    }
    Ok(())
}
