//! ADJUSTABLE DPI (0x2201), sensor 0 only (mice have a single sensor).

use crate::device::Device;
use crate::error::{Error, Result};
use crate::features::ADJUSTABLE_DPI;

const FN_LIST: u8 = 1;
const FN_GET: u8 = 2;
const FN_SET: u8 = 3;
const SENSOR: u8 = 0;

/// A list word with the top three bits set introduces a range: its low 13
/// bits are the step between the previous and the next word.
const RANGE_MARK: u16 = 0xE000;
const RANGE_STEP_MASK: u16 = 0x1FFF;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DpiRange {
    Steps { min: u16, max: u16, step: u16 },
    List(Vec<u16>),
}

fn word(hi: u8, lo: u8) -> u16 {
    u16::from_be_bytes([hi, lo])
}

/// `(current, default)`. A current value of 0 means "default" (as in Solaar).
/// Reply: `[sensor, cur_hi, cur_lo, def_hi, def_lo]`.
pub fn get(dev: &Device) -> Result<(u16, u16)> {
    let r = dev.call(ADJUSTABLE_DPI, FN_GET, &[SENSOR])?;
    let (current, default) = (word(r[1], r[2]), word(r[3], r[4]));
    Ok((if current == 0 { default } else { current }, default))
}

pub fn set(dev: &Device, value: u16) -> Result<()> {
    let [hi, lo] = value.to_be_bytes();
    dev.call(ADJUSTABLE_DPI, FN_SET, &[SENSOR, hi, lo])?;
    Ok(())
}

/// Reply: `[sensor, word...]` terminated by a zero word.
/// Range decoding follows Solaar settings_templates.py `AdjustableDpi` (GPL-2.0-or-later).
// shortcut: reads only the first page of the DPI list; add paging (fn1 [0,0,page], concatenate until 0x0000) when a device's list exceeds 7 words.
pub fn supported(dev: &Device) -> Result<DpiRange> {
    let r = dev.call(ADJUSTABLE_DPI, FN_LIST, &[SENSOR])?;
    let (pairs, _) = r[1..].as_chunks::<2>();
    let all: Vec<u16> = pairs.iter().map(|&[hi, lo]| word(hi, lo)).collect();
    let words: Vec<u16> = all.iter().copied().take_while(|&w| w != 0).collect();
    if words.len() == all.len() {
        return Err(malformed("list has no terminator"));
    }
    parse(&words)
}

fn malformed(what: &str) -> Error {
    Error::Malformed(format!("DPI list: {what}"))
}

fn parse(words: &[u16]) -> Result<DpiRange> {
    if let &[min, marker, max] = words
        && marker >= RANGE_MARK
    {
        let step = marker & RANGE_STEP_MASK;
        if step == 0 || max <= min {
            return Err(malformed("invalid range"));
        }
        return Ok(DpiRange::Steps { min, max, step });
    }
    let mut list: Vec<u16> = Vec::new();
    let mut iter = words.iter().copied();
    while let Some(w) = iter.next() {
        if w < RANGE_MARK {
            list.push(w);
            continue;
        }
        let step = w & RANGE_STEP_MASK;
        let (Some(&prev), Some(last)) = (list.last(), iter.next()) else {
            return Err(malformed("range without both ends"));
        };
        let first = prev.checked_add(step).filter(|_| step != 0 && last > prev);
        let Some(first) = first else {
            return Err(malformed("invalid range"));
        };
        list.extend((first..=last).step_by(usize::from(step)));
    }
    Ok(DpiRange::List(list))
}
