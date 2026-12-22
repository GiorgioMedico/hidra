#![allow(clippy::unwrap_used, reason = "a test helper fails like a test")]

use hidpp::device::{self, Device};
use hidpp::{Channel, Error, MockLink, features};
use std::sync::Arc;

fn open_trace(name: &str, index: u8) -> Device {
    let path = format!("{}/tests/traces/{name}", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let (r, w) = MockLink::from_trace(&text);
    Device::open(Arc::new(Channel::new(r, w)), index).unwrap()
}

#[test]
fn open_reads_protocol_and_features() {
    let dev = open_trace("mx3s_open.trace", 1);
    assert_eq!(dev.protocol(), (4, 5));
    assert_eq!(dev.index(), 1);
    assert_eq!(dev.features().len(), 36);
    assert_eq!(dev.features()[0].id, features::ROOT);
    assert_eq!(dev.features()[1].id, features::FEATURE_SET);
    assert!(dev.has(features::ADJUSTABLE_DPI));
    assert_eq!(
        dev.features()
            .iter()
            .find(|f| f.id == features::SMART_SHIFT)
            .unwrap()
            .index,
        14
    );
    let dpi = dev
        .features()
        .iter()
        .find(|f| f.id == features::ADJUSTABLE_DPI);
    assert_eq!(dpi.unwrap().index, 13);
}

#[test]
fn missing_feature_is_unsupported() {
    let dev = open_trace("mx3s_open_no_hires.trace", 1);
    assert!(matches!(
        dev.call(features::HIRES_WHEEL, 1, &[]),
        Err(Error::Unsupported(0x2121))
    ));
}

#[test]
fn call_sends_function_and_sw_id_to_the_feature_index() {
    let mut text = std::fs::read_to_string(format!(
        "{}/tests/traces/mx3s_open.trace",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    // DPI is at index 13: function 2 -> address 0x2B
    text.push_str("> 11 01 0D 2B 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00\n");
    text.push_str("< 11 01 0D 2B 00 05 DC 00 00 00 00 00 00 00 00 00 00 00 00 00\n");
    let (r, w) = MockLink::from_trace(&text);
    let dev = Device::open(Arc::new(Channel::new(r, w)), 1).unwrap();
    let reply = dev.call(features::ADJUSTABLE_DPI, 2, &[0]).unwrap();
    assert_eq!(&reply[..3], &[0x00, 0x05, 0xDC]);
}

#[test]
fn oversized_call_is_rejected_before_writing() {
    let dev = open_trace("mx3s_open.trace", 1);
    assert!(matches!(
        dev.call(features::ADJUSTABLE_DPI, 2, &[0; 17]),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        dev.call(features::ADJUSTABLE_DPI, 16, &[]),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn feature_names() {
    assert_eq!(features::name(features::SMART_SHIFT), Some("SMART SHIFT"));
    assert_eq!(features::name(0xFFFF), None);
}

#[test]
fn ping_replays_recorded_slots() {
    let path = format!(
        "{}/tests/traces/mx3s_slots.trace",
        env!("CARGO_MANIFEST_DIR")
    );
    let (r, w) = MockLink::from_trace(&std::fs::read_to_string(path).unwrap());
    let ch = Channel::new(r, w);
    let ping = |slot| device::ping(&ch, slot, hidpp::DEFAULT_TIMEOUT);
    assert_eq!(ping(1).unwrap(), (4, 5));
    for slot in 2..=4 {
        assert!(matches!(ping(slot), Err(Error::Register { code: 0x04 })));
    }
    for slot in 5..=6 {
        assert!(matches!(ping(slot), Err(Error::Register { code: 0x09 })));
    }
}

#[test]
fn every_recording_starts_with_the_same_open_prologue() {
    let dir = format!("{}/tests/traces/recorded", env!("CARGO_MANIFEST_DIR"));
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let (r, w) = MockLink::from_trace(&std::fs::read_to_string(&path).unwrap());
        let dev = Device::open(Arc::new(Channel::new(r, w)), 1).unwrap();
        assert_eq!(dev.features().len(), 36, "{}", path.display());
    }
}
