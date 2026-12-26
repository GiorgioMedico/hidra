//! Daemon state shared by the workers and D-Bus: the config plus what is known
//! about each device right now.

use crate::battery::LowBattery;
use crate::exec::Executor;
use crate::profiles::APP_ERROR_PREFIX;
use crate::receivers::Receivers;
use crate::validate::Caps;
use crate::worker::{DIRECT_INDEX, WorkerMsg};
use hidpp::discover::HidNode;
use hidpp::features::battery::Battery;
use hidpp::features::dpi::DpiRange;
use hidpp::pairing::Paired;
use hidpp::receiver::BOLT_PRODUCT_ID;
use hidra_config::{
    BatteryView, CapsView, ChannelsView, Config, ControlView, DeviceConfig, DeviceView, DpiView,
    GESTURE_THRESHOLD_DEFAULT, PairingView, Settings,
};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::sync::mpsc;

/// The bus of a Bluetooth node, and the MX Master 3S there.
const BUS_BLUETOOTH: u16 = 0x0005;
const MX_MASTER_3S_BLUETOOTH: u16 = 0xB034;

/// The worker that owns the device, the device's index there, and the worker's id (unique in
/// the process): send it `WorkerMsg`s. The index alone says nothing when two receivers are
/// plugged in.
pub type DeviceHandle = (mpsc::Sender<WorkerMsg>, u8, u64);

/// Called with (device name, percent) when a device turns low.
pub type LowBatteryHook = Box<dyn Fn(&str, u8) + Send>;

pub struct Live {
    pub name: String,
    pub online: bool,
    pub battery: Option<Battery>,
    /// What the device can do, as read at its last bring-up.
    pub caps: Option<Caps>,
    /// Config fields skipped or not applied at the last bring-up, or why it was given up.
    pub errors: Vec<String>,
    /// `None` while offline.
    pub handle: Option<DeviceHandle>,
    /// The Easy-Switch channels at the last full setup; `None` if it could not read them.
    pub channels: Option<ChannelsView>,
}

impl Live {
    /// Whether the device is online through that device of that worker, or through none.
    pub fn owned_by(&self, worker: u64, index: u8) -> bool {
        self.handle
            .as_ref()
            .is_none_or(|h| (h.2, h.1) == (worker, index))
    }
}

/// What the service tells its clients besides `DeviceChanged`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Pairing,
    Receivers,
}

/// Hidra's own application id: the app you come back from is the one to offer, not this.
pub const HIDRA_APP_ID: &str = "io.github.giorgiomedico.Hidra.desktop";

/// What the last saved import changed, kept in memory for `UndoImport`.
pub struct Undo {
    /// The config as it was before the import.
    pub before: Config,
    /// The ids the import added.
    pub added: BTreeSet<String>,
}

pub struct State {
    pub config: Config,
    /// `None` before the first import, and after it was undone.
    pub undo: Option<Undo>,
    pub config_path: PathBuf,
    /// The config file was unusable: never write it.
    pub read_only: bool,
    /// The config file was invalid and moved aside, and the user has changed nothing since.
    pub config_set_aside: bool,
    /// Key: unit id, as in `config.devices`.
    pub live: BTreeMap<String, Live>,
    /// Every worker that has a device, by unit id, one handle each, the last to set it up
    /// last. A worker's goes when the device leaves it, whoever owns it then.
    handles: BTreeMap<String, Vec<DeviceHandle>>,
    /// The application in front, `None` for no application or one the daemon was not told of.
    pub active_app: Option<String>,
    /// The last application that was in front, other than Hidra and none; for `LastApp`.
    pub last_app: Option<String>,
    /// One low-battery monitor per device id.
    pub low_battery: BTreeMap<String, LowBattery>,
    /// Set by `shutdown`: no worker starts after it, and every registered one undoes its devices.
    pub stopping: bool,
    /// The virtual input device could not be created yet.
    pub input_no_access: bool,
    /// Carries out the actions, on the virtual input device. Without it nothing is diverted.
    pub exec: Option<Executor>,
    /// Nodes of the udev rule whose last open was refused for lack of permission.
    denied_nodes: BTreeSet<PathBuf>,
    /// Bluetooth nodes refused once: the next refusal in a row counts.
    refused_once: BTreeSet<PathBuf>,
    // shortcut: a worker that ended leaves its (dead) sender here; a failed send skips it. Prune if replugging in a loop ever matters.
    /// One sender per worker, registered when it starts.
    pub workers: Vec<mpsc::Sender<WorkerMsg>>,
    /// The receivers and the one pairing session.
    pub receivers: Receivers,
    /// Devices of an unpair that may or may not have worked, with the receiver: removed if the
    /// next list of that receiver lacks them.
    unsure: BTreeMap<String, String>,
    on_change: Box<dyn Fn(&str) + Send>,
    on_signal: Box<dyn Fn(Signal) + Send>,
    on_low_battery: LowBatteryHook,
}

impl State {
    pub fn new(
        config: Config,
        config_path: PathBuf,
        read_only: bool,
        on_change: Box<dyn Fn(&str) + Send>,
    ) -> State {
        State {
            config,
            undo: None,
            config_path,
            read_only,
            config_set_aside: false,
            live: BTreeMap::new(),
            handles: BTreeMap::new(),
            active_app: None,
            last_app: None,
            low_battery: BTreeMap::new(),
            stopping: false,
            input_no_access: false,
            exec: None,
            denied_nodes: BTreeSet::new(),
            refused_once: BTreeSet::new(),
            workers: Vec::new(),
            receivers: Receivers::default(),
            unsure: BTreeMap::new(),
            on_change,
            on_signal: Box::new(|_| {}),
            on_low_battery: Box::new(|_, _| {}),
        }
    }

    /// The hook runs with the State lock held: it must never block or touch State.
    pub fn set_on_change(&mut self, f: Box<dyn Fn(&str) + Send>) {
        self.on_change = f;
    }

    /// Like `set_on_change`, for `Signal`.
    pub fn set_on_signal(&mut self, f: Box<dyn Fn(Signal) + Send>) {
        self.on_signal = f;
    }

    /// Called with (device name, percent) when a device turns low. Runs with the
    /// State lock held: it must only queue the event, never block or touch State.
    pub fn set_on_low_battery(&mut self, f: LowBatteryHook) {
        self.on_low_battery = f;
    }

    pub fn low_battery(&self, name: &str, percent: u8) {
        (self.on_low_battery)(name, percent);
    }

    pub fn changed(&self, id: &str) {
        (self.on_change)(id);
    }

    pub fn signal(&self, signal: Signal) {
        (self.on_signal)(signal);
    }

    /// `Some(true)`: a receiver lists the device. `Some(false)`: the user removed it in Hidra
    /// and no list has it. `None`: neither, which says nothing (another receiver may be
    /// plugged in, or it was paired outside Hidra).
    pub fn paired(&self, id: &str) -> Option<bool> {
        if self.receivers.listed(id) {
            return Some(true);
        }
        let removed = self.config.devices.get(id).is_some_and(|d| d.removed);
        removed.then_some(false)
    }

    /// Runs `change` on the receivers; a device whose `paired` goes from yes to no or back gets
    /// a `DeviceChanged`, and `ReceiversChanged` goes out when `change` says the lists changed.
    /// A device that turns known or unknown (a receiver came or went) is told by that signal.
    /// `list_read`: `change` is a new list of that receiver, which settles the unpairs of it
    /// that were not sure.
    fn receivers_changed(
        &mut self,
        list_read: Option<&str>,
        change: impl FnOnce(&mut Receivers) -> bool,
    ) {
        let ids: Vec<String> = self.config.devices.keys().cloned().collect();
        let before: Vec<Option<bool>> = ids.iter().map(|id| self.paired(id)).collect();
        let changed = change(&mut self.receivers);
        self.settle_removed(&ids, list_read);
        for (id, was) in ids.iter().zip(before) {
            let now = self.paired(id);
            if was.is_some() && now.is_some() && now != was {
                self.changed(id);
            }
        }
        if changed {
            self.signal(Signal::Receivers);
        }
    }

    /// A device in a list is not removed (any more); one whose unpair was not sure is removed
    /// when the list has no longer got it.
    fn settle_removed(&mut self, ids: &[String], list_read: Option<&str>) {
        let mut dirty = false;
        for id in ids {
            let listed = self.receivers.listed(id);
            let from = list_read.is_some_and(|rx| self.unsure.get(id).is_some_and(|u| u == rx));
            let unsure = from && self.unsure.remove(id).is_some() && !self.on_direct_node(id);
            let Some(device) = self.config.devices.get_mut(id) else {
                continue;
            };
            if device.removed == listed && (listed || unsure) {
                device.removed = !listed;
                dirty = true;
            }
        }
        if dirty {
            self.save_logged();
        }
    }

    fn save_logged(&self) {
        if let Err(e) = self.save() {
            eprintln!("hidrad: cannot save {}: {e}", self.config_path.display());
        }
    }

    /// An unpair done through Hidra on `receiver` ended: the device is removed if no list has it
    /// now. `sure`: the list was read after it; if not, the next list of that receiver tells.
    pub fn unpaired_here(&mut self, receiver: &str, unit_id: &str, sure: bool) {
        let id = (self.config.devices.keys())
            .find(|id| id.eq_ignore_ascii_case(unit_id))
            .cloned();
        let Some(id) = id else {
            return;
        };
        if self.receivers.listed(&id) {
            if !sure {
                self.unsure.insert(id, receiver.to_string());
            }
            return;
        }
        if self.on_direct_node(&id) {
            return;
        }
        if let Some(device) = self.config.devices.get_mut(&id)
            && !std::mem::replace(&mut device.removed, true)
        {
            self.save_logged();
            self.changed(&id);
        }
    }

    /// Whether the device is online through a node of its own: it is here, whatever a receiver
    /// says.
    fn on_direct_node(&self, id: &str) -> bool {
        let live = self.live.get(id).filter(|l| l.online);
        live.and_then(|l| l.handle.as_ref())
            .is_some_and(|h| h.1 == DIRECT_INDEX)
    }

    /// A read of a receiver's list; a receiver is known from its first.
    pub fn receiver_list(&mut self, id: &str, list: Vec<Paired>, worker: &mpsc::Sender<WorkerMsg>) {
        self.receivers_changed(Some(id), |r| r.set_list(id, list, worker));
    }

    pub fn receiver_online(&mut self, id: &str, slot: u8, online: bool) {
        self.receivers_changed(None, |r| r.set_online(id, slot, online));
    }

    /// The receiver is gone, and its session with it.
    pub fn receiver_gone(&mut self, id: &str) {
        self.receivers_changed(None, |r| r.remove(id));
        if self.receivers.release(id) {
            self.signal(Signal::Pairing);
        }
    }

    /// The view of the session changed.
    pub fn set_pairing(&mut self, view: PairingView) {
        if self.receivers.set_pairing(view) {
            self.signal(Signal::Pairing);
        }
    }

    /// The view of the session, from the worker of receiver `id`: ignored when the session is
    /// another receiver's.
    pub fn publish_pairing(&mut self, id: &str, view: PairingView) {
        if self.receivers.publish(id, view) {
            self.signal(Signal::Pairing);
        }
    }

    /// The virtual input device is there: for the workers still to start and for those that
    /// started without it.
    pub fn set_output(&mut self, exec: Executor) {
        for worker in &self.workers {
            // Fails only for a worker that already ended.
            let _ = worker.send(WorkerMsg::Output(exec.clone()));
        }
        self.exec = Some(exec);
        self.input_no_access = false;
    }

    /// The application in front changed. Each online device whose settings differ between the
    /// old application and the new one is asked to switch; the others are not touched.
    pub fn set_active_app(&mut self, app: Option<String>) {
        if self.active_app == app {
            return;
        }
        if let Some(a) = app.as_ref().filter(|a| *a != HIDRA_APP_ID) {
            self.last_app = Some(a.clone());
        }
        let before = std::mem::replace(&mut self.active_app, app);
        let now = self.active_app.as_deref();
        for (id, device) in &self.config.devices {
            if device.effective(before.as_deref()) == device.effective(now) {
                continue;
            }
            let handle = self.live.get(id).filter(|l| l.online);
            if let Some((worker, index, _)) = handle.and_then(|l| l.handle.as_ref()) {
                // Fails only for a worker that already ended.
                let _ = worker.send(WorkerMsg::Switch { index: *index });
            }
        }
    }

    /// What a device gets now: the default settings, with the profile of the application in
    /// front laid over them. `None` for a device that is not in the config.
    pub fn effective(&self, id: &str) -> Option<Settings> {
        let device = self.config.devices.get(id)?;
        Some(device.effective(self.active_app.as_deref()))
    }

    /// Replaces the errors that come from an application profile; signals when they changed.
    pub fn set_app_errors(&mut self, id: &str, owner: (u64, u8), errors: Vec<String>) {
        let Some(live) = self.live.get_mut(id) else {
            return;
        };
        if !live.owned_by(owner.0, owner.1) {
            return;
        }
        let keep = |e: &String| !e.starts_with(APP_ERROR_PREFIX);
        let mut all: Vec<String> = live.errors.iter().filter(|e| keep(e)).cloned().collect();
        all.extend(errors);
        if all != live.errors {
            live.errors = all;
            self.changed(id);
        }
    }

    /// Records how opening `node` went. Only what the udev rule covers counts as denied: a
    /// Bolt receiver and the MX Master 3S by Bluetooth, because Hidra supports no other. The
    /// rights of a Bluetooth node arrive a moment after it: it counts from the second refusal.
    pub fn note_open<T>(&mut self, node: &HidNode, opened: &hidpp::Result<T>) {
        let bluetooth = node.bus == BUS_BLUETOOTH && node.product == MX_MASTER_3S_BLUETOOTH;
        let covered = bluetooth || node.product == BOLT_PRODUCT_ID;
        if !covered || !matches!(opened, Err(hidpp::Error::Access(_))) {
            self.denied_nodes.remove(&node.path);
            self.refused_once.remove(&node.path);
        } else if !bluetooth || !self.refused_once.insert(node.path.clone()) {
            self.denied_nodes.insert(node.path.clone());
        }
    }

    /// Forgets the nodes that are no longer there.
    pub fn forget_nodes(&mut self, current: &[PathBuf]) {
        self.denied_nodes.retain(|path| current.contains(path));
        self.refused_once.retain(|path| current.contains(path));
    }

    pub fn receiver_no_access(&self) -> bool {
        !self.denied_nodes.is_empty()
    }

    /// Writes the config file, unless read-only.
    pub fn save(&self) -> io::Result<()> {
        if self.read_only {
            return Ok(());
        }
        hidra_config::save(&self.config_path, &self.config)
    }

    /// Records a device that was just brought up. `snapshot` is its current
    /// settings, adopted as its default when the device is not in the config yet.
    pub fn device_up(&mut self, id: &str, live: Live, snapshot: Option<Settings>) {
        if let Some(default) = snapshot
            && !self.config.devices.contains_key(id)
        {
            let name = live.name.clone();
            self.config.devices.insert(
                id.to_string(),
                DeviceConfig {
                    name,
                    default,
                    gesture_threshold: None,
                    apps: Default::default(),
                    removed: false,
                },
            );
            self.save_logged();
        }
        if let Some(handle) = &live.handle {
            let handles = self.handles.entry(id.to_string()).or_default();
            handles.retain(|h| h.2 != handle.2);
            handles.push(handle.clone());
        }
        let mut live = live;
        // What the last setup read stays until a read says otherwise.
        live.channels = live
            .channels
            .or_else(|| self.live.get(id).and_then(|l| l.channels.clone()));
        self.live.insert(id.to_string(), live);
        self.changed(id);
    }

    /// A setup of the device ended well and nothing took the device away meanwhile: it is
    /// there, whatever it was removed for. (`device_up` cannot tell: a setup that an unpair
    /// ended calls it too.)
    pub fn device_is_back(&mut self, id: &str) {
        if let Some(device) = self.config.devices.get_mut(id)
            && std::mem::take(&mut device.removed)
        {
            self.save_logged();
            self.changed(id);
        }
    }

    /// The Easy-Switch channels as the device has them now; told to clients only if they
    /// differ from what was shown.
    pub fn set_channels(&mut self, id: &str, channels: ChannelsView) {
        if let Some(live) = self.live.get_mut(id)
            && live.channels.as_ref() != Some(&channels)
        {
            live.channels = Some(channels);
            self.changed(id);
        }
    }

    /// A setup was given up: `error` stays until the next one that works. The device may be
    /// in the config only, if none worked since the start.
    pub fn setup_failed(&mut self, id: &str, owner: (u64, u8), error: String) {
        let Some(device) = self.config.devices.get(id) else {
            return;
        };
        // Another slot has the device by now: this one's failure is not its news.
        if self
            .live
            .get(id)
            .is_some_and(|l| !l.owned_by(owner.0, owner.1))
        {
            return;
        }
        let live = self.live.entry(id.to_string()).or_insert_with(|| Live {
            name: device.name.clone(),
            online: false,
            battery: None,
            caps: None,
            errors: Vec::new(),
            handle: None,
            channels: None,
        });
        live.errors = vec![error];
        self.changed(id);
    }

    /// The device just said who it is to `worker`, so no other worker has it, even one that missed
    /// that it left. One whose setup ends later records itself again.
    pub fn seen_at(&mut self, id: &str, worker: u64) {
        if let Some(handles) = self.handles.get_mut(id) {
            handles.retain(|h| h.2 == worker);
        }
    }

    /// The device left `slot` of `worker` (`None`: the whole worker, which is gone). State is by
    /// unit id and a worker's devices are by worker and index: a device that came back through
    /// another slot, or another receiver, is not taken offline by the one it left. If that one
    /// owned it, the last other that has it gets it back: a setup of the one it left may have
    /// ended after its own.
    pub fn set_offline(&mut self, id: &str, worker: u64, slot: Option<u8>) {
        let left = |h: &DeviceHandle| h.2 == worker && slot.is_none_or(|i| h.1 == i);
        let handles = self.handles.entry(id.to_string()).or_default();
        handles.retain(|h| !left(h));
        let Some(live) = self.live.get_mut(id) else {
            return;
        };
        if !live.online || !live.handle.as_ref().is_none_or(left) {
            return;
        }
        // What the other setup recorded is not this worker's, so it sets the device up again.
        // The send fails only for a worker that ended without saying so: it has nothing.
        while let Some(next) = handles.last()
            && next.0.send(WorkerMsg::Apply { index: next.1 }).is_err()
        {
            handles.pop();
        }
        live.handle = handles.last().cloned();
        live.online = live.handle.is_some();
        self.changed(id);
    }

    pub fn set_battery(&mut self, id: &str, battery: Battery) {
        if let Some(live) = self.live.get_mut(id) {
            live.battery = Some(battery);
            self.changed(id);
        }
    }

    pub fn view(&self, id: &str) -> Option<DeviceView> {
        let device = self.config.devices.get(id)?;
        let live = self.live.get(id);
        Some(DeviceView {
            id: id.to_string(),
            name: live.map_or(&device.name, |l| &l.name).clone(),
            online: live.is_some_and(|l| l.online),
            battery: live.and_then(|l| l.battery).map(|b| battery_view(&b)),
            settings: device.default.clone(),
            apps: device.apps.clone(),
            caps: live.and_then(|l| Some(caps_view(l.caps.as_ref()?, l.channels.clone()))),
            gesture_threshold: device
                .gesture_threshold
                .unwrap_or(GESTURE_THRESHOLD_DEFAULT),
            errors: live.map_or_else(Vec::new, |l| l.errors.clone()),
            paired: self.paired(id),
        })
    }

    /// Every device in the config, online or not.
    pub fn views(&self) -> Vec<DeviceView> {
        self.config
            .devices
            .keys()
            .filter_map(|id| self.view(id))
            .collect()
    }
}

fn caps_view(caps: &Caps, channels: Option<ChannelsView>) -> CapsView {
    CapsView {
        dpi: caps.dpi_range.as_ref().map(|r| match r {
            DpiRange::Steps { min, max, step } => DpiView::Steps {
                min: *min,
                max: *max,
                step: *step,
            },
            DpiRange::List(list) => DpiView::List { list: list.clone() },
        }),
        controls: caps
            .controls
            .iter()
            .map(|c| ControlView {
                cid: c.cid,
                divertable: c.divertable(),
                raw_xy: c.raw_xy(),
                virtual_: c.virtual_control(),
            })
            .collect(),
        thumb_wheel: caps.thumb_wheel,
        hosts: caps.hosts,
        wheel_by_system: caps.system_wheel,
        channels,
    }
}

pub(crate) fn battery_view(b: &Battery) -> BatteryView {
    BatteryView {
        percent: b.percent,
        level: format!("{:?}", b.level),
        charging: format!("{:?}", b.charging),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{ID, fixture};
    use hidpp::pairing::Kind;

    fn entry(slot: u8, unit_id: &str) -> Paired {
        Paired {
            slot,
            unit_id: unit_id.into(),
            kind: Kind::Mouse,
            name: "Mouse".into(),
            online: false,
        }
    }

    fn list(state: &mut State, receiver: &str, ids: &[&str]) {
        let (tx, _rx) = mpsc::channel();
        let list = (1u8..).zip(ids).map(|(s, id)| entry(s, id)).collect();
        state.receiver_list(receiver, list, &tx);
    }

    fn on_disk_removed(path: &std::path::Path) -> bool {
        std::fs::read_to_string(path).unwrap().contains("removed")
    }

    #[test]
    fn a_device_nobody_removed_is_not_hidden_whatever_the_lists_say() {
        let f = fixture("removed_none", false, false);
        let mut state = crate::worker::lock(&f.api.state);
        assert_eq!(state.paired(ID), None);
        list(&mut state, "r", &["B0000001"]);
        assert_eq!(state.paired(ID), None);
        list(&mut state, "r", &[ID]);
        assert_eq!(state.paired(ID), Some(true));
        list(&mut state, "r", &[]);
        assert_eq!(state.paired(ID), None);
    }

    #[test]
    fn an_unpair_that_leaves_no_slot_with_the_id_removes_the_device_for_good() {
        let f = fixture("removed_set", false, false);
        let mut state = crate::worker::lock(&f.api.state);
        list(&mut state, "r", &[ID]);
        list(&mut state, "r", &[]);
        state.unpaired_here("r", ID, true);
        assert_eq!(state.paired(ID), Some(false));
        assert!(on_disk_removed(&f.path), "not saved");
        // A restart: the config has it, no receiver is known yet.
        let config = hidra_config::load(&f.path);
        let hidra_config::LoadOutcome::Loaded(config) = config else {
            panic!("{config:?}")
        };
        assert!(config.devices[ID].removed);
        // The same with another receiver present that does not list it.
        list(&mut state, "other", &["B0000001"]);
        assert_eq!(state.paired(ID), Some(false));
    }

    #[test]
    fn an_id_still_in_a_slot_or_on_a_receiver_is_not_removed() {
        let f = fixture("removed_still", false, false);
        let mut state = crate::worker::lock(&f.api.state);
        list(&mut state, "r", &[ID]);
        state.unpaired_here("r", ID, true);
        assert_eq!(
            (state.paired(ID), on_disk_removed(&f.path)),
            (Some(true), false)
        );
        list(&mut state, "other", &[ID]);
        list(&mut state, "r", &[]);
        state.unpaired_here("r", ID, true);
        assert_eq!(
            (state.paired(ID), on_disk_removed(&f.path)),
            (Some(true), false)
        );
    }

    #[test]
    fn an_unpair_not_known_to_have_worked_counts_when_a_later_list_shows_it_gone() {
        let f = fixture("removed_later", false, false);
        let mut state = crate::worker::lock(&f.api.state);
        list(&mut state, "r", &[ID]);
        state.unpaired_here("r", ID, false);
        assert_eq!(state.paired(ID), Some(true));
        list(&mut state, "r", &[]);
        assert_eq!(state.paired(ID), Some(false));
        assert!(on_disk_removed(&f.path));
        // A later list that still has it: it was not unpaired, and a removal by another
        // program afterwards is not Hidra's.
        let f = fixture("removed_later_still", false, false);
        let mut state = crate::worker::lock(&f.api.state);
        list(&mut state, "r", &[ID]);
        state.unpaired_here("r", ID, false);
        list(&mut state, "r", &[ID]);
        list(&mut state, "r", &[]);
        assert_eq!(state.paired(ID), None);
    }

    #[test]
    fn another_receivers_list_does_not_settle_an_unsure_unpair() {
        let f = fixture("removed_other_list", false, false);
        let mut state = crate::worker::lock(&f.api.state);
        list(&mut state, "r", &[ID]);
        state.unpaired_here("r", ID, false);
        list(&mut state, "other", &["B0000001"]);
        list(&mut state, "r", &[]);
        assert_eq!(state.paired(ID), Some(false), "r's list settles it");
        let f = fixture("removed_other_list_2", false, false);
        let mut state = crate::worker::lock(&f.api.state);
        list(&mut state, "r", &[ID]);
        state.unpaired_here("r", ID, false);
        list(&mut state, "other", &[]);
        assert_eq!(
            state.paired(ID),
            Some(true),
            "not settled by another receiver"
        );
        list(&mut state, "r", &[]);
        assert_eq!(state.paired(ID), Some(false));
    }

    #[test]
    fn a_removed_device_in_a_list_or_online_is_not_removed_any_more() {
        for online in [false, true] {
            let f = fixture("removed_back", false, false);
            let mut state = crate::worker::lock(&f.api.state);
            list(&mut state, "r", &[]);
            state.unpaired_here("r", ID, true);
            assert!(on_disk_removed(&f.path));
            if online {
                state.device_is_back(ID);
            } else {
                list(&mut state, "r", &[ID]);
            }
            assert_eq!(state.paired(ID), if online { None } else { Some(true) });
            assert!(!state.config.devices[ID].removed, "online {online}");
            assert!(!on_disk_removed(&f.path), "online {online}");
        }
    }

    #[test]
    fn a_device_that_is_back_tells_the_clients_once() {
        let f = fixture("removed_back_signal", false, false);
        let mut state = crate::worker::lock(&f.api.state);
        list(&mut state, "r", &[]);
        state.unpaired_here("r", ID, true);
        let before = f.changes.load(std::sync::atomic::Ordering::SeqCst);
        state.device_is_back(ID);
        assert_eq!(
            f.changes.load(std::sync::atomic::Ordering::SeqCst),
            before + 1
        );
        state.device_is_back(ID);
        assert_eq!(
            f.changes.load(std::sync::atomic::Ordering::SeqCst),
            before + 1
        );
    }

    #[test]
    fn a_config_that_cannot_be_written_still_has_the_device_removed_in_memory() {
        let f = fixture("removed_read_only", false, true);
        let before = std::fs::read_to_string(&f.path).unwrap();
        let mut state = crate::worker::lock(&f.api.state);
        list(&mut state, "r", &[]);
        state.unpaired_here("r", ID, true);
        assert_eq!(state.paired(ID), Some(false));
        assert_eq!(std::fs::read_to_string(&f.path).unwrap(), before);
    }

    /// The worker `worker` records the device as online at `index`.
    fn up(state: &mut State, index: u8, worker: u64) -> mpsc::Receiver<WorkerMsg> {
        let (tx, rx) = mpsc::channel();
        let live = Live {
            name: "Mouse".into(),
            online: true,
            battery: None,
            caps: None,
            errors: Vec::new(),
            handle: Some((tx, index, worker)),
            channels: None,
        };
        state.device_up(ID, live, None);
        rx
    }

    #[test]
    fn a_device_online_by_a_node_of_its_own_is_not_removed_with_its_receiver_slot() {
        for sure in [true, false] {
            let f = fixture("removed_direct", false, false);
            let mut state = crate::worker::lock(&f.api.state);
            list(&mut state, "r", &[ID]);
            let _node = up(&mut state, DIRECT_INDEX, 1);
            if sure {
                list(&mut state, "r", &[]);
                state.unpaired_here("r", ID, true);
            } else {
                state.unpaired_here("r", ID, false);
                list(&mut state, "r", &[]);
            }
            assert_eq!(state.paired(ID), None, "sure {sure}");
            assert!(!on_disk_removed(&f.path), "sure {sure}");
        }
    }

    #[test]
    fn a_device_is_not_given_to_a_worker_that_ended() {
        let f = fixture("dead_worker", false, false);
        let mut state = crate::worker::lock(&f.api.state);
        drop(up(&mut state, DIRECT_INDEX, 1));
        let _receiver = up(&mut state, 1, 2);
        state.set_offline(ID, 2, Some(1));
        assert!(!state.live[ID].online);
    }
}
