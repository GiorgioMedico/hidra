//! Import from logiops: the text of its `logid.cfg` as a Hidra config for the devices here.
//! logiops names a device, Hidra keys it by unit id. What it means is what logiops' own code
//! makes of it; what Hidra cannot do the same is left out and said.

use std::collections::HashSet;

use syntax::{Group, SyntaxError, Value};

use crate::action::{Direction, ThumbWheelCfg};
use crate::model::{Config, DeviceConfig, DpiView, Settings, SmartShiftCfg, WheelCfg};

mod buttons;
mod syntax;
#[cfg(test)]
mod tests;
mod wheels;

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

/// A device here, with what of it shapes what is brought over.
pub struct LocalDevice<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub dpi: Option<&'a DpiView>,
    pub smartshift: Option<&'a SmartShiftCfg>,
    pub wheel: Option<&'a WheelCfg>,
    pub thumbwheel: Option<&'a ThumbWheelCfg>,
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
    /// The unit id of the device it is about; `None` for the file.
    pub device: Option<String>,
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
        device: None,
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
    // The same thing of one device is said once.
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
    /// The unit id of the device being converted, `None` for the file.
    device: Option<String>,
    /// What it can do.
    dpi: Option<&'a DpiView>,
    left_out: Vec<LeftOut>,
}

impl<'a> Convert<'a> {
    fn leave(&mut self, place: Place, what: &str) {
        self.left_out.push(LeftOut {
            device: self.device.clone(),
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
        self.device = Some(local.id.to_string());
        self.dpi = local.dpi;
        let profile = self.profile(entry);
        let mut distances = Vec::new();
        let default = profile.map_or_else(Settings::default, |p| {
            self.settings(p, local, &mut distances)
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
        local: &LocalDevice,
        distances: &mut Vec<Option<i64>>,
    ) -> Settings {
        let dpi = find(profile, "dpi").and_then(|v| self.dpi_of(v));
        let smartshift = self
            .take(profile, "smartshift", Place::SmartShift, Value::as_group)
            .and_then(|g| self.smartshift(g, local.smartshift));
        let wheel = find(profile, "hiresscroll").and_then(|v| self.wheel(v, local.wheel));
        let thumbwheel = self
            .take(profile, "thumbwheel", Place::ThumbWheel, Value::as_group)
            .and_then(|g| self.thumbwheel(g, local.thumbwheel));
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
            let written: Vec<_> = values.iter().map(written).collect();
            self.leave(Place::Dpi, &written.join(", "));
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
        let on = self.take(group, "on", place, Value::as_bool);
        if on == Some(false) {
            self.leave(place, "on = false");
            return None;
        }
        let written = self.take(group, "threshold", place, |v| {
            v.as_int().filter(|n| *n >= 0)
        });
        // Nothing of Hidra's written: what the mouse has stays.
        if on.is_none() && written.is_none() {
            return None;
        }
        let threshold = written
            .or_else(|| local.map(|l| i64::from(l.threshold)))
            .unwrap_or(SMARTSHIFT_THRESHOLD_DEFAULT);
        Some(SmartShiftCfg {
            enabled: true,
            threshold: u8::try_from(threshold.clamp(1, 254)).ok()?,
        })
    }
}

/// A value in the words of the file.
fn written(value: &Value) -> String {
    match value {
        Value::Int(n) => n.to_string(),
        Value::Str(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number | Value::List(_) | Value::Group(_) => "…".to_string(),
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
