//! Bolt pairing: the receiver's pairing registers, device discovery and the
//! notifications they raise. Pure functions on a `Channel`; the session logic is
//! the caller's.
//!
//! Registers, frames and notification layouts follow Solaar `receiver.py`,
//! `notifications.py` and `solaar/ui/pair_window.py` (GPL-2.0-or-later). The reads
//! were checked on a real receiver; the writes and the notifications were not.

use crate::features::fw::hex;
use crate::receiver::{
    ERR_RESOURCE_ERROR, ERR_UNKNOWN_DEVICE, MAX_SLOTS, RECEIVER_INDEX, SET_REGISTER,
    ensure_notification_flags,
};
use crate::{Channel, DEFAULT_TIMEOUT, Error, Report, Result};
use std::fmt;
use std::time::{Duration, Instant};

/// A deadline that is never reached.
const NO_DEADLINE: Duration = Duration::from_secs(24 * 3600);

/// HID++ 1.0 sub ids: write and read a long register.
const SET_LONG_REGISTER: u8 = 0x82;
const GET_LONG_REGISTER: u8 = 0x83;
const REG_RECEIVER_INFO: u8 = 0xB5;
const REG_UNIQUE_ID: u8 = 0xFB;
const REG_DISCOVERY: u8 = 0xC0;
const REG_PAIRING: u8 = 0xC1;
/// Info register selectors: `0x50 + slot` pairing info, `0x60 + slot` name (part 1).
const INFO_PAIRING: u8 = 0x50;
const INFO_NAME: u8 = 0x60;
const NAME_PART: u8 = 0x01;
/// Pairing info flags: low nibble is the kind, bit 6 means not connected.
const KIND_MASK: u8 = 0x0F;
const NOT_CONNECTED: u8 = 0x40;
const UNIT_ID: std::ops::Range<usize> = 4..8;
/// A name starts after its 3 header bytes; at most 13 fit a long report.
const NAME_START: usize = 3;
const NAME_MAX: usize = 16 - NAME_START;
/// Notification flags to set before a discovery: WIRELESS and SOFTWARE_PRESENT.
const NOTIFY_PAIRING: u32 = 0x00_01_00 | 0x00_08_00;
const DISCOVERY_START: u8 = 0x01;
const DISCOVERY_CANCEL: u8 = 0x02;
/// Solaar sends its default timeout on a cancel too.
const DISCOVERY_CANCEL_SECONDS: u8 = 30;
const PAIR: u8 = 0x01;
const PAIR_CANCEL: u8 = 0x02;
const UNPAIR: u8 = 0x03;
const ENTROPY_KEYBOARD: u8 = 20;
const ENTROPY_OTHER: u8 = 10;
/// Notification sub ids.
const N_PASSKEY_REQUEST: u8 = 0x4D;
const N_PASSKEY_KEY: u8 = 0x4E;
const N_DEVICE_FOUND: u8 = 0x4F;
const N_DISCOVERY_STATUS: u8 = 0x53;
const N_PAIRING_STATUS: u8 = 0x54;
/// `0x4F` parts: address data and name.
const PART_ADDRESS: u8 = 0;
const PART_NAME: u8 = 1;
/// `0x54` address: lock open; paired.
const STATUS_OPEN: u8 = 0;
const STATUS_PAIRED: u8 = 2;
const PASSKEY_DIGITS: usize = 6;
/// `authentication` bit 0: the passkey is typed as digits, else clicked.
const AUTH_DIGITS: u8 = 0x01;
const CLICK_BITS: u32 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Keyboard,
    Mouse,
    Numpad,
    Trackball,
    Touchpad,
    Other,
}

impl Kind {
    fn from_code(code: u8) -> Kind {
        match code {
            1 => Kind::Keyboard,
            2 => Kind::Mouse,
            3 => Kind::Numpad,
            8 => Kind::Trackball,
            9 => Kind::Touchpad,
            _ => Kind::Other,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Paired {
    pub slot: u8,
    /// As `fw::identity` gives it: uppercase hex.
    pub unit_id: String,
    pub kind: Kind,
    pub name: String,
    pub online: bool,
}

impl fmt::Debug for Paired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Paired")
            .field("slot", &self.slot)
            .field("kind", &self.kind)
            .field("name", &self.name)
            .field("online", &self.online)
            .finish_non_exhaustive()
    }
}

/// A device that answered a discovery.
#[derive(Clone, PartialEq, Eq)]
pub struct Found {
    pub address: [u8; 6],
    pub kind: Kind,
    pub authentication: u8,
    pub name: String,
}

impl fmt::Debug for Found {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Found")
            .field("kind", &self.kind)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

fn check_slot(slot: u8) -> Result<()> {
    if (1..=MAX_SLOTS).contains(&slot) {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "slot {slot} is not in 1..={MAX_SLOTS}"
        )))
    }
}

/// Long answer to a read of `register`, selected by `params`.
fn read(ch: &Channel, register: u8, params: &[u8]) -> Result<[u8; 16]> {
    let req = Report::new_short(RECEIVER_INDEX, GET_LONG_REGISTER, register, params);
    let reply = ch.request(req, DEFAULT_TIMEOUT)?;
    if !reply.long {
        return Err(Error::Malformed(format!(
            "short answer to a read of register {register:02x}"
        )));
    }
    Ok(reply.params)
}

fn pairing_report(params: &[u8]) -> Report {
    Report::new_long(RECEIVER_INDEX, SET_LONG_REGISTER, REG_PAIRING, params)
}

fn discovery_report(seconds: u8, action: u8) -> Report {
    Report::new_short(
        RECEIVER_INDEX,
        SET_REGISTER,
        REG_DISCOVERY,
        &[seconds, action],
    )
}

fn write_pairing(ch: &Channel, params: &[u8]) -> Result<()> {
    ch.request(pairing_report(params), DEFAULT_TIMEOUT)
        .map(drop)
}

fn write_discovery(ch: &Channel, seconds: u8, action: u8) -> Result<()> {
    ch.request(discovery_report(seconds, action), DEFAULT_TIMEOUT)
        .map(drop)
}

/// Identifies one receiver; shown to nobody.
pub fn receiver_id(ch: &Channel) -> Result<String> {
    Ok(hex(&read(ch, REG_UNIQUE_ID, &[])?))
}

struct Info {
    kind: Kind,
    online: bool,
    unit_id: String,
}

/// `None` for an empty slot.
fn read_info(ch: &Channel, slot: u8) -> Result<Option<Info>> {
    check_slot(slot)?;
    let p = match read(ch, REG_RECEIVER_INFO, &[INFO_PAIRING + slot]) {
        Ok(p) => p,
        Err(Error::Register {
            code: ERR_UNKNOWN_DEVICE | ERR_RESOURCE_ERROR,
        }) => return Ok(None),
        Err(e) => return Err(e),
    };
    if p[0] != INFO_PAIRING + slot {
        return Err(Error::Malformed(format!(
            "pairing info of slot {slot} answers {:02x}",
            p[0]
        )));
    }
    Ok(Some(Info {
        kind: Kind::from_code(p[1] & KIND_MASK),
        online: p[1] & NOT_CONNECTED == 0,
        unit_id: hex(&p[UNIT_ID]),
    }))
}

/// Name at `p[2]` (length) and `p[3..]`, as in the name register and the 0x4F
/// notification. A length past the frame is cut to what fits (a character split by the
/// cut is dropped); bad bytes become replacement characters.
fn parse_name(p: &[u8; 16]) -> String {
    let len = usize::from(p[2]);
    let name = String::from_utf8_lossy(&p[NAME_START..NAME_START + len.min(NAME_MAX)]);
    if len > NAME_MAX {
        name.trim_end_matches('\u{FFFD}').to_string()
    } else {
        name.into_owned()
    }
}

/// A protocol error or a name that is not ours reads as empty; a timeout or a dead
/// link is an error, so a late answer is not mistaken for the next read's.
fn read_name(ch: &Channel, slot: u8) -> Result<String> {
    match read(ch, REG_RECEIVER_INFO, &[INFO_NAME + slot, NAME_PART]) {
        Ok(p) if p[0] == INFO_NAME + slot && p[1] == NAME_PART => Ok(parse_name(&p)),
        Ok(_) | Err(Error::Register { .. } | Error::Malformed(_)) => Ok(String::new()),
        Err(e) => Err(e),
    }
}

/// `None`: the slot is empty.
pub fn paired(ch: &Channel, slot: u8) -> Result<Option<Paired>> {
    let Some(info) = read_info(ch, slot)? else {
        return Ok(None);
    };
    Ok(Some(Paired {
        slot,
        unit_id: info.unit_id,
        kind: info.kind,
        name: read_name(ch, slot)?,
        online: info.online,
    }))
}

/// Slots `1..=6`; stops at the first error that is not an empty slot.
pub fn list(ch: &Channel) -> Result<Vec<Paired>> {
    (1..=MAX_SLOTS)
        .filter_map(|slot| paired(ch, slot).transpose())
        .collect()
}

/// Opens a discovery for `seconds`. The receiver only reports it with the two
/// notification flags set, so they are set first.
pub fn start_discovery(ch: &Channel, seconds: u8) -> Result<()> {
    ensure_notification_flags(ch, NOTIFY_PAIRING)?;
    write_discovery(ch, seconds, DISCOVERY_START)
}

pub fn cancel_discovery(ch: &Channel) -> Result<()> {
    write_discovery(ch, DISCOVERY_CANCEL_SECONDS, DISCOVERY_CANCEL)
}

/// Pairs `found` in any free slot. An error, a timeout included, does not mean nothing
/// happened: the caller reads the list again.
pub fn pair(ch: &Channel, found: &Found) -> Result<()> {
    let entropy = if found.kind == Kind::Keyboard {
        ENTROPY_KEYBOARD
    } else {
        ENTROPY_OTHER
    };
    let mut params = vec![PAIR, 0];
    params.extend_from_slice(&found.address);
    params.extend_from_slice(&[found.authentication, entropy]);
    write_pairing(ch, &params)
}

fn cancel_pairing_params() -> Vec<u8> {
    let mut params = vec![PAIR_CANCEL, 0];
    params.extend_from_slice(&[0; 6]);
    params.extend_from_slice(&[0, ENTROPY_KEYBOARD]);
    params
}

pub fn cancel_pairing(ch: &Channel) -> Result<()> {
    write_pairing(ch, &cancel_pairing_params())
}

/// Writes what `cancel_pairing` and `cancel_discovery` write, without waiting for an answer:
/// for the stop, which cannot spare the time an answer may take.
pub fn cancel_nowait(ch: &Channel, pairing: bool) -> Result<()> {
    if pairing {
        ch.send(pairing_report(&cancel_pairing_params()))?;
    }
    ch.send(discovery_report(DISCOVERY_CANCEL_SECONDS, DISCOVERY_CANCEL))
}

/// Unpairs `slot` only if it still holds `unit_id`: the slot is read right before the
/// write and a mismatch or an empty slot is `Error::Invalid` with nothing written.
/// The write is not retried; after an error, a timeout included, the caller reads the
/// list again to see whether the slot is gone.
pub fn unpair(ch: &Channel, slot: u8, unit_id: &str) -> Result<()> {
    unpair_before(ch, slot, unit_id, Instant::now() + NO_DEADLINE)
}

/// Like `unpair`, but a caller that gave up at `deadline` gets `Error::Invalid` instead of
/// the write, which comes after the read of the slot.
pub fn unpair_before(ch: &Channel, slot: u8, unit_id: &str, deadline: Instant) -> Result<()> {
    match read_info(ch, slot)? {
        Some(info) if info.unit_id.eq_ignore_ascii_case(unit_id) => {
            if Instant::now() >= deadline {
                return Err(Error::Invalid("too late: nothing was written".into()));
            }
            write_pairing(ch, &[UNPAIR, slot])
        }
        Some(_) => Err(Error::Invalid(format!("slot {slot} holds another device"))),
        None => Err(Error::Invalid(format!("slot {slot} is empty"))),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Timeout,
    Failed,
    Other(u8),
}

fn failure(code: u8) -> Option<Failure> {
    match code {
        0 => None,
        1 => Some(Failure::Timeout),
        2 => Some(Failure::Failed),
        other => Some(Failure::Other(other)),
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum Notice {
    Discovery {
        open: bool,
        error: Option<Failure>,
    },
    /// Address part of a found device; the counter ties it to its name part.
    Address {
        counter: u16,
        kind: Kind,
        address: [u8; 6],
        authentication: u8,
    },
    Name {
        counter: u16,
        name: String,
    },
    Pairing {
        open: bool,
        slot: Option<u8>,
        error: Option<Failure>,
    },
    Passkey(String),
    /// A key of the passkey was pressed on the new device.
    Key,
}

impl fmt::Debug for Notice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Notice::Discovery { open, error } => f
                .debug_struct("Discovery")
                .field("open", open)
                .field("error", error)
                .finish(),
            Notice::Address { counter, kind, .. } => f
                .debug_struct("Address")
                .field("counter", counter)
                .field("kind", kind)
                .finish_non_exhaustive(),
            Notice::Name { counter, name } => f
                .debug_struct("Name")
                .field("counter", counter)
                .field("name", name)
                .finish(),
            Notice::Pairing { open, slot, error } => f
                .debug_struct("Pairing")
                .field("open", open)
                .field("slot", slot)
                .field("error", error)
                .finish(),
            Notice::Passkey(_) => f.write_str("Passkey(..)"),
            Notice::Key => f.write_str("Key"),
        }
    }
}

fn found_part(r: &Report) -> Option<Notice> {
    let p = &r.params;
    let counter = u16::from(r.address) | u16::from(p[0]) << 8;
    match p[1] {
        PART_ADDRESS => Some(Notice::Address {
            counter,
            kind: Kind::from_code(p[3]),
            address: p[6..12].try_into().ok()?,
            authentication: p[14],
        }),
        PART_NAME => Some(Notice::Name {
            counter,
            name: parse_name(p),
        }),
        _ => None,
    }
}

fn pairing_status(r: &Report) -> Notice {
    let error = failure(r.params[0]);
    // The slot is in the long report only; one out of range is a close without slot,
    // so the session ends and the caller reads the list again.
    let slot = (r.address == STATUS_PAIRED && error.is_none() && r.long)
        .then_some(r.params[7])
        .filter(|&slot| check_slot(slot).is_ok());
    Notice::Pairing {
        open: r.address == STATUS_OPEN,
        slot,
        error,
    }
}

/// `None` for anything that is not a well-formed pairing notification.
pub fn decode(r: &Report) -> Option<Notice> {
    if r.device != RECEIVER_INDEX {
        return None;
    }
    match r.sub_id {
        N_DISCOVERY_STATUS => Some(Notice::Discovery {
            open: r.address == STATUS_OPEN,
            error: failure(r.params[0]),
        }),
        N_DEVICE_FOUND if r.long => found_part(r),
        N_PAIRING_STATUS => Some(pairing_status(r)),
        N_PASSKEY_REQUEST if r.long => {
            let digits = &r.params[..PASSKEY_DIGITS];
            digits
                .iter()
                .all(u8::is_ascii_digit)
                .then(|| Notice::Passkey(digits.iter().map(|&b| char::from(b)).collect()))
        }
        N_PASSKEY_KEY => Some(Notice::Key),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    Left,
    Right,
}

/// What the user does on the new device. Not shown by `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub enum Passkey {
    Digits(String),
    /// Ten clicks, then both buttons together.
    Clicks(Vec<Click>),
}

impl fmt::Debug for Passkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Passkey::Digits(_) => "Passkey::Digits(..)",
            Passkey::Clicks(_) => "Passkey::Clicks(..)",
        })
    }
}

impl Passkey {
    /// `None` if `passkey` is not a number, or as clicks does not fit 10 bits.
    pub fn new(authentication: u8, passkey: &str) -> Option<Passkey> {
        if passkey.is_empty() || !passkey.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if authentication & AUTH_DIGITS != 0 {
            return Some(Passkey::Digits(passkey.to_string()));
        }
        let n: u32 = passkey.parse().ok().filter(|&n| n < 1 << CLICK_BITS)?;
        let click = |bit: u32| {
            if n >> bit & 1 == 1 {
                Click::Right
            } else {
                Click::Left
            }
        };
        Some(Passkey::Clicks((0..CLICK_BITS).rev().map(click).collect()))
    }
}
