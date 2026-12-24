//! Bolt receiver: which of its six slots hold a paired device.

use crate::device::ping;
use crate::{Channel, DEFAULT_TIMEOUT, Error, Report, Result};
use std::time::Duration;

/// Logitech Bolt receiver USB product id.
pub const BOLT_PRODUCT_ID: u16 = 0xC548;
/// Device indexes `1..=MAX_SLOTS` address the paired devices.
pub const MAX_SLOTS: u8 = 6;
/// An idle (sleeping) mouse was measured answering its first ping after about
/// 500 ms, so a shorter timeout would report it offline.
pub const PING_TIMEOUT: Duration = Duration::from_millis(1000);

/// HID++ 1.0 error: nothing is known in this slot.
pub(crate) const ERR_UNKNOWN_DEVICE: u8 = 0x08;
/// HID++ 1.0 error the Bolt receiver gives for a slot with no pairing.
pub(crate) const ERR_RESOURCE_ERROR: u8 = 0x09;

/// Device index of the receiver itself.
pub(crate) const RECEIVER_INDEX: u8 = 0xFF;
/// HID++ 1.0 sub ids: write and read a register.
pub(crate) const SET_REGISTER: u8 = 0x80;
const GET_REGISTER: u8 = 0x81;
/// Register 0x00: notification flags, 3 bytes big-endian.
const REG_NOTIFICATIONS: u8 = 0x00;
/// Notification flag: report devices going on/off-line (the 0x41 notifications).
const NOTIFY_WIRELESS: u32 = 0x00_01_00;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Online {
        index: u8,
        protocol: (u8, u8),
    },
    Offline {
        index: u8,
    },
    /// The ping timed out: the device may only be busy, so worth asking again.
    Silent {
        index: u8,
    },
}

/// Ping slots `1..=6` and list the paired ones.
///
/// Mapping, from a real Bolt receiver (4 devices paired per Solaar, 6 slots;
/// the first one on, the next three away; the last two empty):
/// - reply: `Online`;
/// - `Register` `0x04` CONNECTION_REQUEST_FAILED (slots 2-4): paired but
///   absent, `Offline`;
/// - `Register` `0x09` RESOURCE_ERROR (slots 5-6) and `0x08` UNKNOWN_DEVICE:
///   empty slot, skipped;
/// - timeout: `Silent` (a busy device looks the same as a sleeping one);
/// - any other `Register` code, a malformed ping reply or a `Feature` error:
///   `Offline`;
/// - `Disconnected`, `Io` and the rest propagate: a dead receiver is not six
///   offline slots.
pub fn scan(channel: &Channel, ping_timeout: Duration) -> Result<Vec<Slot>> {
    let mut slots = Vec::new();
    for index in 1..=MAX_SLOTS {
        match ping(channel, index, ping_timeout) {
            Ok(protocol) => slots.push(Slot::Online { index, protocol }),
            Err(Error::Register {
                code: ERR_UNKNOWN_DEVICE | ERR_RESOURCE_ERROR,
            }) => {}
            Err(Error::Timeout) => slots.push(Slot::Silent { index }),
            Err(Error::Register { .. } | Error::Malformed(_) | Error::Feature { .. }) => {
                slots.push(Slot::Offline { index });
            }
            Err(e) => return Err(e),
        }
    }
    Ok(slots)
}

/// Makes the receiver send connection (0x41) notifications: sets the WIRELESS flag in
/// the notification register, leaving every other flag as read. Without it a receiver
/// that nobody else configured reports no device going on or off line.
/// Returns whether a write was needed. Register access follows Solaar hidpp10.py
/// (GPL-2.0-or-later).
pub fn ensure_wireless_notifications(channel: &Channel) -> Result<bool> {
    ensure_notification_flags(channel, NOTIFY_WIRELESS)
}

/// Sets `wanted` in the notification register, keeping the other flags; writes only
/// if a bit was missing. Returns whether it wrote.
pub(crate) fn ensure_notification_flags(channel: &Channel, wanted: u32) -> Result<bool> {
    let get = Report::new_short(RECEIVER_INDEX, GET_REGISTER, REG_NOTIFICATIONS, &[]);
    let p = channel.request(get, DEFAULT_TIMEOUT)?.params;
    let flags = u32::from_be_bytes([0, p[0], p[1], p[2]]);
    if flags & wanted == wanted {
        return Ok(false);
    }
    let [_, b0, b1, b2] = (flags | wanted).to_be_bytes();
    let set = Report::new_short(
        RECEIVER_INDEX,
        SET_REGISTER,
        REG_NOTIFICATIONS,
        &[b0, b1, b2],
    );
    channel.request(set, DEFAULT_TIMEOUT)?;
    Ok(true)
}
