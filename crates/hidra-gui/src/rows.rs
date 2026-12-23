//! What the Buttons page lists: one row per control, with its current action and whether it
//! can be edited. Pure: built from the daemon's view and the device descriptor.

use crate::summary::action_summary;
use hidra_config::lang::{tr, tr_device, trf};
use hidra_config::{Action, ControlRef, ControlView, Descriptor, DeviceView, parse_cid};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Button,
    Gestures,
    /// Wheel and thumb wheel: configured on the Pointer page.
    Pointer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Editable,
    /// The daemon never diverts it (left and right click).
    Fixed,
    /// Offline, capabilities unknown, or not divertable on this device.
    ReadOnly,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub control: ControlRef,
    pub label: String,
    pub summary: String,
    pub kind: Kind,
    pub access: Access,
    /// Hotspot centre as a fraction of the picture; `None` in the plain list.
    pub pos: Option<(f32, f32)>,
}

pub fn format_cid(cid: u16) -> String {
    format!("0x{cid:04X}")
}

/// Left and right click are never diverted, whatever a descriptor says.
fn is_click(cid: u16) -> bool {
    matches!(cid, 0x50 | 0x51)
}

/// A non-virtual control the user can bind.
fn bindable(c: &ControlView) -> bool {
    c.divertable && !c.virtual_
}

/// True when the page can only show values: offline, or capabilities not read yet.
pub fn read_only(view: &DeviceView) -> bool {
    !view.online || view.caps.is_none()
}

fn bindings(view: &DeviceView) -> BTreeMap<u16, &Action> {
    view.settings
        .buttons
        .iter()
        .filter_map(|(k, a)| Some((parse_cid(k)?, a)))
        .collect()
}

/// A descriptor naming a CID the device does not have is not trusted (it is another model).
pub fn descriptor_fits(view: &DeviceView, d: &Descriptor) -> bool {
    let Some(caps) = &view.caps else { return true };
    d.controls.iter().all(|c| match c.control {
        ControlRef::Cid(cid) => caps.controls.iter().any(|k| k.cid == cid),
        _ => true,
    })
}

pub fn build_rows(view: &DeviceView, desc: Option<&Descriptor>) -> Vec<Row> {
    match desc.filter(|d| descriptor_fits(view, d)) {
        Some(d) => descriptor_rows(view, d),
        None => plain_rows(view),
    }
}

fn thumbwheel_summary(view: &DeviceView, default: &str) -> String {
    let parts: Vec<String> = view
        .settings
        .thumbwheel
        .iter()
        .flat_map(|t| [&t.left, &t.right])
        .flatten()
        .map(action_summary)
        .collect();
    if parts.is_empty() {
        default.into()
    } else {
        parts.join(" / ")
    }
}

fn descriptor_rows(view: &DeviceView, d: &Descriptor) -> Vec<Row> {
    let bound = bindings(view);
    let locked = read_only(view);
    let mut rows: Vec<Row> =
        d.controls
            .iter()
            .map(|c| {
                let (summary, access, kind) = match c.control {
                    ControlRef::Cid(cid) => {
                        let summary = match bound.get(&cid) {
                            Some(Action::Default) | None => tr_device(&c.default).to_string(),
                            Some(a) => action_summary(a),
                        };
                        let divertable = view.caps.as_ref().is_none_or(|k| {
                            k.controls.iter().any(|v| v.cid == cid && v.divertable)
                        });
                        let access = if !c.remap || is_click(cid) {
                            Access::Fixed
                        } else if locked || !divertable {
                            Access::ReadOnly
                        } else {
                            Access::Editable
                        };
                        let kind = if c.gestures {
                            Kind::Gestures
                        } else {
                            Kind::Button
                        };
                        (summary, access, kind)
                    }
                    ControlRef::Wheel => (
                        tr_device(&c.default).to_string(),
                        Access::Editable,
                        Kind::Pointer,
                    ),
                    ControlRef::ThumbWheel => (
                        thumbwheel_summary(view, tr_device(&c.default)),
                        Access::Editable,
                        Kind::Pointer,
                    ),
                };
                Row {
                    control: c.control,
                    label: tr_device(&c.label).to_string(),
                    summary,
                    kind,
                    access,
                    pos: Some((c.x, c.y)),
                }
            })
            .collect();
    // Buttons the descriptor does not know still get a row, but no hotspot.
    let known: Vec<u16> = d
        .controls
        .iter()
        .filter_map(|c| match c.control {
            ControlRef::Cid(cid) => Some(cid),
            _ => None,
        })
        .collect();
    let extra = view.caps.iter().flat_map(|k| &k.controls);
    rows.extend(
        extra
            .filter(|c| bindable(c) && !known.contains(&c.cid))
            .map(|c| plain_row(view, &bound, c.cid)),
    );
    rows
}

fn plain_row(view: &DeviceView, bound: &BTreeMap<u16, &Action>, cid: u16) -> Row {
    let action = bound.get(&cid).copied();
    let is_gestures = matches!(action, Some(Action::Gestures(_)));
    Row {
        control: ControlRef::Cid(cid),
        label: trf("Button {id}", &[("id", &format_cid(cid))]),
        summary: action.map_or_else(|| tr("Default").into(), action_summary),
        kind: if is_gestures {
            Kind::Gestures
        } else {
            Kind::Button
        },
        access: if is_click(cid) {
            Access::Fixed
        } else if read_only(view) {
            Access::ReadOnly
        } else {
            Access::Editable
        },
        pos: None,
    }
}

/// No descriptor: every bindable control the device reports (or, with unknown
/// capabilities, every bound one), labelled by its id.
fn plain_rows(view: &DeviceView) -> Vec<Row> {
    let bound = bindings(view);
    let mut cids: Vec<u16> = match &view.caps {
        Some(caps) => caps
            .controls
            .iter()
            .filter(|c| bindable(c))
            .map(|c| c.cid)
            .collect(),
        None => bound.keys().copied().collect(),
    };
    cids.sort_unstable();
    cids.into_iter()
        .map(|cid| plain_row(view, &bound, cid))
        .collect()
}

/// The `settings.buttons` keys, as the daemon sent them, of every editable button that is
/// bound to something other than its default.
pub fn resettable_keys(view: &DeviceView, rows: &[Row]) -> Vec<String> {
    let editable = |cid: u16| {
        rows.iter().any(|r| {
            r.control == ControlRef::Cid(cid)
                && r.access == Access::Editable
                && r.kind != Kind::Pointer
        })
    };
    view.settings
        .buttons
        .iter()
        .filter(|(k, a)| **a != Action::Default && parse_cid(k).is_some_and(editable))
        .map(|(k, _)| k.clone())
        .collect()
}

/// The buttons of `rows` the user can bind, by control id.
pub fn editable_buttons(rows: &[Row]) -> Vec<u16> {
    rows.iter()
        .filter(|r| r.access == Access::Editable && r.kind != Kind::Pointer)
        .filter_map(|r| match r.control {
            ControlRef::Cid(cid) => Some(cid),
            _ => None,
        })
        .collect()
}

/// Partial settings that put each of `keys` back to its factory behaviour.
pub fn reset_overlay(keys: &[String]) -> Value {
    let buttons: serde_json::Map<String, Value> = keys
        .iter()
        .map(|k| (k.clone(), json!({"type": "default"})))
        .collect();
    json!({ "buttons": buttons })
}

/// The `settings.buttons` key for `cid`: the spelling the daemon already holds (it merges
/// by raw string and `0xc3` and `0x00C3` would collide), else the canonical one.
pub fn button_key(view: &DeviceView, cid: u16) -> String {
    view.settings
        .buttons
        .keys()
        .find(|k| parse_cid(k) == Some(cid))
        .cloned()
        .unwrap_or_else(|| format_cid(cid))
}

/// Partial settings that bind the button saved under `key` (see `button_key`).
pub fn button_overlay(key: &str, action: &Action) -> Value {
    json!({ "buttons": { key: action } })
}

/// What the button does now: its binding, or `Default` when unbound.
pub fn button_action(view: &DeviceView, cid: u16) -> Action {
    bindings(view)
        .get(&cid)
        .map_or(Action::Default, |a| (*a).clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::parse_device;
    use hidra_config::parse_descriptor;
    use std::path::PathBuf;

    const DEVICE: &str = include_str!("../tests/fixtures/device.json");

    fn mx_dir() -> PathBuf {
        PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../devices/mx-master-3s"
        ))
    }

    fn descriptor() -> Descriptor {
        let text = std::fs::read_to_string(mx_dir().join("device.toml")).unwrap();
        parse_descriptor(&mx_dir(), &text).unwrap()
    }

    fn row(rows: &[Row], c: ControlRef) -> &Row {
        rows.iter().find(|r| r.control == c).unwrap()
    }

    #[test]
    fn real_device_gets_the_picture_layout() {
        let view = parse_device(DEVICE).unwrap();
        let rows = build_rows(&view, Some(&descriptor()));
        // The virtual control 0xD7 in caps must not push it to the plain list.
        assert_eq!(rows.len(), 9);
        assert!(rows.iter().all(|r| r.pos.is_some()));
        let left = row(&rows, ControlRef::Cid(0x50));
        assert_eq!(
            (left.access, left.summary.as_str()),
            (Access::Fixed, "Left click")
        );
        let middle = row(&rows, ControlRef::Cid(0x52));
        assert_eq!(middle.summary, "Middle click"); // bound to Default
        assert_eq!(middle.access, Access::Editable);
        assert_eq!(row(&rows, ControlRef::Cid(0x53)).summary, "Alt + ←");
        let g = row(&rows, ControlRef::Cid(0xC3));
        assert_eq!(
            (g.kind, g.summary.as_str()),
            (Kind::Gestures, "Gestures · 5 actions")
        );
        let thumb = row(&rows, ControlRef::ThumbWheel);
        assert_eq!(thumb.summary, "Volume − / Volume +");
        assert_eq!(thumb.kind, Kind::Pointer);
        assert_eq!(row(&rows, ControlRef::Wheel).summary, "Vertical scrolling");
    }

    #[test]
    fn clicks_are_fixed_even_if_the_descriptor_says_remap() {
        let view = parse_device(DEVICE).unwrap();
        let mut d = descriptor();
        for c in &mut d.controls {
            c.remap = true;
        }
        let rows = build_rows(&view, Some(&d));
        for cid in [0x50, 0x51] {
            assert_eq!(row(&rows, ControlRef::Cid(cid)).access, Access::Fixed);
        }
    }

    #[test]
    fn without_descriptor_lists_bindable_controls() {
        let view = parse_device(DEVICE).unwrap();
        let rows = build_rows(&view, None);
        let cids: Vec<_> = rows.iter().map(|r| r.control).collect();
        let want = [0x52, 0x53, 0x56, 0xC3, 0xC4].map(ControlRef::Cid);
        assert_eq!(cids, want);
        assert_eq!(rows[0].label, "Button 0x0052");
        assert_eq!(rows[3].kind, Kind::Gestures);
        assert!(rows.iter().all(|r| r.pos.is_none()));
    }

    #[test]
    fn descriptor_naming_a_missing_control_falls_back() {
        let mut view = parse_device(DEVICE).unwrap();
        view.caps
            .as_mut()
            .unwrap()
            .controls
            .retain(|c| c.cid != 0x56);
        let rows = build_rows(&view, Some(&descriptor()));
        assert!(rows.iter().all(|r| r.pos.is_none()));
        assert_eq!(rows.len(), 4);
    }

    #[test]
    fn unknown_extra_button_is_listed_without_hotspot() {
        let mut view = parse_device(DEVICE).unwrap();
        view.caps.as_mut().unwrap().controls.push(ControlView {
            cid: 0x00FD,
            divertable: true,
            raw_xy: false,
            virtual_: false,
        });
        let rows = build_rows(&view, Some(&descriptor()));
        assert_eq!(rows.len(), 10);
        let extra = row(&rows, ControlRef::Cid(0xFD));
        assert_eq!((extra.pos, extra.label.as_str()), (None, "Button 0x00FD"));
    }

    #[test]
    fn offline_or_unknown_caps_is_read_only() {
        for tweak in [0, 1] {
            let mut view = parse_device(DEVICE).unwrap();
            match tweak {
                0 => view.online = false,
                _ => view.caps = None,
            }
            for desc in [Some(descriptor()), None] {
                let rows = build_rows(&view, desc.as_ref());
                assert!(!rows.is_empty());
                for r in rows.iter().filter(|r| r.kind != Kind::Pointer) {
                    assert_ne!(r.access, Access::Editable, "{}", r.label);
                }
                assert!(resettable_keys(&view, &rows).is_empty());
            }
        }
    }

    #[test]
    fn reset_touches_only_bound_editable_buttons() {
        let view = parse_device(DEVICE).unwrap();
        let rows = build_rows(&view, Some(&descriptor()));
        // 0x0052 is already default; the thumb wheel is not a button.
        let keys = resettable_keys(&view, &rows);
        assert_eq!(keys, ["0x0053", "0x0056", "0x00C3", "0x00C4"]);
        assert_eq!(
            reset_overlay(&keys),
            json!({"buttons": {
                "0x0053": {"type": "default"}, "0x0056": {"type": "default"},
                "0x00C3": {"type": "default"}, "0x00C4": {"type": "default"},
            }})
        );
    }

    #[test]
    fn overlay_binds_one_button() {
        let keys = Action::Keys {
            keys: vec!["KEY_LEFTCTRL".into(), "KEY_V".into()],
        };
        assert_eq!(
            button_overlay("0x00C3", &keys),
            json!({"buttons": {"0x00C3": {"type": "keys", "keys": ["KEY_LEFTCTRL", "KEY_V"]}}})
        );
        assert_eq!(
            button_overlay("0x0056", &Action::Default),
            json!({"buttons": {"0x0056": {"type": "default"}}})
        );
        assert_eq!(
            button_overlay(
                "0x0052",
                &Action::Scroll {
                    vertical: -2,
                    horizontal: 0
                }
            ),
            json!({"buttons": {"0x0052": {"type": "scroll", "vertical": -2, "horizontal": 0}}})
        );
        let host = button_overlay("0x0053", &Action::Host { host: 2 });
        assert_eq!(
            host["buttons"]["0x0053"],
            json!({"type": "host", "host": 2})
        );
    }

    #[test]
    fn button_key_reuses_the_saved_spelling() {
        let mut view = parse_device(DEVICE).unwrap();
        view.settings.buttons.clear();
        assert_eq!(button_key(&view, 0xC3), "0x00C3");
        for saved in ["0xc3", "0X00c3", "0x0c3"] {
            view.settings.buttons.clear();
            view.settings.buttons.insert(saved.into(), Action::Pan);
            // Same key out: the daemon's merge replaces it (no duplicate), and
            // Default removes it instead of being a no-op under another spelling.
            assert_eq!(button_key(&view, 0xC3), saved);
            assert_eq!(
                button_overlay(&button_key(&view, 0xC3), &Action::Default),
                json!({"buttons": {saved: {"type": "default"}}})
            );
            assert_eq!(button_key(&view, 0xC4), "0x00C4");
        }
    }

    #[test]
    fn unbound_button_is_default() {
        let mut view = parse_device(DEVICE).unwrap();
        view.settings.buttons.clear();
        assert_eq!(button_action(&view, 0xC3), Action::Default);
        let a = Action::Pan;
        view.settings.buttons.insert("0x00C3".into(), a.clone());
        assert_eq!(button_action(&view, 0xC3), a);
        assert_eq!(button_action(&view, 0xC4), Action::Default);
    }

    #[test]
    fn cid_keys_round_trip() {
        assert_eq!(format_cid(0xC3), "0x00C3");
        assert_eq!(parse_cid("0X00c3"), Some(0xC3));
        assert_eq!(parse_cid("00C3"), None);
        assert_eq!(parse_cid("0x"), None);
        assert_eq!(parse_cid("0x+1"), None);
    }
}
