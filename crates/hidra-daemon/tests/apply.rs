//! Settings engine on a mock MX Master 3S: the recorded open prologue plus
//! hand-written exchanges. A write the script does not expect fails the mock.

#![allow(clippy::unwrap_used, reason = "a test helper fails like a test")]

use hidpp::device::{Device, SW_ID};
use hidpp::{Channel, Error, MockLink};
use hidra_config::{Settings, SmartShiftCfg, WheelCfg};
use hidra_daemon::apply::{apply, snapshot};
use std::sync::Arc;

const TRACES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../hidpp/tests/traces");

// Feature indexes in the MX Master 3S table (see mx3s_open.trace).
const IDX_DPI: u8 = 13;
const IDX_SMART_SHIFT: u8 = 14;
const IDX_HIRES: u8 = 15;

fn open(exchanges: &[String]) -> Device {
    let path = format!("{TRACES}/mx3s_open.trace");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let (r, w) = MockLink::from_trace(&(text + &exchanges.concat()));
    Device::open(Arc::new(Channel::new(r, w)), 1).unwrap()
}

fn frame(dir: &str, bytes: &[u8]) -> String {
    let mut bytes = bytes.to_vec();
    bytes.resize(20, 0);
    let hex: Vec<String> = bytes.iter().map(|b| format!("{b:02X}")).collect();
    format!("{dir} {}\n", hex.join(" "))
}

fn request(idx: u8, function: u8, params: &[u8]) -> String {
    let head = [0x11, 0x01, idx, function << 4 | SW_ID];
    frame(">", &[&head[..], params].concat())
}

fn reply(idx: u8, function: u8, params: &[u8]) -> String {
    let head = [0x11, 0x01, idx, function << 4 | SW_ID];
    frame("<", &[&head[..], params].concat())
}

fn exchange(idx: u8, function: u8, params: &[u8], answer: &[u8]) -> String {
    request(idx, function, params) + &reply(idx, function, answer)
}

/// HID++ 2.0 error report answering the request.
fn feature_error(idx: u8, function: u8, params: &[u8], code: u8) -> String {
    request(idx, function, params)
        + &frame("<", &[0x11, 0x01, 0xFF, idx, function << 4 | SW_ID, code])
}

fn dpi_get(current: u16) -> String {
    let [hi, lo] = current.to_be_bytes();
    exchange(IDX_DPI, 2, &[0], &[0, hi, lo, 0x03, 0xE8])
}

fn dpi_set(value: u16) -> String {
    let [hi, lo] = value.to_be_bytes();
    exchange(IDX_DPI, 3, &[0, hi, lo], &[0, hi, lo])
}

fn ss_get(mode: u8, auto_disengage: u8, default: u8) -> String {
    exchange(IDX_SMART_SHIFT, 0, &[], &[mode, auto_disengage, default])
}

fn ss_set(mode: u8, auto_disengage: u8) -> String {
    exchange(
        IDX_SMART_SHIFT,
        1,
        &[mode, auto_disengage, 0],
        &[mode, auto_disengage, 0],
    )
}

fn wheel_get(flags: u8) -> String {
    exchange(IDX_HIRES, 1, &[], &[flags])
}

fn wheel_set(flags: u8) -> String {
    exchange(IDX_HIRES, 2, &[flags], &[flags])
}

const SENTINEL_DPI: u16 = 9999;

/// The mock fails on unexpected writes but not on missing ones: a trailing read
/// only succeeds if every scripted exchange before it was consumed.
fn assert_script_consumed(dev: &Device) {
    let (current, _) = hidpp::features::dpi::get(dev).unwrap();
    assert_eq!(current, SENTINEL_DPI);
}

fn smartshift(enabled: bool, threshold: u8) -> Option<SmartShiftCfg> {
    Some(SmartShiftCfg { enabled, threshold })
}

#[test]
fn snapshot_of_real_mouse() {
    let dev = open(&[dpi_get(1500), ss_get(2, 10, 10), wheel_get(0)]);
    assert_eq!(
        snapshot(&dev).unwrap(),
        Settings {
            dpi: Some(1500),
            smartshift: smartshift(true, 10),
            wheel: Some(WheelCfg {
                high_res: false,
                inverted: false
            }),
            ..Settings::default()
        }
    );
}

#[test]
fn snapshot_of_disabled_smartshift_keeps_the_default_threshold() {
    // auto_disengage 255 = never auto-disengage; the stored threshold is the device default.
    let dev = open(&[dpi_get(1500), ss_get(2, 255, 10), wheel_get(0)]);
    assert_eq!(snapshot(&dev).unwrap().smartshift, smartshift(false, 10));
}

#[test]
fn snapshot_of_freespin_leaves_smartshift_unmanaged() {
    // Free-spin is not "disabled": recording it as such would turn it into ratchet.
    let dev = open(&[dpi_get(1500), ss_get(1, 30, 10), wheel_get(0)]);
    let s = snapshot(&dev).unwrap();
    assert_eq!(s.smartshift, None);
    assert_eq!(s.dpi, Some(1500));
}

#[test]
fn snapshot_fails_on_a_transient_read_error() {
    // Not `Unsupported`: the feature exists, so None would be saved for good.
    let dev = open(&[feature_error(IDX_DPI, 2, &[0], 5)]);
    let err = snapshot(&dev).unwrap_err();
    assert!(matches!(err, Error::Feature { code: 5 }), "{err:?}");
}

#[test]
fn snapshot_leaves_missing_features_none() {
    let path = format!("{TRACES}/mx3s_open_no_hires.trace");
    let text = std::fs::read_to_string(path).unwrap();
    let (r, w) = MockLink::from_trace(&(text + &dpi_get(800) + &ss_get(2, 10, 10)));
    let dev = Device::open(Arc::new(Channel::new(r, w)), 1).unwrap();
    let s = snapshot(&dev).unwrap();
    assert_eq!(s.dpi, Some(800));
    assert_eq!(s.wheel, None);
}

#[test]
fn apply_writes_only_differences() {
    // Current DPI 1500, wanted 1500: only the read, no fn3 write.
    let dev = open(&[dpi_get(1500), dpi_get(SENTINEL_DPI)]);
    let wanted = Settings {
        dpi: Some(1500),
        ..Settings::default()
    };
    assert!(apply(&dev, &wanted).1.is_empty());
    assert_script_consumed(&dev);
    let dev = open(&[dpi_get(1500), dpi_set(1600), dpi_get(SENTINEL_DPI)]);
    let wanted = Settings {
        dpi: Some(1600),
        ..Settings::default()
    };
    assert!(apply(&dev, &wanted).1.is_empty());
    assert_script_consumed(&dev);
}

#[test]
fn apply_enabled_smartshift_writes_ratchet_and_threshold() {
    let dev = open(&[ss_set(2, 40), dpi_get(SENTINEL_DPI)]);
    let wanted = Settings {
        smartshift: smartshift(true, 40),
        ..Settings::default()
    };
    assert!(apply(&dev, &wanted).1.is_empty());
    assert_script_consumed(&dev);
}

#[test]
fn apply_disabled_smartshift_writes_255() {
    let dev = open(&[ss_set(2, 255), dpi_get(SENTINEL_DPI)]);
    let wanted = Settings {
        smartshift: smartshift(false, 40),
        ..Settings::default()
    };
    assert!(apply(&dev, &wanted).1.is_empty());
    assert_script_consumed(&dev);
}

#[test]
fn apply_clears_main_wheel_diversion() {
    let high_res = |high_res| Settings {
        wheel: Some(WheelCfg {
            high_res,
            inverted: false,
        }),
        ..Settings::default()
    };
    for (wanted, written) in [(high_res(true), 0x02), (high_res(false), 0x00)] {
        let dev = open(&[wheel_get(0x01), wheel_set(written), dpi_get(SENTINEL_DPI)]);
        assert!(apply(&dev, &wanted).1.is_empty());
        assert_script_consumed(&dev);
    }
}

#[test]
fn apply_continues_after_failure() {
    let dev = open(&[
        dpi_get(1500),
        feature_error(IDX_DPI, 3, &[0, 0x06, 0x40], 5),
        ss_set(2, 255),
        dpi_get(SENTINEL_DPI),
    ]);
    let wanted = Settings {
        dpi: Some(1600),
        smartshift: smartshift(false, 10),
        wheel: None,
        ..Settings::default()
    };
    let (_, errors) = apply(&dev, &wanted);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(matches!(errors[0], ("dpi", Error::Feature { code: 5 })));
    assert_script_consumed(&dev);
}

#[test]
fn apply_reports_a_missing_feature_as_that_field() {
    let path = format!("{TRACES}/mx3s_open_no_hires.trace");
    let text = std::fs::read_to_string(path).unwrap();
    let (r, w) = MockLink::from_trace(&text);
    let dev = Device::open(Arc::new(Channel::new(r, w)), 1).unwrap();
    let wanted = Settings {
        wheel: Some(WheelCfg {
            high_res: true,
            inverted: false,
        }),
        ..Settings::default()
    };
    let (_, errors) = apply(&dev, &wanted);
    assert!(
        matches!(errors[..], [("wheel", Error::Unsupported(_))]),
        "{errors:?}"
    );
}
