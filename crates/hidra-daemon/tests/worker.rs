//! Device worker on a mock Bolt receiver with an MX Master 3S in slot 1: the
//! recorded scan, open prologue and feature reads, plus hand-written events.
//!
//! Each script ends with a sentinel DPI read that the test itself performs once
//! the worker has reported the expected changes, so a stray worker write hits a
//! non-empty script and fails the mock instead of a disconnected channel.

#![allow(clippy::unwrap_used, reason = "a test helper fails like a test")]

use evdev::{EventType, InputEvent, KeyCode};
use hidpp::features::battery::{Battery, BatteryLevel, Charging};
use hidpp::features::dpi::DpiRange;
use hidpp::receiver::BOLT_PRODUCT_ID;
use hidpp::{Channel, DEFAULT_TIMEOUT, MockLink, Report};
use hidra_config::{
    Action, BatteryView, Config, DeviceConfig, LoadOutcome, Settings, SmartShiftCfg, WheelCfg, load,
};
use hidra_daemon::exec::Executor;
use hidra_daemon::output::Output;
use hidra_daemon::startup::shutdown;
use hidra_daemon::state::State;
use hidra_daemon::worker::{REAPPLY_DEBOUNCE, WorkerMsg, run};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const TRACES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../hidpp/tests/traces");
const ID: &str = "12345678";
const NAME: &str = "MX Master 3S";
const WAIT: Duration = Duration::from_secs(5);

const LINK_UP: &str = "< 10 01 41 10 00 34 B0\n";
const LINK_DOWN: &str = "< 10 01 41 10 40 34 B0\n";
/// WIRELESS DEVICE STATUS (feature index 4) broadcast: reconfiguration needed.
const RECONFIGURE: &str = "< 11 01 04 00 01 01 01 00 00 00 00 00 00 00 00 00 00 00 00 00\n";
/// UNIFIED BATTERY (feature index 8) event: 20 %, low, discharging.
const BATTERY_LOW: &str = "< 11 01 08 00 14 02 00 00 00 00 00 00 00 00 00 00 00 00 00 00\n";
/// ADJUSTABLE DPI fn2 answering 9999, issued by the test (not the worker).
const SENTINEL: &str = "> 11 01 0D 2B 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00\n\
                        < 11 01 0D 2B 00 27 0F 03 E8 00 00 00 00 00 00 00 00 00 00 00\n";

/// UNIFIED BATTERY (feature index 8) event: 9 %, critical, discharging.
const BATTERY_9: &str = "< 11 01 08 00 09 01 00 00 00 00 00 00 00 00 00 00 00 00 00 00\n";

const NOTIFICATIONS_ON: &str = "> 10 FF 81 00 00 00 00\n< 10 FF 81 00 00 01 00\n";

fn frames(name: &str) -> Vec<String> {
    let path = format!("{TRACES}/{name}");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| format!("{l}\n"))
        .collect()
}

/// The first `n` frames a recorded trace has after its open prologue.
fn tail(name: &str, n: usize) -> String {
    let skip = frames("mx3s_open.trace").len();
    frames(&format!("recorded/{name}.trace"))[skip..][..n].concat()
}

/// The notification-flags check (WIRELESS already on, so no write), then the slot scan, then
/// the receiver's id and its list: the mouse in slot 1, the other slots empty.
fn scan() -> String {
    NOTIFICATIONS_ON.to_string() + &frames("mx3s_slots.trace").concat() + RECEIVER_READS
}

/// The receiver's id, then its list as recorded by the scan: the mouse in slot 1, three
/// devices away in 2 to 4, 5 and 6 empty (made up, as the pairing frames are: see the plan).
const RECEIVER_READS: &str = "\
> 10 FF 83 FB 00 00 00\n\
< 11 FF 83 FB AB AB AB AB AB AB AB AB AB AB AB AB AB AB AB AB\n\
> 10 FF 83 B5 51 00 00\n\
< 11 FF 83 B5 51 02 34 B0 12 34 56 78 01 00 02 0A 01 00 00 00\n\
> 10 FF 83 B5 61 01 00\n\
< 11 FF 83 B5 61 01 0C 4D 58 20 4D 61 73 74 65 72 20 33 53 00\n\
> 10 FF 83 B5 52 00 00\n\
< 11 FF 83 B5 52 41 34 B0 A0 00 00 02 01 00 02 0A 01 00 00 00\n\
> 10 FF 83 B5 62 01 00\n\
< 11 FF 83 B5 62 01 04 4B 65 79 73 00 00 00 00 00 00 00 00 00\n\
> 10 FF 83 B5 53 00 00\n\
< 11 FF 83 B5 53 42 34 B0 A0 00 00 03 01 00 02 0A 01 00 00 00\n\
> 10 FF 83 B5 63 01 00\n\
< 11 FF 83 B5 63 01 05 4D 6F 75 73 65 00 00 00 00 00 00 00 00\n\
> 10 FF 83 B5 54 00 00\n\
< 11 FF 83 B5 54 43 34 B0 A0 00 00 04 01 00 02 0A 01 00 00 00\n\
> 10 FF 83 B5 64 01 00\n\
< 11 FF 83 B5 64 01 03 50 61 64 00 00 00 00 00 00 00 00 00 00\n\
> 10 FF 83 B5 55 00 00\n< 10 FF 8F 83 B5 08 00\n\
> 10 FF 83 B5 56 00 00\n< 10 FF 8F 83 B5 08 00\n";

/// The Easy-Switch reads at the end of a full setup: the recorded exchange of the hosts.
fn channel_reads() -> String {
    let skip = frames("mx3s_open.trace").len();
    frames("recorded/hosts.trace")[skip..].concat()
}

/// Open, identity, name, capabilities, then `settings`, battery, and the undo of every
/// divertable control, the thumb wheel and the main wheel.
fn bring_up(settings: &str) -> String {
    bring_up_with(settings, &tail("battery", 2))
}

/// `bring_up` with the given battery read (request and reply frames).
fn bring_up_with(settings: &str, battery: &str) -> String {
    bring_up_diverting(settings, battery, &undo_all())
}

/// `bring_up` with the given diversion exchanges after the battery read.
fn bring_up_diverting(settings: &str, battery: &str, divert: &str) -> String {
    let open = frames("mx3s_open.trace").concat();
    let setup = open + &tail("fw", 2) + &tail("name", 4) + &caps_reads() + settings + battery;
    setup + divert + &channel_reads()
}

/// Control table (count and eight controls), host count, DPI list.
fn caps_reads() -> String {
    tail("controls", 18) + &tail("hosts", 2) + &tail("dpi_list", 2)
}

/// A 20-byte request line with its echo reply, as a device answers a write.
fn echoed(bytes: &str) -> String {
    let line = |dir: &str| {
        let n = bytes.split_whitespace().count();
        format!("{dir} {bytes}{}\n", " 00".repeat(20 - n))
    };
    line(">") + &line("<")
}

/// setCidReporting (index 0x09, fn3) for `cid` with `flags`.
fn control_write(cid: u8, flags: u8) -> String {
    echoed(&format!("11 01 09 3B 00 {cid:02X} {flags:02X} 00 00"))
}

/// Thumb wheel status read (index 0x10, fn1): not diverted, not inverted.
fn thumb_status() -> String {
    echoed("11 01 10 1B")
}

/// The writes of a bring-up with nothing bound: undo every divertable control, read the
/// thumb wheel (not diverted, no write), read the main wheel (not diverted, no write).
fn undo_all() -> String {
    divert_all(&[0x22, 0x22, 0x22, 0x22, 0x22, 0xA2], "")
}

/// The six control writes with the given flags (52, 53, 56, C3, C4, D7), the thumb status
/// read, `thumb_write` (whole exchange, may be empty), then the main wheel read.
fn divert_all(flags: &[u8; 6], thumb_write: &str) -> String {
    let cids = [0x52, 0x53, 0x56, 0xC3, 0xC4, 0xD7];
    let writes: String = cids
        .iter()
        .zip(flags)
        .map(|(cid, f)| control_write(*cid, *f))
        .collect();
    writes + &thumb_status() + thumb_write + &tail("hires", 2)
}

/// Reads DPI 1500, SmartShift ratchet threshold 10, wheel flags 0.
fn snapshot_reads() -> String {
    tail("dpi", 2) + &tail("smartshift", 2) + &tail("hires", 2)
}

/// Reads DPI 1500, writes 1600.
fn apply_1600() -> String {
    tail("dpi", 4)
}

fn snapshot_settings() -> Settings {
    Settings {
        dpi: Some(1500),
        smartshift: Some(SmartShiftCfg {
            enabled: true,
            threshold: 10,
        }),
        wheel: Some(WheelCfg {
            high_res: false,
            inverted: false,
        }),
        ..Settings::default()
    }
}

fn known_config() -> Config {
    let mut cfg = Config::default();
    cfg.devices.insert(
        ID.into(),
        DeviceConfig {
            name: NAME.into(),
            default: Settings {
                dpi: Some(1600),
                ..Settings::default()
            },
            gesture_threshold: None,
            apps: Default::default(),
            removed: false,
        },
    );
    cfg
}

fn temp_path(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hidra-worker-{}-{test}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("config.toml")
}

const CHANNELS_SETTLE: Duration = Duration::from_millis(150);

struct Harness {
    channel: Arc<Channel>,
    state: Arc<Mutex<State>>,
    changes: Receiver<String>,
    done: Receiver<()>,
    /// (device name, percent) of every low-battery hook call.
    lows: Arc<Mutex<Vec<(String, u8)>>>,
    /// The script reads the Easy-Switch channels, after the device is recorded.
    reads_channels: bool,
    channels_told: std::cell::Cell<bool>,
}

fn start(script: &str, config: Config, path: PathBuf, read_only: bool) -> Harness {
    start_with(script, config, path, read_only, None)
}

/// Output that goes nowhere: enough to make the daemon believe it has a uinput device.
struct Sink;

impl Output for Sink {
    fn emit(&mut self, _: &[InputEvent]) -> std::io::Result<()> {
        Ok(())
    }
}

fn start_with(
    script: &str,
    config: Config,
    path: PathBuf,
    read_only: bool,
    exec: Option<Executor>,
) -> Harness {
    start_product(script, config, path, read_only, exec, BOLT_PRODUCT_ID)
}

fn start_product(
    script: &str,
    config: Config,
    path: PathBuf,
    read_only: bool,
    exec: Option<Executor>,
    product: u16,
) -> Harness {
    let (r, w) = MockLink::from_trace(script);
    let channel = Arc::new(Channel::new(r, w));
    let (change_tx, changes) = mpsc::channel();
    let on_change = Box::new(move |id: &str| {
        let _ = change_tx.send(id.to_string());
    });
    let lows = Arc::new(Mutex::new(Vec::new()));
    let recorder = lows.clone();
    let mut state = State::new(config, path, read_only, on_change);
    state.set_on_low_battery(Box::new(move |name, percent| {
        recorder.lock().unwrap().push((name.to_string(), percent));
    }));
    if let Some(exec) = exec {
        state.set_output(exec);
    }
    let state = Arc::new(Mutex::new(state));
    let (done_tx, done) = mpsc::channel();
    let (ch, st) = (channel.clone(), state.clone());
    thread::spawn(move || {
        run(ch, product, st);
        let _ = done_tx.send(());
    });
    Harness {
        channel,
        state,
        changes,
        done,
        lows,
        reads_channels: script.contains(channel_reads().lines().next().unwrap()),
        channels_told: std::cell::Cell::new(false),
    }
}

impl Harness {
    fn expect_changes(&self, n: usize) {
        for i in 0..n {
            self.change(i, n);
            // The first setup reads the channels after the device is recorded and tells so; a
            // later one finds the same channels and tells nothing more.
            if self.reads_channels && !self.channels_told.replace(true) {
                self.change(i, n);
            }
        }
    }

    fn change(&self, i: usize, n: usize) {
        let id = self
            .changes
            .recv_timeout(WAIT)
            .unwrap_or_else(|e| panic!("change {} of {n} not reported: {e}", i + 1));
        assert_eq!(id, ID);
    }

    /// Performs the sentinel read (ending the script) and waits for `run` to return.
    fn finish(&self) {
        // The channel reads of the last setup come after its signal.
        thread::sleep(CHANNELS_SETTLE);
        let req = Report::new_long(1, 0x0D, 0x2B, &[0]);
        let reply = self.channel.request(req, DEFAULT_TIMEOUT).unwrap();
        assert_eq!(&reply.params[1..3], &[0x27, 0x0F]);
        self.done
            .recv_timeout(WAIT)
            .expect("worker did not return after EOF (or panicked)");
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
}

#[test]
fn first_seen_device_is_snapshotted() {
    let path = temp_path("first_seen");
    let script = scan() + &bring_up(&snapshot_reads()) + SENTINEL;
    let h = start(&script, Config::default(), path.clone(), false);
    h.expect_changes(1);
    h.finish();
    let st = h.state();
    let expected = DeviceConfig {
        name: NAME.into(),
        default: snapshot_settings(),
        gesture_threshold: None,
        apps: Default::default(),
        removed: false,
    };
    assert_eq!(st.config.devices.get(ID), Some(&expected));
    assert_eq!(load(&path), LoadOutcome::Loaded(st.config.clone()));
}

#[test]
fn known_device_gets_settings_applied() {
    let path = temp_path("known");
    let script = scan() + &bring_up(&apply_1600()) + SENTINEL;
    let h = start(&script, known_config(), path.clone(), false);
    h.expect_changes(1);
    {
        let st = h.state();
        let live = &st.live[ID];
        assert!(live.online);
        assert_eq!(live.name, NAME);
        assert_eq!(live.battery.map(|b| b.percent), Some(50));
        let steps = DpiRange::Steps {
            min: 200,
            max: 8000,
            step: 50,
        };
        let caps = live.caps.as_ref().unwrap();
        assert_eq!(caps.dpi_range, Some(steps));
        assert_eq!(caps.controls.len(), 8);
        assert!(caps.thumb_wheel);
        assert_eq!(caps.hosts, Some(3));
        assert_eq!(live.handle.as_ref().map(|h| h.1), Some(1));
    }
    h.finish();
    assert_eq!(h.state().config, known_config());
    assert!(!path.exists(), "a known device must not rewrite the config");
}

#[test]
fn reconnect_reapplies_once() {
    let path = temp_path("reconnect");
    // Down, up and reconfigure as a reconnect emits them; the battery event marks
    // that the reconfigure was read (and dropped) before the sentinel.
    let events = [LINK_DOWN, LINK_UP, RECONFIGURE, BATTERY_LOW].concat();
    let first = bring_up(&apply_1600()) + &events;
    let script = scan() + &first + &bring_up(&apply_1600()) + SENTINEL;
    let h = start(&script, known_config(), path, false);
    // bring-up, link down, reapply, battery
    h.expect_changes(4);
    assert!(h.state().live[ID].online);
    h.finish();
}

#[test]
fn low_battery_at_bringup_notifies_once() {
    let path = temp_path("low_bringup");
    // 8 %, critical, discharging at both bring-ups; the 9 % event in between
    // (after the reconfigure was read) keeps the monitor disarmed.
    let low_read = tail("battery", 2).replace("32 04 00", "08 01 00");
    let events = [LINK_DOWN, LINK_UP, RECONFIGURE, BATTERY_9].concat();
    let first = bring_up_with(&apply_1600(), &low_read) + &events;
    let script = scan() + &first + &bring_up_with(&apply_1600(), &low_read) + SENTINEL;
    let h = start(&script, known_config(), path, false);
    // bring-up, link down, reapply, battery
    h.expect_changes(4);
    h.finish();
    assert_eq!(*h.lows.lock().unwrap(), [(NAME.to_string(), 8)]);
}

#[test]
fn link_down_marks_offline() {
    let path = temp_path("link_down");
    let script = scan() + &bring_up(&snapshot_reads()) + LINK_DOWN + SENTINEL;
    let h = start(&script, Config::default(), path, false);
    h.expect_changes(2);
    {
        let st = h.state();
        assert!(!st.live[ID].online);
        assert!(st.live[ID].handle.is_none());
        assert!(!st.view(ID).unwrap().online);
    }
    h.finish();
}

#[test]
fn battery_event_updates_state() {
    let path = temp_path("battery");
    let script = scan() + &bring_up(&snapshot_reads()) + BATTERY_LOW + SENTINEL;
    let h = start(&script, Config::default(), path, false);
    h.expect_changes(2);
    {
        let st = h.state();
        let low = Battery {
            percent: 20,
            level: BatteryLevel::Low,
            charging: Charging::Discharging,
        };
        assert_eq!(st.live[ID].battery, Some(low));
        let view = BatteryView {
            percent: 20,
            level: "Low".into(),
            charging: "Discharging".into(),
        };
        assert_eq!(st.view(ID).unwrap().battery, Some(view));
    }
    h.finish();
}

#[test]
fn worker_ends_on_disconnect() {
    let path = temp_path("disconnect");
    let script = scan() + &bring_up(&snapshot_reads()) + SENTINEL;
    let h = start(&script, Config::default(), path, false);
    h.expect_changes(1);
    assert!(h.state().live[ID].online);
    h.finish();
    h.expect_changes(1);
    let st = h.state();
    assert!(!st.live[ID].online);
    assert!(st.live[ID].handle.is_none());
    let views = st.views();
    assert_eq!(views.len(), 1);
    assert!(!views[0].online);
    assert_eq!(views[0].settings, snapshot_settings());
}

#[test]
fn read_only_never_saves() {
    let path = temp_path("read_only");
    std::fs::write(&path, b"unusable = [").unwrap();
    let script = scan() + &bring_up(&snapshot_reads()) + SENTINEL;
    let h = start(&script, Config::default(), path.clone(), true);
    h.expect_changes(1);
    h.finish();
    assert_eq!(h.state().config.devices[ID].default, snapshot_settings());
    assert_eq!(std::fs::read(&path).unwrap(), b"unusable = [");
}

/// The request frame (first line) of a recorded exchange.
fn request_of(exchange: &str) -> &str {
    exchange.lines().next().unwrap()
}

/// A HID++ 2.0 error (code 5) answering the request frame `req`.
fn failing(req: &str) -> String {
    let bytes: Vec<&str> = req.split_whitespace().skip(1).collect();
    let mut reply = ["<", "11", "01", "FF", bytes[2], bytes[3], "05"].join(" ");
    reply += &" 00".repeat(20 - 6);
    format!("{req}\n{reply}\n")
}

#[test]
fn failed_open_is_retried() {
    let path = temp_path("retry_open");
    // The first ping gets no answer: the open times out, then succeeds once.
    let ping = request_of(&frames("mx3s_open.trace").concat()).to_string() + "\n";
    let script = scan() + &ping + &bring_up(&apply_1600()) + SENTINEL;
    let h = start(&script, known_config(), path, false);
    h.expect_changes(1);
    assert!(h.state().live[ID].online);
    h.finish();
}

#[test]
fn unapplied_setting_is_retried() {
    let path = temp_path("retry_apply");
    // The DPI write fails once: the device is up, but the apply is repeated.
    let dpi = tail("dpi", 4);
    let write = dpi.lines().nth(2).unwrap();
    let failed_write = tail("dpi", 2) + &failing(write);
    let script = scan() + &bring_up(&failed_write) + &bring_up(&apply_1600()) + SENTINEL;
    let h = start(&script, known_config(), path, false);
    h.expect_changes(2);
    h.finish();
}

#[test]
fn silent_slot_at_startup_is_retried() {
    let path = temp_path("retry_silent");
    // Slot 1 does not answer its scan ping, then answers the bring-up.
    let slots = frames("mx3s_slots.trace");
    let silent_scan =
        NOTIFICATIONS_ON.to_string() + &slots[0] + &slots[2..].concat() + RECEIVER_READS;
    let script = silent_scan + &bring_up(&apply_1600()) + SENTINEL;
    let h = start(&script, known_config(), path, false);
    h.expect_changes(1);
    assert!(h.state().live[ID].online);
    h.finish();
}

#[test]
fn failed_reread_keeps_battery_and_dpi_range() {
    let path = temp_path("keep_known");
    let (battery, range) = (tail("battery", 2), tail("dpi_list", 2));
    let open = frames("mx3s_open.trace").concat();
    let controls = tail("controls", 18) + &tail("hosts", 2);
    let second = open
        + &tail("fw", 2)
        + &tail("name", 4)
        + &controls
        + &failing(request_of(&range))
        + &apply_1600()
        + &failing(request_of(&battery))
        + &undo_all()
        + &channel_reads();
    let script = scan() + &bring_up(&apply_1600()) + LINK_DOWN + LINK_UP + &second + SENTINEL;
    let h = start(&script, known_config(), path, false);
    // bring-up, link down, bring-up
    h.expect_changes(3);
    {
        let st = h.state();
        assert_eq!(st.live[ID].battery.map(|b| b.percent), Some(50));
        let caps = st.live[ID].caps.as_ref().unwrap();
        assert!(caps.dpi_range.is_some());
    }
    h.finish();
}

/// The example config with DPI 1600 and no SmartShift, so `apply_1600` fits.
fn example_config() -> Config {
    let text = include_str!("../../../tests/fixtures/example-config.toml");
    let mut cfg: Config = toml::from_str(text).unwrap();
    let default = &mut cfg.devices.get_mut(ID).unwrap().default;
    default.dpi = Some(1600);
    default.smartshift = None;
    cfg
}

/// The writes `example_config` makes: C3 gestures (raw XY), C4/53/56 keys only, 52 undone,
/// D7 undone, then the thumb wheel diverted.
fn example_divert() -> String {
    divert_all(
        &[0x22, 0x23, 0x23, 0x33, 0x23, 0xA2],
        &echoed("11 01 10 2B 01 00"),
    )
}

/// A device that is not behind a Bolt receiver has no Easy-Switch channels read, until
/// Bluetooth is supported: the script has none, and any read would be an unexpected write.
#[test]
fn a_direct_device_reads_no_channels() {
    const OTHER_PRODUCT: u16 = 0xB034;
    let path = temp_path("direct");
    let setup = bring_up(&apply_1600()).replace(&channel_reads(), "");
    let direct = |text: &str| text.replace("11 01 ", "11 FF ").replace("10 01 ", "10 FF ");
    let script = direct(&setup) + SENTINEL;
    let h = start_product(&script, known_config(), path, false, None, OTHER_PRODUCT);
    h.expect_changes(1);
    assert!(h.state().live[ID].online);
    assert!(h.state().live[ID].channels.is_none());
    h.finish();
}

#[test]
fn bring_up_undiverts_every_divertable_control() {
    let path = temp_path("undo");
    // `bring_up` ends with exactly the six undo writes: left and right click are not
    // among them, and the sentinel only matches once the worker consumed all of them.
    let script = scan() + &bring_up(&apply_1600()) + SENTINEL;
    let h = start_with(&script, known_config(), path, false, Some(executor()));
    h.expect_changes(1);
    assert!(h.state().live[ID].errors.is_empty());
    h.finish();
}

fn executor() -> Executor {
    Executor::new(Box::new(Sink))
}

#[test]
fn bound_buttons_are_diverted() {
    let path = temp_path("bound");
    let divert = example_divert();
    let script = scan() + &bring_up_diverting(&apply_1600(), &tail("battery", 2), &divert);
    let h = start_with(
        &(script + SENTINEL),
        example_config(),
        path,
        false,
        Some(executor()),
    );
    h.expect_changes(1);
    assert!(h.state().live[ID].errors.is_empty());
    h.finish();
}

#[test]
fn no_output_diverts_nothing() {
    let path = temp_path("no_output");
    let script = scan() + &bring_up(&apply_1600()) + SENTINEL;
    let h = start(&script, example_config(), path, false);
    h.expect_changes(1);
    h.finish();
}

/// Access to uinput arrives with the device already up: from then on it is as if it had
/// been there from the start.
#[test]
fn output_that_comes_later_makes_the_buttons_work() {
    let press = pressed(0x56) + &inject("11 01 09 00 00 00");
    let again = set_up_again(&example_divert());
    let script = scan() + &bring_up(&apply_1600()) + &again + &press + &example_undo() + SENTINEL;
    let h = start(&script, example_config(), temp_path("late_output"), false);
    h.expect_changes(1);
    let (exec, log) = recording_executor();
    h.state().set_output(exec);
    h.expect_changes(1);
    assert!(h.state().live[ID].errors.is_empty());
    assert_eq!(shutdown(&h.state, WAIT), 1);
    h.finish();
    let (alt, right) = (KeyCode::KEY_LEFTALT, KeyCode::KEY_RIGHT);
    let want = [
        key(alt, true),
        key(right, true),
        key(right, false),
        key(alt, false),
    ];
    assert_eq!(*log.lock().unwrap(), want);
}

/// Offline when the access arrives: nothing is sent, the next link-up does it all.
#[test]
fn output_that_comes_while_offline_sends_nothing() {
    let script = scan() + &bring_up(&apply_1600()) + LINK_DOWN + SENTINEL;
    let h = start(&script, example_config(), temp_path("late_offline"), false);
    h.expect_changes(2);
    h.state().set_output(executor());
    // Time for a (wrong) bring-up to start and take the sentinel's place in the script.
    thread::sleep(Duration::from_millis(300));
    h.finish();
}

#[test]
fn bad_binding_is_skipped_at_bring_up() {
    let path = temp_path("bad_binding");
    let mut cfg = example_config();
    let default = &mut cfg.devices.get_mut(ID).unwrap().default;
    default.buttons.clear();
    default.thumbwheel = None;
    let keys = |names: &[&str]| Action::Keys {
        keys: names.iter().map(|n| (*n).to_string()).collect(),
    };
    default.buttons.insert("0x0050".into(), keys(&["KEY_A"]));
    default
        .buttons
        .insert("0x0053".into(), keys(&["KEY_LEFTALT", "KEY_LEFT"]));
    hidra_config::save(&path, &cfg).unwrap();
    let before = std::fs::read(&path).unwrap();
    let divert = divert_all(&[0x22, 0x23, 0x22, 0x22, 0x22, 0xA2], "");
    let script = scan() + &bring_up_diverting(&apply_1600(), &tail("battery", 2), &divert);
    let h = start_with(
        &(script + SENTINEL),
        cfg,
        path.clone(),
        false,
        Some(executor()),
    );
    h.expect_changes(1);
    {
        let st = h.state();
        let view = st.view(ID).unwrap();
        assert_eq!(view.errors.len(), 1, "{:?}", view.errors);
        assert!(view.errors[0].contains("0x0050"), "{:?}", view.errors);
    }
    h.finish();
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

fn apply_sender(h: &Harness) -> mpsc::Sender<WorkerMsg> {
    h.state().live[ID].handle.as_ref().unwrap().0.clone()
}

#[test]
fn apply_message_reapplies() {
    let path = temp_path("apply_msg");
    let script = scan() + &bring_up(&apply_1600()) + &set_up_again(&undo_all()) + SENTINEL;
    let h = start(&script, known_config(), path, false);
    h.expect_changes(1);
    apply(&h);
    h.expect_changes(1);
    h.finish();
}

/// An unsolicited long report from slot 1, padded to 20 bytes.
fn inject(bytes: &str) -> String {
    let pad = " 00".repeat(20 - bytes.split_whitespace().count());
    format!("< {bytes}{pad}\n")
}

/// REPROG CONTROLS (index 9) button event: the pressed CIDs, none for a release.
fn pressed(cid: u8) -> String {
    inject(&format!("11 01 09 00 00 {cid:02X}"))
}

/// REPROG CONTROLS raw XY with `dy` counts, no horizontal movement.
fn raw_dy(dy: i16) -> String {
    let [hi, lo] = dy.to_be_bytes();
    inject(&format!("11 01 09 10 00 00 {hi:02X} {lo:02X}"))
}

/// `(code, value)` of every key event, in order.
type Keys = Arc<Mutex<Vec<(u16, i32)>>>;

/// Output that keeps the key events it was given, in order, as `(code, value)`.
struct KeyLog(Keys);

impl Output for KeyLog {
    fn emit(&mut self, events: &[InputEvent]) -> std::io::Result<()> {
        let keys = events.iter().filter(|e| e.event_type() == EventType::KEY);
        self.0
            .lock()
            .unwrap()
            .extend(keys.map(|e| (e.code(), e.value())));
        Ok(())
    }
}

fn recording_executor() -> (Executor, Keys) {
    let log = Arc::new(Mutex::new(Vec::new()));
    (Executor::new(Box::new(KeyLog(log.clone()))), log)
}

fn key(k: KeyCode, down: bool) -> (u16, i32) {
    (k.code(), i32::from(down))
}

/// An `example_config` bring-up followed by `after`, run to the end of the script.
fn run_example(after: &str) -> (Harness, Keys) {
    let divert = example_divert();
    let script = scan() + &bring_up_diverting(&apply_1600(), &tail("battery", 2), &divert) + after;
    let (exec, log) = recording_executor();
    let h = start_with(
        &(script + SENTINEL),
        example_config(),
        temp_path("example"),
        false,
        Some(exec),
    );
    (h, log)
}

#[test]
fn button_press_emits_keys() {
    let (h, log) = run_example(&(pressed(0x53) + &inject("11 01 09 00")));
    h.expect_changes(1);
    h.finish();
    assert_eq!(
        *log.lock().unwrap(),
        [
            key(KeyCode::KEY_LEFTALT, true),
            key(KeyCode::KEY_LEFT, true),
            key(KeyCode::KEY_LEFT, false),
            key(KeyCode::KEY_LEFTALT, false),
        ]
    );
}

#[test]
fn gesture_up_emits_binding() {
    let (h, log) = run_example(&(pressed(0xC3) + &raw_dy(-60) + &inject("11 01 09 00")));
    h.expect_changes(1);
    h.finish();
    let (ctrl, shift, t) = (
        KeyCode::KEY_LEFTCTRL,
        KeyCode::KEY_LEFTSHIFT,
        KeyCode::KEY_T,
    );
    assert_eq!(
        *log.lock().unwrap(),
        [
            key(ctrl, true),
            key(shift, true),
            key(t, true),
            key(t, false),
            key(shift, false),
            key(ctrl, false),
        ]
    );
}

#[test]
fn link_down_releases_held_keys() {
    let (h, log) = run_example(&(pressed(0x53) + LINK_DOWN));
    h.expect_changes(2);
    assert!(!h.state().live[ID].online);
    h.finish();
    let log = log.lock().unwrap();
    assert_eq!(
        log[2..],
        [
            key(KeyCode::KEY_LEFT, false),
            key(KeyCode::KEY_LEFTALT, false)
        ]
    );
}

#[test]
fn foreign_diverted_press_emits_nothing() {
    // 0x52 is not bound in the example config: another program diverted it.
    let (h, log) = run_example(&(pressed(0x52) + &inject("11 01 09 00") + &pressed(0x52)));
    h.expect_changes(1);
    h.finish();
    assert!(log.lock().unwrap().is_empty());
}

/// The undo after an `example_config` bring-up: every control undone, the thumb wheel read
/// as diverted and written back, then the main wheel read.
fn example_undo() -> String {
    let controls: String = [0x52, 0x53, 0x56, 0xC3, 0xC4]
        .iter()
        .map(|cid| control_write(*cid, 0x22))
        .collect();
    controls
        + &control_write(0xD7, 0xA2)
        + &read_of("11 01 10 1B", "11 01 10 1B 01 00")
        + &echoed("11 01 10 2B 00 00")
        + &tail("hires", 2)
}

#[test]
fn shutdown_undoes_and_acks() {
    // The Link up after the undo must not bring anything up, and the debounce has run out.
    let (h, _log) = run_example(&(example_undo() + LINK_UP));
    h.expect_changes(1);
    thread::sleep(REAPPLY_DEBOUNCE + Duration::from_millis(100));
    let (done, acked) = mpsc::channel();
    let msg = WorkerMsg::Shutdown { done };
    apply_sender(&h).send(msg).unwrap();
    acked
        .recv_timeout(Duration::from_secs(1))
        .expect("shutdown was not acknowledged");
    // Time for a (wrong) bring-up to start and take the sentinel's place in the script.
    thread::sleep(Duration::from_millis(300));
    h.finish();
}

#[test]
fn controls_read_error_is_retried_without_diverting() {
    let path = temp_path("controls_error");
    // The control count read fails: nothing is applied or undone, then the retry runs
    // a full bring-up. An empty control list would have skipped the undo.
    let first_read = request_of(&tail("controls", 2)).to_string();
    let failed = frames("mx3s_open.trace").concat()
        + &tail("fw", 2)
        + &tail("name", 4)
        + &failing(&first_read);
    let script = scan() + &failed + &bring_up(&apply_1600()) + SENTINEL;
    let h = start(&script, known_config(), path, false);
    h.expect_changes(1);
    h.finish();
}

/// A 20-byte read of `req` answered with `reply` (both given without padding).
fn read_of(req: &str, reply: &str) -> String {
    let pad = |bytes: &str| " 00".repeat(20 - bytes.split_whitespace().count());
    format!("> {req}{}\n< {reply}{}\n", pad(req), pad(reply))
}

#[test]
fn diversion_left_by_another_program_is_cleared() {
    let path = temp_path("foreign");
    // logid left the thumb wheel and the main wheel diverted: both are written back.
    let controls: String = [0x52, 0x53, 0x56, 0xC3, 0xC4]
        .iter()
        .map(|cid| control_write(*cid, 0x22))
        .collect::<String>()
        + &control_write(0xD7, 0xA2);
    let divert = controls
        + &read_of("11 01 10 1B", "11 01 10 1B 01 00")
        + &echoed("11 01 10 2B 00 00")
        + &read_of("11 01 0F 1B", "11 01 0F 1B 01")
        + &echoed("11 01 0F 2B 00");
    let script = scan() + &bring_up_diverting(&apply_1600(), &tail("battery", 2), &divert);
    let h = start(&(script + SENTINEL), known_config(), path, false);
    h.expect_changes(1);
    h.finish();
}

#[test]
fn failed_apply_keeps_caps_for_shutdown_undo() {
    let path = temp_path("failed_apply_shutdown");
    // The Apply bring-up fails reading the control table; the device is still diverted
    // as the first bring-up left it, so Shutdown must undo it with the caps it knew.
    let first_read = request_of(&tail("controls", 2)).to_string();
    let failed = tail("fw", 2) + &tail("name", 4) + &failing(&first_read);
    // The battery event is handled when the first setup is over: a stop would drop an Apply
    // that still waits for that.
    let first = bring_up(&apply_1600()) + BATTERY_LOW;
    let script = scan() + &first + &failed + &undo_all() + SENTINEL;
    let h = start(&script, known_config(), path, false);
    h.expect_changes(2);
    let sender = apply_sender(&h);
    sender.send(WorkerMsg::Apply { index: 1 }).unwrap();
    let (done, acked) = mpsc::channel();
    sender.send(WorkerMsg::Shutdown { done }).unwrap();
    acked
        .recv_timeout(WAIT)
        .expect("shutdown was not acknowledged");
    h.finish();
}

/// The first bring-up is still queued or running when the stop comes: the worker is
/// registered from its start, so the stop reaches it, and its Shutdown is answered after
/// the bring-up, which then gets undone.
#[test]
fn shutdown_during_first_bring_up_undoes_it() {
    let path = temp_path("shutdown_first_bring_up");
    let script = scan() + &bring_up(&apply_1600()) + &undo_all() + SENTINEL;
    let h = start(&script, known_config(), path, false);
    let begin = std::time::Instant::now();
    while h.state().workers.is_empty() {
        assert!(begin.elapsed() < WAIT, "worker never registered");
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(shutdown(&h.state, WAIT), 1);
    h.finish();
}

/// A worker the poll loop starts after the stop does nothing: no scan, no divert.
#[test]
fn worker_started_after_shutdown_does_nothing() {
    let mut state = State::new(
        Config::default(),
        temp_path("late_worker"),
        true,
        Box::new(|_| {}),
    );
    state.stopping = true;
    let state = Arc::new(Mutex::new(state));
    // An empty script: any request fails the mock.
    let (r, w) = MockLink::from_trace("");
    let channel = Arc::new(Channel::new(r, w));
    let late = state.clone();
    let worker = thread::spawn(move || run(channel, BOLT_PRODUCT_ID, late));
    let begin = std::time::Instant::now();
    while !worker.is_finished() {
        assert!(begin.elapsed() < WAIT, "late worker started up");
        thread::sleep(Duration::from_millis(1));
    }
    worker.join().unwrap();
    assert!(state.lock().unwrap().workers.is_empty());
}

/// Well under the 2 s a request waits for a silent device.
const AT_ONCE: Duration = Duration::from_secs(1);
const LINK_UP_2: &str = "< 10 02 41 10 00 34 B0\n";
const LINK_UP_3: &str = "< 10 03 41 10 00 34 B0\n";
const RELEASED: &str = "11 01 09 00";

const ALT: KeyCode = KeyCode::KEY_LEFTALT;
const LEFT: KeyCode = KeyCode::KEY_LEFT;

/// Waits until `log` has `n` key events; panics when they are not there `within`.
fn wait_keys(log: &Keys, n: usize, within: Duration) {
    let begin = std::time::Instant::now();
    while log.lock().unwrap().len() < n {
        assert!(begin.elapsed() < within, "only {:?}", log.lock().unwrap());
        thread::sleep(Duration::from_millis(1));
    }
}

/// The ping that opens the device in slot 2, with no answer.
fn silent_ping_2() -> String {
    let open = frames("mx3s_open.trace").concat();
    request_of(&open).replacen("11 01", "11 02", 1) + "\n"
}

/// The identity read, first of a setup of a device that is still open, with no answer.
fn silent_identity() -> String {
    request_of(&tail("fw", 2)).to_string() + "\n"
}

/// `bring_up_diverting` of a device that is still open: its features are not read again.
fn set_up_again(divert: &str) -> String {
    let again = tail("fw", 2) + &tail("name", 4) + &caps_reads() + &apply_1600();
    again + &tail("battery", 2) + divert + &channel_reads()
}

fn apply(h: &Harness) {
    let msg = WorkerMsg::Apply { index: 1 };
    apply_sender(h).send(msg).unwrap();
}

#[test]
fn release_does_not_wait_for_a_silent_device() {
    let during = silent_ping_2() + &inject(RELEASED);
    let (h, log) = run_example(&(pressed(0x53) + LINK_UP_2 + &during));
    wait_keys(&log, 2, WAIT);
    wait_keys(&log, 4, AT_ONCE);
    let want = [
        key(ALT, true),
        key(LEFT, true),
        key(LEFT, false),
        key(ALT, false),
    ];
    assert_eq!(*log.lock().unwrap(), want);
    h.expect_changes(1);
    h.finish();
}

/// The old bindings are good until all of the new ones are: a key held for the old ones goes
/// up at the change, and the first press of a newly diverted control finds the new ones.
#[test]
fn input_during_a_setup_has_the_old_or_the_new_bindings() {
    let cids = [0x52, 0x53, 0x56, 0xC3, 0xC4, 0xD7];
    let [b52, b53, rest @ ..] = [0x23, 0x23, 0x23, 0x33, 0x23, 0xA2];
    let rest: String = (cids[2..].iter().zip(rest))
        .map(|(cid, flags)| control_write(*cid, flags))
        .collect();
    let thumb = read_of("11 01 10 1B", "11 01 10 1B 01 00");
    // The battery read has no answer: time for the press before the bindings change.
    let second = tail("fw", 2)
        + &tail("name", 4)
        + &caps_reads()
        + &apply_1600()
        + request_of(&tail("battery", 2))
        + "\n"
        + &pressed(0x53)
        + &control_write(0x52, b52)
        + &inject(RELEASED)
        + &pressed(0x52)
        + &inject(RELEASED)
        + &control_write(0x53, b53)
        + &rest
        + &thumb
        + &tail("hires", 2)
        + &channel_reads();
    let (h, log) = run_example(&second);
    h.expect_changes(1);
    let keys = |name: &str| Action::Keys {
        keys: vec![name.to_string()],
    };
    {
        let mut st = h.state();
        let buttons = &mut st.config.devices.get_mut(ID).unwrap().default.buttons;
        buttons.insert("0x0052".into(), keys("KEY_B"));
        buttons.insert("0x0053".into(), keys("KEY_C"));
    }
    apply(&h);
    h.expect_changes(1);
    h.finish();
    let b = KeyCode::KEY_B;
    let want = [
        key(ALT, true),
        key(LEFT, true),
        key(LEFT, false),
        key(ALT, false),
        key(b, true),
        key(b, false),
    ];
    assert_eq!(*log.lock().unwrap(), want);
}

/// A reconnect that changes no binding does not lose the gesture that woke the mouse up.
#[test]
fn gesture_across_a_setup_with_the_same_bindings() {
    let thumb = read_of("11 01 10 1B", "11 01 10 1B 01 00");
    let flags = [0x22, 0x23, 0x23, 0x33, 0x23, 0xA2];
    let writes: String = [0x52, 0x53, 0x56, 0xC3, 0xC4, 0xD7]
        .iter()
        .zip(flags)
        .map(|(cid, f)| control_write(*cid, f))
        .collect();
    let second = tail("fw", 2)
        + &pressed(0xC3)
        + &tail("name", 4)
        + &caps_reads()
        + &apply_1600()
        + &tail("battery", 2)
        + &writes
        + &raw_dy(-60)
        + &inject(RELEASED)
        + &thumb
        + &tail("hires", 2)
        + &channel_reads();
    let (h, log) = run_example(&second);
    h.expect_changes(1);
    apply(&h);
    h.expect_changes(1);
    h.finish();
    let log = log.lock().unwrap();
    assert_eq!(log.len(), 6, "Ctrl+Shift+T: {log:?}");
    assert_eq!(log[2], key(KeyCode::KEY_T, true));
}

#[test]
fn setting_change_releases_a_held_key_once() {
    // The other button shows that the release before it was handled.
    let during = silent_identity() + &inject(RELEASED) + &pressed(0xC4);
    let (h, log) = run_example(&(pressed(0x53) + &during));
    wait_keys(&log, 2, WAIT);
    h.expect_changes(1);
    apply(&h);
    wait_keys(&log, 5, AT_ONCE);
    let play = KeyCode::KEY_PLAYPAUSE;
    let want = [
        key(ALT, true),
        key(LEFT, true),
        key(LEFT, false),
        key(ALT, false),
        key(play, true),
    ];
    assert_eq!(*log.lock().unwrap(), want);
    h.finish();
}

/// The key goes up at once, the setup under way ends, the one that waits never starts, and
/// the device that is up is undone.
#[test]
fn stop_during_a_setup_releases_then_undoes() {
    let during = silent_ping_2() + &pressed(0x53) + &example_undo() + LINK_UP;
    let (h, log) = run_example(&(LINK_UP_2.to_string() + LINK_UP_3 + &during));
    h.expect_changes(1);
    wait_keys(&log, 2, AT_ONCE);
    let state = h.state.clone();
    let stop = thread::spawn(move || shutdown(&state, WAIT));
    wait_keys(&log, 4, AT_ONCE);
    assert_eq!(stop.join().unwrap(), 1);
    // Time for a (wrong) setup to start and take the sentinel's place in the script.
    thread::sleep(Duration::from_millis(300));
    h.finish();
    assert_eq!(log.lock().unwrap().len(), 4);
}

/// The held key goes up at once; the rest of the link-down follows when the setup has ended,
/// and nothing is tried again.
#[test]
fn link_down_during_its_own_setup() {
    let (h, log) = run_example(&(silent_identity() + &pressed(0x53) + LINK_DOWN));
    h.expect_changes(1);
    apply(&h);
    wait_keys(&log, 4, AT_ONCE);
    h.expect_changes(1);
    assert!(!h.state().live[ID].online);
    // Longer than the delay before another attempt, which would take the sentinel's place.
    thread::sleep(Duration::from_millis(1300));
    h.finish();
}

#[test]
fn a_panic_in_a_setup_ends_the_worker() {
    // The second setup writes what the script does not expect: the mock panics.
    let (h, _log) = run_example("");
    h.expect_changes(1);
    apply(&h);
    let end = h.done.recv_timeout(WAIT);
    assert_eq!(end, Err(mpsc::RecvTimeoutError::Disconnected));
}

/// Four attempts, 1 s apart.
#[test]
fn setup_given_up_is_an_error_until_the_next_success() {
    let ping = failing(request_of(&frames("mx3s_open.trace").concat()));
    let given_up = failing(request_of(&tail("fw", 2))) + &ping.repeat(3);
    let script = scan() + &bring_up(&apply_1600()) + &given_up + &bring_up(&apply_1600());
    let path = temp_path("given_up");
    let h = start(&(script + SENTINEL), known_config(), path, false);
    h.expect_changes(1);
    apply(&h);
    h.expect_changes(1);
    let errors = |h: &Harness| h.state().view(ID).unwrap().errors;
    assert_eq!(errors(&h), ["setup: HID++ 2.0 error code 0x05"]);
    apply(&h);
    h.expect_changes(1);
    assert!(errors(&h).is_empty());
    h.finish();
}

/// It answers, so it is there, but it was never brought up: the app shows why.
#[test]
fn first_setup_given_up_is_an_error_too() {
    let open = frames("mx3s_open.trace").concat() + &tail("fw", 2);
    let attempt = open + &failing(request_of(&tail("name", 4)));
    let script = scan() + &attempt.repeat(4) + SENTINEL;
    let path = temp_path("first_given_up");
    let h = start(&script, known_config(), path, false);
    h.expect_changes(1);
    let view = h.state().view(ID).unwrap();
    assert_eq!(view.errors, ["setup: HID++ 2.0 error code 0x05"]);
    assert_eq!((view.name.as_str(), view.online), (NAME, false));
    h.finish();
}
