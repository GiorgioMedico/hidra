//! The gesture model: what the gesture button does when held and moved (a preset, five
//! custom directions, Pan, continuous Zoom, a plain action or the factory behaviour). Pure;
//! the panel's gesture page draws it and sends.

use crate::summary::action_summary;
use hidra_config::lang::{Text, tr, trf, txt};
use hidra_config::{Action, Direction, Gestures, Preset};

/// Accepted by `SetGestureThreshold`, in raw XY units.
pub const THRESHOLD_MIN: f64 = 10.0;
pub const THRESHOLD_MAX: f64 = 500.0;
pub const NO_ACTION: Text = txt("No action");

/// Label arrow, label, direction: the rows under the modes, in order.
pub const TILES: [(Direction, &str, Text); 5] = [
    (Direction::Up, "↑", txt("Up")),
    (Direction::Down, "↓", txt("Down")),
    (Direction::Left, "←", txt("Left")),
    (Direction::Right, "→", txt("Right")),
    (Direction::None, "•", txt("Click only")),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Preset,
    Custom,
    Pan,
    Zoom,
    Default,
    /// Not a gesture at all: the button does one plain action (picked in the action list).
    Other,
}

/// The mode rows, in order: the four presets, then the other modes.
pub const MODE_ROWS: [(Mode, Option<Preset>, Text); 9] = [
    (Mode::Preset, Some(Preset::Media), txt("Media")),
    (
        Mode::Preset,
        Some(Preset::DesktopNav),
        txt("Desktop navigation"),
    ),
    (Mode::Preset, Some(Preset::AppNav), txt("App navigation")),
    (Mode::Preset, Some(Preset::Zoom), txt("Zoom")),
    (Mode::Custom, None, txt("Custom")),
    (Mode::Pan, None, txt("Pan")),
    (Mode::Zoom, None, txt("Continuous zoom")),
    (Mode::Other, None, txt("Other action")),
    (Mode::Default, None, txt("Default")),
];

/// The mode row `a` is on (the one that gets the check mark).
pub fn checked_row(a: &Action) -> Option<usize> {
    let (mode, preset) = (mode_of(a), preset_of(a));
    MODE_ROWS
        .iter()
        .position(|(m, p, _)| *m == mode && *p == preset)
}

pub fn mode_note(m: Mode, a: &Action) -> String {
    match m {
        Mode::Pan => {
            tr("Move the mouse while holding the button to scroll in any direction.").into()
        }
        Mode::Zoom => {
            tr("Move the mouse up and down while holding the button to zoom in and out.").into()
        }
        Mode::Default => tr("The button goes back to its factory behaviour.").into(),
        Mode::Other => trf(
            "The button always does this, without gestures: {action}",
            &[("action", &action_summary(a))],
        ),
        Mode::Preset | Mode::Custom => String::new(),
    }
}

// --- Pure model ---------------------------------------------------------------------

/// A gestures value is "the preset" only when no direction overrides it.
fn preset_only(g: &Gestures) -> Option<Preset> {
    let explicit = [&g.none, &g.up, &g.down, &g.left, &g.right];
    g.preset.filter(|_| explicit.iter().all(|d| d.is_none()))
}

pub fn mode_of(a: &Action) -> Mode {
    match a {
        Action::Gestures(g) if preset_only(g).is_some() => Mode::Preset,
        Action::Pan => Mode::Pan,
        Action::Zoom => Mode::Zoom,
        Action::Default => Mode::Default,
        Action::Gestures(_) => Mode::Custom,
        _ => Mode::Other,
    }
}

/// False for a custom set with no direction at all: the daemon would divert the button
/// to do nothing. Everything else can be applied.
pub fn complete(a: &Action) -> bool {
    match a {
        Action::Gestures(g) => TILES.iter().any(|(d, ..)| g.resolve(*d).is_some()),
        _ => true,
    }
}

pub fn preset_of(a: &Action) -> Option<Preset> {
    match a {
        Action::Gestures(g) => preset_only(g),
        _ => None,
    }
}

fn slot(g: &mut Gestures, d: Direction) -> &mut Option<Box<Action>> {
    match d {
        Direction::None => &mut g.none,
        Direction::Up => &mut g.up,
        Direction::Down => &mut g.down,
        Direction::Left => &mut g.left,
        Direction::Right => &mut g.right,
    }
}

/// The five directions written out, no preset: what the daemon does with `g`
/// (`Gestures::resolve`), so both values behave the same.
pub fn expand(g: &Gestures) -> Gestures {
    let mut out = Gestures::default();
    for (d, ..) in TILES {
        *slot(&mut out, d) = g.resolve(d).map(Box::new);
    }
    out
}

/// What a direction does now (`None`: nothing).
pub fn resolved(a: &Action, d: Direction) -> Option<Action> {
    match a {
        Action::Gestures(g) => g.resolve(d),
        _ => None,
    }
}

/// `current` with one direction set (`None`: cleared); a preset becomes the custom set of
/// its mappings.
pub fn edit_direction(current: &Action, d: Direction, new: Option<Action>) -> Action {
    let mut g = match current {
        Action::Gestures(g) => expand(g),
        _ => Gestures::default(),
    };
    *slot(&mut g, d) = new.map(Box::new);
    Action::Gestures(g)
}

/// What a change sends when its turn comes in the line of edits: `change` applied to the
/// unfinished set the user was putting together (`building`, part of what they chose) or,
/// without one, to the action the daemon holds at that moment. `None`: not a whole action
/// yet, nothing goes out.
pub fn queued(
    building: Option<&Action>,
    daemon: &Action,
    change: &dyn Fn(&Action) -> Action,
) -> Option<Action> {
    let next = change(building.unwrap_or(daemon));
    complete(&next).then_some(next)
}

/// The action that choosing `mode` gives. Custom keeps what the directions do now.
pub fn mode_action(mode: Mode, preset: Preset, prev: &Action) -> Action {
    match mode {
        Mode::Preset => Action::Gestures(Gestures {
            preset: Some(preset),
            ..Gestures::default()
        }),
        Mode::Custom => Action::Gestures(match prev {
            Action::Gestures(g) => expand(g),
            _ => Gestures::default(),
        }),
        Mode::Pan => Action::Pan,
        Mode::Zoom => Action::Zoom,
        Mode::Default => Action::Default,
        // Chosen through the action editor; here it stays what it is.
        Mode::Other => prev.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(names: &[&str]) -> Action {
        Action::Keys {
            keys: names.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    fn preset(p: Preset) -> Action {
        Action::Gestures(Gestures {
            preset: Some(p),
            ..Gestures::default()
        })
    }

    fn as_gestures(a: &Action) -> &Gestures {
        let Action::Gestures(g) = a else {
            panic!("not gestures: {a:?}")
        };
        g
    }

    #[test]
    fn two_quick_clears_both_survive() {
        // Up, then Down, before the daemon answered the first: the second is worked out from
        // what the daemon holds after the first, so Up stays cleared.
        let clear = |d| move |a: &Action| edit_direction(a, d, None);
        let at_click = preset(Preset::Media);
        let first = queued(None, &at_click, &clear(Direction::Up)).unwrap();
        let second = queued(None, &first, &clear(Direction::Down)).unwrap();
        let g = as_gestures(&second);
        assert_eq!(
            (g.resolve(Direction::Up), g.resolve(Direction::Down)),
            (None, None)
        );
        assert!(g.resolve(Direction::Left).is_some());
    }

    #[test]
    fn an_unfinished_set_is_what_the_change_applies_to() {
        let building = edit_direction(&Action::Default, Direction::Up, Some(keys(&["KEY_A"])));
        let next = queued(Some(&building), &Action::Default, &|a| {
            edit_direction(a, Direction::Down, Some(keys(&["KEY_B"])))
        })
        .unwrap();
        let g = as_gestures(&next);
        assert_eq!(g.up.as_deref(), Some(&keys(&["KEY_A"])));
        assert_eq!(g.down.as_deref(), Some(&keys(&["KEY_B"])));
    }

    #[test]
    fn clearing_the_last_direction_sends_nothing() {
        let one = edit_direction(&Action::Default, Direction::Up, Some(keys(&["KEY_A"])));
        assert_eq!(
            queued(None, &one, &|a| edit_direction(a, Direction::Up, None)),
            None
        );
    }

    #[test]
    fn editing_preset_direction_expands() {
        let next = edit_direction(
            &preset(Preset::Media),
            Direction::Up,
            Some(keys(&["KEY_F1"])),
        );
        let g = as_gestures(&next);
        assert_eq!(g.preset, None);
        assert_eq!(g.up.as_deref(), Some(&keys(&["KEY_F1"])));
        for (d, key) in [
            (Direction::Down, "KEY_VOLUMEDOWN"),
            (Direction::Left, "KEY_PREVIOUSSONG"),
            (Direction::Right, "KEY_NEXTSONG"),
            (Direction::None, "KEY_PLAYPAUSE"),
        ] {
            assert_eq!(g.resolve(d), Some(keys(&[key])));
        }
    }

    #[test]
    fn expanded_gestures_behave_like_the_preset() {
        for p in MODE_ROWS.iter().filter_map(|(_, p, _)| *p) {
            let Action::Gestures(g) = preset(p) else {
                unreachable!()
            };
            let custom = expand(&g);
            assert_eq!(custom.preset, None);
            for (d, ..) in TILES {
                assert_eq!(custom.resolve(d), g.resolve(d), "{p:?} {d:?}");
            }
        }
    }

    #[test]
    fn preset_gaps_stay_empty_after_edit() {
        // The Zoom preset has nothing on left and right: they must not become Default.
        let next = edit_direction(&preset(Preset::Zoom), Direction::Up, Some(keys(&["KEY_A"])));
        assert_eq!(as_gestures(&next).left, None);
        assert_eq!(resolved(&next, Direction::Right), None);
    }

    #[test]
    fn modes_are_told_apart() {
        assert_eq!(mode_of(&preset(Preset::Zoom)), Mode::Preset);
        assert_eq!(preset_of(&preset(Preset::Zoom)), Some(Preset::Zoom));
        let custom = edit_direction(
            &preset(Preset::Media),
            Direction::Up,
            Some(keys(&["KEY_A"])),
        );
        assert_eq!(mode_of(&custom), Mode::Custom);
        assert_eq!(
            mode_of(&Action::Gestures(Gestures::default())),
            Mode::Custom
        );
        assert_eq!(mode_of(&Action::Pan), Mode::Pan);
        assert_eq!(mode_of(&Action::Zoom), Mode::Zoom);
        assert_eq!(mode_of(&Action::Default), Mode::Default);
    }

    #[test]
    fn preset_with_an_override_is_custom() {
        let g = Gestures {
            preset: Some(Preset::Media),
            up: Some(Box::new(keys(&["KEY_F1"]))),
            ..Gestures::default()
        };
        assert_eq!(mode_of(&Action::Gestures(g)), Mode::Custom);
    }

    #[test]
    fn choosing_custom_keeps_the_current_directions() {
        let prev = preset(Preset::AppNav);
        let next = mode_action(Mode::Custom, Preset::Media, &prev);
        for (d, ..) in TILES {
            assert_eq!(resolved(&next, d), resolved(&prev, d));
        }
        assert_eq!(mode_of(&next), Mode::Custom);
        assert_eq!(
            mode_action(Mode::Custom, Preset::Media, &Action::Pan),
            Action::Gestures(Gestures::default())
        );
    }

    #[test]
    fn a_plain_action_is_its_own_mode_and_kept() {
        let ctrl_w = keys(&["KEY_LEFTCTRL", "KEY_W"]);
        assert_eq!(mode_of(&ctrl_w), Mode::Other);
        assert_eq!(
            mode_of(&Action::Scroll {
                vertical: 1,
                horizontal: 0
            }),
            Mode::Other
        );
        assert!(complete(&ctrl_w));
        // Choosing "Other action" leaves the value alone; the action editor sets it.
        assert_eq!(mode_action(Mode::Other, Preset::Media, &ctrl_w), ctrl_w);
        // From a plain action, Custom starts empty rather than inventing directions.
        assert_eq!(
            mode_action(Mode::Custom, Preset::Media, &ctrl_w),
            Action::Gestures(Gestures::default())
        );
        assert!(mode_note(Mode::Other, &ctrl_w).contains("Ctrl + W"));
    }

    #[test]
    fn a_direction_can_be_cleared() {
        let from_preset = edit_direction(&preset(Preset::Media), Direction::Up, None);
        assert_eq!(resolved(&from_preset, Direction::Up), None);
        // The rest of the preset stays.
        assert_eq!(
            resolved(&from_preset, Direction::Down),
            Some(keys(&["KEY_VOLUMEDOWN"]))
        );
        let set = edit_direction(&from_preset, Direction::Up, Some(keys(&["KEY_A"])));
        let cleared = edit_direction(&set, Direction::Up, None);
        assert_eq!(as_gestures(&cleared).up, None);
        assert_eq!(mode_of(&cleared), Mode::Custom);
    }

    #[test]
    fn an_empty_custom_set_is_not_complete() {
        assert!(!complete(&Action::Gestures(Gestures::default())));
        let one = edit_direction(
            &Action::Gestures(Gestures::default()),
            Direction::None,
            Some(keys(&["KEY_A"])),
        );
        assert!(complete(&one));
        assert!(complete(&preset(Preset::Zoom)));
        assert!(complete(&Action::Pan));
        // Clearing the last direction goes back to incomplete.
        assert!(!complete(&edit_direction(&one, Direction::None, None)));
    }

    #[test]
    fn the_checked_row_follows_the_action() {
        let row = |a: &Action| checked_row(a).map(|i| MODE_ROWS[i].2.tr());
        assert_eq!(row(&preset(Preset::AppNav)), Some("App navigation"));
        assert_eq!(row(&preset(Preset::Zoom)), Some("Zoom"));
        assert_eq!(row(&Action::Pan), Some("Pan"));
        assert_eq!(row(&Action::Zoom), Some("Continuous zoom"));
        assert_eq!(row(&Action::Default), Some("Default"));
        assert_eq!(row(&keys(&["KEY_A"])), Some("Other action"));
        let custom = edit_direction(&preset(Preset::Media), Direction::Up, None);
        assert_eq!(row(&custom), Some("Custom"));
        assert_eq!(row(&Action::Gestures(Gestures::default())), Some("Custom"));
    }

    #[test]
    fn overlay_is_one_button() {
        let overlay = crate::rows::button_overlay("0x00C3", &preset(Preset::Media));
        assert_eq!(
            overlay,
            serde_json::json!({"buttons": {"0x00C3": {"type": "gestures", "preset": "media"}}})
        );
    }
}
