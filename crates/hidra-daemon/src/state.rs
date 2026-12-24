//! Daemon state shared by the workers and D-Bus: the config plus what is known
//! about each device right now.

use crate::battery::LowBattery;
use crate::exec::Executor;
use crate::profiles::APP_ERROR_PREFIX;
use crate::receivers::Receivers;
use crate::validate::Caps;
use crate::worker::WorkerMsg;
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

/// The worker that owns the device, and the device's index: send it `WorkerMsg`s.
pub type DeviceHandle = (mpsc::Sender<WorkerMsg>, u8);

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
    /// Bolt receivers whose last open was refused for lack of permission.
    denied_nodes: BTreeSet<PathBuf>,
    // shortcut: a worker that ended leaves its (dead) sender here; a failed send skips it. Prune if replugging in a loop ever matters.
    /// One sender per worker, registered when it starts.
    pub workers: Vec<mpsc::Sender<WorkerMsg>>,
    /// The receivers and the one pairing session.
    pub receivers: Receivers,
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
            active_app: None,
            last_app: None,
            low_battery: BTreeMap::new(),
            stopping: false,
            input_no_access: false,
            exec: None,
            denied_nodes: BTreeSet::new(),
            workers: Vec::new(),
            receivers: Receivers::default(),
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

    /// Runs `change` on the receivers; a device whose `paired` goes from yes to no or back gets
    /// a `DeviceChanged`, and `ReceiversChanged` goes out when `change` says the lists changed.
    /// A device that turns known or unknown (a receiver came or went) is told by that signal.
    fn receivers_changed(&mut self, change: impl FnOnce(&mut Receivers) -> bool) {
        let ids: Vec<String> = self.config.devices.keys().cloned().collect();
        let before: Vec<Option<bool>> = ids.iter().map(|id| self.receivers.paired(id)).collect();
        let changed = change(&mut self.receivers);
        for (id, was) in ids.iter().zip(before) {
            let now = self.receivers.paired(id);
            if was.is_some() && now.is_some() && now != was {
                self.changed(id);
            }
        }
        if changed {
            self.signal(Signal::Receivers);
        }
    }

    /// A read of a receiver's list; a receiver is known from its first.
    pub fn receiver_list(&mut self, id: &str, list: Vec<Paired>, worker: &mpsc::Sender<WorkerMsg>) {
        self.receivers_changed(|r| r.set_list(id, list, worker));
    }

    pub fn receiver_online(&mut self, id: &str, slot: u8, online: bool) {
        self.receivers_changed(|r| r.set_online(id, slot, online));
    }

    /// The receiver is gone, and its session with it.
    pub fn receiver_gone(&mut self, id: &str) {
        self.receivers_changed(|r| r.remove(id));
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

    /// A device set up through a worker that is no receiver's.
    pub fn note_direct(&mut self, id: &str) {
        self.receivers_changed(|r| {
            r.note_direct(id);
            false
        });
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
            if let Some((worker, index)) = handle.and_then(|l| l.handle.as_ref()) {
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
    pub fn set_app_errors(&mut self, id: &str, errors: Vec<String>) {
        let Some(live) = self.live.get_mut(id) else {
            return;
        };
        let keep = |e: &String| !e.starts_with(APP_ERROR_PREFIX);
        let mut all: Vec<String> = live.errors.iter().filter(|e| keep(e)).cloned().collect();
        all.extend(errors);
        if all != live.errors {
            live.errors = all;
            self.changed(id);
        }
    }

    /// Records how opening `node` went. Only a Bolt receiver counts as denied: the udev rule
    /// covers no other device, because Hidra supports no other.
    pub fn note_open<T>(&mut self, node: &HidNode, opened: &hidpp::Result<T>) {
        if node.product == BOLT_PRODUCT_ID && matches!(opened, Err(hidpp::Error::Access(_))) {
            self.denied_nodes.insert(node.path.clone());
        } else {
            self.denied_nodes.remove(&node.path);
        }
    }

    /// Forgets the nodes that are no longer there.
    pub fn forget_nodes(&mut self, current: &[PathBuf]) {
        self.denied_nodes.retain(|path| current.contains(path));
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
                },
            );
            if let Err(e) = self.save() {
                eprintln!("hidrad: cannot save {}: {e}", self.config_path.display());
            }
        }
        let mut live = live;
        // What the last setup read stays until a read says otherwise.
        live.channels = live
            .channels
            .or_else(|| self.live.get(id).and_then(|l| l.channels.clone()));
        self.live.insert(id.to_string(), live);
        self.changed(id);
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
    pub fn setup_failed(&mut self, id: &str, error: String) {
        let Some(device) = self.config.devices.get(id) else {
            return;
        };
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

    pub fn set_offline(&mut self, id: &str) {
        if let Some(live) = self.live.get_mut(id)
            && live.online
        {
            live.online = false;
            live.handle = None;
            self.changed(id);
        }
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
            paired: self.receivers.paired(id),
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
