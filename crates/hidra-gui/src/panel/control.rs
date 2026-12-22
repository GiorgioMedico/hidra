//! What the panel changes: one button, or one side of the thumb wheel. Pure: the overlay
//! is built from the daemon's current view when the user chooses, so a change made in the
//! meantime (another switch, a slider) is kept, and an undo restores only this control.

use crate::pointer::{Side, defaults_of, thumb_cfg, thumb_overlay, with_side};
use crate::rows::{button_action, button_key, button_overlay};
use hidra_config::lang::trf;
use hidra_config::{Action, DeviceView};
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Control {
    Button(u16),
    ThumbSide(Side),
}

impl Control {
    /// What it does now; `Default` when unbound.
    pub fn current(self, view: &DeviceView) -> Action {
        match self {
            Control::Button(cid) => button_action(view, cid),
            Control::ThumbSide(side) => {
                let cfg = thumb_cfg(view, &defaults_of(view));
                match side {
                    Side::Left => cfg.left,
                    Side::Right => cfg.right,
                }
                .unwrap_or(Action::Default)
            }
        }
    }

    /// The partial settings that make `action` what it does. A button goes out under the
    /// key the daemon saved it with; a thumb wheel side goes with the rest of the thumb wheel
    /// (the daemon replaces that object), `Default` leaving the side unbound.
    pub fn overlay(self, view: &DeviceView, action: &Action) -> Value {
        match self {
            Control::Button(cid) => button_overlay(&button_key(view, cid), action),
            Control::ThumbSide(side) => {
                let cfg = thumb_cfg(view, &defaults_of(view));
                thumb_overlay(&with_side(&cfg, side, action.clone()))
            }
        }
    }

    /// How a toast names the control: a thumb wheel side says which side.
    pub fn toast_label(self, base: &str) -> String {
        match self {
            Control::Button(_) => base.to_string(),
            Control::ThumbSide(Side::Left) => trf("{control} (left)", &[("control", &base)]),
            Control::ThumbSide(Side::Right) => trf("{control} (right)", &[("control", &base)]),
        }
    }

    /// True when sending `action` would change something.
    pub fn changes(self, view: &DeviceView, action: &Action) -> bool {
        self.current(view) != *action
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn view() -> DeviceView {
        crate::client::parse_device(include_str!("../../tests/fixtures/device.json"))
            .expect("fixture parses")
    }

    fn keys(names: &[&str]) -> Action {
        Action::Keys {
            keys: names.iter().map(|k| (*k).to_string()).collect(),
        }
    }

    #[test]
    fn undo_of_an_unbound_button_is_default() {
        let v = view();
        let unbound = Control::Button(0x00D7);
        let before = unbound.current(&v);
        assert_eq!(before, Action::Default);
        assert_eq!(
            unbound.overlay(&v, &before),
            json!({"buttons": {"0x00D7": {"type": "default"}}})
        );
        // Binding it and undoing: the overlay sent back is the one for `default`.
        assert!(unbound.changes(&v, &keys(&["KEY_A"])));
    }

    #[test]
    fn a_toast_names_the_thumb_wheel_side() {
        assert_eq!(
            Control::Button(0x0053).toast_label("Back button"),
            "Back button"
        );
        assert_eq!(
            Control::ThumbSide(Side::Left).toast_label("Thumb wheel"),
            "Thumb wheel (left)"
        );
        assert_eq!(
            Control::ThumbSide(Side::Right).toast_label("Thumb wheel"),
            "Thumb wheel (right)"
        );
    }

    #[test]
    fn choosing_what_is_already_there_changes_nothing() {
        let v = view();
        let back = Control::Button(0x0053);
        assert!(!back.changes(&v, &keys(&["KEY_LEFTALT", "KEY_LEFT"])));
        // An unbound button and `Default` are the same thing.
        assert!(!Control::Button(0x00D7).changes(&v, &Action::Default));
    }

    #[test]
    fn a_button_keeps_the_key_the_daemon_saved_it_under() {
        let mut v = view();
        let a = v
            .settings
            .buttons
            .remove("0x0053")
            .expect("bound in fixture");
        v.settings.buttons.insert("0x53".into(), a);
        let overlay = Control::Button(0x0053).overlay(&v, &keys(&["KEY_X"]));
        assert_eq!(
            overlay,
            json!({"buttons": {"0x53": {"type": "keys", "keys": ["KEY_X"]}}})
        );
    }

    #[test]
    fn a_thumb_side_goes_out_with_the_rest_of_the_thumb_wheel() {
        let mut v = view();
        let tw = v.settings.thumbwheel.as_mut().expect("fixture has one");
        tw.inverted = true; // changed by someone else meanwhile
        let left = Control::ThumbSide(Side::Left);
        let overlay = left.overlay(&v, &keys(&["KEY_A"]));
        let sent = &overlay["thumbwheel"];
        assert_eq!(sent["inverted"], json!(true));
        assert_eq!(sent["interval"], json!(2));
        assert_eq!(sent["left"], json!({"type": "keys", "keys": ["KEY_A"]}));
        assert_eq!(sent["right"]["keys"], json!(["KEY_VOLUMEUP"]));
        // Default unbinds the side.
        let cleared = left.overlay(&v, &Action::Default);
        assert!(cleared["thumbwheel"].get("left").is_none());
        assert!(!left.changes(&view_without_left(&v), &Action::Default));
    }

    fn view_without_left(v: &DeviceView) -> DeviceView {
        let mut v = v.clone();
        if let Some(tw) = v.settings.thumbwheel.as_mut() {
            tw.left = None;
        }
        v
    }
}
