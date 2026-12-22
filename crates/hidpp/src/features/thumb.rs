//! THUMB WHEEL (0x2150): reporting mode of the thumb wheel. Byte layouts follow
//! Solaar (`hidpp20.py` `ThumbWheel`, `settings_templates.py` `ThumbMode`, `ThumbInvert`).

use crate::device::Device;
use crate::error::Result;
use crate::features::THUMB_WHEEL;

const FN_INFO: u8 = 0;
const FN_STATUS: u8 = 1;
const FN_SET_REPORTING: u8 = 2;

/// Status byte 1: bit 0 is inverted.
const INVERTED: u8 = 0x01;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThumbInfo {
    pub native_res: u16,
    pub diverted_res: u16,
    pub default_direction: u8,
    pub capabilities: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThumbStatus {
    pub diverted: bool,
    pub inverted: bool,
}

pub fn info(dev: &Device) -> Result<ThumbInfo> {
    let r = dev.call(THUMB_WHEEL, FN_INFO, &[])?;
    Ok(ThumbInfo {
        native_res: u16::from_be_bytes([r[0], r[1]]),
        diverted_res: u16::from_be_bytes([r[2], r[3]]),
        default_direction: r[4],
        capabilities: r[5],
    })
}

pub fn status(dev: &Device) -> Result<ThumbStatus> {
    let r = dev.call(THUMB_WHEEL, FN_STATUS, &[])?;
    Ok(ThumbStatus {
        diverted: r[0] == 1,
        inverted: r[1] & INVERTED != 0,
    })
}

pub fn set_reporting(dev: &Device, diverted: bool, inverted: bool) -> Result<()> {
    dev.call(
        THUMB_WHEEL,
        FN_SET_REPORTING,
        &[u8::from(diverted), u8::from(inverted)],
    )?;
    Ok(())
}
