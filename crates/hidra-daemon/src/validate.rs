//! Settings against the device's capabilities: the gate between a
//! hand-edited config or D-Bus input and the mouse.

use std::str::FromStr;

use evdev::KeyCode;
use hidpp::features::dpi::DpiRange;
use hidpp::features::reprog::{ControlInfo, LEFT_CLICK, RIGHT_CLICK};
use hidra_config::{Action, Settings, Step, ThumbWheelCfg};

use crate::apply::to_range_view;

const KEYS_MAX: usize = 8;
const SEQUENCE_MAX_STEPS: usize = 32;
const STEP_DELAY_MAX_MS: u32 = 10_000;
/// Host slots assumed when the device's count is unknown.
const HOSTS_DEFAULT: u8 = 3;

/// What the device can do, as read at bring-up. `Default` knows nothing.
#[derive(Clone, Debug, Default)]
pub struct Caps {
    pub dpi_range: Option<DpiRange>,
    pub controls: Vec<ControlInfo>,
    pub thumb_wheel: bool,
    /// `None` when unknown.
    pub hosts: Option<u8>,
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

/// A copy of `s` with each bad field removed, and one `"<path>: <reason>"` per removal.
pub fn sanitize(s: &Settings, caps: &Caps) -> (Settings, Vec<String>) {
    let mut out = s.clone();
    let mut msgs = Vec::new();
    let range = caps.dpi_range.as_ref().map(to_range_view);
    let only = |dpi, smartshift| Settings {
        dpi,
        smartshift,
        ..Settings::default()
    };
    if let Err(e) = only(s.dpi, None).validate(range.as_ref()) {
        out.dpi = None;
        msgs.push(format!("dpi: {e}"));
    }
    if let Err(e) = only(None, s.smartshift.clone()).validate(None) {
        out.smartshift = None;
        msgs.push(format!("smartshift: {e}"));
    }
    out.buttons.clear();
    for (key, action) in &s.buttons {
        match check_button(key, action, s, caps) {
            Ok(()) => {
                out.buttons.insert(key.clone(), action.clone());
            }
            Err(e) => msgs.push(format!("buttons.{key}: {e}")),
        }
    }
    if let Some(tw) = &s.thumbwheel
        && let Err(e) = check_thumbwheel(tw, caps)
    {
        out.thumbwheel = None;
        msgs.push(format!("thumbwheel: {e}"));
    }
    (out, msgs)
}

fn check_button(key: &str, action: &Action, all: &Settings, caps: &Caps) -> Result<(), String> {
    let cid = parse_cid(key).ok_or("not a control id like 0x00C3")?;
    if all
        .buttons
        .keys()
        .filter(|k| parse_cid(k) == Some(cid))
        .count()
        > 1
    {
        return Err(format!("duplicate of another key for control {cid:#06x}"));
    }
    if cid == LEFT_CLICK || cid == RIGHT_CLICK {
        return Err("left and right click are never diverted".into());
    }
    let ctl = caps
        .controls
        .iter()
        .find(|c| c.cid == cid)
        .ok_or("unknown control")?;
    if ctl.virtual_control() {
        return Err("virtual controls are never bound".into());
    }
    if !ctl.divertable() {
        return Err("control is not divertable".into());
    }
    check_top(action, ctl, caps)
}

/// A button's own action: the only slot that takes gestures, pan, zoom and a sequence.
fn check_top(a: &Action, ctl: &ControlInfo, caps: &Caps) -> Result<(), String> {
    match a {
        Action::Gestures(_) | Action::Pan | Action::Zoom if !ctl.raw_xy() => {
            Err(format!("{} needs a control with raw XY", name(a)))
        }
        Action::Gestures(g) => [
            ("none", &g.none),
            ("up", &g.up),
            ("down", &g.down),
            ("left", &g.left),
            ("right", &g.right),
        ]
        .into_iter()
        .filter_map(|(dir, act)| act.as_deref().map(|act| (dir, act)))
        .try_for_each(|(dir, act)| {
            check_leaf(act, caps).map_err(|e| format!("gestures.{dir}: {e}"))
        }),
        Action::Default | Action::Pan | Action::Zoom => Ok(()),
        Action::Sequence { steps } => check_sequence(steps, caps),
        other => check_leaf(other, caps),
    }
}

fn check_sequence(steps: &[Step], caps: &Caps) -> Result<(), String> {
    if steps.len() > SEQUENCE_MAX_STEPS {
        return Err(format!(
            "sequence has {} steps, at most {SEQUENCE_MAX_STEPS}",
            steps.len()
        ));
    }
    for (i, step) in steps.iter().enumerate() {
        if step.delay_ms > STEP_DELAY_MAX_MS {
            return Err(format!(
                "steps[{i}]: delay_ms {} is over {STEP_DELAY_MAX_MS}",
                step.delay_ms
            ));
        }
        check_leaf(&step.action, caps).map_err(|e| format!("steps[{i}]: {e}"))?;
    }
    Ok(())
}

fn check_thumbwheel(tw: &ThumbWheelCfg, caps: &Caps) -> Result<(), String> {
    if !caps.thumb_wheel {
        return Err("the device has no thumb wheel".into());
    }
    if tw.interval < 1 {
        return Err("interval must be at least 1".into());
    }
    for (side, act) in [("left", &tw.left), ("right", &tw.right)] {
        if let Some(a) = act {
            check_leaf(a, caps).map_err(|e| format!("{side}: {e}"))?;
        }
    }
    Ok(())
}

/// An action inside a gesture direction, a sequence step or a thumb wheel side.
fn check_leaf(a: &Action, caps: &Caps) -> Result<(), String> {
    match a {
        Action::Default
        | Action::Gestures(_)
        | Action::Pan
        | Action::Zoom
        | Action::Sequence { .. } => Err(format!("{} is not allowed here", name(a))),
        Action::Keys { keys } => check_keys(keys),
        Action::Command { command } if command.trim().is_empty() => Err("command is empty".into()),
        Action::Dpi { dpi } => check_dpi(*dpi, caps),
        Action::DpiCycle { values } if values.is_empty() => Err("dpi_cycle is empty".into()),
        Action::DpiCycle { values } => values.iter().try_for_each(|v| check_dpi(*v, caps)),
        Action::Host { host } => {
            let max = caps.hosts.unwrap_or(HOSTS_DEFAULT);
            if (1..=max).contains(host) {
                Ok(())
            } else {
                Err(format!("host {host} is outside 1..={max}"))
            }
        }
        Action::Command { .. } | Action::Scroll { .. } | Action::SmartshiftToggle => Ok(()),
    }
}

fn check_keys(keys: &[String]) -> Result<(), String> {
    if !(1..=KEYS_MAX).contains(&keys.len()) {
        return Err(format!(
            "keys has {} names, need 1..={KEYS_MAX}",
            keys.len()
        ));
    }
    for k in keys {
        // KEY_RESERVED (code 0) is a name but not a key.
        match KeyCode::from_str(k) {
            Ok(code) if code.code() != 0 => {}
            _ => return Err(format!("unknown key name {k}")),
        }
    }
    Ok(())
}

/// Unchecked when the range is unknown, as in `Settings::validate`.
fn check_dpi(dpi: u16, caps: &Caps) -> Result<(), String> {
    let range = caps.dpi_range.as_ref().map(to_range_view);
    Settings {
        dpi: Some(dpi),
        ..Settings::default()
    }
    .validate(range.as_ref())
}

fn name(a: &Action) -> &'static str {
    match a {
        Action::Default => "default",
        Action::Gestures(_) => "gestures",
        Action::Pan => "pan",
        Action::Zoom => "zoom",
        Action::Sequence { .. } => "sequence",
        _ => "action",
    }
}

/// `Err` with every message joined by `; ` when `sanitize` would remove anything.
pub fn check(s: &Settings, caps: &Caps) -> Result<(), String> {
    let (_, msgs) = sanitize(s, caps);
    if msgs.is_empty() {
        Ok(())
    } else {
        Err(msgs.join("; "))
    }
}

#[cfg(test)]
fn ctl(cid: u16, task: u16, flags: u8, group: u8, gmask: u8, flags2: u8) -> ControlInfo {
    ControlInfo {
        cid,
        task,
        flags,
        pos: 0,
        group,
        gmask,
        flags2,
    }
}

#[cfg(test)]
/// An MX Master 3S: the control table of `controls.trace`, DPI 200..=8000 by 50.
pub fn mx3s_caps() -> Caps {
    Caps {
        dpi_range: Some(DpiRange::Steps {
            min: 200,
            max: 8000,
            step: 50,
        }),
        controls: vec![
            ctl(0x0050, 0x38, 0x01, 1, 0x01, 0x04),
            ctl(0x0051, 0x39, 0x01, 1, 0x01, 0x04),
            ctl(0x0052, 0x3A, 0x31, 2, 0x03, 0x05),
            ctl(0x0053, 0x3C, 0x31, 2, 0x03, 0x05),
            ctl(0x0056, 0x3E, 0x31, 2, 0x03, 0x05),
            ctl(0x00C3, 0xA9, 0x31, 2, 0x03, 0x05),
            ctl(0x00C4, 0x9D, 0x31, 2, 0x03, 0x05),
            ctl(0x00D7, 0xB4, 0xA0, 3, 0x00, 0x03),
        ],
        thumb_wheel: true,
        hosts: Some(3),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidra_config::{Config, Gestures, Step, ThumbWheelCfg};

    const EXAMPLE_CONFIG: &str = include_str!("../../../tests/fixtures/example-config.toml");

    fn keys(names: &[&str]) -> Action {
        Action::Keys {
            keys: names.iter().map(|s| (*s).to_string()).collect(),
        }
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

    /// One bad button, alone: the cleaned settings are empty and one message names it.
    fn assert_rejected(key: &str, action: Action, caps: &Caps, needle: &str) {
        let (clean, msgs) = sanitize(&buttons(&[(key, action)]), caps);
        assert!(clean.buttons.is_empty(), "kept: {:?}", clean.buttons);
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert!(msgs[0].starts_with(&format!("buttons.{key}")), "{msgs:?}");
        assert!(msgs[0].contains(needle), "{msgs:?} lacks {needle:?}");
    }

    fn assert_kept(key: &str, action: Action, caps: &Caps) {
        let s = buttons(&[(key, action)]);
        assert_eq!(sanitize(&s, caps), (s.clone(), vec![]));
    }

    #[test]
    fn example_config_is_valid() {
        let cfg: Config = toml::from_str(EXAMPLE_CONFIG).unwrap();
        let s = &cfg.devices["12345678"].default;
        assert_eq!(check(s, &mx3s_caps()), Ok(()));
    }

    #[test]
    fn sanitize_skips_bad_fields() {
        let s = Settings {
            dpi: Some(1500),
            ..buttons(&[
                ("0x0050", keys(&["KEY_A"])),
                ("0x00C4", keys(&["KEY_NOPE"])),
                ("0x00C3", Action::Gestures(Gestures::default())),
                ("0x0053", Action::DpiCycle { values: vec![1525] }),
                ("0x0056", Action::Host { host: 9 }),
            ])
        };
        let (clean, msgs) = sanitize(&s, &mx3s_caps());
        assert_eq!(clean.dpi, Some(1500));
        assert_eq!(
            clean.buttons.keys().collect::<Vec<_>>(),
            ["0x00C3"],
            "{msgs:?}"
        );
        assert_eq!(msgs.len(), 4, "{msgs:?}");
        for key in ["0x0050", "0x00C4", "0x0053", "0x0056"] {
            assert!(
                msgs.iter()
                    .any(|m| m.starts_with(&format!("buttons.{key}: "))),
                "{key}: {msgs:?}"
            );
        }
        assert!(check(&s, &mx3s_caps()).unwrap_err().contains("; "));
    }

    #[test]
    fn dpi_and_smartshift_are_checked() {
        let bad = Settings {
            dpi: Some(1525),
            smartshift: Some(hidra_config::SmartShiftCfg {
                enabled: true,
                threshold: 0,
            }),
            ..Settings::default()
        };
        let (clean, msgs) = sanitize(&bad, &mx3s_caps());
        assert_eq!((clean.dpi, clean.smartshift), (None, None));
        assert_eq!(msgs.len(), 2, "{msgs:?}");
        assert!(msgs[0].starts_with("dpi: ") && msgs[1].starts_with("smartshift: "));
    }

    #[test]
    fn gestures_need_raw_xy() {
        let mut caps = mx3s_caps();
        caps.controls.push(ctl(0x0099, 0, 0x31, 2, 0x03, 0x04));
        assert_rejected("0x0099", Action::Pan, &caps, "raw XY");
        assert_rejected("0x0099", Action::Zoom, &caps, "raw XY");
        assert_rejected(
            "0x0099",
            Action::Gestures(Gestures::default()),
            &caps,
            "raw XY",
        );
        assert_kept("0x00C3", Action::Pan, &caps);
        assert_kept("0x0099", keys(&["KEY_A"]), &caps);
    }

    fn gestures_with(up: Action) -> Action {
        Action::Gestures(Gestures {
            up: Some(Box::new(up)),
            ..Gestures::default()
        })
    }

    fn seq(actions: Vec<Action>) -> Action {
        Action::Sequence {
            steps: actions
                .into_iter()
                .map(|action| Step {
                    delay_ms: 0,
                    action,
                })
                .collect(),
        }
    }

    #[test]
    fn nested_sequence_rejected() {
        let caps = mx3s_caps();
        let k = || keys(&["KEY_A"]);
        assert_rejected("0x0053", seq(vec![seq(vec![k()])]), &caps, "not allowed");
        assert_rejected(
            "0x0053",
            seq(vec![k(), seq(vec![seq(vec![k()])])]),
            &caps,
            "steps[1]",
        );
        assert_rejected(
            "0x0053",
            seq(vec![gestures_with(k())]),
            &caps,
            "not allowed",
        );
        assert_rejected("0x0053", seq(vec![Action::Pan]), &caps, "not allowed");
        assert_rejected("0x0053", seq(vec![Action::Default]), &caps, "not allowed");
        assert_kept("0x0053", seq(vec![k(), Action::Dpi { dpi: 800 }]), &caps);
    }

    #[test]
    fn nested_gestures_rejected() {
        let caps = mx3s_caps();
        let k = || keys(&["KEY_A"]);
        let deep = gestures_with(gestures_with(k()));
        assert_rejected("0x00C3", deep, &caps, "gestures.up");
        assert_rejected(
            "0x00C3",
            gestures_with(seq(vec![k()])),
            &caps,
            "not allowed",
        );
        assert_rejected("0x00C3", gestures_with(Action::Zoom), &caps, "not allowed");
        assert_rejected(
            "0x00C3",
            gestures_with(Action::Default),
            &caps,
            "not allowed",
        );
        assert_kept("0x00C3", gestures_with(Action::Dpi { dpi: 800 }), &caps);
    }

    #[test]
    fn sequence_limits() {
        let caps = mx3s_caps();
        let step = |delay_ms| Step {
            delay_ms,
            action: Action::SmartshiftToggle,
        };
        let mk = |steps| Action::Sequence { steps };
        assert_kept("0x0053", mk(vec![step(10_000); 32]), &caps);
        assert_rejected("0x0053", mk(vec![step(0); 33]), &caps, "32");
        assert_rejected("0x0053", mk(vec![step(10_001)]), &caps, "delay_ms");
    }

    #[test]
    fn duplicate_cid_rejected() {
        let s = buttons(&[("0xc3", keys(&["KEY_A"])), ("0x00C3", keys(&["KEY_B"]))]);
        let (clean, msgs) = sanitize(&s, &mx3s_caps());
        assert!(clean.buttons.is_empty());
        assert_eq!(msgs.len(), 2, "{msgs:?}");
        assert!(msgs.iter().all(|m| m.contains("duplicate")), "{msgs:?}");
    }

    #[test]
    fn thumbwheel_without_feature_rejected() {
        let tw = |left, right, interval| Settings {
            thumbwheel: Some(ThumbWheelCfg {
                inverted: false,
                interval,
                left,
                right,
            }),
            ..Settings::default()
        };
        let good = tw(Some(keys(&["KEY_LEFT"])), None, 2);
        assert_eq!(sanitize(&good, &mx3s_caps()), (good.clone(), vec![]));
        let no_feature = Caps {
            thumb_wheel: false,
            ..mx3s_caps()
        };
        let (clean, msgs) = sanitize(&good, &no_feature);
        assert_eq!(clean.thumbwheel, None);
        assert!(
            msgs.len() == 1 && msgs[0].starts_with("thumbwheel: "),
            "{msgs:?}"
        );
        for bad in [
            tw(Some(keys(&["KEY_LEFT"])), None, 0),
            tw(Some(keys(&["KEY_NOPE"])), Some(keys(&["KEY_A"])), 2),
            tw(None, Some(seq(vec![])), 2),
            tw(None, Some(Action::Default), 2),
            tw(None, Some(Action::Pan), 2),
        ] {
            let (clean, msgs) = sanitize(&bad, &mx3s_caps());
            assert_eq!(clean.thumbwheel, None, "{bad:?}");
            assert_eq!(msgs.len(), 1, "{msgs:?}");
        }
    }

    #[test]
    fn empty_caps_reject_buttons() {
        let caps = Caps::default();
        assert_rejected("0x00C3", keys(&["KEY_A"]), &caps, "unknown control");
        assert_rejected("0x00C3", Action::Default, &caps, "unknown control");
    }

    #[test]
    fn button_key_rules() {
        let caps = mx3s_caps();
        let k = || keys(&["KEY_A"]);
        assert_rejected("0x0050", k(), &caps, "never diverted");
        assert_rejected("0x0051", k(), &caps, "never diverted");
        assert_rejected("0x0050", Action::Default, &caps, "never diverted");
        assert_rejected("0x00D7", k(), &caps, "virtual");
        assert_rejected("0x0123", k(), &caps, "unknown control");
        assert_rejected("C3", k(), &caps, "not a control id");
        assert_rejected("0x", k(), &caps, "not a control id");
        assert_rejected("0x+C3", k(), &caps, "not a control id");
        assert_rejected("0x10000", k(), &caps, "not a control id");
        let mut caps = mx3s_caps();
        caps.controls.push(ctl(0x0099, 0, 0x01, 1, 0x01, 0x04));
        assert_rejected("0x0099", k(), &caps, "not divertable");
        assert_kept("0X00c3", k(), &mx3s_caps());
    }

    #[test]
    fn leaf_action_rules() {
        let caps = mx3s_caps();
        let b = "0x0053";
        let many = vec!["KEY_A"; 9];
        assert_rejected(b, keys(&[]), &caps, "1..=8");
        assert_rejected(b, keys(&many), &caps, "1..=8");
        assert_rejected(b, keys(&["KEY_A", "KEY_NOPE"]), &caps, "KEY_NOPE");
        assert_rejected(b, keys(&["KEY_RESERVED"]), &caps, "KEY_RESERVED");
        assert_kept(b, keys(&many[..8]), &caps);
        assert_kept(b, keys(&["BTN_MIDDLE"]), &caps);
        assert_rejected(b, Action::Dpi { dpi: 1525 }, &caps, "dpi");
        assert_kept(b, Action::Dpi { dpi: 1550 }, &caps);
        assert_rejected(b, Action::DpiCycle { values: vec![] }, &caps, "empty");
        assert_rejected(
            b,
            Action::DpiCycle {
                values: vec![800, 1525],
            },
            &caps,
            "1525",
        );
        assert_kept(
            b,
            Action::DpiCycle {
                values: vec![800, 1600],
            },
            &caps,
        );
        assert_rejected(b, Action::Host { host: 0 }, &caps, "host");
        assert_rejected(b, Action::Host { host: 4 }, &caps, "host");
        assert_kept(b, Action::Host { host: 3 }, &caps);
        let unknown_hosts = Caps {
            hosts: None,
            ..mx3s_caps()
        };
        assert_rejected(b, Action::Host { host: 4 }, &unknown_hosts, "host");
        assert_kept(b, Action::Host { host: 3 }, &unknown_hosts);
        let two = Caps {
            hosts: Some(2),
            ..mx3s_caps()
        };
        assert_rejected(b, Action::Host { host: 3 }, &two, "host");
        assert_rejected(
            b,
            Action::Command {
                command: " ".into(),
            },
            &caps,
            "empty",
        );
        assert_kept(
            b,
            Action::Command {
                command: "true".into(),
            },
            &caps,
        );
        assert_kept(b, Action::Default, &caps);
        assert_kept(
            b,
            Action::Scroll {
                vertical: 1,
                horizontal: 0,
            },
            &caps,
        );
    }

    #[test]
    fn parse_cid_forms() {
        assert_eq!(parse_cid("0x00C3"), Some(0xC3));
        assert_eq!(parse_cid("0Xc3"), Some(0xC3));
        assert_eq!(parse_cid("00C3"), None);
        assert_eq!(parse_cid(""), None);
    }
}
