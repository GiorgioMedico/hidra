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
use hidpp::features::dpi;
use hidra_config::{APPS_MAX, DeviceConfig, Settings, check_app};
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
    /// What refused its write for good (not a timeout) the last time: a switch does not count
    /// it as a failure again.
    pub refused: BTreeSet<String>,
}

/// What a field of the mouse was before the first profile that the default one does not manage
/// wrote it, to put it back when that profile is left. Kept while the worker lives; nothing is
/// known of a value that was on the mouse when `hidrad` started.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Baseline {
    pub dpi: Option<u16>,
    pub smartshift: Option<hidra_config::SmartShiftCfg>,
    pub wheel: Option<hidra_config::WheelCfg>,
    pub thumb_inverted: Option<bool>,
}

/// The settings of a device for the application in front, each profile with what its device
/// cannot take left out, and what was left out.
pub struct Clean {
    pub default: Settings,
    pub effective: Settings,
    pub skipped: Vec<String>,
}

/// An invalid field of an application profile falls back to the default profile's value:
/// each is cleaned alone, then laid over the other.
pub fn clean(default: &Settings, app: Option<(&str, &Settings)>, caps: &Caps) -> Clean {
    let (default, mut skipped) = sanitize(default, caps);
    let effective = match app {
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
    Clean {
        default,
        effective,
        skipped,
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
        errors: &mut Vec<(String, hidpp::Error)>,
        read: impl FnOnce() -> hidpp::Result<Option<T>>,
        write: impl FnOnce(&T) -> hidpp::Result<()>,
    ) -> Option<T> {
        let mut note = |e| errors.push((self.name.to_string(), e));
        let (value, restoring) = match self.target {
            Some(v) if self.last.as_ref() == Some(v) => return self.last.clone(),
            Some(v) => {
                // Not a value `hidrad` wrote: that one is no baseline.
                if !self.own && baseline.is_none() && self.last.is_none() {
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
                None
            }
            Ok(()) => Some(value),
            Err(e) => {
                note(e);
                None
            }
        }
    }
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
            &mut errors,
            || read_wheel(dev),
            |v| apply_wheel(dev, v),
        ),
        ..Settings::default()
    };
    let inverted = thumb_inverted(last, to, base);
    let (diverted, failed) = divert::write(dev, caps, bindings, inverted, Some(&last.diverted));
    errors.extend(failed);
    thumb_restored(base, to.effective.thumbwheel.is_some(), &diverted);
    settings.thumbwheel = wanted
        .thumbwheel
        .clone()
        .filter(|_| diverted.thumb.is_some());
    let written = Written {
        settings,
        diverted,
        refused: BTreeSet::new(),
    };
    (written, errors)
}

/// The direction the thumb wheel gets: the profile's, or, when no profile manages it, the one
/// it had before one did; `None` keeps the one it has.
fn thumb_inverted(last: &Written, to: &Clean, base: &mut Baseline) -> Option<bool> {
    match &to.effective.thumbwheel {
        Some(cfg) => {
            let untouched = to.default.thumbwheel.is_none() && last.settings.thumbwheel.is_none();
            if untouched && base.thumb_inverted.is_none() {
                base.thumb_inverted = last.diverted.thumb.map(|(_, inverted)| inverted);
            }
            Some(cfg.inverted)
        }
        None => base.thumb_inverted,
    }
}

/// The direction the thumb wheel had is forgotten once it is back on the wheel.
pub fn thumb_restored(base: &mut Baseline, managed: bool, diverted: &Diverted) {
    if !managed && diverted.thumb.map(|(_, inverted)| inverted) == base.thumb_inverted {
        base.thumb_inverted = None;
    }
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
        && put("dpi", dpi::set(dev, v))
    {
        base.dpi = None;
    }
    if let (None, Some(v)) = (&wanted.smartshift, &base.smartshift)
        && put("smartshift", apply_smartshift(dev, v))
    {
        base.smartshift = None;
    }
    if let (None, Some(v)) = (&wanted.wheel, &base.wheel)
        && put("wheel", apply_wheel(dev, v))
    {
        base.wheel = None;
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
        thumb_restored(&mut base, false, &failed);
        assert_eq!(base.thumb_inverted, Some(false), "the write failed");
        let done = Diverted {
            thumb: Some((false, false)),
            ..Diverted::default()
        };
        thumb_restored(&mut base, false, &done);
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
        thumb_restored(&mut base, false, &on_mouse(false).diverted);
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
        thumb_restored(&mut base, true, &on_mouse(true).diverted);
        assert_eq!(base.thumb_inverted, Some(true));
    }
}
