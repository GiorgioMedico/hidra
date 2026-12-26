//! Diversion state of a device: which controls report to the daemon. `write` sets all of
//! it, so with no bindings it is also the startup undo (it clears what logid, Solaar or a
//! crashed `hidrad` left behind) and the shutdown undo.

use std::collections::BTreeMap;

use hidpp::device::Device;
use hidpp::features::hires::{self, WheelFlags};
use hidpp::features::reprog::{self, LEFT_CLICK, RIGHT_CLICK, Reporting};
use hidpp::features::{HIRES_WHEEL, thumb};

use crate::input::{Bindings, wants_raw_xy};
use crate::validate::Caps;

/// What `write` left on the device: only what went through, so a write that failed counts as
/// not done.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Diverted {
    pub controls: BTreeMap<u16, Reporting>,
    /// `(diverted, inverted)` of the thumb wheel; `None` when unknown.
    pub thumb: Option<(bool, bool)>,
}

type Failures = Vec<(String, hidpp::Error)>;

/// Writes the reporting state of every divertable control, the thumb wheel and the main
/// wheel. Unbound controls are undiverted. A failure does not stop the others; each is
/// returned with a name for the log. Left and right click are never touched. `thumb_inverted`
/// `None` keeps the direction the thumb wheel has.
///
/// With `last`, what an earlier call left, only what differs from it is written, decided
/// from that and not from the device, and the main wheel is left alone.
pub fn write(
    dev: &Device,
    caps: &Caps,
    b: &Bindings,
    thumb_inverted: Option<bool>,
    last: Option<&Diverted>,
) -> (Diverted, Failures) {
    let mut done = Diverted::default();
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
        let reporting = reporting(b, c.cid);
        if last.is_some_and(|l| l.controls.get(&c.cid) == Some(&reporting)) {
            done.controls.insert(c.cid, reporting);
            continue;
        }
        let r = reprog::set_reporting(dev, c, reporting);
        if r.is_ok() {
            done.controls.insert(c.cid, reporting);
        }
        note(control_name(c.cid), r);
    }
    if caps.thumb_wheel {
        let wanted = b.thumb.is_some();
        match write_thumb(dev, wanted, thumb_inverted, last.and_then(|l| l.thumb)) {
            Ok(state) => done.thumb = Some(state),
            Err(e) => note("thumb wheel".into(), Err(e)),
        }
    }
    if last.is_none() && dev.has(HIRES_WHEEL) {
        let cleared = clear_wheel_diversion(dev, caps.system_wheel);
        note("main wheel".into(), cleared);
    }
    (done, errors)
}

/// How a failure of a control is named.
pub fn control_name(cid: u16) -> String {
    format!("control {cid:#06x}")
}

/// What the bindings ask of a control.
pub fn reporting(b: &Bindings, cid: u16) -> Reporting {
    let bound = b.buttons.get(&cid);
    Reporting {
        divert: bound.is_some(),
        raw_xy: bound.is_some_and(wants_raw_xy),
    }
}

/// Diverts nothing: `write` with no bindings and no thumb wheel config.
pub fn undo(dev: &Device, caps: &Caps) -> Failures {
    write(dev, caps, &Bindings::none(), None, None).1
}

/// Writes only when the mode or the direction differs from `known`, the state the thumb wheel
/// has, or from what the device says when that is unknown. Returns the state after.
fn write_thumb(
    dev: &Device,
    diverted: bool,
    inverted: Option<bool>,
    known: Option<(bool, bool)>,
) -> hidpp::Result<(bool, bool)> {
    let (now_diverted, now_inverted) = match known {
        Some(state) => state,
        None => {
            let status = thumb::status(dev)?;
            (status.diverted, status.inverted)
        }
    };
    let inverted = inverted.unwrap_or(now_inverted);
    if diverted != now_diverted || inverted != now_inverted {
        thumb::set_reporting(dev, diverted, inverted)?;
    }
    Ok((diverted, inverted))
}

/// The main wheel is never diverted by `hidrad`: clear what another program left. Under the
/// system's driver (`system_wheel`) high resolution is written on, as everywhere.
fn clear_wheel_diversion(dev: &Device, system_wheel: bool) -> hidpp::Result<()> {
    let current = hires::get(dev)?;
    if !current.diverted {
        return Ok(());
    }
    hires::set(
        dev,
        WheelFlags {
            diverted: false,
            high_res: current.high_res || system_wheel,
            ..current
        },
    )
}
