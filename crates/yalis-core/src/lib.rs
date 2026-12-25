//! Platform-independent input history, reconciliation, and route ownership.
//! Time values are receiver-local monotonic milliseconds unless specified.

mod receiver;
mod sender;
mod switch;
mod types;

pub use receiver::*;
pub use sender::*;
pub use switch::*;
pub use types::*;
