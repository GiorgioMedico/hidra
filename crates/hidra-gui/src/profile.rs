//! Whose settings a page shows and an edit changes: the default profile's, or an application's.
//! Pure, so the rules are tested without a window.
//!
//! An application's edit is fixed to that application when the user makes it. At its turn it
//! is worked out from that application's effective settings in the daemon's view, and goes to
//! `SetAppSettings` for it; if the profile is gone by then the edit is dropped, never sent to
//! the default profile.

use crate::panel::{Edit, Notice, Request};
use crate::rows::{button_action, button_key, button_overlay};
use hidra_config::lang::{Text, txt};
use hidra_config::{DeviceView, Settings};
use serde_json::{Map, Value, json};
use std::borrow::Cow;

/// What gives an application's control back to the default profile's value.
pub const SAME_AS_ALL: Text = txt("Same as all apps");

/// `raw` as `app` sees it: the settings are the effective ones. `None`: it has no profile.
pub fn project(raw: &DeviceView, app: &str) -> Option<DeviceView> {
    raw.apps.contains_key(app).then(|| DeviceView {
        settings: raw.effective(Some(app)),
        ..raw.clone()
    })
}

/// The view an edit for `app` (`None`: the default profile) is worked out from; `None` when
/// that profile is gone.
pub fn view_for<'a>(raw: &'a DeviceView, app: Option<&str>) -> Option<Cow<'a, DeviceView>> {
    match app {
        None => Some(Cow::Borrowed(raw)),
        Some(app) => project(raw, app).map(Cow::Owned),
    }
}

/// A settings request for `app`, or for the default profile.
pub fn request(app: Option<&str>, overlay: Value, notice: Option<Notice>) -> Request {
    match app {
        Some(app) => Request::SetApp(app.to_string(), overlay, notice),
        None => Request::Set(overlay, notice),
    }
}

/// `edit` for `app`: it gets the application's effective settings and its settings request
/// goes to the application. The gesture distance is one per device and goes as it is.
pub fn scoped(app: Option<String>, edit: Edit) -> Edit {
    let Some(app) = app else { return edit };
    Box::new(move |raw| {
        let shown = project(raw, &app)?;
        Some(match edit(&shown)? {
            Request::Set(overlay, notice) => Request::SetApp(app, overlay, notice),
            other => other,
        })
    })
}

/// The fields of `Settings` that go back to the default profile's as one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Dpi,
    Wheel,
    SmartShift,
    ThumbWheel,
}

/// The pointer speed card, the main wheel card and the thumb wheel card.
pub const SPEED: [Field; 1] = [Field::Dpi];
pub const MAIN_WHEEL: [Field; 2] = [Field::Wheel, Field::SmartShift];
pub const THUMB_WHEEL: [Field; 1] = [Field::ThumbWheel];

fn value_of(s: &Settings, field: Field) -> Option<(&'static str, Value)> {
    match field {
        Field::Dpi => s.dpi.map(|v| ("dpi", json!(v))),
        Field::Wheel => s.wheel.as_ref().map(|v| ("wheel", json!(v))),
        Field::SmartShift => s.smartshift.as_ref().map(|v| ("smartshift", json!(v))),
        Field::ThumbWheel => s.thumbwheel.as_ref().map(|v| ("thumbwheel", json!(v))),
    }
}

/// The partial settings that give `fields` of `app` the default profile's values, for those
/// the default profile manages and the application changes. `None` when there is nothing to
/// send: a field only the application manages cannot be given back (an overlay cannot unset).
pub fn inherit_overlay(raw: &DeviceView, app: &str, fields: &[Field]) -> Option<Value> {
    let mine = project(raw, app)?.settings;
    let mut out = Map::new();
    for field in fields {
        let Some((key, want)) = value_of(&raw.settings, *field) else {
            continue;
        };
        if value_of(&mine, *field).is_none_or(|(_, v)| v != want) {
            out.insert(key.to_string(), want);
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// Whether "Same as all apps" has something to do for `fields`.
pub fn can_inherit(raw: &DeviceView, app: &str, fields: &[Field]) -> bool {
    fields
        .iter()
        .any(|f| inherit_overlay(raw, app, &[*f]).is_some())
}

/// An edit that gives `fields` of `app` what the default profile has when its turn comes.
pub fn inherit(app: String, fields: Vec<Field>) -> Edit {
    Box::new(move |raw| {
        let overlay = inherit_overlay(raw, &app, &fields)?;
        Some(Request::SetApp(app, overlay, None))
    })
}

/// The controls among `cids` that `app` binds differently from the default profile.
pub fn differing_buttons(raw: &DeviceView, app: &str, cids: &[u16]) -> Vec<u16> {
    let Some(mine) = project(raw, app) else {
        return Vec::new();
    };
    let differs = |cid: &&u16| button_action(&mine, **cid) != button_action(raw, **cid);
    cids.iter().filter(differs).copied().collect()
}

/// An edit that gives the buttons `cids` of `app` what the default profile has: the action it
/// binds, or `default` where it binds nothing.
pub fn inherit_buttons(app: String, cids: Vec<u16>) -> Edit {
    Box::new(move |raw| {
        let mine = project(raw, &app)?;
        let mut buttons = Map::new();
        for cid in differing_buttons(raw, &app, &cids) {
            let overlay = button_overlay(&button_key(&mine, cid), &button_action(raw, cid));
            buttons.extend(overlay["buttons"].as_object().cloned().unwrap_or_default());
        }
        if buttons.is_empty() {
            return None;
        }
        Some(Request::SetApp(app, json!({ "buttons": buttons }), None))
    })
}

/// The partial settings that give a freshly added profile what `settings` has.
pub fn restore_overlay(settings: &Settings) -> Option<Value> {
    let overlay = serde_json::to_value(settings).ok()?;
    overlay
        .as_object()
        .is_some_and(|o| !o.is_empty())
        .then_some(overlay)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidra_config::{Action, AppProfile, WheelCfg};
    use std::collections::BTreeMap;

    const A: &str = "org.gnome.Terminal.desktop";
    const B: &str = "firefox.desktop";

    fn keys(names: &[&str]) -> Action {
        Action::Keys {
            keys: names.iter().map(|k| (*k).to_string()).collect(),
        }
    }

    /// The fixture with a terminal profile (own DPI, own back button, no thumb wheel
    /// of its own) and an empty browser profile.
    fn raw() -> DeviceView {
        let mut v = crate::client::parse_device(include_str!("../tests/fixtures/device.json"))
            .expect("fixture parses");
        let term = Settings {
            dpi: Some(1600),
            buttons: BTreeMap::from([("0x0053".to_string(), keys(&["KEY_LEFTCTRL", "KEY_B"]))]),
            ..Settings::default()
        };
        v.apps = BTreeMap::from([
            (
                A.to_string(),
                AppProfile {
                    name: "Terminal".into(),
                    settings: term,
                },
            ),
            (B.to_string(), AppProfile::default()),
        ]);
        v
    }

    fn overlay(r: Option<Request>) -> (Option<String>, Value) {
        match r.expect("a request") {
            Request::Set(o, _) => (None, o),
            Request::SetApp(app, o, _) => (Some(app), o),
            Request::Threshold(_) => panic!("a threshold"),
        }
    }

    /// An edit that records what it saw: the DPI of the view it got.
    fn spy(seen: &std::rc::Rc<std::cell::Cell<Option<u16>>>) -> Edit {
        let seen = seen.clone();
        Box::new(move |view| {
            seen.set(view.settings.dpi);
            Some(Request::Set(json!({"dpi": 1}), None))
        })
    }

    #[test]
    fn an_application_sees_its_effective_settings() {
        let shown = project(&raw(), A).unwrap();
        assert_eq!(shown.settings.dpi, Some(1600));
        assert_eq!(
            button_action(&shown, 0x53),
            keys(&["KEY_LEFTCTRL", "KEY_B"])
        );
        // What it does not change is the default profile's.
        assert_eq!(shown.settings.thumbwheel, raw().settings.thumbwheel);
        assert_eq!(project(&raw(), B).unwrap().settings, raw().settings);
        assert!(project(&raw(), "gone.desktop").is_none());
    }

    #[test]
    fn an_edit_is_worked_out_for_the_application_it_was_made_for() {
        let seen = std::rc::Rc::new(std::cell::Cell::new(None));
        // Made for the terminal while the browser may be the one chosen now.
        let edit = scoped(Some(A.into()), spy(&seen));
        let (app, _) = overlay(edit(&raw()));
        assert_eq!(app.as_deref(), Some(A));
        assert_eq!(seen.get(), Some(1600));
        let edit = scoped(Some(B.into()), spy(&seen));
        let (app, _) = overlay(edit(&raw()));
        assert_eq!((app.as_deref(), seen.get()), (Some(B), Some(1000)));
    }

    #[test]
    fn an_edit_for_a_removed_profile_is_dropped_not_sent_to_the_default_one() {
        let seen = std::rc::Rc::new(std::cell::Cell::new(None));
        let edit = scoped(Some(A.into()), spy(&seen));
        let mut gone = raw();
        gone.apps.remove(A);
        assert!(edit(&gone).is_none());
        assert_eq!(seen.get(), None, "the edit was not even worked out");
    }

    #[test]
    fn the_default_profile_is_edited_as_it_was() {
        let seen = std::rc::Rc::new(std::cell::Cell::new(None));
        let (app, _) = overlay(scoped(None, spy(&seen))(&raw()));
        assert_eq!((app, seen.get()), (None, Some(1000)));
    }

    #[test]
    fn the_gesture_distance_stays_one_per_device() {
        let edit: Edit = Box::new(|_| Some(Request::Threshold(80)));
        assert!(matches!(
            scoped(Some(A.into()), edit)(&raw()),
            Some(Request::Threshold(80))
        ));
    }

    #[test]
    fn same_as_all_apps_gives_back_what_the_default_profile_has() {
        let o = inherit_overlay(&raw(), A, &SPEED).unwrap();
        assert_eq!(o, json!({"dpi": 1000}));
        // Nothing to do where the application does not differ.
        assert_eq!(inherit_overlay(&raw(), B, &SPEED), None);
        assert_eq!(inherit_overlay(&raw(), A, &THUMB_WHEEL), None);
        let (app, o) = overlay(inherit(A.into(), SPEED.to_vec())(&raw()));
        assert_eq!((app.as_deref(), o), (Some(A), json!({"dpi": 1000})));
        assert!(
            inherit(A.into(), SPEED.to_vec())(&{
                let mut gone = raw();
                gone.apps.remove(A);
                gone
            })
            .is_none()
        );
    }

    #[test]
    fn a_field_only_the_application_manages_cannot_go_back() {
        let mut v = raw();
        v.settings.dpi = None;
        assert!(!can_inherit(&v, A, &SPEED));
        assert_eq!(inherit_overlay(&v, A, &SPEED), None);
        // The wheel card has two fields: the one that can goes back.
        v.apps.get_mut(A).unwrap().settings.wheel = Some(WheelCfg {
            high_res: true,
            inverted: true,
        });
        v.apps.get_mut(A).unwrap().settings.smartshift = Some(hidra_config::SmartShiftCfg {
            enabled: false,
            threshold: 3,
        });
        let o = inherit_overlay(&v, A, &MAIN_WHEEL).unwrap();
        assert_eq!(
            o,
            json!({"wheel": {"high_res": false, "inverted": false},
                   "smartshift": {"enabled": true, "threshold": 10}})
        );
        v.settings.wheel = None;
        assert_eq!(
            inherit_overlay(&v, A, &MAIN_WHEEL)
                .unwrap()
                .as_object()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn buttons_go_back_to_the_default_profiles_action_or_to_default() {
        let mut v = raw();
        v.apps.get_mut(A).unwrap().settings.buttons.insert(
            "0x0056".into(),
            Action::Default, // factory behaviour in this app
        );
        v.apps.get_mut(A).unwrap().settings.buttons.insert(
            "0x00D7".into(),
            keys(&["KEY_A"]), // the default profile binds nothing here
        );
        let cids = [0x53, 0x56, 0x52, 0xD7];
        assert_eq!(differing_buttons(&v, A, &cids), [0x53, 0x56, 0xD7]);
        let (app, o) = overlay(inherit_buttons(A.into(), cids.to_vec())(&v));
        assert_eq!(app.as_deref(), Some(A));
        assert_eq!(
            o,
            json!({"buttons": {
                "0x0053": {"type": "keys", "keys": ["KEY_LEFTALT", "KEY_LEFT"]},
                "0x0056": {"type": "keys", "keys": ["KEY_LEFTALT", "KEY_RIGHT"]},
                "0x00D7": {"type": "default"},
            }})
        );
        assert!(inherit_buttons(B.into(), cids.to_vec())(&v).is_none());
    }

    #[test]
    fn a_profile_comes_back_with_what_it_had() {
        let had = raw().apps[A].settings.clone();
        let o = restore_overlay(&had).unwrap();
        assert_eq!(o["dpi"], json!(1600));
        assert_eq!(
            o["buttons"]["0x0053"]["keys"],
            json!(["KEY_LEFTCTRL", "KEY_B"])
        );
        assert!(o.get("wheel").is_none());
        assert_eq!(restore_overlay(&Settings::default()), None);
    }
}
