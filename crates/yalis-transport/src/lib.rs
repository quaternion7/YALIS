//! Mutually authenticated QUIC links, independent streams and datagrams.

mod audio;
mod interaction;
mod interaction_mailbox;
mod link;
mod stream;
mod tls;
pub use audio::*;

pub use interaction::*;
pub use interaction_mailbox::*;
pub use link::*;
pub use stream::*;
pub use tls::*;

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn invalid(message: &'static str) -> Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message).into()
}
