//! REPROG CONTROLS V4 (0x1B04): the button table and per-control diversion.
//! Byte layouts follow Solaar (`hidpp20.py` `ReprogrammableKeyV4`, `KeyFlag`,
//! `_setCidReporting`, `MappingFlag`).

use crate::device::Device;
use crate::error::{Error, Result};
use crate::features::REPROG_CONTROLS_V4;

const FN_COUNT: u8 = 0;
const FN_INFO: u8 = 1;
const FN_SET_REPORTING: u8 = 3;

/// `flags1` of a control.
const KEY_VIRTUAL: u8 = 0x80;
const KEY_DIVERTABLE: u8 = 0x20;
/// `flags2` of a control.
const KEY_RAW_XY: u8 = 0x01;
const KEY_FORCE_RAW_XY: u8 = 0x02;

/// Flag bits with their display names: `(in flags1, bit, name)`.
const FLAG_NAMES: [(bool, u8, &str); 8] = [
    (true, 0x01, "mouse"),
    (true, 0x10, "reprogrammable"),
    (true, KEY_DIVERTABLE, "divertable"),
    (true, 0x40, "persistently divertable"),
    (true, KEY_VIRTUAL, "virtual"),
    (false, KEY_RAW_XY, "raw XY"),
    (false, KEY_FORCE_RAW_XY, "force raw XY"),
    (false, 0x04, "analytics"),
];

/// setCidReporting flag bits: a value bit is only applied when its valid bit is set.
const MAP_DIVERT: u8 = 0x01;
const MAP_DIVERT_VALID: u8 = 0x02;
const MAP_RAW_XY: u8 = 0x10;
const MAP_RAW_XY_VALID: u8 = 0x20;
/// Valid with a clear value bit: switches force-raw-XY off (Hidra never sets it).
const MAP_FORCE_RAW_XY_VALID: u8 = 0x80;

/// Never diverted: the mouse must stay usable.
pub const LEFT_CLICK: u16 = 0x0050;
pub const RIGHT_CLICK: u16 = 0x0051;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlInfo {
    pub cid: u16,
    pub task: u16,
    pub flags: u8,
    pub pos: u8,
    pub group: u8,
    pub gmask: u8,
    pub flags2: u8,
}

impl ControlInfo {
    pub fn divertable(&self) -> bool {
        self.flags & KEY_DIVERTABLE != 0
    }

    pub fn raw_xy(&self) -> bool {
        self.flags2 & KEY_RAW_XY != 0
    }

    pub fn force_raw_xy(&self) -> bool {
        self.flags2 & KEY_FORCE_RAW_XY != 0
    }

    pub fn virtual_control(&self) -> bool {
        self.flags & KEY_VIRTUAL != 0
    }

    /// Names of the set flags, for display.
    pub fn flag_names(&self) -> Vec<&'static str> {
        FLAG_NAMES
            .iter()
            .filter(|(in_flags1, bit, _)| {
                (if *in_flags1 { self.flags } else { self.flags2 }) & bit != 0
            })
            .map(|(_, _, name)| *name)
            .collect()
    }
}

/// Every control of the device: fn0 for the count, then fn1 for each index.
pub fn controls(dev: &Device) -> Result<Vec<ControlInfo>> {
    let count = dev.call(REPROG_CONTROLS_V4, FN_COUNT, &[])?[0];
    (0..count)
        .map(|i| {
            let r = dev.call(REPROG_CONTROLS_V4, FN_INFO, &[i])?;
            Ok(ControlInfo {
                cid: u16::from_be_bytes([r[0], r[1]]),
                task: u16::from_be_bytes([r[2], r[3]]),
                flags: r[4],
                pos: r[5],
                group: r[6],
                gmask: r[7],
                flags2: r[8],
            })
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reporting {
    pub divert: bool,
    /// Cursor movement as raw XY events while the control is held.
    pub raw_xy: bool,
}

/// Temporary diversion only: never persistent, never a remap. Clears force-raw-XY
/// where the control has it. Refused with nothing sent: diverting left/right click
/// or a non-divertable control, and raw XY on a control without it.
pub fn set_reporting(dev: &Device, c: &ControlInfo, r: Reporting) -> Result<()> {
    if r.divert && (c.cid == LEFT_CLICK || c.cid == RIGHT_CLICK || !c.divertable()) {
        return Err(Error::Invalid(format!(
            "control {:#06x} must not be diverted",
            c.cid
        )));
    }
    if r.raw_xy && !c.raw_xy() {
        return Err(Error::Invalid(format!(
            "control {:#06x} has no raw XY",
            c.cid
        )));
    }
    let mut flags = MAP_DIVERT_VALID;
    if r.divert {
        flags |= MAP_DIVERT;
    }
    if c.raw_xy() {
        flags |= MAP_RAW_XY_VALID;
        if r.raw_xy {
            flags |= MAP_RAW_XY;
        }
    }
    if c.force_raw_xy() {
        flags |= MAP_FORCE_RAW_XY_VALID;
    }
    let [hi, lo] = c.cid.to_be_bytes();
    // The last two bytes are the remap target: 0000 = no remap.
    dev.call(REPROG_CONTROLS_V4, FN_SET_REPORTING, &[hi, lo, flags, 0, 0])?;
    Ok(())
}
