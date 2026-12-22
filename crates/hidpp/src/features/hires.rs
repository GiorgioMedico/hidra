//! HIRES WHEEL (0x2121): wheel mode flags.

use crate::device::Device;
use crate::error::Result;
use crate::features::HIRES_WHEEL;

const FN_GET: u8 = 1;
const FN_SET: u8 = 2;

const DIVERTED: u8 = 0x01;
const HIGH_RES: u8 = 0x02;
const INVERTED: u8 = 0x04;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WheelFlags {
    pub diverted: bool,
    pub high_res: bool,
    pub inverted: bool,
}

pub fn get(dev: &Device) -> Result<WheelFlags> {
    let b = dev.call(HIRES_WHEEL, FN_GET, &[])?[0];
    Ok(WheelFlags {
        diverted: b & DIVERTED != 0,
        high_res: b & HIGH_RES != 0,
        inverted: b & INVERTED != 0,
    })
}

pub fn set(dev: &Device, flags: WheelFlags) -> Result<()> {
    let byte = [
        (flags.diverted, DIVERTED),
        (flags.high_res, HIGH_RES),
        (flags.inverted, INVERTED),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .fold(0, |acc, (_, bit)| acc | bit);
    dev.call(HIRES_WHEEL, FN_SET, &[byte])?;
    Ok(())
}
