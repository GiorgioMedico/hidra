//! A mouse connected by Bluetooth, against the simulator of `sim/common.rs`: a node of its own,
//! which goes when the mouse disconnects, also while the Bolt receiver has the same mouse.

#![allow(clippy::unwrap_used, reason = "a test helper fails like a test")]
#![allow(dead_code, reason = "the simulator is shared with simulated.rs")]

include!("sim/common.rs");

use hidpp::features::{
    ADJUSTABLE_DPI, CHANGE_HOST, FW_VERSION, HIRES_WHEEL, HOSTS_INFO, REPROG_CONTROLS_V4,
    SMART_SHIFT, THUMB_WHEEL, UNIFIED_BATTERY,
};

const BLUETOOTH_PRODUCT: u16 = 0xB034;
/// The index a Bluetooth mouse may put in its notices and answers instead of 0xFF.
const INDEX_ZERO: u8 = 0x00;
/// Longer than the delay before another attempt of a setup (1 s).
const PAST_RETRIES: Duration = Duration::from_millis(1300);
/// The setup and its three retries.
const ATTEMPTS: usize = 4;
/// Features of the MX Master 3S that a simpler Bluetooth device may not have.
const EXTRAS: [u16; 8] = [
    REPROG_CONTROLS_V4,
    ADJUSTABLE_DPI,
    SMART_SHIFT,
    HIRES_WHEEL,
    THUMB_WHEEL,
    CHANGE_HOST,
    HOSTS_INFO,
    UNIFIED_BATTERY,
];
/// A control bound in the example config.
const BACK: u16 = 0x53;

/// How many cases of a test at every request run together.
const CASES_AT_ONCE: usize = 8;
/// The id of a second receiver.
const OTHER_RECEIVER: [u8; 16] = [0xCD; 16];

/// The computer of `rig` seen again, for a hook that has to wait on it.
fn view(rig: &Rig) -> Rig {
    Rig {
        sim: rig.sim.clone(),
        worker: thread::spawn(|| {}),
        keys: rig.keys.clone(),
        state: rig.state.clone(),
        api: rig.api.clone(),
        changes: rig.changes.clone(),
        tmp: None,
    }
}

/// Another node on the computer of `rig`, changed by `tweak`.
fn beside(rig: &Rig, product: u16, tweak: impl FnOnce(&Sim)) -> Rig {
    let (sim, worker) = node(&rig.state, product, tweak);
    Rig {
        sim,
        worker,
        ..view(rig)
    }
}

/// A Bluetooth node of the mouse on the computer of `rig`, changed by `tweak`.
fn plug(rig: &Rig, tweak: impl FnOnce(&mut Mouse)) -> Rig {
    beside(rig, BLUETOOTH_PRODUCT, |sim| {
        let mut mouse = sim.mouse();
        mouse.direct = Some(DIRECT);
        tweak(&mut mouse);
    })
}

/// A second receiver on the computer of `rig`, which has the mouse paired and away.
fn other_receiver(rig: &Rig) -> Rig {
    beside(rig, BOLT_PRODUCT_ID, |sim| {
        let mut mouse = sim.mouse();
        mouse.up = false;
        mouse.receiver.id = OTHER_RECEIVER;
        if let Some(slot) = &mut mouse.receiver.slots[0] {
            slot.connected = false;
        }
    })
}

/// A computer with no receiver: the config, and the mouse connected by Bluetooth.
fn bluetooth(test: &str, known: bool, tweak: impl FnOnce(&mut Mouse)) -> Rig {
    let dir = std::env::temp_dir().join(format!("hidra-bt-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let keys = Keys::default();
    let changes = Arc::new(AtomicUsize::new(0));
    let state = new_state(dir.join("config.toml"), known, &keys, &changes);
    let (sim, worker) = node(&state, BLUETOOTH_PRODUCT, |sim| {
        let mut mouse = sim.mouse();
        mouse.direct = Some(DIRECT);
        tweak(&mut mouse);
    });
    Rig {
        sim,
        worker,
        keys,
        changes,
        api: Arc::new(HidraApi::new(state.clone())),
        state,
        tmp: Some(TempDir(dir)),
    }
}

/// The device index the state reaches the mouse through: 0xFF by Bluetooth, a slot otherwise.
fn through(rig: &Rig) -> Option<u8> {
    let state = rig.state.lock().unwrap();
    let live = state.live.get(ID)?;
    live.handle.as_ref().map(|h| h.1)
}

fn errors(rig: &Rig) -> Vec<String> {
    rig.state.lock().unwrap().view(ID).unwrap().errors
}

fn ready_on(rig: &Rig, what: &str) {
    rig.wait(what, |r| r.online() && r.as_configured());
}

/// Back is bound: pressing it holds a key, letting it go releases it.
fn buttons_work(rig: &Rig, what: &str) {
    rig.sim.mouse().press(BACK, true);
    rig.wait(what, |r| !r.keys.down().is_empty());
    rig.sim.mouse().press(BACK, false);
    rig.wait(what, |r| r.keys.down().is_empty());
}

fn battery_notice(rig: &Rig) {
    let mouse = rig.sim.mouse();
    let index = mouse.direct.unwrap();
    mouse.send(long(&[0x11, index, 0x08, 0x00, 50, 0x04]));
}

#[test]
fn a_press_with_index_zero_does_its_action() {
    let rig = bluetooth("zero", true, |m| m.direct = Some(INDEX_ZERO));
    ready_on(&rig, "first setup");
    buttons_work(&rig, "index zero");
    rig.unplug();
}

/// The mouse goes to sleep: the node goes with a button held, and a new one comes on waking.
#[test]
fn a_node_that_goes_lets_keys_up_and_the_next_one_is_set_up_again() {
    let rig = bluetooth("sleep", true, |_| {});
    ready_on(&rig, "first setup");
    rig.sim.mouse().press(BACK, true);
    rig.wait("press", |r| !r.keys.down().is_empty());
    rig.sim.mouse().wire = None;
    rig.wait("asleep", |r| !r.online() && r.keys.down().is_empty());
    let woken = plug(&rig, |_| {});
    ready_on(&woken, "after waking");
    assert!(errors(&woken).is_empty());
    buttons_work(&woken, "after waking");
    woken.unplug();
}

#[test]
fn a_direct_device_given_up_is_set_up_at_its_next_notice() {
    let rig = bluetooth("given_up", true, |m| {
        m.direct = Some(INDEX_ZERO);
        m.broken = true;
    });
    rig.wait("every attempt", |r| r.sim.mouse().pings == ATTEMPTS);
    thread::sleep(PAST_RETRIES);
    assert_eq!(rig.sim.mouse().pings, ATTEMPTS, "nothing asked for it");
    rig.sim.mouse().broken = false;
    battery_notice(&rig);
    ready_on(&rig, "at the notice");
    assert!(errors(&rig).is_empty());
    buttons_work(&rig, "at the notice");
    rig.unplug();
}

/// Notices while a setup is under way or waits for a retry ask for nothing.
#[test]
fn notices_do_not_add_setups() {
    let rig = bluetooth("burst", true, |m| m.broken = true);
    let begin = Instant::now();
    while rig.sim.mouse().pings < ATTEMPTS {
        assert!(begin.elapsed() < WAIT, "attempts");
        battery_notice(&rig);
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        begin.elapsed() >= Duration::from_secs(3),
        "retries are 1 s apart"
    );
    rig.unplug();
}

/// An answer to another program (its own software id) is not a notice of the mouse.
#[test]
fn answers_to_other_programs_do_not_set_a_device_up() {
    let rig = bluetooth("foreign", true, |m| m.broken = true);
    rig.wait("every attempt", |r| r.sim.mouse().pings == ATTEMPTS);
    thread::sleep(PAST_RETRIES);
    rig.sim.mouse().broken = false;
    // The kernel's sw_id is 1; an error reply names a feature whose index ends in 0.
    for reply in [[0x11, DIRECT, 0x0F, 0x11], [0x11, DIRECT, 0xFF, 0x10]] {
        rig.sim.mouse().send(long(&reply));
    }
    thread::sleep(Duration::from_millis(300));
    assert_eq!(rig.sim.mouse().pings, ATTEMPTS);
    rig.unplug();
}

/// A device that can never be set up is not tried again at each notice.
#[test]
fn a_device_hidra_cannot_identify_is_left_alone() {
    let rig = bluetooth("unsupported", false, |m| m.lacks = vec![FW_VERSION]);
    rig.wait("every attempt", |r| r.sim.mouse().pings == ATTEMPTS);
    thread::sleep(PAST_RETRIES);
    battery_notice(&rig);
    thread::sleep(PAST_RETRIES);
    assert_eq!(rig.sim.mouse().pings, ATTEMPTS);
    rig.unplug();
}

/// A keyboard, or an older mouse: set up once, with nothing to complain about.
#[test]
fn a_device_with_fewer_features_is_set_up_once_without_errors() {
    let rig = bluetooth("simple", false, |m| m.lacks = EXTRAS.to_vec());
    rig.wait("setup", |r| r.online());
    thread::sleep(PAST_RETRIES);
    assert_eq!(rig.sim.mouse().pings, 1);
    assert_eq!(errors(&rig), Vec::<String>::new());
    assert!(rig.state.lock().unwrap().live[ID].channels.is_none());
    rig.unplug();
}

/// The first setup of a node, with a reset of the mouse at each of `at`: it ends configured,
/// after one more setup for each at most (one, when they all reach the worker in time).
fn reset_during_the_first_setup(run: usize, at: BTreeSet<usize>) {
    let what = format!("reset at {at:?}");
    let most = 1 + at.len();
    let rig = bluetooth(&format!("reset{run}"), true, |m| m.resets_at = at);
    rig.wait(&what, |r| r.online() && r.as_configured());
    thread::sleep(Duration::from_millis(300));
    rig.wait(&what, |r| r.online() && r.as_configured());
    assert!(rig.sim.mouse().pings <= most, "{what}");
    rig.unplug();
}

/// The mouse resets itself and says so: the notice waits for the end of the setup, and no loop
/// of setups comes of it.
#[test]
fn a_reset_at_any_request_of_a_setup_is_not_lost() {
    let plain = bluetooth("reset_count", true, |_| {});
    ready_on(&plain, "first setup");
    quiet(&plain);
    let last = plain.requests();
    plain.unplug();
    let mut runs: Vec<BTreeSet<usize>> = (1..=last).map(|n| [n].into()).collect();
    runs.push([last - 10, last - 5, last].into());
    thread::scope(|scope| {
        for (run, at) in runs.into_iter().enumerate() {
            scope.spawn(move || reset_during_the_first_setup(run, at));
        }
    });
}

/// What its saved settings ask and it lacks is told once, and not tried again.
#[test]
fn settings_a_device_cannot_take_are_not_retried() {
    let rig = bluetooth("lacking", true, |m| m.lacks = EXTRAS.to_vec());
    rig.wait("setup", |r| r.online());
    thread::sleep(PAST_RETRIES);
    assert_eq!(rig.sim.mouse().pings, 1);
    assert!(!errors(&rig).is_empty());
    rig.unplug();
}

/// The switch is written, and the node going afterwards is the normal end.
#[test]
fn easy_switch_by_bluetooth() {
    let rig = bluetooth("switch", true, |_| {});
    ready_on(&rig, "first setup");
    assert_eq!(rig.api.switch_channel(ID, 2), Ok(()));
    rig.wait("sent", |r| r.sim.mouse().switched == [1]);
    rig.sim.mouse().wire = None;
    rig.wait("gone", |r| !r.online());
    assert_eq!(errors(&rig), Vec::<String>::new());
    rig.unplug();
}

/// The channel button on the mouse, both ways, with the news of the receiver and of the
/// Bluetooth node in either order.
#[test]
fn the_same_mouse_on_the_receiver_and_by_bluetooth() {
    for node_first in [false, true] {
        let receiver = start("both", usize::MAX, |_, _| {});
        ready_on(&receiver, "on the receiver");

        // To Bluetooth.
        if !node_first {
            receiver.sim.mouse().set_link(false);
            receiver.wait("link down", |r| !r.online());
        }
        let direct = plug(&receiver, |_| {});
        // Recorded, not only written: the receiver's handle may still be the one.
        direct.wait("by Bluetooth", |r| arrived(r, DIRECT));
        if node_first {
            receiver.sim.mouse().set_link(false);
            quiet(&receiver);
        }
        assert!(direct.online(), "node first {node_first}");
        assert_eq!(through(&direct), Some(DIRECT), "node first {node_first}");
        buttons_work(&direct, "by Bluetooth");

        // Back to the receiver.
        let Rig { sim, worker, .. } = direct;
        if !node_first {
            sim.mouse().wire = None;
            receiver.wait("node gone", |r| !r.online());
        }
        receiver.sim.mouse().set_link(true);
        receiver.wait("on the receiver again", |r| arrived(r, 1));
        if node_first {
            sim.mouse().wire = None;
        }
        worker.join().unwrap();
        assert!(receiver.online(), "node first {node_first}");
        assert_eq!(through(&receiver), Some(1), "node first {node_first}");
        buttons_work(&receiver, "on the receiver again");
        receiver.unplug();
    }
}

#[test]
fn a_receiver_that_missed_the_link_down_does_not_get_the_sleeping_mouse_back() {
    let receiver = start("missed", usize::MAX, |_, _| {});
    ready_on(&receiver, "on the receiver");
    receiver.sim.mouse().up = false;
    let direct = plug(&receiver, |_| {});
    direct.wait("by Bluetooth", |r| arrived(r, DIRECT));
    let Rig { sim, worker, .. } = direct;
    sim.mouse().wire = None;
    worker.join().unwrap();
    assert!(!receiver.online());
    // Back later than a doubled notice of the receiver.
    thread::sleep(hidra_daemon::worker::REAPPLY_DEBOUNCE);
    receiver.sim.mouse().set_link(true);
    receiver.wait("on the receiver again", |r| arrived(r, 1));
    receiver.unplug();
}

/// Waits until the node gets nothing for a while.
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

/// The mouse is online through `index`, and the node of `rig` has what the config asks.
fn arrived(rig: &Rig, index: u8) -> bool {
    through(rig) == Some(index) && rig.online() && rig.as_configured()
}

/// Stops every worker still there and waits for each to be done.
fn stop(state: &Mutex<State>, what: &str) {
    let (done, stopped) = mpsc::channel();
    ask_stop(state, &done);
    drop(done);
    loop {
        match stopped.recv_timeout(WAIT) {
            Ok(()) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(e) => panic!("{what}: {e}"),
        }
    }
}

/// What a move must leave: the mouse online where it is now, taking a save there, and a stop
/// that undoes its diversion there.
fn works_after_the_move(rig: &Rig, index: u8, what: &str) {
    quiet(rig);
    rig.wait(what, |r| arrived(r, index));
    let unbind = bind(BACK, r#"{"type":"default"}"#);
    rig.api.set_settings(ID, &unbind).unwrap();
    rig.wait(what, |r| r.as_configured());
    stop(&rig.state, what);
    let mouse = rig.sim.mouse();
    assert!(mouse.diverted.is_empty() && !mouse.thumb, "{what}");
}

/// Whether the setup on the node of `rig` had the request its hook waits for; if not, waits
/// for it to end through `index`.
fn hooked(rig: &Rig, index: u8, what: &str) -> bool {
    rig.wait(what, |r| r.hook_was_called() || arrived(r, index));
    if !rig.hook_was_called() {
        quiet(rig);
    }
    rig.hook_was_called()
}

/// Runs `case` at every request, several at a time: each waits more than it works. A case
/// returns false when the setup has no such request, which ends the run; `at_least` is how many
/// requests it has at the very least.
fn at_every_request(at_least: usize, case: impl Fn(usize) -> bool + Sync) {
    let case = &case;
    for first in (1..MAX_REQUESTS).step_by(CASES_AT_ONCE) {
        let had: Vec<bool> = thread::scope(|scope| {
            let cases: Vec<_> = (first..first + CASES_AT_ONCE)
                .map(|at| scope.spawn(move || case(at)))
                .collect();
            cases.into_iter().map(|c| c.join().unwrap()).collect()
        });
        if let Some(over) = had.iter().position(|had| !had) {
            assert!(first + over > at_least, "the whole setup was tried");
            return;
        }
    }
}

/// The channel button, back to the receiver, at every request of the Bluetooth setup: the
/// receiver sets the mouse up, and only then the node goes.
#[test]
fn back_to_the_receiver_at_every_request_of_a_bluetooth_setup() {
    at_every_request(60, |at| {
        let what = format!("back at {at}");
        let receiver = start(&format!("back{at}"), usize::MAX, |_, _| {});
        ready_on(&receiver, &what);
        receiver.sim.mouse().set_link(false);
        receiver.wait(&what, |r| !r.online());
        let (done, moved) = mpsc::channel();
        let host = view(&receiver);
        let direct = beside(&receiver, BLUETOOTH_PRODUCT, |sim| {
            let node = sim.clone();
            let mut mouse = sim.mouse();
            mouse.direct = Some(DIRECT);
            let back = move || {
                host.sim.mouse().set_link(true);
                host.wait("on the receiver", |r| arrived(r, 1));
                node.mouse().wire = None;
                done.send(()).unwrap();
            };
            mouse.hook = Some((at, Box::new(back)));
        });
        if !hooked(&direct, DIRECT, &what) {
            return false;
        }
        moved.recv_timeout(WAIT).expect(&what);
        direct.worker.join().unwrap();
        works_after_the_move(&receiver, 1, &what);
        receiver.unplug();
        true
    });
}

/// The other way, at every request of the receiver's setup: the node sets the mouse up, and
/// only then the receiver says it left.
#[test]
fn to_bluetooth_at_every_request_of_a_receiver_setup() {
    at_every_request(20, |at| {
        let what = format!("to Bluetooth at {at}");
        let receiver = start(&format!("out{at}"), usize::MAX, |_, _| {});
        ready_on(&receiver, &what);
        receiver.sim.mouse().set_link(false);
        receiver.wait(&what, |r| !r.online());
        let (made, nodes) = mpsc::channel();
        let host = view(&receiver);
        {
            let mut mouse = receiver.sim.mouse();
            let leave = move || {
                let direct = plug(&host, |_| {});
                direct.wait("by Bluetooth", |r| arrived(r, DIRECT));
                host.sim.mouse().set_link(false);
                made.send(direct).unwrap();
            };
            mouse.hook = Some((mouse.requests + at, Box::new(leave)));
            mouse.set_link(true);
        }
        if !hooked(&receiver, 1, &what) {
            return false;
        }
        let direct = nodes.recv_timeout(WAIT).expect(&what);
        quiet(&receiver);
        works_after_the_move(&direct, DIRECT, &what);
        direct.unplug();
        receiver.sim.mouse().wire = None;
        receiver.worker.join().unwrap();
        true
    });
}

/// From a receiver to another one, at every request of the first one's setup.
#[test]
fn to_another_receiver_at_every_request_of_a_setup() {
    at_every_request(20, |at| {
        let what = format!("to the other receiver at {at}");
        let first = start(&format!("two{at}"), usize::MAX, |_, _| {});
        ready_on(&first, &what);
        let second = other_receiver(&first);
        quiet(&second);
        first.sim.mouse().set_link(false);
        first.wait(&what, |r| !r.online());
        let (done, moved) = mpsc::channel();
        let (host, there) = (view(&first), view(&second));
        {
            let mut mouse = first.sim.mouse();
            let leave = move || {
                there.sim.mouse().set_link(true);
                there.wait("on the other receiver", |r| arrived(r, 1));
                quiet(&there);
                host.sim.mouse().set_link(false);
                done.send(()).unwrap();
            };
            mouse.hook = Some((mouse.requests + at, Box::new(leave)));
            mouse.set_link(true);
        }
        if !hooked(&first, 1, &what) {
            return false;
        }
        moved.recv_timeout(WAIT).expect(&what);
        quiet(&first);
        works_after_the_move(&second, 1, &what);
        second.unplug();
        first.sim.mouse().wire = None;
        first.worker.join().unwrap();
        true
    });
}

/// A stop at any request of the Bluetooth setup, with the link-down of the receiver before the
/// node or during its setup: the diversion is undone on the node in use.
#[test]
fn stop_at_every_request_of_a_move_to_bluetooth() {
    for node_first in [false, true] {
        for at in 1..MAX_REQUESTS {
            let what = format!("node first {node_first}, stop at {at}");
            let receiver = start("move_stop", usize::MAX, |_, _| {});
            ready_on(&receiver, &what);
            if !node_first {
                receiver.sim.mouse().set_link(false);
                receiver.wait(&what, |r| !r.online());
            }
            let (done, stopped) = mpsc::channel();
            let (state, old) = (receiver.state.clone(), receiver.sim.clone());
            let direct = plug(&receiver, |mouse| {
                let stop = move || {
                    if node_first {
                        old.mouse().set_link(false);
                    }
                    ask_stop(&state, &done);
                };
                mouse.hook = Some((at, Box::new(stop)));
            });
            direct.wait(&what, |r| {
                r.hook_was_called() || through(r) == Some(DIRECT) && r.as_configured()
            });
            if !direct.hook_was_called() {
                quiet(&direct);
            }
            if !direct.hook_was_called() {
                assert!(at > 60, "the whole setup was tried: {at}");
                break;
            }
            stopped.recv_timeout(WAIT).expect(&what);
            stopped.recv_timeout(WAIT).expect(&what);
            let mouse = direct.sim.mouse();
            assert!(mouse.diverted.is_empty() && !mouse.thumb, "{what}");
            drop(mouse);
            assert_eq!(direct.keys.down(), BTreeSet::new(), "{what}");
        }
    }
}

/// The write of the main wheel's mode, and its flags.
const SET_WHEEL: [u8; 2] = CONFIRMED[2];
const DIVERTED: u8 = 0x01;
const HIGH_RES: u8 = 0x02;
const INVERTED: u8 = 0x04;

/// The flags of every write to the main wheel, in order, and forgotten.
fn wheel_writes(rig: &Rig) -> Vec<u8> {
    let writes = std::mem::take(&mut rig.sim.mouse().writes);
    let wheel = writes.iter().filter(|w| [w[2], w[3]] == SET_WHEEL);
    wheel.map(|w| w[4]).collect()
}

fn wheel(high_res: bool, inverted: bool) -> Option<hidra_config::WheelCfg> {
    Some(hidra_config::WheelCfg { high_res, inverted })
}

/// The wheel in the default profile and in that of `TERM`.
fn set_wheels(
    rig: &Rig,
    default: Option<hidra_config::WheelCfg>,
    app: Option<hidra_config::WheelCfg>,
) {
    let mut state = rig.state.lock().unwrap();
    let device = state.config.devices.get_mut(ID).unwrap();
    device.default.wheel = default;
    device.apps.get_mut(TERM).unwrap().settings.wheel = app;
}

/// `app` comes in front and the node has what it asks for.
fn to_app(rig: &Rig, app: Option<&str>) {
    let app = app.map(str::to_string);
    rig.state.lock().unwrap().set_active_app(app);
    // A switch starts when the focus has settled.
    thread::sleep(Duration::from_millis(250));
    rig.wait("switched", |r| r.as_configured());
    quiet(rig);
}

#[test]
fn high_resolution_stays_on_by_bluetooth_and_as_saved_on_the_receiver() {
    let change = r#"{"wheel":{"high_res":false,"inverted":true}}"#;
    let receiver = start("wheel_receiver", usize::MAX, |_, _| {});
    ready_on(&receiver, "on the receiver");
    let direct = bluetooth("wheel_direct", true, |_| {});
    ready_on(&direct, "by Bluetooth");
    for (rig, written, by_system) in [
        (receiver, INVERTED, false),
        (direct, INVERTED | HIGH_RES, true),
    ] {
        wheel_writes(&rig);
        rig.api.set_settings(ID, change).unwrap();
        rig.wait("applied", |r| !r.sim.mouse().writes.is_empty());
        quiet(&rig);
        assert_eq!(wheel_writes(&rig), [written], "by system {by_system}");
        let view = rig.state.lock().unwrap().view(ID).unwrap();
        assert_eq!(view.settings.wheel, wheel(false, true), "the saved value");
        assert_eq!(view.caps.unwrap().wheel_by_system, by_system);
        rig.unplug();
    }
}

#[test]
fn an_app_that_changes_the_resolution_writes_nothing_by_bluetooth() {
    let rig = bluetooth("wheel_app", true, |_| {});
    ready_on(&rig, "first setup");
    for default in [false, true] {
        set_wheels(&rig, wheel(default, false), wheel(!default, false));
        rig.api.set_settings(ID, "{}").unwrap();
        quiet(&rig);
        wheel_writes(&rig);
        to_app(&rig, Some(TERM));
        to_app(&rig, None);
        assert_eq!(wheel_writes(&rig), [] as [u8; 0], "default {default}");
    }
    rig.unplug();
}

/// The wheel only an app manages goes back to what it was, with the resolution on: also when
/// the mouse had it off, and when the app was in front as the mouse connected.
#[test]
fn a_restore_by_bluetooth_leaves_high_resolution_on() {
    for app_first in [false, true] {
        let rig = bluetooth("wheel_restore", true, |_| {});
        ready_on(&rig, "first setup");
        set_wheels(&rig, None, wheel(false, true));
        let rig = if app_first {
            rig.state.lock().unwrap().set_active_app(Some(TERM.into()));
            rig.sim.mouse().wire = None;
            rig.wait("asleep", |r| !r.online());
            let woken = plug(&rig, |_| {});
            ready_on(&woken, "after waking");
            assert_eq!(wheel_writes(&woken), [HIGH_RES | INVERTED]);
            woken
        } else {
            wheel_writes(&rig);
            to_app(&rig, Some(TERM));
            assert_eq!(wheel_writes(&rig), [HIGH_RES | INVERTED]);
            rig
        };
        to_app(&rig, None);
        assert_eq!(wheel_writes(&rig), [HIGH_RES], "app first {app_first}");
        rig.unplug();
    }
}

/// Another program left the main wheel diverted: clearing that, at the setup and at the stop,
/// leaves high resolution on by Bluetooth.
#[test]
fn a_diverted_wheel_is_cleared_with_high_resolution_on_by_bluetooth() {
    let receiver = start_with(
        "wheel_diverted_rx",
        usize::MAX,
        |_, _| {},
        |m| {
            m.wheel_reads = Some(DIVERTED);
        },
    );
    let direct = bluetooth("wheel_diverted", true, |m| m.wheel_reads = Some(DIVERTED));
    for (rig, cleared) in [(receiver, 0), (direct, HIGH_RES)] {
        ready_on(&rig, "setup");
        quiet(&rig);
        assert_eq!(wheel_writes(&rig).last(), Some(&cleared), "setup");
        stop(&rig.state, "stop");
        assert_eq!(wheel_writes(&rig), [cleared], "stop");
        rig.unplug();
    }
}

/// The resolution the system turned on is not the user's: saved, it would reach the receiver.
#[test]
fn a_mouse_first_seen_by_bluetooth_is_not_saved_with_high_resolution() {
    let rig = bluetooth("wheel_new", false, |m| m.wheel_reads = Some(HIGH_RES));
    rig.wait("setup", |r| r.online());
    let view = rig.state.lock().unwrap().view(ID).unwrap();
    assert_eq!(view.settings.wheel, wheel(false, false));
    rig.unplug();
}
