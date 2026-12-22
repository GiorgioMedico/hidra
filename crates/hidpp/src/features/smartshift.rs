//! SMART SHIFT (0x2110): ratchet / free-spin wheel mode. Raw protocol values.

use crate::device::Device;
use crate::error::{Error, Result};
use crate::features::SMART_SHIFT;

const FN_GET: u8 = 0;
const FN_SET: u8 = 1;
/// In a write, 0 means "leave unchanged" (used for the default field).
const UNCHANGED: u8 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WheelMode {
    Freespin = 1,
    Ratchet = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SmartShift {
    pub mode: WheelMode,
    pub auto_disengage: u8,
    pub default_auto_disengage: u8,
}

/// Reply: `[mode, auto_disengage, default_auto_disengage]`.
pub fn get(dev: &Device) -> Result<SmartShift> {
    let r = dev.call(SMART_SHIFT, FN_GET, &[])?;
    let mode = match r[0] {
        1 => WheelMode::Freespin,
        2 => WheelMode::Ratchet,
        other => return Err(Error::Malformed(format!("smart shift mode {other}"))),
    };
    Ok(SmartShift {
        mode,
        auto_disengage: r[1],
        default_auto_disengage: r[2],
    })
}

pub fn set(dev: &Device, mode: WheelMode, auto_disengage: u8) -> Result<()> {
    dev.call(
        SMART_SHIFT,
        FN_SET,
        &[mode as u8, auto_disengage, UNCHANGED],
    )?;
    Ok(())
}
