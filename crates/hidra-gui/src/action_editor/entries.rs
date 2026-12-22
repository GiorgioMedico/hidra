//! What the action list offers: sections of rows, which row is the current action, and the
//! search. Pure; the panel draws it.

use super::{Category, EditorCtx};
use crate::keys::{MEDIA_KEYS, layout_key};
use crate::summary::{action_summary, key_name};
use hidra_config::Action;
use hidra_config::lang::{Text, tr, txt};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Section {
    Suggested,
    Media,
    Mouse,
    Advanced,
}

impl Section {
    pub const ALL: [Section; 4] = [
        Section::Suggested,
        Section::Media,
        Section::Mouse,
        Section::Advanced,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Section::Suggested => tr("Suggested"),
            Section::Media => tr("Media and system"),
            Section::Mouse => tr("Mouse"),
            Section::Advanced => tr("Advanced"),
        }
    }
}

/// What a row does when activated.
#[derive(Clone, PartialEq, Debug)]
pub enum Choice {
    /// Applies at once.
    Apply(Action),
    /// Opens a sub-page where the value is set up.
    Open(Category),
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub section: Section,
    pub label: String,
    /// The key combination of a suggestion, shown beside the label.
    pub detail: String,
    keywords: &'static str,
    pub choice: Choice,
}

/// Label and combination of each suggestion, in the order shown. The letters are those the
/// programs listen to; the key that types one depends on the layout.
const COMBOS: [(Text, &[&str]); 9] = [
    (txt("Copy"), &["KEY_LEFTCTRL", "KEY_C"]),
    (txt("Paste"), &["KEY_LEFTCTRL", "KEY_V"]),
    (txt("Cut"), &["KEY_LEFTCTRL", "KEY_X"]),
    (txt("Undo"), &["KEY_LEFTCTRL", "KEY_Z"]),
    (txt("Redo"), &["KEY_LEFTCTRL", "KEY_Y"]),
    (txt("Select all"), &["KEY_LEFTCTRL", "KEY_A"]),
    (txt("Find"), &["KEY_LEFTCTRL", "KEY_F"]),
    (txt("New tab"), &["KEY_LEFTCTRL", "KEY_T"]),
    (txt("Close tab"), &["KEY_LEFTCTRL", "KEY_W"]),
];

fn keys(names: &[&str]) -> Action {
    Action::Keys {
        keys: names.iter().map(|k| (*k).to_string()).collect(),
    }
}

/// The "Suggested" rows: `Default` where the daemon accepts it, then the common
/// shortcuts, with the keys `key_of` gives for those of a US keyboard.
fn suggested(ctx: &EditorCtx, key_of: impl Fn(&str) -> String) -> Vec<(String, Action)> {
    let default = ctx
        .allow_default
        .then(|| (tr("Default").to_string(), Action::Default));
    let combos = COMBOS.iter().map(|(label, names)| {
        let keys = names.iter().map(|k| key_of(k)).collect();
        (label.tr().to_string(), Action::Keys { keys })
    });
    default.into_iter().chain(combos).collect()
}

/// True for a single key of the "Media and system" section.
pub fn is_media(keys: &[String]) -> bool {
    matches!(keys, [k] if MEDIA_KEYS.contains(&k.as_str()))
}

fn entry(section: Section, label: &str, keywords: &'static str, choice: Choice) -> Entry {
    Entry {
        section,
        label: label.into(),
        detail: String::new(),
        keywords,
        choice,
    }
}

/// Every row the context allows, in display order.
pub fn entries(ctx: &EditorCtx) -> Vec<Entry> {
    entries_with(ctx, layout_key)
}

fn entries_with(ctx: &EditorCtx, key_of: impl Fn(&str) -> String) -> Vec<Entry> {
    let mut out: Vec<Entry> = suggested(ctx, key_of)
        .into_iter()
        .map(|(label, action)| Entry {
            detail: if action == Action::Default {
                String::new()
            } else {
                action_summary(&action)
            },
            keywords: if action == Action::Default {
                tr("restore original factory")
            } else {
                ""
            },
            ..entry(Section::Suggested, &label, "", Choice::Apply(action))
        })
        .collect();
    out.extend(MEDIA_KEYS.iter().map(|k| {
        let action = keys(&[k]);
        entry(
            Section::Media,
            &key_name(k),
            tr("media system"),
            Choice::Apply(action),
        )
    }));
    out.push(entry(
        Section::Mouse,
        tr("Toggle SmartShift"),
        tr("wheel free ratchet"),
        Choice::Apply(Action::SmartshiftToggle),
    ));
    let mut opens = vec![
        (Section::Mouse, Category::Scroll, tr("wheel scroll"), true),
        (
            Section::Mouse,
            Category::Dpi,
            tr("speed pointer sensitivity"),
            true,
        ),
        (
            Section::Mouse,
            Category::Host,
            tr("channel device bluetooth"),
            ctx.hosts.is_some_and(|h| h >= 1),
        ),
        (
            Section::Advanced,
            Category::Keys,
            tr("shortcut keyboard ctrl alt"),
            true,
        ),
        (
            Section::Advanced,
            Category::Command,
            tr("terminal shell script program"),
            true,
        ),
        (
            Section::Advanced,
            Category::Sequence,
            tr("macro steps"),
            ctx.allow_sequence,
        ),
    ];
    opens.retain(|(.., offered)| *offered);
    out.extend(
        opens
            .into_iter()
            .map(|(section, cat, words, _)| entry(section, cat.label(), words, Choice::Open(cat))),
    );
    out.sort_by_key(|e| Section::ALL.iter().position(|s| *s == e.section));
    out
}

/// The row `action` is: a suggestion or media key by exact match, otherwise the row of the
/// sub-page that edits it. Gestures, pan and zoom are none of them.
pub fn current_entry(entries: &[Entry], action: &Action) -> Option<usize> {
    let exact = entries
        .iter()
        .position(|e| matches!(&e.choice, Choice::Apply(a) if a == action));
    let sub = match action {
        Action::Keys { keys } if !keys.is_empty() => Category::Keys,
        Action::Command { .. } => Category::Command,
        Action::Scroll { .. } => Category::Scroll,
        Action::Dpi { .. } | Action::DpiCycle { .. } => Category::Dpi,
        Action::Host { .. } => Category::Host,
        Action::Sequence { .. } => Category::Sequence,
        _ => return exact,
    };
    exact.or_else(|| entries.iter().position(|e| e.choice == Choice::Open(sub)))
}

/// Case-insensitive match of `query` on the label and the keywords.
pub fn matches(e: &Entry, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    format!("{} {} {}", e.label, e.detail, e.keywords)
        .to_lowercase()
        .contains(&q)
}

/// The sections that still have a row for `query`, each with the indices of its rows.
pub fn visible_sections(entries: &[Entry], query: &str) -> Vec<(Section, Vec<usize>)> {
    Section::ALL
        .iter()
        .filter_map(|s| {
            let rows: Vec<usize> = (0..entries.len())
                .filter(|&i| entries[i].section == *s && matches(&entries[i], query))
                .collect();
            (!rows.is_empty()).then_some((*s, rows))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(hosts: Option<u8>, allow_sequence: bool, allow_default: bool) -> EditorCtx {
        EditorCtx {
            dpi: None,
            dpi_now: None,
            hosts,
            allow_sequence,
            allow_default,
        }
    }

    fn all() -> Vec<Entry> {
        entries(&ctx(Some(3), true, true))
    }

    fn label_of(entries: &[Entry], action: &Action) -> Option<String> {
        current_entry(entries, action).map(|i| entries[i].label.clone())
    }

    #[test]
    fn suggestions_follow_the_context() {
        let with = suggested(&ctx(None, true, true), str::to_string);
        assert_eq!(with.len(), 10);
        assert_eq!(with[0], ("Default".to_string(), Action::Default));
        assert_eq!(with[1].0, "Copy");
        assert_eq!(with[1].1, keys(&["KEY_LEFTCTRL", "KEY_C"]));
        let without = suggested(&ctx(None, true, false), str::to_string);
        assert_eq!(without.len(), 9);
        assert!(without.iter().all(|(_, a)| *a != Action::Default));
    }

    /// Keys of a French keyboard, from the xkb data of `fr`.
    fn azerty(us: &str) -> String {
        let key = match us {
            "KEY_A" => "KEY_Q",
            "KEY_Z" => "KEY_W",
            "KEY_W" => "KEY_Z",
            same => same,
        };
        key.into()
    }

    #[test]
    fn suggestions_are_the_keys_of_the_layout() {
        let rows = entries_with(&ctx(None, true, true), azerty);
        for (label, key) in [
            ("Copy", "KEY_C"),
            ("Undo", "KEY_W"),
            ("Select all", "KEY_Q"),
            ("Close tab", "KEY_Z"),
        ] {
            let saved = keys(&["KEY_LEFTCTRL", key]);
            assert_eq!(label_of(&rows, &saved).as_deref(), Some(label), "{key}");
        }
        // Saved from the US keys, it is another combination there, and says so.
        let old = keys(&["KEY_LEFTCTRL", "KEY_A"]);
        assert_eq!(label_of(&rows, &old).as_deref(), Some("Key combination"));
    }

    #[test]
    fn rows_follow_the_daemon_rules() {
        let labels = |e: &[Entry]| e.iter().map(|e| e.label.clone()).collect::<Vec<_>>();
        assert!(labels(&all()).contains(&"Sequence".to_string()));
        assert!(labels(&all()).contains(&"Easy-Switch".to_string()));
        let step = entries(&ctx(None, false, false));
        let step = labels(&step);
        for hidden in ["Sequence", "Easy-Switch", "Default"] {
            assert!(!step.contains(&hidden.to_string()), "{hidden}");
        }
        let zero = labels(&entries(&ctx(Some(0), true, true)));
        assert!(!zero.contains(&"Easy-Switch".to_string()));
        // Sections come out in order.
        let order: Vec<Section> = all().iter().map(|e| e.section).collect();
        assert!(order.windows(2).all(|w| {
            Section::ALL.iter().position(|s| *s == w[0])
                <= Section::ALL.iter().position(|s| *s == w[1])
        }));
    }

    #[test]
    fn the_current_row_is_found() {
        let e = all();
        assert_eq!(
            label_of(&e, &keys(&["KEY_LEFTCTRL", "KEY_C"])).as_deref(),
            Some("Copy")
        );
        assert_eq!(label_of(&e, &keys(&["KEY_MUTE"])).as_deref(), Some("Mute"));
        assert_eq!(
            label_of(&e, &keys(&["KEY_LEFTCTRL", "KEY_LEFTALT", "KEY_K"])).as_deref(),
            Some("Key combination")
        );
        assert_eq!(label_of(&e, &Action::Default).as_deref(), Some("Default"));
        assert_eq!(
            label_of(&e, &Action::SmartshiftToggle).as_deref(),
            Some("Toggle SmartShift")
        );
        assert_eq!(
            label_of(
                &e,
                &Action::Command {
                    command: "x".into()
                }
            )
            .as_deref(),
            Some("Command")
        );
        assert_eq!(
            label_of(
                &e,
                &Action::Scroll {
                    vertical: 1,
                    horizontal: 0
                }
            )
            .as_deref(),
            Some("Scrolling")
        );
        assert_eq!(
            label_of(
                &e,
                &Action::DpiCycle {
                    values: vec![800, 1600]
                }
            )
            .as_deref(),
            Some("DPI")
        );
        assert_eq!(
            label_of(&e, &Action::Host { host: 2 }).as_deref(),
            Some("Easy-Switch")
        );
        assert_eq!(
            label_of(&e, &Action::Sequence { steps: vec![] }).as_deref(),
            Some("Sequence")
        );
    }

    #[test]
    fn actions_with_no_row_have_none() {
        let e = all();
        for a in [
            Action::Pan,
            Action::Zoom,
            Action::Gestures(hidra_config::Gestures::default()),
            keys(&[]),
        ] {
            assert_eq!(current_entry(&e, &a), None, "{a:?}");
        }
        // Where `Default` is not offered, no row is checked for it.
        let step = entries(&ctx(None, false, false));
        assert_eq!(current_entry(&step, &Action::Default), None);
    }

    #[test]
    fn search_filters_rows_and_sections() {
        let e = all();
        let found = |q: &str| -> Vec<String> {
            visible_sections(&e, q)
                .iter()
                .flat_map(|(_, rows)| rows.iter().map(|&i| e[i].label.clone()))
                .collect()
        };
        assert_eq!(found("").len(), e.len());
        assert_eq!(found("VOLUME"), ["Volume +", "Volume −"]);
        assert_eq!(found("ctrl + c"), ["Copy"]);
        assert!(found("shortcut").contains(&"Key combination".to_string()));
        assert!(found("zzzz").is_empty());
        let sections: Vec<Section> = visible_sections(&e, "volume")
            .iter()
            .map(|(s, _)| *s)
            .collect();
        assert_eq!(sections, [Section::Media]);
    }
}
