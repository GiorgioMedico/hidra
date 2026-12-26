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

/// A Bluetooth node of the mouse on the computer of `rig`, changed by `tweak`.
fn plug(rig: &Rig, tweak: impl FnOnce(&mut Mouse)) -> Rig {
    let (sim, worker) = node(&rig.state, BLUETOOTH_PRODUCT, |sim| {
        let mut mouse = sim.mouse();
        mouse.direct = Some(DIRECT);
        tweak(&mut mouse);
    });
    Rig {
        sim,
        worker,
        keys: rig.keys.clone(),
        state: rig.state.clone(),
        api: rig.api.clone(),
        changes: rig.changes.clone(),
        tmp: None,
    }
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
        ready_on(&direct, "by Bluetooth");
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
        ready_on(&receiver, "on the receiver again");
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

/// The receiver's setup is still under way when the Bluetooth node is already set up, and ends
/// after it: the link-down that follows must give the mouse back to the node that has it.
#[test]
fn a_late_setup_on_the_receiver_does_not_take_the_mouse_from_its_node() {
    let receiver = start("late", usize::MAX, |_, _| {});
    ready_on(&receiver, "on the receiver");
    let (made, nodes) = mpsc::channel();
    let (state, sim) = (receiver.state.clone(), receiver.sim.clone());
    let host = Rig {
        sim: receiver.sim.clone(),
        worker: thread::spawn(|| {}),
        keys: receiver.keys.clone(),
        state: state.clone(),
        api: receiver.api.clone(),
        changes: receiver.changes.clone(),
        tmp: None,
    };
    {
        let mut mouse = receiver.sim.mouse();
        let hook = move || {
            let direct = plug(&host, |_| {});
            ready_on(&direct, "by Bluetooth");
            sim.mouse().send(vec![0x10, 1, 0x41, 0x10, 0x40, 0, 0]);
            made.send(direct).unwrap();
        };
        mouse.hook = Some((mouse.requests + 5, Box::new(hook)));
    }
    receiver
        .api
        .set_settings(ID, &bind(BACK, r#"{"type":"default"}"#))
        .unwrap();
    let direct = nodes.recv_timeout(WAIT).unwrap();
    quiet(&receiver);
    quiet(&direct);
    direct.wait("still online by Bluetooth", |r| {
        r.online() && through(r) == Some(DIRECT) && r.as_configured()
    });
    let (done, stopped) = mpsc::channel();
    ask_stop(&state, &done);
    stopped.recv_timeout(WAIT).unwrap();
    stopped.recv_timeout(WAIT).unwrap();
    assert!(direct.sim.mouse().diverted.is_empty() && !direct.sim.mouse().thumb);
    assert_eq!(direct.keys.down(), BTreeSet::new());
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

/// The resolution the system turned on is not the user's: saved, it would reach the receiver.
#[test]
fn a_mouse_first_seen_by_bluetooth_is_not_saved_with_high_resolution() {
    let rig = bluetooth("wheel_new", false, |m| m.wheel_reads = Some(HIGH_RES));
    rig.wait("setup", |r| r.online());
    let view = rig.state.lock().unwrap().view(ID).unwrap();
    assert_eq!(view.settings.wheel, wheel(false, false));
    rig.unplug();
}
