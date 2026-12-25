//! Windows API projection and destination-local repeat. No hooks or services are
//! installed by this library; native acceptance and independent cleanup are open.

mod mapping;
#[cfg(windows)]
#[allow(unsafe_code)]
mod native;
mod output;
mod repeat;

pub use mapping::*;
#[cfg(windows)]
pub use native::*;
pub use output::*;
pub use repeat::*;
