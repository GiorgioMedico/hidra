//! Settings engine: read a device's current settings (`snapshot`) and write a
//! profile to it (`apply`). Always clears the `diverted` wheel bit.

use hidpp::device::Device;
use hidpp::features::dpi::{self, DpiRange};
use hidpp::features::hires::{self, WheelFlags};
use hidpp::features::smartshift::{self, WheelMode};
use hidra_config::{DpiRangeView, Settings, SmartShiftCfg, WheelCfg};

/// `auto_disengage` value meaning "never leave ratchet mode".
const NEVER_DISENGAGE: u8 = 255;
const THRESHOLD_MIN: u8 = 1;
const THRESHOLD_MAX: u8 = 254;

/// A feature the device lacks is `Ok(None)`; any other error is passed on.
fn optional<T>(r: hidpp::Result<T>) -> hidpp::Result<Option<T>> {
    match r {
        Err(hidpp::Error::Unsupported(_)) => Ok(None),
        r => r.map(Some),
    }
}

/// Reads the current DPI, SmartShift and wheel flags. A feature the device lacks
/// is `None` (not managed); so is SmartShift in free-spin, which the model cannot
/// hold. A failed read is an error: saving `None` for it would stick.
pub fn snapshot(dev: &Device) -> hidpp::Result<Settings> {
    Ok(Settings {
        dpi: read_dpi(dev)?,
        smartshift: read_smartshift(dev)?,
        wheel: read_wheel(dev)?,
        ..Settings::default()
    })
}

pub(crate) fn read_dpi(dev: &Device) -> hidpp::Result<Option<u16>> {
    Ok(optional(dpi::get(dev))?.map(|(current, _)| current))
}

pub(crate) fn read_smartshift(dev: &Device) -> hidpp::Result<Option<SmartShiftCfg>> {
    Ok(optional(smartshift::get(dev))?
        .filter(|s| s.mode == WheelMode::Ratchet)
        .map(|s| SmartShiftCfg {
            enabled: s.auto_disengage != NEVER_DISENGAGE,
            // When never-disengage (255) the stored threshold is the device default.
            threshold: if s.auto_disengage == NEVER_DISENGAGE {
                s.default_auto_disengage
            } else {
                s.auto_disengage
            }
            .clamp(THRESHOLD_MIN, THRESHOLD_MAX),
        }))
}

pub(crate) fn read_wheel(dev: &Device) -> hidpp::Result<Option<WheelCfg>> {
    Ok(optional(hires::get(dev))?.map(|w| WheelCfg {
        high_res: w.high_res,
        inverted: w.inverted,
    }))
}

/// Writes every `Some` field. One failure does not stop the others; each is returned with its
/// field name. Also returns the fields that went through.
pub fn apply(dev: &Device, s: &Settings) -> (Settings, Vec<(&'static str, hidpp::Error)>) {
    let mut written = Settings::default();
    let mut errors = Vec::new();
    let mut note = |field: &'static str, r: hidpp::Result<()>| match r {
        Ok(()) => true,
        Err(e) => {
            errors.push((field, e));
            false
        }
    };
    if let Some(dpi) = s.dpi
        && note("dpi", apply_dpi(dev, dpi))
    {
        written.dpi = Some(dpi);
    }
    if let Some(ss) = &s.smartshift
        && note("smartshift", apply_smartshift(dev, ss))
    {
        written.smartshift = Some(ss.clone());
    }
    if let Some(w) = &s.wheel
        && note("wheel", apply_wheel(dev, w))
    {
        written.wheel = Some(w.clone());
    }
    (written, errors)
}

/// Skips the write when the mouse already has the value (every reconnect applies).
fn apply_dpi(dev: &Device, wanted: u16) -> hidpp::Result<()> {
    let (current, _) = dpi::get(dev)?;
    if current == wanted {
        return Ok(());
    }
    dpi::set(dev, wanted)
}

pub(crate) fn apply_smartshift(dev: &Device, s: &SmartShiftCfg) -> hidpp::Result<()> {
    let auto_disengage = if s.enabled {
        s.threshold.clamp(THRESHOLD_MIN, THRESHOLD_MAX)
    } else {
        NEVER_DISENGAGE
    };
    smartshift::set(dev, WheelMode::Ratchet, auto_disengage)
}

/// The main wheel is never diverted, so `diverted` is always written clear. The read
/// first makes a device without the wheel fail before any write.
pub(crate) fn apply_wheel(dev: &Device, w: &WheelCfg) -> hidpp::Result<()> {
    hires::get(dev)?;
    hires::set(
        dev,
        WheelFlags {
            diverted: false,
            high_res: w.high_res,
            inverted: w.inverted,
        },
    )
}

pub fn to_range_view(range: &DpiRange) -> DpiRangeView {
    match range {
        DpiRange::Steps { min, max, step } => DpiRangeView::Steps {
            min: *min,
            max: *max,
            step: *step,
        },
        DpiRange::List(list) => DpiRangeView::List(list.clone()),
    }
}
