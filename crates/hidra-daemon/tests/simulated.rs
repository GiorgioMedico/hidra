//! The worker against a simulated MX Master 3S: it answers from the recorded traces and
//! remembers its diversion, its link and what is pressed. So the same thing can be tried at
//! every single request of a setup, and in random order.

#![allow(clippy::unwrap_used, reason = "a test helper fails like a test")]

// The simulated receiver and mouse, shared with `pairing.rs`.
include!("sim/common.rs");

use hidra_config::{DeviceView, KeyRef, LocalDevice, export_text, from_logid};
use std::str::FromStr;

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
    random_steps("random", ROUNDS, false);
}

/// The same with another application coming in front at any moment, too.
#[test]
fn random_use_with_apps() {
    random_steps("random_apps", APP_ROUNDS, true);
}

/// Fewer than without apps: a switch waits 150 ms for the focus to settle.
const APP_ROUNDS: usize = 60;

fn random_steps(test: &str, rounds: usize, with_apps: bool) {
    let apps = [None, Some(TERM), Some(PAN), Some(BAD), Some("none.desktop")];
    let actions = [
        r#"{"type":"default"}"#,
        r#"{"type":"keys","keys":["KEY_LEFTALT","KEY_LEFT"]}"#,
        r#"{"type":"keys","keys":["KEY_LEFTALT","KEY_B"]}"#,
        r#"{"type":"gestures","preset":"media"}"#,
    ];
    let mut random = Random(SEED);
    let rig = start(test, usize::MAX, |_, _| {});
    rig.wait("first setup", |r| r.online() && r.as_configured());
    for round in 0..rounds {
        for _ in 0..=random.below(MAX_STEPS) {
            let cid = CIDS[random.below(CIDS.len())];
            match random.below(if with_apps { 7 } else { 6 }) {
                0..=1 => rig.sim.mouse().press(cid, true),
                2 => rig.sim.mouse().press(cid, false),
                3 => {
                    let up = rig.sim.mouse().up;
                    rig.sim.mouse().set_link(!up);
                }
                6 => in_front(&rig, apps[random.below(apps.len())]),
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
    assert!(made > rounds * 20, "only {made} requests");
    quiet(&rig);
    assert!(rig.as_configured());
    rig.unplug();
}

/// A little more than the time a switch waits for the focus.
const SETTLE_AND_MORE: Duration = Duration::from_millis(250);

/// Another application is in front.
fn in_front(rig: &Rig, app: Option<&str>) {
    let app = app.map(str::to_string);
    rig.state.lock().unwrap().set_active_app(app);
}

/// Waits until the worker sends nothing for a while: what was asked for is done.
fn quiet(rig: &Rig) {
    let mut last = (rig.requests(), 0);
    while last.1 < 4 {
        thread::sleep(Duration::from_millis(25));
        let now = rig.requests();
        last = if now == last.0 {
            (now, last.1 + 1)
        } else {
            (now, 0)
        };
    }
}

/// The settled mouse, as the config says for the application in front.
fn settled(rig: &Rig, what: &str) {
    // A switch starts when the focus has settled.
    thread::sleep(SETTLE_AND_MORE);
    rig.wait(what, |r| r.as_configured());
    quiet(rig);
    assert!(rig.as_configured(), "{what}");
}

fn writes(rig: &Rig) -> Vec<String> {
    rig.sim.mouse().take_writes()
}

/// A rig with the first setup done and its writes forgotten.
fn ready(test: &str) -> Rig {
    let rig = start(test, usize::MAX, |_, _| {});
    rig.wait("first setup", |r| r.online() && r.as_configured());
    quiet(&rig);
    writes(&rig);
    rig
}

/// A switch writes the DPI and the controls that differ, and nothing else.
#[test]
fn a_switch_writes_only_the_difference() {
    let rig = ready("switch_diff");
    let before = rig.requests();
    in_front(&rig, Some(TERM));
    settled(&rig, "to the terminal");
    let switch = rig.requests() - before;
    // The first call has no `0x52` bound, and the app takes `0x53` back.
    assert_eq!(
        writes(&rig),
        ["dpi 800", "control 52 divert", "control 53 undivert"]
    );
    assert_eq!(switch, 3, "one request for each write");
    // Back: the same three, the other way.
    in_front(&rig, None);
    settled(&rig, "back to the default");
    assert_eq!(
        writes(&rig),
        ["dpi 1000", "control 52 undivert", "control 53 divert"]
    );
    // An app that differs in one control only, and not in the DPI: a DPI changed by a button
    // is left alone.
    in_front(&rig, Some(PAN));
    settled(&rig, "to the pan app");
    assert_eq!(writes(&rig), ["control 56 divert raw"]);
    // From one profile to another, only what separates the two.
    in_front(&rig, Some(TERM));
    settled(&rig, "pan to terminal");
    assert_eq!(
        writes(&rig),
        [
            "dpi 800",
            "control 52 divert",
            "control 53 undivert",
            "control 56 divert"
        ]
    );
    // An app with no profile is the default profile, and the profile it came from already is
    // not on the mouse: this is a switch too.
    in_front(&rig, Some("none.desktop"));
    settled(&rig, "to an app without profile");
    assert_eq!(writes(&rig).len(), 3);
    assert!(rig.sim.mouse().take_writes().is_empty());
    rig.unplug();
}

/// Two profiles that differ in the DPI only: a switch writes the DPI.
#[test]
fn a_switch_between_profiles_that_differ_in_the_dpi() {
    let rig = ready("switch_dpi");
    in_front(&rig, Some(TERM));
    settled(&rig, "to the terminal");
    writes(&rig);
    in_front(&rig, Some(TERM2));
    settled(&rig, "to the other terminal");
    assert_eq!(writes(&rig), ["dpi 900"]);
    rig.unplug();
}

/// What a switch costs against a full setup of the same device, with the same two profiles.
#[test]
fn a_switch_is_much_cheaper_than_a_setup() {
    let rig = ready("switch_cost");
    in_front(&rig, Some(TERM));
    settled(&rig, "to the terminal");
    let before = rig.requests();
    in_front(&rig, None);
    settled(&rig, "back");
    let switch = rig.requests() - before;
    let before = rig.requests();
    rig.api.set_settings(ID, r#"{"dpi":1100}"#).unwrap();
    rig.wait("full setup", |r| r.sim.mouse().dpi() == Some(1100));
    quiet(&rig);
    let full = rig.requests() - before;
    eprintln!("requests: switch {switch}, full setup {full}");
    assert_eq!(switch, 3);
    assert!(full >= 5 * switch, "a setup is {full} requests");
    // A full setup after a reconnect reads the features of the mouse again.
    let before = rig.requests();
    rig.sim.mouse().set_link(false);
    rig.wait("down", |r| !r.online());
    rig.sim.mouse().set_link(true);
    rig.wait("up", |r| r.online() && r.as_configured());
    quiet(&rig);
    eprintln!(
        "requests: full setup after a reconnect {}",
        rig.requests() - before
    );
    rig.unplug();
}

/// Ten switches in a burst: the mouse gets the last profile, in one switch.
#[test]
fn a_burst_ends_on_the_last_profile() {
    let rig = ready("burst");
    let apps = [Some(TERM), Some(PAN), None, Some(BAD)];
    for i in 0..10 {
        in_front(&rig, apps[i % apps.len()]);
    }
    in_front(&rig, Some(TERM));
    settled(&rig, "burst");
    assert_eq!(
        writes(&rig),
        ["dpi 800", "control 52 divert", "control 53 undivert"]
    );
    // A burst that ends where it began writes nothing.
    for app in [Some(PAN), Some(TERM), Some(PAN), None] {
        in_front(&rig, app);
    }
    in_front(&rig, Some(TERM));
    thread::sleep(Duration::from_millis(40));
    in_front(&rig, None);
    in_front(&rig, Some(TERM));
    quiet(&rig);
    assert!(
        writes(&rig).is_empty(),
        "the profile was the last one already"
    );
    rig.unplug();
}

/// A key held by a button is not cut by a switch, nor a gesture changed half way: the switch
/// waits for the release.
#[test]
fn a_switch_waits_for_the_buttons() {
    let rig = ready("switch_held");
    rig.sim.mouse().press(0x53, true);
    rig.wait("press", |r| !r.keys.down().is_empty());
    in_front(&rig, Some(TERM));
    thread::sleep(Duration::from_millis(400));
    assert!(writes(&rig).is_empty(), "switched with a key held");
    assert!(!rig.keys.down().is_empty());
    rig.sim.mouse().press(0x53, false);
    settled(&rig, "after the release");
    assert_eq!(rig.keys.down(), BTreeSet::new());
    assert_eq!(writes(&rig).len(), 3);
    // A gesture button held: the same.
    rig.sim.mouse().press(0xC3, true);
    quiet(&rig);
    in_front(&rig, None);
    thread::sleep(Duration::from_millis(400));
    assert!(writes(&rig).is_empty(), "switched in a gesture");
    rig.sim.mouse().press(0xC3, false);
    settled(&rig, "after the gesture");
    assert_eq!(writes(&rig).len(), 3);
    rig.unplug();
}

/// A button held for as long as the user likes: the switch waits, nothing is cut, and it comes
/// right after the release.
#[test]
fn a_held_key_is_never_cut_by_a_switch() {
    let rig = ready("switch_long_hold");
    rig.sim.mouse().press(0x53, true);
    rig.wait("press", |r| !r.keys.down().is_empty());
    in_front(&rig, Some(TERM));
    thread::sleep(Duration::from_millis(1500));
    assert!(writes(&rig).is_empty(), "switched with a key held");
    assert!(!rig.keys.down().is_empty(), "the key was cut");
    rig.sim.mouse().press(0x53, false);
    rig.wait("the switch", |r| r.as_configured());
    assert_eq!(rig.keys.down(), BTreeSet::new());
    quiet(&rig);
    rig.unplug();
}

/// A link that goes down while the buttons are held ends the wait.
#[test]
fn a_lost_link_ends_the_wait() {
    let rig = ready("switch_link");
    rig.sim.mouse().press(0x53, true);
    rig.wait("press", |r| !r.keys.down().is_empty());
    in_front(&rig, Some(TERM));
    thread::sleep(Duration::from_millis(250));
    rig.sim.mouse().set_link(false);
    rig.wait("offline", |r| !r.online());
    assert_eq!(rig.keys.down(), BTreeSet::new());
    rig.sim.mouse().pressed.clear();
    rig.sim.mouse().set_link(true);
    rig.wait("reconnected", |r| r.online() && r.as_configured());
    quiet(&rig);
    assert!(rig.as_configured());
    rig.unplug();
}

/// A switch is asked for at any request of a setup that a save started, and the other way
/// round: the mouse ends with the settings for the application in front.
#[test]
fn a_switch_during_a_setup() {
    let rig = ready("switch_in_setup");
    for at in 1..MAX_REQUESTS {
        let what = format!("switch at request {at}");
        let (state, to) = (rig.state.clone(), [None, Some(TERM), Some(PAN)][at % 3]);
        at_request(&rig, at, move || {
            state.lock().unwrap().set_active_app(to.map(str::to_string));
        });
        let dpi = 1100 + (at % 7) as u16 * 50;
        rig.api
            .set_settings(ID, &format!(r#"{{"dpi":{dpi}}}"#))
            .unwrap();
        settled(&rig, &what);
        if !rig.hook_was_called() {
            assert!(at > 20, "the whole setup was tried: {at}");
            return rig.unplug();
        }
    }
    panic!("the setup never ended");
}

/// The first setup of a device that is not online yet, with the application changing at any
/// of its requests: the setup asks for another when it was not the last.
#[test]
fn a_switch_during_the_first_setup() {
    for at in 1..MAX_REQUESTS {
        let what = format!("switch at request {at}");
        let rig = start("switch_first", at, move |_, state| {
            state.lock().unwrap().set_active_app(Some(TERM.into()));
        });
        rig.wait(&what, |r| r.hook_was_called() || r.online());
        rig.wait(&what, |r| r.online() && r.as_configured());
        // The hook can still come, in the reads of the Easy-Switch channels after the device is
        // recorded; the switch it asks for then is done once the focus has settled.
        thread::sleep(Duration::from_millis(40));
        let last = !rig.hook_was_called();
        rig.wait(&what, |r| r.as_configured());
        quiet(&rig);
        assert!(rig.as_configured(), "{what}");
        rig.unplug();
        if last {
            return;
        }
    }
    panic!("the setup never ended");
}

/// Calls `hook` at request number `at` from now.
fn at_request(rig: &Rig, at: usize, hook: impl FnOnce() + Send + 'static) {
    let mut mouse = rig.sim.mouse();
    mouse.hook = Some((mouse.requests + at, Box::new(hook)));
}

/// The application changes again at each request of a switch.
#[test]
fn a_switch_during_a_switch() {
    let rig = ready("switch_in_switch");
    for at in 1..=3 {
        let what = format!("second switch at request {at}");
        let state = rig.state.clone();
        at_request(&rig, at, move || {
            state.lock().unwrap().set_active_app(Some(PAN.into()));
        });
        in_front(&rig, Some(TERM));
        rig.wait(&what, |r| r.hook_was_called());
        settled(&rig, &what);
        assert_eq!(rig.state.lock().unwrap().active_app.as_deref(), Some(PAN));
        in_front(&rig, None);
        settled(&rig, &what);
    }
    rig.unplug();
}

/// A stop after a switch, or at any request of one, undoes the controls that only an app
/// binds.
#[test]
fn a_stop_undoes_what_an_app_binds() {
    let rig = ready("stop_after_switch");
    in_front(&rig, Some(TERM));
    settled(&rig, "to the terminal");
    assert!(
        rig.sim.mouse().diverted.contains(&0x52),
        "only the app binds 0x52"
    );
    let (done, stopped) = mpsc::channel();
    ask_stop(&rig.state, &done);
    stopped.recv_timeout(WAIT).unwrap();
    assert!(rig.sim.mouse().diverted.is_empty() && !rig.sim.mouse().thumb);
    rig.unplug();
    for at in 1..=3 {
        let (done, stopped) = mpsc::channel();
        let rig = ready("stop_in_switch");
        let state = rig.state.clone();
        at_request(&rig, at, move || ask_stop(&state, &done));
        in_front(&rig, Some(TERM));
        stopped.recv_timeout(WAIT).expect("the stop");
        let mouse = rig.sim.mouse();
        assert!(
            mouse.diverted.is_empty() && !mouse.thumb,
            "stop at request {at}"
        );
        drop(mouse);
        rig.unplug();
    }
}

/// The link goes down at each request of a switch: when it is back the mouse has the settings
/// for the application in front, which is not what a switch would have written.
#[test]
fn a_disconnect_during_a_switch() {
    for at in 1..=3 {
        let rig = ready("switch_disconnect");
        let sim = rig.sim.clone();
        at_request(&rig, at, move || sim.mouse().set_link(false));
        in_front(&rig, Some(TERM));
        rig.wait("offline", |r| r.hook_was_called() && !r.online());
        assert_eq!(rig.keys.down(), BTreeSet::new());
        let made = rig.requests();
        rig.sim.mouse().set_link(true);
        rig.wait("back", |r| r.online() && r.as_configured());
        quiet(&rig);
        assert!(
            rig.requests() - made > 50,
            "a full setup, not a switch (at {at})"
        );
        // The next switch starts from what that setup wrote.
        writes(&rig);
        in_front(&rig, None);
        settled(&rig, "back to the default");
        assert_eq!(writes(&rig).len(), 3, "at {at}");
        rig.unplug();
    }
}

/// A save of the default profile while an app is in front puts the app's settings on the mouse.
#[test]
fn a_save_of_the_default_keeps_the_app_in_front() {
    let rig = ready("save_default");
    in_front(&rig, Some(TERM));
    settled(&rig, "to the terminal");
    rig.api.set_settings(ID, r#"{"dpi":1600}"#).unwrap();
    quiet(&rig);
    settled(&rig, "after the save");
    assert_eq!(rig.sim.mouse().dpi(), Some(800), "the app's DPI wins");
    let bind = bind(0x56, r#"{"type":"keys","keys":["KEY_A"]}"#);
    rig.api.set_settings(ID, &bind).unwrap();
    settled(&rig, "after the binding");
    assert!(rig.sim.mouse().diverted.contains(&0x56));
    // Leaving the app: the new default.
    in_front(&rig, None);
    settled(&rig, "back");
    assert_eq!(rig.sim.mouse().dpi(), Some(1600));
    rig.unplug();
}

/// A save of the app's profile while it is in front, and one while another is.
#[test]
fn a_save_of_an_app_profile() {
    let rig = ready("save_app");
    in_front(&rig, Some(TERM));
    settled(&rig, "to the terminal");
    rig.api
        .set_app_settings(ID, TERM, r#"{"dpi":700}"#)
        .unwrap();
    settled(&rig, "the app's DPI");
    assert_eq!(rig.sim.mouse().dpi(), Some(700));
    let made = rig.requests();
    rig.api.set_app_settings(ID, PAN, r#"{"dpi":600}"#).unwrap();
    quiet(&rig);
    assert_eq!(
        rig.requests(),
        made,
        "another app: the mouse is not touched"
    );
    in_front(&rig, Some(PAN));
    settled(&rig, "to the pan app");
    assert_eq!(rig.sim.mouse().dpi(), Some(600));
    rig.unplug();
}

/// A profile with a value the mouse cannot take: that field is skipped and reported, the rest
/// works, and the default's value stays.
#[test]
fn an_invalid_field_of_a_profile_is_skipped_and_reported() {
    let rig = ready("bad_app");
    in_front(&rig, Some(BAD));
    settled(&rig, "to the bad app");
    assert_eq!(rig.sim.mouse().dpi(), Some(1000), "the default's DPI stays");
    assert!(
        rig.sim.mouse().diverted.contains(&0x52),
        "the valid binding works"
    );
    let errors = |rig: &Rig| rig.state.lock().unwrap().live[ID].errors.clone();
    let found = errors(&rig);
    let named = |field: &str| {
        found
            .iter()
            .any(|e| e.starts_with(&format!("apps.{BAD}.{field}")))
    };
    assert!(named("dpi") && named("buttons.0x0050"), "{found:?}");
    in_front(&rig, None);
    settled(&rig, "back");
    assert!(
        errors(&rig).iter().all(|e| !e.starts_with("apps.")),
        "{:?}",
        errors(&rig)
    );
    // The same from a setup: the app is in front when the mouse connects.
    in_front(&rig, Some(BAD));
    rig.wait("switched", |r| r.sim.mouse().diverted.contains(&0x52));
    quiet(&rig);
    rig.sim.mouse().set_link(false);
    rig.wait("down", |r| !r.online());
    rig.sim.mouse().set_link(true);
    rig.wait("up", |r| r.online() && r.as_configured());
    assert!(
        errors(&rig).iter().any(|e| e.starts_with("apps.")),
        "{:?}",
        errors(&rig)
    );
    rig.unplug();
}

/// The default profile does not manage the DPI, one app does: leaving the app puts back the
/// value the mouse had.
#[test]
fn a_field_only_an_app_manages_goes_back() {
    let rig = ready_without_default_dpi("only_app");
    assert_eq!(rig.sim.mouse().dpi(), None, "nothing managed it");
    in_front(&rig, Some(TERM));
    settled(&rig, "to the terminal");
    // The mouse says 1500 (the recorded reading) before the app writes 800.
    assert_eq!(
        writes(&rig),
        ["dpi 800", "control 52 divert", "control 53 undivert"]
    );
    in_front(&rig, None);
    rig.wait("back", |r| r.sim.mouse().dpi() == Some(1500));
    quiet(&rig);
    assert_eq!(writes(&rig)[0], "dpi 1500");
    // Again, and a save in between does not lose it.
    in_front(&rig, Some(TERM));
    rig.wait("again", |r| r.sim.mouse().dpi() == Some(800));
    quiet(&rig);
    rig.api
        .set_settings(ID, r#"{"smartshift":{"enabled":true,"threshold":12}}"#)
        .unwrap();
    quiet(&rig);
    writes(&rig);
    in_front(&rig, None);
    rig.wait("back again", |r| r.sim.mouse().dpi() == Some(1500));
    rig.unplug();
}

fn ready_without_default_dpi(test: &str) -> Rig {
    let rig = start(test, usize::MAX, |_, _| {});
    rig.wait("first setup", |r| r.online() && r.as_configured());
    quiet(&rig);
    rig.sim.mouse().dpi = None;
    let mut state = rig.state.lock().unwrap();
    let mut config = state.config.clone();
    config.devices.get_mut(ID).unwrap().default.dpi = None;
    state.config = config;
    drop(state);
    // A save makes the setup read the config again.
    rig.api
        .set_settings(ID, r#"{"smartshift":{"enabled":true,"threshold":10}}"#)
        .unwrap();
    rig.wait("setup", |r| r.as_configured());
    quiet(&rig);
    writes(&rig);
    rig
}

/// A write of a switch that failed: what the mouse has is no longer known, so a full setup
/// follows and puts the profile on it, with no other change of focus.
#[test]
fn a_switch_that_failed_is_followed_by_a_setup() {
    for at in 1..=3 {
        let rig = ready("switch_failed");
        let sim = rig.sim.clone();
        at_request(&rig, at, move || sim.mouse().fail = true);
        in_front(&rig, Some(TERM));
        rig.wait("the failure", |r| r.hook_was_called());
        let made = rig.requests();
        // After the delay of a retry.
        rig.wait(&format!("the retry, failure at {at}"), |r| {
            r.requests() > made + 20 && r.as_configured()
        });
        quiet(&rig);
        assert!(rig.as_configured());
        rig.unplug();
    }
}

/// A control that failed in a full setup is not taken for written: the next switch, which by the
/// two profiles would not touch it, writes it.
#[test]
fn a_control_that_failed_in_a_setup_is_written_by_the_next_switch() {
    let rig = ready("setup_failed");
    let sim = rig.sim.clone();
    sim.mouse().diverted.remove(&0x53);
    sim.mouse().fail_control = Some(0x53);
    // A save makes a full setup, which writes the controls again.
    rig.api.set_settings(ID, r#"{"dpi":1100}"#).unwrap();
    rig.wait("the setup", |r| r.sim.mouse().dpi() == Some(1100));
    quiet(&rig);
    assert!(
        !rig.sim.mouse().diverted.contains(&0x53),
        "the write should have failed"
    );
    in_front(&rig, Some(PAN));
    settled(&rig, "the switch after the failed setup");
    rig.unplug();
}

/// A control pressed after the switch bound its bindings and before it was undiverted: its release
/// is never reported, and that does not hold up the next switch.
#[test]
fn a_press_during_a_switch_does_not_block_the_next() {
    let rig = ready("press_in_switch");
    let sim = rig.sim.clone();
    // The first request of the switch to the terminal, which unbinds 0x53.
    at_request(&rig, 1, move || sim.mouse().press(0x53, true));
    in_front(&rig, Some(TERM));
    rig.wait("the switch", |r| r.hook_was_called());
    settled(&rig, "to the terminal");
    rig.sim.mouse().press(0x53, false);
    writes(&rig);
    let begin = Instant::now();
    in_front(&rig, None);
    settled(&rig, "back");
    assert!(
        begin.elapsed() < Duration::from_secs(3),
        "it waited for a release"
    );
    assert_eq!(writes(&rig).len(), 3);
    rig.unplug();
}

/// Only the app changes while a full setup runs, and a key is held by then: the key is not cut.
#[test]
fn an_app_change_during_a_setup_does_not_cut_a_key() {
    let rig = ready("app_in_setup");
    let (sim, state) = (rig.sim.clone(), rig.state.clone());
    at_request(&rig, 20, move || {
        sim.mouse().press(0x53, true);
        state.lock().unwrap().set_active_app(Some(TERM.into()));
    });
    rig.api.set_settings(ID, r#"{"dpi":1100}"#).unwrap();
    rig.wait("the setup", |r| r.hook_was_called());
    rig.wait("press", |r| !r.keys.down().is_empty());
    thread::sleep(Duration::from_millis(1000));
    assert!(!rig.keys.down().is_empty(), "the key was cut");
    rig.sim.mouse().press(0x53, false);
    settled(&rig, "after the release");
    assert_eq!(rig.keys.down(), BTreeSet::new());
    rig.unplug();
}

/// Leaving the app while the mouse is offline, or with a removed profile: the full setup puts
/// back the value the mouse had.
#[test]
fn a_full_setup_puts_back_what_an_app_changed() {
    let rig = ready_without_default_dpi("baseline_setup");
    in_front(&rig, Some(TERM));
    settled(&rig, "to the terminal");
    rig.sim.mouse().set_link(false);
    rig.wait("down", |r| !r.online());
    in_front(&rig, None);
    rig.sim.mouse().set_link(true);
    rig.wait("the DPI is back", |r| r.sim.mouse().dpi() == Some(1500));
    quiet(&rig);
    // A profile that is removed while in front.
    in_front(&rig, Some(TERM));
    settled(&rig, "to the terminal again");
    rig.api.remove_app(ID, TERM).unwrap();
    rig.wait("the DPI is back again", |r| {
        r.sim.mouse().dpi() == Some(1500)
    });
    rig.unplug();
}

/// A switch that read the value and wrote the DPI, then failed on a control, keeps what it read.
#[test]
fn a_failed_switch_keeps_the_value_it_read() {
    let rig = ready_without_default_dpi("baseline_failed");
    let sim = rig.sim.clone();
    // Read the DPI, write it, then the first control.
    at_request(&rig, 3, move || sim.mouse().fail = true);
    in_front(&rig, Some(TERM));
    rig.wait("the failure", |r| r.hook_was_called());
    // The retry is a full setup, which writes the app's DPI again.
    rig.wait("the retry", |r| r.as_configured());
    quiet(&rig);
    in_front(&rig, None);
    rig.wait("back", |r| r.sim.mouse().dpi() == Some(1500));
    rig.unplug();
}

/// The app's DPI is the one the mouse had: leaving it must not lose the value for the next app.
#[test]
fn an_app_that_sets_what_the_mouse_had() {
    let rig = ready_without_default_dpi("baseline_same");
    let dpi_is = |rig: &Rig, dpi| rig.wait("the DPI", |r| r.sim.mouse().dpi() == Some(dpi));
    in_front(&rig, Some(SAME));
    dpi_is(&rig, 1500);
    quiet(&rig);
    // Leaving it writes nothing: the mouse has the value it had.
    writes(&rig);
    in_front(&rig, None);
    thread::sleep(SETTLE_AND_MORE);
    quiet(&rig);
    assert_eq!(writes(&rig), Vec::<String>::new());
    in_front(&rig, Some(TERM));
    dpi_is(&rig, 800);
    quiet(&rig);
    writes(&rig);
    in_front(&rig, None);
    dpi_is(&rig, 1500);
    quiet(&rig);
    assert!(writes(&rig).contains(&"dpi 1500".to_string()));
    rig.unplug();
}

/// A control that refuses its write for good does not cost a full setup at every switch.
#[test]
fn a_control_that_refuses_does_not_cost_a_setup() {
    let rig = ready("refusing");
    rig.sim.mouse().refuse_control = Some(0x53);
    rig.api.set_settings(ID, r#"{"dpi":1100}"#).unwrap();
    rig.wait("the setup", |r| r.sim.mouse().dpi() == Some(1100));
    quiet(&rig);
    // Each way of writing it is found out once, by a full setup.
    for app in [Some(TERM), None] {
        in_front(&rig, app);
        thread::sleep(SETTLE_AND_MORE + PAST_DELAYS);
        quiet(&rig);
    }
    no_setup_follows(&rig, [Some(TERM), None, Some(TERM)], 1100);
    rig.unplug();
}

/// Each switch in `apps` ends with the DPI the app has (`other` for none), and no full setup
/// follows it.
fn no_setup_follows<const N: usize>(rig: &Rig, apps: [Option<&str>; N], other: u16) {
    for app in apps {
        in_front(rig, app);
        rig.wait("the switch", |r| {
            r.sim.mouse().dpi() == Some(app.map_or(other, |_| 800))
        });
        quiet(rig);
        let made = rig.requests();
        thread::sleep(PAST_DELAYS);
        assert_eq!(rig.requests(), made, "a setup followed the switch");
    }
}

/// A control that refuses only to be diverted costs one full setup, not one at each entry to
/// the app that binds it.
#[test]
fn a_control_that_refuses_to_divert_costs_one_setup() {
    let rig = ready("refusing_divert");
    rig.sim.mouse().refuse_divert = Some(0x53);
    rig.api.set_settings(ID, r#"{"dpi":1100}"#).unwrap();
    rig.wait("the setup", |r| r.sim.mouse().dpi() == Some(1100));
    quiet(&rig);
    // The terminal undiverts 0x53, which works; leaving it diverts 0x53 again, which does not.
    for app in [Some(TERM), None] {
        in_front(&rig, app);
        thread::sleep(SETTLE_AND_MORE + PAST_DELAYS);
        quiet(&rig);
    }
    no_setup_follows(&rig, [Some(TERM), None, Some(TERM), None], 1100);
    rig.unplug();
}

/// A button pressed after the switch was cleared to start and before its bindings are handed
/// over, on a control the new profile does not divert: its key goes up with the new bindings,
/// it is not left down for a release that is never reported.
#[test]
fn a_key_pressed_as_a_switch_starts_is_not_left_down() {
    let rig = ready("press_at_switch_start");
    in_front(&rig, Some(TERM));
    // The switch starts when the focus has settled and then reads the state: held up there.
    let state = rig.state.lock().unwrap();
    thread::sleep(SETTLE_AND_MORE);
    rig.sim.mouse().press(0x53, true);
    thread::sleep(Duration::from_millis(100));
    assert!(!rig.keys.down().is_empty(), "the key is down");
    drop(state);
    rig.wait("the switch", |r| r.as_configured());
    quiet(&rig);
    rig.wait("the key goes up", |r| r.keys.down().is_empty());
    rig.sim.mouse().press(0x53, false);
    quiet(&rig);
    assert_eq!(rig.keys.down(), BTreeSet::new());
    rig.unplug();
}

/// The app comes to the front while the mouse is offline, and the full setup that follows writes
/// its value: it read what the mouse had first, so leaving the app puts that back.
#[test]
fn an_app_entered_while_offline_goes_back() {
    let rig = ready_without_default_dpi("baseline_entered_offline");
    rig.sim.mouse().set_link(false);
    rig.wait("down", |r| !r.online());
    in_front(&rig, Some(TERM));
    rig.sim.mouse().set_link(true);
    rig.wait("the app's DPI", |r| r.sim.mouse().dpi() == Some(800));
    quiet(&rig);
    in_front(&rig, None);
    rig.wait("the DPI is back", |r| r.sim.mouse().dpi() == Some(1500));
    rig.unplug();
}

/// The read of the baseline fails at a switch; the full setup that follows reads it again before
/// it writes the app's value.
#[test]
fn a_baseline_that_could_not_be_read_is_read_by_the_next_setup() {
    let rig = ready_without_default_dpi("baseline_read_failed");
    let sim = rig.sim.clone();
    // The first request of the switch is the read of the DPI.
    at_request(&rig, 1, move || sim.mouse().fail = true);
    in_front(&rig, Some(TERM));
    rig.wait("the failure", |r| r.hook_was_called());
    rig.wait("the app's DPI", |r| r.sim.mouse().dpi() == Some(800));
    quiet(&rig);
    in_front(&rig, None);
    rig.wait("the DPI is back", |r| r.sim.mouse().dpi() == Some(1500));
    rig.unplug();
}

/// The same for the direction of the thumb wheel, which only an app manages.
#[test]
fn a_thumb_direction_entered_by_a_setup_goes_back() {
    let rig = start("baseline_thumb", usize::MAX, |_, _| {});
    rig.wait("first setup", |r| r.online() && r.as_configured());
    quiet(&rig);
    let mut config = rig.state.lock().unwrap().config.clone();
    config.devices.get_mut(ID).unwrap().default.thumbwheel = None;
    rig.state.lock().unwrap().config = config;
    rig.api.set_settings(ID, r#"{"dpi":1100}"#).unwrap();
    rig.wait("setup", |r| r.sim.mouse().dpi() == Some(1100));
    quiet(&rig);
    rig.sim.mouse().set_link(false);
    rig.wait("down", |r| !r.online());
    in_front(&rig, Some(THUMB));
    rig.sim.mouse().set_link(true);
    rig.wait("inverted", |r| r.sim.mouse().thumb_inverted);
    quiet(&rig);
    in_front(&rig, None);
    rig.wait("back", |r| !r.sim.mouse().thumb_inverted);
    rig.unplug();
}

/// Resetting the DPI of the app in front, which the default profile does not manage, puts back
/// the value the mouse had.
#[test]
fn a_reset_of_the_dpi_puts_the_baseline_back() {
    let rig = ready_without_default_dpi("reset_baseline");
    in_front(&rig, Some(TERM));
    rig.wait("the app's DPI", |r| r.sim.mouse().dpi() == Some(800));
    quiet(&rig);
    rig.api
        .reset_app_settings(ID, TERM, &["dpi".to_string()])
        .unwrap();
    rig.wait("the DPI is back", |r| r.sim.mouse().dpi() == Some(1500));
    rig.unplug();
}

/// An invented `logid.cfg` with a little of everything Hidra takes.
const LOGID_CFG: &str = r#"
devices: ({
    name: "MX Master 3S";
    dpi: 1600;
    smartshift: { on: true; threshold: 20; };
    hiresscroll: { hires: false; invert: true; };
    thumbwheel: {
        divert: true;
        left: { mode: "OnInterval"; interval: 4;
                action: { type: "Keypress"; keys: ["KEY_VOLUMEDOWN"]; }; };
        right: { mode: "OnInterval"; interval: 4;
                 action: { type: "ChangeHost"; host: 2; }; };
    };
    buttons: (
        { cid: 0x52; action: { type: "CycleDPI"; dpis: [800, 1600]; }; },
        { cid: 0x53; action: { type: "Keypress"; keys: ["KEY_LEFTCTRL", "KEY_C"]; }; },
        { cid: 0xc4; action: { type: "ToggleSmartShift"; }; },
        { cid: 0xc3; action: { type: "Gestures"; gestures: (
            { direction: "Up"; mode: "OnRelease"; threshold: 60;
              action: { type: "Keypress"; keys: ["KEY_LEFTMETA"]; }; }
        ); }; }
    );
});
"#;

/// The mouse as the app gives it to the converter, and a key name as evdev has it.
fn converted_for(mine: &DeviceView, text: &str) -> hidra_config::FromLogid {
    let local = LocalDevice {
        id: ID,
        name: &mine.name,
        dpi: mine.caps.as_ref().and_then(|c| c.dpi.as_ref()),
        smartshift: mine.settings.smartshift.as_ref(),
        wheel: mine.settings.wheel.as_ref(),
        thumbwheel: mine.settings.thumbwheel.as_ref(),
    };
    let key = |key: KeyRef| match key {
        KeyRef::Name(name) => evdev::KeyCode::from_str(name)
            .ok()
            .map(|_| name.to_string()),
        KeyRef::Code(_) => None,
    };
    from_logid(text, &[local], key).unwrap()
}

fn device_view(rig: &Rig) -> DeviceView {
    serde_json::from_str(&rig.api.get_device(ID).unwrap()).unwrap()
}

/// What the converter makes of a logiops file is what `ImportSettings` takes, whole, and undo
/// puts back what was there.
#[test]
fn a_converted_logiops_file_is_taken_whole_and_undone() {
    let rig = ready("logid_import");
    let config = |rig: &Rig| rig.state.lock().unwrap().config.clone();
    let converted = converted_for(&device_view(&rig), LOGID_CFG);
    assert_eq!(converted.left_out, []);
    // The example's profile with values no mouse takes would be cleaned by the undo.
    let mut state = rig.state.lock().unwrap();
    state.config.devices.get_mut(ID).unwrap().apps.remove(BAD);
    drop(state);
    let before = config(&rig);
    let text = export_text(&converted.config).unwrap();
    rig.api.import_settings(&text, true).unwrap();
    let saved = config(&rig).devices[ID].clone();
    let mut wanted = converted.config.devices[ID].clone();
    let toggle = wanted.default.buttons.remove("0x00C4");
    assert_eq!(toggle, Some(Action::Default));
    assert_eq!(saved.default, wanted.default);
    assert_eq!(saved.gesture_threshold, Some(60));
    assert_eq!(device_view(&rig).errors, Vec::<String>::new());
    rig.wait("the import on the mouse", |r| r.as_configured());
    rig.api.undo_import().unwrap();
    assert_eq!(config(&rig), before);
    rig.wait("the undo on the mouse", |r| r.as_configured());
    assert_eq!(device_view(&rig).errors, Vec::<String>::new());
    rig.unplug();
}

/// A merge of a file that says little changes little: what it does not write stays.
#[test]
fn a_merged_logiops_file_keeps_what_it_does_not_write() {
    let rig = ready("logid_merge");
    let config = |rig: &Rig| rig.state.lock().unwrap().config.clone();
    let mine = r#"{
        "wheel": {"high_res": false, "inverted": true},
        "thumbwheel": {"inverted": true, "interval": 7,
            "left": {"type": "keys", "keys": ["KEY_VOLUMEDOWN"]},
            "right": {"type": "keys", "keys": ["KEY_VOLUMEUP"]}}
    }"#;
    rig.api.set_settings(ID, mine).unwrap();
    let cfg = r#"devices: ({ name: "MX Master 3S";
        hiresscroll: true; thumbwheel: { invert: false; }; });"#;
    let converted = converted_for(&device_view(&rig), cfg);
    assert_eq!(converted.left_out, []);
    // The example's profile with values no mouse takes would be cleaned by the import.
    let mut state = rig.state.lock().unwrap();
    state.config.devices.get_mut(ID).unwrap().apps.remove(BAD);
    drop(state);
    let mut wanted = config(&rig).devices[ID].clone();
    wanted.default.wheel.as_mut().unwrap().high_res = true;
    wanted.default.thumbwheel.as_mut().unwrap().inverted = false;
    let text = export_text(&converted.config).unwrap();
    rig.api.import_settings(&text, false).unwrap();
    assert_eq!(config(&rig).devices[ID], wanted);
    assert_eq!(device_view(&rig).errors, Vec::<String>::new());
    rig.wait("the merge on the mouse", |r| r.as_configured());
    rig.unplug();
}
