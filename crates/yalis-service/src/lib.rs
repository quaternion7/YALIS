//! QUIC-to-input-worker supervision. No service is installed or started here.

mod client;
mod configuration;
mod connection;
mod desktop;
mod features;
mod host;
mod instance;
#[allow(unsafe_code)]
mod local_control;
pub mod multi_peer;
mod pilot;
mod quality;
mod settings;
mod timing;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod windows_state;

pub use client::*;
pub use configuration::*;
pub use connection::*;
pub use desktop::*;
pub use features::*;
pub use host::*;
pub use instance::*;
pub use local_control::*;
pub use pilot::*;
pub use quality::*;
pub use settings::*;
pub use timing::*;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

// Shared optional protocol/bridge, also used by Android without the service.
pub use yalis_transport::InteractionHub;
pub use yalis_transport::{
    AudioOffer, AudioPoll, DesktopOverview, DesktopPlatform, DeviceMedia, RemoteAudio,
    ShortcutChange, ShortcutControl, ShortcutReceipt,
};
pub use yalis_wire::interaction as interactions;
