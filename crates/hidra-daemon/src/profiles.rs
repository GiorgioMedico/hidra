//! Profiles per application: the D-Bus methods that edit them, the settings a device gets
//! for the application in front, and the switch that writes only the difference between two
//! profiles to the mouse.

use crate::apply::{apply_smartshift, apply_wheel, read_dpi, read_smartshift, read_wheel};
use crate::dbus::{ApiError, HidraApi, check_merged};
use crate::divert::{self, Diverted};
use crate::input::Bindings;
use crate::validate::{Caps, sanitize};
use crate::worker::lock;
use hidpp::device::Device;
use hidpp::features::{dpi, thumb};
use hidra_config::{APPS_MAX, DeviceConfig, Settings, WheelCfg, check_app};
use std::collections::btree_map::Entry;
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

/// A switch waits this long after the last request for the focus to settle (alt-tab passes
/// through windows).
pub const SWITCH_SETTLE: Duration = Duration::from_millis(150);
/// Starts the errors of a device that come from an application profile.
pub const APP_ERROR_PREFIX: &str = "apps.";

/// What a setup or a switch left on the mouse, as far as it knows; whatever failed is missing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Written {
    /// DPI, SmartShift and wheel; `thumbwheel` is the one the thumb wheel got.
    pub settings: Settings,
    pub diverted: Diverted,
}

const DPI: &str = "dpi";
const SMARTSHIFT: &str = "smartshift";
const WHEEL: &str = "wheel";
const THUMBWHEEL: &str = "thumbwheel";
/// The names `ResetAppSettings` takes: those of `Settings`.
const RESETTABLE: [&str; 5] = [DPI, SMARTSHIFT, WHEEL, THUMBWHEEL, "buttons"];
/// How the failure of a thumb wheel write is named.
pub const THUMB_WHAT: &str = "thumb wheel";

/// What a field of the mouse was before the first profile that the default one does not manage
/// wrote it, to put it back when that profile is left. Kept while the worker lives; nothing is
/// known of a value that was on the mouse when `hidrad` started.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Baseline {
    pub dpi: Option<u16>,
    pub smartshift: Option<hidra_config::SmartShiftCfg>,
    pub wheel: Option<hidra_config::WheelCfg>,
    pub thumb_inverted: Option<bool>,
    /// The fields `hidrad` wrote from a profile that the default one does not manage and has not
    /// put back: what is on the mouse for them is `hidrad`'s, not a value to go back to, with or
    /// without a baseline. It survives `Written`, which a reconnect clears.
    unrestored: BTreeSet<&'static str>,
    /// What refused its write for good (not a timeout), as `refusal_key` names it: a switch does
    /// not count it as a failure again. A name goes when the same write succeeds.
    pub refused: BTreeSet<String>,
}

impl Baseline {
    /// The default profile manages a field now: there is always a value to go back to.
    pub fn forget_managed(&mut self, default: &Settings) {
        let mut forget = |managed: bool, name| managed.then(|| self.unrestored.remove(name));
        forget(default.dpi.is_some(), DPI);
        forget(default.smartshift.is_some(), SMARTSHIFT);
        forget(default.wheel.is_some(), WHEEL);
        forget(default.thumbwheel.is_some(), THUMBWHEEL);
        let keep = |managed: bool| !managed;
        self.dpi = self.dpi.filter(|_| keep(default.dpi.is_some()));
        self.smartshift = self
            .smartshift
            .take()
            .filter(|_| keep(default.smartshift.is_some()));
        self.wheel = self.wheel.take().filter(|_| keep(default.wheel.is_some()));
        self.thumb_inverted = self
            .thumb_inverted
            .filter(|_| keep(default.thumbwheel.is_some()));
    }

    /// A setup wrote `written` for `wanted`: what only a profile manages is `hidrad`'s now.
    pub fn note_written(&mut self, default: &Settings, written: &Settings) {
        let mut note = |name, own: bool, done: bool| {
            if done && !own {
                self.unrestored.insert(name);
            }
        };
        note(DPI, default.dpi.is_some(), written.dpi.is_some());
        note(
            SMARTSHIFT,
            default.smartshift.is_some(),
            written.smartshift.is_some(),
        );
        note(WHEEL, default.wheel.is_some(), written.wheel.is_some());
    }
}

/// The settings of a device for the application in front, each profile with what its device
/// cannot take left out, and what was left out.
pub struct Clean {
    pub default: Settings,
    pub effective: Settings,
    pub skipped: Vec<String>,
    /// See `keep_high_res`.
    pub system_wheel: bool,
}

/// Under the system's Logitech driver, as by Bluetooth, the wheel's high resolution was turned
/// on by the kernel, which divides what the wheel sends: off, scrolling would be many times
/// slower. It is written on whatever is saved; the saved value is for the receiver.
fn keep_high_res(wheel: &mut Option<WheelCfg>, system_wheel: bool) {
    if let Some(w) = wheel {
        w.high_res |= system_wheel;
    }
}

/// An invalid field of an application profile falls back to the default profile's value:
/// each is cleaned alone, then laid over the other.
pub fn clean(default: &Settings, app: Option<(&str, &Settings)>, caps: &Caps) -> Clean {
    let (mut default, mut skipped) = sanitize(default, caps);
    let mut effective = match app {
        Some((id, settings)) => {
            let (mine, msgs) = sanitize(settings, caps);
            skipped.extend(
                msgs.into_iter()
                    .map(|m| format!("{APP_ERROR_PREFIX}{id}.{m}")),
            );
            default.merged(&mine)
        }
        None => default.clone(),
    };
    keep_high_res(&mut default.wheel, caps.system_wheel);
    keep_high_res(&mut effective.wheel, caps.system_wheel);
    Clean {
        default,
        effective,
        skipped,
        system_wheel: caps.system_wheel,
    }
}

/// One field that a profile may manage and the default one may not.
struct Field<'a, T> {
    name: &'static str,
    last: &'a Option<T>,
    target: &'a Option<T>,
    /// The default profile manages it, so there is always a value to go back to.
    own: bool,
}

impl<T: Clone + PartialEq> Field<'_, T> {
    /// The value the field has afterwards, as far as known. A value is written only when it
    /// is not the one `last` wrote. A field the default profile does not manage is read
    /// before the first profile writes it, and written back when it is no longer managed.
    fn switch(
        self,
        baseline: &mut Option<T>,
        unrestored: &mut BTreeSet<&'static str>,
        errors: &mut Vec<(String, hidpp::Error)>,
        read: impl FnOnce() -> hidpp::Result<Option<T>>,
        write: impl FnOnce(&T) -> hidpp::Result<()>,
    ) -> Option<T> {
        let mut note = |e| errors.push((self.name.to_string(), e));
        let (value, restoring) = match self.target {
            Some(v) if self.last.as_ref() == Some(v) => return self.last.clone(),
            Some(v) => {
                // Not a value `hidrad` wrote: that one is no baseline.
                if !self.own && baseline.is_none() && !unrestored.contains(self.name) {
                    match read() {
                        Ok(value) => *baseline = value,
                        Err(e) => {
                            note(e);
                            return self.last.clone();
                        }
                    }
                }
                (v.clone(), false)
            }
            None => match baseline.clone() {
                // The profile's value was the one the mouse had: nothing to write.
                Some(back) if self.last.as_ref() == Some(&back) => {
                    *baseline = None;
                    unrestored.remove(self.name);
                    return None;
                }
                Some(back) => (back, true),
                None => return self.last.clone(),
            },
        };
        match write(&value) {
            // What the mouse had is not a value of a profile: nothing of `hidrad`'s is on it.
            // It is forgotten only now: a write that failed leaves it to the next try.
            Ok(()) if restoring => {
                *baseline = None;
                unrestored.remove(self.name);
                None
            }
            Ok(()) => {
                if !self.own {
                    unrestored.insert(self.name);
                }
                Some(value)
            }
            Err(e) => {
                note(e);
                None
            }
        }
    }
}

/// The wheel to go back to once a profile is left.
fn read_baseline_wheel(dev: &Device, system_wheel: bool) -> hidpp::Result<Option<WheelCfg>> {
    let mut wheel = read_wheel(dev)?;
    keep_high_res(&mut wheel, system_wheel);
    Ok(wheel)
}

/// Moves the mouse from what `last` wrote to the profile `to`, writing only what differs.
/// Every failure is returned with a name; what failed is not in the result.
pub fn switch(
    dev: &Device,
    caps: &Caps,
    last: &Written,
    to: &Clean,
    bindings: &Bindings,
    base: &mut Baseline,
) -> (Written, Vec<(String, hidpp::Error)>) {
    let (own, wanted) = (&to.default, &to.effective);
    base.forget_managed(own);
    let mut errors = Vec::new();
    let mut settings = Settings {
        dpi: Field {
            name: "dpi",
            last: &last.settings.dpi,
            target: &wanted.dpi,
            own: own.dpi.is_some(),
        }
        .switch(
            &mut base.dpi,
            &mut base.unrestored,
            &mut errors,
            || read_dpi(dev),
            |v| dpi::set(dev, *v),
        ),
        smartshift: Field {
            name: "smartshift",
            last: &last.settings.smartshift,
            target: &wanted.smartshift,
            own: own.smartshift.is_some(),
        }
        .switch(
            &mut base.smartshift,
            &mut base.unrestored,
            &mut errors,
            || read_smartshift(dev),
            |v| apply_smartshift(dev, v),
        ),
        wheel: Field {
            name: "wheel",
            last: &last.settings.wheel,
            target: &wanted.wheel,
            own: own.wheel.is_some(),
        }
        .switch(
            &mut base.wheel,
            &mut base.unrestored,
            &mut errors,
            || read_baseline_wheel(dev, to.system_wheel),
            |v| apply_wheel(dev, v),
        ),
        ..Settings::default()
    };
    let inverted = thumb_inverted(last, to, base);
    let (diverted, failed) = divert::write(dev, caps, bindings, inverted, Some(&last.diverted));
    errors.extend(failed);
    thumb_restored(
        base,
        own.thumbwheel.is_some(),
        wanted.thumbwheel.is_some(),
        &diverted,
    );
    settings.thumbwheel = wanted
        .thumbwheel
        .clone()
        .filter(|_| diverted.thumb.is_some());
    let new = errors.iter().filter(|(_, e)| !is_transient(e));
    let new: Vec<String> = new.map(|(w, _)| refusal_key(w, caps, bindings)).collect();
    note_refusals(base, (&settings, &diverted), new);
    (Written { settings, diverted }, errors)
}

/// The direction the thumb wheel gets: the profile's, or, when no profile manages it, the one
/// it had before one did; `None` keeps the one it has.
fn thumb_inverted(last: &Written, to: &Clean, base: &mut Baseline) -> Option<bool> {
    match &to.effective.thumbwheel {
        Some(cfg) => {
            let untouched =
                to.default.thumbwheel.is_none() && !base.unrestored.contains(THUMBWHEEL);
            if untouched && base.thumb_inverted.is_none() {
                base.thumb_inverted = last.diverted.thumb.map(|(_, inverted)| inverted);
            }
            Some(cfg.inverted)
        }
        None => base.thumb_inverted,
    }
}

/// After a write of the thumb wheel: a direction a profile set is `hidrad`'s until it is back
/// to the one the wheel had, which is forgotten then.
pub fn thumb_restored(base: &mut Baseline, own: bool, managed: bool, diverted: &Diverted) {
    let Some((_, inverted)) = diverted.thumb else {
        return;
    };
    if managed && !own {
        base.unrestored.insert(THUMBWHEEL);
    } else if !managed && base.thumb_inverted == Some(inverted) {
        base.thumb_inverted = None;
        base.unrestored.remove(THUMBWHEEL);
    }
}

/// Before a full setup writes a field that only a profile manages: with no baseline and none
/// of `hidrad`'s own value on the mouse, what the mouse has is read, to be put back. A field
/// that cannot be read is taken out of `writes` and returned with its error: not written now.
pub fn capture(
    dev: &Device,
    to: &Clean,
    base: &mut Baseline,
    writes: &mut Settings,
) -> Vec<(String, hidpp::Error)> {
    let mut errors = Vec::new();
    let (own, wanted) = (&to.default, &to.effective);
    let unrestored = &mut base.unrestored;
    let mut field =
        |name: &'static str, needed: bool, read: &mut dyn FnMut() -> hidpp::Result<()>| {
            if needed
                && !unrestored.contains(name)
                && let Err(e) = read()
            {
                errors.push((name.to_string(), e));
                return false;
            }
            true
        };
    let ok = field(
        DPI,
        wanted.dpi.is_some() && own.dpi.is_none() && base.dpi.is_none(),
        &mut || read_dpi(dev).map(|v| base.dpi = v),
    );
    writes.dpi = writes.dpi.filter(|_| ok);
    let ok = field(
        SMARTSHIFT,
        wanted.smartshift.is_some() && own.smartshift.is_none() && base.smartshift.is_none(),
        &mut || read_smartshift(dev).map(|v| base.smartshift = v),
    );
    writes.smartshift = writes.smartshift.take().filter(|_| ok);
    let ok = field(
        WHEEL,
        wanted.wheel.is_some() && own.wheel.is_none() && base.wheel.is_none(),
        &mut || read_baseline_wheel(dev, to.system_wheel).map(|v| base.wheel = v),
    );
    writes.wheel = writes.wheel.take().filter(|_| ok);
    errors
}

/// `capture` for the direction of the thumb wheel; `Err` when it could not be read.
pub fn capture_thumb(
    dev: &Device,
    caps: &Caps,
    (default, effective): (&Settings, &Settings),
    base: &mut Baseline,
) -> hidpp::Result<()> {
    let needed = caps.thumb_wheel
        && effective.thumbwheel.is_some()
        && default.thumbwheel.is_none()
        && base.thumb_inverted.is_none()
        && !base.unrestored.contains(THUMBWHEEL);
    if needed {
        base.thumb_inverted = Some(thumb::status(dev)?.inverted);
    }
    Ok(())
}

/// A write that did not get an answer in time: another attempt may do better.
pub(crate) fn is_transient(e: &hidpp::Error) -> bool {
    matches!(e, hidpp::Error::Timeout | hidpp::Error::Io(_))
}

/// What refused is named by what was written: a control that refuses to divert may well undivert.
pub(crate) fn refusal_key(what: &str, caps: &Caps, b: &Bindings) -> String {
    let control = caps
        .controls
        .iter()
        .find(|c| divert::control_name(c.cid) == what);
    match control {
        Some(c) => format!("{what} {:?}", divert::reporting(b, c.cid)),
        None => what.to_string(),
    }
}

/// Notes what refused for good (`new`, as `refusal_key` names it) and forgets what has been
/// written since.
pub fn note_refusals(
    base: &mut Baseline,
    done: (&Settings, &Diverted),
    new: impl IntoIterator<Item = String>,
) {
    let (settings, diverted) = done;
    for (cid, r) in &diverted.controls {
        base.refused
            .remove(&format!("{} {r:?}", divert::control_name(*cid)));
    }
    let written = [
        (DPI, settings.dpi.is_some()),
        (SMARTSHIFT, settings.smartshift.is_some()),
        (WHEEL, settings.wheel.is_some()),
        (THUMB_WHAT, diverted.thumb.is_some()),
    ];
    for (name, _) in written.iter().filter(|(_, ok)| *ok) {
        base.refused.remove(*name);
    }
    base.refused.extend(new);
}

/// A full setup puts back what the settings leave unmanaged and a profile changed before: the
/// DPI, SmartShift and wheel the mouse had. A value is forgotten once it is written back.
pub fn restore(
    dev: &Device,
    wanted: &Settings,
    base: &mut Baseline,
) -> Vec<(String, hidpp::Error)> {
    let mut errors = Vec::new();
    let mut put = |name: &str, r: hidpp::Result<()>| {
        let ok = r.is_ok();
        if let Err(e) = r {
            errors.push((name.to_string(), e));
        }
        ok
    };
    if let (None, Some(v)) = (&wanted.dpi, base.dpi)
        && put(DPI, dpi::set(dev, v))
    {
        base.dpi = None;
        base.unrestored.remove(DPI);
    }
    if let (None, Some(v)) = (&wanted.smartshift, &base.smartshift)
        && put(SMARTSHIFT, apply_smartshift(dev, v))
    {
        base.smartshift = None;
        base.unrestored.remove(SMARTSHIFT);
    }
    if let (None, Some(v)) = (&wanted.wheel, &base.wheel)
        && put(WHEEL, apply_wheel(dev, v))
    {
        base.wheel = None;
        base.unrestored.remove(WHEEL);
    }
    errors
}

/// The switches a worker has been asked for and has not started.
#[derive(Default)]
pub struct Switches(HashMap<u8, Pending>);

struct Pending {
    /// The focus has settled at this time.
    due: Instant,
    /// The focus has settled and a button is held: it goes on when none is, as long as that
    /// takes. Such a switch has no time of its own.
    waiting: bool,
}

impl Switches {
    /// A request resets the settling time; one that already waits for a release goes on waiting.
    pub fn ask(&mut self, index: u8, now: Instant) {
        let pending = self.0.entry(index).or_insert(Pending {
            due: now,
            waiting: false,
        });
        if !pending.waiting {
            pending.due = now + SWITCH_SETTLE;
        }
    }

    /// A switch that was about to start found a button held: it waits for the release.
    pub fn wait(&mut self, index: u8, now: Instant) {
        let pending = self.0.entry(index).or_insert(Pending {
            due: now,
            waiting: true,
        });
        pending.waiting = true;
    }

    pub fn forget(&mut self, index: u8) {
        self.0.remove(&index);
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// When the worker has to look again for the focus to settle. A waiting switch needs no
    /// time: a release wakes the worker.
    pub fn wake(&self) -> Option<Instant> {
        self.0.values().filter(|p| !p.waiting).map(|p| p.due).min()
    }

    /// The devices to look at: the focus has settled, or a switch waits and `idle` says that
    /// nothing is held any more.
    pub fn ready(&self, now: Instant, idle: impl Fn(u8) -> bool) -> Vec<u8> {
        let ready = self.0.iter().filter(|(i, p)| match p.waiting {
            true => idle(**i),
            false => p.due <= now,
        });
        ready.map(|(index, _)| *index).collect()
    }

    /// Whether `index` may switch now: the focus has settled and nothing is held. Takes it off
    /// the list when it may; otherwise it waits for the release.
    pub fn take_turn(&mut self, index: u8, now: Instant, idle: bool) -> bool {
        let Some(pending) = self.0.get_mut(&index) else {
            return false;
        };
        if !pending.waiting && pending.due > now {
            return false;
        }
        pending.waiting = true;
        if idle {
            self.0.remove(&index);
        }
        idle
    }
}

impl HidraApi {
    /// Adds the profile of an application, with no differences yet, or renames it when it is
    /// there.
    pub fn add_app(&self, id: &str, app: &str, name: &str) -> Result<(), ApiError> {
        check_app(app, name).map_err(ApiError::Invalid)?;
        self.edit_device(id, |device, _| {
            let mut device = device.clone();
            let count = device.apps.len();
            let profile = device.apps.entry(app.to_string());
            if count >= APPS_MAX && matches!(profile, Entry::Vacant(_)) {
                let msg = format!("at most {APPS_MAX} application profiles per device");
                return Err(ApiError::Invalid(msg));
            }
            profile.or_default().name = name.to_string();
            Ok((device, Vec::new()))
        })
    }

    pub fn remove_app(&self, id: &str, app: &str) -> Result<(), ApiError> {
        self.edit_device(id, |device, _| {
            let mut device = device.clone();
            device.apps.remove(app).ok_or_else(no_profile)?;
            Ok((device, Vec::new()))
        })
    }

    /// `json` is laid over the app's effective settings as `SetSettings` lays it over the
    /// default ones, checked the same way, and what then equals the default profile is dropped.
    /// A button set to `default` stays when the default profile binds it: it is the factory
    /// behaviour in that app.
    pub fn set_app_settings(&self, id: &str, app: &str, json: &str) -> Result<(), ApiError> {
        let over: Settings =
            serde_json::from_str(json).map_err(|e| ApiError::BadJson(e.to_string()))?;
        self.edit_device(id, |device, caps| {
            let profile = device.apps.get(app).ok_or_else(no_profile)?;
            let (default, mine, dropped) = match caps {
                Some(caps) => {
                    let (default, _) = sanitize(&device.default, caps);
                    let (mine, dropped) = sanitize(&profile.settings, caps);
                    (default, mine, dropped)
                }
                None => (device.default.clone(), profile.settings.clone(), Vec::new()),
            };
            let current = default.merged(&mine);
            let merged = current.merged(&over);
            check_merged(id, &current, &merged, caps)?;
            let mut device = device.clone();
            if let Some(profile) = device.apps.get_mut(app) {
                profile.settings = merged.only_differences(&default);
            }
            let dropped = dropped
                .into_iter()
                .map(|m| format!("{APP_ERROR_PREFIX}{app}.{m}"))
                .collect();
            Ok((device, dropped))
        })
    }

    /// Takes the named fields out of the app's stored settings: it follows the default profile
    /// again for them. `buttons` is all of the buttons. A field that is not stored is no error.
    pub fn reset_app_settings(
        &self,
        id: &str,
        app: &str,
        fields: &[String],
    ) -> Result<(), ApiError> {
        if fields.is_empty() {
            return Err(ApiError::Invalid("no fields to reset".to_string()));
        }
        if let Some(bad) = fields.iter().find(|f| !RESETTABLE.contains(&f.as_str())) {
            return Err(ApiError::Invalid(format!("unknown field {bad:?}")));
        }
        self.edit_device(id, |device, _| {
            let mut device = device.clone();
            let profile = device.apps.get_mut(app).ok_or_else(no_profile)?;
            let settings = &mut profile.settings;
            for field in fields {
                match field.as_str() {
                    DPI => settings.dpi = None,
                    SMARTSHIFT => settings.smartshift = None,
                    WHEEL => settings.wheel = None,
                    THUMBWHEEL => settings.thumbwheel = None,
                    _ => settings.buttons.clear(),
                }
            }
            Ok((device, Vec::new()))
        })
    }

    /// Edits one device's config under the lock, saves it, and asks the device's worker to
    /// apply it when the settings in force for the application in front changed. Nothing is
    /// written when `edit` fails or changes nothing.
    fn edit_device(
        &self,
        id: &str,
        edit: impl FnOnce(&DeviceConfig, Option<&Caps>) -> Result<(DeviceConfig, Vec<String>), ApiError>,
    ) -> Result<(), ApiError> {
        let mut state = lock(&self.state);
        let Some(device) = state.config.devices.get(id).cloned() else {
            return Err(ApiError::UnknownDevice(id.to_string()));
        };
        let caps = state.live.get(id).and_then(|l| l.caps.as_ref());
        let (edited, dropped) = edit(&device, caps)?;
        if edited == device {
            return Ok(());
        }
        let app = state.active_app.clone();
        let changes_mouse = edited.effective(app.as_deref()) != device.effective(app.as_deref());
        let mut config = state.config.clone();
        config.devices.insert(id.to_string(), edited);
        Self::write_config(&mut state, config)?;
        for msg in &dropped {
            eprintln!("hidrad: {id}: dropped saved {msg}");
        }
        if let Some(live) = state.live.get_mut(id) {
            live.errors
                .extend(dropped.iter().map(|m| format!("dropped saved {m}")));
        }
        let live = state.live.get(id).filter(|l| l.online);
        let handle = live
            .and_then(|l| l.handle.clone())
            .filter(|_| changes_mouse);
        drop(state);
        self.apply_and_notify(id, handle)
    }
}

fn no_profile() -> ApiError {
    ApiError::Invalid("no profile for this app".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{Fixture, ID, dpi, fixture, initial_settings, without_range};
    use crate::worker::WorkerMsg;
    use hidra_config::{Action, AppProfile, Config, DeviceView, LoadOutcome, SmartShiftCfg};
    use std::fs;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    const APP: &str = "org.gnome.Terminal.desktop";
    const BACK: &str = "0x0053";

    fn apps_on_disk(f: &Fixture) -> std::collections::BTreeMap<String, AppProfile> {
        match hidra_config::load(&f.path) {
            LoadOutcome::Loaded(c) => c.devices[ID].apps.clone(),
            other => panic!("{other:?}"),
        }
    }

    fn view(f: &Fixture) -> DeviceView {
        serde_json::from_str(&f.api.get_device(ID).unwrap()).unwrap()
    }

    fn keys(names: &[&str]) -> Action {
        Action::Keys {
            keys: names.iter().map(|n| (*n).to_string()).collect(),
        }
    }

    /// A profile in the config, in memory and on disk.
    fn seed_app(f: &Fixture, app: &str, settings: Settings) {
        let mut state = lock(&f.api.state);
        let mut config: Config = state.config.clone();
        let profile = AppProfile {
            name: app.to_string(),
            settings,
        };
        config
            .devices
            .get_mut(ID)
            .unwrap()
            .apps
            .insert(app.into(), profile);
        hidra_config::save(&f.path, &config).unwrap();
        state.config = config;
    }

    fn no_profile(r: Result<(), ApiError>) {
        assert!(
            matches!(&r, Err(ApiError::Invalid(m)) if m == "no profile for this app"),
            "{r:?}"
        );
    }

    #[test]
    fn add_app_saves_an_empty_profile_and_asks_nobody() {
        let f = fixture("add_app", true, false);
        assert_eq!(f.api.add_app(ID, APP, "Terminal"), Ok(()));
        let apps = apps_on_disk(&f);
        assert_eq!(apps[APP].name, "Terminal");
        assert_eq!(apps[APP].settings, Settings::default());
        assert_eq!(view(&f).apps[APP].name, "Terminal");
        assert_eq!(f.changes.load(Ordering::SeqCst), 1);
        assert!(f.worker.try_recv().is_err(), "nothing on the mouse changes");
    }

    #[test]
    fn add_app_again_changes_only_the_name() {
        let f = fixture("add_again", false, false);
        seed_app(&f, APP, dpi(800));
        assert_eq!(f.api.add_app(ID, APP, "Console"), Ok(()));
        let apps = apps_on_disk(&f);
        assert_eq!(apps[APP].name, "Console");
        assert_eq!(apps[APP].settings, dpi(800));
        let before = fs::read(&f.path).unwrap();
        let changes = f.changes.load(Ordering::SeqCst);
        assert_eq!(f.api.add_app(ID, APP, "Console"), Ok(()));
        assert_eq!(fs::read(&f.path).unwrap(), before);
        assert_eq!(f.changes.load(Ordering::SeqCst), changes);
    }

    #[test]
    fn add_app_refuses_what_is_out_of_the_limits() {
        let f = fixture("add_limits", false, false);
        let before = fs::read(&f.path).unwrap();
        let long = "x".repeat(256);
        for (app, name) in [
            ("", "A"),
            ("a", ""),
            (long.as_str(), "A"),
            ("a", long.as_str()),
            ("a\nb", "A"),
            ("a", "A\u{7f}"),
        ] {
            let r = f.api.add_app(ID, app, name);
            assert!(
                matches!(r, Err(ApiError::Invalid(_))),
                "{app:?} {name:?}: {r:?}"
            );
        }
        assert!(matches!(
            f.api.add_app("nope", "a", "A"),
            Err(ApiError::UnknownDevice(_))
        ));
        assert_eq!(fs::read(&f.path).unwrap(), before);
        assert_eq!(
            f.api.add_app(ID, &"x".repeat(255), &"y".repeat(255)),
            Ok(())
        );
        for i in 0..63 {
            assert_eq!(f.api.add_app(ID, &format!("app{i}"), "A"), Ok(()));
        }
        let r = f.api.add_app(ID, "one-too-many", "A");
        assert!(
            matches!(&r, Err(ApiError::Invalid(m)) if m.contains("64")),
            "{r:?}"
        );
        // One that is there can still be renamed.
        assert_eq!(f.api.add_app(ID, "app0", "Renamed"), Ok(()));
        assert_eq!(apps_on_disk(&f).len(), 64);
    }

    #[test]
    fn remove_app_and_its_errors() {
        let f = fixture("remove_app", false, false);
        no_profile(f.api.remove_app(ID, APP));
        seed_app(&f, APP, dpi(800));
        assert_eq!(f.api.remove_app(ID, APP), Ok(()));
        assert!(apps_on_disk(&f).is_empty());
        assert!(matches!(
            f.api.remove_app("nope", APP),
            Err(ApiError::UnknownDevice(_))
        ));
    }

    #[test]
    fn only_a_change_of_the_mouse_is_applied() {
        let f = fixture("apply_only", true, false);
        seed_app(&f, APP, dpi(800));
        // Not in front: the mouse is not touched, the app still hears of it.
        assert_eq!(f.api.set_app_settings(ID, APP, r#"{"dpi":900}"#), Ok(()));
        assert!(f.worker.try_recv().is_err());
        let changes = f.changes.load(Ordering::SeqCst);
        assert!(changes > 0);
        lock(&f.api.state).active_app = Some(APP.to_string());
        assert_eq!(f.api.set_app_settings(ID, APP, r#"{"dpi":700}"#), Ok(()));
        let first = f.worker.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(matches!(first, WorkerMsg::Apply { index: 1 }));
        assert_eq!(f.changes.load(Ordering::SeqCst), changes + 1);
        // Another app in front: removing this profile changes nothing on the mouse.
        lock(&f.api.state).active_app = Some("other.desktop".to_string());
        assert_eq!(f.api.remove_app(ID, APP), Ok(()));
        assert!(f.worker.try_recv().is_err());
        seed_app(&f, APP, dpi(800));
        lock(&f.api.state).active_app = Some(APP.to_string());
        assert_eq!(f.api.remove_app(ID, APP), Ok(()));
        assert!(matches!(
            f.worker.try_recv(),
            Ok(WorkerMsg::Apply { index: 1 })
        ));
    }

    #[test]
    fn set_app_settings_lays_the_overlay_over_the_effective_settings() {
        let f = fixture("app_overlay", false, false);
        let mut default = initial_settings();
        default.smartshift = Some(SmartShiftCfg {
            enabled: true,
            threshold: 10,
        });
        default.buttons.insert(BACK.into(), keys(&["KEY_A"]));
        crate::fixture::seed(&f, default.clone());
        assert_eq!(f.api.add_app(ID, APP, "Terminal"), Ok(()));
        assert_eq!(f.api.set_app_settings(ID, APP, r#"{"dpi":800}"#), Ok(()));
        let bind = r#"{"buttons":{"0x0056":{"type":"pan"}}}"#;
        assert_eq!(f.api.set_app_settings(ID, APP, bind), Ok(()));
        let got = &apps_on_disk(&f)[APP].settings;
        assert_eq!(got.dpi, Some(800), "the first call is kept by the second");
        assert_eq!(got.buttons["0x0056"], Action::Pan);
        assert_eq!(got.smartshift, None, "what is the default's is not stored");
        assert_eq!(
            view(&f).settings,
            default,
            "the default profile is not touched"
        );
        // The same value as the default profile's is the way back to it.
        assert_eq!(f.api.set_app_settings(ID, APP, r#"{"dpi":1000}"#), Ok(()));
        let got = &apps_on_disk(&f)[APP].settings;
        assert_eq!(got.dpi, None);
        assert_eq!(got.buttons.len(), 1);
        let same = format!(r#"{{"buttons":{{"{BACK}":{{"type":"keys","keys":["KEY_A"]}}}}}}"#);
        assert_eq!(f.api.set_app_settings(ID, APP, &same), Ok(()));
        assert_eq!(apps_on_disk(&f)[APP].settings.buttons.len(), 1);
    }

    #[test]
    fn default_in_a_profile_stays_only_where_the_default_binds() {
        let f = fixture("app_default", false, false);
        let mut default = initial_settings();
        default.buttons.insert(BACK.into(), keys(&["KEY_A"]));
        crate::fixture::seed(&f, default);
        f.api.add_app(ID, APP, "T").unwrap();
        let both = format!(
            r#"{{"buttons":{{"{BACK}":{{"type":"default"}},"0x0056":{{"type":"default"}}}}}}"#
        );
        assert_eq!(f.api.set_app_settings(ID, APP, &both), Ok(()));
        let got = &apps_on_disk(&f)[APP].settings;
        assert_eq!(got.buttons.keys().collect::<Vec<_>>(), [BACK]);
        assert_eq!(got.buttons[BACK], Action::Default);
        // It is what the app gets: the control is not bound there.
        let device = lock(&f.api.state).config.devices[ID].clone();
        assert_eq!(device.effective(Some(APP)).buttons[BACK], Action::Default);
    }

    #[test]
    fn set_app_settings_is_checked_like_set_settings() {
        let f = fixture("app_invalid", false, false);
        f.api.add_app(ID, APP, "T").unwrap();
        let before = fs::read(&f.path).unwrap();
        let r = |app: &str, json: &str| f.api.set_app_settings(ID, app, json);
        assert!(matches!(r(APP, "{dpi"), Err(ApiError::BadJson(_))));
        assert!(matches!(r(APP, r#"{"dpii":1}"#), Err(ApiError::BadJson(_))));
        no_profile(r("other.desktop", "{}"));
        assert!(matches!(
            f.api.set_app_settings("nope", APP, "{}"),
            Err(ApiError::UnknownDevice(_))
        ));
        let zero = r#"{"smartshift":{"enabled":true,"threshold":0}}"#;
        let left_click = r#"{"buttons":{"0x0050":{"type":"keys","keys":["KEY_A"]}}}"#;
        let bad_key = r#"{"buttons":{"0x0053":{"type":"keys","keys":["KEY_NOPE"]}}}"#;
        for json in [zero, r#"{"dpi":1525}"#, left_click, bad_key] {
            assert!(matches!(r(APP, json), Err(ApiError::Invalid(_))), "{json}");
        }
        assert_eq!(fs::read(&f.path).unwrap(), before);
    }

    #[test]
    fn set_app_settings_needs_the_capabilities_for_what_reaches_the_mouse() {
        let f = fixture("app_no_caps", false, false);
        f.api.add_app(ID, APP, "T").unwrap();
        without_range(&f);
        let before = fs::read(&f.path).unwrap();
        for json in [r#"{"dpi":800}"#, r#"{"buttons":{"0x0053":{"type":"pan"}}}"#] {
            let r = f.api.set_app_settings(ID, APP, json);
            assert!(
                matches!(&r, Err(ApiError::Invalid(m)) if m.contains("unknown")),
                "{r:?}"
            );
        }
        assert_eq!(fs::read(&f.path).unwrap(), before);
        // Fields that never reach the range are fine.
        let ss = r#"{"smartshift":{"enabled":false,"threshold":20}}"#;
        assert_eq!(f.api.set_app_settings(ID, APP, ss), Ok(()));
    }

    #[test]
    fn app_profile_methods_refuse_a_read_only_config() {
        let f = fixture("app_ro", false, true);
        let before = fs::read(&f.path).unwrap();
        assert!(matches!(f.api.add_app(ID, APP, "T"), Err(ApiError::Io(_))));
        assert!(matches!(
            f.api.remove_app(ID, APP),
            Err(ApiError::Invalid(_))
        ));
        assert_eq!(fs::read(&f.path).unwrap(), before);
        assert_eq!(f.changes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_saved_bad_field_of_a_profile_is_dropped_by_the_next_change() {
        let f = fixture("app_saved_bad", false, false);
        let mut bad = dpi(1525);
        bad.buttons.insert("0x0050".into(), keys(&["KEY_A"]));
        seed_app(&f, APP, bad);
        assert_eq!(f.api.set_app_settings(ID, APP, r#"{"dpi":800}"#), Ok(()));
        let got = &apps_on_disk(&f)[APP].settings;
        assert_eq!(got.dpi, Some(800));
        assert!(got.buttons.is_empty());
        let errors = view(&f).errors;
        assert!(
            errors
                .iter()
                .any(|e| e.starts_with("dropped saved apps.") && e.contains("0x0050")),
            "{errors:?}"
        );
    }

    #[test]
    fn an_app_in_front_asks_only_the_devices_it_changes() {
        let f = fixture("active_app", true, false);
        seed_app(&f, APP, dpi(800));
        seed_app(&f, "same.desktop", dpi(1000));
        let mut state = lock(&f.api.state);
        state.set_active_app(Some(APP.to_string()));
        assert!(matches!(
            f.worker.try_recv(),
            Ok(WorkerMsg::Switch { index: 1 })
        ));
        state.set_active_app(Some(APP.to_string()));
        assert!(f.worker.try_recv().is_err(), "nothing changed");
        // Equal settings, an app that has no profile, no app: nothing differs from the default
        // when going between those.
        state.set_active_app(Some("none.desktop".to_string()));
        assert!(matches!(f.worker.try_recv(), Ok(WorkerMsg::Switch { .. })));
        state.set_active_app(None);
        assert!(f.worker.try_recv().is_err());
        state.set_active_app(Some("same.desktop".to_string()));
        assert!(f.worker.try_recv().is_err());
        state.set_active_app(Some(APP.to_string()));
        assert!(matches!(f.worker.try_recv(), Ok(WorkerMsg::Switch { .. })));
        assert_eq!(state.effective(ID).unwrap().dpi, Some(800));
        state.set_active_app(None);
        assert_eq!(state.effective(ID).unwrap().dpi, Some(1000));
    }

    #[test]
    fn the_last_app_is_the_one_in_front_before_now_but_never_hidra_or_none() {
        let f = fixture("last_app", false, false);
        assert_eq!(f.api.last_app(), "");
        let set = |app: Option<&str>| lock(&f.api.state).set_active_app(app.map(String::from));
        set(Some("a.desktop"));
        assert_eq!(f.api.last_app(), "a.desktop");
        set(None);
        assert_eq!(
            f.api.last_app(),
            "a.desktop",
            "no application is not an application"
        );
        set(Some("io.github.giorgiomedico.Hidra.desktop"));
        assert_eq!(f.api.last_app(), "a.desktop", "Hidra itself is not offered");
        set(Some("wm-class:Odd"));
        assert_eq!(f.api.last_app(), "wm-class:Odd");
    }

    #[test]
    fn an_offline_device_is_not_asked_to_switch() {
        let f = fixture("active_offline", false, false);
        seed_app(&f, APP, dpi(800));
        lock(&f.api.state).set_active_app(Some(APP.to_string()));
        assert!(f.worker.try_recv().is_err());
    }

    #[test]
    fn switches_ask_in_bursts_and_wait_for_the_release() {
        let t0 = Instant::now();
        let mut s = Switches::default();
        s.ask(1, t0);
        assert!(!s.take_turn(1, t0, true), "the focus has not settled");
        // Another request moves the time on.
        let later = t0 + SWITCH_SETTLE / 2;
        s.ask(1, later);
        assert!(!s.take_turn(1, t0 + SWITCH_SETTLE, true));
        assert_eq!(s.wake(), Some(later + SWITCH_SETTLE));
        assert_eq!(s.ready(later + SWITCH_SETTLE, |_| false), [1]);
        // A button is held: it waits, and a new request does not make it wait longer.
        let due = later + SWITCH_SETTLE;
        assert!(!s.take_turn(1, due, false));
        s.ask(1, due + Duration::from_secs(1));
        assert_eq!(s.wake(), None, "a waiting switch has no time to wake for");
        let long = due + Duration::from_secs(3600);
        assert!(s.ready(long, |_| false).is_empty(), "held for an hour");
        assert_eq!(s.ready(long, |_| true), [1], "released");
        assert!(s.take_turn(1, long, true));
        assert_eq!(s.wake(), None);
        assert!(s.ready(long, |_| true).is_empty());
        // A switch that found a button held when it was about to start waits as well.
        s.wait(2, long);
        assert_eq!(s.wake(), None);
        assert_eq!(s.ready(long, |_| true), [2]);
    }

    fn thumb(inverted: bool) -> hidra_config::ThumbWheelCfg {
        hidra_config::ThumbWheelCfg {
            inverted,
            interval: 2,
            left: None,
            right: None,
        }
    }

    fn on_mouse(inverted: bool) -> Written {
        Written {
            diverted: Diverted {
                thumb: Some((false, inverted)),
                ..Diverted::default()
            },
            ..Written::default()
        }
    }

    fn app_with_thumb(inverted: Option<bool>) -> Clean {
        let settings = Settings {
            thumbwheel: inverted.map(thumb),
            ..Settings::default()
        };
        Clean {
            system_wheel: false,
            default: Settings::default(),
            effective: settings,
            skipped: Vec::new(),
        }
    }

    #[test]
    fn the_thumb_direction_is_read_once_and_kept_until_it_is_back() {
        let mut base = Baseline::default();
        // Entering an app that inverts it: the direction the wheel has is the one to go back to.
        let entering = thumb_inverted(&on_mouse(false), &app_with_thumb(Some(true)), &mut base);
        assert_eq!((entering, base.thumb_inverted), (Some(true), Some(false)));
        // Leaving: that is the direction asked for, and it stays known until the write went through.
        let leaving = thumb_inverted(&on_mouse(true), &app_with_thumb(None), &mut base);
        assert_eq!(leaving, Some(false));
        let failed = Diverted::default();
        thumb_restored(&mut base, false, false, &failed);
        assert_eq!(base.thumb_inverted, Some(false), "the write failed");
        let done = Diverted {
            thumb: Some((false, false)),
            ..Diverted::default()
        };
        thumb_restored(&mut base, false, false, &done);
        assert_eq!(base.thumb_inverted, None);
    }

    #[test]
    fn an_app_with_the_direction_the_wheel_had_leaves_nothing_behind() {
        let mut base = Baseline::default();
        thumb_inverted(&on_mouse(false), &app_with_thumb(Some(false)), &mut base);
        assert_eq!(base.thumb_inverted, Some(false));
        // Leaving: nothing to write, and the baseline is gone for the next app to read again.
        let back = thumb_inverted(&on_mouse(false), &app_with_thumb(None), &mut base);
        assert_eq!(back, Some(false));
        thumb_restored(&mut base, false, false, &on_mouse(false).diverted);
        assert_eq!(base.thumb_inverted, None);
        thumb_inverted(&on_mouse(false), &app_with_thumb(Some(true)), &mut base);
        assert_eq!(base.thumb_inverted, Some(false));
    }

    #[test]
    fn a_managed_thumb_wheel_has_no_baseline_to_forget() {
        let mut base = Baseline {
            thumb_inverted: Some(true),
            ..Baseline::default()
        };
        thumb_restored(&mut base, true, true, &on_mouse(true).diverted);
        assert_eq!(base.thumb_inverted, Some(true));
    }

    #[test]
    fn a_baseline_goes_when_the_default_starts_to_manage_the_field() {
        let mut base = Baseline {
            dpi: Some(1500),
            smartshift: Some(SmartShiftCfg {
                enabled: true,
                threshold: 10,
            }),
            thumb_inverted: Some(true),
            ..Baseline::default()
        };
        base.unrestored.extend([DPI, SMARTSHIFT, THUMBWHEEL]);
        let default = Settings {
            dpi: Some(1000),
            thumbwheel: Some(thumb(false)),
            ..Settings::default()
        };
        base.forget_managed(&default);
        assert_eq!((base.dpi, base.thumb_inverted), (None, None));
        assert!(
            base.smartshift.is_some(),
            "the default leaves it to the apps"
        );
        assert_eq!(base.unrestored, BTreeSet::from([SMARTSHIFT]));
    }

    #[test]
    fn what_a_profile_wrote_is_no_value_to_go_back_to() {
        let mut base = Baseline::default();
        let written = Settings {
            dpi: Some(800),
            smartshift: Some(SmartShiftCfg {
                enabled: true,
                threshold: 10,
            }),
            ..Settings::default()
        };
        // The default manages the SmartShift: only the DPI is the profile's.
        let default = Settings {
            smartshift: written.smartshift.clone(),
            ..Settings::default()
        };
        base.note_written(&default, &written);
        assert_eq!(base.unrestored, BTreeSet::from([DPI]));
    }

    fn full_profile() -> Settings {
        Settings {
            dpi: Some(800),
            smartshift: Some(SmartShiftCfg {
                enabled: true,
                threshold: 20,
            }),
            wheel: Some(hidra_config::WheelCfg {
                high_res: true,
                inverted: false,
            }),
            thumbwheel: Some(thumb(true)),
            buttons: [(BACK.to_string(), Action::Pan)].into(),
        }
    }

    fn reset(f: &Fixture, fields: &[&str]) -> Result<(), ApiError> {
        let fields: Vec<String> = fields.iter().map(|s| (*s).to_string()).collect();
        f.api.reset_app_settings(ID, APP, &fields)
    }

    #[test]
    fn reset_removes_the_named_field_and_keeps_the_rest() {
        for field in RESETTABLE {
            let f = fixture(&format!("reset_{field}"), false, false);
            seed_app(&f, APP, full_profile());
            assert_eq!(reset(&f, &[field]), Ok(()), "{field}");
            let mut want = full_profile();
            match field {
                DPI => want.dpi = None,
                SMARTSHIFT => want.smartshift = None,
                WHEEL => want.wheel = None,
                THUMBWHEEL => want.thumbwheel = None,
                _ => want.buttons.clear(),
            }
            assert_eq!(apps_on_disk(&f)[APP].settings, want, "{field}");
        }
    }

    #[test]
    fn reset_of_everything_leaves_the_profile_with_no_differences() {
        let f = fixture("reset_all", false, false);
        seed_app(&f, APP, full_profile());
        assert_eq!(reset(&f, &RESETTABLE), Ok(()));
        let apps = apps_on_disk(&f);
        assert_eq!(apps[APP].settings, Settings::default());
        assert_eq!(apps[APP].name, APP, "the profile stays");
    }

    #[test]
    fn reset_refuses_what_it_does_not_know_and_saves_nothing() {
        let f = fixture("reset_errors", true, false);
        seed_app(&f, APP, full_profile());
        let before = fs::read(&f.path).unwrap();
        let invalid = |r: Result<(), ApiError>| assert!(matches!(r, Err(ApiError::Invalid(_))));
        invalid(reset(&f, &[]));
        invalid(reset(&f, &["dpii"]));
        invalid(reset(&f, &["dpi", "nope"]));
        invalid(reset(&f, &["DPI"]));
        no_profile(
            f.api
                .reset_app_settings(ID, "other.desktop", &["dpi".to_string()]),
        );
        let unknown = f.api.reset_app_settings("nope", APP, &["dpi".to_string()]);
        assert!(matches!(unknown, Err(ApiError::UnknownDevice(_))));
        assert_eq!(fs::read(&f.path).unwrap(), before);
        assert!(f.worker.try_recv().is_err());
    }

    #[test]
    fn reset_of_what_is_not_stored_writes_nothing_and_leaves_the_mouse_alone() {
        let f = fixture("reset_nothing", true, false);
        seed_app(&f, APP, dpi(800));
        lock(&f.api.state).active_app = Some(APP.to_string());
        let before = fs::read(&f.path).unwrap();
        assert_eq!(reset(&f, &["wheel", "buttons"]), Ok(()));
        assert_eq!(fs::read(&f.path).unwrap(), before);
        assert!(f.worker.try_recv().is_err());
    }

    #[test]
    fn reset_asks_the_mouse_only_for_the_app_in_front() {
        let f = fixture("reset_apply", true, false);
        seed_app(&f, APP, dpi(800));
        lock(&f.api.state).active_app = Some("other.desktop".to_string());
        assert_eq!(reset(&f, &["dpi"]), Ok(()));
        assert!(f.worker.try_recv().is_err());
        seed_app(&f, APP, dpi(800));
        lock(&f.api.state).active_app = Some(APP.to_string());
        assert_eq!(reset(&f, &["dpi"]), Ok(()));
        assert!(matches!(
            f.worker.recv_timeout(Duration::from_secs(1)),
            Ok(WorkerMsg::Apply { index: 1 })
        ));
    }
}
