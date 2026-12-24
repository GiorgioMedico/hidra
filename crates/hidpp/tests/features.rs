//! Feature modules replayed against recordings of a real MX Master 3S
//! (`traces/recorded/`) and a few hand-written traces for what the mouse
//! cannot produce on demand. Replies the device never sent for a write (set
//! calls) are hand-written acknowledgements echoing the request parameters.

#![allow(clippy::unwrap_used, reason = "a test helper fails like a test")]

use hidpp::device::{Device, SW_ID};
use hidpp::features::{
    HIRES_WHEEL,
    battery::{self, BatteryLevel, Charging},
    dpi::{self, DpiRange},
    fw,
    hires::{self, WheelFlags},
    host, name,
    reprog::{self, ControlInfo, LEFT_CLICK, Reporting},
    smartshift::{self, SmartShift, WheelMode},
    thumb::{self, ThumbInfo, ThumbStatus},
};
use hidpp::{Channel, Error, MockLink};
use std::sync::Arc;

const TRACES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/traces");

// Feature indexes in the MX Master 3S table (see mx3s_open.trace).
const IDX_NAME: u8 = 3;
const IDX_BATTERY: u8 = 8;
const IDX_DPI: u8 = 13;
const IDX_SMART_SHIFT: u8 = 14;
const IDX_HIRES: u8 = 15;
const IDX_CHANGE_HOST: u8 = 10;
const IDX_HOSTS_INFO: u8 = 11;
const IDX_REPROG: u8 = 9;
const IDX_THUMB: u8 = 16;

fn read(rel: &str) -> String {
    let path = format!("{TRACES}/{rel}");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn open(text: &str) -> Device {
    let (r, w) = MockLink::from_trace(text);
    Device::open(Arc::new(Channel::new(r, w)), 1).unwrap()
}

/// Device replaying a trace file (path relative to `tests/traces/`).
fn dev(rel: &str) -> Device {
    open(&read(rel))
}

/// A request and its reply as trace lines: `idx` = feature index, `function`
/// 0..=15, `params` and `reply` padded to 16 bytes.
fn exchange(idx: u8, function: u8, params: &[u8], reply: &[u8]) -> String {
    let line = |dir: &str, p: &[u8]| {
        let mut bytes = vec![0x11, 0x01, idx, function << 4 | SW_ID];
        bytes.extend_from_slice(p);
        bytes.resize(20, 0);
        let hex: Vec<String> = bytes.iter().map(|b| format!("{b:02X}")).collect();
        format!("{dir} {}\n", hex.join(" "))
    };
    line(">", params) + &line("<", reply)
}

/// Device with the recorded open prologue followed by hand-written exchanges.
fn dev_with(exchanges: &[String]) -> Device {
    let mut text = read("mx3s_open.trace");
    text.extend(exchanges.iter().map(String::as_str));
    open(&text)
}

#[test]
fn name_is_read_in_chunks() {
    // Recording: fn0 -> 0x0C (12), fn1 at char 0 -> "MX Master 3S" (ASCII 4D 58 20 ...).
    assert_eq!(
        name::get(&dev("recorded/name.trace")).unwrap(),
        "MX Master 3S"
    );
}

#[test]
fn long_name_takes_two_chunks_and_drops_padding() {
    let text = "ABCDEFGHIJKLMNOPQRST"; // 20 chars: 16 + 4
    let d = dev_with(&[
        exchange(IDX_NAME, 0, &[], &[20]),
        exchange(IDX_NAME, 1, &[0], &text.as_bytes()[..16]),
        exchange(
            IDX_NAME,
            1,
            &[16],
            &[&text.as_bytes()[16..], &[0xFF; 12]].concat(),
        ),
    ]);
    assert_eq!(name::get(&d).unwrap(), text);
}

#[test]
fn identity_reads_unit_id() {
    // Recording: fn0 -> 03 12 34 56 78 00 02 B0 34 00 00 00 00: 3 entities, unit id 12 34 56 78,
    // transport bytes 00 02, model id B0 34 00 00 00 00.
    let id = fw::identity(&dev("recorded/fw.trace")).unwrap();
    assert_eq!(id.unit_id, "12345678");
    assert_eq!(id.model_id, "B03400000000");
}

#[test]
fn battery_status() {
    // Recording: fn1 -> 32 04 00 00: 0x32 = 50 %, level flags 0x04 = Good, status 0 = discharging.
    let b = battery::status(&dev("recorded/battery.trace")).unwrap();
    assert_eq!(
        (b.percent, b.level, b.charging),
        (50, BatteryLevel::Good, Charging::Discharging)
    );
}

#[test]
fn battery_flags_and_charging_codes_follow_solaar() {
    let reply = |soc, level, status| exchange(IDX_BATTERY, 1, &[], &[soc, level, status, 0]);
    let d = dev_with(&[
        reply(100, 0x08, 0x01),
        reply(80, 0x0C, 0x02), // two bits: highest wins
        reply(60, 0x04, 0x03),
        reply(5, 0x01, 0x04),
        reply(0, 0x00, 0x05),
        reply(30, 0x02, 0x06),
        reply(30, 0x02, 0x7F),
    ]);
    let got: Vec<_> = (0..7)
        .map(|_| battery::status(&d).unwrap())
        .map(|b| (b.percent, b.level, b.charging))
        .collect();
    assert_eq!(
        got,
        [
            (100, BatteryLevel::Full, Charging::Charging),
            (80, BatteryLevel::Full, Charging::AlmostFull),
            (60, BatteryLevel::Good, Charging::Full),
            (5, BatteryLevel::Critical, Charging::SlowCharging),
            (0, BatteryLevel::Empty, Charging::Error),
            (30, BatteryLevel::Low, Charging::Error),
            (30, BatteryLevel::Low, Charging::Error),
        ]
    );
}

#[test]
fn dpi_get_and_set() {
    // Recording: get, set 1600, get, set 1500, get. Reply bytes 00 05 DC 03 E8:
    // sensor 0, current 0x05DC = 1500, default 0x03E8 = 1000; after the set 0x0640 = 1600.
    let d = dev("recorded/dpi.trace");
    assert_eq!(dpi::get(&d).unwrap(), (1500, 1000));
    dpi::set(&d, 1600).unwrap();
    assert_eq!(dpi::get(&d).unwrap(), (1600, 1000));
    dpi::set(&d, 1500).unwrap();
    assert_eq!(dpi::get(&d).unwrap(), (1500, 1000));
}

#[test]
fn dpi_zero_current_means_default() {
    // Solaar: a current value of 0 is replaced by the default.
    let d = dev_with(&[exchange(IDX_DPI, 2, &[0], &[0, 0, 0, 0x03, 0xE8])]);
    assert_eq!(dpi::get(&d).unwrap(), (1000, 1000));
}

#[test]
fn dpi_range_with_step() {
    // Recording: 00 | 00C8 E032 1F40 | 0000 -> 200, step 0x32 = 50 (marker E0), 8000.
    assert_eq!(
        dpi::supported(&dev("recorded/dpi_list.trace")).unwrap(),
        DpiRange::Steps {
            min: 200,
            max: 8000,
            step: 50
        }
    );
}

#[test]
fn dpi_plain_list() {
    // Hand-written: 00 | 0190 0320 0640 | 0000
    assert_eq!(
        dpi::supported(&dev("dpi_list_plain.trace")).unwrap(),
        DpiRange::List(vec![400, 800, 1600])
    );
}

#[test]
fn dpi_mixed_list_expands_ranges() {
    // 400, 100-step range up to 1200, then 1600.
    let reply = [0, 0x01, 0x90, 0xE0, 0x64, 0x04, 0xB0, 0x06, 0x40];
    let d = dev_with(&[exchange(IDX_DPI, 1, &[0], &reply)]);
    assert_eq!(
        dpi::supported(&d).unwrap(),
        DpiRange::List(vec![400, 500, 600, 700, 800, 900, 1000, 1100, 1200, 1600])
    );
}

#[test]
fn dpi_bad_lists_are_malformed() {
    let bad = |reply: &[u8]| {
        let d = dev_with(&[exchange(IDX_DPI, 1, &[0], reply)]);
        dpi::supported(&d)
    };
    // zero step, range going backwards, range without an end, list without a terminator
    assert!(matches!(
        bad(&[0, 0x00, 0xC8, 0xE0, 0x00, 0x1F, 0x40]),
        Err(Error::Malformed(_))
    ));
    assert!(matches!(
        bad(&[0, 0x1F, 0x40, 0xE0, 0x32, 0x00, 0xC8]),
        Err(Error::Malformed(_))
    ));
    assert!(matches!(
        bad(&[0, 0x00, 0xC8, 0xE0, 0x32]),
        Err(Error::Malformed(_))
    ));
    assert!(matches!(
        bad(&[0, 1, 1, 1, 2, 1, 3, 1, 4, 1, 5, 1, 6, 1, 7, 1]),
        Err(Error::Malformed(_))
    ));
}

#[test]
fn smartshift_get_set() {
    // Recording: fn0 -> 02 0A 0A: mode 2 = ratchet, auto-disengage 10, default 10.
    let d = dev("recorded/smartshift.trace");
    assert_eq!(
        smartshift::get(&d).unwrap(),
        SmartShift {
            mode: WheelMode::Ratchet,
            auto_disengage: 10,
            default_auto_disengage: 10
        }
    );
    // The mouse recording has no write; hand-written: fn1 [mode, auto_disengage, 0].
    let d = dev_with(&[exchange(IDX_SMART_SHIFT, 1, &[2, 20, 0], &[2, 20, 0])]);
    smartshift::set(&d, WheelMode::Ratchet, 20).unwrap();
}

#[test]
fn smartshift_unknown_mode_is_malformed() {
    let d = dev_with(&[exchange(IDX_SMART_SHIFT, 0, &[], &[0, 10, 10])]);
    assert!(matches!(smartshift::get(&d), Err(Error::Malformed(_))));
}

#[test]
fn hires_flags() {
    // Recording: fn1 -> 00 (all bits clear) on this mouse.
    let none = WheelFlags {
        diverted: false,
        high_res: false,
        inverted: false,
    };
    assert_eq!(hires::get(&dev("recorded/hires.trace")).unwrap(), none);
    // Hand-written: 0x06 = bit 0x02 (high res) + bit 0x04 (inverted); set writes 0x05.
    let d = dev_with(&[
        exchange(IDX_HIRES, 1, &[], &[0x06]),
        exchange(IDX_HIRES, 2, &[0x05], &[0x05]),
    ]);
    assert_eq!(
        hires::get(&d).unwrap(),
        WheelFlags {
            diverted: false,
            high_res: true,
            inverted: true
        }
    );
    hires::set(
        &d,
        WheelFlags {
            diverted: true,
            high_res: false,
            inverted: true,
        },
    )
    .unwrap();
}

#[test]
fn missing_feature_is_unsupported() {
    let d = dev("mx3s_open_no_hires.trace");
    assert!(matches!(
        hires::get(&d),
        Err(Error::Unsupported(HIRES_WHEEL))
    ));
}

#[test]
fn hosts_current() {
    // Recording: CHANGE HOST fn0 -> 03 00: three hosts, current host 0.
    assert_eq!(host::current(&dev("recorded/hosts.trace")).unwrap(), (3, 0));
}

#[test]
fn host_names() {
    // Recording order: CHANGE HOST fn0, then HOSTS INFO fn0, fn1 and fn3 per host.
    // All three hosts are paired; host 0's name is a placeholder, hosts 1 and 2
    // carry the generic name the receiver reports (22 chars = two fn3 chunks).
    let d = dev("recorded/hosts.trace");
    host::current(&d).unwrap();
    let receiver = || Some("Logitech Bolt receiver".to_string());
    assert_eq!(
        host::names(&d).unwrap(),
        vec![Some("host".to_string()), receiver(), receiver()]
    );
}

#[test]
fn host_names_unpaired_and_unnamed_are_none() {
    // Hand-written: host 0 "hi"; host 1 unpaired (status 0, no fn3 read);
    // host 2 paired with name_len 0.
    let info =
        |h: u8, status: u8, len: u8| exchange(IDX_HOSTS_INFO, 1, &[h], &[h, status, 5, 1, len, 24]);
    let d = dev_with(&[
        exchange(IDX_HOSTS_INFO, 0, &[], &[0x13, 0x08, 3, 0]),
        info(0, 1, 2),
        info(1, 0, 0),
        info(2, 1, 0),
        exchange(IDX_HOSTS_INFO, 3, &[0, 0], &[0, 0, b'h', b'i']),
    ]);
    assert_eq!(
        host::names(&d).unwrap(),
        vec![Some("hi".to_string()), None, None]
    );
}

#[test]
fn host_names_need_the_capability_flag() {
    // Solaar reads names only when capability bit 0x01 is set: no further reads.
    let d = dev_with(&[exchange(IDX_HOSTS_INFO, 0, &[], &[0x00, 0x00, 3, 0])]);
    assert_eq!(host::names(&d).unwrap(), vec![None, None, None]);
}

#[test]
fn host_channels_tell_paired_from_unnamed() {
    // Hand-written, as the test above: host 0 "hi"; host 1 unpaired; host 2 paired, no name.
    let info =
        |h: u8, status: u8, len: u8| exchange(IDX_HOSTS_INFO, 1, &[h], &[h, status, 5, 1, len, 24]);
    let d = dev_with(&[
        exchange(IDX_HOSTS_INFO, 0, &[], &[0x13, 0x08, 3, 0]),
        info(0, 1, 2),
        info(1, 0, 0),
        info(2, 1, 0),
        exchange(IDX_HOSTS_INFO, 3, &[0, 0], &[0, 0, b'h', b'i']),
    ]);
    let channels = host::channels(&d).unwrap();
    let seen: Vec<_> = channels
        .iter()
        .map(|c| (c.paired, c.name.as_deref()))
        .collect();
    assert_eq!(seen, [(true, Some("hi")), (false, None), (true, None)]);
}

#[test]
fn host_channels_without_the_names_flag_still_know_what_is_paired() {
    let info = |h: u8, status: u8| exchange(IDX_HOSTS_INFO, 1, &[h], &[h, status, 5, 1, 0, 0]);
    let d = dev_with(&[
        exchange(IDX_HOSTS_INFO, 0, &[], &[0x00, 0x00, 2, 0]),
        info(0, 1),
        info(1, 0),
    ]);
    let paired: Vec<_> = host::channels(&d)
        .unwrap()
        .iter()
        .map(|c| c.paired)
        .collect();
    assert_eq!(paired, [true, false]);
}

#[test]
fn switch_rejects_out_of_range() {
    // Only the prologue and the count query: any write of fn1 would panic the mock.
    let d = dev_with(&[exchange(IDX_CHANGE_HOST, 0, &[], &[3, 0])]);
    assert!(matches!(host::switch(&d, 3), Err(Error::Invalid(_))));
}

#[test]
fn switch_sends_without_waiting_for_a_reply() {
    // Hand-written: fn1 [host] is written and the device never answers.
    let request = exchange(IDX_CHANGE_HOST, 1, &[2], &[]);
    let request = request.lines().next().unwrap(); // keep the `>` line only
    let text =
        read("mx3s_open.trace") + &exchange(IDX_CHANGE_HOST, 0, &[], &[3, 0]) + request + "\n";
    let d = open(&text);
    host::switch(&d, 2).unwrap();
}

#[test]
fn switch_after_its_deadline_sends_nothing() {
    // The count is read; the script has no write: one would panic the mock.
    let d = dev_with(&[exchange(IDX_CHANGE_HOST, 0, &[], &[3, 0])]);
    let late = host::switch_before(&d, 2, std::time::Instant::now());
    assert!(matches!(late, Err(Error::Invalid(_))), "{late:?}");
}

const SET_CID_REPORTING: u8 = 3;

/// Table row of the real mouse by CID, from `controls.trace`.
fn control(cid: u16) -> ControlInfo {
    reprog::controls(&dev("recorded/controls.trace"))
        .unwrap()
        .into_iter()
        .find(|c| c.cid == cid)
        .unwrap()
}

/// `set_reporting` on a device that acknowledges exactly `flags` for `cid`.
fn set_reporting_sends(c: &ControlInfo, r: Reporting, flags: u8) {
    let [hi, lo] = c.cid.to_be_bytes();
    let params = [hi, lo, flags, 0, 0];
    let d = dev_with(&[exchange(IDX_REPROG, SET_CID_REPORTING, &params, &params)]);
    reprog::set_reporting(&d, c, r).unwrap();
}

#[test]
fn controls_of_real_mouse() {
    let c = reprog::controls(&dev("recorded/controls.trace")).unwrap();
    let cids: Vec<u16> = c.iter().map(|c| c.cid).collect();
    assert_eq!(cids, [0x50, 0x51, 0x52, 0x53, 0x56, 0xC3, 0xC4, 0xD7]);
    assert!(!c[0].divertable() && !c[1].divertable());
    assert!(c[5].raw_xy() && c[5].divertable());
    assert!(c[7].virtual_control() && c[7].force_raw_xy());
    assert_eq!(c[5].task, 0xA9);
}

#[test]
fn divert_with_raw_xy_frame() {
    let r = Reporting {
        divert: true,
        raw_xy: true,
    };
    set_reporting_sends(&control(0xC3), r, 0x33);
}

#[test]
fn divert_keys_only_frame() {
    let r = Reporting {
        divert: true,
        raw_xy: false,
    };
    set_reporting_sends(&control(0xC4), r, 0x23);
}

#[test]
fn undo_frames() {
    let undo = Reporting {
        divert: false,
        raw_xy: false,
    };
    set_reporting_sends(&control(0x53), undo, 0x22);
    set_reporting_sends(&control(0xD7), undo, 0xA2);
    // A control without raw XY: only the divert bit is valid.
    let plain = ControlInfo {
        cid: 0x60,
        task: 0,
        flags: 0x30,
        pos: 0,
        group: 0,
        gmask: 0,
        flags2: 0,
    };
    set_reporting_sends(&plain, undo, 0x02);
}

#[test]
fn left_right_never_diverted() {
    let divert = Reporting {
        divert: true,
        raw_xy: false,
    };
    // Nothing is scripted after the prologue: a frame sent would panic the mock.
    let d = dev("mx3s_open.trace");
    let left = control(LEFT_CLICK);
    let right_divertable = ControlInfo {
        cid: 0x51,
        task: 0,
        flags: 0x31,
        pos: 0,
        group: 0,
        gmask: 0,
        flags2: 0,
    };
    for c in [left, right_divertable] {
        assert!(matches!(
            reprog::set_reporting(&d, &c, divert),
            Err(Error::Invalid(_))
        ));
    }
}

#[test]
fn raw_xy_needs_a_raw_xy_control() {
    let d = dev("mx3s_open.trace");
    let plain = ControlInfo {
        cid: 0x60,
        task: 0,
        flags: 0x30,
        pos: 0,
        group: 0,
        gmask: 0,
        flags2: 0,
    };
    let r = Reporting {
        divert: true,
        raw_xy: true,
    };
    assert!(matches!(
        reprog::set_reporting(&d, &plain, r),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn thumb_info_and_status_of_real_mouse() {
    let d = dev("recorded/controls.trace");
    // The trace is replayed in order: the controls session comes first.
    reprog::controls(&d).unwrap();
    assert_eq!(
        thumb::info(&d).unwrap(),
        ThumbInfo {
            native_res: 18,
            diverted_res: 120,
            default_direction: 0,
            capabilities: 0x0F
        }
    );
    assert_eq!(
        thumb::status(&d).unwrap(),
        ThumbStatus {
            diverted: true,
            inverted: false
        }
    );
}

#[test]
fn thumb_set_reporting_frame() {
    let d = dev_with(&[exchange(IDX_THUMB, 2, &[1, 0], &[1, 0])]);
    thumb::set_reporting(&d, true, false).unwrap();
}
