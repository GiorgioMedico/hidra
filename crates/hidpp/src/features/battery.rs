//! UNIFIED BATTERY (0x1004): charge percentage, coarse level and charging state.

use crate::device::Device;
use crate::error::Result;
use crate::features::UNIFIED_BATTERY;

const FN_STATUS: u8 = 1;

const LEVEL_FULL: u8 = 0x08;
const LEVEL_GOOD: u8 = 0x04;
const LEVEL_LOW: u8 = 0x02;
const LEVEL_CRITICAL: u8 = 0x01;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryLevel {
    Empty,
    Critical,
    Low,
    Good,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Charging {
    Discharging,
    Charging,
    AlmostFull,
    Full,
    SlowCharging,
    /// Invalid battery, thermal error or an unknown status byte.
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Battery {
    pub percent: u8,
    pub level: BatteryLevel,
    pub charging: Charging,
}

fn level(flags: u8) -> BatteryLevel {
    // The flags are a bit set; the highest bit set wins.
    match flags {
        f if f & LEVEL_FULL != 0 => BatteryLevel::Full,
        f if f & LEVEL_GOOD != 0 => BatteryLevel::Good,
        f if f & LEVEL_LOW != 0 => BatteryLevel::Low,
        f if f & LEVEL_CRITICAL != 0 => BatteryLevel::Critical,
        _ => BatteryLevel::Empty,
    }
}

fn charging(status: u8) -> Charging {
    match status {
        0 => Charging::Discharging,
        1 => Charging::Charging,
        2 => Charging::AlmostFull,
        3 => Charging::Full,
        4 => Charging::SlowCharging,
        _ => Charging::Error,
    }
}

/// Layout shared by the status reply and the broadcast event:
/// `[state_of_charge, level_flags, charging_status, external_power]`.
/// `p` must hold at least three bytes (a report's parameters always do).
pub fn decode(p: &[u8]) -> Battery {
    Battery {
        percent: p[0],
        level: level(p[1]),
        charging: charging(p[2]),
    }
}

pub fn status(dev: &Device) -> Result<Battery> {
    Ok(decode(&dev.call(UNIFIED_BATTERY, FN_STATUS, &[])?))
}
