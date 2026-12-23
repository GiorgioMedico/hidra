//! Whose settings a page shows and an edit changes: the default profile's, or an application's.
//! Pure, so the rules are tested without a window.
//!
//! An application's edit is fixed to that application when the user makes it. At its turn it
//! is worked out from that application's effective settings in the daemon's view, and goes to
//! `SetAppSettings` for it; if the profile is gone by then the edit is dropped, never sent to
//! the default profile.

use crate::panel::{Edit, Notice, Request};
use hidra_config::lang::{Text, txt};
use hidra_config::{DeviceView, Settings};
use serde_json::Value;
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
    Buttons,
}

/// The pointer speed card, the main wheel card, the thumb wheel card, and the Buttons page
/// (all buttons and the thumb wheel).
pub const SPEED: [Field; 1] = [Field::Dpi];
pub const MAIN_WHEEL: [Field; 2] = [Field::Wheel, Field::SmartShift];
pub const THUMB_WHEEL: [Field; 1] = [Field::ThumbWheel];
pub const BUTTONS_PAGE: [Field; 2] = [Field::Buttons, Field::ThumbWheel];

/// The name `ResetAppSettings` knows `field` by, if `s` stores it.
fn stored(s: &Settings, field: Field) -> Option<&'static str> {
    match field {
        Field::Dpi => s.dpi.map(|_| "dpi"),
        Field::Wheel => s.wheel.as_ref().map(|_| "wheel"),
        Field::SmartShift => s.smartshift.as_ref().map(|_| "smartshift"),
        Field::ThumbWheel => s.thumbwheel.as_ref().map(|_| "thumbwheel"),
        Field::Buttons => (!s.buttons.is_empty()).then_some("buttons"),
    }
}

/// The names among `fields` that the profile of `app` stores, so differs from the default
/// profile in. Empty: no profile, or nothing to give back.
fn stored_fields(raw: &DeviceView, app: &str, fields: &[Field]) -> Vec<&'static str> {
    let Some(profile) = raw.apps.get(app) else {
        return Vec::new();
    };
    fields
        .iter()
        .filter_map(|f| stored(&profile.settings, *f))
        .collect()
}

/// Whether "Same as all apps" has something to do for `fields`.
pub fn can_reset(raw: &DeviceView, app: &str, fields: &[Field]) -> bool {
    !stored_fields(raw, app, fields).is_empty()
}

/// An edit that makes `app` follow the default profile in `fields`, those it stores when its
/// turn comes; dropped if there are none, or the profile is gone.
pub fn reset_fields(app: String, fields: Vec<Field>) -> Edit {
    Box::new(move |raw| {
        let names = stored_fields(raw, &app, &fields);
        (!names.is_empty()).then(|| Request::ResetApp(app, names))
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
    use crate::rows::button_action;
    use hidra_config::{Action, AppProfile, ThumbWheelCfg, WheelCfg};
    use serde_json::json;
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
            Request::ResetApp(..) | Request::Threshold(_) => panic!("not a settings request"),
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

    fn reset(r: Option<Request>) -> (String, Vec<&'static str>) {
        match r.expect("a request") {
            Request::ResetApp(app, fields) => (app, fields),
            _ => panic!("not a reset"),
        }
    }

    #[test]
    fn same_as_all_apps_resets_what_the_application_stores() {
        // The terminal stores a DPI and one button, nothing else.
        let (app, fields) = reset(reset_fields(A.into(), SPEED.to_vec())(&raw()));
        assert_eq!((app.as_str(), fields), (A, vec!["dpi"]));
        let (_, fields) = reset(reset_fields(A.into(), BUTTONS_PAGE.to_vec())(&raw()));
        assert_eq!(fields, ["buttons"]);
        // Nothing stored, nothing to send.
        assert!(reset_fields(B.into(), SPEED.to_vec())(&raw()).is_none());
        assert!(reset_fields(A.into(), THUMB_WHEEL.to_vec())(&raw()).is_none());
        assert!(!can_reset(&raw(), B, &SPEED));
        assert!(can_reset(&raw(), A, &SPEED));
        // The profile is gone by the time it is its turn: dropped.
        let mut gone = raw();
        gone.apps.remove(A);
        assert!(reset_fields(A.into(), SPEED.to_vec())(&gone).is_none());
    }

    #[test]
    fn it_is_offered_also_where_the_default_profile_manages_nothing() {
        let mut v = raw();
        v.settings.dpi = None;
        assert!(can_reset(&v, A, &SPEED));
        let (_, fields) = reset(reset_fields(A.into(), SPEED.to_vec())(&v));
        assert_eq!(fields, ["dpi"]);
    }

    #[test]
    fn a_card_resets_all_its_stored_fields_at_once() {
        let mut v = raw();
        let mine = &mut v.apps.get_mut(A).unwrap().settings;
        mine.wheel = Some(WheelCfg {
            high_res: true,
            inverted: true,
        });
        mine.thumbwheel = Some(ThumbWheelCfg {
            inverted: true,
            interval: 2,
            left: None,
            right: None,
        });
        let (_, fields) = reset(reset_fields(A.into(), MAIN_WHEEL.to_vec())(&v));
        assert_eq!(fields, ["wheel"]);
        // The Buttons page: the buttons and the thumb wheel together.
        let (_, fields) = reset(reset_fields(A.into(), BUTTONS_PAGE.to_vec())(&v));
        assert_eq!(fields, ["buttons", "thumbwheel"]);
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
