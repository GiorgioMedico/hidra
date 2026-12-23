//! Config and D-Bus view types shared by the daemon and the GUI.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::action::{Action, ThumbWheelCfg};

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
    pub settings: Settings,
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

impl Settings {
    /// Overlay `over` on `self`: each `Some` field of `over` wins, `buttons` merge per key
    /// (the override's entry replaces the base's whole). Used by D-Bus `SetSettings` and
    /// per-app overrides.
    pub fn merged(&self, over: &Settings) -> Settings {
        let mut buttons = self.buttons.clone();
        buttons.extend(over.buttons.iter().map(|(k, v)| (k.clone(), v.clone())));
        Settings {
            dpi: over.dpi.or(self.dpi),
            smartshift: over.smartshift.clone().or_else(|| self.smartshift.clone()),
            wheel: over.wheel.clone().or_else(|| self.wheel.clone()),
            buttons,
            thumbwheel: over.thumbwheel.clone().or_else(|| self.thumbwheel.clone()),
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
}
