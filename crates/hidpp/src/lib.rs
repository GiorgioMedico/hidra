//! HID++ protocol library for Logitech mice on Linux.

mod channel;
pub mod device;
pub mod discover;
mod error;
pub mod events;
pub mod features;
pub mod pairing;
pub mod receiver;
mod report;
pub mod trace;

pub use channel::{Channel, DEFAULT_TIMEOUT};
pub use error::{Error, Result};
pub use report::Report;
#[cfg(any(test, feature = "mock"))]
pub use trace::MockLink;

/// A name read from a device, without control characters (a NUL breaks the app's labels).
pub(crate) fn printable(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).collect()
}
