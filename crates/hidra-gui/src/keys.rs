//! Pure helpers of the action editor: key names, combination capture, DPI checks.

use crate::summary::is_sign_key;
use gtk::gdk;
use gtk::prelude::DisplayExtManual;
use hidra_config::lang::{tr, trf};
use hidra_config::{DpiView, KeyRef};
use std::str::FromStr;

/// GTK hardware keycodes are evdev codes plus the X11 offset.
pub const X11_KEYCODE_OFFSET: u32 = 8;
const MIN_CYCLE_VALUES: usize = 2;

/// The keys offered in "Media and system"; labels come from `summary::key_name`.
pub const MEDIA_KEYS: [&str; 10] = [
    "KEY_PLAYPAUSE",
    "KEY_NEXTSONG",
    "KEY_PREVIOUSSONG",
    "KEY_VOLUMEUP",
    "KEY_VOLUMEDOWN",
    "KEY_MUTE",
    "KEY_BRIGHTNESSUP",
    "KEY_BRIGHTNESSDOWN",
    "KEY_PRINT",
    "KEY_CALC",
];

/// The evdev `KEY_*` name of a GTK hardware keycode; `None` for keys without one.
pub fn evdev_name(keycode: u32) -> Option<String> {
    let code = u16::try_from(keycode.checked_sub(X11_KEYCODE_OFFSET)?).ok()?;
    if code == 0 {
        return None; // KEY_RESERVED is a name but not a key
    }
    let name = format!("{:?}", evdev::KeyCode::new(code));
    name.starts_with("KEY_").then_some(name)
}

/// Names libevdev has for keys that the `evdev` crate knows by another one.
const KEY_ALIASES: [(&str, &str); 6] = [
    ("KEY_SCREENLOCK", "KEY_COFFEE"),
    ("KEY_HANGUEL", "KEY_HANGEUL"),
    ("KEY_BRIGHTNESS_ZERO", "KEY_BRIGHTNESS_AUTO"),
    ("KEY_BRIGHTNESS_TOGGLE", "KEY_DISPLAYTOGGLE"),
    ("BTN_MOUSE", "BTN_LEFT"),
    ("BTN_A", "BTN_SOUTH"),
];

/// The evdev name of a key or button another program's file names or numbers; `None` if
/// there is none.
pub fn file_key(key: KeyRef) -> Option<String> {
    let code = match key {
        KeyRef::Name(name) => {
            let alias = KEY_ALIASES.iter().find(|(other, _)| *other == name);
            let name = alias.map_or(name, |(_, known)| known);
            evdev::KeyCode::from_str(name).ok()?.code()
        }
        KeyRef::Code(code) => u16::try_from(code).ok()?,
    };
    if code == 0 {
        return None; // KEY_RESERVED is a name but not a key
    }
    let name = format!("{:?}", evdev::KeyCode::new(code));
    (name.starts_with("KEY_") || name.starts_with("BTN_")).then_some(name)
}

/// The key that types the letter of `us` (`KEY_A`) in the user's layout: an evdev name is a
/// place on the keyboard, and `KEY_A` types "q" on a French one. Any other key is itself.
pub fn layout_key(us: &str) -> String {
    let places = letter(us).and_then(|letter| {
        let key = gdk::Key::from_name(letter)?;
        gdk::Display::default()?.map_keyval(key)
    });
    let places: Vec<_> = places
        .unwrap_or_default()
        .iter()
        .map(|k| (k.keycode(), k.group(), k.level()))
        .collect();
    key_at(us, &places)
}

fn letter(us: &str) -> Option<String> {
    if !gtk::is_initialized_main_thread() {
        return None; // unit tests
    }
    let name = us.strip_prefix("KEY_")?;
    let one = name.len() == 1 && name.chars().all(char::is_alphabetic);
    one.then(|| name.to_lowercase())
}

/// The key typed alone, in the first layout that has one, among the `(keycode, group, level)`
/// where the letter of `us` is; `us` if there is none (only Cyrillic, only Greek).
fn key_at(us: &str, places: &[(u32, i32, i32)]) -> String {
    let mut alone: Vec<_> = places.iter().filter(|(.., level)| *level == 0).collect();
    alone.sort_by_key(|(_, group, _)| *group);
    alone
        .iter()
        .find_map(|(code, ..)| evdev_name(*code).filter(|key| is_sign_key(key)))
        .unwrap_or_else(|| us.into())
}

/// Position of a modifier in the canonical order Ctrl, Shift, Alt, Super.
fn modifier_rank(name: &str) -> Option<usize> {
    match name {
        "KEY_LEFTCTRL" | "KEY_RIGHTCTRL" => Some(0),
        "KEY_LEFTSHIFT" | "KEY_RIGHTSHIFT" => Some(1),
        "KEY_LEFTALT" | "KEY_RIGHTALT" => Some(2),
        "KEY_LEFTMETA" | "KEY_RIGHTMETA" => Some(3),
        _ => None,
    }
}

/// Modifiers first (Ctrl, Shift, Alt, Super), then the other keys in their order;
/// duplicates removed.
pub fn normalise(keys: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(keys.len());
    for k in keys {
        if !out.contains(&k) {
            out.push(k);
        }
    }
    out.sort_by_key(|k| modifier_rank(k).unwrap_or(usize::MAX));
    out
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Pending,
    Done(Vec<String>),
    Cancel,
    Clear,
}

/// The recorder's state machine. Modifiers are collected while held; the combination is
/// committed on the first other key, or on the first modifier release when only
/// modifiers were pressed. Plain Escape cancels and plain Backspace clears.
#[derive(Default)]
pub struct Capture {
    held: Vec<String>,
    seen: Vec<String>,
}

impl Capture {
    pub fn press(&mut self, name: &str) -> Outcome {
        if modifier_rank(name).is_some() {
            if !self.held.iter().any(|k| k == name) {
                self.held.push(name.into());
            }
            if !self.seen.iter().any(|k| k == name) {
                self.seen.push(name.into());
            }
            return Outcome::Pending;
        }
        match (self.held.is_empty(), name) {
            (true, "KEY_ESC") => Outcome::Cancel,
            (true, "KEY_BACKSPACE") => Outcome::Clear,
            _ => {
                let mut all = self.held.clone();
                all.push(name.into());
                Outcome::Done(normalise(all))
            }
        }
    }

    pub fn release(&mut self, name: &str) -> Outcome {
        if modifier_rank(name).is_none() {
            return Outcome::Pending;
        }
        self.held.retain(|k| k != name);
        if self.seen.is_empty() {
            Outcome::Pending
        } else {
            Outcome::Done(normalise(self.seen.clone()))
        }
    }

    /// The modifiers held now, for the live display.
    pub fn shown(&self) -> Vec<String> {
        normalise(self.held.clone())
    }
}

/// False for a range the widgets cannot show (zero step, min above max, empty list).
pub fn dpi_range_usable(range: &DpiView) -> bool {
    match range {
        DpiView::Steps { min, max, step } => *step > 0 && min <= max,
        DpiView::List { list } => !list.is_empty(),
    }
}

/// Step multiples from `min` for a range, membership for a list.
pub fn dpi_valid(dpi: u16, range: &DpiView) -> bool {
    match range {
        DpiView::Steps { min, max, step } => {
            (*min..=*max).contains(&dpi) && (dpi - min).checked_rem(*step) == Some(0)
        }
        DpiView::List { list } => list.contains(&dpi),
    }
}

/// Sorted, de-duplicated cycle values, or the reason they cannot be used.
pub fn validate_cycle(values: &[u16], range: &DpiView) -> Result<Vec<u16>, String> {
    let mut v = values.to_vec();
    v.sort_unstable();
    v.dedup();
    if v.len() < MIN_CYCLE_VALUES {
        return Err(tr("At least two different values are needed").into());
    }
    match v.iter().find(|d| !dpi_valid(**d, range)) {
        Some(bad) => Err(trf(
            "{value} DPI is not a supported value",
            &[("value", bad)],
        )),
        None => Ok(v),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    const STEPS: DpiView = DpiView::Steps {
        min: 200,
        max: 8000,
        step: 50,
    };

    #[test]
    fn a_key_of_another_program_is_named_or_numbered() {
        let name = |n| file_key(KeyRef::Name(n));
        let code = |c| file_key(KeyRef::Code(c));
        assert_eq!(name("KEY_A").as_deref(), Some("KEY_A"));
        assert_eq!(name("BTN_SIDE").as_deref(), Some("BTN_SIDE"));
        assert_eq!(code(30).as_deref(), Some("KEY_A"));
        for nothing in [name("KEY_RESERVED"), name("key_a"), name("A"), code(0)] {
            assert_eq!(nothing, None);
        }
        assert_eq!(code(65_536 + 30), None);
        assert_eq!(code(u32::from(u16::MAX)), None);
    }

    /// The codes are those of `linux/input-event-codes.h`.
    #[test]
    fn a_key_libevdev_calls_otherwise_is_found() {
        for (name, code) in [
            ("KEY_SCREENLOCK", 152),
            ("KEY_HANGUEL", 122),
            ("KEY_BRIGHTNESS_ZERO", 244),
            ("KEY_BRIGHTNESS_TOGGLE", 0x1af),
            ("BTN_MOUSE", 0x110),
            ("BTN_A", 0x130),
        ] {
            let got = file_key(KeyRef::Name(name));
            assert!(got.is_some(), "{name}");
            assert_eq!(got, file_key(KeyRef::Code(code)), "{name}");
        }
    }

    #[test]
    fn evdev_names() {
        assert_eq!(evdev_name(37).as_deref(), Some("KEY_LEFTCTRL"));
        assert_eq!(evdev_name(55).as_deref(), Some("KEY_V"));
        assert_eq!(evdev_name(9).as_deref(), Some("KEY_ESC"));
        assert_eq!(evdev_name(133).as_deref(), Some("KEY_LEFTMETA"));
        assert_eq!(evdev_name(8), None); // code 0 is KEY_RESERVED
        assert_eq!(evdev_name(3), None); // below the X11 offset
        assert_eq!(evdev_name(8 + 0x2ff), None); // no name: Debug prints "unknown key"
        assert_eq!(evdev_name(u32::MAX), None);
    }

    /// Places as GDK gives them, from the xkb data of each layout: keycode, group, level.
    #[test]
    fn letters_are_where_the_layout_has_them() {
        const A: u32 = 38;
        const Q: u32 = 24;
        const Z: u32 = 52;
        const Y: u32 = 29;
        const W: u32 = 25;
        let both = |code| [(code, 0, 0), (code, 0, 1)];
        for (layout, us, code, want) in [
            ("us", "KEY_A", A, "KEY_A"),
            ("us", "KEY_Z", Z, "KEY_Z"),
            ("fr", "KEY_A", Q, "KEY_Q"),
            ("fr", "KEY_Z", W, "KEY_W"),
            ("fr", "KEY_W", Z, "KEY_Z"),
            ("de", "KEY_Z", Y, "KEY_Y"),
            ("de", "KEY_Y", Z, "KEY_Z"),
            ("it", "KEY_A", A, "KEY_A"),
            ("it", "KEY_Z", Z, "KEY_Z"),
        ] {
            assert_eq!(key_at(us, &both(code)), want, "{layout} {us}");
        }
        // Cyrillic has no such letter: a Latin layout beside it says where it is.
        assert_eq!(key_at("KEY_A", &[]), "KEY_A");
        assert_eq!(key_at("KEY_A", &[(Q, 1, 1), (Q, 1, 0)]), "KEY_Q");
        // The first layout wins, wherever its place is in the list.
        assert_eq!(key_at("KEY_A", &[(A, 1, 0), (Q, 0, 0)]), "KEY_Q");
        // A display with codes of its own (Broadway) points at a key that types nothing.
        assert_eq!(key_at("KEY_C", &[(99, 0, 0)]), "KEY_C");
        // Typed only with a modifier, or by a key without a name: not that key.
        assert_eq!(key_at("KEY_A", &[(Q, 0, 2)]), "KEY_A");
        assert_eq!(key_at("KEY_A", &[(3, 0, 0)]), "KEY_A");
    }

    #[test]
    fn media_keys_are_real_names() {
        for name in MEDIA_KEYS {
            assert!(
                name.parse::<evdev::KeyCode>().is_ok_and(|k| k.code() != 0),
                "{name}"
            );
        }
    }

    #[test]
    fn combo_order() {
        let got = normalise(names(&[
            "KEY_V",
            "KEY_LEFTMETA",
            "KEY_LEFTALT",
            "KEY_LEFTSHIFT",
            "KEY_LEFTCTRL",
            "KEY_LEFTCTRL",
            "KEY_V",
        ]));
        assert_eq!(
            got,
            names(&[
                "KEY_LEFTCTRL",
                "KEY_LEFTSHIFT",
                "KEY_LEFTALT",
                "KEY_LEFTMETA",
                "KEY_V"
            ])
        );
        assert_eq!(normalise(vec![]), Vec::<String>::new());
    }

    #[test]
    fn capture_commits_on_the_first_plain_key() {
        let mut c = Capture::default();
        assert_eq!(c.press("KEY_LEFTSHIFT"), Outcome::Pending);
        assert_eq!(c.press("KEY_LEFTCTRL"), Outcome::Pending);
        assert_eq!(c.shown(), names(&["KEY_LEFTCTRL", "KEY_LEFTSHIFT"]));
        assert_eq!(
            c.press("KEY_T"),
            Outcome::Done(names(&["KEY_LEFTCTRL", "KEY_LEFTSHIFT", "KEY_T"]))
        );
    }

    #[test]
    fn capture_commits_modifiers_on_release() {
        let mut c = Capture::default();
        c.press("KEY_LEFTMETA");
        assert_eq!(
            c.release("KEY_LEFTMETA"),
            Outcome::Done(names(&["KEY_LEFTMETA"]))
        );
        // A release of something never pressed (the key that started the recording).
        let mut c = Capture::default();
        assert_eq!(c.release("KEY_LEFTCTRL"), Outcome::Pending);
        assert_eq!(c.release("KEY_ENTER"), Outcome::Pending);
    }

    #[test]
    fn capture_escape_and_backspace() {
        let mut c = Capture::default();
        assert_eq!(c.press("KEY_ESC"), Outcome::Cancel);
        assert_eq!(c.press("KEY_BACKSPACE"), Outcome::Clear);
        // With a modifier held they are ordinary keys.
        c.press("KEY_LEFTCTRL");
        assert_eq!(
            c.press("KEY_BACKSPACE"),
            Outcome::Done(names(&["KEY_LEFTCTRL", "KEY_BACKSPACE"]))
        );
    }

    #[test]
    fn unusable_ranges() {
        assert!(dpi_range_usable(&STEPS));
        let steps = |min, max, step| DpiView::Steps { min, max, step };
        assert!(!dpi_range_usable(&steps(200, 8000, 0)));
        assert!(!dpi_range_usable(&steps(900, 800, 50)));
        assert!(!dpi_range_usable(&DpiView::List { list: vec![] }));
        assert!(dpi_range_usable(&DpiView::List { list: vec![800] }));
    }

    #[test]
    fn dpi_cycle_validation() {
        assert_eq!(
            validate_cycle(&[1600, 800, 1600, 400], &STEPS),
            Ok(vec![400, 800, 1600])
        );
        assert!(validate_cycle(&[800], &STEPS).is_err());
        assert!(validate_cycle(&[800, 800], &STEPS).is_err());
        assert!(validate_cycle(&[], &STEPS).is_err());
        assert!(validate_cycle(&[800, 8050], &STEPS).is_err());
        assert!(validate_cycle(&[100, 800], &STEPS).is_err());
        assert!(validate_cycle(&[800, 825], &STEPS).is_err());
        let list = DpiView::List {
            list: vec![400, 800, 1600],
        };
        assert!(validate_cycle(&[400, 1600], &list).is_ok());
        assert!(validate_cycle(&[400, 1000], &list).is_err());
        let zero_step = DpiView::Steps {
            min: 200,
            max: 400,
            step: 0,
        };
        assert!(validate_cycle(&[200, 300], &zero_step).is_err());
    }
}
