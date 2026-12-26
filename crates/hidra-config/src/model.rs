//! Config and D-Bus view types shared by the daemon and the GUI.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::action::{Action, ThumbWheelCfg};
use crate::receiver::ChannelsView;

/// Only config schema version understood so far.
pub const CONFIG_VERSION: u32 = 1;
/// Gesture distance in raw XY units when `DeviceConfig::gesture_threshold` is `None`.
pub const GESTURE_THRESHOLD_DEFAULT: u16 = 50;
/// Accepted gesture distance in raw XY units.
pub const GESTURE_THRESHOLD_RANGE: std::ops::RangeInclusive<u16> = 10..=500;
/// A discharging device at or below this charge is low: `hidrad` notifies once.
pub const BATTERY_LOW_PERCENT: u8 = 10;
/// At or above this charge, or while charging, the low-battery notice is armed again.
pub const BATTERY_REARM_PERCENT: u8 = 20;
/// Most application profiles one device can have.
pub const APPS_MAX: usize = 64;
/// Longest application id or name, in characters.
pub const APP_TEXT_MAX: usize = 255;
const SMARTSHIFT_MIN: u8 = 1;
const SMARTSHIFT_MAX: u8 = 254;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Config {
    pub version: u32,
    #[serde(default)]
    pub devices: BTreeMap<String, DeviceConfig>,
    /// Top-level keys this version does not know, kept so a save does not drop them.
    #[serde(flatten)]
    pub extra: toml::Table,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            devices: BTreeMap::new(),
            extra: toml::Table::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DeviceConfig {
    pub name: String,
    pub default: Settings,
    /// `None` means `GESTURE_THRESHOLD_DEFAULT`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gesture_threshold: Option<u16>,
    /// What differs from `default` in an application, keyed by its id (the `.desktop` file id
    /// or `wm-class:<WM_CLASS>`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub apps: BTreeMap<String, AppProfile>,
    /// The user removed the device in Hidra (an unpair): it is hidden until it is in a list or
    /// online again. Not part of an export, and not changed by an import.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

/// The settings of one application: only what differs from the device's `default`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AppProfile {
    /// What the user sees.
    pub name: String,
    #[serde(default)]
    pub settings: Settings,
}

/// Why `id` or `name` cannot be an application's.
pub fn check_app(id: &str, name: &str) -> Result<(), String> {
    for (what, text) in [("app id", id), ("app name", name)] {
        if !(1..=APP_TEXT_MAX).contains(&text.chars().count()) {
            return Err(format!("{what} must have 1 to {APP_TEXT_MAX} characters"));
        }
        if text.chars().any(char::is_control) {
            return Err(format!("{what} must have no control characters"));
        }
    }
    Ok(())
}

/// The settings in force when `app` is in front: the profile laid over the default one.
fn effective_of(
    default: &Settings,
    apps: &BTreeMap<String, AppProfile>,
    app: Option<&str>,
) -> Settings {
    match app.and_then(|a| apps.get(a)) {
        Some(profile) => default.merged(&profile.settings),
        None => default.clone(),
    }
}

impl DeviceConfig {
    /// `app` is the id of the application in front, `None` for no application. One without a
    /// profile gets the default settings.
    pub fn effective(&self, app: Option<&str>) -> Settings {
        effective_of(&self.default, &self.apps, app)
    }

    /// The default settings and those of every application profile.
    pub fn all_settings(&self) -> impl Iterator<Item = &Settings> {
        std::iter::once(&self.default).chain(self.apps.values().map(|p| &p.settings))
    }
}

/// `None` means "not managed": it is never written to the device.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpi: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smartshift: Option<SmartShiftCfg>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wheel: Option<WheelCfg>,
    /// Keyed by CID, e.g. `"0x00C3"`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub buttons: BTreeMap<String, Action>,
    /// Diverted only when `left` or `right` is bound; otherwise native scrolling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbwheel: Option<ThumbWheelCfg>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SmartShiftCfg {
    pub enabled: bool,
    pub threshold: u8,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WheelCfg {
    pub high_res: bool,
    pub inverted: bool,
}

/// Mirrors `hidpp::features::dpi::DpiRange` without depending on `hidpp`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum DpiRangeView {
    Steps { min: u16, max: u16, step: u16 },
    List(Vec<u16>),
}

impl DpiRangeView {
    fn contains(&self, dpi: u16) -> bool {
        match self {
            Self::Steps { min, max, step } => {
                (*min..=*max).contains(&dpi) && (dpi - min).checked_rem(*step) == Some(0)
            }
            Self::List(list) => list.contains(&dpi),
        }
    }
}

/// `"0x00C3"` or `"0X00c3"` to the CID.
pub fn parse_cid(key: &str) -> Option<u16> {
    let hex = key.strip_prefix("0x").or_else(|| key.strip_prefix("0X"))?;
    // from_str_radix would also take a leading `+`.
    if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u16::from_str_radix(hex, 16).ok()
}

fn gesture_threshold_default() -> u16 {
    GESTURE_THRESHOLD_DEFAULT
}

/// D-Bus view of one device.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DeviceView {
    pub id: String,
    pub name: String,
    pub online: bool,
    pub battery: Option<BatteryView>,
    /// The default settings.
    pub settings: Settings,
    /// As in `DeviceConfig::apps`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub apps: BTreeMap<String, AppProfile>,
    /// What the device can do; `None` until it was first seen since `hidrad` started.
    #[serde(default)]
    pub caps: Option<CapsView>,
    /// Effective gesture distance in raw XY units (`GESTURE_THRESHOLD_DEFAULT` if unset).
    /// Defaults when absent so a client still parses an older daemon's view.
    #[serde(default = "gesture_threshold_default")]
    pub gesture_threshold: u16,
    /// Config fields that were skipped as invalid.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
    /// `Some(true)`: a receiver lists the device. `Some(false)`: the user removed it in Hidra
    /// and no list has it. `None`: neither, which says nothing (no receiver, its list not read,
    /// another receiver, or paired outside Hidra).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired: Option<bool>,
}

/// What a device can do, for the app's pages. Plain types: no `hidpp` here.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CapsView {
    /// `None` when the device's DPI range could not be read.
    pub dpi: Option<DpiView>,
    pub controls: Vec<ControlView>,
    pub thumb_wheel: bool,
    /// Host slots; `None` when unknown.
    pub hosts: Option<u8>,
    /// The system drives the wheel's resolution, as by Bluetooth: it stays on whatever is saved.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wheel_by_system: bool,
    /// The Easy-Switch channels; `None` when the device has none or they could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<ChannelsView>,
}

/// `{"min","max","step"}` or `{"list":[..]}` in JSON.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(untagged)]
pub enum DpiView {
    Steps { min: u16, max: u16, step: u16 },
    List { list: Vec<u16> },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ControlView {
    pub cid: u16,
    pub divertable: bool,
    pub raw_xy: bool,
    #[serde(rename = "virtual")]
    pub virtual_: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct BatteryView {
    pub percent: u8,
    pub level: String,
    pub charging: String,
}

impl BatteryView {
    /// `charging` is the `Debug` text of the HID++ status.
    pub fn is_charging(&self) -> bool {
        matches!(
            self.charging.as_str(),
            "Charging" | "AlmostFull" | "Full" | "SlowCharging"
        )
    }
}

impl DeviceView {
    /// As `DeviceConfig::effective`.
    pub fn effective(&self, app: Option<&str>) -> Settings {
        effective_of(&self.settings, &self.apps, app)
    }
}

/// `0x00C3` and `0x00c3` name one control; a key that is no control id only equals itself.
pub(crate) fn same_control(a: &str, b: &str) -> bool {
    match (parse_cid(a), parse_cid(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

impl Settings {
    /// Overlay `over` on `self`: each `Some` field of `over` wins, `buttons` merge per control
    /// (the override's entry replaces the base's whole, however the key is spelled). Used by
    /// D-Bus `SetSettings` and per-app overrides.
    pub fn merged(&self, over: &Settings) -> Settings {
        let mut buttons = self.buttons.clone();
        buttons.retain(|k, _| !over.buttons.keys().any(|o| same_control(o, k)));
        buttons.extend(over.buttons.iter().map(|(k, v)| (k.clone(), v.clone())));
        Settings {
            dpi: over.dpi.or(self.dpi),
            smartshift: over.smartshift.clone().or_else(|| self.smartshift.clone()),
            wheel: over.wheel.clone().or_else(|| self.wheel.clone()),
            buttons,
            thumbwheel: over.thumbwheel.clone().or_else(|| self.thumbwheel.clone()),
        }
    }

    /// What `self`, laid over `default` with `merged`, changes: a field equal to `default`'s is
    /// dropped, and so is a button that equals the default's (a control `default` does not bind
    /// counts as `Action::Default`). A `None` field and a missing button inherit.
    pub fn only_differences(&self, default: &Settings) -> Settings {
        fn differs<T: Clone + PartialEq>(mine: &Option<T>, theirs: &Option<T>) -> Option<T> {
            mine.clone().filter(|m| theirs.as_ref() != Some(m))
        }
        let bound = |key: &str| {
            let same = default.buttons.iter().find(|(k, _)| same_control(k, key));
            same.map(|(_, action)| action)
        };
        let buttons = self
            .buttons
            .iter()
            .filter(|(key, action)| match bound(key) {
                Some(theirs) => *action != theirs,
                None => **action != Action::Default,
            });
        Settings {
            dpi: differs(&self.dpi, &default.dpi),
            smartshift: differs(&self.smartshift, &default.smartshift),
            wheel: differs(&self.wheel, &default.wheel),
            buttons: buttons.map(|(k, a)| (k.clone(), a.clone())).collect(),
            thumbwheel: differs(&self.thumbwheel, &default.thumbwheel),
        }
    }

    /// DPI is checked only when the device's `supported` range is known.
    pub fn validate(&self, supported: Option<&DpiRangeView>) -> Result<(), String> {
        if let (Some(dpi), Some(range)) = (self.dpi, supported)
            && !range.contains(dpi)
        {
            return Err(format!("dpi {dpi} is not supported by the device"));
        }
        if let Some(ss) = &self.smartshift
            && !(SMARTSHIFT_MIN..=SMARTSHIFT_MAX).contains(&ss.threshold)
        {
            return Err(format!(
                "smartshift threshold {} is outside {SMARTSHIFT_MIN}..={SMARTSHIFT_MAX}",
                ss.threshold
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{Direction, Gestures};

    const STEPS: DpiRangeView = DpiRangeView::Steps {
        min: 200,
        max: 8000,
        step: 50,
    };

    #[test]
    fn device_view_from_older_daemon_parses() {
        // No `caps` and no `gesture_threshold`, as sent before they existed.
        let view: DeviceView =
            toml::from_str("id = \"X\"\nname = \"Mouse\"\nonline = true\n[settings]\ndpi = 1000\n")
                .unwrap();
        assert_eq!(view.caps, None);
        assert_eq!(view.gesture_threshold, GESTURE_THRESHOLD_DEFAULT);
    }

    #[test]
    fn charging_states() {
        let b = |s: &str| BatteryView {
            percent: 5,
            level: "Low".into(),
            charging: s.into(),
        };
        for yes in ["Charging", "AlmostFull", "Full", "SlowCharging"] {
            assert!(b(yes).is_charging(), "{yes}");
        }
        for no in ["Discharging", "Error", "", "charging"] {
            assert!(!b(no).is_charging(), "{no}");
        }
    }

    fn with_dpi(dpi: u16) -> Settings {
        Settings {
            dpi: Some(dpi),
            ..Settings::default()
        }
    }

    fn with_threshold(threshold: u8) -> Settings {
        Settings {
            smartshift: Some(SmartShiftCfg {
                enabled: true,
                threshold,
            }),
            ..Settings::default()
        }
    }

    #[test]
    fn validate_rejects() {
        assert!(with_dpi(1525).validate(Some(&STEPS)).is_err());
        assert!(with_dpi(100).validate(Some(&STEPS)).is_err());
        assert!(with_dpi(8050).validate(Some(&STEPS)).is_err());
        assert!(with_threshold(0).validate(None).is_err());
        assert!(with_threshold(255).validate(None).is_err());
        let list = DpiRangeView::List(vec![400, 800]);
        assert!(with_dpi(500).validate(Some(&list)).is_err());
    }

    #[test]
    fn validate_accepts() {
        assert!(with_dpi(1500).validate(Some(&STEPS)).is_ok());
        assert!(with_dpi(200).validate(Some(&STEPS)).is_ok());
        assert!(with_dpi(8000).validate(Some(&STEPS)).is_ok());
        assert!(with_dpi(1525).validate(None).is_ok());
        assert!(with_threshold(1).validate(None).is_ok());
        assert!(with_threshold(254).validate(None).is_ok());
        let list = DpiRangeView::List(vec![400, 800]);
        assert!(with_dpi(800).validate(Some(&list)).is_ok());
    }

    #[test]
    fn parse_cid_forms() {
        assert_eq!(parse_cid("0x00C3"), Some(0xC3));
        assert_eq!(parse_cid("0Xc3"), Some(0xC3));
        assert_eq!(parse_cid("00C3"), None);
        assert_eq!(parse_cid(""), None);
    }

    #[test]
    fn default_config_is_version_1_and_empty() {
        let c = Config::default();
        assert_eq!(c.version, 1);
        assert!(c.devices.is_empty());
    }

    const EXAMPLE_CONFIG: &str = include_str!("../../../tests/fixtures/example-config.toml");

    fn keys(names: &[&str]) -> Action {
        Action::Keys {
            keys: names.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    #[test]
    fn example_config_roundtrips() {
        let cfg: Config = toml::from_str(EXAMPLE_CONFIG).unwrap();
        let again: Config = toml::from_str(&toml::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(cfg, again);
        let s = &cfg.devices["12345678"].default;
        assert_eq!(s.dpi, Some(1000));
        let Action::Gestures(g) = &s.buttons["0x00C3"] else {
            panic!("0x00C3 is not Gestures");
        };
        assert_eq!(
            g.up.as_deref(),
            Some(&keys(&["KEY_LEFTCTRL", "KEY_LEFTSHIFT", "KEY_T"]))
        );
        assert_eq!(g.preset, None);
        assert_eq!(g.resolve(Direction::None), Some(keys(&["KEY_LEFTMETA"])));
        assert_eq!(s.buttons.len(), 4);
        assert_eq!(s.thumbwheel.as_ref().map(|t| t.interval), Some(2));
    }

    #[test]
    fn config_without_bindings_loads() {
        let text = r#"
version = 1
[devices.12345678]
name = "MX Master 3S"
[devices.12345678.default]
dpi = 1500
smartshift = { enabled = true, threshold = 10 }
wheel = { high_res = false, inverted = false }
"#;
        let cfg: Config = toml::from_str(text).unwrap();
        let out = toml::to_string(&cfg).unwrap();
        assert!(
            !out.contains("buttons") && !out.contains("thumbwheel"),
            "{out}"
        );
    }

    fn gestures_and_keys_base() -> Settings {
        Settings {
            dpi: Some(1000),
            smartshift: Some(SmartShiftCfg {
                enabled: true,
                threshold: 10,
            }),
            buttons: BTreeMap::from([
                ("0x00C3".to_string(), Action::Gestures(Gestures::default())),
                ("0x0053".to_string(), keys(&["KEY_A"])),
            ]),
            ..Settings::default()
        }
    }

    #[test]
    fn merged_keeps_unmentioned_fields() {
        let over = Settings {
            dpi: Some(1600),
            buttons: BTreeMap::from([("0x0053".to_string(), Action::Default)]),
            ..Settings::default()
        };
        let base = gestures_and_keys_base();
        let m = base.merged(&over);
        assert_eq!(m.dpi, Some(1600));
        assert_eq!(m.smartshift, base.smartshift);
        assert_eq!(m.buttons["0x00C3"], base.buttons["0x00C3"]);
        assert_eq!(m.buttons["0x0053"], Action::Default);
    }
    const APP_CONFIG: &str = include_str!("../../../tests/fixtures/app-profiles.toml");
    const TERMINAL: &str = "org.gnome.Terminal.desktop";
    const MX: &str = "12345678";

    fn app_config() -> Config {
        toml::from_str(APP_CONFIG).unwrap()
    }

    #[test]
    fn config_with_apps_round_trips() {
        let cfg = app_config();
        let again: Config = toml::from_str(&toml::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(cfg, again);
        let apps = &cfg.devices[MX].apps;
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[TERMINAL].name, "Terminal");
        assert_eq!(apps[TERMINAL].settings.dpi, Some(800));
        assert_eq!(
            apps["wm-class:blender"].settings.buttons["0x0053"],
            Action::Pan
        );
    }

    #[test]
    fn config_without_apps_is_written_as_before() {
        let cfg: Config = toml::from_str(EXAMPLE_CONFIG).unwrap();
        let written = toml::to_string(&cfg).unwrap();
        assert_eq!(
            written,
            include_str!("../../../tests/fixtures/example-config.written.toml")
        );
        assert!(!written.contains("apps"));
    }

    #[test]
    fn effective_lays_the_profile_over_the_default() {
        let device = &app_config().devices[MX];
        let terminal = device.effective(Some(TERMINAL));
        assert_eq!(terminal.dpi, Some(800));
        assert_eq!(terminal.smartshift, device.default.smartshift);
        assert_eq!(terminal.buttons["0x0053"], device.default.buttons["0x0053"]);
        // `Default` in the profile stays: factory behaviour for a control the default binds.
        assert_eq!(terminal.buttons["0x00C4"], Action::Default);
        assert!(terminal.buttons.contains_key("0x0052"));
        let blender = device.effective(Some("wm-class:blender"));
        assert_eq!(blender.buttons["0x0053"], Action::Pan);
        assert_eq!(blender.dpi, Some(1000));
        assert!(blender.wheel.is_some());
        for none in [None, Some("unknown.desktop"), Some("")] {
            assert_eq!(device.effective(none), device.default, "{none:?}");
        }
    }

    #[test]
    fn a_device_view_has_the_same_effective_rule() {
        let device = app_config().devices[MX].clone();
        let view = DeviceView {
            id: MX.into(),
            name: device.name.clone(),
            online: false,
            battery: None,
            settings: device.default.clone(),
            apps: device.apps.clone(),
            caps: None,
            gesture_threshold: GESTURE_THRESHOLD_DEFAULT,
            errors: Vec::new(),
            paired: None,
        };
        for app in [None, Some(TERMINAL), Some("wm-class:blender"), Some("x")] {
            assert_eq!(view.effective(app), device.effective(app), "{app:?}");
        }
        // Without `apps` in the JSON, as an older daemon sends it.
        let old: DeviceView =
            toml::from_str("id = \"X\"\nname = \"M\"\nonline = true\n[settings]\n").unwrap();
        assert!(old.apps.is_empty());
        let out = toml::to_string(&old).unwrap();
        assert!(!out.contains("apps"), "{out}");
    }

    #[test]
    fn a_control_spelled_two_ways_is_one_control() {
        let base = Settings {
            buttons: BTreeMap::from([("0x00C3".to_string(), keys(&["KEY_A"]))]),
            ..Settings::default()
        };
        let over = Settings {
            buttons: BTreeMap::from([("0x00c3".to_string(), keys(&["KEY_B"]))]),
            ..Settings::default()
        };
        let m = base.merged(&over);
        assert_eq!(m.buttons.len(), 1, "{:?}", m.buttons);
        assert_eq!(m.buttons["0x00c3"], keys(&["KEY_B"]));
        assert!(over.only_differences(&base).buttons.contains_key("0x00c3"));
        assert!(base.only_differences(&over).buttons.contains_key("0x00C3"));
        let same = Settings {
            buttons: BTreeMap::from([("0x00c3".to_string(), keys(&["KEY_A"]))]),
            ..Settings::default()
        };
        assert!(same.only_differences(&base).buttons.is_empty());
    }

    fn wheel(inverted: bool) -> WheelCfg {
        WheelCfg {
            high_res: true,
            inverted,
        }
    }

    fn ss(threshold: u8) -> SmartShiftCfg {
        SmartShiftCfg {
            enabled: true,
            threshold,
        }
    }

    fn thumb(inverted: bool) -> ThumbWheelCfg {
        ThumbWheelCfg {
            inverted,
            interval: 2,
            left: None,
            right: None,
        }
    }

    #[test]
    fn only_differences_drops_each_equal_field() {
        let default = Settings {
            dpi: Some(1000),
            smartshift: Some(ss(10)),
            wheel: Some(wheel(false)),
            thumbwheel: Some(thumb(false)),
            ..Settings::default()
        };
        assert_eq!(default.only_differences(&default), Settings::default());
        let other = Settings {
            dpi: Some(800),
            smartshift: Some(ss(20)),
            wheel: Some(wheel(true)),
            thumbwheel: Some(thumb(true)),
            ..Settings::default()
        };
        assert_eq!(other.only_differences(&default), other);
        // Each field on its own.
        for field in 0..4 {
            let mut one = default.clone();
            match field {
                0 => one.dpi = other.dpi,
                1 => one.smartshift = other.smartshift.clone(),
                2 => one.wheel = other.wheel.clone(),
                _ => one.thumbwheel = other.thumbwheel.clone(),
            }
            let only = one.only_differences(&default);
            let mut want = Settings::default();
            match field {
                0 => want.dpi = other.dpi,
                1 => want.smartshift = other.smartshift.clone(),
                2 => want.wheel = other.wheel.clone(),
                _ => want.thumbwheel = other.thumbwheel.clone(),
            }
            assert_eq!(only, want, "field {field}");
        }
        // Not managed in the profile inherits; managed only there is kept.
        assert_eq!(
            Settings::default().only_differences(&default),
            Settings::default()
        );
        let bare = Settings::default();
        assert_eq!(other.only_differences(&bare), other);
    }

    #[test]
    fn only_differences_of_buttons() {
        let default = Settings {
            buttons: BTreeMap::from([
                ("0x0053".to_string(), keys(&["KEY_A"])),
                ("0x0056".to_string(), keys(&["KEY_B"])),
                ("0x00C4".to_string(), keys(&["KEY_C"])),
            ]),
            ..Settings::default()
        };
        let mine = Settings {
            buttons: BTreeMap::from([
                // Equal to the default's: dropped.
                ("0x0053".to_string(), keys(&["KEY_A"])),
                // Another action: kept.
                ("0x0056".to_string(), Action::Pan),
                // `Default` against a bound control: kept, it is factory behaviour in the app.
                ("0x00C4".to_string(), Action::Default),
                // `Default` where the default binds nothing: the same, dropped.
                ("0x00C3".to_string(), Action::Default),
                // Bound only here: kept.
                ("0x0052".to_string(), Action::Zoom),
            ]),
            ..Settings::default()
        };
        let keys_left: Vec<_> = mine
            .only_differences(&default)
            .buttons
            .into_iter()
            .collect();
        assert_eq!(
            keys_left,
            [
                ("0x0052".to_string(), Action::Zoom),
                ("0x0056".to_string(), Action::Pan),
                ("0x00C4".to_string(), Action::Default),
            ]
        );
        // A control the profile leaves out inherits whatever the default binds.
        assert!(
            Settings::default()
                .only_differences(&default)
                .buttons
                .is_empty()
        );
        // A control the default does not bind, against a profile that leaves it out.
        assert!(default.only_differences(&Settings::default()).buttons.len() == 3);
    }

    #[test]
    fn effective_then_only_differences_keeps_the_profile() {
        let device = &app_config().devices[MX];
        let profile = &device.apps[TERMINAL].settings;
        let effective = device.effective(Some(TERMINAL));
        assert_eq!(&effective.only_differences(&device.default), profile);
    }

    #[test]
    fn app_limits() {
        assert!(check_app("a.desktop", "A").is_ok());
        let long = "x".repeat(APP_TEXT_MAX);
        assert!(check_app(&long, &long).is_ok());
        let too_long = "x".repeat(APP_TEXT_MAX + 1);
        for (id, name) in [
            ("", "A"),
            ("a", ""),
            (too_long.as_str(), "A"),
            ("a", too_long.as_str()),
            ("a\nb", "A"),
            ("a", "A\u{7}"),
            ("\u{0}", "A"),
        ] {
            assert!(check_app(id, name).is_err(), "{id:?} {name:?}");
        }
        // Characters, not bytes.
        let wide = "\u{e9}".repeat(APP_TEXT_MAX);
        assert!(check_app(&wide, "A").is_ok());
    }
}
