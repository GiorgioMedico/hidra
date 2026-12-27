//! The pairing session, the receiver's list, unpairing and Easy-Switch against the simulated
//! receiver of `sim/common.rs`. The test plays the receiver's firmware: it raises the
//! notifications (frames made up from the plan, not recorded) at the moments it chooses.

#![allow(clippy::unwrap_used, reason = "a test helper fails like a test")]
#![allow(dead_code, reason = "the simulator is shared with simulated.rs")]

include!("sim/common.rs");

use hidra_config::{PairingView, ReceiverView};
use hidra_daemon::dbus::ApiError;
use hidra_daemon::worker::run;

const NEW_UNIT: [u8; 4] = [0xB0, 0, 0, 5];
const NEW_ID: &str = "B0000005";
const OTHER_UNIT: [u8; 4] = [0xB0, 0, 0, 1];
const OTHER_ID: &str = "B0000001";
/// What a stop has to end in: `startup::SHUTDOWN_DEADLINE`.
const STOP_LIMIT: Duration = Duration::from_secs(3);
/// Longer than the delay of a retry (1 s): nothing is tried again in this time.
const PAST_RETRIES: Duration = Duration::from_millis(1300);

fn short(sub: u8, address: u8, params: [u8; 3]) -> Vec<u8> {
    vec![
        0x10, RECEIVER, sub, address, params[0], params[1], params[2],
    ]
}

fn discovery_notice(open: bool, error: u8) -> Vec<u8> {
    short(0x53, u8::from(!open), [error, 0, 0])
}

/// The address part of a found device (0x4F).
fn found_address(counter: u16, kind: u8, address: u8, authentication: u8) -> Vec<u8> {
    let mut f = vec![
        0x11,
        RECEIVER,
        0x4F,
        counter as u8,
        (counter >> 8) as u8,
        0,
        0,
        kind,
    ];
    f.resize(10, 0);
    f.extend([address; 6]);
    f.resize(18, 0);
    f.push(authentication);
    long(&f)
}

/// The name part of a found device (0x4F).
fn found_name(counter: u16, name: &str) -> Vec<u8> {
    let mut f = vec![0x11, RECEIVER, 0x4F, counter as u8, (counter >> 8) as u8, 1];
    f.push(name.len() as u8);
    f.extend(name.bytes());
    long(&f)
}

fn passkey_notice(digits: &str) -> Vec<u8> {
    long(&[&[0x11, RECEIVER, 0x4D, 0][..], digits.as_bytes()].concat())
}

fn key_notice() -> Vec<u8> {
    short(0x4E, 0, [0; 3])
}

/// The pairing status (0x54): closed, with the slot when it is paired.
fn pairing_closed(slot: Option<u8>, error: u8) -> Vec<u8> {
    let mut f = vec![
        0x11,
        RECEIVER,
        0x54,
        if slot.is_some() { 2 } else { 1 },
        error,
    ];
    f.resize(11, 0);
    f.push(slot.unwrap_or(0));
    long(&f)
}

fn link_up(slot: u8) -> Vec<u8> {
    vec![0x10, slot, 0x41, 0x10, 0, 0x34, 0xB0]
}

impl Rig {
    fn raise(&self, frame: Vec<u8>) {
        self.sim.mouse().send(frame);
    }

    /// The device `id` is set up and online.
    fn up(&self, id: &str) -> bool {
        let state = self.state.lock().unwrap();
        state.live.get(id).is_some_and(|l| l.online)
    }

    /// Waits as long as `how_long` for `done`.
    fn wait_up_to(&self, how_long: Duration, what: &str, done: impl Fn(&Rig) -> bool) {
        let begin = Instant::now();
        while !done(self) {
            assert!(begin.elapsed() < how_long, "{what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Asks for the stop and waits for the acknowledgement: how long that took.
    fn stop_time(&self) -> Duration {
        let (done, stopped) = mpsc::channel();
        let begin = Instant::now();
        ask_stop(&self.state, &done);
        stopped
            .recv_timeout(Duration::from_secs(10))
            .expect("the stop was acknowledged");
        begin.elapsed()
    }

    /// A second worker on a second simulated mouse, for the state of this rig: the service
    /// after a worker was lost and the node came back.
    fn second_worker(&self) -> (Sim, JoinHandle<()>) {
        self.second_receiver(|_| {})
    }

    fn second_receiver(&self, tweak: impl FnOnce(&mut Mouse)) -> (Sim, JoinHandle<()>) {
        let (wire, to_host) = mpsc::channel();
        let sim = new_sim(wire);
        tweak(&mut sim.mouse());
        let channel = Arc::new(Channel::new(ToHost(to_host), sim.clone()));
        let st = self.state.clone();
        (
            sim,
            thread::spawn(move || run(channel, BOLT_PRODUCT_ID, st)),
        )
    }

    /// Every control the config diverts is let go.
    fn undone(&self) -> bool {
        self.sim.mouse().diverted.is_empty()
    }

    fn closed(&self) -> bool {
        let rx = &self.sim.mouse().receiver;
        !rx.discovery_open && !rx.pairing_open
    }

    fn receivers(&self) -> Vec<ReceiverView> {
        serde_json::from_str(&self.api.list_receivers()).unwrap()
    }

    fn receiver_id(&self) -> String {
        self.receivers()[0].id.clone()
    }

    fn pairing(&self) -> PairingView {
        serde_json::from_str(&self.api.get_pairing()).unwrap()
    }

    fn wait_pairing(&self, what: &str, done: impl Fn(&PairingView) -> bool) {
        let begin = Instant::now();
        while !done(&self.pairing()) {
            assert!(
                begin.elapsed() < WAIT,
                "{what}: pairing {:?}, receivers {:?}",
                self.pairing(),
                self.receivers()
            );
            thread::sleep(Duration::from_micros(500));
        }
    }

    /// A rig whose mouse is set up and whose receiver is listed.
    fn ready(test: &str) -> Rig {
        Rig::ready_with(test, |_| {})
    }

    fn ready_with(test: &str, tweak: impl FnOnce(&mut Mouse)) -> Rig {
        let rig = start_with(test, usize::MAX, |_, _| {}, tweak);
        rig.wait("first setup", |r| r.online() && r.as_configured());
        rig.wait("receiver listed", |r| !r.receivers().is_empty());
        rig.wait("channels read", |r| {
            r.view(ID).caps.is_some_and(|c| c.channels.is_some())
        });
        rig
    }

    fn found(&self) -> Vec<(u16, String)> {
        match self.pairing() {
            PairingView::Searching { found } => {
                found.into_iter().map(|f| (f.key, f.name)).collect()
            }
            other => panic!("{other:?}"),
        }
    }

    /// The receiver ends a pairing: the device is in `slot`.
    fn seat(&self, slot: usize, unit: [u8; 4], kind: u8, name: &str) {
        self.sim.mouse().receiver.slots[slot - 1] = paired(unit, kind, name, true);
    }

    fn view(&self, id: &str) -> hidra_config::DeviceView {
        serde_json::from_str(&self.api.get_device(id).unwrap()).unwrap()
    }
}

/// Opens a session and has the simulated receiver find two devices; returns the keys.
fn searching(rig: &Rig) -> Vec<u16> {
    rig.api.start_pairing(&rig.receiver_id()).unwrap();
    rig.wait_pairing("searching", |v| matches!(v, PairingView::Searching { .. }));
    rig.wait("discovery open", |r| r.sim.mouse().receiver.discovery_open);
    rig.raise(discovery_notice(true, 0));
    // The name before the address for the second one; the first found twice.
    rig.raise(found_address(0x0001, 2, 0xC1, 0));
    rig.raise(found_name(0x0102, "Slim Keys"));
    rig.raise(found_address(0x0102, 1, 0xC2, 1));
    rig.raise(found_name(0x0001, "Pebble"));
    rig.raise(found_address(0x0001, 2, 0xC1, 0));
    rig.wait("two found", |r| matches!(r.pairing(), PairingView::Searching { found } if found.len() == 2 && found.iter().all(|f| !f.name.is_empty())));
    rig.found().into_iter().map(|(key, _)| key).collect()
}

#[test]
fn the_receiver_is_listed_with_what_it_has_paired() {
    let rig = Rig::ready("list");
    let receivers = rig.receivers();
    assert_eq!(receivers.len(), 1);
    assert_eq!(receivers[0].slots, 6);
    let seen: Vec<_> = receivers[0]
        .devices
        .iter()
        .map(|d| (d.slot, d.id.as_str(), d.online))
        .collect();
    assert_eq!(
        seen,
        [
            (1, ID, true),
            (2, "A0000002", false),
            (3, "A0000003", false),
            (4, "A0000004", false)
        ]
    );
    assert_eq!(receivers[0].devices[1].kind, "keyboard");
    assert_eq!(rig.view(ID).paired, Some(true));
    // The channels were read at the end of the setup.
    let channels = rig.view(ID).caps.unwrap().channels.unwrap();
    assert_eq!(channels.current, 1);
    assert_eq!(channels.channels.len(), 3);
    assert!(channels.channels.iter().all(|c| c.paired));
    assert_eq!(channels.channels[0].name.as_deref(), Some("host"));
    rig.unplug();
}

#[test]
fn the_link_follows_the_list() {
    let rig = Rig::ready("link");
    rig.sim.mouse().set_link(false);
    rig.wait("offline", |r| !r.receivers()[0].devices[0].online);
    rig.sim.mouse().set_link(true);
    rig.wait("online", |r| r.receivers()[0].devices[0].online);
    rig.unplug();
}

/// A mouse paired by clicks, from the first click of the user to the end.
#[test]
fn a_mouse_is_paired_with_clicks() {
    let rig = Rig::ready("pair_mouse");
    let signals = Arc::new(AtomicUsize::new(0));
    let count = signals.clone();
    lock_state(&rig).set_on_signal(Box::new(move |_| {
        count.fetch_add(1, SeqCst);
    }));
    let keys = searching(&rig);
    // The notification flags were set before the discovery, the others kept.
    assert_eq!(rig.sim.mouse().receiver.flags, [0, 9, 0]);
    let names: Vec<_> = rig.found().into_iter().map(|(_, n)| n).collect();
    assert_eq!(names, ["Pebble", "Slim Keys"]);
    assert_eq!(
        rig.api.choose_device(999).unwrap_err(),
        ApiError::Invalid("unknown device".into())
    );
    rig.api.choose_device(keys[0]).unwrap();
    rig.wait_pairing(
        "connecting",
        |v| matches!(v, PairingView::Connecting { name } if name == "Pebble"),
    );
    rig.wait("pair written", |r| r.sim.mouse().receiver.pairing_open);
    {
        let writes = rig.sim.mouse().receiver.writes.clone();
        let pair = writes.last().unwrap();
        // Pair, any slot, the address of the one clicked, no authentication, entropy 10.
        assert_eq!(
            &pair[2..14],
            &[0x82, 0xC1, 1, 0, 0xC1, 0xC1, 0xC1, 0xC1, 0xC1, 0xC1, 0, 10]
        );
    }
    rig.raise(passkey_notice("000005"));
    rig.wait_pairing(
        "passkey",
        |v| matches!(v, PairingView::Passkey { clicks, .. } if clicks.len() == 10),
    );
    for _ in 0..3 {
        rig.raise(key_notice());
    }
    rig.wait_pairing("pressed", |v| {
        matches!(v, PairingView::Passkey { pressed: 3, .. })
    });
    rig.seat(5, NEW_UNIT, 2, "Pebble");
    rig.raise(pairing_closed(Some(5), 0));
    rig.wait_pairing(
        "done",
        |v| matches!(v, PairingView::Done { id, .. } if id == NEW_ID),
    );
    assert_eq!(rig.receivers()[0].devices.len(), 5);
    assert!(signals.load(SeqCst) >= 4, "the changes were signalled");
    // The next session starts clean.
    assert_eq!(rig.api.start_pairing(&rig.receiver_id()), Ok(()));
    rig.wait_pairing(
        "again",
        |v| matches!(v, PairingView::Searching { found } if found.is_empty()),
    );
    rig.unplug();
}

fn lock_state(rig: &Rig) -> MutexGuard<'_, State> {
    rig.state.lock().unwrap()
}

/// A keyboard paired by digits; the receiver closes with no slot and the slot comes with the
/// link-up of the device.
#[test]
fn a_keyboard_is_paired_with_digits() {
    let rig = Rig::ready("pair_keys");
    let keys = searching(&rig);
    rig.api.choose_device(keys[1]).unwrap();
    rig.wait("pair written", |r| r.sim.mouse().receiver.pairing_open);
    {
        let writes = rig.sim.mouse().receiver.writes.clone();
        let pair = writes.last().unwrap();
        // The authentication of the device, entropy 20 for a keyboard.
        assert_eq!(&pair[6..12], &[0xC2; 6][..]);
        assert_eq!((pair[12], pair[13]), (1, 20));
    }
    rig.raise(passkey_notice("481516"));
    rig.wait_pairing(
        "digits",
        |v| matches!(v, PairingView::Passkey { digits: Some(d), .. } if d == "481516"),
    );
    rig.seat(6, [0xB0, 0, 0, 6], 1, "Slim Keys");
    rig.raise(pairing_closed(None, 0));
    rig.raise(link_up(6));
    rig.wait_pairing(
        "done",
        |v| matches!(v, PairingView::Done { id, .. } if id == "B0000006"),
    );
    rig.unplug();
}

#[test]
fn a_session_is_one_at_a_time_and_a_full_receiver_is_refused() {
    let rig = Rig::ready("busy");
    let id = rig.receiver_id();
    assert!(matches!(
        rig.api.start_pairing("nobody"),
        Err(ApiError::UnknownDevice(_))
    ));
    rig.api.start_pairing(&id).unwrap();
    assert_eq!(
        rig.api.start_pairing(&id),
        Err(ApiError::Invalid("busy".into()))
    );
    assert!(
        matches!(rig.api.unpair_start(&id, 2, "A0000002"), Err(ApiError::Invalid(m)) if m == "busy")
    );
    rig.api.cancel_pairing().unwrap();
    rig.wait_pairing("idle", |v| *v == PairingView::Idle);
    rig.wait("closed", |r| !r.sim.mouse().receiver.discovery_open);
    // Two more devices: all six slots.
    rig.seat(5, NEW_UNIT, 2, "Five");
    rig.seat(6, [0xB0, 0, 0, 6], 2, "Six");
    rig.raise(link_up(5));
    rig.wait("list read again", |r| r.receivers()[0].devices.len() == 6);
    assert_eq!(
        rig.api.start_pairing(&id),
        Err(ApiError::Invalid("full".into()))
    );
    rig.unplug();
}

#[test]
fn a_cancel_closes_the_receiver() {
    let rig = Rig::ready("cancel");
    let keys = searching(&rig);
    rig.api.choose_device(keys[0]).unwrap();
    rig.wait("pairing open", |r| r.sim.mouse().receiver.pairing_open);
    rig.api.cancel_pairing().unwrap();
    rig.wait("closed", |r| {
        let rx = &r.sim.mouse().receiver;
        !rx.pairing_open && !rx.discovery_open
    });
    assert_eq!(rig.pairing(), PairingView::Idle);
    rig.unplug();
}

#[test]
fn a_silent_discovery_ends_in_a_failure_that_is_cleaned_up() {
    let rig = Rig::ready("silent_start");
    rig.sim.mouse().receiver.silent = true;
    rig.api.start_pairing(&rig.receiver_id()).unwrap();
    rig.wait_pairing(
        "failed",
        |v| matches!(v, PairingView::Failed { reason } if reason == "failed"),
    );
    rig.sim.mouse().receiver.silent = false;
    rig.unplug();
}

#[test]
fn the_receiver_going_away_ends_the_session() {
    let rig = Rig::ready("gone");
    rig.api.start_pairing(&rig.receiver_id()).unwrap();
    rig.wait("discovery open", |r| r.sim.mouse().receiver.discovery_open);
    rig.raise(discovery_notice(true, 0));
    rig.sim.mouse().wire = None;
    rig.wait_pairing(
        "failed",
        |v| matches!(v, PairingView::Failed { reason } if reason == "gone"),
    );
    assert!(rig.receivers().is_empty());
    rig.worker.join().unwrap();
}

/// Key actions need no receiver, so a receiver that never answers does not slow them.
#[test]
fn input_stays_fast_while_the_receiver_is_silent() {
    let rig = Rig::ready("fast");
    rig.sim.mouse().receiver.silent = true;
    rig.api.start_pairing(&rig.receiver_id()).unwrap();
    rig.wait_pairing("searching", |v| matches!(v, PairingView::Searching { .. }));
    thread::sleep(Duration::from_millis(100)); // the request is under way, with no answer
    let mut worst = Duration::ZERO;
    for _ in 0..20 {
        let begin = Instant::now();
        rig.sim.mouse().press(0x53, true);
        while rig.keys.down().is_empty() {
            assert!(begin.elapsed() < WAIT, "the key never went down");
            thread::sleep(Duration::from_micros(100));
        }
        worst = worst.max(begin.elapsed());
        rig.sim.mouse().press(0x53, false);
        rig.wait("released", |r| r.keys.down().is_empty());
    }
    eprintln!("slowest key press while the receiver is silent: {worst:?}");
    assert!(worst < Duration::from_millis(10), "{worst:?}");
    rig.sim.mouse().receiver.silent = false;
    rig.unplug();
}

fn unpair(rig: &Rig, slot: u8, id: &str) -> Result<(), ApiError> {
    rig.api.unpair(&rig.receiver_id(), slot, id)
}

#[test]
fn unpairing_checks_the_slot_and_writes_once() {
    let rig = Rig::ready("unpair");
    let before = rig.sim.mouse().receiver.writes.len();
    // Another device in the slot, an empty slot, a slot out of range, a bad id.
    assert!(matches!(
        unpair(&rig, 2, "A0000003"),
        Err(ApiError::Invalid(_))
    ));
    assert!(matches!(
        unpair(&rig, 5, "A0000003"),
        Err(ApiError::Invalid(_))
    ));
    assert!(matches!(
        unpair(&rig, 7, "A0000003"),
        Err(ApiError::Invalid(_))
    ));
    assert!(matches!(
        unpair(&rig, 2, "not hex"),
        Err(ApiError::Invalid(_))
    ));
    assert_eq!(
        rig.sim.mouse().receiver.writes.len(),
        before,
        "nothing was written"
    );
    assert_eq!(unpair(&rig, 3, "a0000003"), Ok(()));
    let writes = rig.sim.mouse().receiver.writes.clone();
    assert_eq!(writes.len(), before + 1);
    assert_eq!(&writes[before][2..7], &[0x82, 0xC1, 3, 3, 0]);
    rig.wait("list read again", |r| r.receivers()[0].devices.len() == 3);
    // The settings stay, and the device is known not to be paired.
    assert_eq!(rig.view(ID).paired, Some(true));
    rig.unplug();
}

/// The slot changed since the list was shown: refused, nothing written.
#[test]
fn a_slot_that_changed_is_not_unpaired() {
    let rig = Rig::ready("changed_slot");
    rig.seat(3, [0xC0, 0, 0, 9], 2, "Other");
    let before = rig.sim.mouse().receiver.writes.len();
    assert!(matches!(
        unpair(&rig, 3, "A0000003"),
        Err(ApiError::Invalid(_))
    ));
    assert_eq!(rig.sim.mouse().receiver.writes.len(), before);
    rig.unplug();
}

/// The mouse in use, a button held: keys go up, nothing is retried, the device is offline
/// and not paired; paired again later it is set up from nothing.
#[test]
fn unpairing_the_mouse_in_use() {
    let rig = Rig::ready("unpair_mouse");
    rig.sim.mouse().press(0x53, true);
    rig.wait("held", |r| !r.keys.down().is_empty());
    assert_eq!(unpair(&rig, 1, ID), Ok(()));
    rig.wait("offline", |r| !r.online());
    assert!(rig.keys.down().is_empty(), "keys left down");
    let view = rig.view(ID);
    assert_eq!((view.online, view.paired), (false, Some(false)));
    // Removed in Hidra: that is what the config keeps, for after a restart.
    let saved = std::fs::read_to_string(&rig.state.lock().unwrap().config_path).unwrap();
    assert!(saved.contains("removed = true"), "{saved}");
    let made = rig.requests();
    thread::sleep(PAST_RETRIES);
    assert_eq!(rig.requests(), made, "something was tried again");
    // Another device in that slot is a device from nothing: its features are read.
    let pings = rig.sim.mouse().pings;
    rig.seat(1, [0x12, 0x34, 0x56, 0x78], 2, "MX Master 3S");
    rig.sim.mouse().set_link(true);
    rig.wait("set up again", |r| r.online() && r.as_configured());
    assert!(
        rig.sim.mouse().pings > pings,
        "its features were read again"
    );
    rig.unplug();
}

/// The unpair arrives at any request of the first setup: the setup ends by itself and leaves
/// no device, no key and no retry behind.
#[test]
fn unpairing_at_every_request_of_a_setup() {
    // The requests of the start: notification flags, six pings, the id and the list.
    const START: usize = 18;
    for at in START + 1..MAX_REQUESTS {
        let rig = start("unpair_at", at, move |_, state| {
            let id = state
                .lock()
                .unwrap()
                .receivers
                .views()
                .first()
                .map(|r| r.id.clone());
            if let Some(id) = id {
                // Only asks: the answer would wait for the request this hook is part of.
                drop(HidraApi::new(state.clone()).unpair_start(&id, 1, ID));
            }
        });
        let what = format!("unpair at request {at}");
        // The channels are the last reads of a setup, after the device is recorded.
        rig.wait(&what, |r| {
            r.hook_was_called()
                || (r.online() && r.view(ID).caps.is_some_and(|c| c.channels.is_some()))
        });
        let called = rig.hook_was_called();
        if called {
            rig.wait(&what, |r| {
                !r.online()
                    && r.receivers()
                        .first()
                        .is_some_and(|rx| rx.devices.iter().all(|d| d.id != ID))
            });
            assert!(rig.keys.down().is_empty(), "{what}");
            // The setup that was under way ends by itself, a moment after the unpair.
            thread::sleep(Duration::from_millis(150));
            rig.wait(&what, |r| {
                let state = r.state.lock().unwrap();
                let live = state.live.get(ID);
                live.is_none_or(|l| !l.online && l.handle.is_none())
            });
            let state = rig.state.lock().unwrap();
            let live = state.live.get(ID).map(|l| (l.online, l.handle.is_some()));
            assert!(live.is_none_or(|l| l == (false, false)), "{what}: {live:?}");
            // The device was removed in Hidra, whatever the setup under way did meanwhile.
            assert_eq!(state.paired(ID), Some(false), "{what}");
            assert!(state.config.devices[ID].removed, "{what}");
            drop(state);
        }
        rig.unplug();
        if !called {
            eprintln!("unpair tried at {} requests of the setup", at - START - 1);
            assert!(at > START + 70, "the whole setup was tried: {at}");
            return;
        }
    }
    panic!("the setup never ended");
}

/// A device Hidra has never seen, unpaired in Hidra while it is first being set up: it leaves
/// no card behind, whatever request of the setup the unpair came at.
#[test]
fn a_new_device_unpaired_during_its_first_setup_leaves_no_card() {
    const START: usize = 18;
    let mut cases = 0;
    for at in START + 1..MAX_REQUESTS {
        let hook = move |_: &Sim, state: &Arc<Mutex<State>>| {
            let id = (state.lock().unwrap().receivers.views().first()).map(|r| r.id.clone());
            if let Some(id) = id {
                drop(HidraApi::new(state.clone()).unpair_start(&id, 1, ID));
            }
        };
        let rig = start_as("new_unpair_at", at, hook, |_| {}, false);
        let what = format!("unpair at request {at}");
        rig.wait(&what, |r| {
            r.hook_was_called()
                || (r.online() && r.view(ID).caps.is_some_and(|c| c.channels.is_some()))
        });
        let called = rig.hook_was_called();
        if called {
            rig.wait(&what, |r| {
                !r.online()
                    && r.receivers()
                        .first()
                        .is_some_and(|rx| rx.devices.iter().all(|d| d.id != ID))
            });
            // The setup that was under way ends by itself, a moment after the unpair: it can
            // still record the device, and its end takes it away.
            thread::sleep(Duration::from_millis(150));
            rig.wait(&format!("{what}: a card is left"), |r| {
                let state = r.state.lock().unwrap();
                (state.config.devices.get(ID)).is_none_or(|d| d.removed)
            });
            let state = rig.state.lock().unwrap();
            cases += usize::from(state.config.devices.contains_key(ID));
            drop(state);
        }
        rig.unplug();
        if !called {
            assert!(
                cases > 0,
                "the unpair never came before the device was recorded"
            );
            return;
        }
    }
    panic!("the setup never ended");
}

impl Rig {
    fn first_key(&self) -> Option<u16> {
        match self.pairing() {
            PairingView::Searching { found } => found.first().map(|f| f.key),
            _ => None,
        }
    }
}

/// A stop at any request of a session leaves the receiver closed.
#[test]
fn stopping_at_every_request_of_a_session_leaves_the_receiver_closed() {
    for at in 1..60 {
        let (done, stopped) = mpsc::channel();
        let rig = Rig::ready("stop_session");
        let from = rig.requests();
        let state = rig.state.clone();
        rig.sim.mouse().hook = Some((from + at, Box::new(move || ask_stop(&state, &done))));
        rig.api.start_pairing(&rig.receiver_id()).unwrap();
        let hooked = |r: &Rig| r.hook_was_called();
        rig.wait("searching", |r| {
            hooked(r) || r.sim.mouse().receiver.discovery_open
        });
        if !hooked(&rig) {
            rig.raise(found_address(1, 2, 0xC1, 0));
            rig.wait("found", |r| hooked(r) || r.first_key().is_some());
        }
        if let Some(key) = rig.first_key().filter(|_| !hooked(&rig)) {
            rig.api.choose_device(key).unwrap();
            rig.wait("pairing", |r| {
                hooked(r) || r.sim.mouse().receiver.pairing_open
            });
        }
        if !hooked(&rig) {
            rig.sim.mouse().hook = None;
            rig.unplug();
            eprintln!("stop tried at {} requests of a session", at - 1);
            assert!(at > 4, "the whole session was covered: {at}");
            return;
        }
        stopped
            .recv_timeout(WAIT)
            .expect("the stop was acknowledged");
        let open = {
            let rx = &rig.sim.mouse().receiver;
            (rx.discovery_open, rx.pairing_open)
        };
        assert_eq!(open, (false, false), "stop at request {at}");
        assert!(rig.undone(), "controls left diverted: stop at request {at}");
        rig.unplug();
    }
    panic!("the session never ended");
}

#[test]
fn easy_switch_goes_where_there_is_a_computer() {
    let rig = Rig::ready("switch");
    assert!(
        matches!(rig.api.switch_channel(ID, 1), Err(ApiError::Invalid(m)) if m.contains("current"))
    );
    for out in [0, 4, 200] {
        assert!(
            matches!(rig.api.switch_channel(ID, out), Err(ApiError::Invalid(_))),
            "{out}"
        );
    }
    assert!(matches!(
        rig.api.switch_channel("nobody", 2),
        Err(ApiError::UnknownDevice(_))
    ));
    assert!(rig.sim.mouse().switched.is_empty());
    assert_eq!(rig.api.switch_channel(ID, 2), Ok(()));
    assert_eq!(rig.sim.mouse().switched, [1]);
    rig.unplug();
}

/// zbus runs the calls of a connection on one thread: an `Unpair` that waits for the receiver
/// must not hold the answers of the other calls. Over a socket pair, with no bus.
#[test]
fn a_waiting_unpair_does_not_hold_the_other_calls() {
    use hidra_config::{INTERFACE, OBJECT_PATH};
    use std::os::unix::net::UnixStream;
    use zbus::blocking::connection::Builder;

    let rig = Rig::ready("p2p");
    let id = rig.receiver_id();
    let (near, far) = UnixStream::pair().unwrap();
    let api = HidraApi::new(rig.state.clone());
    let server = thread::spawn(move || {
        let iface = hidra_daemon::dbus::Hidra1(api);
        Builder::async_io_unix_stream(near)
            .server(zbus::Guid::generate())
            .unwrap()
            .p2p()
            .serve_at(OBJECT_PATH, iface)
            .unwrap()
            .build()
            .unwrap()
    });
    let client = Builder::async_io_unix_stream(far).p2p().build().unwrap();
    let _server = server.join().unwrap();
    // The receiver says nothing: the unpair waits for its read to give up.
    rig.sim.mouse().receiver.silent = true;
    let slow = {
        let client = client.clone();
        thread::spawn(move || {
            let begin = Instant::now();
            let reply = client.call_method(
                None::<&str>,
                OBJECT_PATH,
                Some(INTERFACE),
                "Unpair",
                &(id, 3u8, "A0000003"),
            );
            (begin.elapsed(), reply.is_err())
        })
    };
    thread::sleep(Duration::from_millis(300)); // the unpair is under way
    let begin = Instant::now();
    let list = client
        .call_method(
            None::<&str>,
            OBJECT_PATH,
            Some(INTERFACE),
            "ListDevices",
            &(),
        )
        .unwrap();
    let took = begin.elapsed();
    eprintln!("ListDevices while an Unpair waits: {took:?}");
    assert!(list.body().deserialize::<String>().unwrap().contains(ID));
    assert!(took < Duration::from_millis(500), "{took:?}");
    let (waited, refused) = slow.join().unwrap();
    assert!(
        refused && waited > Duration::from_millis(500),
        "the unpair waited: {waited:?}"
    );
    assert!(waited <= Duration::from_secs(6), "{waited:?}");
    rig.sim.mouse().receiver.silent = false;
    rig.unplug();
}

/// A read that got no answer may be answered by a late error without a selector. The next read
/// comes after the cooldown, so the error finds no request to match: the list stays whole.
#[test]
fn a_late_error_after_a_silent_read_empties_no_slot() {
    let rig = Rig::ready("late_error");
    rig.sim.mouse().receiver.silent = true;
    let answer = rig
        .api
        .unpair_start(&rig.receiver_id(), 3, "A0000003")
        .unwrap();
    thread::sleep(Duration::from_millis(2300)); // the read of the slot gave up
    {
        let mut mouse = rig.sim.mouse();
        mouse.receiver.silent = false;
        mouse.send(short(0x8F, 0x83, [0xB5, 0x08, 0]));
    }
    let said = answer.recv_timeout(WAIT).expect("the unpair was answered");
    assert!(said.is_err(), "it was not done, and it says so");
    let writes = rig.sim.mouse().receiver.writes.len();
    assert_eq!(writes, 0, "nothing was written");
    // Another read, now: still the whole list, the mouse in slot 1 included.
    rig.seat(5, NEW_UNIT, 2, "Five");
    rig.raise(link_up(5));
    rig.wait("list read again", |r| r.receivers()[0].devices.len() == 5);
    let slots: Vec<u8> = rig.receivers()[0].devices.iter().map(|d| d.slot).collect();
    assert_eq!(slots, [1, 2, 3, 4, 5]);
    assert!(rig.online());
    rig.unplug();
}

/// A stop while the pair write waits for its answer: the cancel still reaches the receiver.
#[test]
fn a_stop_cancels_a_pairing_whose_write_got_no_answer() {
    let rig = Rig::ready("stop_mute_pair");
    let keys = searching(&rig);
    rig.sim.mouse().receiver.mute_pair = true;
    rig.api.choose_device(keys[0]).unwrap();
    rig.wait("pair written", |r| r.sim.mouse().receiver.pairing_open);
    let took = rig.stop_time();
    eprintln!(
        "stop with the pair write unanswered: {took:?}, undone {}",
        rig.undone()
    );
    assert!(took < STOP_LIMIT, "{took:?}");
    assert!(rig.undone(), "controls left diverted");
    assert!(rig.closed(), "the receiver was left open");
    rig.unplug();
}

/// The user cancels and the service stops at once, the receiver thread being busy: the cancel
/// that was only queued is still written.
#[test]
fn a_cancel_and_a_stop_at_once_still_close_the_receiver() {
    let rig = Rig::ready("cancel_stop");
    rig.sim.mouse().receiver.silent = true;
    rig.api.start_pairing(&rig.receiver_id()).unwrap();
    thread::sleep(Duration::from_millis(100)); // the first write is under way, unanswered
    rig.api.cancel_pairing().unwrap();
    rig.sim.mouse().receiver.silent = false;
    let took = rig.stop_time();
    eprintln!(
        "cancel and stop at once, receiver thread busy: {took:?}, undone {}",
        rig.undone()
    );
    assert!(took < STOP_LIMIT, "{took:?}");
    assert!(rig.undone(), "controls left diverted");
    let last = rig.sim.mouse().receiver.discovery_writes.last().copied();
    assert_eq!(
        last.map(|w| w[1]),
        Some(2),
        "the cancel was written: {last:?}"
    );
    rig.unplug();
}

/// Another program swapped the device in a slot, without a word: the list read shows it and the
/// worker sets the new one up and lets the old one go.
#[test]
fn a_new_device_in_a_slot_used_before_is_set_up() {
    let rig = Rig::ready("new_in_used");
    rig.seat(1, OTHER_UNIT, 2, "Other Mouse");
    rig.sim.mouse().unit = Some(OTHER_UNIT);
    rig.seat(5, NEW_UNIT, 2, "Five");
    rig.raise(link_up(5)); // the list is read
    rig.wait("the new device is up", |r| r.up(OTHER_ID));
    rig.wait("the old one is not", |r| !r.online());
    rig.unplug();
}

/// A mouse paired a moment ago may not be in the list the receiver gave: its setup stays.
#[test]
fn a_list_read_does_not_cut_off_a_setup_that_is_under_way() {
    let rig = Rig::ready("list_in_setup");
    rig.sim.mouse().latency = Duration::from_millis(2);
    rig.seat(1, OTHER_UNIT, 2, "Other Mouse");
    rig.sim.mouse().unit = Some(OTHER_UNIT);
    rig.seat(5, NEW_UNIT, 2, "Five");
    thread::sleep(Duration::from_millis(600)); // past the debounce of a repeated link-up
    rig.raise(link_up(1)); // its setup starts
    rig.raise(link_up(5)); // and a list is read meanwhile
    rig.wait("the new device is up", |r| r.up(OTHER_ID));
    rig.unplug();
}

fn first_read_tweak(m: &mut Mouse) {
    m.receiver.mute_id = 1;
}

/// The first read of the receiver got no answer and nothing is paired: no event will come, so
/// the read is repeated.
#[test]
fn a_failed_first_read_is_tried_again_with_nothing_paired() {
    let rig = start_with(
        "first_read_empty",
        usize::MAX,
        |_, _| {},
        |m| {
            first_read_tweak(m);
            m.receiver.slots = Default::default();
        },
    );
    rig.wait_up_to(
        Duration::from_secs(9),
        "the receiver was never listed",
        |r| !r.receivers().is_empty(),
    );
    assert!(rig.receivers()[0].devices.is_empty());
    rig.unplug();
}

#[test]
fn a_failed_first_list_read_is_tried_again() {
    let rig = start_with(
        "first_list",
        usize::MAX,
        |_, _| {},
        |m| {
            m.receiver.mute_info = 1;
            m.receiver.slots = Default::default();
        },
    );
    rig.wait_up_to(
        Duration::from_secs(9),
        "the receiver was never listed",
        |r| !r.receivers().is_empty(),
    );
    rig.unplug();
}

#[test]
fn a_failed_first_read_does_not_hide_the_first_device() {
    let rig = start_with("first_read_mouse", usize::MAX, |_, _| {}, first_read_tweak);
    rig.wait_up_to(
        Duration::from_secs(9),
        "the receiver was never listed",
        |r| {
            r.receivers()
                .first()
                .is_some_and(|rx| rx.devices.len() == 4)
        },
    );
    rig.unplug();
}

/// A timeout at the start counts for the cooldown: the next read waits for it.
#[test]
fn the_cooldown_starts_with_the_first_read() {
    let rig = start_with("cooldown_start", usize::MAX, |_, _| {}, first_read_tweak);
    rig.wait_up_to(
        Duration::from_secs(9),
        "the receiver was never listed",
        |r| !r.receivers().is_empty(),
    );
    let times = rig.sim.mouse().receiver.req_times.clone();
    // The id read that was never answered, then the next request to the receiver.
    let id_read = times[times.iter().position(|_| true).unwrap()..]
        .windows(2)
        .map(|w| w[1] - w[0])
        .max()
        .unwrap();
    eprintln!("longest gap between receiver requests at the start: {id_read:?}");
    assert!(id_read >= Duration::from_millis(3900), "{id_read:?}");
    rig.unplug();
}

/// The answer to an unpair is given when the list already shows it.
#[test]
fn an_unpair_is_over_when_the_list_says_so() {
    let rig = Rig::ready("unpair_state");
    for round in 0..20 {
        rig.seat(5, NEW_UNIT, 2, "Five");
        rig.raise(link_up(5));
        rig.wait("listed", |r| {
            r.receivers()[0].devices.iter().any(|d| d.slot == 5)
        });
        assert_eq!(unpair(&rig, 5, NEW_ID), Ok(()), "round {round}");
        let still = rig.receivers()[0].devices.iter().any(|d| d.slot == 5);
        assert!(!still, "round {round}: still listed");
    }
    rig.unplug();
}

/// A refused unpair shows the list was old: it is read again.
#[test]
fn a_refused_unpair_reads_the_list_again() {
    let rig = Rig::ready("refused_reads");
    // The receiver lost slot 3 without a word.
    rig.sim.mouse().receiver.slots[2] = None;
    assert!(matches!(
        unpair(&rig, 3, "A0000003"),
        Err(ApiError::Invalid(_))
    ));
    rig.wait("the list was read again", |r| {
        r.receivers()[0].devices.len() == 3
    });
    rig.unplug();
}

/// A worker that panics in the middle of a session lets it go: the next one can start and the
/// receiver is closed.
#[test]
fn a_worker_that_panics_during_a_session_releases_it() {
    let rig = Rig::ready("panic_session");
    rig.api.start_pairing(&rig.receiver_id()).unwrap();
    rig.wait("discovery open", |r| r.sim.mouse().receiver.discovery_open);
    rig.keys.panic.store(true, SeqCst);
    rig.sim.mouse().press(0x53, true);
    rig.wait("the worker ended", |r| r.worker.is_finished());
    assert_eq!(
        rig.pairing(),
        PairingView::Failed {
            reason: "gone".into()
        }
    );
    rig.wait("the receiver is closed", |r| r.closed());
    // The node comes back: its worker starts a session as any other.
    let (sim, worker) = rig.second_worker();
    rig.wait("listed again", |r| !r.receivers().is_empty());
    rig.api.start_pairing(&rig.receiver_id()).unwrap();
    rig.wait_pairing("searching", |v| matches!(v, PairingView::Searching { .. }));
    rig.api.cancel_pairing().unwrap();
    rig.wait("the receiver is closed", |_| {
        let rx = &sim.mouse().receiver;
        !rx.discovery_open && !rx.pairing_open
    });
    sim.mouse().wire = None;
    worker.join().unwrap();
}

/// Without the Easy-Switch features answering, the device is online at once.
#[test]
fn a_device_is_online_before_its_channels_are_read() {
    let begin = Instant::now();
    let rig = start_with(
        "channels_late",
        usize::MAX,
        |_, _| {},
        |m| m.silent_hosts = true,
    );
    rig.wait("online", |r| r.online());
    let took = begin.elapsed();
    eprintln!("online with the channels unanswered after {took:?}");
    assert!(took < Duration::from_millis(1500), "{took:?}");
    assert!(rig.view(ID).caps.unwrap().channels.is_none());
    rig.unplug();
}

/// A read that fails keeps the channels that were known.
#[test]
fn channels_that_cannot_be_read_stay_as_they_were() {
    let rig = Rig::ready("channels_kept");
    assert!(rig.view(ID).caps.unwrap().channels.is_some());
    rig.sim.mouse().silent_hosts = true;
    rig.sim.mouse().set_link(false);
    rig.wait("down", |r| !r.online());
    rig.sim.mouse().set_link(true);
    rig.wait("up again", |r| r.online() && r.as_configured());
    // The setup is over when the channels have been tried.
    rig.wait_up_to(Duration::from_secs(6), "no channels", |r| {
        r.view(ID).caps.unwrap().channels.is_some()
    });
    thread::sleep(Duration::from_millis(2300));
    assert!(rig.view(ID).caps.unwrap().channels.is_some());
    rig.unplug();
}

/// The user cancels, then the service stops, the receiver not answering and the mouse
/// answering: the mouse is let go within the stop's limit, whatever the receiver does.
fn cancel_then_stop(test: &str, pause: Duration) {
    let rig = Rig::ready(test);
    assert!(!rig.undone(), "nothing was diverted");
    rig.sim.mouse().receiver.silent = true;
    rig.api.start_pairing(&rig.receiver_id()).unwrap();
    thread::sleep(Duration::from_millis(100)); // the first write is under way, unanswered
    rig.api.cancel_pairing().unwrap();
    thread::sleep(pause);
    let took = rig.stop_time();
    eprintln!(
        "cancel, {pause:?}, stop with a silent receiver: {took:?}, undone {}",
        rig.undone()
    );
    // A request under way gives up after 2 s at most, and the undo follows at once.
    assert!(took < STOP_LIMIT - Duration::from_millis(500), "{took:?}");
    assert!(rig.undone(), "controls left diverted");
    rig.unplug();
}

#[test]
fn a_cancel_and_a_stop_20_ms_apart_let_the_mouse_go() {
    cancel_then_stop("cancel_stop_20", Duration::from_millis(20));
}

#[test]
fn a_cancel_and_a_stop_1_s_apart_let_the_mouse_go() {
    cancel_then_stop("cancel_stop_1000", Duration::from_secs(1));
}

/// A device that went away and came back is let go by an unpair, keys and all.
#[test]
fn an_unpair_lets_go_of_a_device_that_woke_up() {
    let rig = Rig::ready("unpair_woke");
    rig.sim.mouse().set_link(false);
    rig.wait("asleep", |r| !r.online());
    rig.sim.mouse().set_link(true);
    rig.wait("awake", |r| r.online() && r.as_configured());
    rig.sim.mouse().press(0x53, true);
    rig.wait("held", |r| !r.keys.down().is_empty());
    assert_eq!(unpair(&rig, 1, ID), Ok(()));
    rig.wait("offline", |r| !r.online());
    assert!(rig.keys.down().is_empty(), "keys left down");
    rig.unplug();
}

/// A read forgets the link-ups before it began: a swap that came after a wake-up is seen.
#[test]
fn a_read_that_starts_forgets_the_link_ups_before_it() {
    let rig = Rig::ready("fresh_cleared");
    rig.sim.mouse().set_link(false);
    rig.wait("asleep", |r| !r.online());
    rig.sim.mouse().set_link(true);
    rig.wait("awake", |r| r.online() && r.as_configured());
    rig.seat(1, OTHER_UNIT, 2, "Other Mouse");
    rig.sim.mouse().unit = Some(OTHER_UNIT);
    rig.seat(5, NEW_UNIT, 2, "Five");
    rig.raise(link_up(5)); // the list is read
    rig.wait("the new device is up", |r| r.up(OTHER_ID));
    rig.unplug();
}

/// The receiver lists another unit id than the mouse gives: it is set up once more and then
/// left alone, working, with no word on whether it is paired.
#[test]
fn a_receiver_and_a_mouse_that_disagree_on_the_unit_settle() {
    let rig = start_with(
        "unit_clash",
        usize::MAX,
        |_, _| {},
        |m| m.unit = Some(OTHER_UNIT),
    );
    rig.wait_up_to(WAIT, "the mouse is up", |r| r.up(OTHER_ID));
    thread::sleep(Duration::from_millis(2500)); // the reads and the one more setup
    let made = rig.requests();
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(rig.requests(), made, "still busy after {made} requests");
    assert!(made < 400, "{made} requests");
    assert!(rig.up(OTHER_ID));
    let view = rig.state.lock().unwrap().view(OTHER_ID).unwrap();
    assert_eq!(view.paired, None);
    rig.unplug();
}

/// A cancel that comes while an `Unpair` waits out the cooldown of its silent read does not
/// take the list read from it: the answer comes from the list.
#[test]
fn a_cancel_during_an_unpairs_cooldown_still_reads_the_list() {
    let rig = Rig::ready("unpair_cancel");
    rig.sim.mouse().receiver.mute_info = 1; // the slot read of the unpair gets no answer
    let (api, id) = (rig.api.clone(), rig.receiver_id());
    let call = thread::spawn(move || api.unpair(&id, 3, "A0000003"));
    thread::sleep(Duration::from_millis(300));
    rig.api.start_pairing(&rig.receiver_id()).unwrap();
    rig.api.cancel_pairing().unwrap();
    match call.join().unwrap() {
        Err(ApiError::Io(m)) => assert!(!m.contains("too late"), "{m}"),
        other => panic!("{other:?}"),
    }
    rig.unplug();
}

/// The receiver lists a new device a moment after its link-up: from `rig.seat` after `after`.
fn seat_later(rig: &Rig, after: Duration) -> JoinHandle<()> {
    let sim = rig.sim.clone();
    thread::spawn(move || {
        thread::sleep(after);
        sim.mouse().receiver.slots[0] = paired(NEW_UNIT, 2, "Pebble", true);
    })
}

/// A mouse pairs in a slot that was freed, and its link-up comes 100 ms before the list has it.
fn free_slot_one(rig: &Rig) {
    assert_eq!(unpair(rig, 1, ID), Ok(()));
    rig.wait("gone", |r| !r.online());
    let mut mouse = rig.sim.mouse();
    mouse.unit = Some(NEW_UNIT);
    mouse.answers_unlisted = true;
}

#[test]
fn a_device_listed_after_its_link_up_is_set_up() {
    let rig = Rig::ready("late_list");
    free_slot_one(&rig);
    // A setup that lasts past the 100 ms.
    rig.sim.mouse().latency = Duration::from_millis(3);
    let seated = seat_later(&rig, Duration::from_millis(100));
    rig.raise(link_up(1));
    rig.wait("the device is up", |r| r.up(NEW_ID));
    seated.join().unwrap();
    rig.wait("and listed", |r| {
        r.state.lock().unwrap().view(NEW_ID).unwrap().paired == Some(true)
    });
    rig.unplug();
}

#[test]
fn a_device_paired_in_a_session_is_set_up_when_its_list_comes_late() {
    let rig = Rig::ready("late_list_session");
    free_slot_one(&rig);
    let keys = searching(&rig);
    rig.api.choose_device(keys[0]).unwrap();
    rig.wait("pair written", |r| r.sim.mouse().receiver.pairing_open);
    rig.raise(passkey_notice("000005"));
    rig.wait_pairing("passkey", |v| matches!(v, PairingView::Passkey { .. }));
    let seated = seat_later(&rig, Duration::from_millis(100));
    rig.raise(link_up(1));
    seated.join().unwrap();
    rig.raise(pairing_closed(Some(1), 0));
    rig.wait_pairing(
        "done",
        |v| matches!(v, PairingView::Done { id, .. } if id == NEW_ID),
    );
    rig.wait("the device is up", |r| r.up(NEW_ID));
    rig.unplug();
}

/// The unpair is what lets the device go, even when its link-up comes while the list is read
/// and when that read gets no answer.
fn unpair_with_a_link_up_at_the_first_list_read(test: &str, silent_read: bool) {
    let rig = Rig::ready(test);
    let sim = rig.sim.clone();
    let at = rig.requests() + 3; // 1 the slot, 2 the write, 3 the first read of the list
    rig.sim.mouse().hook = Some((
        at,
        Box::new(move || {
            let mut mouse = sim.mouse();
            mouse.receiver.mute_info = u32::from(silent_read);
            mouse.send(link_up(1));
        }),
    ));
    assert_eq!(unpair(&rig, 1, ID), Ok(()));
    rig.wait("the device is gone", |r| !r.online());
    thread::sleep(Duration::from_millis(300));
    assert!(!rig.online(), "it came back");
    assert!(rig.keys.down().is_empty());
    rig.unplug();
}

#[test]
fn a_link_up_during_the_unpairs_list_read_does_not_keep_the_device() {
    unpair_with_a_link_up_at_the_first_list_read("unpair_link_up", false);
}

#[test]
fn a_link_up_and_a_silent_list_read_do_not_keep_an_unpaired_device() {
    unpair_with_a_link_up_at_the_first_list_read("unpair_link_up_silent", true);
}

/// A device the list has as connected and the worker knows nothing of is set up, once for each
/// list; one that never answers is tried a few times and then left alone.
#[test]
fn a_connected_device_nobody_set_up_is_tried_and_then_left_alone() {
    let rig = Rig::ready("unclaimed");
    rig.seat(2, [0xA0, 0, 0, 2], 1, "Keys"); // connected, and never answers
    let asked_before = rig.sim.mouse().away_asked;
    rig.raise(link_up(5)); // an unlisted slot: the list is read
    rig.wait_up_to(WAIT, "its setup was tried", |r| {
        r.sim.mouse().away_asked > asked_before
    });
    thread::sleep(Duration::from_millis(4500)); // the retries
    let made = rig.requests();
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(rig.requests(), made, "still busy after {made} requests");
    let asked = rig.sim.mouse().away_asked - asked_before;
    assert!((1..40).contains(&asked), "{asked} requests to the device");
    assert!(rig.online(), "the mouse was left alone");
    rig.unplug();
}

const MOUSE_UNIT: [u8; 4] = [0x12, 0x34, 0x56, 0x78];

/// The mouse is paired on two of its channels: slots 1 (connected) and 2 hold the same unit id.
fn two_slots(m: &mut Mouse) {
    m.receiver.slots[1] = paired(MOUSE_UNIT, 2, "MX Master 3S", false);
}

impl Rig {
    /// The rows of `ListReceivers` that hold `id`: (slot, online).
    fn rows(&self, id: &str) -> Vec<(u8, bool)> {
        let devices = self.receivers().remove(0).devices;
        devices
            .iter()
            .filter(|d| d.id == id)
            .map(|d| (d.slot, d.online))
            .collect()
    }

    /// The mouse, set up and configured through its current slot.
    fn settled_through(&self, slot: u8) {
        self.wait("set up", |r| r.online() && r.as_configured());
        assert_eq!(self.sim.mouse().slot, slot);
    }
}

/// The mouse changes channel to slot 2 of the same receiver: it ends online, configured, with
/// its buttons working from slot 2. `late` is how long the link-down notice of slot 1 comes
/// after the link-up of slot 2, if after.
fn changes_channel(test: &str, down_first: bool, late: Option<Duration>) {
    let rig = Rig::ready_with(test, two_slots);
    assert_eq!(rig.rows(ID), [(1, true), (2, false)]);
    match late {
        None => rig.sim.mouse().move_to(2, down_first),
        Some(after) => {
            rig.sim.mouse().arrive_at(2);
            rig.settled_through(2);
            thread::sleep(after);
            rig.sim.mouse().link_down_at(1);
        }
    }
    rig.settled_through(2);
    thread::sleep(Duration::from_millis(400)); // a late link-down of slot 1 comes in this time
    assert!(rig.online(), "taken offline by the slot it left");
    assert!(rig.as_configured());
    rig.sim.mouse().press(0x53, true);
    rig.wait("pressed", |r| !r.keys.down().is_empty());
    rig.sim.mouse().press(0x53, false);
    rig.wait("released", |r| r.keys.down().is_empty());
    assert_eq!(rig.rows(ID), [(1, false), (2, true)]);
    rig.unplug();
}

#[test]
fn a_mouse_that_changes_channel_is_online_when_its_old_link_goes_down_first() {
    changes_channel("channel_down_first", true, None);
}

#[test]
fn a_mouse_that_changes_channel_is_online_when_its_new_link_comes_up_first() {
    changes_channel("channel_up_first", false, None);
}

/// The notice of the old slot comes when the setup through the new one is over.
#[test]
fn the_link_down_of_the_old_slot_after_the_new_one_is_set_up_changes_nothing() {
    changes_channel("channel_late_down", false, Some(Duration::from_millis(300)));
}

/// The slot the mouse is not in can be unpaired: the mouse stays online, its keys as they are.
#[test]
fn unpairing_the_slot_not_in_use_leaves_the_device_alone() {
    let rig = Rig::ready_with("unpair_unused", two_slots);
    // It was through slot 2 once: its worker knows that slot.
    rig.sim.mouse().move_to(2, true);
    rig.settled_through(2);
    rig.sim.mouse().move_to(1, true);
    rig.settled_through(1);
    rig.sim.mouse().press(0x53, true);
    rig.wait("held", |r| !r.keys.down().is_empty());
    assert_eq!(unpair(&rig, 2, ID), Ok(()));
    rig.wait("list read", |r| r.rows(ID) == [(1, true)]);
    thread::sleep(Duration::from_millis(300));
    assert!(rig.online(), "taken offline by the slot that was removed");
    assert_eq!(rig.view(ID).paired, Some(true));
    assert!(!rig.keys.down().is_empty(), "its keys were released");
    rig.unplug();
}

/// The slot in use can be unpaired too: the mouse goes offline, and is still paired by the
/// other slot.
#[test]
fn unpairing_the_slot_in_use_takes_the_device_offline() {
    let rig = Rig::ready_with("unpair_used", two_slots);
    rig.sim.mouse().press(0x53, true);
    rig.wait("held", |r| !r.keys.down().is_empty());
    assert_eq!(unpair(&rig, 1, ID), Ok(()));
    rig.wait("offline", |r| !r.online());
    assert!(rig.keys.down().is_empty(), "keys left down");
    assert_eq!(rig.view(ID).paired, Some(true));
    assert!(!rig.state.lock().unwrap().config.devices[ID].removed);
    assert_eq!(rig.rows(ID), [(2, false)]);
    rig.unplug();
}

/// `Unpair(receiver, slot, id)` removes that slot and no other.
#[test]
fn unpairing_one_of_two_slots_with_the_same_id_removes_only_that_one() {
    let rig = Rig::ready_with("unpair_one_of_two", two_slots);
    let before = rig.sim.mouse().receiver.writes.len();
    assert_eq!(unpair(&rig, 2, ID), Ok(()));
    let writes = rig.sim.mouse().receiver.writes.clone();
    assert_eq!(writes.len(), before + 1, "one write");
    assert_eq!(&writes[before][2..7], &[0x82, 0xC1, 3, 2, 0]);
    {
        let rx = &rig.sim.mouse().receiver;
        assert!(rx.slots[0].is_some() && rx.slots[1].is_none());
    }
    rig.wait("list read", |r| r.rows(ID) == [(1, true)]);
    rig.unplug();
}

/// A device paired again in another slot: done on that slot, with its unit id.
#[test]
fn pairing_a_device_that_is_already_in_a_slot_is_done_on_the_new_slot() {
    let rig = Rig::ready("pair_again");
    let keys = searching(&rig);
    rig.api.choose_device(keys[0]).unwrap();
    rig.wait("pair written", |r| r.sim.mouse().receiver.pairing_open);
    rig.seat(2, MOUSE_UNIT, 2, "MX Master 3S");
    rig.sim.mouse().receiver.slots[1]
        .as_mut()
        .unwrap()
        .connected = false;
    rig.raise(pairing_closed(Some(2), 0));
    rig.wait_pairing(
        "done",
        |v| matches!(v, PairingView::Done { id, .. } if id == ID),
    );
    assert_eq!(rig.rows(ID), [(1, true), (2, false)]);
    rig.unplug();
}

/// A mouse on two channels, and nothing happening: no setup beyond the one, nothing repeated.
#[test]
fn an_id_in_two_slots_causes_no_extra_setup_and_no_loop() {
    let rig = Rig::ready_with("two_slots_quiet", two_slots);
    let pings = rig.sim.mouse().pings;
    rig.sim.mouse().move_to(2, true);
    rig.settled_through(2);
    thread::sleep(Duration::from_millis(1500));
    let made = rig.requests();
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(rig.requests(), made, "still busy");
    let setups = rig.sim.mouse().pings - pings;
    assert!(setups <= 2, "{setups} pings: more than one setup");
    assert_eq!(rig.view(ID).paired, Some(true));
    rig.unplug();
}

/// `SwitchChannel` to a channel on this same receiver: the mouse comes back through the other
/// slot and is set up.
#[test]
fn a_switch_to_a_channel_on_the_same_receiver_brings_the_mouse_back_on_the_other_slot() {
    let rig = Rig::ready_with("switch_same_receiver", two_slots);
    rig.sim.mouse().returns_at = Some(2);
    assert_eq!(rig.api.switch_channel(ID, 2), Ok(()));
    rig.settled_through(2);
    thread::sleep(Duration::from_millis(300));
    assert!(rig.online());
    rig.sim.mouse().press(0x53, true);
    rig.wait("pressed", |r| !r.keys.down().is_empty());
    rig.sim.mouse().press(0x53, false);
    rig.wait("released", |r| r.keys.down().is_empty());
    assert_eq!(rig.rows(ID), [(1, false), (2, true)]);
    rig.unplug();
}

/// A device the list does not have that goes offline is a reason to read the list, once.
#[test]
fn a_device_the_list_lacks_that_goes_offline_makes_the_list_be_read() {
    let rig = Rig::ready_with("offline_unlisted", |m| {
        m.receiver.slots[0] = None;
        m.answers_unlisted = true;
    });
    rig.wait("set up", |r| r.online() && r.as_configured());
    rig.wait("receiver listed", |r| !r.receivers().is_empty());
    assert_eq!(rig.rows(ID), []);
    rig.seat(1, MOUSE_UNIT, 2, "MX Master 3S"); // paired meanwhile, nobody told
    {
        // One lock: a read between the two steps would see the device still connected.
        let mut mouse = rig.sim.mouse();
        mouse.receiver.slots[0].as_mut().unwrap().connected = false;
        mouse.set_link(false);
    }
    rig.wait("the list was read", |r| r.rows(ID) == [(1, false)]);
    rig.unplug();
}

/// The receiver's news that a device was unpaired (by another program) lets it go like a
/// link-down does.
#[test]
fn the_news_that_a_device_was_unpaired_takes_it_offline() {
    let rig = Rig::ready("unpaired_notice");
    rig.sim.mouse().press(0x53, true);
    rig.wait("held", |r| !r.keys.down().is_empty());
    rig.raise(vec![0x10, 1, 0x40, 0x02, 0, 0, 0]);
    rig.wait("offline", |r| !r.online());
    assert!(rig.keys.down().is_empty(), "keys left down");
    rig.unplug();
}

/// A device that leaves the list without Hidra (another program unpaired it) is not said to
/// be removed: the home page keeps it.
#[test]
fn a_device_unpaired_by_another_program_is_not_removed() {
    let rig = Rig::ready("unpaired_elsewhere");
    rig.sim.mouse().receiver.slots[0] = None;
    rig.raise(vec![0x10, 1, 0x40, 0x02, 0, 0, 0]);
    rig.wait("offline", |r| !r.online());
    // The notice makes the worker read the list, once.
    rig.wait("list read", |r| r.rows(ID).is_empty());
    let reads = rig.sim.mouse().receiver.req_times.len();
    thread::sleep(Duration::from_millis(300));
    assert_eq!(
        rig.sim.mouse().receiver.req_times.len(),
        reads,
        "read again"
    );
    assert_eq!(rig.view(ID).paired, None);
    assert!(!rig.state.lock().unwrap().config.devices[ID].removed);
    rig.unplug();
}

/// The id of the worker the mouse is online through.
fn worker_of(state: &Mutex<State>) -> Option<u64> {
    let state = state.lock().unwrap();
    state
        .live
        .get(ID)
        .filter(|l| l.online)
        .and_then(|l| l.handle.as_ref().map(|h| h.2))
}

/// Two receivers: the mouse was on A and comes up on B, in the same slot number. Returns the rig
/// of A, B's simulator and worker, and the id of B's worker.
fn mouse_moved_to_another_receiver(test: &str) -> (Rig, Sim, JoinHandle<()>, u64) {
    let rig = Rig::ready(test);
    let on_a = worker_of(&rig.state).unwrap();
    let (b, worker_b) = rig.second_receiver(|m| {
        m.receiver.id = [0xCD; 16];
        m.up = false;
        m.receiver.slots[0].as_mut().unwrap().connected = false;
    });
    rig.wait("B listed", |r| r.receivers().len() == 2);
    {
        let mut m = b.mouse();
        m.up = true;
        m.receiver.slots[0].as_mut().unwrap().connected = true;
        m.send(link_up(1));
    }
    rig.wait("through B", |r| {
        worker_of(&r.state).is_some_and(|w| w != on_a)
    });
    rig.wait("set up through B", |_| !b.mouse().diverted.is_empty());
    {
        // A's mouse is gone from A.
        let mut m = rig.sim.mouse();
        m.up = false;
        m.diverted.clear();
    }
    let on_b = worker_of(&rig.state).unwrap();
    (rig, b, worker_b, on_b)
}

/// B's mouse works: its button gives a key, and the device is online through B.
fn works_through(rig: &Rig, b: &Sim, on_b: u64) {
    assert_eq!(
        worker_of(&rig.state),
        Some(on_b),
        "taken offline, or through another worker"
    );
    b.mouse().press(0x53, true);
    rig.wait("pressed", |r| !r.keys.down().is_empty());
    b.mouse().press(0x53, false);
    rig.wait("released", |r| r.keys.down().is_empty());
}

/// Stops every worker that is still there (a plugged-out one is a dead sender) and waits for
/// each: nothing is left diverted on B.
fn stopped_with_nothing_diverted(rig: &Rig, b: &Sim) {
    let (done, stopped) = mpsc::channel();
    let mut state = rig.state.lock().unwrap();
    state.stopping = true;
    let asked = (state.workers.iter())
        .filter(|w| w.send(WorkerMsg::Shutdown { done: done.clone() }).is_ok())
        .count();
    drop(state);
    for _ in 0..asked {
        stopped
            .recv_timeout(Duration::from_secs(10))
            .expect("stopped");
    }
    let left = b.mouse().diverted.clone();
    assert!(left.is_empty(), "left diverted: {left:?}");
}

/// The old receiver's link-down for the slot the mouse had there does not touch the mouse that
/// works through the other receiver.
#[test]
fn a_late_link_down_of_the_old_receiver_leaves_the_mouse_on_the_other_one() {
    let (rig, b, worker_b, on_b) = mouse_moved_to_another_receiver("late_down_other_receiver");
    rig.sim.mouse().link_down_at(1);
    thread::sleep(Duration::from_millis(400));
    works_through(&rig, &b, on_b);
    stopped_with_nothing_diverted(&rig, &b);
    b.mouse().wire = None;
    worker_b.join().unwrap();
    rig.unplug();
}

/// Unplugging the old receiver does not take the mouse offline either.
#[test]
fn unplugging_the_old_receiver_leaves_the_mouse_on_the_other_one() {
    let (rig, b, worker_b, on_b) = mouse_moved_to_another_receiver("unplug_old_receiver");
    rig.sim.mouse().wire = None;
    rig.wait("A's worker ended", |r| r.worker.is_finished());
    works_through(&rig, &b, on_b);
    stopped_with_nothing_diverted(&rig, &b);
    b.mouse().wire = None;
    worker_b.join().unwrap();
    rig.unplug();
}

/// A read of the list that a link event overtakes: the row follows the event, not the read.
#[test]
fn a_link_down_during_a_list_read_is_not_lost() {
    let rig = Rig::ready("link_during_read");
    rig.seat(5, [0xC0, 0, 0, 5], 2, "Newcomer");
    let sim = rig.sim.clone();
    let at = rig.requests() + 3;
    rig.sim.mouse().hook = Some((
        at,
        Box::new(move || sim.mouse().send(vec![0x10, 5, 0x41, 0x10, 0x40, 0, 0])),
    ));
    rig.raise(link_up(5));
    rig.wait("the read was made", |r| r.rows("C0000005").len() == 1);
    thread::sleep(Duration::from_millis(200));
    assert_eq!(rig.rows("C0000005"), [(5, false)]);
    rig.unplug();
}
