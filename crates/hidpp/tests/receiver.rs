#![allow(clippy::unwrap_used, reason = "a test helper fails like a test")]

use hidpp::receiver::{self, Slot};
use hidpp::{Channel, Error, MockLink};
use std::time::{Duration, Instant};

const PING_PARAMS: &str = "00 00 5A 00 00 00 00 00 00 00 00 00 00 00 00 00";

fn ping(slot: u8) -> String {
    format!("> 11 {slot:02X} 00 1B {PING_PARAMS}\n")
}

fn online(slot: u8) -> String {
    format!("< 11 {slot:02X} 00 1B 04 05 5A 00 00 00 00 00 00 00 00 00 00 00 00 00\n")
}

fn register_error(slot: u8, code: u8) -> String {
    format!("< 10 {slot:02X} 8F 00 1B {code:02X} 00\n")
}

fn scan_trace(text: &str, timeout: Duration) -> hidpp::Result<Vec<Slot>> {
    let (r, w) = MockLink::from_trace(text);
    receiver::scan(&Channel::new(r, w), timeout)
}

/// Slot 1 as given, slots `rest` answer `code`.
fn trace(first: &str, rest: std::ops::RangeInclusive<u8>, code: u8) -> String {
    let mut t = format!("{}{first}", ping(1));
    for slot in rest {
        t += &ping(slot);
        t += &register_error(slot, code);
    }
    t
}

#[test]
fn scan_finds_online_and_skips_unpaired() {
    let text = trace(&online(1), 2..=6, 0x09);
    let slots = scan_trace(&text, Duration::from_millis(500)).unwrap();
    assert_eq!(
        slots,
        [Slot::Online {
            index: 1,
            protocol: (4, 5)
        }]
    );
}

#[test]
fn unknown_device_code_is_skipped() {
    let text = trace(&online(1), 2..=6, 0x08);
    let slots = scan_trace(&text, Duration::from_millis(500)).unwrap();
    assert_eq!(
        slots,
        [Slot::Online {
            index: 1,
            protocol: (4, 5)
        }]
    );
}

#[test]
fn offline_slot_is_reported_not_hung() {
    // Slot 1 never answers; slot 2 is paired but absent (0x04); 3-6 are empty.
    let mut text = trace("", 2..=2, 0x04);
    for slot in 3..=6 {
        text += &ping(slot);
        text += &register_error(slot, 0x09);
    }
    let start = Instant::now();
    let slots = scan_trace(&text, Duration::from_millis(100)).unwrap();
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(
        slots,
        [Slot::Silent { index: 1 }, Slot::Offline { index: 2 }]
    );
}

#[test]
fn dead_receiver_is_an_error() {
    // The trace ends after slot 1's ping: the link is gone.
    let err = scan_trace(&ping(1), Duration::from_millis(500)).unwrap_err();
    assert!(matches!(err, Error::Disconnected), "{err:?}");
}

#[test]
fn real_bolt_scan() {
    let path = format!(
        "{}/tests/traces/mx3s_slots.trace",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let slots = scan_trace(&text, Duration::from_millis(500)).unwrap();
    assert_eq!(
        slots,
        [
            Slot::Online {
                index: 1,
                protocol: (4, 5)
            },
            Slot::Offline { index: 2 },
            Slot::Offline { index: 3 },
            Slot::Offline { index: 4 },
        ]
    );
}

/// Slot 1 answers with `first`, slots 2-6 are empty.
fn slot1_bad_reply(first: &str) -> Vec<Slot> {
    let text = trace(first, 2..=6, 0x09);
    scan_trace(&text, Duration::from_millis(500)).unwrap()
}

#[test]
fn malformed_slot_is_offline() {
    // The ping reply does not echo the 0x5A mark.
    let reply = "< 11 01 00 1B 04 05 00 00 00 00 00 00 00 00 00 00 00 00 00 00\n";
    assert_eq!(slot1_bad_reply(reply), [Slot::Offline { index: 1 }]);
}

#[test]
fn feature_error_slot_is_offline() {
    let reply = "< 11 01 FF 00 1B 02 00 00 00 00 00 00 00 00 00 00 00 00 00 00\n";
    assert_eq!(slot1_bad_reply(reply), [Slot::Offline { index: 1 }]);
}

fn ensure(text: &str) -> hidpp::Result<bool> {
    let (r, w) = MockLink::from_trace(text);
    receiver::ensure_wireless_notifications(&Channel::new(r, w))
}

#[test]
fn wireless_notifications_already_on_are_not_rewritten() {
    // Real receiver with Solaar running: flags 00 01 00. A write would panic the mock.
    let text = "> 10 FF 81 00 00 00 00\n< 10 FF 81 00 00 01 00\n";
    assert!(!ensure(text).unwrap());
}

#[test]
fn missing_wireless_bit_is_written_back_ored() {
    // Another flag (0x000004) is kept; only the WIRELESS bit is added.
    let text = "> 10 FF 81 00 00 00 00\n< 10 FF 81 00 00 00 04\n\
                > 10 FF 80 00 00 01 04\n< 10 FF 80 00 00 00 00\n";
    assert!(ensure(text).unwrap());
}

#[test]
fn notification_register_error_propagates() {
    let text = "> 10 FF 81 00 00 00 00\n< 10 FF 8F 81 00 02 00\n";
    let err = ensure(text).unwrap_err();
    assert!(matches!(err, Error::Register { code: 0x02 }), "{err:?}");
}
