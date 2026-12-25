//! Linux physical input and native uinput devices. No device is opened by default.

mod capture;
mod mapping;
mod output;

#[cfg(target_os = "linux")]
mod native;

pub use capture::*;
pub use mapping::*;
#[cfg(target_os = "linux")]
pub use native::*;
pub use output::*;
