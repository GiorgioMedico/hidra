use evdev::{EventType, InputEvent};
use hidpp::Channel;
use hidpp::receiver::BOLT_PRODUCT_ID;
use hidra_config::{Action, Config};
use hidra_daemon::dbus::HidraApi;
use hidra_daemon::exec::Executor;
use hidra_daemon::output::Output;
use hidra_daemon::state::State;
use hidra_daemon::worker::{WorkerMsg, run_node};
use std::collections::{BTreeSet, HashMap};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const TRACES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../hidpp/tests/traces");
const ID: &str = "12345678";
const WAIT: Duration = Duration::from_secs(5);
/// More requests than the longest scenario makes.
const MAX_REQUESTS: usize = 1000;
/// Bindable controls: middle, back, forward, gesture, wheel mode.
const CIDS: [u16; 5] = [0x52, 0x53, 0x56, 0xC3, 0xC4];

/// The writes, by feature index and function (with our software id).
const SET_DPI: [u8; 2] = CONFIRMED[0];
/// Feature index and function (with our software id) of the writes the mouse remembers.
const SET_CONTROL: [u8; 2] = [0x09, 0x3B];
const GET_THUMB: [u8; 2] = [0x10, 0x1B];
const SET_THUMB: [u8; 2] = [0x10, 0x2B];
/// Writes it only confirms: DPI, SmartShift, main wheel.
const CONFIRMED: [[u8; 2]; 3] = [[0x0D, 0x3B], [0x0E, 0x1B], [0x0F, 0x2B]];
const PING: [u8; 2] = [0x00, 0x1B];
/// CHANGE HOST fn1 (feature index 0x0A in the recorded mouse): the write that sends it away.
const SWITCH_HOST: [u8; 2] = [0x0A, 0x1B];
/// Device index of the receiver itself.
const RECEIVER: u8 = 0xFF;
const DIVERT: u8 = 1;
/// Device index of a mouse on a node of its own, as by Bluetooth.
const DIRECT: u8 = 0xFF;
/// FEATURE SET fn1 (feature index 1 in the recorded mouse): the id of one feature.
const GET_FEATURE_ID: [u8; 2] = [0x01, 0x1B];
/// The read of the main wheel's mode.
const GET_WHEEL: [u8; 2] = [0x0F, 0x1B];

type Hook = Box<dyn FnOnce() + Send>;

/// Profiles for the example device: `TERM` changes the DPI and two controls, `TERM2` the
/// same controls and another DPI, `PAN` one control, `BAD` has a DPI the mouse cannot take and a binding on left click.
const TERM: &str = "term.desktop";
const TERM2: &str = "term2.desktop";
const SAME: &str = "same.desktop";
const THUMB: &str = "thumb.desktop";
const PAN: &str = "pan.desktop";
const BAD: &str = "bad.desktop";
const APPS: &str = r#"
[devices.12345678.apps."term.desktop"]
name = "Terminal"
[devices.12345678.apps."term.desktop".settings]
dpi = 800
[devices.12345678.apps."term.desktop".settings.buttons."0x0052"]
type = "keys"
keys = ["KEY_LEFTCTRL", "KEY_C"]
[devices.12345678.apps."term.desktop".settings.buttons."0x0053"]
type = "default"

[devices.12345678.apps."term2.desktop"]
name = "Terminal 2"
[devices.12345678.apps."term2.desktop".settings]
dpi = 900
[devices.12345678.apps."term2.desktop".settings.buttons."0x0052"]
type = "keys"
keys = ["KEY_LEFTCTRL", "KEY_C"]
[devices.12345678.apps."term2.desktop".settings.buttons."0x0053"]
type = "default"

[devices.12345678.apps."thumb.desktop"]
name = "Thumb"
[devices.12345678.apps."thumb.desktop".settings.thumbwheel]
inverted = true
interval = 2

[devices.12345678.apps."same.desktop"]
name = "Same"
[devices.12345678.apps."same.desktop".settings]
dpi = 1500

[devices.12345678.apps."pan.desktop"]
name = "Pan"
[devices.12345678.apps."pan.desktop".settings.buttons."0x0056"]
type = "pan"

[devices.12345678.apps."bad.desktop"]
name = "Bad"
[devices.12345678.apps."bad.desktop".settings]
dpi = 1525
[devices.12345678.apps."bad.desktop".settings.buttons."0x0052"]
type = "keys"
keys = ["KEY_B"]
[devices.12345678.apps."bad.desktop".settings.buttons."0x0050"]
type = "keys"
keys = ["KEY_A"]
"#;

struct Mouse {
    /// Recorded request, recorded reply.
    known: HashMap<Vec<u8>, Vec<u8>>,
    /// To the host; `None` once the receiver is unplugged.
    wire: Option<Sender<Vec<u8>>>,
    up: bool,
    diverted: BTreeSet<u16>,
    dpi: Option<u16>,
    thumb: bool,
    thumb_inverted: bool,
    pressed: BTreeSet<u16>,
    requests: usize,
    /// What was written to it, as sent: DPI, SmartShift, main wheel, controls and thumb wheel.
    writes: Vec<Vec<u8>>,
    /// Pings of the mouse: each reading of its feature table starts with one.
    pings: usize,
    /// The next request ends in an error.
    fail: bool,
    /// The next write to this control ends in an error.
    fail_control: Option<u16>,
    /// Every write to this control ends in an error.
    refuse_control: Option<u16>,
    /// Every write that diverts this control ends in an error; undiverting it works.
    refuse_divert: Option<u16>,
    /// Called once, when that many requests have come, before the answer.
    hook: Option<(usize, Hook)>,
    receiver: SimReceiver,
    /// The Easy-Switch channels (0-based) the mouse was sent to.
    switched: Vec<u8>,
    /// The unit id the mouse gives when asked who it is, instead of the recorded one.
    unit: Option<[u8; 4]>,
    /// The hosts info feature (what the channels are read from) gets no answer.
    silent_hosts: bool,
    /// The flags the main wheel is read with, instead of the recorded ones.
    wheel_reads: Option<u8>,
    /// How long each request to the mouse takes to be answered.
    latency: Duration,
    /// The mouse answers while its slot is empty in the receiver's list: the list is late.
    answers_unlisted: bool,
    /// Requests to the device in slot 2, which is always away.
    away_asked: usize,
    /// The slot of the receiver the mouse is connected through now.
    slot: u8,
    /// When the mouse is sent away by a channel switch, it comes back through this slot of the
    /// same receiver.
    returns_at: Option<u8>,
    /// Set: a node of its own, not behind the receiver, whose notices carry this index.
    direct: Option<u8>,
    /// Features the device does not have.
    lacks: Vec<u16>,
    /// Every request to the mouse ends in an error.
    broken: bool,
    /// The mouse resets itself when these many requests have come.
    resets_at: BTreeSet<usize>,
}

#[derive(Clone)]
struct Sim(Arc<Mutex<Mouse>>);

fn describe(write: &[u8]) -> String {
    match [write[2], write[3]] {
        SET_DPI => format!("dpi {}", u16::from_be_bytes([write[5], write[6]])),
        SET_CONTROL => {
            let cid = u16::from_be_bytes([write[4], write[5]]);
            let (divert, raw) = (write[6] & DIVERT != 0, write[6] & 0x10 != 0);
            let how = match (divert, raw) {
                (false, _) => "undivert",
                (true, false) => "divert",
                (true, true) => "divert raw",
            };
            format!("control {cid:X} {how}")
        }
        SET_THUMB => "thumb".to_string(),
        [index, _] => format!("write {index:X}"),
    }
}

fn long(bytes: &[u8]) -> Vec<u8> {
    let mut frame = bytes.to_vec();
    frame.resize(20, 0);
    frame
}

fn recorded() -> HashMap<Vec<u8>, Vec<u8>> {
    let names = "mx3s_slots recorded/fw recorded/name recorded/controls recorded/hosts \
                 recorded/dpi_list recorded/dpi recorded/smartshift recorded/hires recorded/battery";
    let mut known = HashMap::new();
    for name in names.split_whitespace() {
        let text = std::fs::read_to_string(format!("{TRACES}/{name}.trace")).unwrap();
        let mut request = Vec::new();
        for line in text.lines().filter(|l| !l.starts_with('#')) {
            let (dir, hex) = line.split_at(1);
            let bytes = hex.split_whitespace();
            let frame = bytes.map(|b| u8::from_str_radix(b, 16).unwrap()).collect();
            if dir == ">" {
                request = frame;
            } else {
                known.entry(request.clone()).or_insert(frame);
            }
        }
    }
    known
}

impl Mouse {
    /// The writes as text, `dpi 800`, `control 52 divert raw`, `thumb`, in order, and forgotten.
    fn take_writes(&mut self) -> Vec<String> {
        let writes = std::mem::take(&mut self.writes);
        writes.iter().map(|w| describe(w)).collect()
    }

    /// The last DPI written.
    fn dpi(&self) -> Option<u16> {
        self.dpi
    }

    fn send(&self, frame: Vec<u8>) {
        if let Some(wire) = &self.wire {
            let _ = wire.send(frame);
        }
    }

    /// What the simulated mouse (or receiver) says to `request`; empty for no answer. The mouse
    /// answers at the slot it is connected through, as it would at slot 1.
    fn answer(&mut self, request: &[u8]) -> Vec<u8> {
        let at = request[1];
        if self.direct.is_some() {
            // Long reports to the one device: a Bluetooth node has nothing else.
            assert_eq!((request[0], at), (0x11, DIRECT), "{request:02X?}");
            let mut at_one = request.to_vec();
            at_one[1] = 1;
            let mut reply = self.answer_at_one(&at_one);
            if let Some(index) = reply.get_mut(1) {
                *index = DIRECT;
            }
            return reply;
        }
        if at == RECEIVER || self.slot == 1 {
            return self.answer_at_one(request);
        }
        if at == self.slot {
            let mut moved = request.to_vec();
            moved[1] = 1;
            let mut reply = self.answer_at_one(&moved);
            if let Some(index) = reply.get_mut(1) {
                *index = self.slot;
            }
            return reply;
        }
        if at == 1 {
            // The mouse is not here now: away.
            return vec![0x10, 1, 0x8F, request[2], request[3], 0x04, 0];
        }
        self.answer_at_one(request)
    }

    /// The mouse changes channel to `slot` of the same receiver: its link goes down where it was
    /// and comes up where it is now, in the order asked.
    fn move_to(&mut self, slot: u8, down_first: bool) {
        let old = self.slot;
        if down_first {
            self.link_down_at(old);
            self.arrive_at(slot);
        } else {
            self.arrive_at(slot);
            self.link_down_at(old);
        }
    }

    fn link_down_at(&self, slot: u8) {
        self.send(vec![0x10, slot, 0x41, 0x10, 0x40, 0, 0]);
    }

    /// The mouse is connected through `slot` now, and says so.
    fn arrive_at(&mut self, slot: u8) {
        let old = usize::from(self.slot) - 1;
        let unit = self.receiver.slots[old].clone();
        self.diverted.clear();
        self.thumb = false;
        let mark = |connected| {
            move |p: SimPaired| SimPaired { connected, ..p }
        };
        self.receiver.slots[old] = unit.clone().map(mark(false));
        self.receiver.slots[usize::from(slot) - 1] = unit.map(mark(true));
        self.slot = slot;
        self.send(vec![0x10, slot, 0x41, 0x10, 0, 0, 0]);
    }

    fn answer_at_one(&mut self, request: &[u8]) -> Vec<u8> {
        let what = [request[2], request[3]];
        if request[1] == RECEIVER {
            return self.receiver.answer(request, self.up, self.slot);
        }
        self.away_asked += usize::from(request[1] == 2);
        if (2..=6).contains(&request[1]) && !self.known.contains_key(request) {
            // Another device of the receiver: away.
            return vec![0x10, request[1], 0x8F, what[0], what[1], 0x04, 0];
        }
        if request[1] == 1
            && self.receiver.slots[usize::from(self.slot) - 1].is_none()
            && !self.answers_unlisted
        {
            // HID++ 1.0 error: resource error, as for an empty slot.
            return vec![0x10, 1, 0x8F, what[0], what[1], 0x09, 0];
        }
        if request[1] == 1 && !self.up {
            // HID++ 1.0 error: connection request failed.
            return vec![0x10, 1, 0x8F, what[0], what[1], 0x04, 0];
        }
        if request[1] == 1 && what == SWITCH_HOST {
            // The mouse leaves for another computer and never answers.
            self.switched.push(request[4]);
            if let Some(slot) = self.returns_at.take() {
                self.move_to(slot, true);
            }
            return Vec::new();
        }
        if request[1] == 1 && self.silent_hosts && request[2] == 0x0B {
            return Vec::new();
        }
        if self.broken {
            self.pings += usize::from(what == PING);
            return long(&[0x11, 1, 0xFF, what[0], what[1], 0x04]);
        }
        let control = u16::from_be_bytes([request[4], request[5]]);
        let control_write = what == SET_CONTROL;
        let failing = control_write && self.fail_control == Some(control);
        let refusing = control_write
            && (self.refuse_control == Some(control)
                || (self.refuse_divert == Some(control) && request[6] & DIVERT != 0));
        if std::mem::take(&mut self.fail)
            || refusing
            || (failing && self.fail_control.take().is_some())
        {
            // HID++ 2.0 error: hardware error.
            return long(&[0x11, 1, 0xFF, what[0], what[1], 0x04]);
        }
        self.pings += usize::from(request[1] == 1 && what == PING);
        if [SET_CONTROL, SET_THUMB].contains(&what) || CONFIRMED.contains(&what) {
            self.writes.push(request.to_vec());
            if what == SET_DPI {
                self.dpi = Some(u16::from_be_bytes([request[5], request[6]]));
            }
        }
        if what == SET_CONTROL {
            let cid = u16::from_be_bytes([request[4], request[5]]);
            if request[6] & DIVERT == 0 {
                self.diverted.remove(&cid);
            } else {
                self.diverted.insert(cid);
            }
            request.to_vec()
        } else if what == SET_THUMB {
            self.thumb = request[4] == 1;
            self.thumb_inverted = request[5] == 1;
            request.to_vec()
        } else if what == GET_THUMB {
            long(&[
                0x11,
                1,
                0x10,
                0x1B,
                u8::from(self.thumb),
                u8::from(self.thumb_inverted),
            ])
        } else if CONFIRMED.contains(&what) {
            request.to_vec()
        } else {
            let reply = self.known.get(request);
            let mut reply = reply
                .unwrap_or_else(|| panic!("never recorded: {request:02X?}"))
                .clone();
            if let (Some(unit), [0x02, 0x0B]) = (self.unit, what) {
                reply[5..9].copy_from_slice(&unit);
            }
            if let (Some(flags), GET_WHEEL) = (self.wheel_reads, what) {
                reply[4] = flags;
            }
            let id = u16::from_be_bytes([reply[4], reply[5]]);
            if what == GET_FEATURE_ID && self.lacks.contains(&id) {
                reply[4..6].copy_from_slice(&[0xFF, 0xFF]);
            }
            reply
        }
    }

    /// The diverted controls that are down: what the mouse reports.
    fn report_buttons(&self) {
        let index = self.direct.unwrap_or(self.slot);
        let mut frame = vec![0x11, index, 0x09, 0];
        let held = self.pressed.intersection(&self.diverted).take(4);
        frame.extend(held.flat_map(|cid| cid.to_be_bytes()));
        self.send(long(&frame));
    }

    /// As after a reset of its own: what was written is lost, and it says so (WIRELESS DEVICE
    /// STATUS, feature index 4 in the recorded mouse: reconfiguration needed).
    fn reset(&mut self) {
        self.diverted.clear();
        self.thumb = false;
        self.dpi = None;
        let index = self.direct.unwrap_or(self.slot);
        self.send(long(&[0x11, index, 0x04, 0x00, 0x00, 0x01]));
    }

    fn set_link(&mut self, up: bool) {
        self.up = up;
        if !up {
            // As after a power cycle.
            self.diverted.clear();
            self.thumb = false;
        }
        self.send(vec![0x10, self.slot, 0x41, 0x10, if up { 0 } else { 0x40 }, 0, 0]);
    }

    fn press(&mut self, cid: u16, down: bool) {
        let changed = if down {
            self.pressed.insert(cid)
        } else {
            self.pressed.remove(&cid)
        };
        if changed && self.up && self.diverted.contains(&cid) {
            self.report_buttons();
        }
    }
}

struct ToHost(Receiver<Vec<u8>>);

impl Read for ToHost {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Ok(frame) = self.0.recv() else {
            return Ok(0);
        };
        buf[..frame.len()].copy_from_slice(&frame);
        Ok(frame.len())
    }
}

impl Write for Sim {
    fn write(&mut self, request: &[u8]) -> io::Result<usize> {
        let (hook, latency) = {
            let mut mouse = self.mouse();
            mouse.requests += 1;
            let n = mouse.requests;
            if mouse.resets_at.contains(&n) {
                mouse.reset();
            }
            let latency = if request[1] == RECEIVER {
                Duration::ZERO
            } else {
                mouse.latency
            };
            (mouse.hook.take_if(|(at, _)| *at == n), latency)
        };
        if let Some((_, call)) = hook {
            call();
        }
        thread::sleep(latency);
        let mut mouse = self.mouse();
        let reply = mouse.answer(request);
        if !reply.is_empty() {
            mouse.send(reply);
        }
        Ok(request.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Sim {
    fn mouse(&self) -> MutexGuard<'_, Mouse> {
        self.0.lock().unwrap()
    }
}

/// The keys that are down.
#[derive(Clone, Default)]
struct Keys {
    down: Arc<Mutex<BTreeSet<u16>>>,
    /// The next key event panics, in the worker.
    panic: Arc<AtomicBool>,
}

impl Output for Keys {
    fn emit(&mut self, events: &[InputEvent]) -> io::Result<()> {
        assert!(!self.panic.swap(false, SeqCst), "asked for by the test");
        let mut down = self.down.lock().unwrap();
        for e in events.iter().filter(|e| e.event_type() == EventType::KEY) {
            if e.value() == 0 {
                down.remove(&e.code());
            } else {
                down.insert(e.code());
            }
        }
        Ok(())
    }
}

impl Keys {
    fn down(&self) -> BTreeSet<u16> {
        self.down.lock().unwrap().clone()
    }
}

struct Rig {
    sim: Sim,
    keys: Keys,
    state: Arc<Mutex<State>>,
    api: Arc<HidraApi>,
    /// `DeviceChanged` signals.
    changes: Arc<AtomicUsize>,
    worker: JoinHandle<()>,
    tmp: Option<TempDir>,
}

/// A worker that has just started on the simulated mouse, with the example config. `hook` is
/// called at request number `at`.
fn start(
    test: &str,
    at: usize,
    hook: impl FnOnce(&Sim, &Arc<Mutex<State>>) + Send + 'static,
) -> Rig {
    start_with(test, at, hook, |_| {})
}

/// The folder of a rig, removed when the rig goes, also when its test fails.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Like `start`, with the simulated mouse changed before the worker sees it.
fn start_with(
    test: &str,
    at: usize,
    hook: impl FnOnce(&Sim, &Arc<Mutex<State>>) + Send + 'static,
    tweak: impl FnOnce(&mut Mouse),
) -> Rig {
    start_as(test, at, hook, tweak, true)
}

/// Like `start_with`; `known` false: the config has not got the mouse, which is a new device.
fn start_as(
    test: &str,
    at: usize,
    hook: impl FnOnce(&Sim, &Arc<Mutex<State>>) + Send + 'static,
    tweak: impl FnOnce(&mut Mouse),
    known: bool,
) -> Rig {
    let dir = std::env::temp_dir().join(format!("hidra-sim-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut rig = rig(dir.join("config.toml"), at, hook, tweak, known);
    rig.tmp = Some(TempDir(dir));
    rig
}

fn new_sim(wire: Sender<Vec<u8>>) -> Sim {
    Sim(Arc::new(Mutex::new(Mouse {
        known: recorded(),
        wire: Some(wire),
        up: true,
        diverted: BTreeSet::new(),
        dpi: None,
        thumb: false,
        thumb_inverted: false,
        pressed: BTreeSet::new(),
        requests: 0,
        writes: Vec::new(),
        pings: 0,
        fail: false,
        fail_control: None,
        refuse_control: None,
        refuse_divert: None,
        hook: None,
        receiver: SimReceiver::default(),
        switched: Vec::new(),
        unit: None,
        silent_hosts: false,
        wheel_reads: None,
        latency: Duration::ZERO,
        answers_unlisted: false,
        away_asked: 0,
        slot: 1,
        returns_at: None,
        direct: None,
        lacks: Vec::new(),
        broken: false,
        resets_at: BTreeSet::new(),
    })))
}

/// The example config with `APPS`, `keys` as the virtual input device and `changes` counting
/// the `DeviceChanged` signals.
fn new_state(path: PathBuf, known: bool, keys: &Keys, changes: &Arc<AtomicUsize>) -> Arc<Mutex<State>> {
    let text = [
        include_str!("../../../../tests/fixtures/example-config.toml"),
        APPS,
    ]
    .concat();
    let mut config: Config = toml::from_str(&text).unwrap();
    if !known {
        config.devices.remove(ID);
    }
    let count = changes.clone();
    let on_change = move |_: &str| {
        count.fetch_add(1, SeqCst);
    };
    let mut state = State::new(config, path, false, Box::new(on_change));
    state.set_output(Executor::new(Box::new(keys.clone())));
    Arc::new(Mutex::new(state))
}

/// A simulated node, changed by `tweak`, with its worker on `state`. A node that is not the
/// receiver's is driven by the system's Logitech driver, as by Bluetooth.
fn node(state: &Arc<Mutex<State>>, product: u16, tweak: impl FnOnce(&Sim)) -> (Sim, JoinHandle<()>) {
    let (wire, to_host) = mpsc::channel();
    let sim = new_sim(wire);
    tweak(&sim);
    let channel = Arc::new(Channel::new(ToHost(to_host), sim.clone()));
    let st = state.clone();
    let system_wheel = product != BOLT_PRODUCT_ID;
    let worker = thread::spawn(move || run_node(channel, product, system_wheel, st));
    (sim, worker)
}

fn rig(
    path: PathBuf,
    at: usize,
    hook: impl FnOnce(&Sim, &Arc<Mutex<State>>) + Send + 'static,
    tweak: impl FnOnce(&mut Mouse),
    known: bool,
) -> Rig {
    let keys = Keys::default();
    let changes = Arc::new(AtomicUsize::new(0));
    let state = new_state(path, known, &keys, &changes);
    let st = state.clone();
    let (sim, worker) = node(&state, BOLT_PRODUCT_ID, |sim| {
        let s = sim.clone();
        let mut mouse = sim.mouse();
        mouse.hook = Some((at, Box::new(move || hook(&s, &st))));
        tweak(&mut mouse);
    });
    Rig {
        sim,
        keys,
        changes,
        api: Arc::new(HidraApi::new(state.clone())),
        state,
        worker,
        tmp: None,
    }
}

impl Rig {
    fn online(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.live.get(ID).is_some_and(|l| l.online)
    }

    /// The diversion and the DPI of the mouse are those the config asks for, for the
    /// application in front.
    fn as_configured(&self) -> bool {
        let state = self.state.lock().unwrap();
        let device = &state.config.devices[ID];
        let app = state
            .active_app
            .as_deref()
            .and_then(|a| Some((a, &device.apps.get(a)?.settings)));
        let caps = state.live.get(ID).and_then(|l| l.caps.as_ref());
        let Some(caps) = caps else { return false };
        // The channels are read after the device is recorded; a signal of theirs is still to
        // come until they are there.
        if state.live[ID].channels.is_none() {
            return false;
        }
        let wanted = hidra_daemon::profiles::clean(&device.default, app, caps).effective;
        let bound = wanted
            .buttons
            .iter()
            .filter(|(_, a)| **a != Action::Default);
        let cid = |key: &String| u16::from_str_radix(key.trim_start_matches("0x"), 16).unwrap();
        let want: BTreeSet<u16> = bound.map(|(key, _)| cid(key)).collect();
        let mouse = self.sim.mouse();
        mouse.thumb && mouse.diverted == want && mouse.dpi() == wanted.dpi
    }

    /// Waits for `done`; `what` says where it did not come.
    fn wait(&self, what: &str, done: impl Fn(&Rig) -> bool) {
        let begin = Instant::now();
        while !done(self) {
            let mouse = self.sim.mouse();
            assert!(
                begin.elapsed() < WAIT,
                "{what}: up {}, online {}, diverted {:X?}, keys {:?}",
                mouse.up,
                self.online(),
                mouse.diverted,
                self.keys.down()
            );
            drop(mouse);
            thread::sleep(Duration::from_micros(200));
        }
    }

    fn unplug(self) {
        self.sim.mouse().wire = None;
        self.worker.join().unwrap();
        assert_eq!(self.keys.down(), BTreeSet::new(), "keys left down");
        let state = self.state.lock().unwrap();
        assert!(state.live.values().all(|l| !l.online && l.handle.is_none()));
    }

    fn requests(&self) -> usize {
        self.sim.mouse().requests
    }

    fn hook_was_called(&self) -> bool {
        self.sim.mouse().hook.is_none()
    }
}

fn bind(cid: u16, action: &str) -> String {
    format!(r#"{{"buttons":{{"0x{cid:04X}":{action}}}}}"#)
}

/// Asks for the stop as `startup::shutdown` does, without waiting.
fn ask_stop(state: &Mutex<State>, done: &Sender<()>) {
    let mut state = state.lock().unwrap();
    state.stopping = true;
    for worker in &state.workers {
        let done = done.clone();
        // As `startup::shutdown`: a send fails only for a worker that already ended.
        let _ = worker.send(WorkerMsg::Shutdown { done });
    }
}


/// A paired device in a slot of the simulated receiver.
#[derive(Clone)]
struct SimPaired {
    unit: [u8; 4],
    kind: u8,
    name: String,
    connected: bool,
}

/// The Bolt receiver: its six slots, its notification flags, and whether a discovery or a
/// pairing is open. It answers what the pairing code asks and never raises a notification by
/// itself: a test plays the part of the receiver's firmware with `Mouse::send`.
struct SimReceiver {
    id: [u8; 16],
    slots: [Option<SimPaired>; 6],
    flags: [u8; 3],
    discovery_open: bool,
    pairing_open: bool,
    /// No request to the receiver is answered.
    silent: bool,
    /// Registers written, as sent, other than the flags.
    writes: Vec<Vec<u8>>,
    /// The write that starts a pairing is done but never answered.
    mute_pair: bool,
    /// The next this many reads of the receiver id get no answer.
    mute_id: u32,
    /// The next this many reads of a slot get no answer.
    mute_info: u32,
    /// `[seconds, action]` of every discovery write that was answered or not, in order.
    discovery_writes: Vec<[u8; 2]>,
    /// When each request to the receiver came.
    req_times: Vec<Instant>,
}

fn paired(unit: [u8; 4], kind: u8, name: &str, connected: bool) -> Option<SimPaired> {
    Some(SimPaired {
        unit,
        kind,
        name: name.to_string(),
        connected,
    })
}

impl Default for SimReceiver {
    /// As recorded: slot 1 the mouse, 2 to 4 paired but away, 5 and 6 empty.
    fn default() -> SimReceiver {
        SimReceiver {
            id: [0xAB; 16],
            slots: [
                paired([0x12, 0x34, 0x56, 0x78], 2, "MX Master 3S", true),
                paired([0xA0, 0, 0, 2], 1, "Keys", false),
                paired([0xA0, 0, 0, 3], 2, "Mouse", false),
                paired([0xA0, 0, 0, 4], 3, "Pad", false),
                None,
                None,
            ],
            flags: [0, 1, 0],
            discovery_open: false,
            pairing_open: false,
            silent: false,
            writes: Vec::new(),
            mute_pair: false,
            mute_id: 0,
            mute_info: 0,
            discovery_writes: Vec::new(),
            req_times: Vec::new(),
        }
    }
}

impl SimReceiver {
    fn answer(&mut self, request: &[u8], mouse_up: bool, mouse_slot: u8) -> Vec<u8> {
        self.req_times.push(Instant::now());
        if self.silent {
            return Vec::new();
        }
        let (sub, register) = (request[2], request[3]);
        let echo = request.to_vec();
        let mute = |count: &mut u32| std::mem::take(count).checked_sub(1).map(|n| *count = n);
        match (sub, register) {
            (0x83, 0xFB) if mute(&mut self.mute_id).is_some() => Vec::new(),
            (0x83, 0xB5) if mute(&mut self.mute_info).is_some() => Vec::new(),
            (0x81, 0x00) => vec![0x10, 0xFF, 0x81, 0, self.flags[0], self.flags[1], self.flags[2]],
            (0x80, 0x00) => {
                self.flags = [request[4], request[5], request[6]];
                echo
            }
            (0x83, 0xFB) => long(&[&[0x11, 0xFF, 0x83, 0xFB][..], &self.id].concat()),
            (0x83, 0xB5) => self.info(request[4], mouse_up, mouse_slot),
            (0x80, 0xC0) => {
                self.discovery_writes.push([request[4], request[5]]);
                self.discovery_open = request[5] == 1;
                self.writes.push(echo.clone());
                echo
            }
            (0x82, 0xC1) => self.pairing(&echo),
            other => panic!("the simulated receiver does not know {other:02X?}"),
        }
    }

    fn info(&self, selector: u8, mouse_up: bool, mouse_slot: u8) -> Vec<u8> {
        let empty = vec![0x10, 0xFF, 0x8F, 0x83, 0xB5, 0x08, 0];
        let slot = usize::from(selector & 0x0F);
        let Some(Some(p)) = slot.checked_sub(1).and_then(|i| self.slots.get(i)) else {
            return empty;
        };
        let connected = p.connected || (slot == usize::from(mouse_slot) && mouse_up);
        let mut frame = vec![0x11, 0xFF, 0x83, 0xB5, selector];
        if selector & 0xF0 == 0x50 {
            let flags = p.kind | if connected { 0 } else { 0x40 };
            frame.extend([flags, 0x34, 0xB0]);
            frame.extend(p.unit);
            frame.extend([1, 0, 2, 0x0A, 1, 0, 0, 0]);
        } else {
            frame.extend([1, p.name.len() as u8]);
            frame.extend(p.name.bytes());
        }
        long(&frame)
    }

    fn pairing(&mut self, request: &[u8]) -> Vec<u8> {
        self.writes.push(request.to_vec());
        let unanswered = self.mute_pair && request[4] == 1;
        match request[4] {
            1 => self.pairing_open = true,
            2 => self.pairing_open = false,
            3 => self.slots[usize::from(request[5]) - 1] = None,
            _ => {}
        }
        if unanswered {
            return Vec::new();
        }
        request.to_vec()
    }
}
