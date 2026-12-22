//! Diversion state of a device: which controls report to the daemon. `write` sets all of
//! it, so with no bindings it is also the startup undo (it clears what logid, Solaar or a
//! crashed `hidrad` left behind) and the shutdown undo.

use hidpp::device::Device;
use hidpp::features::hires::{self, WheelFlags};
use hidpp::features::reprog::{self, LEFT_CLICK, RIGHT_CLICK, Reporting};
use hidpp::features::{HIRES_WHEEL, thumb};
use hidra_config::ThumbWheelCfg;

use crate::input::{Bindings, wants_raw_xy};
use crate::validate::Caps;

/// Writes the reporting state of every divertable control, the thumb wheel and the main
/// wheel. Unbound controls are undiverted. A failure does not stop the others; each is
/// returned with a name for the log. Left and right click are never touched.
pub fn write(
    dev: &Device,
    caps: &Caps,
    b: &Bindings,
    thumb_cfg: Option<&ThumbWheelCfg>,
) -> Vec<(String, hidpp::Error)> {
    let mut errors = Vec::new();
    let mut note = |what: String, r: hidpp::Result<()>| {
        if let Err(e) = r {
            errors.push((what, e));
        }
    };
    for c in &caps.controls {
        if !c.divertable() || c.cid == LEFT_CLICK || c.cid == RIGHT_CLICK {
            continue;
        }
        let bound = b.buttons.get(&c.cid);
        let reporting = Reporting {
            divert: bound.is_some(),
            raw_xy: bound.is_some_and(wants_raw_xy),
        };
        note(
            format!("control {:#06x}", c.cid),
            reprog::set_reporting(dev, c, reporting),
        );
    }
    if caps.thumb_wheel {
        note("thumb wheel".into(), write_thumb(dev, b, thumb_cfg));
    }
    if dev.has(HIRES_WHEEL) {
        note("main wheel".into(), clear_wheel_diversion(dev));
    }
    errors
}

/// Diverts nothing: `write` with no bindings and no thumb wheel config.
pub fn undo(dev: &Device, caps: &Caps) -> Vec<(String, hidpp::Error)> {
    write(dev, caps, &Bindings::none(), None)
}

/// Writes only when the mode or the direction differs from the device's.
fn write_thumb(dev: &Device, b: &Bindings, cfg: Option<&ThumbWheelCfg>) -> hidpp::Result<()> {
    let current = thumb::status(dev)?;
    let diverted = b.thumb.is_some();
    let inverted = cfg.map_or(current.inverted, |c| c.inverted);
    if diverted == current.diverted && inverted == current.inverted {
        return Ok(());
    }
    thumb::set_reporting(dev, diverted, inverted)
}

/// The main wheel is never diverted by `hidrad`: clear what another program left.
fn clear_wheel_diversion(dev: &Device) -> hidpp::Result<()> {
    let current = hires::get(dev)?;
    if !current.diverted {
        return Ok(());
    }
    hires::set(
        dev,
        WheelFlags {
            diverted: false,
            ..current
        },
    )
}
