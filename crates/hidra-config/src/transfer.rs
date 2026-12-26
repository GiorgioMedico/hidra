//! Settings export and import: the file's text, and how a file's devices merge into the config.

use std::collections::BTreeSet;

use crate::action::Action;
use crate::model::{
    APPS_MAX, CONFIG_VERSION, Config, DeviceConfig, GESTURE_THRESHOLD_RANGE, Settings, check_app,
    same_control,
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
        // Local news, never the file's.
        device.removed = false;
        // Left out, not refused, like the distance: `load` takes them, an export must import.
        device
            .apps
            .retain(|id, app| check_app(id, &app.name).is_ok());
        let beyond: Vec<String> = device.apps.keys().skip(APPS_MAX).cloned().collect();
        for id in beyond {
            device.apps.remove(&id);
        }
    }
    Ok(cfg)
}

/// The config as the text of a settings file.
pub fn export_text(cfg: &Config) -> Result<String, toml::ser::Error> {
    let mut cfg = cfg.clone();
    for device in cfg.devices.values_mut() {
        device.removed = false;
    }
    toml::to_string(&cfg)
}

impl Config {
    /// `self` with the file's devices applied, and the local ids that changed or were added.
    /// Devices the file does not mention stay as they are. Replace makes a device's `default`,
    /// `gesture_threshold` and application profiles the file's; merge overlays the file on them,
    /// and per application the file's profile wins while the others stay. The local `name` is
    /// kept, and a button that is `default` in the file ends up not saved from the default
    /// profile (in an application profile it stays when the default profile binds it). What
    /// an imported profile has equal to the default is dropped.
    pub fn imported(&self, file: &Config, replace: bool) -> (Config, Vec<String>) {
        let mut out = self.clone();
        let mut changed = Vec::new();
        for (file_id, theirs) in &file.devices {
            let id = self.local_id(file, file_id, theirs);
            let mut device = match self.devices.get(&id) {
                None => DeviceConfig {
                    removed: false,
                    ..theirs.clone()
                },
                Some(mine) if replace => DeviceConfig {
                    name: mine.name.clone(),
                    default: theirs.default.clone(),
                    gesture_threshold: theirs.gesture_threshold,
                    apps: theirs.apps.clone(),
                    removed: mine.removed,
                },
                Some(mine) => DeviceConfig {
                    name: mine.name.clone(),
                    default: without_controls_of(&mine.default, &theirs.default)
                        .merged(&theirs.default),
                    gesture_threshold: theirs.gesture_threshold.or(mine.gesture_threshold),
                    apps: mine
                        .apps
                        .iter()
                        .chain(&theirs.apps)
                        .map(|(id, app)| (id.clone(), app.clone()))
                        .collect(),
                    removed: mine.removed,
                },
            };
            device.default.buttons.retain(|key, _| {
                !theirs
                    .default
                    .buttons
                    .iter()
                    .any(|(k, a)| *a == Action::Default && same_control(k, key))
            });
            for id in theirs.apps.keys() {
                if let Some(app) = device.apps.get_mut(id) {
                    app.settings = app.settings.only_differences(&device.default);
                }
            }
            if self.devices.get(&id) != Some(&device) {
                changed.push(id.clone());
            }
            out.devices.insert(id, device);
        }
        (out, changed)
    }

    /// The local id a file device is applied under. Another mouse of the same model: an id
    /// unknown here, whose name is that of exactly one local device the file does not mention,
    /// and the only such file device with that name. A device removed here counts as unknown, or
    /// the settings of a replaced mouse would go to the old one.
    fn local_id(&self, file: &Config, file_id: &str, theirs: &DeviceConfig) -> String {
        let here = |id: &str| self.devices.get(id).is_some_and(|d| !d.removed);
        if here(file_id) {
            return file_id.to_string();
        }
        let named = |name: &str| theirs.name == name;
        let local: Vec<_> = self
            .devices
            .iter()
            .filter(|(id, d)| here(id) && !file.devices.contains_key(*id) && named(&d.name))
            .collect();
        let same_name_in_file = file
            .devices
            .iter()
            .filter(|(id, d)| !here(id) && named(&d.name))
            .count();
        match local.as_slice() {
            [(id, _)] if same_name_in_file == 1 => (*id).clone(),
            _ => file_id.to_string(),
        }
    }

    /// Whether a sequence anywhere, in an application profile too, presses keys by itself: with
    /// a terminal in focus that can type a command.
    pub fn has_key_sequences(&self) -> bool {
        self.devices.values().any(|d| {
            d.all_settings().any(|s| {
                let tw = s.thumbwheel.iter();
                let actions = s
                    .buttons
                    .values()
                    .chain(tw.flat_map(|t| [&t.left, &t.right]).flatten());
                actions.into_iter().any(types_keys)
            })
        })
    }

    /// Every shell command the config would run, anywhere in its actions and application
    /// profiles, in order, once each.
    pub fn commands(&self) -> Vec<&str> {
        let mut found = Vec::new();
        for device in self.devices.values() {
            for settings in device.all_settings() {
                settings_commands(settings, &mut found);
            }
        }
        let mut seen = BTreeSet::new();
        found.retain(|c| seen.insert(*c));
        found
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
    use std::collections::BTreeMap;
    fn cfg(text: &str) -> Config {
        toml::from_str(text).unwrap()
    }

    fn device(name: &str, settings: Settings) -> DeviceConfig {
        DeviceConfig {
            name: name.into(),
            default: settings,
            gesture_threshold: None,
            apps: Default::default(),
            removed: false,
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
    fn the_settings_of_a_removed_mouse_go_to_the_one_that_replaced_it() {
        let mut old = device(MX, dpi(1000));
        old.removed = true;
        let local = config(&[("A", old.clone()), ("B", device(MX, dpi(400)))]);
        // From this computer, and from another one.
        for id in ["A", "Z"] {
            for replace in [false, true] {
                let file = config(&[(id, device(MX, dpi(1600)))]);
                let (out, changed) = local.imported(&file, replace);
                assert_eq!(changed, ["B"], "{id} replace={replace}");
                assert_eq!(out.devices["B"].default.dpi, Some(1600));
                assert_eq!(out.devices["A"], old);
                assert_eq!(out.devices.len(), 2);
            }
        }
        // With no other one it waits for the old one to come back.
        let alone = config(&[("A", old)]);
        let (out, _) = alone.imported(&config(&[("A", device(MX, dpi(1600)))]), true);
        assert_eq!(out.devices["A"].default.dpi, Some(1600));
        assert!(out.devices["A"].removed);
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

    fn app(name: &str, settings: Settings) -> crate::model::AppProfile {
        crate::model::AppProfile {
            name: name.into(),
            settings,
        }
    }

    fn with_apps(mut d: DeviceConfig, apps: &[(&str, crate::model::AppProfile)]) -> DeviceConfig {
        d.apps = apps
            .iter()
            .map(|(id, a)| ((*id).to_string(), a.clone()))
            .collect();
        d
    }

    #[test]
    fn replace_takes_the_files_apps_and_merge_keeps_the_others() {
        let mine = with_apps(
            device(MX, dpi(1000)),
            &[("a", app("A", dpi(800))), ("b", app("B", dpi(600)))],
        );
        let local = config(&[("X", mine)]);
        let theirs = with_apps(
            device(MX, dpi(1000)),
            &[("b", app("B file", dpi(500))), ("c", app("C", dpi(400)))],
        );
        let file = config(&[("X", theirs)]);
        let (out, changed) = local.imported(&file, true);
        assert_eq!(changed, ["X"]);
        let ids: Vec<_> = out.devices["X"].apps.keys().collect();
        assert_eq!(ids, ["b", "c"]);
        assert_eq!(out.devices["X"].apps["b"].name, "B file");
        let (out, _) = local.imported(&file, false);
        let ids: Vec<_> = out.devices["X"].apps.keys().collect();
        assert_eq!(ids, ["a", "b", "c"]);
        assert_eq!(out.devices["X"].apps["a"].settings, dpi(800));
        assert_eq!(out.devices["X"].apps["b"].settings, dpi(500));
        // A file without apps leaves the profiles of a merge alone, and a replace empties them.
        let plain = config(&[("X", device(MX, dpi(1000)))]);
        assert_eq!(local.imported(&plain, false).1, Vec::<String>::new());
        let (out, changed) = local.imported(&plain, true);
        assert_eq!(changed, ["X"]);
        assert!(out.devices["X"].apps.is_empty());
    }

    #[test]
    fn an_imported_profile_keeps_default_where_the_default_binds_and_drops_what_is_equal() {
        let default = buttons(&[("0x0053", keys("KEY_A"))]);
        let profile = Settings {
            dpi: Some(1000),
            buttons: BTreeMap::from([
                ("0x0053".to_string(), Action::Default),
                ("0x0056".to_string(), Action::Default),
            ]),
            ..Settings::default()
        };
        let mut default = default;
        default.dpi = Some(1000);
        let file = config(&[(
            "N",
            with_apps(device(MX, default), &[("a", app("A", profile))]),
        )]);
        for replace in [true, false] {
            let (out, _) = Config::default().imported(&file, replace);
            let got = &out.devices["N"].apps["a"].settings;
            assert_eq!(got.dpi, None, "equal to the default");
            let keys: Vec<_> = got.buttons.keys().collect();
            assert_eq!(keys, ["0x0053"], "replace={replace}");
            assert_eq!(got.buttons["0x0053"], Action::Default);
        }
    }

    #[test]
    fn commands_and_key_sequences_are_found_in_app_profiles() {
        let step = |a: Action| Step {
            delay_ms: 0,
            action: a,
        };
        let sequence = Action::Sequence {
            steps: vec![step(keys("KEY_A"))],
        };
        let thumb = Settings {
            thumbwheel: Some(ThumbWheelCfg {
                inverted: false,
                interval: 2,
                left: Some(command("in-thumb")),
                right: None,
            }),
            ..Settings::default()
        };
        let profiles = [
            ("a", app("A", buttons(&[("0x0053", command("in-app"))]))),
            ("b", app("B", buttons(&[("0x0056", sequence)]))),
            ("c", app("C", thumb)),
        ];
        let c = config(&[("A", with_apps(device(MX, dpi(1)), &profiles))]);
        assert_eq!(c.commands(), ["in-app", "in-thumb"]);
        assert!(c.has_key_sequences());
        let plain = config(&[("A", with_apps(device(MX, dpi(1)), &profiles[..1]))]);
        assert!(!plain.has_key_sequences());
        assert_eq!(plain.commands(), ["in-app"]);
    }

    #[test]
    fn apps_outside_the_limits_are_left_out_of_an_import() {
        let mut text = String::from(GOOD);
        text.push_str("[devices.A.apps.\"ok.desktop\"]\nname = \"Fine\"\n");
        text.push_str("[devices.A.apps.\"bad.desktop\"]\nname = \"Tab\\there\"\n");
        text.push_str("[devices.A.apps.\"\"]\nname = \"No id\"\n");
        let c = parse_import(&text).unwrap();
        let ids: Vec<_> = c.devices["A"].apps.keys().collect();
        assert_eq!(ids, ["ok.desktop"]);
        let mut many = String::from(GOOD);
        for i in 0..=APPS_MAX {
            many.push_str(&format!("[devices.A.apps.\"app{i:03}\"]\nname = \"N\"\n"));
        }
        let c = parse_import(&many).unwrap();
        assert_eq!(c.devices["A"].apps.len(), APPS_MAX);
        assert!(
            !c.devices["A"]
                .apps
                .contains_key(&format!("app{APPS_MAX:03}"))
        );
    }

    #[test]
    fn a_config_with_apps_exports_and_imports_equal() {
        let local = cfg(include_str!("../../../tests/fixtures/app-profiles.toml"));
        let text = export_text(&local).unwrap();
        let (out, _) = Config::default().imported(&parse_import(&text).unwrap(), true);
        assert_eq!(out, local);
    }

    #[test]
    fn export_then_import_replace_is_equal() {
        let local = cfg(include_str!("../../../tests/fixtures/example-config.toml"));
        let text = export_text(&local).unwrap();
        let file = parse_import(&text).unwrap();
        let (out, _) = Config::default().imported(&file, true);
        assert_eq!(out, local);
    }

    /// `removed` is this machine's news: not written when false (a config without it is
    /// written as it was), never exported, never imported, and an import keeps a device's own.
    #[test]
    fn removed_is_written_only_when_set_and_is_not_transferred() {
        let mut gone = device("MX", dpi(800));
        let plain = toml::to_string(&config(&[("A", gone.clone())])).unwrap();
        assert!(!plain.contains("removed"), "{plain}");
        gone.removed = true;
        let local = config(&[("A", gone.clone())]);
        assert!(toml::to_string(&local).unwrap().contains("removed = true"));
        assert_eq!(
            toml::from_str::<Config>(&toml::to_string(&local).unwrap()).unwrap(),
            local
        );
        // Not exported.
        let text = export_text(&local).unwrap();
        assert!(!text.contains("removed"), "{text}");
        // A file that has it does not set it, for a new device or one that is kept.
        let file = toml::to_string(&local).unwrap();
        let parsed = parse_import(&file).unwrap();
        assert!(!parsed.devices["A"].removed);
        let (out, _) = Config::default().imported(&parsed, true);
        assert!(!out.devices["A"].removed);
        // Nor does it clear it.
        for replace in [true, false] {
            let (out, _) = local.imported(&config(&[("A", device("MX", dpi(1600)))]), replace);
            assert!(out.devices["A"].removed, "replace {replace}");
        }
    }
}
