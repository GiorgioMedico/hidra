//! One worker per receiver node: set every online device up (snapshot or apply its
//! settings), then follow the node's notifications until it goes away. It never waits for a
//! device while it runs: setups have a thread of their own, see `setup`.

use crate::divert;
use crate::exec::{Executor, Target};
use crate::input::{Bindings, InputState};
use crate::profiles::{Baseline, Switches, Written};
use crate::receiver_ops::{Done, Refused};
use crate::setup::{Outcome, Setup, SwitchFrom};
use crate::state::State;
use crate::validate::Caps;
use hidpp::device::Device;
use hidpp::events::{self, Event, FeatureMap};
use hidpp::features::battery::Battery;
use hidpp::receiver::{self, BOLT_PRODUCT_ID, PING_TIMEOUT, Slot};
use hidpp::{Channel, Report};
use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::resume_unwind;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

mod receiver_side;

/// A reconnect through a receiver often emits both the 0x41 link-up and the 0x1D4B
/// reconfigure notification: set the device up once for both.
pub const REAPPLY_DEBOUNCE: Duration = Duration::from_millis(500);
/// A setup that failed, or left a setting unapplied, is tried again this
/// many times, this long apart (the device is often busy with another program).
const MAX_RETRIES: u32 = 3;
const RETRY_DELAY: Duration = Duration::from_secs(1);
/// The id of the next worker: `Live::handle` tells the workers of two receivers apart by it.
static NEXT_WORKER_ID: AtomicU64 = AtomicU64::new(1);
/// What failed, in the errors of a device whose setup was given up; the app looks for it.
const SETUP_STEP: &str = "setup";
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
pub(crate) const DIRECT_INDEX: u8 = 0xFF;
/// Index a Bluetooth direct device may put in its notices instead (Solaar `base.py`).
const BT_NOTICE_INDEX: u8 = 0x00;
/// Sub ids of an error reply, HID++ 2.0 and 1.0: they name a request, they are no notice.
const ERROR_SUB_IDS: [u8; 2] = [0xFF, 0x8F];
/// Low nibble of the address: the software id of a request, 0 in a notice.
const SW_ID_MASK: u8 = 0x0F;

/// Everything a worker thread reacts to.
pub enum WorkerMsg {
    /// A report from the node (the forwarder thread moves them in).
    Report(Report),
    /// The config changed: set the device at `index` up again.
    Apply { index: u8 },
    /// The application in front changed: the device at `index` goes to the settings for it,
    /// when the focus has settled and no button is held.
    Switch { index: u8 },
    /// The virtual input device, for a worker that started without it.
    Output(Executor),
    /// The setup under way has the device open and has written nothing yet: where its notices
    /// are.
    Opened(FeatureMap),
    /// The setup under way is about to write what the buttons report: this is the device now.
    Bind(Box<Known>),
    /// The setup under way is over.
    SetupEnded,
    /// Undo the diversion of every online device of this worker, then send on `done`.
    /// Waits for the setup under way, so it undoes what that setup diverted.
    Shutdown { done: mpsc::Sender<()> },
    /// The node went away; sent by the forwarder after the last report.
    Disconnected,
    /// The receiver thread finished a request.
    Receiver(Done),
    /// D-Bus: open a pairing session on this receiver.
    StartPairing,
    /// D-Bus: pair the device the discovery listed under this key.
    ChooseDevice(u16),
    /// D-Bus: end the session.
    CancelPairing,
    /// D-Bus: unpair `unit_id` from `slot`. `reply` gets what became of it.
    Unpair {
        slot: u8,
        unit_id: String,
        reply: mpsc::Sender<Result<(), Refused>>,
    },
    /// D-Bus: send the device at `index` to Easy-Switch channel `host` (0-based).
    SwitchChannel {
        index: u8,
        host: u8,
        reply: mpsc::Sender<Result<(), Refused>>,
    },
}

/// What the worker knows about the device at one index.
pub struct Known {
    id: String,
    features: FeatureMap,
    /// Last successful setup; cleared when the link goes down or another setup starts.
    set_up: Option<Instant>,
    /// What the last setup or switch left on the device. `None` whenever that may not be
    /// true: link down, a reconnect, a failed write, another setup asked for.
    written: Option<Written>,
    caps: Caps,
    bindings: Bindings,
    input: InputState,
    target: Target,
}

impl Known {
    pub(crate) fn new(
        id: &str,
        dev: &Arc<Device>,
        caps: Caps,
        bindings: Bindings,
        smartshift_threshold: Option<u8>,
    ) -> Known {
        Known {
            id: id.to_string(),
            features: FeatureMap::of(dev),
            set_up: None,
            written: None,
            caps,
            bindings,
            input: InputState::default(),
            target: Target {
                dev: dev.clone(),
                smartshift_threshold,
            },
        }
    }
}

/// The setup under way.
struct Running {
    index: u8,
    /// Attempts still allowed after this one.
    left: u32,
    /// A switch, not a full setup.
    switch: bool,
    thread: JoinHandle<Outcome>,
    /// Those of its device once it is open: before `Bind` a first setup has nothing else to
    /// read a notice with.
    features: Option<FeatureMap>,
    /// Link and battery events of this device, handled when the setup is over.
    waiting: Vec<Event>,
    /// The device left its slot meanwhile: the setup ends without recording it.
    gone: bool,
    /// The slot was emptied by an unpair done here, of this unit id.
    unpaired: Option<String>,
}

/// A setup waiting for its next attempt.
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
    /// See `HidNode::system_wheel`.
    system_wheel: bool,
    /// Handed out in `Live::handle` so D-Bus can reach this worker.
    tx: mpsc::Sender<WorkerMsg>,
    /// Tells this worker's devices from those of another receiver's (`Live::handle`).
    id: u64,
    known: HashMap<u8, Known>,
    retries: HashMap<u8, Retry>,
    /// Setups to do, in order: the device index, the attempts allowed after this one, and
    /// whether it is a switch.
    queue: VecDeque<(u8, u32, bool)>,
    /// Switches asked for and waiting for the focus to settle or a button to be released.
    switches: Switches,
    /// What each device had before a profile that the default one does not manage wrote it,
    /// by device id. It outlives the `Known` of a device: a reconnect puts the value back.
    baselines: HashMap<String, Baseline>,
    running: Option<Running>,
    /// Controls already reported as diverted by another program.
    foreign: HashSet<u16>,
    /// The setup of a direct device was given up for what no other attempt changes.
    hopeless: bool,
    /// Set by `Shutdown`: nothing is set up (or diverted) again.
    stopping: bool,
    /// Answers the `Shutdown` that waits for the setup under way.
    stop_done: Option<mpsc::Sender<()>>,
    /// The receiver itself: its list and the pairing session.
    pair: receiver_side::Side,
}

/// A worker that panics waits for its setup: it would go on beside the next worker and could
/// record a handle to this one.
impl Drop for Worker {
    fn drop(&mut self) {
        // After a normal end there is nothing left to release.
        self.receiver_abandon();
        if let Some(setup) = self.running.take() {
            let _ = setup.thread.join(); // its own panic was printed already
        }
    }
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
    run_node(channel, product, false, state);
}

/// `run` for a node found by the scan; `system_wheel`: see `HidNode`.
pub fn run_node(channel: Arc<Channel>, product: u16, system_wheel: bool, state: Arc<Mutex<State>>) {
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
    let mut worker = Worker {
        channel,
        state,
        exec: exec.clone(),
        system_wheel,
        tx,
        id: NEXT_WORKER_ID.fetch_add(1, Ordering::Relaxed),
        known: HashMap::new(),
        retries: HashMap::new(),
        queue: VecDeque::new(),
        switches: Switches::default(),
        baselines: HashMap::new(),
        running: None,
        foreign: HashSet::new(),
        hopeless: false,
        stopping: false,
        stop_done: None,
        pair: receiver_side::Side::none(),
    };
    // After the worker, so a panic drops it first: the keys do not wait for a setup.
    let mut release = ReleaseOnDrop(exec);
    if product == BOLT_PRODUCT_ID
        && let Err(e) = receiver::ensure_wireless_notifications(&worker.channel)
    {
        eprintln!("hidrad: cannot enable receiver notifications: {e}");
    }
    worker.start(product);
    loop {
        worker.run_due_retries();
        worker.queue_due_switches();
        worker.session_tick();
        worker.start_next();
        // Nothing pending: block until a message, so an offline mouse costs nothing.
        let next = match worker.next_wake() {
            None => msgs.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(due) => msgs.recv_timeout(due.saturating_duration_since(Instant::now())),
        };
        match next {
            Ok(WorkerMsg::Report(report)) => worker.handle(&report),
            Ok(WorkerMsg::Apply { index }) => worker.apply_requested(index),
            Ok(WorkerMsg::Switch { index }) => worker.switches.ask(index, Instant::now()),
            Ok(WorkerMsg::Output(exec)) => {
                release.0 = Some(exec.clone());
                worker.output_ready(exec);
            }
            Ok(WorkerMsg::Opened(features)) => worker.opened(features),
            Ok(WorkerMsg::Bind(known)) => worker.bind(*known),
            Ok(WorkerMsg::SetupEnded) => worker.setup_ended(),
            Ok(WorkerMsg::Shutdown { done }) => worker.shutdown(done),
            Ok(WorkerMsg::Receiver(done)) => worker.receiver_done(done),
            Ok(WorkerMsg::StartPairing) => worker.pairing_start(),
            Ok(WorkerMsg::ChooseDevice(key)) => worker.pairing_choose(key),
            Ok(WorkerMsg::CancelPairing) => worker.pairing_cancel(),
            Ok(WorkerMsg::Unpair {
                slot,
                unit_id,
                reply,
            }) => worker.unpair_requested(slot, unit_id, reply),
            Ok(WorkerMsg::SwitchChannel { index, host, reply }) => {
                worker.switch_requested(index, host, reply);
            }
            Ok(WorkerMsg::Disconnected) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    drop(release);
    worker.all_offline();
}

impl Worker {
    /// Sets every online slot up; a slot whose ping timed out is retried later.
    fn start(&mut self, product: u16) {
        let mut silent = Vec::new();
        let online = self.scan_slots(product, &mut silent);
        self.receiver_start(product);
        for index in online {
            self.set_up(index, MAX_RETRIES);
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

    /// Asks for a setup, after those already waiting. One that waits for the same device is
    /// replaced: it would read the same settings. Held keys go up now: the device may have
    /// forgotten them.
    fn set_up(&mut self, index: u8, left: u32) {
        self.release_held(index);
        self.retries.remove(&index);
        self.switches.forget(index);
        self.queue.retain(|(i, ..)| *i != index);
        if let Some(k) = self.known.get_mut(&index) {
            k.written = None;
        }
        if !self.stopping {
            self.queue.push_back((index, left, false));
        }
    }

    /// Starts the next setup, unless one is under way.
    fn start_next(&mut self) {
        while self.running.is_none() {
            let Some((index, left, switch)) = self.queue.pop_front() else {
                return;
            };
            // A button pressed while the switch waited its turn: it waits for the release.
            if switch && self.known.get(&index).is_some_and(|k| !k.input.is_idle()) {
                self.switches.wait(index, Instant::now());
                continue;
            }
            self.spawn_setup(index, left, switch);
        }
    }

    fn spawn_setup(&mut self, index: u8, left: u32, switch: bool) {
        let from = if switch {
            self.switch_from(index)
        } else {
            None
        };
        // A switch goes on with the device it has and keeps `set_up`.
        let known = self.known.get_mut(&index).filter(|_| from.is_none());
        let open = known.and_then(|k| k.set_up.take().map(|_| k.target.dev.clone()));
        let setup = Setup {
            channel: self.channel.clone(),
            state: self.state.clone(),
            tx: self.tx.clone(),
            worker: self.id,
            index,
            open,
            has_output: self.exec.is_some(),
            system_wheel: self.system_wheel,
            switch: from,
            baselines: self.baselines.clone(),
        };
        self.running = Some(Running {
            index,
            left,
            switch: setup.switch.is_some(),
            thread: setup.spawn(),
            features: None,
            waiting: Vec::new(),
            gone: false,
            unpaired: None,
        });
    }

    /// What a switch starts from, taken out of the device's `Known`: until it ends, nothing
    /// is known of what is on the device. `None` when there is nothing to start from.
    fn switch_from(&mut self, index: u8) -> Option<SwitchFrom> {
        let k = self.known.get_mut(&index)?;
        Some(SwitchFrom {
            id: k.id.clone(),
            dev: k.target.dev.clone(),
            caps: k.caps.clone(),
            written: k.written.take()?,
            baseline: self.baselines.get(&k.id).cloned().unwrap_or_default(),
        })
    }

    fn is_running(&self, index: u8) -> bool {
        self.running.as_ref().is_some_and(|r| r.index == index)
    }

    fn opened(&mut self, features: FeatureMap) {
        if let Some(running) = &mut self.running {
            running.features = Some(features);
        }
    }

    /// The bindings and the capabilities change in one step. Until this message those of the
    /// last setup are good, also for the undo at the stop.
    fn bind(&mut self, mut known: Known) {
        // A setup whose device left its slot records nothing.
        let Some(index) = self.running.as_ref().filter(|r| !r.gone).map(|r| r.index) else {
            return;
        };
        let switching = self.running.as_ref().is_some_and(|r| r.switch);
        // Another device in the slot: the old one is no longer there.
        if let Some(old) = self.known.get(&index).filter(|old| old.id != known.id) {
            lock(&self.state).set_offline(&old.id, self.id, Some(index));
        }
        // The same device through another slot (a mouse on two channels): the old slot has
        // nothing of it any more.
        let moved: Vec<u8> = (self.known.iter())
            .filter(|(i, k)| **i != index && k.id == known.id)
            .map(|(i, _)| *i)
            .collect();
        for other in moved {
            self.forget_index(other);
        }
        let same = self.known.get(&index).filter(|old| old.id == known.id);
        // Nothing changes for what is held, nor for a gesture under way. A switch waited for the
        // buttons to be up: one pressed since keeps its keys, which go up as pressed, unless
        // the new bindings no longer divert its control.
        let keep_input = same.is_some_and(|old| switching || old.bindings == known.bindings);
        if let Some(old) = self.known.get_mut(&index).filter(|old| old.id == known.id) {
            known.set_up = old.set_up;
            if keep_input {
                known.input = std::mem::take(&mut old.input);
            }
        }
        if !keep_input {
            self.release_held(index);
        } else if switching && let Some(exec) = &self.exec {
            for intent in known.input.drop_undiverted(&known.bindings) {
                exec.perform(intent, &known.target);
            }
        }
        self.known.insert(index, known);
    }

    /// A failed setup is tried again; then come the events that waited for its end.
    fn setup_ended(&mut self) {
        let Some(setup) = self.running.take() else {
            return;
        };
        let index = setup.index;
        // A panic ends the worker, as one of its own would: the poll loop starts another.
        let outcome = setup.thread.join().unwrap_or_else(|p| resume_unwind(p));
        // Kept whatever the outcome: a value read or put back is true also when the rest failed.
        if let (Some(id), Some(baseline)) = (outcome.id.clone(), outcome.baseline) {
            self.baselines.insert(id, baseline);
        }
        if setup.gone {
            // Its device is not there: nothing is recorded, retried or reported.
            self.known.remove(&index);
            if let Some(id) = &outcome.id {
                lock(&self.state).set_offline(id, self.id, Some(index));
            }
            // A device new to Hidra was added by this setup: with no list having it, the user
            // removed it, and no card may stay.
            if let Some(unit_id) = &setup.unpaired {
                self.unpaired_setup(unit_id);
            }
            for event in &setup.waiting {
                self.handle_event(event);
            }
            self.undo_when_idle();
            return;
        }
        if let Some(id) = outcome.id.as_deref().filter(|_| outcome.complete.is_ok()) {
            lock(&self.state).device_is_back(id);
            self.note_device(id);
        }
        match outcome.complete {
            Ok(true) => {
                if let Some(k) = self.known.get_mut(&index) {
                    // A switch is no new setup: the device is still the one of the last.
                    k.set_up = k.set_up.or_else(|| (!setup.switch).then(Instant::now));
                    k.written = outcome.written;
                }
            }
            Ok(false) => {
                self.schedule_retry(index, setup.left);
            }
            Err(e) => {
                eprintln!("hidrad: device {index}: setup failed: {e}");
                if self.schedule_retry(index, setup.left) {
                    self.report_failure(index, outcome.id, &e);
                }
            }
        }
        for event in &setup.waiting {
            self.handle_event(event);
        }
        self.undo_when_idle();
    }

    /// The last attempt failed: the user finds it in the errors of the device.
    fn report_failure(&mut self, index: u8, id: Option<String>, e: &hidpp::Error) {
        // A feature it lacks, or a HID++ 1.0 device: a direct one is not asked again.
        self.hopeless = matches!(
            e,
            hidpp::Error::Unsupported(_) | hidpp::Error::Register { .. }
        );
        // Without the node there is no device to complain about.
        if matches!(e, hidpp::Error::Disconnected) {
            return;
        }
        if let Some(id) = id.or_else(|| self.known.get(&index).map(|k| k.id.clone())) {
            lock(&self.state).setup_failed(&id, (self.id, index), format!("{SETUP_STEP}: {e}"));
        }
    }

    /// Returns true when it gives up. A newer setup of the device that already waits is the
    /// other attempt.
    fn schedule_retry(&mut self, index: u8, left: u32) -> bool {
        if self.stopping || self.queue.iter().any(|(i, ..)| *i == index) {
            return false;
        }
        if left == 0 {
            eprintln!("hidrad: device {index}: giving up until it reconnects");
            return true;
        }
        let due = Instant::now() + RETRY_DELAY;
        self.retries.insert(index, Retry { due, left });
        false
    }

    /// When the loop has to look again: a retry is due, or a switch is.
    fn next_wake(&self) -> Option<Instant> {
        let retry = self.retries.values().map(|r| r.due).min();
        let session = self.pair.deadline();
        [retry, self.switches.wake(), session]
            .into_iter()
            .flatten()
            .min()
    }

    /// Queues the switches whose time has come: the focus has settled and nothing is held. One
    /// that waits for a release is looked at in every pass of the loop, which a release, the
    /// end of a setup or a link down each make.
    fn queue_due_switches(&mut self) {
        let now = Instant::now();
        let known = &self.known;
        let idle = |i| known.get(&i).is_none_or(|k| k.input.is_idle());
        for index in self.switches.ready(now, idle) {
            self.try_switch(index, now);
        }
    }

    /// A switch needs no setup of its own when one is under way or waits for the device: that
    /// reads the settings for the application in front, and if it started before the change it
    /// asks again when it ends. One from nothing known is a full setup.
    fn try_switch(&mut self, index: u8, now: Instant) {
        let Some(k) = self.known.get(&index) else {
            self.switches.forget(index);
            return;
        };
        let idle = k.input.is_idle();
        if !self.switches.take_turn(index, now, idle) {
            return;
        }
        let busy = self.is_running(index) || self.retries.contains_key(&index);
        if busy || self.queue.iter().any(|(i, ..)| *i == index) || self.stopping {
            return;
        }
        match self.known.get(&index).is_some_and(|k| k.written.is_some()) {
            true => self.queue.push_back((index, MAX_RETRIES, true)),
            false => self.set_up(index, MAX_RETRIES),
        }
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
            self.set_up(index, left);
        }
    }

    /// Releases the keys the old input state holds. A device that was never set up has
    /// nothing held.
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
            self.set_up(index, MAX_RETRIES);
        } else {
            eprintln!("hidrad: apply for unknown device index {index} ignored");
        }
    }

    /// The virtual input device came after this worker: every online device is set up again,
    /// now with its buttons, and so is one whose setup started without it. One that is
    /// offline gets them when it connects.
    fn output_ready(&mut self, exec: Executor) {
        self.exec = Some(exec);
        let under_way = self.running.as_ref().map(|r| r.index);
        for index in self.online().into_iter().chain(under_way) {
            self.set_up(index, MAX_RETRIES);
        }
    }

    /// The indices of the devices that are online.
    fn online(&self) -> Vec<u8> {
        let state = lock(&self.state);
        // Online through this index: another slot may have the device.
        let is_online = |i: u8, k: &Known| {
            let live = state.live.get(&k.id);
            live.is_some_and(|l| l.online && l.owned_by(self.id, i))
        };
        let known = self.known.iter();
        known
            .filter(|(i, k)| is_online(**i, k))
            .map(|(i, _)| *i)
            .collect()
    }

    /// Releases every held key at once, drops the setups that wait and undoes the diversion
    /// when the one under way is over.
    fn shutdown(&mut self, done: mpsc::Sender<()>) {
        self.stopping = true;
        self.retries.clear();
        self.switches.clear();
        self.queue.clear();
        let known: Vec<u8> = self.known.keys().copied().collect();
        for index in known {
            self.release_held(index);
        }
        // Before the undo, which does not wait for it: the receiver ends closed.
        self.receiver_stop();
        self.stop_done = Some(done);
        self.undo_when_idle();
    }

    /// For the stop, with no setup under way: undoes the diversion of every online device,
    /// then acknowledges. Offline devices are skipped: a write to them would only time out.
    fn undo_when_idle(&mut self) {
        if self.running.is_some() {
            return;
        }
        let Some(done) = self.stop_done.take() else {
            return;
        };
        for index in self.online() {
            self.release_held(index);
            if let Some(k) = self.known.get(&index) {
                for (what, e) in divert::undo(&k.target.dev, &k.caps) {
                    eprintln!("hidrad: {}: cannot undo {what}: {e}", k.id);
                }
            }
        }
        self.receiver_closed();
        // Fails only when the caller stopped waiting for the answer.
        let _ = done.send(());
    }

    /// The report as from 0xFF when it is from a direct device that says 0x00.
    fn addressed(&self, mut report: Report) -> Report {
        if !self.pair.is_bolt() && report.device == BT_NOTICE_INDEX {
            report.device = DIRECT_INDEX;
        }
        report
    }

    /// A direct device whose setup was given up says something: it is there and answers, so it
    /// is set up again. A setup under way, queued or waiting for a retry is the attempt.
    fn set_up_given_up(&mut self, report: &Report) {
        let notice = report.device == DIRECT_INDEX
            && report.address & SW_ID_MASK == 0
            && !ERROR_SUB_IDS.contains(&report.sub_id);
        if self.pair.is_bolt() || self.hopeless || !notice {
            return;
        }
        let asked = self.known.contains_key(&DIRECT_INDEX)
            || self.is_running(DIRECT_INDEX)
            || self.retries.contains_key(&DIRECT_INDEX)
            || self.queue.iter().any(|(i, ..)| *i == DIRECT_INDEX);
        if !asked {
            self.set_up(DIRECT_INDEX, MAX_RETRIES);
        }
    }

    fn handle(&mut self, report: &Report) {
        let report = &self.addressed(*report);
        if self.pairing_notice(report) {
            return;
        }
        self.set_up_given_up(report);
        let (known, running) = (&self.known, &self.running);
        let features_of = |i| {
            let opening = || running.as_ref().filter(|r| r.index == i)?.features;
            known.get(&i).map(|k| k.features).or_else(opening)
        };
        let Some(event) = events::decode(report, features_of) else {
            return;
        };
        match event {
            Event::Link { index, online } => self.link_seen(index, online),
            Event::Unpaired { index } => self.link_seen(index, false),
            _ => {}
        }
        let input = matches!(
            event,
            Event::Buttons { .. } | Event::RawXy { .. } | Event::Thumb { .. }
        );
        let setup = self.running.as_mut().filter(|r| r.index == report.device);
        // Only input is handled during the device's own setup: the rest changes what the
        // setup is about to record, or asks for another one.
        if let (false, Some(setup)) = (input, setup) {
            setup.waiting.push(event);
            if matches!(
                event,
                Event::Link { online: false, .. } | Event::Unpaired { .. }
            ) {
                self.release_held(report.device);
            }
            return;
        }
        self.handle_event(&event);
    }

    fn handle_event(&mut self, event: &Event) {
        match *event {
            Event::Link {
                index,
                online: true,
            }
            | Event::Reconfigure { index } => self.reapply(index),
            Event::Link {
                index,
                online: false,
            } => self.link_down(index),
            Event::Unpaired { index } => {
                self.link_down(index);
                // Its slot is empty now: the list tells, and the receiver may not say more.
                self.list_after_unpaired();
            }
            Event::Battery { index, battery } => {
                if let Some(k) = self.known.get(&index) {
                    battery_observed(&mut lock(&self.state), &k.id, &battery);
                }
            }
            Event::Buttons { index, .. }
            | Event::RawXy { index, .. }
            | Event::Thumb { index, .. } => self.input_event(index, event),
        }
    }

    /// Button, raw XY and thumb events go through the device's input state to the executor.
    fn input_event(&mut self, index: u8, event: &Event) {
        // A setup may be about to undivert what it no longer binds: not another program's.
        let settled = !self.is_running(index);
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
                    .filter(|c| settled && *c != 0 && !b.buttons.contains_key(c))
                {
                    if first_foreign(&mut self.foreign, cid) {
                        eprintln!(
                            "hidrad: control {cid:#06X} is diverted by another program (logid or Solaar?): both will act on it"
                        );
                    }
                }
                k.input.buttons(b, cids)
            }
            Event::RawXy { dx, dy, .. } => k.input.raw_xy(dx, dy),
            Event::Thumb {
                rotation, start, ..
            } => {
                if settled && b.thumb.is_none() && first_foreign(&mut self.foreign, THUMB_KEY) {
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
        // Only a receiver says one reconnect twice. A node of its own says it once, also when
        // that waited for the end of a setup.
        let twice = self.pair.is_bolt();
        if let Some(k) = self.known.get_mut(&index) {
            if twice && k.set_up.is_some_and(|t| t.elapsed() < REAPPLY_DEBOUNCE) {
                return;
            }
            // Perhaps another device by now: its features are read again.
            k.set_up = None;
        }
        self.set_up(index, MAX_RETRIES);
    }

    fn link_down(&mut self, index: u8) {
        self.retries.remove(&index);
        self.switches.forget(index);
        self.queue.retain(|(i, ..)| *i != index);
        self.release_held(index);
        if let Some(k) = self.known.get_mut(&index) {
            k.set_up = None;
            k.written = None;
            let id = k.id.clone();
            lock(&self.state).set_offline(&id, self.id, Some(index));
            self.note_device(&id);
        }
    }

    /// The node is gone. The setup under way ends first, at once, because every request fails
    /// now. It may still record its device as online, and nobody handles its `Bind` any more:
    /// the device of a first setup is not in `known`.
    fn all_offline(&mut self) {
        self.receiver_gone();
        let setup = self.running.take().map(|s| s.thread.join());
        let outcome = setup.map(|r| r.unwrap_or_else(|p| resume_unwind(p)));
        let mut state = lock(&self.state);
        let known = self.known.values().map(|k| &k.id);
        for id in known.chain(outcome.iter().filter_map(|o| o.id.as_ref())) {
            state.set_offline(id, self.id, None);
        }
    }
}

/// Records the battery, then checks it for low.
fn battery_observed(state: &mut State, id: &str, battery: &Battery) {
    state.set_battery(id, *battery);
    check_low_battery(state, id, battery);
}

/// Raises the low-battery hook the first time a device turns low.
pub(crate) fn check_low_battery(state: &mut State, id: &str, battery: &Battery) {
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
        let mut bindings = Bindings::none();
        let alt_left = keys(&["KEY_LEFTALT", "KEY_LEFT"]);
        bindings.buttons.insert(CID, alt_left);
        let mut known = Known::new("ID", &dev, Caps::default(), bindings, None);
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
            system_wheel: false,
            tx: mpsc::channel().0,
            id: 0,
            known: HashMap::from([(1, known)]),
            retries: HashMap::new(),
            queue: VecDeque::new(),
            switches: Switches::default(),
            baselines: HashMap::new(),
            running: None,
            foreign: HashSet::new(),
            hopeless: false,
            stopping: false,
            stop_done: None,
            pair: receiver_side::Side::none(),
        }
    }

    #[test]
    fn asking_for_a_setup_releases_held_keys() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut worker = worker_holding_alt_left(log.clone());
        let down = log.lock().unwrap().len();
        assert!(down > 0, "the press reached the output");
        worker.set_up(1, 0);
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

    /// A device that leaves its slot: its keys go up and nothing is left waiting for it, while
    /// the other slots keep theirs.
    #[test]
    fn a_device_leaving_its_slot_leaves_nothing_waiting() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut worker = worker_holding_alt_left(log.clone());
        let down = log.lock().unwrap().len();
        let due = Instant::now() + Duration::from_secs(60);
        for index in [1, 2] {
            worker.retries.insert(index, Retry { due, left: 2 });
            worker.queue.push_back((index, 1, false));
            worker.switches.wait(index, Instant::now());
        }
        worker.running = Some(Running {
            index: 1,
            left: 1,
            switch: false,
            thread: thread::spawn(|| Outcome {
                id: None,
                complete: Ok(false),
                written: None,
                baseline: None,
            }),
            features: None,
            waiting: vec![Event::Link {
                index: 1,
                online: true,
            }],
            gone: false,
            unpaired: None,
        });
        worker.drop_slot(1);
        assert!(!worker.retries.contains_key(&1) && worker.retries.contains_key(&2));
        assert_eq!(worker.queue, [(2, 1, false)]);
        assert_eq!(worker.switches.ready(Instant::now(), |_| true), [2]);
        let running = worker.running.as_ref().unwrap();
        assert!(running.gone && running.waiting.is_empty());
        assert!(worker.known.is_empty());
        let released = log.lock().unwrap()[down..]
            .iter()
            .filter(|e| e.value() == 0 && e.event_type() == evdev::EventType::KEY)
            .count();
        assert_eq!(released, 2, "the keys went up");
    }

    /// A switch that waited in the queue behind another setup finds a button pressed since it
    /// was cleared: it does not start, it waits for the release.
    #[test]
    fn a_queued_switch_does_not_start_with_a_button_held() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut worker = worker_holding_alt_left(log.clone());
        let events = log.lock().unwrap().len();
        worker.queue.push_back((1, MAX_RETRIES, true));
        worker.start_next();
        assert!(worker.running.is_none());
        assert!(worker.queue.is_empty());
        assert_eq!(worker.switches.ready(Instant::now(), |_| true), [1]);
        assert!(worker.switches.ready(Instant::now(), |_| false).is_empty());
        assert_eq!(log.lock().unwrap().len(), events, "the key was not cut");
    }
}
