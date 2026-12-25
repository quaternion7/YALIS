//! Isolated audio engine. No input-service code or input authority.
pub mod app;
pub mod audio;
pub mod level;
pub mod pacing;
pub mod packet;
pub mod playout;
pub mod session;
pub mod tls;
pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;
pub const RATE: u32 = 48_000;
pub const FRAME: usize = 480;
pub const FRAME_MS: u64 = 10;
pub fn invalid(message: &'static str) -> Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message).into()
}
