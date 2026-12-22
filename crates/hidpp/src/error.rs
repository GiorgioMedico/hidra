use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("timed out waiting for the device")]
    Timeout,
    #[error("device disconnected")]
    Disconnected,
    /// HID++ 2.0 error report (sub_id 0xFF).
    #[error("HID++ 2.0 error code {code:#04x}")]
    Feature { code: u8 },
    /// HID++ 1.0 error report (sub_id 0x8F).
    #[error("HID++ 1.0 error code {code:#04x}")]
    Register { code: u8 },
    /// Feature id absent on the device.
    #[error("feature {0:#06x} not supported by the device")]
    Unsupported(u16),
    /// Bad frame or reply from the device.
    #[error("malformed report: {0}")]
    Malformed(String),
    /// Permission denied on a hidraw node.
    #[error("no access to {}: the udev uaccess rule is needed (see docs/service.md)", .0.display())]
    Access(PathBuf),
    /// Bad argument or state, caught before anything is sent.
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, Error>;
