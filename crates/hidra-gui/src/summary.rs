//! One-line descriptions of actions, shown in the callout rows.

use gtk::prelude::DisplayExtManual;
use hidra_config::lang::{tr, trf};
use hidra_config::{Action, Gestures, Preset};

const COMMAND_CHARS: usize = 30;

/// `Action::Default` has no text of its own: the page shows the descriptor's label for it.
pub fn action_summary(a: &Action) -> String {
    match a {
        Action::Default => tr("Default").into(),
        Action::Keys { keys } => keys
            .iter()
            .map(|k| key_name(k))
            .collect::<Vec<_>>()
            .join(" + "),
        Action::Command { command } => {
            let head: String = command.chars().take(COMMAND_CHARS).collect();
            let more = if command.chars().count() > COMMAND_CHARS {
                "…"
            } else {
                ""
            };
            trf("Command: {command}", &[("command", &(head + more))])
        }
        Action::Scroll {
            vertical,
            horizontal,
        } => scroll_text(*vertical, *horizontal),
        Action::Dpi { dpi } => format!("DPI {dpi}"),
        Action::DpiCycle { values } => {
            let v: Vec<String> = values.iter().map(u16::to_string).collect();
            format!("DPI {}", v.join(" → "))
        }
        Action::SmartshiftToggle => tr("Toggle SmartShift").into(),
        Action::Host { host } => trf("Channel {n}", &[("n", host)]),
        Action::Sequence { steps } => match steps.len() {
            1 => tr("Sequence · 1 step").into(),
            n => trf("Sequence · {n} steps", &[("n", &n)]),
        },
        Action::Gestures(g) => gestures_text(g),
        Action::Pan => tr("Pan").into(),
        Action::Zoom => tr("Continuous zoom").into(),
    }
}

fn gestures_text(g: &Gestures) -> String {
    if let Some(p) = g.preset {
        return match p {
            Preset::Media => tr("Media"),
            Preset::DesktopNav => tr("Desktop navigation"),
            Preset::AppNav => tr("App navigation"),
            Preset::Zoom => tr("Zoom"),
        }
        .into();
    }
    let n = [&g.none, &g.up, &g.down, &g.left, &g.right]
        .iter()
        .filter(|d| d.is_some())
        .count();
    match n {
        1 => tr("Gestures · 1 action").into(),
        n => trf("Gestures · {n} actions", &[("n", &n)]),
    }
}

/// A whole text per direction: other languages may not put the words in this order.
fn scroll_text(vertical: i16, horizontal: i16) -> String {
    let (v, h) = (vertical.unsigned_abs(), horizontal.unsigned_abs());
    match (vertical.signum(), horizontal.signum()) {
        (0, 0) => tr("Scroll").into(),
        (1, 0) => trf("Scroll {v} up", &[("v", &v)]),
        (_, 0) => trf("Scroll {v} down", &[("v", &v)]),
        (0, 1) => trf("Scroll {h} right", &[("h", &h)]),
        (0, _) => trf("Scroll {h} left", &[("h", &h)]),
        (1, 1) => trf("Scroll {v} up, {h} right", &[("v", &v), ("h", &h)]),
        (1, _) => trf("Scroll {v} up, {h} left", &[("v", &v), ("h", &h)]),
        (_, 1) => trf("Scroll {v} down, {h} right", &[("v", &v), ("h", &h)]),
        (_, _) => trf("Scroll {v} down, {h} left", &[("v", &v), ("h", &h)]),
    }
}

pub fn key_name(key: &str) -> String {
    let name = key.strip_prefix("KEY_").unwrap_or(key);
    if let Some(pad) = keypad_sign(name) {
        return trf("Num {key}", &[("key", &pad)]);
    }
    if let Some(us) = us_sign(name) {
        return layout_sign(key).unwrap_or_else(|| us.into());
    }
    match name {
        "LEFTCTRL" | "RIGHTCTRL" => tr("Ctrl"),
        "LEFTSHIFT" | "RIGHTSHIFT" => tr("Shift"),
        "LEFTALT" => tr("Alt"),
        "RIGHTALT" => "AltGr",
        "LEFTMETA" | "RIGHTMETA" => tr("Super"),
        "SPACE" => tr("Space"),
        "ENTER" => tr("Enter"),
        "ESC" => tr("Esc"),
        "BACKSPACE" => tr("Backspace"),
        "DELETE" => tr("Delete"),
        "INSERT" => tr("Insert"),
        "HOME" => tr("Home"),
        "END" => tr("End"),
        "CAPSLOCK" => tr("Caps Lock"),
        "NUMLOCK" => tr("Num Lock"),
        "SCROLLLOCK" => tr("Scroll Lock"),
        "PAUSE" => tr("Pause"),
        "COMPOSE" | "MENU" => tr("Menu key"),
        "PAGEUP" => tr("PgUp"),
        "PAGEDOWN" => tr("PgDn"),
        "LEFT" => "←",
        "UP" => "↑",
        "RIGHT" => "→",
        "DOWN" => "↓",
        "PLAYPAUSE" => tr("Play/Pause"),
        "VOLUMEUP" => tr("Volume +"),
        "VOLUMEDOWN" => tr("Volume −"),
        "PREVIOUSSONG" => tr("Previous track"),
        "NEXTSONG" => tr("Next track"),
        "MUTE" => tr("Mute"),
        "BRIGHTNESSUP" => tr("Brightness +"),
        "BRIGHTNESSDOWN" => tr("Brightness −"),
        "PRINT" | "SYSRQ" => tr("Print screen"),
        "CALC" => tr("Calculator"),
        "TAB" => tr("Tab"),
        other => other,
    }
    .into()
}

/// True for a key that types a letter or a sign.
pub fn is_sign_key(key: &str) -> bool {
    key.strip_prefix("KEY_").and_then(us_sign).is_some()
}

/// What a US keyboard prints on a letter or sign key.
fn us_sign(name: &str) -> Option<&str> {
    Some(match name {
        "MINUS" => "-",
        "EQUAL" => "=",
        "LEFTBRACE" => "[",
        "RIGHTBRACE" => "]",
        "SEMICOLON" => ";",
        "APOSTROPHE" => "'",
        "GRAVE" => "`",
        "BACKSLASH" => "\\",
        "COMMA" => ",",
        "DOT" => ".",
        "SLASH" => "/",
        "102ND" => "<",
        letter if letter.len() == 1 && letter.chars().all(char::is_alphabetic) => letter,
        _ => return None,
    })
}

/// What the user's keyboard layout prints on a letter or sign key: `KEY_EQUAL` is `ì` on an
/// Italian keyboard.
fn layout_sign(key: &str) -> Option<String> {
    if !gtk::is_initialized_main_thread() {
        return None; // unit tests
    }
    let code = key.parse::<evdev::KeyCode>().ok()?.code();
    let entries = gtk::gdk::Display::default()?
        .map_keycode(u32::from(code) + crate::keys::X11_KEYCODE_OFFSET)?;
    let (_, value) = entries
        .into_iter()
        .find(|(k, _)| k.group() == 0 && k.level() == 0)?;
    printed(value.to_unicode()?)
}

/// Not a digit: on a French keyboard the plain key gives `&`, and `1` is the better name.
fn printed(c: char) -> Option<String> {
    let sign = c.is_alphabetic() || (c.is_ascii_punctuation() && c != '&');
    let upper: String = c.to_uppercase().collect();
    match (sign, upper.chars().count()) {
        (true, 1) => Some(upper),
        (true, _) => Some(c.into()),
        (false, _) => None,
    }
}

/// What is printed on a numeric keypad key.
fn keypad_sign(name: &str) -> Option<&str> {
    Some(match name.strip_prefix("KP")? {
        "PLUS" => "+",
        "MINUS" => "-",
        "ASTERISK" => "*",
        "SLASH" => "/",
        "DOT" | "COMMA" => ".",
        "ENTER" => "↵",
        digit if digit.len() == 1 => digit,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidra_config::Step;
    use hidra_config::lang::with_language;

    fn keys(names: &[&str]) -> Action {
        Action::Keys {
            keys: names.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn gestures(preset: Option<Preset>, set: usize) -> Action {
        let slot = |i: usize| (i < set).then(|| Box::new(Action::Pan));
        Action::Gestures(Gestures {
            preset,
            none: slot(0),
            up: slot(1),
            down: slot(2),
            left: slot(3),
            right: slot(4),
        })
    }

    /// Every key of a PC keyboard has a printed name; only letters, digits and F keys keep
    /// the kernel's.
    #[test]
    fn keyboard_keys_have_printed_names() {
        for code in 1..=127 {
            let raw = format!("{:?}", evdev::KeyCode::new(code));
            let Some(name) = raw.strip_prefix("KEY_") else {
                continue;
            };
            let function = name
                .strip_prefix('F')
                .is_some_and(|n| n.parse::<u8>().is_ok());
            let pc = code <= 88
                || (96..=100).contains(&code)
                || (102..=111).contains(&code)
                || (125..=127).contains(&code);
            if !pc || name.len() == 1 || function || name == "ZENKAKUHANKAKU" {
                continue;
            }
            assert_ne!(key_name(&raw), name, "{raw}");
        }
        assert_eq!(key_name("KEY_SYSRQ"), "Print screen");
        assert_eq!(key_name("KEY_KPPLUS"), "Num +");
        assert_eq!(key_name("KEY_KP7"), "Num 7");
        assert_eq!(key_name("KEY_BACKSLASH"), "\\");
        with_language("it", || assert_eq!(key_name("KEY_SPACE"), "Spazio"));
    }

    #[test]
    fn layout_signs_are_the_printed_ones() {
        // Only letters and signs are looked up in the layout.
        for name in ["LEFTCTRL", "SPACE", "LEFT", "1", "F5", "KP7", "MUTE"] {
            assert_eq!(us_sign(name), None, "{name}");
        }
        assert_eq!((us_sign("Q"), us_sign("EQUAL")), (Some("Q"), Some("=")));
        let say = |c| printed(c);
        for (c, want) in [('a', "A"), ('ì', "Ì"), ('+', "+"), ('ß', "ß"), ('\'', "'")] {
            assert_eq!(say(c).as_deref(), Some(want), "{c}");
        }
        for c in ['&', '1', ' ', '\u{8}', '\u{7f}'] {
            assert_eq!(say(c), None, "{c:?}");
        }
    }

    #[test]
    fn summary_covers_every_action() {
        let cases = [
            (keys(&["KEY_LEFTCTRL", "KEY_V"]), "Ctrl + V"),
            (
                keys(&["KEY_LEFTSHIFT", "KEY_LEFTALT", "KEY_LEFTMETA", "KEY_F5"]),
                "Shift + Alt + Super + F5",
            ),
            (keys(&["KEY_PAGEUP"]), "PgUp"),
            (keys(&["KEY_PAGEDOWN"]), "PgDn"),
            (
                keys(&["KEY_LEFT", "KEY_UP", "KEY_RIGHT", "KEY_DOWN"]),
                "← + ↑ + → + ↓",
            ),
            (keys(&["KEY_PLAYPAUSE"]), "Play/Pause"),
            (keys(&["KEY_VOLUMEUP"]), "Volume +"),
            (keys(&["KEY_VOLUMEDOWN"]), "Volume −"),
            (keys(&["KEY_PREVIOUSSONG"]), "Previous track"),
            (keys(&["KEY_NEXTSONG"]), "Next track"),
            (keys(&["KEY_MUTE"]), "Mute"),
            (keys(&["KEY_BRIGHTNESSUP"]), "Brightness +"),
            (keys(&["KEY_BRIGHTNESSDOWN"]), "Brightness −"),
            (keys(&["KEY_PRINT"]), "Print screen"),
            (keys(&["KEY_CALC"]), "Calculator"),
            (keys(&["KEY_LEFTALT", "KEY_TAB"]), "Alt + Tab"),
            (
                Action::Command {
                    command: "notify-send hi".into(),
                },
                "Command: notify-send hi",
            ),
            (
                Action::Command {
                    command: "0123456789012345678901234567890123456789".into(),
                },
                "Command: 012345678901234567890123456789…",
            ),
            (
                Action::Command {
                    command: "àèìòùàèìòùàèìòùàèìòùàèìòùàèìòùà".into(), // 31 chars, 2 bytes each
                },
                "Command: àèìòùàèìòùàèìòùàèìòùàèìòùàèìòù…",
            ),
            (
                Action::Scroll {
                    vertical: 3,
                    horizontal: 0,
                },
                "Scroll 3 up",
            ),
            (
                Action::Scroll {
                    vertical: -2,
                    horizontal: 1,
                },
                "Scroll 2 down, 1 right",
            ),
            (Action::Dpi { dpi: 1600 }, "DPI 1600"),
            (
                Action::DpiCycle {
                    values: vec![800, 1600],
                },
                "DPI 800 → 1600",
            ),
            (Action::SmartshiftToggle, "Toggle SmartShift"),
            (Action::Host { host: 2 }, "Channel 2"),
            (
                Action::Sequence {
                    steps: vec![
                        Step {
                            delay_ms: 0,
                            action: Action::Pan,
                        };
                        3
                    ],
                },
                "Sequence · 3 steps",
            ),
            (
                Action::Sequence {
                    steps: vec![Step {
                        delay_ms: 0,
                        action: Action::Pan,
                    }],
                },
                "Sequence · 1 step",
            ),
            (gestures(Some(Preset::Media), 0), "Media"),
            (gestures(Some(Preset::DesktopNav), 0), "Desktop navigation"),
            (gestures(Some(Preset::AppNav), 0), "App navigation"),
            (gestures(Some(Preset::Zoom), 0), "Zoom"),
            (gestures(None, 5), "Gestures · 5 actions"),
            (gestures(None, 2), "Gestures · 2 actions"),
            (Action::Pan, "Pan"),
            (Action::Zoom, "Continuous zoom"),
            (Action::Default, "Default"),
        ];
        for (action, want) in cases {
            assert_eq!(action_summary(&action), want, "{action:?}");
        }
    }

    #[test]
    fn scrolling_names_every_direction() {
        let say = |vertical, horizontal| {
            action_summary(&Action::Scroll {
                vertical,
                horizontal,
            })
        };
        let all = [
            (1, 0),
            (-2, 0),
            (0, 3),
            (0, -4),
            (5, 6),
            (7, -8),
            (-9, 1),
            (-2, -3),
        ];
        assert_eq!(
            all.map(|(v, h)| say(v, h)),
            [
                "Scroll 1 up",
                "Scroll 2 down",
                "Scroll 3 right",
                "Scroll 4 left",
                "Scroll 5 up, 6 right",
                "Scroll 7 up, 8 left",
                "Scroll 9 down, 1 right",
                "Scroll 2 down, 3 left",
            ]
        );
        with_language("it", || {
            assert_eq!(say(-2, 1), "Scorri 2 giù, 1 destra");
            assert_eq!(action_summary(&gestures(None, 1)), "Gesti · 1 azione");
            assert_eq!(action_summary(&gestures(None, 2)), "Gesti · 2 azioni");
        });
    }

    #[test]
    fn a_command_is_shown_as_it_is() {
        let command = "echo {command} {n}".to_string();
        assert_eq!(
            action_summary(&Action::Command { command }),
            "Command: echo {command} {n}"
        );
    }
}
