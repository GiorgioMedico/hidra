//! D-Bus API of `hidrad`: list devices, read one, change its settings, and the
//! `DeviceChanged` signal. Payloads are JSON (`DeviceView`, `Settings`).

use crate::startup::{self, PROC_DIR};
use crate::state::{DeviceHandle, Signal, State};
use crate::validate::{self, Caps};
use crate::worker::{WorkerMsg, lock};
use hidra_config::{Action, Config, GESTURE_THRESHOLD_RANGE, INTERFACE, OBJECT_PATH, Settings};
use std::future::Future;
use std::panic::resume_unwind;
use std::path::Path;
use std::pin::Pin;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;
use zbus::connection::Builder;
use zbus::fdo::RequestNameFlags;
use zbus::object_server::SignalEmitter;
use zbus::{Connection, DBusError, block_on, interface};

#[derive(Debug, PartialEq, DBusError)]
#[zbus(prefix = "io.github.giorgiomedico.Hidra1.Error")]
pub enum ApiError {
    BadJson(String),
    UnknownDevice(String),
    Invalid(String),
    Io(String),
}

/// The API without D-Bus, so it can be tested without a bus.
#[derive(Clone)]
pub struct HidraApi {
    pub(crate) state: Arc<Mutex<State>>,
}

impl HidraApi {
    pub fn new(state: Arc<Mutex<State>>) -> HidraApi {
        HidraApi { state }
    }

    /// JSON array of `DeviceView`, one per device in the config.
    pub fn list_devices(&self) -> String {
        serde_json::to_string(&lock(&self.state).views()).expect(SERIALIZES)
    }

    /// The last application in front that is not Hidra itself, or `""`; kept in memory only.
    pub fn last_app(&self) -> String {
        lock(&self.state).last_app.clone().unwrap_or_default()
    }

    /// Codes, never text: see `startup::problems`.
    pub fn list_problems(&self) -> Vec<String> {
        startup::problems(&self.state, Path::new(PROC_DIR))
    }

    pub fn get_device(&self, id: &str) -> Result<String, ApiError> {
        let view = lock(&self.state).view(id);
        view.map(|v| serde_json::to_string(&v).expect(SERIALIZES))
            .ok_or_else(|| ApiError::UnknownDevice(id.to_string()))
    }

    /// Merges `json` over the device's saved settings, validates the result and saves it,
    /// then asks the device's worker to apply it if the device is online. It never
    /// touches the device itself; what could not be applied shows in the device view's
    /// `errors` and a `DeviceChanged` signal. Nothing is written when validation fails.
    ///
    /// Fields you send replace the saved ones; fields you leave out are kept; `buttons`
    /// merge per control; send `{"type":"default"}` to unbind a control (the key is
    /// removed from the saved settings). Saved fields the device cannot take are dropped.
    pub fn set_settings(&self, id: &str, json: &str) -> Result<(), ApiError> {
        let over: Settings =
            serde_json::from_str(json).map_err(|e| ApiError::BadJson(e.to_string()))?;
        let handle = self.store(id, &over)?;
        self.apply_and_notify(id, handle)
    }

    /// Saves the device's gesture distance (10..=500 raw XY units) and re-applies, so the
    /// running device picks it up. Nothing is written when the value is out of range.
    pub fn set_gesture_threshold(&self, id: &str, value: u16) -> Result<(), ApiError> {
        if !GESTURE_THRESHOLD_RANGE.contains(&value) {
            return Err(ApiError::Invalid(format!(
                "gesture threshold {value} is outside {}..={}",
                GESTURE_THRESHOLD_RANGE.start(),
                GESTURE_THRESHOLD_RANGE.end()
            )));
        }
        let mut state = lock(&self.state);
        let mut config = state.config.clone();
        let Some(device) = config.devices.get_mut(id) else {
            return Err(ApiError::UnknownDevice(id.to_string()));
        };
        device.gesture_threshold = Some(value);
        Self::write_config(&mut state, config)?;
        let handle = state
            .live
            .get(id)
            .filter(|l| l.online)
            .and_then(|l| l.handle.clone());
        drop(state);
        self.apply_and_notify(id, handle)
    }

    /// Asks the worker to apply the saved config (if online), then signals the change.
    pub(crate) fn apply_and_notify(
        &self,
        id: &str,
        handle: Option<DeviceHandle>,
    ) -> Result<(), ApiError> {
        let sent = handle.map_or(Ok(()), |(worker, index, _)| {
            worker
                .send(WorkerMsg::Apply { index })
                .map_err(|_| ApiError::Io("saved, but the device worker is gone".to_string()))
        });
        lock(&self.state).changed(id);
        sent
    }

    /// Saves `config`, then adopts it, so a failed write leaves memory and disk in agreement.
    pub(crate) fn write_config(state: &mut State, config: Config) -> Result<(), ApiError> {
        if state.read_only {
            return Err(ApiError::Io(READ_ONLY.to_string()));
        }
        hidra_config::save(&state.config_path, &config).map_err(|e| {
            ApiError::Io(format!("cannot save {}: {e}", state.config_path.display()))
        })?;
        state.config = config;
        state.config_set_aside = false; // the user goes on from here: no need to say it any more
        Ok(())
    }

    /// Merge, check and save under one lock; returns the handle when online.
    fn store(&self, id: &str, over: &Settings) -> Result<Option<DeviceHandle>, ApiError> {
        let mut state = lock(&self.state);
        let Some(device) = state.config.devices.get(id) else {
            return Err(ApiError::UnknownDevice(id.to_string()));
        };
        let caps = state.live.get(id).and_then(|l| l.caps.as_ref());
        // Saved fields the device cannot take are dropped, so the user can always
        // recover with a SetSettings; only what the request adds can be rejected.
        let (current, dropped) = caps.map_or_else(
            || (device.default.clone(), Vec::new()),
            |caps| validate::sanitize(&device.default, caps),
        );
        let mut merged = current.merged(over);
        merged
            .buttons
            .retain(|key, _| over.buttons.get(key) != Some(&Action::Default));
        check_merged(id, &current, &merged, caps)?;
        let mut config = state.config.clone();
        if let Some(device) = config.devices.get_mut(id) {
            device.default = merged;
        }
        Self::write_config(&mut state, config)?;
        for msg in &dropped {
            eprintln!("hidrad: {id}: dropped saved {msg}");
        }
        if let Some(live) = state.live.get_mut(id) {
            live.errors
                .extend(dropped.iter().map(|m| format!("dropped saved {m}")));
        }
        let live = state.live.get(id).filter(|l| l.online);
        Ok(live.and_then(|l| l.handle.clone()))
    }
}

/// Without caps (device not seen since start) only fields that cannot reach the device
/// may change: an unchecked DPI or binding would be written at every reconnect.
pub(crate) fn check_merged(
    id: &str,
    current: &Settings,
    merged: &Settings,
    caps: Option<&Caps>,
) -> Result<(), ApiError> {
    match caps {
        Some(caps) => {
            if caps.dpi_range.is_none() {
                check_dpi_unchecked(id, current, merged)?;
            }
            validate::check(merged, caps).map_err(ApiError::Invalid)
        }
        None if merged.dpi != current.dpi
            || merged.buttons != current.buttons
            || merged.thumbwheel != current.thumbwheel =>
        {
            Err(ApiError::Invalid(format!(
                "capabilities of {id} unknown: connect the device first"
            )))
        }
        None => merged.validate(None).map_err(ApiError::Invalid),
    }
}

/// `dpi::supported` failed at bring-up: `validate` cannot range-check any DPI value.
pub(crate) fn check_dpi_unchecked(
    id: &str,
    current: &Settings,
    merged: &Settings,
) -> Result<(), ApiError> {
    let buttons_changed = merged.buttons != current.buttons;
    let thumb_changed = merged.thumbwheel != current.thumbwheel;
    let dpi_in_buttons = buttons_changed && merged.buttons.values().any(uses_dpi);
    let dpi_in_thumb = thumb_changed
        && merged
            .thumbwheel
            .as_ref()
            .is_some_and(|t| [&t.left, &t.right].into_iter().flatten().any(uses_dpi));
    if merged.dpi != current.dpi || dpi_in_buttons || dpi_in_thumb {
        return Err(ApiError::Invalid(format!(
            "DPI range of {id} unknown: connect the device first"
        )));
    }
    Ok(())
}

/// Whether `action`, or anything nested in it, sets or cycles the DPI.
fn uses_dpi(action: &Action) -> bool {
    match action {
        Action::Dpi { .. } | Action::DpiCycle { .. } => true,
        Action::Sequence { steps } => steps.iter().any(|s| uses_dpi(&s.action)),
        Action::Gestures(g) => [&g.none, &g.up, &g.down, &g.left, &g.right]
            .into_iter()
            .flatten()
            .any(|a| uses_dpi(a)),
        _ => false,
    }
}

pub(crate) const READ_ONLY: &str =
    "config is read-only (the config file was unusable at startup); settings not saved";

const SERIALIZES: &str = "a DeviceView has only string keys and plain values";

/// A result a thread is producing, and who to wake when it is there.
struct Slot<T> {
    value: Option<T>,
    waker: Option<Waker>,
}

struct OffThread<T>(Arc<Mutex<Slot<T>>>);

impl<T> Future for OffThread<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match slot.value.take() {
            Some(value) => Poll::Ready(value),
            None => {
                slot.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

/// Runs `f` on a thread of its own. zbus runs every method as a task on one thread
/// and a method that is not `async` blocks it, with every other call: a call that waits for
/// the receiver awaits this instead.
fn off_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> OffThread<T> {
    let slot = Arc::new(Mutex::new(Slot {
        value: None,
        waker: None,
    }));
    let mine = slot.clone();
    // A thread that cannot start is an exhausted system: the panic ends this call only.
    thread::spawn(move || {
        let value = f();
        let mut slot = mine.lock().unwrap_or_else(|e| e.into_inner());
        slot.value = Some(value);
        if let Some(waker) = slot.waker.take() {
            waker.wake();
        }
    });
    OffThread(slot)
}

/// The object served at `OBJECT_PATH`.
pub struct Hidra1(pub HidraApi);

// Must be `INTERFACE`; the macro takes only a literal.
#[interface(name = "io.github.giorgiomedico.Hidra1")]
impl Hidra1 {
    fn list_devices(&self) -> String {
        self.0.list_devices()
    }

    /// What keeps the devices from working as the user chose: `receiver-no-access`,
    /// `input-no-access`, `config-set-aside`, `conflict:logid`, `conflict:solaar`. Empty when all is well.
    fn list_problems(&self) -> Vec<String> {
        self.0.list_problems()
    }

    fn get_device(&self, id: &str) -> Result<String, ApiError> {
        self.0.get_device(id)
    }

    /// Fields you send replace the saved ones; fields you leave out are kept; `buttons`
    /// merge per control; send `{"type":"default"}` to unbind a control.
    fn set_settings(&self, id: &str, json: &str) -> Result<(), ApiError> {
        self.0.set_settings(id, json)
    }

    /// Gesture distance in raw XY units, 10..=500.
    fn set_gesture_threshold(&self, id: &str, value: u16) -> Result<(), ApiError> {
        self.0.set_gesture_threshold(id, value)
    }

    /// Adds the profile of an application (`app`: its `.desktop` id or `wm-class:<class>`) with
    /// the name the user sees, or renames it when it is there.
    fn add_app(&self, id: &str, app: &str, name: &str) -> Result<(), ApiError> {
        self.0.add_app(id, app, name)
    }

    fn remove_app(&self, id: &str, app: &str) -> Result<(), ApiError> {
        self.0.remove_app(id, app)
    }

    /// As `SetSettings`, for the effective settings of the app; only what differs from the
    /// default profile is kept.
    fn set_app_settings(&self, id: &str, app: &str, json: &str) -> Result<(), ApiError> {
        self.0.set_app_settings(id, app, json)
    }

    /// Removes the named fields (`dpi`, `smartshift`, `wheel`, `thumbwheel`, `buttons`) from the
    /// app's stored settings: it follows the default profile again for them.
    fn reset_app_settings(&self, id: &str, app: &str, fields: Vec<String>) -> Result<(), ApiError> {
        self.0.reset_app_settings(id, app, &fields)
    }

    /// The application that was in front last, other than Hidra and none (`""` if there was
    /// none since `hidrad` started): what the app offers first when adding a profile.
    fn last_app(&self) -> String {
        self.0.last_app()
    }

    /// The whole config as the text of a settings file.
    fn export_settings(&self) -> Result<String, ApiError> {
        self.0.export_settings()
    }

    /// Applies a settings file's text; `replace` or merge. A copy of the config file is kept
    /// beside it first.
    fn import_settings(&self, text: &str, replace: bool) -> Result<(), ApiError> {
        self.0.import_settings(text, replace)
    }

    /// Puts the config back as it was before the last import (once).
    fn undo_import(&self) -> Result<(), ApiError> {
        self.0.undo_import()
    }

    /// JSON array of `ReceiverView`: each receiver with the devices it has paired.
    fn list_receivers(&self) -> String {
        self.0.list_receivers()
    }

    /// Opens a pairing session on a receiver (`ListReceivers`). `Invalid("busy")` while one
    /// is under way, `Invalid("full")` with every slot taken.
    fn start_pairing(&self, receiver: &str) -> Result<(), ApiError> {
        self.0.start_pairing(receiver)
    }

    /// JSON `PairingView`.
    fn get_pairing(&self) -> String {
        self.0.get_pairing()
    }

    /// Pairs the device the discovery listed under `key`.
    fn choose_device(&self, key: u16) -> Result<(), ApiError> {
        self.0.choose_device(key)
    }

    fn cancel_pairing(&self) -> Result<(), ApiError> {
        self.0.cancel_pairing()
    }

    /// Unpairs the device with unit id `id` from `slot`; answers when the slot is no longer
    /// its or the request was refused, after 5 s at most.
    async fn unpair(&self, receiver: String, slot: u8, id: String) -> Result<(), ApiError> {
        let api = self.0.clone();
        off_thread(move || api.unpair(&receiver, slot, &id)).await
    }

    /// Sends the mouse to Easy-Switch channel `channel` (1-based): it leaves this computer.
    async fn switch_channel(&self, id: String, channel: u8) -> Result<(), ApiError> {
        let api = self.0.clone();
        off_thread(move || api.switch_channel(&id, channel)).await
    }

    /// Declared for introspection; emitted by `emit_changes`.
    #[zbus(signal)]
    async fn device_changed(emitter: &SignalEmitter<'_>, id: &str) -> zbus::Result<()>;

    /// The pairing session changed: ask `GetPairing`.
    #[zbus(signal)]
    async fn pairing_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    /// The receivers or what they list changed: ask `ListReceivers`.
    #[zbus(signal)]
    async fn receivers_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

/// Serves the API under `name` on the session bus and routes `State::changed`
/// to the `DeviceChanged` signal. Fails with `NameTaken` when `name` is owned.
/// `on_owned` runs once `name` is ours, before any call that reads the state is answered.
pub fn serve(
    state: &Arc<Mutex<State>>,
    name: &str,
    on_owned: impl FnOnce(&mut State),
) -> zbus::Result<Connection> {
    let iface = Hidra1(HidraApi::new(state.clone()));
    // A connection answers calls on the thread that builds it while that is in `block_on`, and on
    // one of zbus's own once it ended. Built here, a call that comes while the name is asked for
    // could lock the state on this thread, which already holds it.
    let built = thread::spawn(|| block_on(Builder::session().serve_at(OBJECT_PATH, iface).build()));
    let conn = built.join().unwrap_or_else(|p| resume_unwind(p))?;
    let (tx, rx) = mpsc::channel::<Emit>();
    {
        let mut state = lock(state);
        // Without AllowReplacement and ReplaceExisting, zbus's defaults: a second hidrad
        // would take the name over.
        block_on(conn.request_name_with_flags(name, RequestNameFlags::DO_NOT_QUEUE))?;
        // The hooks run with the State lock held: they only queue.
        let device = tx.clone();
        state.set_on_change(Box::new(move |id| {
            // Fails only if the emitter thread is gone; it runs for the whole process.
            let _ = device.send(Emit::Device(id.to_string()));
        }));
        state.set_on_signal(Box::new(move |signal| {
            let _ = tx.send(Emit::Signal(signal));
        }));
        on_owned(&mut state);
    }
    let emitter = conn.clone();
    thread::spawn(move || emit_changes(&emitter, &rx));
    Ok(conn)
}

enum Emit {
    Device(String),
    Signal(Signal),
}

fn emit_changes(conn: &Connection, emits: &Receiver<Emit>) {
    for emit in emits {
        let plain =
            |name| block_on(conn.emit_signal(None::<()>, OBJECT_PATH, INTERFACE, name, &()));
        let sent = match &emit {
            Emit::Device(id) => {
                let name = "DeviceChanged";
                block_on(conn.emit_signal(None::<()>, OBJECT_PATH, INTERFACE, name, id))
            }
            Emit::Signal(Signal::Pairing) => plain("PairingChanged"),
            Emit::Signal(Signal::Receivers) => plain("ReceiversChanged"),
        };
        if let Err(e) = sent {
            let what = match &emit {
                Emit::Device(id) => format!("DeviceChanged for {id}"),
                Emit::Signal(s) => format!("{s:?}"),
            };
            eprintln!("hidrad: cannot emit {what}: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{Fixture, ID, dpi, fixture, initial_settings, saved, seed, without_range};
    use hidra_config::{Action, BUS_NAME, DeviceView, LoadOutcome, SmartShiftCfg};
    use std::fs;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    fn smartshift(threshold: u8) -> Option<SmartShiftCfg> {
        Some(SmartShiftCfg {
            enabled: true,
            threshold,
        })
    }

    const BACK: &str = "0x0053";

    #[test]
    fn served_interface_has_the_shared_name() {
        let served = <Hidra1 as zbus::object_server::Interface>::name();
        assert_eq!(served.as_str(), INTERFACE);
    }

    #[test]
    fn partial_set_settings_keeps_other_fields() {
        let f = fixture("partial", true, false);
        let both = Settings {
            smartshift: smartshift(10),
            ..initial_settings()
        };
        seed(&f, both.clone());
        assert_eq!(f.api.set_settings(ID, r#"{"dpi":1600}"#), Ok(()));
        let expected = Settings {
            dpi: Some(1600),
            ..both
        };
        assert_eq!(saved(&f.path), expected);
        let view: DeviceView = serde_json::from_str(&f.api.get_device(ID).unwrap()).unwrap();
        assert_eq!(view.settings, expected);
    }

    #[test]
    fn set_settings_binds_and_unbinds_button() {
        let f = fixture("bind", false, false);
        let bind = format!(
            r#"{{"buttons":{{"{BACK}":{{"type":"keys","keys":["KEY_LEFTALT","KEY_LEFT"]}}}}}}"#
        );
        assert_eq!(f.api.set_settings(ID, &bind), Ok(()));
        assert_eq!(
            saved(&f.path).buttons[BACK],
            Action::Keys {
                keys: vec!["KEY_LEFTALT".into(), "KEY_LEFT".into()]
            }
        );
        let unbind = format!(r#"{{"buttons":{{"{BACK}":{{"type":"default"}}}}}}"#);
        assert_eq!(f.api.set_settings(ID, &unbind), Ok(()));
        let after = saved(&f.path);
        assert!(!after.buttons.contains_key(BACK));
        assert_eq!(after.dpi, Some(1000));
    }

    #[test]
    fn set_settings_rejects_buttons_without_caps() {
        let f = fixture("buttons_no_caps", false, false);
        without_range(&f);
        let before = fs::read(&f.path).unwrap();
        let bind = format!(r#"{{"buttons":{{"{BACK}":{{"type":"pan"}}}}}}"#);
        let thumb = r#"{"thumbwheel":{"inverted":true}}"#;
        for json in [bind.as_str(), thumb] {
            let r = f.api.set_settings(ID, json);
            assert!(
                matches!(&r, Err(ApiError::Invalid(m)) if m.contains("unknown")),
                "{r:?}"
            );
        }
        assert_eq!(fs::read(&f.path).unwrap(), before);
        assert_eq!(f.changes.load(Ordering::SeqCst), 0);
    }

    const LEFT_CLICK_KEY: &str = "0x0050";

    /// A hand-edited file with a binding on left click: never valid.
    fn seed_bad_binding(f: &Fixture) {
        let mut s = initial_settings();
        s.buttons.insert(
            LEFT_CLICK_KEY.into(),
            Action::Keys {
                keys: vec!["KEY_A".into()],
            },
        );
        seed(f, s);
    }

    #[test]
    fn saved_bad_binding_does_not_lock_out_set_settings() {
        let f = fixture("saved_bad", true, false);
        seed_bad_binding(&f);
        assert_eq!(f.api.set_settings(ID, r#"{"dpi":1600}"#), Ok(()));
        assert_eq!(saved(&f.path), dpi(1600));
        let view: DeviceView = serde_json::from_str(&f.api.get_device(ID).unwrap()).unwrap();
        assert!(
            view.errors.iter().any(|e| e.contains(LEFT_CLICK_KEY)),
            "{:?}",
            view.errors
        );
    }

    #[test]
    fn default_removes_a_saved_bad_binding() {
        let f = fixture("default_removes", false, false);
        seed_bad_binding(&f);
        let json = format!(r#"{{"buttons":{{"{LEFT_CLICK_KEY}":{{"type":"default"}}}}}}"#);
        assert_eq!(f.api.set_settings(ID, &json), Ok(()));
        assert_eq!(saved(&f.path), initial_settings());
    }

    #[test]
    fn saved_bad_binding_does_not_excuse_a_bad_new_field() {
        let f = fixture("new_bad", false, false);
        seed_bad_binding(&f);
        let before = fs::read(&f.path).unwrap();
        let bad = r#"{"buttons":{"0x0053":{"type":"keys","keys":["KEY_NOPE"]}}}"#;
        let r = f.api.set_settings(ID, bad);
        assert!(
            matches!(&r, Err(ApiError::Invalid(m)) if m.contains("0x0053") && !m.contains(LEFT_CLICK_KEY)),
            "{r:?}"
        );
        assert_eq!(fs::read(&f.path).unwrap(), before);
    }

    #[test]
    fn list_devices_json() {
        let f = fixture("list", false, false);
        let views: Vec<DeviceView> = serde_json::from_str(&f.api.list_devices()).unwrap();
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].id, ID);
        assert!(!views[0].online);
        assert_eq!(views[0].settings, initial_settings());
        let one: DeviceView = serde_json::from_str(&f.api.get_device(ID).unwrap()).unwrap();
        assert_eq!(one, views[0]);
        assert_eq!(
            f.api.get_device("nope"),
            Err(ApiError::UnknownDevice("nope".into()))
        );
    }

    #[test]
    fn set_settings_rejects_invalid() {
        let f = fixture("invalid", false, false);
        let before = fs::read(&f.path).unwrap();
        let zero = Settings {
            smartshift: Some(SmartShiftCfg {
                enabled: true,
                threshold: 0,
            }),
            ..Settings::default()
        };
        let zero = serde_json::to_string(&zero).unwrap();
        let off_grid = serde_json::to_string(&dpi(1525)).unwrap();
        let left_click = r#"{"buttons":{"0x0050":{"type":"keys","keys":["KEY_A"]}}}"#;
        let bad_key = r#"{"buttons":{"0x0053":{"type":"keys","keys":["KEY_NOPE"]}}}"#;
        let r = |id: &str, json: &str| f.api.set_settings(id, json);
        assert!(matches!(r(ID, "{dpi"), Err(ApiError::BadJson(_))));
        assert!(matches!(r(ID, r#"{"dpii":1}"#), Err(ApiError::BadJson(_))));
        assert!(matches!(r("nope", &zero), Err(ApiError::UnknownDevice(_))));
        assert!(matches!(r(ID, &zero), Err(ApiError::Invalid(_))));
        assert!(matches!(r(ID, &off_grid), Err(ApiError::Invalid(_))));
        assert!(matches!(r(ID, left_click), Err(ApiError::Invalid(_))));
        assert!(matches!(r(ID, bad_key), Err(ApiError::Invalid(_))));
        assert_eq!(fs::read(&f.path).unwrap(), before);
        assert_eq!(f.changes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn set_settings_rejects_dpi_without_range() {
        let f = fixture("no_range", false, false);
        without_range(&f);
        let before = fs::read(&f.path).unwrap();
        for value in [0, 1600, u16::MAX] {
            let json = serde_json::to_string(&dpi(value)).unwrap();
            let r = f.api.set_settings(ID, &json);
            assert!(matches!(r, Err(ApiError::Invalid(_))), "{value}: {r:?}");
        }
        assert_eq!(fs::read(&f.path).unwrap(), before);
        assert_eq!(f.changes.load(Ordering::SeqCst), 0);
    }

    /// Caps are known but `dpi::supported` failed at bring-up.
    fn without_dpi_range(f: &Fixture) {
        lock(&f.api.state)
            .live
            .get_mut(ID)
            .unwrap()
            .caps
            .as_mut()
            .unwrap()
            .dpi_range = None;
    }

    #[test]
    fn set_settings_rejects_dpi_with_caps_but_no_range() {
        let f = fixture("caps_no_range", false, false);
        without_dpi_range(&f);
        let before = fs::read(&f.path).unwrap();
        let r = f.api.set_settings(ID, r#"{"dpi":1600}"#);
        assert!(
            matches!(&r, Err(ApiError::Invalid(m)) if m.contains("unknown")),
            "{r:?}"
        );
        assert_eq!(fs::read(&f.path).unwrap(), before);
        // Same DPI and fields that never reach the range are still fine.
        assert_eq!(f.api.set_settings(ID, r#"{"dpi":1000}"#), Ok(()));
        let ss = r#"{"smartshift":{"enabled":true,"threshold":10}}"#;
        assert_eq!(f.api.set_settings(ID, ss), Ok(()));
        let key = r#"{"buttons":{"0x0053":{"type":"keys","keys":["KEY_A"]}}}"#;
        assert_eq!(f.api.set_settings(ID, key), Ok(()));
    }

    #[test]
    fn set_settings_rejects_dpi_actions_without_range() {
        let f = fixture("dpi_actions", false, false);
        without_dpi_range(&f);
        let before = fs::read(&f.path).unwrap();
        let dpi_button = r#"{"buttons":{"0x0053":{"type":"dpi","dpi":1600}}}"#;
        let cycle = r#"{"buttons":{"0x0053":{"type":"dpi_cycle","values":[800,1600]}}}"#;
        let in_gesture =
            r#"{"buttons":{"0x00C3":{"type":"gestures","up":{"type":"dpi","dpi":800}}}}"#;
        let in_sequence = r#"{"buttons":{"0x0053":{"type":"sequence","steps":[{"action":{"type":"dpi_cycle","values":[800]}}]}}}"#;
        let in_thumb = r#"{"thumbwheel":{"inverted":false,"left":{"type":"dpi","dpi":800}}}"#;
        for json in [dpi_button, cycle, in_gesture, in_sequence, in_thumb] {
            let r = f.api.set_settings(ID, json);
            assert!(
                matches!(&r, Err(ApiError::Invalid(m)) if m.contains("unknown")),
                "{json}: {r:?}"
            );
        }
        assert_eq!(fs::read(&f.path).unwrap(), before);
        assert_eq!(f.changes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn set_settings_allows_same_dpi_without_range() {
        let f = fixture("same_dpi", false, false);
        without_range(&f);
        let mut wanted = initial_settings();
        wanted.smartshift = Some(SmartShiftCfg {
            enabled: true,
            threshold: 10,
        });
        let json = serde_json::to_string(&wanted).unwrap();
        assert_eq!(f.api.set_settings(ID, &json), Ok(()));
        assert_eq!(saved(&f.path), wanted);
        assert_eq!(f.changes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn set_settings_read_only_writes_nothing() {
        let f = fixture("read_only", false, true);
        let before = fs::read(&f.path).unwrap();
        let json = serde_json::to_string(&dpi(1600)).unwrap();
        assert!(matches!(
            f.api.set_settings(ID, &json),
            Err(ApiError::Io(_))
        ));
        assert_eq!(fs::read(&f.path).unwrap(), before);
        let view: DeviceView = serde_json::from_str(&f.api.get_device(ID).unwrap()).unwrap();
        assert_eq!(view.settings, initial_settings());
        assert_eq!(f.changes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn set_settings_saves_offline_device() {
        let f = fixture("offline", false, false);
        lock(&f.api.state).config_set_aside = true;
        let json = serde_json::to_string(&dpi(1600)).unwrap();
        assert_eq!(f.api.set_settings(ID, &json), Ok(()));
        assert!(!lock(&f.api.state).config_set_aside, "nothing to tell now");
        assert_eq!(saved(&f.path), dpi(1600));
        let view: DeviceView = serde_json::from_str(&f.api.get_device(ID).unwrap()).unwrap();
        assert_eq!(view.settings, dpi(1600));
        assert_eq!(f.changes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn set_settings_online_sends_apply() {
        let f = fixture("online", true, false);
        let json = serde_json::to_string(&dpi(1600)).unwrap();
        assert_eq!(f.api.set_settings(ID, &json), Ok(()));
        assert_eq!(saved(&f.path), dpi(1600));
        assert_eq!(f.changes.load(Ordering::SeqCst), 1);
        let first = f.worker.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(matches!(first, WorkerMsg::Apply { index: 1 }));
        assert!(f.worker.try_recv().is_err(), "exactly one message");
    }

    #[test]
    fn set_settings_reports_a_gone_worker_but_keeps_config() {
        let f = fixture("gone_worker", true, false);
        let Fixture {
            api, path, worker, ..
        } = f;
        drop(worker);
        let json = serde_json::to_string(&dpi(1600)).unwrap();
        assert!(matches!(api.set_settings(ID, &json), Err(ApiError::Io(_))));
        assert_eq!(saved(&path), dpi(1600));
    }

    #[test]
    fn device_view_has_caps() {
        let f = fixture("caps", false, false);
        let json: serde_json::Value = serde_json::from_str(&f.api.get_device(ID).unwrap()).unwrap();
        assert_eq!(
            json["caps"]["dpi"],
            serde_json::json!({"min": 200, "max": 8000, "step": 50})
        );
        let controls = json["caps"]["controls"].as_array().unwrap();
        assert_eq!(controls.len(), 8);
        let back = controls.iter().find(|c| c["cid"] == 0x0053).unwrap();
        assert_eq!(back["divertable"], true);
        assert_eq!(back["virtual"], false);
        let left = controls.iter().find(|c| c["cid"] == 0x0050).unwrap();
        assert_eq!(left["divertable"], false);
        assert_eq!(json["caps"]["thumb_wheel"], true);
        assert_eq!(json["caps"]["hosts"], 3);
        assert_eq!(json["gesture_threshold"], 50);
        let gesture = controls.iter().find(|c| c["cid"] == 0x00C3).unwrap();
        assert_eq!(gesture["raw_xy"], true);

        without_range(&f);
        let json: serde_json::Value = serde_json::from_str(&f.api.get_device(ID).unwrap()).unwrap();
        assert!(json.as_object().unwrap().contains_key("caps"));
        assert!(json["caps"].is_null());
        lock(&f.api.state).live.remove(ID);
        let json: serde_json::Value = serde_json::from_str(&f.api.get_device(ID).unwrap()).unwrap();
        assert!(json["caps"].is_null());
    }

    #[test]
    fn set_gesture_threshold_saves_and_rejects_out_of_range() {
        let f = fixture("threshold", true, false);
        assert_eq!(f.api.set_gesture_threshold(ID, 80), Ok(()));
        let view: DeviceView = serde_json::from_str(&f.api.get_device(ID).unwrap()).unwrap();
        assert_eq!(view.gesture_threshold, 80);
        match hidra_config::load(&f.path) {
            LoadOutcome::Loaded(c) => assert_eq!(c.devices[ID].gesture_threshold, Some(80)),
            other => panic!("{other:?}"),
        }
        assert_eq!(f.changes.load(Ordering::SeqCst), 1);
        let first = f.worker.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(matches!(first, WorkerMsg::Apply { index: 1 }));

        let before = fs::read(&f.path).unwrap();
        for bad in [5, 9, 501, 600] {
            let r = f.api.set_gesture_threshold(ID, bad);
            assert!(
                matches!(&r, Err(ApiError::Invalid(m)) if m.contains("10..=500")),
                "{bad}: {r:?}"
            );
        }
        let r = f.api.set_gesture_threshold("nope", 80);
        assert!(matches!(r, Err(ApiError::UnknownDevice(_))), "{r:?}");
        assert_eq!(fs::read(&f.path).unwrap(), before);
        assert_eq!(f.changes.load(Ordering::SeqCst), 1);
        assert!(f.worker.try_recv().is_err());
    }

    #[test]
    fn set_gesture_threshold_read_only_writes_nothing() {
        let f = fixture("threshold_ro", false, true);
        let before = fs::read(&f.path).unwrap();
        assert!(matches!(
            f.api.set_gesture_threshold(ID, 80),
            Err(ApiError::Io(_))
        ));
        assert_eq!(fs::read(&f.path).unwrap(), before);
    }

    /// Calls the served API through a real bus: introspection, `ListDevices`, a
    /// D-Bus error name, the `DeviceChanged` signal, and a second instance refused.
    #[test]
    #[ignore = "needs a private bus that cannot start services: dbus-run-session --config-file=<a session bus config with no servicedir and no standard_session_servicedirs> -- <this test binary> --ignored bus_roundtrip, with a temporary HOME; never the real session bus, where an installed hidrad could be started"]
    fn bus_roundtrip() {
        use futures_util::StreamExt;
        let f = fixture("bus", false, false);
        seed(
            &f,
            Settings {
                smartshift: smartshift(10),
                ..initial_settings()
            },
        );
        let client = block_on(Connection::session()).unwrap();
        // A call to a name nobody owns would start an installed hidrad, which drives the mouse.
        let activatable = block_on(async {
            let bus = zbus::fdo::DBusProxy::new(&client).await.unwrap();
            bus.list_activatable_names().await.unwrap()
        });
        assert!(
            !activatable.iter().any(|n| n.as_str() == BUS_NAME),
            "this bus can start {BUS_NAME}: use a private bus without service directories"
        );
        let proxy = zbus::Proxy::new(&client, BUS_NAME, OBJECT_PATH, INTERFACE);
        let proxy = block_on(proxy).unwrap();
        // Asks as soon as the name appears, while `on_owned` still runs.
        let early = proxy.clone();
        let first_answer = thread::spawn(move || {
            loop {
                let no_start = zbus::proxy::MethodFlags::NO_AUTO_START;
                let call =
                    early.call_with_flags::<_, _, Vec<String>>("ListProblems", no_start, &());
                match block_on(call) {
                    Ok(Some(problems)) => return problems,
                    // No owner yet: with NoAutoStart that is an error, not a start.
                    Ok(None) | Err(_) => thread::sleep(Duration::from_millis(1)),
                }
            }
        });
        let _server = serve(&f.api.state, BUS_NAME, |state| {
            thread::sleep(Duration::from_millis(100));
            state.input_no_access = true;
        })
        .unwrap();
        let problems = first_answer.join().unwrap();
        assert!(problems.contains(&"input-no-access".to_string()));

        let xml = block_on(proxy.introspect()).unwrap();
        assert!(xml.contains(r#"<signal name="DeviceChanged">"#), "{xml}");

        let json: String = block_on(proxy.call("ListDevices", &())).unwrap();
        let views: Vec<DeviceView> = serde_json::from_str(&json).unwrap();
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].id, ID);

        match block_on(proxy.call::<_, _, ()>("SetSettings", &(ID, "{"))) {
            Err(zbus::Error::MethodError(name, _, _)) => {
                assert_eq!(
                    name.as_str(),
                    "io.github.giorgiomedico.Hidra1.Error.BadJson"
                );
            }
            other => panic!("expected a BadJson method error, got {other:?}"),
        }

        let (tx, rx) = mpsc::channel();
        let mut signals = block_on(proxy.receive_signal("DeviceChanged")).unwrap();
        thread::spawn(move || {
            let msg = block_on(signals.next()).unwrap();
            tx.send(msg.body().deserialize::<String>().unwrap())
                .unwrap();
        });
        // A partial call: `smartshift` must survive.
        block_on(proxy.call::<_, _, ()>("SetSettings", &(ID, r#"{"dpi":1600}"#))).unwrap();
        let signal_wait = std::time::Duration::from_secs(5);
        assert_eq!(rx.recv_timeout(signal_wait).unwrap(), ID);
        let json: String = block_on(proxy.call("GetDevice", &(ID,))).unwrap();
        let view: DeviceView = serde_json::from_str(&json).unwrap();
        assert_eq!(view.settings.dpi, Some(1600));
        assert_eq!(view.settings.smartshift, smartshift(10));

        let exported: String = block_on(proxy.call("ExportSettings", &())).unwrap();
        let file = hidra_config::parse_import(&exported).unwrap();
        assert_eq!(file.devices[ID].default.dpi, Some(1600));
        block_on(proxy.call::<_, _, ()>("ImportSettings", &(exported.as_str(), true))).unwrap();
        let other = exported.replace("dpi = 1600", "dpi = 1200");
        block_on(proxy.call::<_, _, ()>("ImportSettings", &(other.as_str(), false))).unwrap();
        let json: String = block_on(proxy.call("GetDevice", &(ID,))).unwrap();
        let view: DeviceView = serde_json::from_str(&json).unwrap();
        assert_eq!(view.settings.dpi, Some(1200));
        block_on(proxy.call::<_, _, ()>("UndoImport", &())).unwrap();
        let json: String = block_on(proxy.call("GetDevice", &(ID,))).unwrap();
        let view: DeviceView = serde_json::from_str(&json).unwrap();
        assert_eq!(view.settings.dpi, Some(1600));
        assert!(
            block_on(proxy.call::<_, _, ()>("UndoImport", &())).is_err(),
            "once only"
        );
        match block_on(proxy.call::<_, _, ()>("ImportSettings", &("version = 2\n", true))) {
            Err(zbus::Error::MethodError(name, _, _)) => {
                assert_eq!(
                    name.as_str(),
                    "io.github.giorgiomedico.Hidra1.Error.Invalid"
                );
            }
            other => panic!("expected an Invalid method error, got {other:?}"),
        }

        let second = serve(&f.api.state, BUS_NAME, |_| panic!("the name is not ours"));
        assert!(matches!(second, Err(zbus::Error::NameTaken)), "{second:?}");
    }
}
