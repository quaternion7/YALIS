//! Explicit per-device trust and multi-peer coordination.
//! Policy grants no native input by itself and never rewrites live settings.
mod capture;
mod coordinator;
mod interaction;
mod interaction_io;
mod lane;
mod network;
mod registry;

pub use capture::*;
pub use coordinator::*;
pub use interaction::*;
pub use network::*;
pub use registry::*;
