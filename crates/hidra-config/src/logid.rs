//! Import from logiops: the text of its `logid.cfg` as a Hidra config for the devices here.
//! logiops names a device, Hidra keys it by unit id. What it means is what logiops' own code
//! makes of it; what Hidra cannot do the same is left out and said.

use std::collections::HashSet;

use syntax::{Group, SyntaxError, Value};

use crate::action::{Action, Direction, ThumbWheelCfg};
use crate::model::{Config, DeviceConfig, DpiView, Settings, SmartShiftCfg, WheelCfg};

mod buttons;
mod syntax;
#[cfg(test)]
mod tests;

/// What logiops' flat entry and a profile may set, and the name of either.
const PROFILE_NAMES: [&str; 6] = [
    "name",
    "dpi",
    "smartshift",
    "hiresscroll",
    "thumbwheel",
    "buttons",
];
/// For a `smartshift` with no threshold on a device that has none.
const SMARTSHIFT_THRESHOLD_DEFAULT: i64 = 10;
/// The interval of a thumb wheel that does nothing by itself, as a settings file without one.
const THUMB_INTERVAL_DEFAULT: u16 = 2;

/// A device here, with what of it shapes what is brought over.
pub struct LocalDevice<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub dpi: Option<&'a DpiView>,
    pub smartshift: Option<&'a SmartShiftCfg>,
}

/// A key as the file says it.
#[derive(Clone, Copy, Debug)]
pub enum KeyRef<'a> {
    Name(&'a str),
    Code(u32),
}

#[derive(Debug, PartialEq)]
pub struct FromLogid {
    pub config: Config,
    pub left_out: Vec<LeftOut>,
}

#[derive(Debug, PartialEq)]
pub enum LogidError {
    /// Not a `logid.cfg`; the text says why, for the log.
    Syntax {
        line: usize,
        why: String,
    },
    NoDeviceHere,
}

/// One thing of the file that is not brought over.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LeftOut {
    pub place: Place,
    /// The word in the file, e.g. `ChangeDPI`.
    pub what: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Place {
    File,
    Device,
    Dpi,
    SmartShift,
    Wheel,
    ThumbWheel,
    ThumbLeft,
    ThumbRight,
    Button {
        cid: u16,
        direction: Option<Direction>,
    },
}

/// `key` gives the evdev name of a key, `None` if there is no such key.
pub fn from_logid(
    text: &str,
    local: &[LocalDevice],
    key: impl Fn(KeyRef) -> Option<String>,
) -> Result<FromLogid, LogidError> {
    let root = syntax::parse(text)
        .map_err(|SyntaxError { line, why }| LogidError::Syntax { line, why })?;
    let mut convert = Convert {
        key: &key,
        dpi: None,
        left_out: Vec::new(),
    };
    // `io_timeout` and `workers` are how logiops runs: nothing to bring, nothing to say.
    convert.known(&root, Place::File, &["devices", "io_timeout", "workers"]);
    let entries = find(&root, "devices").and_then(Value::as_list);
    let mut config = Config::default();
    for device in local {
        let entry = entries
            .unwrap_or_default()
            .iter()
            .filter_map(Value::as_group)
            .find(|e| find(e, "name").and_then(Value::as_str) == Some(device.name));
        if let Some(entry) = entry {
            let converted = convert.device(entry, device);
            config.devices.insert(device.id.to_string(), converted);
        }
    }
    if config.devices.is_empty() {
        return Err(LogidError::NoDeviceHere);
    }
    // Two devices of one name leave out the same things.
    let mut left_out = convert.left_out;
    let mut said = HashSet::new();
    left_out.retain(|item| said.insert(item.clone()));
    Ok(FromLogid { config, left_out })
}

fn find<'a>(group: &'a Group, name: &str) -> Option<&'a Value> {
    group
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, value)| value)
}

struct Convert<'a> {
    key: &'a dyn Fn(KeyRef) -> Option<String>,
    /// What the device being converted can do.
    dpi: Option<&'a DpiView>,
    left_out: Vec<LeftOut>,
}

impl<'a> Convert<'a> {
    fn leave(&mut self, place: Place, what: &str) {
        self.left_out.push(LeftOut {
            place,
            what: what.to_string(),
        });
    }

    /// Leaves out the settings of `group` that are not one of `names`.
    fn known(&mut self, group: &Group, place: Place, names: &[&str]) {
        for (name, _) in group {
            if !names.contains(&name.as_str()) {
                self.leave(place, name);
            }
        }
    }

    /// The setting `name` as `read` takes it; one of another type is left out.
    fn take<'v, T>(
        &mut self,
        group: &'v Group,
        name: &str,
        place: Place,
        read: impl Fn(&'v Value) -> Option<T>,
    ) -> Option<T> {
        let taken = read(find(group, name)?);
        if taken.is_none() {
            self.leave(place, name);
        }
        taken
    }

    fn device(&mut self, entry: &Group, local: &LocalDevice<'a>) -> DeviceConfig {
        self.dpi = local.dpi;
        let profile = self.profile(entry);
        let mut distances = Vec::new();
        let default = profile.map_or_else(Settings::default, |p| {
            self.settings(p, local.smartshift, &mut distances)
        });
        DeviceConfig {
            name: local.name.to_string(),
            default,
            gesture_threshold: self.distance(&distances),
            apps: Default::default(),
            removed: false,
        }
    }

    /// What logiops would use of an entry: the entry itself, or its default profile.
    fn profile<'v>(&mut self, entry: &'v Group) -> Option<&'v Group> {
        let profiles = find(entry, "profiles").and_then(Value::as_list);
        let default = find(entry, "default_profile").and_then(Value::as_str);
        let (Some(profiles), Some(default)) = (profiles, default) else {
            self.known(entry, Place::Device, &PROFILE_NAMES);
            return Some(entry);
        };
        self.known(
            entry,
            Place::Device,
            &["name", "default_profile", "profiles"],
        );
        let mut chosen = None;
        for profile in profiles.iter().filter_map(Value::as_group) {
            match find(profile, "name").and_then(Value::as_str) {
                Some(name) if name == default && chosen.is_none() => chosen = Some(profile),
                Some(name) => self.leave(Place::Device, name),
                None => {}
            }
        }
        if let Some(profile) = chosen {
            self.known(profile, Place::Device, &PROFILE_NAMES);
        }
        chosen
    }

    fn settings(
        &mut self,
        profile: &Group,
        smartshift: Option<&SmartShiftCfg>,
        distances: &mut Vec<Option<i64>>,
    ) -> Settings {
        let dpi = find(profile, "dpi").and_then(|v| self.dpi_of(v));
        let smartshift = self
            .take(profile, "smartshift", Place::SmartShift, Value::as_group)
            .and_then(|g| self.smartshift(g, smartshift));
        let wheel = find(profile, "hiresscroll").and_then(|v| self.wheel(v));
        let thumbwheel = self
            .take(profile, "thumbwheel", Place::ThumbWheel, Value::as_group)
            .map(|g| self.thumbwheel(g));
        let buttons = find(profile, "buttons").map(|v| self.buttons(v, distances));
        Settings {
            dpi,
            smartshift,
            wheel,
            buttons: buttons.unwrap_or_default(),
            thumbwheel,
        }
    }

    /// `dpi` is a number, or one for each sensor: Hidra has the first sensor. 0 is nothing.
    fn dpi_of(&mut self, value: &Value) -> Option<u16> {
        let values = match value {
            Value::List(list) => list.as_slice(),
            one => std::slice::from_ref(one),
        };
        let mut set = values.iter().filter(|v| **v != Value::Int(0));
        let first = set.next()?;
        if set.next().is_some() {
            self.leave(Place::Dpi, "dpi");
        }
        let dpi = self.round(first);
        if dpi.is_none() {
            self.leave(Place::Dpi, "dpi");
        }
        dpi
    }

    /// A DPI of the file as the device can do it.
    fn round(&self, value: &Value) -> Option<u16> {
        let dpi = u16::try_from(value.as_int()?).ok().filter(|d| *d > 0)?;
        Some(closest(dpi, self.dpi))
    }

    /// logiops' `on: false` is a wheel that spins freely; Hidra's `enabled: false` is one that
    /// always ratchets, the opposite. So nothing is set.
    fn smartshift(
        &mut self,
        group: &Group,
        local: Option<&SmartShiftCfg>,
    ) -> Option<SmartShiftCfg> {
        let place = Place::SmartShift;
        self.known(group, place, &["on", "threshold", "torque"]);
        if find(group, "torque").is_some() {
            self.leave(place, "torque");
        }
        if self.take(group, "on", place, Value::as_bool) == Some(false) {
            self.leave(place, "on = false");
            return None;
        }
        let written = self.take(group, "threshold", place, |v| {
            v.as_int().filter(|n| *n >= 0)
        });
        let threshold = written
            .or_else(|| local.map(|l| i64::from(l.threshold)))
            .unwrap_or(SMARTSHIFT_THRESHOLD_DEFAULT);
        Some(SmartShiftCfg {
            enabled: true,
            threshold: u8::try_from(threshold.clamp(1, 254)).ok()?,
        })
    }

    /// `hiresscroll` is a bool, or a group.
    fn wheel(&mut self, value: &Value) -> Option<WheelCfg> {
        let group = match value {
            Value::Bool(high_res) => {
                return Some(WheelCfg {
                    high_res: *high_res,
                    inverted: false,
                });
            }
            Value::Group(group) => group,
            _ => {
                self.leave(Place::Wheel, "hiresscroll");
                return None;
            }
        };
        let place = Place::Wheel;
        self.known(group, place, &["hires", "invert", "target", "up", "down"]);
        let high_res = self.take(group, "hires", place, Value::as_bool);
        let inverted = self.take(group, "invert", place, Value::as_bool);
        if self.take(group, "target", place, Value::as_bool) == Some(true) {
            self.leave(place, "target");
        }
        for name in ["up", "down"] {
            if find(group, name).is_some() {
                self.leave(place, name);
            }
        }
        Some(WheelCfg {
            high_res: high_res.unwrap_or(true),
            inverted: inverted.unwrap_or(false),
        })
    }

    /// Without `divert` logiops leaves the thumb wheel to scroll, whatever its sides say.
    fn thumbwheel(&mut self, group: &Group) -> ThumbWheelCfg {
        let place = Place::ThumbWheel;
        let names = ["divert", "invert", "left", "right", "proxy", "touch", "tap"];
        self.known(group, place, &names);
        for name in ["proxy", "touch", "tap"] {
            if find(group, name).is_some() {
                self.leave(place, name);
            }
        }
        let inverted = self.take(group, "invert", place, Value::as_bool);
        let diverted = self.take(group, "divert", place, Value::as_bool) == Some(true);
        let (left, right) = if diverted {
            (
                self.side(group, "left", Place::ThumbLeft),
                self.side(group, "right", Place::ThumbRight),
            )
        } else {
            (None, None)
        };
        if let (Some((_, one)), Some((_, other))) = (&left, &right)
            && one != other
        {
            self.leave(Place::ThumbRight, "interval");
        }
        let interval = left.as_ref().or(right.as_ref()).map(|(_, i)| *i);
        ThumbWheelCfg {
            inverted: inverted.unwrap_or(false),
            interval: interval.unwrap_or(THUMB_INTERVAL_DEFAULT),
            left: left.map(|(action, _)| action),
            right: right.map(|(action, _)| action),
        }
    }

    /// One side of the thumb wheel: its action and how far it turns for each.
    fn side(&mut self, wheel: &Group, name: &str, place: Place) -> Option<(Action, u16)> {
        let gesture = self.take(wheel, name, place, Value::as_group)?;
        let mode = self.mode(gesture, place)?;
        if mode.eq_ignore_ascii_case("NoPress") {
            return None;
        }
        let repeats = ["OnInterval", "OnFewPixels"]
            .iter()
            .any(|m| mode.eq_ignore_ascii_case(m));
        let action = find(gesture, "action").and_then(Value::as_group);
        let interval = find(gesture, "interval").and_then(Value::as_int);
        let (true, Some(action), Some(interval)) = (repeats, action, interval) else {
            self.leave(place, mode);
            return None;
        };
        let interval = u16::try_from(interval.clamp(1, i64::from(u16::MAX))).ok()?;
        Some((self.action(action, place)?, interval))
    }
}

/// `dpi` as the device can do it, the nearest it has; as written if that is unknown.
fn closest(dpi: u16, range: Option<&DpiView>) -> u16 {
    match range {
        Some(&DpiView::Steps { min, max, step }) if step > 0 && min <= max => {
            let (low, step) = (u32::from(min), u32::from(step));
            let steps = (u32::from(dpi.clamp(min, max)) - low + step / 2) / step;
            let steps = steps.min((u32::from(max) - low) / step);
            u16::try_from(low + steps * step).unwrap_or(max)
        }
        Some(DpiView::List { list }) => {
            let nearest = list.iter().copied().min_by_key(|v| v.abs_diff(dpi));
            nearest.unwrap_or(dpi)
        }
        _ => dpi,
    }
}
