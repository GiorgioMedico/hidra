//! The worker against a simulated MX Master 3S: it answers from the recorded traces and
//! remembers its diversion, its link and what is pressed. So the same thing can be tried at
//! every single request of a setup, and in random order.

#![allow(clippy::unwrap_used, reason = "a test helper fails like a test")]

use evdev::{EventType, InputEvent};
use hidpp::Channel;
use hidpp::receiver::BOLT_PRODUCT_ID;
use hidra_config::{Action, Config};
use hidra_daemon::dbus::HidraApi;
use hidra_daemon::exec::Executor;
use hidra_daemon::output::Output;
use hidra_daemon::state::State;
use hidra_daemon::worker::{WorkerMsg, run};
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

/// Feature index and function (with our software id) of the writes the mouse remembers.
const SET_CONTROL: [u8; 2] = [0x09, 0x3B];
const GET_THUMB: [u8; 2] = [0x10, 0x1B];
const SET_THUMB: [u8; 2] = [0x10, 0x2B];
/// Writes it only confirms: DPI, SmartShift, main wheel.
const CONFIRMED: [[u8; 2]; 3] = [[0x0D, 0x3B], [0x0E, 0x1B], [0x0F, 0x2B]];
const PING: [u8; 2] = [0x00, 0x1B];
const DIVERT: u8 = 1;

type Hook = Box<dyn FnOnce() + Send>;

struct Mouse {
    /// Recorded request, recorded reply.
    known: HashMap<Vec<u8>, Vec<u8>>,
    /// To the host; `None` once the receiver is unplugged.
    wire: Option<Sender<Vec<u8>>>,
    up: bool,
    diverted: BTreeSet<u16>,
    thumb: bool,
    pressed: BTreeSet<u16>,
    requests: usize,
    /// Pings of the mouse: each reading of its feature table starts with one.
    pings: usize,
    /// The next request ends in an error.
    fail: bool,
    /// Called once, when that many requests have come, before the answer.
    hook: Option<(usize, Hook)>,
}

#[derive(Clone)]
struct Sim(Arc<Mutex<Mouse>>);

fn long(bytes: &[u8]) -> Vec<u8> {
    let mut frame = bytes.to_vec();
    frame.resize(20, 0);
    frame
}

fn recorded() -> HashMap<Vec<u8>, Vec<u8>> {
    let names = "mx3s_slots recorded/fw recorded/name recorded/controls recorded/hosts \
                 recorded/dpi_list recorded/dpi recorded/smartshift recorded/hires recorded/battery";
    let mut known = HashMap::new();
    let on = [0x10, 0xFF, 0x81, 0, 0, 1, 0].to_vec();
    known.insert([0x10, 0xFF, 0x81, 0, 0, 0, 0].to_vec(), on);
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
    fn send(&self, frame: Vec<u8>) {
        if let Some(wire) = &self.wire {
            let _ = wire.send(frame);
        }
    }

    fn answer(&mut self, request: &[u8]) -> Vec<u8> {
        let what = [request[2], request[3]];
        if request[1] == 1 && !self.up {
            // HID++ 1.0 error: connection request failed.
            return vec![0x10, 1, 0x8F, what[0], what[1], 0x04, 0];
        }
        if std::mem::take(&mut self.fail) {
            // HID++ 2.0 error: hardware error.
            return long(&[0x11, 1, 0xFF, what[0], what[1], 0x04]);
        }
        self.pings += usize::from(request[1] == 1 && what == PING);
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
            request.to_vec()
        } else if what == GET_THUMB {
            long(&[0x11, 1, 0x10, 0x1B, u8::from(self.thumb)])
        } else if CONFIRMED.contains(&what) {
            request.to_vec()
        } else {
            let reply = self.known.get(request);
            reply
                .unwrap_or_else(|| panic!("never recorded: {request:02X?}"))
                .clone()
        }
    }

    /// The diverted controls that are down: what the mouse reports.
    fn report_buttons(&self) {
        let mut frame = vec![0x11, 1, 0x09, 0];
        let held = self.pressed.intersection(&self.diverted).take(4);
        frame.extend(held.flat_map(|cid| cid.to_be_bytes()));
        self.send(long(&frame));
    }

    fn set_link(&mut self, up: bool) {
        self.up = up;
        if !up {
            // As after a power cycle.
            self.diverted.clear();
            self.thumb = false;
        }
        self.send(vec![0x10, 1, 0x41, 0x10, if up { 0 } else { 0x40 }, 0, 0]);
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
        let hook = {
            let mut mouse = self.mouse();
            mouse.requests += 1;
            let n = mouse.requests;
            mouse.hook.take_if(|(at, _)| *at == n)
        };
        if let Some((_, call)) = hook {
            call();
        }
        let mut mouse = self.mouse();
        let reply = mouse.answer(request);
        mouse.send(reply);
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
}

/// A worker that has just started on the simulated mouse, with the example config. `hook` is
/// called at request number `at`.
fn start(
    test: &str,
    at: usize,
    hook: impl FnOnce(&Sim, &Arc<Mutex<State>>) + Send + 'static,
) -> Rig {
    let dir = std::env::temp_dir().join(format!("hidra-sim-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    rig(dir.join("config.toml"), at, hook)
}

fn rig(
    path: PathBuf,
    at: usize,
    hook: impl FnOnce(&Sim, &Arc<Mutex<State>>) + Send + 'static,
) -> Rig {
    let text = include_str!("../../../tests/fixtures/example-config.toml");
    let config: Config = toml::from_str(text).unwrap();
    let keys = Keys::default();
    let changes = Arc::new(AtomicUsize::new(0));
    let count = changes.clone();
    let on_change = move |_: &str| {
        count.fetch_add(1, SeqCst);
    };
    let mut state = State::new(config, path, false, Box::new(on_change));
    state.set_output(Executor::new(Box::new(keys.clone())));
    let state = Arc::new(Mutex::new(state));
    let (wire, to_host) = mpsc::channel();
    let sim = Sim(Arc::new(Mutex::new(Mouse {
        known: recorded(),
        wire: Some(wire),
        up: true,
        diverted: BTreeSet::new(),
        thumb: false,
        pressed: BTreeSet::new(),
        requests: 0,
        pings: 0,
        fail: false,
        hook: None,
    })));
    let (s, st) = (sim.clone(), state.clone());
    sim.mouse().hook = Some((at, Box::new(move || hook(&s, &st))));
    let channel = Arc::new(Channel::new(ToHost(to_host), sim.clone()));
    let st = state.clone();
    Rig {
        sim,
        keys,
        changes,
        api: Arc::new(HidraApi::new(state.clone())),
        state,
        worker: thread::spawn(move || run(channel, BOLT_PRODUCT_ID, st)),
    }
}

impl Rig {
    fn online(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.live.get(ID).is_some_and(|l| l.online)
    }

    /// The diversion of the mouse is the one the config asks for.
    fn as_configured(&self) -> bool {
        let state = self.state.lock().unwrap();
        let buttons = &state.config.devices[ID].default.buttons;
        let bound = buttons.iter().filter(|(_, a)| **a != Action::Default);
        let cid = |key: &String| u16::from_str_radix(key.trim_start_matches("0x"), 16).unwrap();
        let want: BTreeSet<u16> = bound.map(|(key, _)| cid(key)).collect();
        let mouse = self.sim.mouse();
        mouse.thumb && mouse.diverted == want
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
        worker.send(WorkerMsg::Shutdown { done }).unwrap();
    }
}

/// The first setup, then a change of bindings with a key held: a stop at any request of the
/// two is acknowledged and leaves nothing diverted and no key down.
#[test]
fn stop_at_every_request() {
    for at in 1..MAX_REQUESTS {
        let (done, stopped) = mpsc::channel();
        let rig = start("stop", at, move |_, state| ask_stop(state, &done));
        let what = format!("stop at request {at}");
        rig.wait(&what, |r| r.online() || r.hook_was_called());
        if !rig.hook_was_called() {
            rig.sim.mouse().press(0x53, true);
            rig.wait(&what, |r| !r.keys.down().is_empty() || r.hook_was_called());
            let change = bind(0x53, r#"{"type":"default"}"#);
            // One signal for the change, one at the end of the setup.
            let end = rig.changes.load(SeqCst) + 2;
            rig.api.set_settings(ID, &change).unwrap();
            rig.wait(&what, |r| {
                r.changes.load(SeqCst) >= end || r.hook_was_called()
            });
        }
        if !rig.hook_was_called() {
            rig.unplug();
            assert!(at > 90, "both setups were tried: {at}");
            return;
        }
        stopped.recv_timeout(WAIT).expect(&what);
        {
            let mouse = rig.sim.mouse();
            assert!(mouse.diverted.is_empty() && !mouse.thumb, "{what}");
        }
        assert_eq!(rig.keys.down(), BTreeSet::new(), "{what}");
        rig.unplug();
    }
    panic!("the scenario never ended");
}

/// The receiver goes away at any request of the first setup: no device stays connected.
#[test]
fn unplug_at_every_request() {
    for at in 1..MAX_REQUESTS {
        let rig = start("unplug", at, |sim, _| sim.mouse().wire = None);
        rig.wait(&format!("unplug at request {at}"), |r| {
            r.online() || r.hook_was_called()
        });
        let last = !rig.hook_was_called();
        rig.unplug();
        if last {
            assert!(at > 70, "the whole setup was tried: {at}");
            return;
        }
    }
    panic!("the setup never ended");
}

/// The mouse reconnects and a client saves a change at any request of the setup. The device
/// still counts as offline, so nobody asks for the change to be applied.
#[test]
fn change_saved_at_every_request_of_a_reconnect() {
    let rig = start("late_change", usize::MAX, |_, _| {});
    rig.wait("first setup", |r| r.online() && r.as_configured());
    for at in 1..MAX_REQUESTS {
        let what = format!("change at request {at}");
        rig.sim.mouse().set_link(false);
        rig.wait(&what, |r| !r.online());
        let (api, bound) = (rig.api.clone(), at % 2 == 0);
        let action = if bound {
            r#"{"type":"keys","keys":["KEY_A"]}"#
        } else {
            r#"{"type":"default"}"#
        };
        let change = bind(0x53, action);
        {
            let mut mouse = rig.sim.mouse();
            let from = mouse.requests;
            let save = move || api.set_settings(ID, &change).unwrap();
            mouse.hook = Some((from + at, Box::new(save)));
            mouse.set_link(true);
        }
        rig.wait(&what, |r| r.online() && r.as_configured());
        if !rig.hook_was_called() {
            assert!(at > 60, "the whole setup was tried: {at}");
            rig.sim.mouse().hook = None;
            return rig.unplug();
        }
    }
    panic!("the setup never ended");
}

/// Longer than the debounce of a link-up (500 ms) and than the delay of a retry (1 s).
const PAST_DELAYS: Duration = Duration::from_millis(1300);

/// Calls `hook` at the next request.
fn at_next_request(rig: &Rig, hook: impl FnOnce() + Send + 'static) {
    let mut mouse = rig.sim.mouse();
    mouse.hook = Some((mouse.requests + 1, Box::new(hook)));
}

/// A change arrives while a setup is failing: its own setup is the other attempt. One more
/// would release what the user holds by then.
#[test]
fn failed_setup_is_not_tried_again_after_a_newer_one() {
    let rig = start("newer", usize::MAX, |_, _| {});
    rig.wait("first setup", |r| r.online() && r.as_configured());
    let (sim, api) = (rig.sim.clone(), rig.api.clone());
    at_next_request(&rig, move || {
        sim.mouse().fail = true;
        api.set_settings(ID, &bind(0x56, r#"{"type":"default"}"#))
            .unwrap();
    });
    // One signal for each change, one at the end of the only setup that works.
    let end = rig.changes.load(SeqCst) + 3;
    rig.api
        .set_settings(ID, &bind(0x52, r#"{"type":"keys","keys":["KEY_A"]}"#))
        .unwrap();
    rig.wait("second change", |r| r.changes.load(SeqCst) >= end);
    assert!(rig.as_configured());
    rig.sim.mouse().press(0x53, true);
    rig.wait("press", |r| !r.keys.down().is_empty());
    let made = rig.requests();
    thread::sleep(PAST_DELAYS);
    assert_eq!(rig.requests(), made, "one setup too many");
    assert!(!rig.keys.down().is_empty(), "the held key went up");
    rig.unplug();
}

/// A link-up with no link-down before it: the mouse may be another one by now.
#[test]
fn link_up_alone_reads_the_features_again() {
    let rig = start("link_up", usize::MAX, |_, _| {});
    rig.wait("first setup", |r| r.online() && r.as_configured());
    thread::sleep(PAST_DELAYS);
    let before = rig.sim.mouse().pings;
    let end = rig.changes.load(SeqCst) + 1;
    rig.sim.mouse().set_link(true);
    rig.wait("second setup", |r| r.changes.load(SeqCst) >= end);
    assert_eq!(rig.sim.mouse().pings, before + 1);
    rig.unplug();
}

/// The next worker must not find the setup of this one still at work.
#[test]
fn a_panicking_worker_waits_for_its_setup() {
    let rig = start("panic", usize::MAX, |_, _| {});
    rig.wait("first setup", |r| r.online() && r.as_configured());
    let (sim, keys) = (rig.sim.clone(), rig.keys.clone());
    at_next_request(&rig, move || {
        keys.panic.store(true, SeqCst);
        sim.mouse().press(0x53, true);
        while keys.panic.load(SeqCst) {
            thread::yield_now();
        }
        // Time for the worker to end, if it does not wait.
        thread::sleep(Duration::from_millis(100));
    });
    let change = bind(0x56, r#"{"type":"default"}"#);
    rig.api.set_settings(ID, &change).unwrap();
    assert!(rig.worker.join().is_err());
    let made = rig.sim.mouse().requests;
    thread::sleep(Duration::from_millis(200));
    assert_eq!(rig.sim.mouse().requests, made, "the setup went on");
    assert_eq!(rig.keys.down(), BTreeSet::new());
}

/// The gesture distance is saved apart from the settings.
#[test]
fn gesture_distance_saved_during_a_reconnect() {
    let rig = start("distance", usize::MAX, |_, _| {});
    rig.wait("first setup", |r| r.online() && r.as_configured());
    rig.sim.mouse().set_link(false);
    rig.wait("link down", |r| !r.online());
    // After the feature table and the reading of the config, before the end.
    let late = rig.requests() * 3 / 4;
    let api = rig.api.clone();
    let end = rig.changes.load(SeqCst) + 3;
    {
        let mut mouse = rig.sim.mouse();
        let save = move || api.set_gesture_threshold(ID, 77).unwrap();
        mouse.hook = Some((mouse.requests + late, Box::new(save)));
        mouse.set_link(true);
    }
    // The change, the setup it came in, the setup that applies it.
    rig.wait("setup with the distance", |r| r.changes.load(SeqCst) >= end);
    rig.unplug();
}

/// Xorshift: the same steps at every run.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

const SEED: u64 = 0x5EED_1DEA;
const ROUNDS: usize = 300;
const MAX_STEPS: usize = 8;
/// Longest pause between two steps, about the time of a simulated setup.
const MAX_PAUSE_US: usize = 1500;

/// Presses, releases, new bindings and lost links, in any order and at any moment. When it is
/// quiet again, no key is down and the mouse is as the config says.
#[test]
fn random_use() {
    let actions = [
        r#"{"type":"default"}"#,
        r#"{"type":"keys","keys":["KEY_LEFTALT","KEY_LEFT"]}"#,
        r#"{"type":"keys","keys":["KEY_LEFTALT","KEY_B"]}"#,
        r#"{"type":"gestures","preset":"media"}"#,
    ];
    let mut random = Random(SEED);
    let rig = start("random", usize::MAX, |_, _| {});
    rig.wait("first setup", |r| r.online() && r.as_configured());
    for round in 0..ROUNDS {
        for _ in 0..=random.below(MAX_STEPS) {
            let cid = CIDS[random.below(CIDS.len())];
            match random.below(6) {
                0..=1 => rig.sim.mouse().press(cid, true),
                2 => rig.sim.mouse().press(cid, false),
                3 => {
                    let up = rig.sim.mouse().up;
                    rig.sim.mouse().set_link(!up);
                }
                _ => {
                    let change = bind(cid, actions[random.below(actions.len())]);
                    rig.api.set_settings(ID, &change).unwrap();
                }
            }
            let pause = random.below(MAX_PAUSE_US) as u64;
            thread::sleep(Duration::from_micros(pause));
        }
        let up = {
            let mut mouse = rig.sim.mouse();
            CIDS.iter().for_each(|cid| mouse.press(*cid, false));
            mouse.up
        };
        rig.wait(&format!("round {round}"), |r| {
            r.online() == up && (!up || r.as_configured()) && r.keys.down().is_empty()
        });
    }
    let made = rig.requests();
    assert!(made > ROUNDS * 20, "only {made} requests");
    rig.unplug();
}
