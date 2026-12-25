//! Android destination adapter. Existing core, wire and QUIC own network semantics.
#![deny(unsafe_op_in_unsafe_fn)]
pub mod hid;
mod interactions;
mod receiver;

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
mod audio;

pub use receiver::*;
