#![allow(clippy::unwrap_used, reason = "a test helper fails like a test")]

//! The writes and the notifications below were NOT recorded from hardware: they are
//! built from Solaar's source. Only the two pairing-info reads and the name read are
//! frames seen on a real Bolt receiver (unit id replaced).

use hidpp::pairing::{self, Click, Failure, Found, Kind, Notice, Paired, Passkey};
use hidpp::{Channel, Error, MockLink, Report};
use std::time::{Duration, Instant};

const INFO_1: &str = "> 10 FF 83 B5 51 00 00\n\
    < 11 FF 83 B5 51 02 34 B0 12 34 56 78 01 00 02 0A 01 00 00 00\n";
const NAME_1: &str = "> 10 FF 83 B5 61 01 00\n\
    < 11 FF 83 B5 61 01 0C 4D 58 20 4D 61 73 74 65 72 20 33 53 00\n";
const ZERO6: &str = "00 00 00 00 00 00";

fn channel(trace: &str) -> Channel {
    let (r, w) = MockLink::from_trace(trace);
    Channel::new(r, w)
}

fn empty(slot: u8) -> String {
    format!(
        "> 10 FF 83 B5 {:02X} 00 00\n< 10 FF 8F 83 B5 08 00\n",
        0x50 + slot
    )
}

fn mx() -> Paired {
    Paired {
        slot: 1,
        unit_id: "12345678".into(),
        kind: Kind::Mouse,
        name: "MX Master 3S".into(),
        online: true,
    }
}

#[test]
fn receiver_id_is_the_hex_of_the_sixteen_bytes() {
    let t =
        "> 10 FF 83 FB 00 00 00\n< 11 FF 83 FB 00 01 02 03 04 05 06 07 08 09 0A 0B 0C 0D 0E FF\n";
    assert_eq!(
        pairing::receiver_id(&channel(t)).unwrap(),
        "000102030405060708090A0B0C0D0EFF"
    );
}

#[test]
fn paired_reads_info_then_name() {
    let got = pairing::paired(&channel(&format!("{INFO_1}{NAME_1}")), 1).unwrap();
    assert_eq!(got, Some(mx()));
}

#[test]
fn flag_0x40_means_offline_and_kind_is_the_low_nibble() {
    let t = "> 10 FF 83 B5 53 00 00\n\
        < 11 FF 83 B5 53 49 34 B0 AA BB CC DD 01 00 02 0A 01 00 00 00\n\
        > 10 FF 83 B5 63 01 00\n< 11 FF 83 B5 63 01 02 4B 31 00 00 00 00 00 00 00 00 00 00 00\n";
    let got = pairing::paired(&channel(t), 3).unwrap().unwrap();
    assert_eq!(
        (
            got.kind,
            got.online,
            got.unit_id.as_str(),
            got.name.as_str()
        ),
        (Kind::Touchpad, false, "AABBCCDD", "K1")
    );
}

#[test]
fn empty_slot_is_none_with_either_code() {
    assert_eq!(pairing::paired(&channel(&empty(6)), 6).unwrap(), None);
    let nine = "> 10 FF 83 B5 55 00 00\n< 10 FF 8F 83 B5 09 00\n";
    assert_eq!(pairing::paired(&channel(nine), 5).unwrap(), None);
}

#[test]
fn other_register_error_and_bad_slot_are_errors() {
    let t = "> 10 FF 83 B5 51 00 00\n< 10 FF 8F 83 B5 02 00\n";
    assert!(matches!(
        pairing::paired(&channel(t), 1),
        Err(Error::Register { code: 0x02 })
    ));
    // Nothing is scripted: a write would panic the mock.
    for slot in [0, 7] {
        assert!(matches!(
            pairing::paired(&channel(""), slot),
            Err(Error::Invalid(_))
        ));
    }
}

#[test]
fn unreadable_name_is_empty_but_failed_info_is_an_error() {
    let no_name = "> 10 FF 83 B5 61 01 00\n< 10 FF 8F 83 B5 02 00\n";
    let got = pairing::paired(&channel(&format!("{INFO_1}{no_name}")), 1).unwrap();
    assert_eq!(got.unwrap().name, "");
    // The name answer is for another selector.
    let wrong =
        "> 10 FF 83 B5 61 01 00\n< 11 FF 83 B5 61 02 02 41 42 00 00 00 00 00 00 00 00 00 00 00\n";
    let got = pairing::paired(&channel(&format!("{INFO_1}{wrong}")), 1).unwrap();
    assert_eq!(got.unwrap().name, "");
    // The link dies on the name read: not an empty name.
    let err = pairing::paired(&channel(&format!("{INFO_1}> 10 FF 83 B5 61 01 00\n")), 1);
    assert!(matches!(err, Err(Error::Disconnected)), "{err:?}");
}

#[test]
fn a_name_read_that_times_out_is_an_error() {
    // The later step keeps the link open, so the name read really times out.
    let t = format!("{INFO_1}> 10 FF 83 B5 61 01 00\n> 10 FF 81 00 00 00 00\n");
    let err = pairing::paired(&channel(&t), 1);
    assert!(matches!(err, Err(Error::Timeout)), "{err:?}");
}

fn name_reply(len: u8, bytes: &[u8]) -> String {
    let mut frame = vec![0x11, 0xFF, 0x83, 0xB5, 0x61, 0x01, len];
    frame.extend_from_slice(bytes);
    frame.resize(20, 0);
    let hex: Vec<_> = frame.iter().map(|b| format!("{b:02X}")).collect();
    format!("> 10 FF 83 B5 61 01 00\n< {}\n", hex.join(" "))
}

fn name_of(len: u8, bytes: &[u8]) -> String {
    let t = format!("{INFO_1}{}", name_reply(len, bytes));
    pairing::paired(&channel(&t), 1).unwrap().unwrap().name
}

#[test]
fn control_characters_are_dropped_from_names() {
    assert_eq!(name_of(8, b"MX\0 Ke\x07y"), "MX Key");
    assert_eq!(
        pairing::decode(&long(0x4F, 0x02, &[1, 1, 4, b'K', 0, b'e', b'\n'])),
        Some(Notice::Name {
            counter: 0x0102,
            name: "Ke".into()
        })
    );
}

#[test]
fn a_long_name_is_cut_to_what_fits_and_bad_bytes_are_replaced() {
    assert_eq!(name_of(14, &[b'A'; 13]), "A".repeat(13));
    assert_eq!(name_of(0xFF, &[b'B'; 13]), "B".repeat(13));
    // The cut falls inside a two-byte character: no replacement character at the end.
    let mut cut = vec![b'a'; 12];
    cut.extend_from_slice("\u{e9}".as_bytes());
    assert_eq!(name_of(14, &cut), "a".repeat(12));
    assert_eq!(name_of(2, &[0xFF, 0xFE]), "\u{FFFD}\u{FFFD}");
}

#[test]
fn another_slots_late_answer_is_not_taken_for_ours() {
    // A stale answer for slot 2 arrives before the one for slot 1.
    let stale = "< 11 FF 83 B5 52 02 34 B0 AA BB CC DD 01 00 02 0A 01 00 00 00\n";
    let t = INFO_1.replace("< 11", &format!("{stale}< 11"));
    assert_eq!(
        pairing::paired(&channel(&format!("{t}{NAME_1}")), 1).unwrap(),
        Some(mx())
    );
    let stale_name = "< 11 FF 83 B5 62 01 02 5A 5A 00 00 00 00 00 00 00 00 00 00 00\n";
    let t = NAME_1.replace("< 11", &format!("{stale_name}< 11"));
    assert_eq!(
        pairing::paired(&channel(&format!("{INFO_1}{t}")), 1).unwrap(),
        Some(mx())
    );
}

#[test]
fn a_short_answer_to_a_long_read_is_malformed() {
    let t = "> 10 FF 83 B5 51 00 00\n< 10 FF 83 B5 51 02 34\n";
    let err = pairing::paired(&channel(t), 1);
    assert!(matches!(err, Err(Error::Malformed(_))), "{err:?}");
}

#[test]
fn kinds_of_other_devices() {
    for (flags, kind) in [
        (0x03, Kind::Numpad),
        (0x08, Kind::Trackball),
        (0x09, Kind::Touchpad),
        (0x0F, Kind::Other),
        (0x00, Kind::Other),
    ] {
        let t = format!(
            "> 10 FF 83 B5 51 00 00\n< 11 FF 83 B5 51 {flags:02X} 34 B0 12 34 56 78 00 00 00 00 00 00 00 00\n\
             > 10 FF 83 B5 61 01 00\n< 10 FF 8F 83 B5 02 00\n"
        );
        assert_eq!(
            pairing::paired(&channel(&t), 1).unwrap().unwrap().kind,
            kind
        );
    }
}

#[test]
fn list_skips_empty_slots() {
    let mut t = format!("{INFO_1}{NAME_1}");
    for slot in 2..=6 {
        t += &empty(slot);
    }
    assert_eq!(pairing::list(&channel(&t)).unwrap(), [mx()]);
}

#[test]
fn list_stops_at_an_error_that_is_not_an_empty_slot() {
    let t = format!("{INFO_1}{NAME_1}> 10 FF 83 B5 52 00 00\n< 10 FF 8F 83 B5 02 00\n");
    // Slot 3 is not scripted: reading on would panic the mock.
    assert!(matches!(
        pairing::list(&channel(&t)),
        Err(Error::Register { code: 0x02 })
    ));
}

#[test]
fn start_discovery_sets_both_flags_first_keeping_the_others() {
    let t = "> 10 FF 81 00 00 00 00\n< 10 FF 81 00 00 00 04\n\
        > 10 FF 80 00 00 09 04\n< 10 FF 80 00 00 00 00\n\
        > 10 FF 80 C0 1E 01 00\n< 10 FF 80 C0 00 00 00\n";
    pairing::start_discovery(&channel(t), 30).unwrap();
}

#[test]
fn start_discovery_does_not_rewrite_flags_already_set() {
    let t = "> 10 FF 81 00 00 00 00\n< 10 FF 81 00 00 09 00\n\
        > 10 FF 80 C0 05 01 00\n< 10 FF 80 C0 00 00 00\n";
    pairing::start_discovery(&channel(t), 5).unwrap();
}

fn found(kind: Kind) -> Found {
    Found {
        address: [1, 2, 3, 4, 5, 6],
        kind,
        authentication: 0x05,
        name: "Keys".into(),
    }
}

#[test]
fn pair_uses_a_long_write_with_the_entropy_of_the_kind() {
    let ack = "< 10 FF 82 C1 00 00 00\n";
    let mouse = format!("> 11 FF 82 C1 01 00 01 02 03 04 05 06 05 0A 00 00 00 00 00 00\n{ack}");
    pairing::pair(&channel(&mouse), &found(Kind::Mouse)).unwrap();
    let kbd = format!("> 11 FF 82 C1 01 00 01 02 03 04 05 06 05 14 00 00 00 00 00 00\n{ack}");
    pairing::pair(&channel(&kbd), &found(Kind::Keyboard)).unwrap();
    for kind in [Kind::Trackball, Kind::Numpad, Kind::Touchpad, Kind::Other] {
        pairing::pair(&channel(&mouse), &found(kind)).unwrap();
    }
}

/// With no deadline worth speaking of.
fn unpair(ch: &Channel, slot: u8, unit_id: &str) -> hidpp::Result<()> {
    pairing::unpair_before(
        ch,
        slot,
        unit_id,
        Instant::now() + Duration::from_secs(3600),
    )
}

#[test]
fn unpair_reads_again_then_writes_slot_only() {
    let t = format!(
        "{INFO_1}> 11 FF 82 C1 03 01 {ZERO6} 00 00 00 00 00 00 00 00\n< 10 FF 82 C1 00 00 00\n"
    );
    unpair(&channel(&t), 1, "12345678").unwrap();
}

#[test]
fn cancel_nowait_writes_and_waits_for_no_answer() {
    // No answer in the script: a wait would run into the timeout.
    let both =
        format!("> 11 FF 82 C1 02 00 {ZERO6} 00 14 00 00 00 00 00 00\n> 10 FF 80 C0 1E 02 00\n");
    let begin = Instant::now();
    pairing::cancel_nowait(&channel(&both), true).unwrap();
    pairing::cancel_nowait(&channel("> 10 FF 80 C0 1E 02 00\n"), false).unwrap();
    assert!(begin.elapsed() < Duration::from_millis(500));
}

#[test]
fn unpair_after_its_deadline_writes_nothing() {
    // The slot is read; the script has no write step: one would panic the mock.
    let err = pairing::unpair_before(&channel(INFO_1), 1, "12345678", Instant::now()).unwrap_err();
    assert!(matches!(err, Error::Invalid(_)), "{err:?}");
    let t = format!(
        "{INFO_1}> 11 FF 82 C1 03 01 {ZERO6} 00 00 00 00 00 00 00 00\n< 10 FF 82 C1 00 00 00\n"
    );
    let later = Instant::now() + Duration::from_secs(60);
    pairing::unpair_before(&channel(&t), 1, "12345678", later).unwrap();
}

#[test]
fn unpair_refuses_a_changed_or_empty_slot_and_writes_nothing() {
    // The script has no write step: one would panic the mock.
    let err = unpair(&channel(INFO_1), 1, "AABBCCDD").unwrap_err();
    assert!(matches!(err, Error::Invalid(_)), "{err:?}");
    let err = unpair(&channel(&empty(2)), 2, "12345678").unwrap_err();
    assert!(matches!(err, Error::Invalid(_)), "{err:?}");
    let err = unpair(&channel(""), 9, "12345678").unwrap_err();
    assert!(matches!(err, Error::Invalid(_)), "{err:?}");
}

#[test]
fn unpair_write_is_not_retried() {
    // The receiver refuses the write. A second write would hit the later step and
    // panic the mock.
    let t = format!(
        "{INFO_1}> 11 FF 82 C1 03 01 {ZERO6} 00 00 00 00 00 00 00 00\n< 10 FF 8F 82 C1 07 00\n\
         > 10 FF 81 00 00 00 00\n"
    );
    let err = unpair(&channel(&t), 1, "12345678").unwrap_err();
    assert!(matches!(err, Error::Register { code: 0x07 }), "{err:?}");
}

fn long(sub_id: u8, address: u8, params: &[u8]) -> Report {
    Report::new_long(0xFF, sub_id, address, params)
}

fn short(sub_id: u8, address: u8, params: &[u8]) -> Report {
    Report::new_short(0xFF, sub_id, address, params)
}

#[test]
fn discovery_status() {
    let open = Notice::Discovery {
        open: true,
        error: None,
    };
    assert_eq!(pairing::decode(&short(0x53, 0x00, &[0])), Some(open));
    let timeout = Notice::Discovery {
        open: false,
        error: Some(Failure::Timeout),
    };
    assert_eq!(pairing::decode(&short(0x53, 0x01, &[1])), Some(timeout));
    let failed = Notice::Discovery {
        open: false,
        error: Some(Failure::Failed),
    };
    assert_eq!(pairing::decode(&short(0x53, 0x01, &[2])), Some(failed));
    let other = Notice::Discovery {
        open: false,
        error: Some(Failure::Other(9)),
    };
    assert_eq!(pairing::decode(&short(0x53, 0x01, &[9])), Some(other));
}

fn address_frame(counter: u16) -> Report {
    let [lo, hi] = counter.to_le_bytes();
    let mut p = [0u8; 16];
    p[0] = hi;
    p[3] = 0x01;
    p[6..12].copy_from_slice(&[0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6]);
    p[14] = 0x01;
    long(0x4F, lo, &p)
}

#[test]
fn device_found_address_frame() {
    assert_eq!(
        pairing::decode(&address_frame(0x0102)),
        Some(Notice::Address {
            counter: 0x0102,
            kind: Kind::Keyboard,
            address: [0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6],
            authentication: 1,
        })
    );
}

#[test]
fn device_found_name_frame() {
    let name = long(0x4F, 0x02, &[0x01, 0x01, 0x04, b'K', b'e', b'y', b's']);
    assert_eq!(
        pairing::decode(&name),
        Some(Notice::Name {
            counter: 0x0102,
            name: "Keys".into()
        })
    );
    let mut long_name = vec![0x01, 0x01, 14];
    long_name.extend_from_slice(&[b'A'; 13]);
    assert_eq!(
        pairing::decode(&long(0x4F, 0x02, &long_name)),
        Some(Notice::Name {
            counter: 0x0102,
            name: "A".repeat(13)
        })
    );
    assert_eq!(
        pairing::decode(&long(0x4F, 0x02, &[1, 1, 2, 0xFF, 0xFE])),
        Some(Notice::Name {
            counter: 0x0102,
            name: "\u{FFFD}\u{FFFD}".into()
        })
    );
}

#[test]
fn device_found_junk_is_ignored() {
    // Unknown part, short report.
    assert_eq!(
        pairing::decode(&long(0x4F, 0x02, &[1, 2, 2, b'A', b'B'])),
        None
    );
    assert_eq!(pairing::decode(&short(0x4F, 0x02, &[1, 0, 0])), None);
}

#[test]
fn pairing_status() {
    let open = Notice::Pairing {
        open: true,
        slot: None,
        error: None,
    };
    assert_eq!(pairing::decode(&long(0x54, 0x00, &[0])), Some(open));
    let mut p = [0u8; 16];
    p[7] = 3;
    let done = Notice::Pairing {
        open: false,
        slot: Some(3),
        error: None,
    };
    assert_eq!(pairing::decode(&long(0x54, 0x02, &p)), Some(done));
    let failed = Notice::Pairing {
        open: false,
        slot: None,
        error: Some(Failure::Failed),
    };
    assert_eq!(
        pairing::decode(&long(0x54, 0x02, &[2, 0, 0, 0, 0, 0, 0, 3])),
        Some(failed)
    );
    let timeout = Notice::Pairing {
        open: false,
        slot: None,
        error: Some(Failure::Timeout),
    };
    assert_eq!(pairing::decode(&short(0x54, 0x01, &[1])), Some(timeout));
}

#[test]
fn pairing_success_with_an_unusable_slot_is_a_close_without_slot() {
    let closed = Some(Notice::Pairing {
        open: false,
        slot: None,
        error: None,
    });
    for slot in [0, 7, 0xFF] {
        let mut p = [0u8; 16];
        p[7] = slot;
        assert_eq!(pairing::decode(&long(0x54, 0x02, &p)), closed);
    }
    assert_eq!(pairing::decode(&short(0x54, 0x02, &[0])), closed);
}

#[test]
fn passkey_request_and_key() {
    assert_eq!(
        pairing::decode(&long(0x4D, 0x00, b"000682")),
        Some(Notice::Passkey("000682".into()))
    );
    assert_eq!(pairing::decode(&long(0x4E, 0x00, &[])), Some(Notice::Key));
    // Not digits, or a short report.
    assert_eq!(pairing::decode(&long(0x4D, 0x00, b"00x682")), None);
    assert_eq!(pairing::decode(&long(0x4D, 0x00, &[0xFF; 6])), None);
    assert_eq!(pairing::decode(&short(0x4D, 0x00, b"000")), None);
}

#[test]
fn other_reports_and_indexes_are_not_notices() {
    let wrong_index = Report::new_long(0x01, 0x4D, 0x00, b"000682");
    assert_eq!(pairing::decode(&wrong_index), None);
    assert_eq!(pairing::decode(&short(0x41, 0x04, &[0])), None);
    assert_eq!(pairing::decode(&long(0x0D, 0x00, &[])), None);
}

#[test]
fn passkey_as_clicks() {
    let r = Click::Right;
    let l = Click::Left;
    assert_eq!(
        Passkey::new(0, "000682"),
        Some(Passkey::Clicks(vec![r, l, r, l, r, l, r, l, r, l]))
    );
    assert_eq!(Passkey::new(0, "1023"), Some(Passkey::Clicks(vec![r; 10])));
    assert_eq!(
        Passkey::new(0, "000000"),
        Some(Passkey::Clicks(vec![l; 10]))
    );
    assert_eq!(Passkey::new(0, "1024"), None);
    assert_eq!(Passkey::new(0, "999999"), None);
    assert_eq!(Passkey::new(0, "12a"), None);
    assert_eq!(Passkey::new(0, "+12"), None);
    assert_eq!(Passkey::new(0, ""), None);
}

#[test]
fn passkey_as_digits() {
    assert_eq!(
        Passkey::new(1, "999999"),
        Some(Passkey::Digits("999999".into()))
    );
    assert_eq!(
        Passkey::new(5, "123456"),
        Some(Passkey::Digits("123456".into()))
    );
    assert_eq!(Passkey::new(1, "12a456"), None);
    assert_eq!(Passkey::new(1, ""), None);
}

#[test]
fn debug_hides_addresses_passkeys_and_unit_ids() {
    let shown = [
        format!("{:?}", found(Kind::Mouse)),
        format!("{:?}", pairing::decode(&address_frame(1)).unwrap()),
        format!("{:?}", pairing::decode(&long(0x4D, 0, b"000682")).unwrap()),
        format!("{:?}", Passkey::new(1, "000682").unwrap()),
        format!("{:?}", Passkey::new(0, "682").unwrap()),
        format!("{:?}", mx()),
    ]
    .join("\n");
    for secret in ["000682", "161, 162", "A1", "12345678", "[1, 2, 3, 4, 5, 6]"] {
        assert!(!shown.contains(secret), "{secret} in {shown}");
    }
    assert!(shown.contains("MX Master 3S"));
}
