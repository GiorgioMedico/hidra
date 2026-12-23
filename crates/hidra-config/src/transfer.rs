//! Settings export and import: the file's text, and how a file's devices merge into the config.

use std::collections::BTreeSet;

use crate::action::Action;
use crate::model::{
    CONFIG_VERSION, Config, DeviceConfig, GESTURE_THRESHOLD_RANGE, Settings, parse_cid,
};

/// Import text over this size is refused.
pub const IMPORT_MAX_BYTES: usize = 1_048_576;

#[derive(Debug, PartialEq)]
pub enum ImportError {
    /// Not a Hidra settings file; the text says what is wrong, for the log.
    NotSettings(String),
    /// Written by a newer Hidra: this one cannot tell what it means.
    NewerVersion,
}

/// Parses and checks a settings file. A newer version is told apart before the strict parse,
/// because it may have fields this version rejects.
pub fn parse_import(text: &str) -> Result<Config, ImportError> {
    let not_settings = |why: String| ImportError::NotSettings(why);
    if text.len() > IMPORT_MAX_BYTES {
        return Err(not_settings(format!("over {IMPORT_MAX_BYTES} bytes")));
    }
    let table: toml::Table = toml::from_str(text).map_err(|e| not_settings(e.to_string()))?;
    if let Some(toml::Value::Integer(v)) = table.get("version")
        && *v > i64::from(CONFIG_VERSION)
    {
        return Err(ImportError::NewerVersion);
    }
    let mut cfg: Config = toml::from_str(text).map_err(|e| not_settings(e.to_string()))?;
    if cfg.version != CONFIG_VERSION {
        return Err(not_settings(format!("unsupported version {}", cfg.version)));
    }
    if cfg.devices.is_empty() {
        return Err(not_settings("no devices".to_string()));
    }
    // What `load` accepts must import, or an export could not be undone: an out-of-range
    // distance counts as absent, and the daemon drops what a device cannot take.
    for device in cfg.devices.values_mut() {
        device.gesture_threshold = device
            .gesture_threshold
            .filter(|t| GESTURE_THRESHOLD_RANGE.contains(t));
    }
    Ok(cfg)
}

/// The config as the text of a settings file.
pub fn export_text(cfg: &Config) -> Result<String, toml::ser::Error> {
    toml::to_string(cfg)
}

impl Config {
    /// `self` with the file's devices applied, and the local ids that changed or were added.
    /// Devices the file does not mention stay as they are. Replace makes a device's `default`
    /// and `gesture_threshold` the file's; merge overlays the file on them. The local `name`
    /// is kept, and a button that is `default` in the file ends up not saved.
    pub fn imported(&self, file: &Config, replace: bool) -> (Config, Vec<String>) {
        let mut out = self.clone();
        let mut changed = Vec::new();
        for (file_id, theirs) in &file.devices {
            let id = self.local_id(file, file_id, theirs);
            let mut device = match self.devices.get(&id) {
                None => theirs.clone(),
                Some(mine) if replace => DeviceConfig {
                    name: mine.name.clone(),
                    default: theirs.default.clone(),
                    gesture_threshold: theirs.gesture_threshold,
                },
                Some(mine) => DeviceConfig {
                    name: mine.name.clone(),
                    default: without_controls_of(&mine.default, &theirs.default)
                        .merged(&theirs.default),
                    gesture_threshold: theirs.gesture_threshold.or(mine.gesture_threshold),
                },
            };
            device.default.buttons.retain(|key, _| {
                !theirs
                    .default
                    .buttons
                    .iter()
                    .any(|(k, a)| *a == Action::Default && same_control(k, key))
            });
            if self.devices.get(&id) != Some(&device) {
                changed.push(id.clone());
            }
            out.devices.insert(id, device);
        }
        (out, changed)
    }

    /// The local id a file device is applied under. Another mouse of the same model: an id
    /// unknown here, whose name is that of exactly one local device the file does not mention,
    /// and the only such file device with that name.
    fn local_id(&self, file: &Config, file_id: &str, theirs: &DeviceConfig) -> String {
        if self.devices.contains_key(file_id) {
            return file_id.to_string();
        }
        let named = |name: &str| theirs.name == name;
        let local: Vec<_> = self
            .devices
            .iter()
            .filter(|(id, d)| !file.devices.contains_key(*id) && named(&d.name))
            .collect();
        let same_name_in_file = file
            .devices
            .iter()
            .filter(|(id, d)| !self.devices.contains_key(*id) && named(&d.name))
            .count();
        match local.as_slice() {
            [(id, _)] if same_name_in_file == 1 => (*id).clone(),
            _ => file_id.to_string(),
        }
    }

    /// Whether a sequence anywhere presses keys by itself: with a terminal in focus that can
    /// type a command.
    pub fn has_key_sequences(&self) -> bool {
        self.devices.values().any(|d| {
            let tw = d.default.thumbwheel.iter();
            let actions = d
                .default
                .buttons
                .values()
                .chain(tw.flat_map(|t| [&t.left, &t.right]).flatten());
            actions.into_iter().any(types_keys)
        })
    }

    /// Every shell command the config would run, anywhere in its actions, in order, once each.
    pub fn commands(&self) -> Vec<&str> {
        let mut found = Vec::new();
        for device in self.devices.values() {
            settings_commands(&device.default, &mut found);
        }
        let mut seen = BTreeSet::new();
        found.retain(|c| seen.insert(*c));
        found
    }
}

/// `0x00C3` and `0x00c3` name one control; a key that is no control id only equals itself.
fn same_control(a: &str, b: &str) -> bool {
    match (parse_cid(a), parse_cid(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

/// `mine` without the buttons whose control the file binds, however it spells the key:
/// two spellings of one control in a config are all dropped as duplicates.
fn without_controls_of(mine: &Settings, file: &Settings) -> Settings {
    let mut out = mine.clone();
    out.buttons
        .retain(|key, _| !file.buttons.keys().any(|k| same_control(k, key)));
    out
}

fn settings_commands<'a>(s: &'a Settings, out: &mut Vec<&'a str>) {
    for action in s.buttons.values() {
        action_commands(action, out);
    }
    if let Some(tw) = &s.thumbwheel {
        for action in [&tw.left, &tw.right].into_iter().flatten() {
            action_commands(action, out);
        }
    }
}

/// A sequence with a `keys` step, in `action` or anything nested in it.
fn types_keys(action: &Action) -> bool {
    match action {
        Action::Sequence { steps } => steps
            .iter()
            .any(|s| matches!(s.action, Action::Keys { .. }) || types_keys(&s.action)),
        Action::Gestures(g) => [&g.none, &g.up, &g.down, &g.left, &g.right]
            .into_iter()
            .flatten()
            .any(|a| types_keys(a)),
        _ => false,
    }
}

fn action_commands<'a>(action: &'a Action, out: &mut Vec<&'a str>) {
    match action {
        Action::Command { command } => out.push(command),
        Action::Sequence { steps } => steps.iter().for_each(|s| action_commands(&s.action, out)),
        Action::Gestures(g) => [&g.none, &g.up, &g.down, &g.left, &g.right]
            .into_iter()
            .flatten()
            .for_each(|a| action_commands(a, out)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{Gestures, Step, ThumbWheelCfg};
    fn cfg(text: &str) -> Config {
        toml::from_str(text).unwrap()
    }

    fn device(name: &str, settings: Settings) -> DeviceConfig {
        DeviceConfig {
            name: name.into(),
            default: settings,
            gesture_threshold: None,
        }
    }

    fn config(devices: &[(&str, DeviceConfig)]) -> Config {
        Config {
            devices: devices
                .iter()
                .map(|(id, d)| ((*id).to_string(), d.clone()))
                .collect(),
            ..Config::default()
        }
    }

    fn dpi(dpi: u16) -> Settings {
        Settings {
            dpi: Some(dpi),
            ..Settings::default()
        }
    }

    fn keys(k: &str) -> Action {
        Action::Keys {
            keys: vec![k.into()],
        }
    }

    fn command(c: &str) -> Action {
        Action::Command { command: c.into() }
    }

    fn buttons(list: &[(&str, Action)]) -> Settings {
        Settings {
            buttons: list
                .iter()
                .map(|(k, a)| ((*k).to_string(), a.clone()))
                .collect(),
            ..Settings::default()
        }
    }

    const MX: &str = "MX Master 3S";

    #[test]
    fn replace_takes_the_files_default_and_threshold() {
        let mut mine = device(MX, dpi(1000));
        mine.default.wheel = Some(crate::model::WheelCfg {
            high_res: true,
            inverted: false,
        });
        mine.gesture_threshold = Some(80);
        let local = config(&[("A", mine)]);
        let file = config(&[("A", device("Other name", dpi(1600)))]);
        let (out, changed) = local.imported(&file, true);
        assert_eq!(changed, ["A"]);
        let got = &out.devices["A"];
        assert_eq!(got.name, MX);
        assert_eq!(got.default, dpi(1600));
        assert_eq!(got.gesture_threshold, None);
    }

    #[test]
    fn merge_keeps_what_the_file_leaves_unmanaged() {
        let mut mine = device(MX, dpi(1000));
        mine.default.buttons.insert("0x0053".into(), keys("KEY_A"));
        mine.gesture_threshold = Some(80);
        let local = config(&[("A", mine)]);
        let theirs = buttons(&[("0x0056", keys("KEY_B"))]);
        let file = config(&[("A", device(MX, theirs))]);
        let (out, changed) = local.imported(&file, false);
        assert_eq!(changed, ["A"]);
        let got = &out.devices["A"];
        assert_eq!(got.default.dpi, Some(1000));
        assert_eq!(got.default.buttons.len(), 2);
        assert_eq!(got.gesture_threshold, Some(80));
        let mut file = file;
        file.devices.get_mut("A").unwrap().gesture_threshold = Some(120);
        assert_eq!(
            local.imported(&file, false).0.devices["A"].gesture_threshold,
            Some(120)
        );
    }

    #[test]
    fn devices_the_file_does_not_mention_stay() {
        let local = config(&[
            ("A", device(MX, dpi(1000))),
            ("B", device("Other", dpi(800))),
        ]);
        let file = config(&[("A", device(MX, dpi(1600)))]);
        for replace in [true, false] {
            let (out, changed) = local.imported(&file, replace);
            assert_eq!(changed, ["A"]);
            assert_eq!(out.devices["B"], local.devices["B"]);
        }
    }

    #[test]
    fn nothing_to_change_lists_nothing() {
        let local = config(&[("A", device(MX, dpi(1000)))]);
        for replace in [true, false] {
            assert_eq!(
                local.imported(&local.clone(), replace),
                (local.clone(), vec![])
            );
        }
    }

    #[test]
    fn default_button_in_the_file_is_not_saved() {
        let mut mine = device(MX, Settings::default());
        mine.default.buttons.insert("0x0053".into(), keys("KEY_A"));
        mine.default.buttons.insert("0x0056".into(), keys("KEY_B"));
        let local = config(&[("A", mine)]);
        let theirs = buttons(&[("0x0053", Action::Default), ("0x0056", keys("KEY_C"))]);
        let file = config(&[
            ("A", device(MX, theirs.clone())),
            ("N", device("New", theirs)),
        ]);
        for replace in [true, false] {
            let (out, _) = local.imported(&file, replace);
            for id in ["A", "N"] {
                let keys: Vec<_> = out.devices[id].default.buttons.keys().collect();
                assert_eq!(keys, ["0x0056"], "{id} replace={replace}");
            }
        }
    }

    #[test]
    fn unknown_device_of_a_known_model_takes_the_local_id() {
        let local = config(&[("A", device(MX, dpi(1000)))]);
        let file = config(&[("Z", device(MX, dpi(1600)))]);
        let (out, changed) = local.imported(&file, true);
        assert_eq!(changed, ["A"]);
        assert_eq!(out.devices.len(), 1);
        assert_eq!(out.devices["A"].default.dpi, Some(1600));
    }

    #[test]
    fn same_model_is_ambiguous_with_two_local_or_two_file_devices() {
        let two_local = config(&[("A", device(MX, dpi(1))), ("B", device(MX, dpi(2)))]);
        let file = config(&[("Z", device(MX, dpi(1600)))]);
        let (out, changed) = two_local.imported(&file, true);
        assert_eq!(changed, ["Z"]);
        assert_eq!(out.devices.len(), 3);
        assert_eq!(out.devices["A"].default.dpi, Some(1));

        let local = config(&[("A", device(MX, dpi(1)))]);
        let two_file = config(&[("Y", device(MX, dpi(5))), ("Z", device(MX, dpi(6)))]);
        let (out, changed) = local.imported(&two_file, true);
        assert_eq!(changed, ["Y", "Z"]);
        assert_eq!(out.devices["A"].default.dpi, Some(1));
        assert_eq!(out.devices.len(), 3);
    }

    #[test]
    fn local_device_that_is_in_the_file_is_not_a_match() {
        let local = config(&[("A", device(MX, dpi(1)))]);
        let file = config(&[("A", device(MX, dpi(5))), ("Z", device(MX, dpi(6)))]);
        let (out, changed) = local.imported(&file, true);
        assert_eq!(changed, ["A", "Z"]);
        assert_eq!(out.devices["A"].default.dpi, Some(5));
        assert_eq!(out.devices["Z"].default.dpi, Some(6));
    }

    #[test]
    fn other_model_is_added_under_its_own_id() {
        let local = config(&[("A", device(MX, dpi(1)))]);
        let file = config(&[("Z", device("MX Anywhere 3", dpi(6)))]);
        let (out, changed) = local.imported(&file, false);
        assert_eq!(changed, ["Z"]);
        assert_eq!(out.devices["Z"].name, "MX Anywhere 3");
    }

    #[test]
    fn top_level_extra_keys_of_the_file_are_not_imported() {
        let local = cfg("version = 1\nmine = 1\nboth = 1\n");
        let file = cfg("version = 1\ntheirs = 2\nboth = 2\n");
        for replace in [true, false] {
            let (out, _) = local.imported(&file, replace);
            assert_eq!(out.extra, local.extra);
        }
    }

    #[test]
    fn key_sequences_are_found_wherever_they_are() {
        let step = |a: Action| Step {
            delay_ms: 0,
            action: a,
        };
        let seq = |a: Action| Action::Sequence {
            steps: vec![step(command("ls")), step(a)],
        };
        let with = |a: Action| config(&[("A", device(MX, buttons(&[("0x0053", a)])))]);
        assert!(with(seq(keys("KEY_A"))).has_key_sequences());
        assert!(with(seq(seq(keys("KEY_A")))).has_key_sequences());
        let gesture = Gestures {
            up: Some(Box::new(seq(keys("KEY_A")))),
            ..Gestures::default()
        };
        assert!(with(Action::Gestures(gesture)).has_key_sequences());
        let thumb = Settings {
            thumbwheel: Some(ThumbWheelCfg {
                inverted: false,
                interval: 2,
                left: Some(seq(keys("KEY_A"))),
                right: None,
            }),
            ..Settings::default()
        };
        assert!(config(&[("A", device(MX, thumb))]).has_key_sequences());
        // A plain key binding is pressed by the user; a sequence without keys types nothing.
        assert!(!with(keys("KEY_A")).has_key_sequences());
        assert!(!with(seq(Action::Pan)).has_key_sequences());
        let gesture = Gestures {
            up: Some(Box::new(keys("KEY_A"))),
            ..Gestures::default()
        };
        assert!(!with(Action::Gestures(gesture)).has_key_sequences());
    }

    #[test]
    fn commands_are_found_wherever_they_are() {
        let step = |c: &str| Step {
            delay_ms: 0,
            action: command(c),
        };
        let gestures = Gestures {
            up: Some(Box::new(command("up"))),
            left: Some(Box::new(Action::Sequence {
                steps: vec![step("seq")],
            })),
            ..Gestures::default()
        };
        let mut s = buttons(&[
            ("0x0053", command("button")),
            ("0x00C3", Action::Gestures(gestures)),
        ]);
        s.thumbwheel = Some(ThumbWheelCfg {
            inverted: false,
            interval: 2,
            left: Some(command("tw-left")),
            right: Some(command("tw-right")),
        });
        let c = config(&[
            ("A", device(MX, s)),
            ("B", device("X", buttons(&[("0x0053", command("button"))]))),
        ]);
        assert_eq!(c.commands(), ["button", "up", "seq", "tw-left", "tw-right"]);
        assert!(Config::default().commands().is_empty());
    }

    const GOOD: &str = "version = 1\n[devices.A]\nname = \"MX\"\n[devices.A.default]\ndpi = 800\n";

    #[test]
    fn parse_import_accepts_a_settings_file() {
        let c = parse_import(GOOD).unwrap();
        assert_eq!(c.devices["A"].default.dpi, Some(800));
        let with_threshold = format!("{GOOD}\n").replace(
            "[devices.A.default]",
            "gesture_threshold = 500\n[devices.A.default]",
        );
        assert_eq!(
            parse_import(&with_threshold).unwrap().devices["A"].gesture_threshold,
            Some(500)
        );
    }

    #[test]
    fn parse_import_refuses_what_is_not_a_settings_file() {
        let not = |text: &str| {
            assert!(
                matches!(parse_import(text), Err(ImportError::NotSettings(_))),
                "{text:?}"
            );
        };
        not("");
        not("version = 1\n");
        not("hello world");
        not("\u{0}\u{1}\u{2}");
        not("[devices.A]\nname = \"MX\"\n[devices.A.default]\n");
        not("version = 0\n[devices.A]\nname = \"MX\"\n[devices.A.default]\n");
        not("version = \"1\"\n");
        not(&GOOD.replace("dpi", "dpii"));
        not(&GOOD.replace(
            "name = \"MX\"\n",
            "name = \"MX\"\ngesture_threshold = 70000\n",
        ));
        not(&format!("{GOOD}#{}", "x".repeat(IMPORT_MAX_BYTES)));
    }

    #[test]
    fn what_a_config_can_hold_is_never_refused() {
        // `load` takes these, so a file exported from such a config must import.
        let text = "version = 1\n[devices.A]\nname = \"MX\"\ngesture_threshold = 5000\n\
                    [devices.A.default]\nsmartshift = { enabled = true, threshold = 255 }\n";
        let c = parse_import(text).unwrap();
        // An out-of-range distance counts as absent.
        assert_eq!(c.devices["A"].gesture_threshold, None);
        assert_eq!(
            c.devices["A"]
                .default
                .smartshift
                .as_ref()
                .unwrap()
                .threshold,
            255
        );
        let low = text.replace("5000", "9");
        assert_eq!(
            parse_import(&low).unwrap().devices["A"].gesture_threshold,
            None
        );
    }

    #[test]
    fn merge_replaces_a_control_spelled_another_way() {
        let local = config(&[("A", device(MX, buttons(&[("0x00C3", Action::Pan)])))]);
        let file = config(&[("A", device(MX, buttons(&[("0x00c3", Action::Zoom)])))]);
        let (out, _) = local.imported(&file, false);
        let got = &out.devices["A"].default.buttons;
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got["0x00c3"], Action::Zoom);
    }

    #[test]
    fn default_unbinds_a_control_spelled_another_way() {
        let local = config(&[("A", device(MX, buttons(&[("0x00C3", Action::Pan)])))]);
        let file = config(&[("A", device(MX, buttons(&[("0X00c3", Action::Default)])))]);
        for replace in [true, false] {
            let (out, changed) = local.imported(&file, replace);
            assert!(
                out.devices["A"].default.buttons.is_empty(),
                "replace={replace}"
            );
            assert_eq!(changed, ["A"]);
        }
    }

    #[test]
    fn parse_import_tells_a_newer_version_before_the_strict_parse() {
        let newer = "version = 2\n[devices.A]\nname = \"MX\"\nfuture = true\n[devices.A.default]\ndpi = 800\n";
        assert_eq!(parse_import(newer), Err(ImportError::NewerVersion));
        assert_eq!(
            parse_import("version = 2\n"),
            Err(ImportError::NewerVersion)
        );
        // Not TOML at all: nothing says it is newer.
        assert!(matches!(
            parse_import(
                "version = 99
not toml ["
            ),
            Err(ImportError::NotSettings(_))
        ));
    }

    #[test]
    fn export_then_import_replace_is_equal() {
        let local = cfg(include_str!("../../../tests/fixtures/example-config.toml"));
        let text = export_text(&local).unwrap();
        let file = parse_import(&text).unwrap();
        let (out, _) = Config::default().imported(&file, true);
        assert_eq!(out, local);
    }
}
