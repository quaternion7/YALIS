//! Bounded input frames and a separately negotiated optional interaction protocol.
//! Input uses an explicit binary codec, never Rust enum layout.

mod codec;
mod fragments;
pub mod interaction;

pub use codec::*;
pub use fragments::*;
