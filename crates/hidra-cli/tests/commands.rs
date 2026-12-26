//! hidractl commands replayed on a mock device: the real `get` session of an MX
//! Master 3S, plus hand-written traces (from the recorded open prologue) for the
//! writes that must never be tried on the real mouse. A write the script does not
//! expect panics the mock.

#![allow(clippy::unwrap_used, reason = "a test helper fails like a test")]

use hidpp::device::{Device, SW_ID};
use hidpp::features::smartshift::WheelMode;
use hidpp::{Channel, Error, MockLink};
use hidra_cli::commands::{self, DIRECT_INDEX};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const TRACES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../hidpp/tests/traces");

// Feature indexes in the MX Master 3S table (see mx3s_open.trace).
const IDX_CHANGE_HOST: u8 = 10;
const IDX_NAME: u8 = 3;
const IDX_DPI: u8 = 13;
const IDX_SMART_SHIFT: u8 = 14;
const IDX_HIRES: u8 = 15;

fn read(rel: &str) -> String {
    let path = format!("{TRACES}/{rel}");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn open(text: &str) -> Device {
    let (r, w) = MockLink::from_trace(text);
    Device::open(Arc::new(Channel::new(r, w)), 1).unwrap()
}

fn frame(dir: &str, idx: u8, function: u8, params: &[u8]) -> String {
    let mut bytes = vec![0x11, 0x01, idx, function << 4 | SW_ID];
    bytes.extend_from_slice(params);
    bytes.resize(20, 0);
    let hex: Vec<String> = bytes.iter().map(|b| format!("{b:02X}")).collect();
    format!("{dir} {}\n", hex.join(" "))
}

/// A request and its reply as trace lines.
fn exchange(idx: u8, function: u8, params: &[u8], reply: &[u8]) -> String {
    frame(">", idx, function, params) + &frame("<", idx, function, reply)
}

fn with(base: &str, exchanges: &[String]) -> Device {
    open(&(read(base) + &exchanges.concat()))
}

fn output(f: impl FnOnce(&mut Vec<u8>) -> hidpp::Result<()>) -> (hidpp::Result<()>, String) {
    let mut out = Vec::new();
    let result = f(&mut out);
    (result, String::from_utf8(out).unwrap())
}

fn get_output(dev: &Device) -> (usize, String) {
    let mut out = Vec::new();
    let failed = commands::get(dev, &mut out).unwrap();
    (failed, String::from_utf8(out).unwrap())
}

#[test]
fn get_replays_the_real_session() {
    let (failed, out) = get_output(&open(&read("real_mx3s_get.trace")));
    assert_eq!(failed, 0);
    assert_eq!(
        out,
        "DPI: 1500 (default 1000, range 200-8000 step 50)\n\
         SmartShift: ratchet, threshold 10 (default 10)\n\
         Wheel: high-res off, inverted off, diverted off\n\
         Hosts: 3, current 1\n  \
           1: host\n  \
           2: Logitech Bolt receiver\n  \
           3: Logitech Bolt receiver\n\
         Battery: 50% (Good, Discharging)\n"
    );
}

#[test]
fn get_prints_unsupported_and_continues() {
    // The real session with HIRES WHEEL dropped from the feature table and its call removed.
    let text: String = read("real_mx3s_get.trace")
        .lines()
        .filter(|l| !l.contains("11 01 0F 1B"))
        .map(|l| l.replace("< 11 01 01 1B 21 21", "< 11 01 01 1B FF FF") + "\n")
        .collect();
    let (failed, out) = get_output(&open(&text));
    assert_eq!(failed, 0);
    assert!(out.contains("Wheel: unsupported\n"), "{out}");
    assert!(out.contains("Battery: 50%"), "{out}");
}

#[test]
fn get_reports_another_error_on_its_line_and_counts_it() {
    // SmartShift (index 0x0E, request address 0x0B) answers HID++ error 5.
    let text: String = read("real_mx3s_get.trace")
        .lines()
        .map(|l| l.replace("< 11 01 0E 0B 02 0A 0A", "< 11 01 FF 0E 0B 05 00") + "\n")
        .collect();
    let (failed, out) = get_output(&open(&text));
    assert_eq!(failed, 1);
    assert!(
        out.contains("SmartShift: error: HID++ 2.0 error code 0x05\n"),
        "{out}"
    );
    assert!(out.contains("Battery: 50%"), "{out}");
}

#[test]
fn set_dpi_rejects_unsupported_values_without_writing() {
    // Prologue + the recorded list reply only: any DPI write would panic the mock.
    for bad in [175, 1525, 8050, 65535] {
        let dev = open(&read("recorded/dpi_list.trace"));
        let (result, out) = output(|o| commands::set_dpi(&dev, bad, o));
        assert!(
            matches!(result, Err(Error::Invalid(ref m)) if m.contains("not supported")),
            "{bad}"
        );
        assert_eq!(out, "", "{bad}");
    }
}

#[test]
fn set_dpi_writes_a_supported_value() {
    let list = read("recorded/dpi_list.trace");
    let dev = open(&(list + &exchange(IDX_DPI, 3, &[0, 0x06, 0x40], &[0, 0x06, 0x40])));
    let (result, out) = output(|o| commands::set_dpi(&dev, 1600, o));
    result.unwrap();
    assert_eq!(out, "DPI set to 1600\n");
}

const NODE: &str = "/dev/hidraw3";
const NAME: &[u8] = b"MX Master 3S";

/// The device name read that `set_host` does before warning.
fn name_exchanges() -> String {
    exchange(IDX_NAME, 0, &[], &[NAME.len() as u8]) + &exchange(IDX_NAME, 1, &[0], NAME)
}

fn set_host(dev: &Device, number: u8, confirmed: bool) -> (hidpp::Result<()>, String) {
    output(|warn| commands::set_host(dev, Path::new(NODE), number, confirmed, warn))
}

#[test]
fn set_host_without_yes_sends_nothing() {
    // Prologue and the name only: even the host count query would panic the mock.
    let dev = with("mx3s_open.trace", &[name_exchanges()]);
    let (result, warn) = set_host(&dev, 2, false);
    assert!(matches!(result, Err(Error::Invalid(ref m)) if m.contains("--yes")));
    assert!(
        warn.contains("would switch MX Master 3S (/dev/hidraw3) to host 2"),
        "{warn}"
    );
    assert!(warn.contains("pass --yes"), "{warn}");
}

#[test]
fn set_host_with_yes_writes_the_zero_based_host() {
    let request = frame(">", IDX_CHANGE_HOST, 1, &[1]); // host 2 on the command line
    let dev = with(
        "mx3s_open.trace",
        &[
            name_exchanges(),
            exchange(IDX_CHANGE_HOST, 0, &[], &[3, 0]),
            request,
        ],
    );
    let (result, warn) = set_host(&dev, 2, true);
    result.unwrap();
    assert!(
        warn.contains("MX Master 3S (/dev/hidraw3) will leave this computer"),
        "{warn}"
    );
}

#[test]
fn raw_refuses_the_host_switch_without_writing() {
    // Prologue only: any write would panic the mock.
    let dev = open(&read("mx3s_open.trace"));
    let (result, out) = output(|o| commands::raw(&dev, 0x1814, 1, &[1], o));
    assert!(matches!(result, Err(Error::Invalid(ref m)) if m.contains("set host")));
    assert_eq!(out, "");
}

#[test]
fn set_wheel_keeps_the_flags_it_was_not_given() {
    let get = |flags| exchange(IDX_HIRES, 1, &[], &[flags]);
    let set = |flags| exchange(IDX_HIRES, 2, &[flags], &[flags]);
    let dev = with(
        "mx3s_open.trace",
        &[
            get(0x01), // diverted only
            set(0x03), // + --hires true
            get(0x07), // all on
            set(0x05), // --hires false: diverted and inverted stay
            get(0x02),
            set(0x06), // --invert true keeps high-res
        ],
    );
    let step = |hires, invert| output(|o| commands::set_wheel(&dev, hires, invert, o)).0;
    step(Some(true), None).unwrap();
    step(Some(false), None).unwrap();
    step(None, Some(true)).unwrap();
    assert!(step(None, None).is_err());
}

#[test]
fn set_smartshift_keeps_the_value_it_was_not_given() {
    let get = exchange(IDX_SMART_SHIFT, 0, &[], &[2, 10, 10]);
    let dev = with(
        "mx3s_open.trace",
        &[
            get.clone(),
            exchange(IDX_SMART_SHIFT, 1, &[1, 10, 0], &[1, 10, 0]),
            get,
            exchange(IDX_SMART_SHIFT, 1, &[2, 30, 0], &[2, 30, 0]),
        ],
    );
    output(|o| commands::set_smartshift(&dev, Some(WheelMode::Freespin), None, o))
        .0
        .unwrap();
    output(|o| commands::set_smartshift(&dev, None, Some(30), o))
        .0
        .unwrap();
}

fn pings(offline_code: Option<u8>) -> String {
    let ping = |slot: u8| format!("> 11 {slot:02X} 00 1B 00 00 5A{}\n", " 00".repeat(13));
    (1..=6u8)
        .map(|slot| match offline_code {
            Some(code) => ping(slot) + &format!("< 10 {slot:02X} 8F 00 1B {code:02X} 00\n"),
            None => ping(slot) + &format!("< 11 {slot:02X} 00 1B 04 05 5A{}\n", " 00".repeat(13)),
        })
        .collect()
}

fn channel(text: &str) -> Channel {
    let (r, w) = MockLink::from_trace(text);
    Channel::new(r, w)
}

#[test]
fn default_index_is_the_first_online_slot_of_a_bolt_receiver() {
    let ch = channel(&read("mx3s_slots.trace"));
    assert_eq!(commands::default_index(&ch, Some(0xC548)).unwrap(), 1);
}

#[test]
fn default_index_fails_when_the_receiver_has_no_online_device() {
    let ch = channel(&pings(Some(0x04)));
    let err = commands::default_index(&ch, Some(0xC548)).unwrap_err();
    assert!(err.to_string().contains("no online device on receiver"));
}

#[test]
fn default_index_is_0xff_for_other_nodes() {
    // No frames expected: nothing may be sent.
    let ch = channel("");
    assert_eq!(
        commands::default_index(&ch, Some(0xB034)).unwrap(),
        DIRECT_INDEX
    );
    assert_eq!(commands::default_index(&ch, None).unwrap(), DIRECT_INDEX);
}

const RECEIVER: &str = "/dev/receiver";
const MOUSE: &str = "/dev/mouse";

/// A receiver with nothing online, then a node of the mouse (`None`: it cannot be opened): what
/// `first_answering` opens.
fn answering(mouse: Option<&str>) -> (hidpp::Result<(String, u8)>, String) {
    let nodes = [
        (RECEIVER.into(), Some(0xC548)),
        (MOUSE.into(), Some(0xB034)),
    ];
    let open = |path: &Path| {
        let text = match path == Path::new(RECEIVER) {
            true => Some(pings(Some(0x04))),
            false => mouse.map(str::to_string),
        };
        let text = text.ok_or_else(|| Error::Invalid("cannot open".into()))?;
        Ok(Arc::new(channel(&text)))
    };
    let mut err = Vec::new();
    let found = commands::first_answering(&nodes, None, open, &mut err)
        .map(|(path, dev, _events)| (path.display().to_string(), dev.index()));
    (found, String::from_utf8(err).unwrap())
}

#[test]
fn a_receiver_with_nothing_online_leaves_its_turn_to_the_next_node() {
    // The recorded open, as a node with no receiver answers it.
    let direct = read("mx3s_open.trace").replace("> 11 01", "> 11 FF");
    let (found, err) = answering(Some(&direct.replace("< 11 01", "< 11 FF")));
    assert_eq!(found.unwrap(), (MOUSE.to_string(), DIRECT_INDEX));
    assert!(
        err.contains(RECEIVER) && err.contains("no online device"),
        "{err}"
    );
}

#[test]
fn when_no_node_answers_the_error_is_the_first_ones() {
    let (found, err) = answering(None);
    let found = found.unwrap_err().to_string();
    assert!(found.contains("no online device on receiver"), "{found}");
    assert!(err.is_empty(), "{err}");
}

#[test]
fn ping_slots_lists_online_and_offline_slots() {
    let mut out = Vec::new();
    commands::ping_slots(&channel(&read("mx3s_slots.trace")), &mut out).unwrap();
    let out = String::from_utf8(out).unwrap();
    assert!(
        out.starts_with("slot 1: protocol 4.5\nslot 2: offline\n"),
        "{out}"
    );
}

#[test]
fn ping_slots_succeeds_when_every_slot_is_offline() {
    // The script holds exactly one scan: a second one would panic the mock.
    let mut out = Vec::new();
    commands::ping_slots(&channel(&pings(Some(0x04))), &mut out).unwrap();
    let out = String::from_utf8(out).unwrap();
    assert!(out.starts_with("slot 1: offline\n"), "{out}");
    assert_eq!(out.matches("offline").count(), 6, "{out}");
}

#[test]
fn listen_prints_events_and_stops_when_the_link_closes() {
    // The notifications trail the open prologue: a frame before the first write would
    // be read before anyone could subscribe. Subscribing before `Device::open` is what
    // `hidractl` does too.
    let text = read("mx3s_open.trace") + "< 10 01 41 10 00 34 B0\n< 10 02 41 10 40 34 B0\n";
    let (r, w) = MockLink::from_trace(&text);
    let ch = Arc::new(Channel::new(r, w));
    let events = ch.subscribe();
    let dev = Device::open(ch, 1).unwrap();
    let mut out = Vec::new();
    // The 60 s limit must not be reached: the end of the trace closes the subscription.
    commands::listen(&events, &dev, Duration::from_secs(60), &mut out).unwrap();
    let out = String::from_utf8(out).unwrap();
    assert_eq!(
        out,
        "10 01 41 10 00 34 B0  Link { index: 1, online: true }\n\
         10 02 41 10 40 34 B0  Link { index: 2, online: false }\n"
    );
}

#[test]
fn controls_command_prints_cids() {
    let dev = open(&read("recorded/controls.trace"));
    let (result, out) = output(|o| commands::controls(&dev, o));
    result.unwrap();
    assert!(out.contains("0x00C3"), "{out}");
    assert!(out.contains("divertable"), "{out}");
    assert!(
        out.contains("Thumb wheel status: diverted on, inverted off"),
        "{out}"
    );
}
