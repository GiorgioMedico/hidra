//! One worker per receiver node: bring every online device up (snapshot or
//! apply its settings), then follow the node's notifications until it goes away.

use crate::apply::{apply, snapshot};
use crate::divert;
use crate::exec::{Executor, Target};
use crate::input::{Bindings, InputState};
use crate::state::{Live, State};
use crate::validate::{Caps, sanitize};
use hidpp::device::Device;
use hidpp::events::{self, Event, FeatureMap};
use hidpp::features::battery::{self, Battery};
use hidpp::features::dpi::{self, DpiRange};
use hidpp::features::{THUMB_WHEEL, fw, host, name, reprog};
use hidpp::receiver::{self, BOLT_PRODUCT_ID, PING_TIMEOUT, Slot};
use hidpp::{Channel, Report};
use hidra_config::{GESTURE_THRESHOLD_DEFAULT, Settings};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

/// A reconnect often emits both the 0x41 link-up and the 0x1D4B reconfigure
/// notification: bring the device up once for both.
pub const REAPPLY_DEBOUNCE: Duration = Duration::from_millis(500);
/// A bring-up that failed, or left a setting unapplied, is tried again this
/// many times, this long apart (the device is often busy with another program).
const MAX_RETRIES: u32 = 3;
const RETRY_DELAY: Duration = Duration::from_secs(1);
/// Handling one input event takes longer than this: it is logged.
const SLOW_HANDLING: Duration = Duration::from_millis(10);

/// Milliseconds since the first traced event, for reading event spacing in the log.
fn trace_clock() -> u128 {
    static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_millis()
}

/// `HIDRA_TRACE_INPUT=1` logs every event, every intent and its handling time, for hardware checks.
fn trace_input() -> bool {
    static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRACE.get_or_init(|| std::env::var_os("HIDRA_TRACE_INPUT").is_some_and(|v| v == "1"))
}
/// `first_foreign` key for the thumb wheel, which has no CID (0 is never a real one).
const THUMB_KEY: u16 = 0;
/// Device index of a directly connected (USB/Bluetooth) device.
const DIRECT_INDEX: u8 = 0xFF;

/// Everything a worker thread reacts to.
pub enum WorkerMsg {
    /// A report from the node (the forwarder thread moves them in).
    Report(Report),
    /// The config changed: bring the device at `index` up again.
    Apply { index: u8 },
    /// The virtual input device, for a worker that started without it.
    Output(Executor),
    /// Undo the diversion of every online device of this worker, then send on `done`.
    /// Queued behind any bring-up in flight, so it undoes what that bring-up diverted.
    Shutdown { done: mpsc::Sender<()> },
    /// The node went away; sent by the forwarder after the last report.
    Disconnected,
}

/// What the worker knows about the device at one index.
struct Known {
    id: String,
    features: FeatureMap,
    /// Last successful bring-up; cleared when the link goes down.
    brought_up: Option<Instant>,
    caps: Caps,
    bindings: Bindings,
    input: InputState,
    target: Target,
}

impl Known {
    /// A device just opened. `previous` is what the worker knew of this index: the same
    /// device keeps its last good caps and bindings until the new ones are committed,
    /// because a failed bring-up leaves its diversion as it was and the shutdown undo
    /// needs those caps.
    fn new(id: String, dev: &Arc<Device>, previous: Option<Known>) -> Known {
        let (caps, bindings) = previous.filter(|p| p.id == id).map_or_else(
            || (Caps::default(), Bindings::none()),
            |p| (p.caps, p.bindings),
        );
        Known {
            id,
            features: FeatureMap::of(dev),
            brought_up: None,
            caps,
            bindings,
            input: InputState::default(),
            target: Target {
                dev: dev.clone(),
                smartshift_threshold: None,
            },
        }
    }
}

/// What a bring-up wants from the shared state, read under one lock.
struct Wanted {
    /// `None`: the device is not in the config yet.
    settings: Option<Settings>,
    threshold: u16,
    battery: Option<Battery>,
    dpi_range: Option<DpiRange>,
}

/// How far a bring-up got: failed steps, and whether another attempt could do better.
struct Progress {
    complete: bool,
    errors: Vec<String>,
}

impl Progress {
    /// Logs a failed step. `retry` says that a later attempt may succeed.
    fn failed(&mut self, id: &str, what: &str, e: &hidpp::Error, retry: bool) {
        eprintln!("hidrad: {id}: cannot apply {what}: {e}");
        self.errors.push(format!("{what}: {e}"));
        self.complete &= !retry;
    }
}

/// A bring-up waiting for its next attempt.
struct Retry {
    due: Instant,
    /// Attempts still allowed, this one included.
    left: u32,
}

struct Worker {
    channel: Arc<Channel>,
    state: Arc<Mutex<State>>,
    /// Without it (no uinput) nothing is diverted.
    exec: Option<Executor>,
    /// Handed out in `Live::handle` so D-Bus can reach this worker.
    tx: mpsc::Sender<WorkerMsg>,
    known: HashMap<u8, Known>,
    retries: HashMap<u8, Retry>,
    /// Controls already reported as diverted by another program.
    foreign: HashSet<u16>,
    /// Set by `Shutdown`: nothing is brought up (or diverted) again.
    stopping: bool,
}

/// Releases every held key when dropped, so a panicking worker leaves none down.
struct ReleaseOnDrop(Option<Executor>);

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        if let Some(exec) = &self.0 {
            exec.release_all();
        }
    }
}

/// True the first time `cid` is seen.
fn first_foreign(seen: &mut HashSet<u16>, cid: u16) -> bool {
    seen.insert(cid)
}

pub fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Returns when the channel disconnects, after marking its devices offline.
pub fn run(channel: Arc<Channel>, product: u16, state: Arc<Mutex<State>>) {
    // Subscribe before any I/O so no notification is lost.
    let reports = channel.subscribe();
    let (tx, msgs) = mpsc::channel();
    let exec = {
        // Under the lock `shutdown` sets `stopping` with: this worker is either
        // messaged by it or never starts. `set_output` holds it too: this worker finds
        // the output here or gets it in a message.
        let mut state = lock(&state);
        if state.stopping {
            return;
        }
        state.workers.push(tx.clone());
        state.exec.clone()
    };
    let forward = tx.clone();
    thread::spawn(move || {
        for report in reports {
            if forward.send(WorkerMsg::Report(report)).is_err() {
                return;
            }
        }
        // The worker is gone when this fails: nobody is left to tell.
        let _ = forward.send(WorkerMsg::Disconnected);
    });
    let mut release = ReleaseOnDrop(exec.clone());
    let mut worker = Worker {
        channel,
        state,
        exec,
        tx,
        known: HashMap::new(),
        retries: HashMap::new(),
        foreign: HashSet::new(),
        stopping: false,
    };
    if product == BOLT_PRODUCT_ID
        && let Err(e) = receiver::ensure_wireless_notifications(&worker.channel)
    {
        eprintln!("hidrad: cannot enable receiver notifications: {e}");
    }
    worker.start(product);
    loop {
        // Nothing pending: block until a message, so an offline mouse costs nothing.
        let next = match worker.next_retry() {
            None => msgs.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(due) => msgs.recv_timeout(due.saturating_duration_since(Instant::now())),
        };
        match next {
            Ok(WorkerMsg::Report(report)) => worker.handle(&report),
            Ok(WorkerMsg::Apply { index }) => worker.apply_requested(index),
            Ok(WorkerMsg::Output(exec)) => {
                release.0 = Some(exec.clone());
                worker.output_ready(exec);
            }
            Ok(WorkerMsg::Shutdown { done }) => worker.shutdown(&done),
            Ok(WorkerMsg::Disconnected) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        worker.run_due_retries();
    }
    worker.all_offline();
}

impl Worker {
    /// Brings every online slot up; a slot whose ping timed out is retried later.
    fn start(&mut self, product: u16) {
        let mut silent = Vec::new();
        let online = self.scan_slots(product, &mut silent);
        for index in online {
            self.bring_up(index);
        }
        for index in silent {
            self.schedule_retry(index, MAX_RETRIES);
        }
    }

    fn scan_slots(&self, product: u16, silent: &mut Vec<u8>) -> Vec<u8> {
        if product != BOLT_PRODUCT_ID {
            return vec![DIRECT_INDEX];
        }
        match receiver::scan(&self.channel, PING_TIMEOUT) {
            Ok(slots) => slots
                .into_iter()
                .filter_map(|slot| match slot {
                    Slot::Online { index, .. } => Some(index),
                    Slot::Silent { index } => {
                        silent.push(index);
                        None
                    }
                    Slot::Offline { .. } => None,
                })
                .collect(),
            Err(e) => {
                eprintln!("hidrad: receiver scan failed: {e}");
                Vec::new()
            }
        }
    }

    fn bring_up(&mut self, index: u8) {
        self.attempt(index, MAX_RETRIES);
    }

    /// One bring-up; when it fails and `left` allows, another is scheduled.
    fn attempt(&mut self, index: u8, left: u32) {
        self.retries.remove(&index);
        if self.stopping {
            return;
        }
        let complete = self.try_bring_up(index).unwrap_or_else(|e| {
            eprintln!("hidrad: device {index}: bring-up failed: {e}");
            false
        });
        if !complete {
            self.schedule_retry(index, left);
        }
    }

    fn schedule_retry(&mut self, index: u8, left: u32) {
        if self.stopping {
            return;
        }
        if left == 0 {
            eprintln!("hidrad: device {index}: giving up until it reconnects");
            return;
        }
        let due = Instant::now() + RETRY_DELAY;
        self.retries.insert(index, Retry { due, left });
    }

    fn next_retry(&self) -> Option<Instant> {
        self.retries.values().map(|r| r.due).min()
    }

    fn run_due_retries(&mut self) {
        let now = Instant::now();
        let due: Vec<(u8, u32)> = self
            .retries
            .iter()
            .filter(|(_, r)| r.due <= now)
            .map(|(i, r)| (*i, r.left - 1))
            .collect();
        for (index, left) in due {
            self.attempt(index, left);
        }
    }

    /// Device I/O happens with the state unlocked; the lock is only taken to
    /// read the wanted settings and to record the result. Returns false when a
    /// setting could not be applied: the device is recorded, but not as brought up.
    fn try_bring_up(&mut self, index: u8) -> hidpp::Result<bool> {
        // Keys held for the old bindings go up before they are replaced.
        self.release_held(index);
        let dev = Arc::new(Device::open(self.channel.clone(), index)?);
        let id = fw::identity(&dev)?.unit_id;
        let previous = self.known.remove(&index);
        self.known
            .insert(index, Known::new(id.clone(), &dev, previous));
        let name = name::get(&dev)?;
        let wanted = self.wanted(&id);
        let caps = read_caps(&dev, wanted.dpi_range.clone())?;
        let mut progress = Progress {
            complete: true,
            errors: Vec::new(),
        };
        let (clean, snapshot) = settings_phase(&dev, &id, &wanted, &caps, &mut progress)?;
        // A failed re-read keeps what was known.
        let battery = battery::status(&dev).ok().or(wanted.battery);
        let bindings = match (&clean, &self.exec) {
            (Some(c), Some(_)) => Bindings::compile(c, wanted.threshold),
            _ => Bindings::none(),
        };
        let thumb_cfg = clean.as_ref().and_then(|c| c.thumbwheel.as_ref());
        for (what, e) in divert::write(&dev, &caps, &bindings, thumb_cfg) {
            let transient = matches!(e, hidpp::Error::Timeout | hidpp::Error::Io(_));
            progress.failed(&id, &what, &e, transient);
        }
        let threshold = clean.and_then(|c| c.smartshift).map(|s| s.threshold);
        let live = Live {
            name,
            online: true,
            battery,
            caps: Some(caps.clone()),
            errors: progress.errors,
            handle: Some((self.tx.clone(), index)),
        };
        let mut state = lock(&self.state);
        state.device_up(&id, live, snapshot);
        if let Some(b) = battery {
            check_low_battery(&mut state, &id, &b);
        }
        drop(state);
        if let Some(k) = self.known.get_mut(&index) {
            k.caps = caps;
            k.bindings = bindings;
            k.target.smartshift_threshold = threshold;
            if progress.complete {
                k.brought_up = Some(Instant::now());
            }
        }
        Ok(progress.complete)
    }

    fn wanted(&self, id: &str) -> Wanted {
        let state = lock(&self.state);
        let device = state.config.devices.get(id);
        let old = state.live.get(id);
        Wanted {
            settings: device.map(|d| d.default.clone()),
            threshold: device
                .and_then(|d| d.gesture_threshold)
                .unwrap_or(GESTURE_THRESHOLD_DEFAULT),
            battery: old.and_then(|l| l.battery),
            dpi_range: old.and_then(|l| l.caps.as_ref()?.dpi_range.clone()),
        }
    }

    /// Releases the keys the old input state holds. A device that was never brought
    /// up has nothing held.
    fn release_held(&mut self, index: u8) {
        let (Some(k), Some(exec)) = (self.known.get_mut(&index), &self.exec) else {
            return;
        };
        for intent in k.input.reset(&k.bindings) {
            exec.perform(intent, &k.target);
        }
    }

    /// A config change: the same path as a reconnect, without the debounce.
    fn apply_requested(&mut self, index: u8) {
        if self.known.contains_key(&index) {
            self.bring_up(index);
        } else {
            eprintln!("hidrad: apply for unknown device index {index} ignored");
        }
    }

    /// The virtual input device came after this worker: every online device is brought up
    /// again, now with its buttons. One that is offline gets them when it connects.
    fn output_ready(&mut self, exec: Executor) {
        self.exec = Some(exec);
        for index in self.online() {
            self.bring_up(index);
        }
    }

    /// The indices of the devices that are online.
    fn online(&self) -> Vec<u8> {
        let state = lock(&self.state);
        let is_online = |k: &Known| state.live.get(&k.id).is_some_and(|l| l.online);
        let known = self.known.iter();
        known
            .filter(|(_, k)| is_online(k))
            .map(|(i, _)| *i)
            .collect()
    }

    /// Releases held keys and undoes the diversion of every online device, then
    /// acknowledges. Offline devices are skipped: a write to them would only time out.
    fn shutdown(&mut self, done: &mpsc::Sender<()>) {
        self.stopping = true;
        self.retries.clear();
        for index in self.online() {
            self.release_held(index);
            if let Some(k) = self.known.get(&index) {
                for (what, e) in divert::undo(&k.target.dev, &k.caps) {
                    eprintln!("hidrad: {}: cannot undo {what}: {e}", k.id);
                }
            }
        }
        // Fails only when the caller stopped waiting for the answer.
        let _ = done.send(());
    }

    fn handle(&mut self, report: &Report) {
        let known = &self.known;
        let Some(event) = events::decode(report, |i| known.get(&i).map(|k| k.features)) else {
            return;
        };
        match event {
            Event::Link {
                index,
                online: true,
            }
            | Event::Reconfigure { index } => self.reapply(index),
            Event::Link {
                index,
                online: false,
            } => self.link_down(index),
            Event::Battery { index, battery } => {
                if let Some(k) = self.known.get(&index) {
                    battery_observed(&mut lock(&self.state), &k.id, &battery);
                }
            }
            Event::Buttons { index, .. }
            | Event::RawXy { index, .. }
            | Event::Thumb { index, .. } => self.input_event(index, &event),
        }
    }

    /// Button, raw XY and thumb events go through the device's input state to the executor.
    fn input_event(&mut self, index: u8, event: &Event) {
        let (Some(k), Some(exec)) = (self.known.get_mut(&index), &self.exec) else {
            return;
        };
        let start = Instant::now();
        if trace_input() {
            eprintln!("hidrad: event {} {event:?}", trace_clock());
        }
        let b = &k.bindings;
        let intents = match *event {
            Event::Buttons { cids, .. } => {
                for cid in cids
                    .into_iter()
                    .filter(|c| *c != 0 && !b.buttons.contains_key(c))
                {
                    if first_foreign(&mut self.foreign, cid) {
                        eprintln!(
                            "hidrad: control {cid:#06X} is diverted by another program (logid or Solaar?): both will act on it"
                        );
                    }
                }
                k.input.buttons(b, cids)
            }
            Event::RawXy { dx, dy, .. } => k.input.raw_xy(b, dx, dy),
            Event::Thumb {
                rotation, start, ..
            } => {
                if b.thumb.is_none() && first_foreign(&mut self.foreign, THUMB_KEY) {
                    eprintln!(
                        "hidrad: the thumb wheel is diverted by another program (logid or Solaar?): both will act on it"
                    );
                }
                k.input.thumb(b, rotation, start)
            }
            _ => Vec::new(),
        };
        let trace = trace_input();
        for intent in intents {
            if trace {
                eprintln!("hidrad: input {intent:?}");
            }
            exec.perform(intent, &k.target);
        }
        let took = start.elapsed();
        if trace {
            eprintln!("hidrad: input handled in {} us", took.as_micros());
        }
        if took > SLOW_HANDLING {
            eprintln!("hidrad: slow input handling: {} ms", took.as_millis());
        }
    }

    fn reapply(&mut self, index: u8) {
        let brought_up = self.known.get(&index).and_then(|k| k.brought_up);
        if brought_up.is_some_and(|t| t.elapsed() < REAPPLY_DEBOUNCE) {
            return;
        }
        self.bring_up(index);
    }

    fn link_down(&mut self, index: u8) {
        self.retries.remove(&index);
        self.release_held(index);
        if let Some(k) = self.known.get_mut(&index) {
            k.brought_up = None;
            lock(&self.state).set_offline(&k.id);
        }
    }

    fn all_offline(&self) {
        let mut state = lock(&self.state);
        for k in self.known.values() {
            state.set_offline(&k.id);
        }
    }
}

/// Controls, thumb wheel, hosts and DPI range, in that order of device reads. A control
/// table that cannot be read is an error, not an empty table: that would skip the undo.
fn read_caps(dev: &Device, old_range: Option<DpiRange>) -> hidpp::Result<Caps> {
    let controls = match reprog::controls(dev) {
        Err(hidpp::Error::Unsupported(_)) => Vec::new(),
        r => r?,
    };
    // A failed host or DPI read falls back to the defaults (and the last known range).
    let hosts = host::current(dev).ok().map(|(count, _)| count);
    let dpi_range = dpi::supported(dev).ok().or(old_range);
    Ok(Caps {
        dpi_range,
        controls,
        thumb_wheel: dev.has(THUMB_WHEEL),
        hosts,
    })
}

/// Applies the sanitized settings of a known device, or snapshots a new one. Returns
/// the clean settings (known device) or the snapshot (new device).
fn settings_phase(
    dev: &Device,
    id: &str,
    wanted: &Wanted,
    caps: &Caps,
    progress: &mut Progress,
) -> hidpp::Result<(Option<Settings>, Option<Settings>)> {
    let Some(settings) = &wanted.settings else {
        return Ok((None, Some(snapshot(dev)?)));
    };
    let (clean, skipped) = sanitize(settings, caps);
    for msg in skipped {
        eprintln!("hidrad: {id}: skipped {msg}");
        progress.errors.push(msg);
    }
    for (field, e) in apply(dev, &clean) {
        // A feature the device lacks will not appear on a retry.
        let retry = !matches!(e, hidpp::Error::Unsupported(_));
        progress.failed(id, field, &e, retry);
    }
    Ok((Some(clean), None))
}

/// Records the battery, then checks it for low.
fn battery_observed(state: &mut State, id: &str, battery: &Battery) {
    state.set_battery(id, *battery);
    check_low_battery(state, id, battery);
}

/// Raises the low-battery hook the first time a device turns low.
fn check_low_battery(state: &mut State, id: &str, battery: &Battery) {
    let low = state
        .low_battery
        .entry(id.to_string())
        .or_default()
        .observe(battery);
    if low && let Some(live) = state.live.get(id) {
        state.low_battery(&live.name, battery.percent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::Recorder;
    use evdev::KeyCode;
    use hidpp::MockLink;
    use hidra_config::Action;

    const OPEN_TRACE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../hidpp/tests/traces/mx3s_open.trace"
    );
    const CID: u16 = 0x0053;

    fn keys(names: &[&str]) -> Action {
        Action::Keys {
            keys: names.iter().map(|n| (*n).to_string()).collect(),
        }
    }

    /// A worker whose device at index 1 has `CID` bound to Alt+Left and held down.
    fn worker_holding_alt_left(log: Arc<Mutex<Vec<evdev::InputEvent>>>) -> Worker {
        let trace = std::fs::read_to_string(OPEN_TRACE).unwrap();
        let (r, w) = MockLink::from_trace(&trace);
        let channel = Arc::new(Channel::new(r, w));
        let dev = Arc::new(Device::open(channel.clone(), 1).unwrap());
        let exec = Executor::new(Box::new(Recorder(log)));
        let mut known = Known::new("ID".into(), &dev, None);
        known
            .bindings
            .buttons
            .insert(CID, keys(&["KEY_LEFTALT", "KEY_LEFT"]));
        for intent in known.input.buttons(&known.bindings, [CID, 0, 0, 0]) {
            exec.perform(intent, &known.target);
        }
        let state = State::new(
            hidra_config::Config::default(),
            "unused".into(),
            true,
            Box::new(|_| {}),
        );
        Worker {
            channel,
            state: Arc::new(Mutex::new(state)),
            exec: Some(exec),
            tx: mpsc::channel().0,
            known: HashMap::from([(1, known)]),
            retries: HashMap::new(),
            foreign: HashSet::new(),
            stopping: false,
        }
    }

    #[test]
    fn bring_up_releases_keys_held_for_the_old_bindings() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut worker = worker_holding_alt_left(log.clone());
        let down = log.lock().unwrap().len();
        assert!(down > 0, "the press reached the output");
        worker.release_held(1);
        let events = log.lock().unwrap();
        let released: Vec<u16> = events[down..]
            .iter()
            .filter(|e| e.value() == 0 && e.event_type() == evdev::EventType::KEY)
            .map(|e| e.code())
            .collect();
        assert_eq!(
            released,
            [KeyCode::KEY_LEFT.code(), KeyCode::KEY_LEFTALT.code()]
        );
    }

    #[test]
    fn foreign_diverted_press_is_logged_once() {
        let mut seen = HashSet::new();
        assert!(first_foreign(&mut seen, 0x52));
        assert!(!first_foreign(&mut seen, 0x52));
        assert!(first_foreign(&mut seen, 0x56));
    }

    #[test]
    fn worker_panic_releases_held_keys() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let worker = worker_holding_alt_left(log.clone());
        let down = log.lock().unwrap().len();
        let guard = ReleaseOnDrop(worker.exec.clone());
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = guard;
            panic!("worker died");
        }));
        assert!(panicked.is_err());
        let events = log.lock().unwrap();
        let released: Vec<u16> = events[down..]
            .iter()
            .filter(|e| e.value() == 0 && e.event_type() == evdev::EventType::KEY)
            .map(|e| e.code())
            .collect();
        assert_eq!(
            released,
            [KeyCode::KEY_LEFT.code(), KeyCode::KEY_LEFTALT.code()]
        );
    }
}
