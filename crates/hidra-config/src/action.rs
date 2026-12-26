//! Button/gesture action model and the gesture presets.

use serde::{Deserialize, Serialize};

fn two() -> u16 {
    2
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    /// Factory behaviour: the control is not bound.
    Default,
    /// Held while the button is held.
    Keys {
        keys: Vec<String>,
    },
    /// `sh -c`, detached.
    Command {
        command: String,
    },
    /// Notches, positive = up/right.
    Scroll {
        #[serde(default)]
        vertical: i16,
        #[serde(default)]
        horizontal: i16,
    },
    Dpi {
        dpi: u16,
    },
    /// Next value above the current one, wrapping.
    DpiCycle {
        values: Vec<u16>,
    },
    SmartshiftToggle,
    /// 1-based.
    Host {
        host: u8,
    },
    Sequence {
        steps: Vec<Step>,
    },
    Gestures(Gestures),
    Pan,
    Zoom,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Step {
    #[serde(default)]
    pub delay_ms: u32,
    pub action: Action,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Gestures {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<Preset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub none: Option<Box<Action>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up: Option<Box<Action>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub down: Option<Box<Action>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<Box<Action>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right: Option<Box<Action>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    None,
    Up,
    Down,
    Left,
    Right,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    Media,
    DesktopNav,
    AppNav,
    Zoom,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ThumbWheelCfg {
    pub inverted: bool,
    #[serde(default = "two")]
    pub interval: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<Action>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right: Option<Action>,
}

impl Gestures {
    /// The explicit direction first, then the preset's.
    pub fn resolve(&self, d: Direction) -> Option<Action> {
        let explicit = match d {
            Direction::None => &self.none,
            Direction::Up => &self.up,
            Direction::Down => &self.down,
            Direction::Left => &self.left,
            Direction::Right => &self.right,
        };
        match explicit {
            Some(a) => Some((**a).clone()),
            None => self.preset.and_then(|p| preset_action(p, d)),
        }
    }
}

fn keys(names: &[&str]) -> Option<Action> {
    Some(Action::Keys {
        keys: names.iter().map(|s| (*s).to_string()).collect(),
    })
}

/// What each preset does in each direction, with the GNOME shortcuts.
pub fn preset_action(p: Preset, d: Direction) -> Option<Action> {
    use Direction::{Down, Left, None as Click, Right, Up};
    match (p, d) {
        (Preset::Media, Click) => keys(&["KEY_PLAYPAUSE"]),
        (Preset::Media, Up) => keys(&["KEY_VOLUMEUP"]),
        (Preset::Media, Down) => keys(&["KEY_VOLUMEDOWN"]),
        (Preset::Media, Left) => keys(&["KEY_PREVIOUSSONG"]),
        (Preset::Media, Right) => keys(&["KEY_NEXTSONG"]),
        (Preset::DesktopNav, Click | Up) => keys(&["KEY_LEFTMETA"]),
        (Preset::DesktopNav, Down) => keys(&["KEY_LEFTMETA", "KEY_D"]),
        (Preset::DesktopNav, Left) => keys(&["KEY_LEFTCTRL", "KEY_LEFTALT", "KEY_LEFT"]),
        (Preset::DesktopNav, Right) => keys(&["KEY_LEFTCTRL", "KEY_LEFTALT", "KEY_RIGHT"]),
        (Preset::AppNav, Click) => keys(&["KEY_LEFTALT", "KEY_TAB"]),
        (Preset::AppNav, Up) => keys(&["KEY_LEFTCTRL", "KEY_PAGEUP"]),
        (Preset::AppNav, Down) => keys(&["KEY_LEFTCTRL", "KEY_PAGEDOWN"]),
        (Preset::AppNav, Left) => keys(&["KEY_LEFTALT", "KEY_LEFT"]),
        (Preset::AppNav, Right) => keys(&["KEY_LEFTALT", "KEY_RIGHT"]),
        (Preset::Zoom, Click) => keys(&["KEY_LEFTCTRL", "KEY_0"]),
        // The keypad keys: `=` and `-` are other keys on many layouts.
        (Preset::Zoom, Up) => keys(&["KEY_LEFTCTRL", "KEY_KPPLUS"]),
        (Preset::Zoom, Down) => keys(&["KEY_LEFTCTRL", "KEY_KPMINUS"]),
        (Preset::Zoom, Left | Right) => Option::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(names: &[&str]) -> Action {
        keys(names).unwrap()
    }

    #[test]
    fn unknown_action_field_is_rejected() {
        let r: Result<Action, _> = toml::from_str(
            r#"type = "keys"
key = ["KEY_A"]"#,
        );
        assert!(r.is_err());
    }

    #[test]
    fn preset_resolves_with_override() {
        let g = Gestures {
            preset: Some(Preset::Media),
            up: Some(Box::new(k(&["KEY_F1"]))),
            ..Gestures::default()
        };
        assert_eq!(g.resolve(Direction::Up), Some(k(&["KEY_F1"])));
        assert_eq!(g.resolve(Direction::Down), Some(k(&["KEY_VOLUMEDOWN"])));
        assert_eq!(g.resolve(Direction::None), Some(k(&["KEY_PLAYPAUSE"])));
        let zoom = Gestures {
            preset: Some(Preset::Zoom),
            ..Gestures::default()
        };
        assert_eq!(zoom.resolve(Direction::Left), None);
    }

    #[test]
    fn preset_table() {
        let m = |p, d| preset_action(p, d);
        assert_eq!(
            m(Preset::DesktopNav, Direction::Up),
            Some(k(&["KEY_LEFTMETA"]))
        );
        assert_eq!(
            m(Preset::DesktopNav, Direction::Down),
            Some(k(&["KEY_LEFTMETA", "KEY_D"]))
        );
        assert_eq!(
            m(Preset::AppNav, Direction::None),
            Some(k(&["KEY_LEFTALT", "KEY_TAB"]))
        );
        assert_eq!(
            m(Preset::Zoom, Direction::Up),
            Some(k(&["KEY_LEFTCTRL", "KEY_KPPLUS"]))
        );
        assert_eq!(m(Preset::Zoom, Direction::Right), None);
    }

    #[test]
    fn sequence_step_defaults_delay() {
        let s: Step = toml::from_str(r#"action = { type = "smartshift_toggle" }"#).unwrap();
        assert_eq!(s.delay_ms, 0);
        assert_eq!(s.action, Action::SmartshiftToggle);
    }
}
