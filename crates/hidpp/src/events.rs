//! Unsolicited notifications: reconnects, battery changes, diverted buttons, raw XY and thumb wheel.
//!
//! The HID++ 1.0 connection notification follows Solaar `notifications.py`
//! `_process_hidpp10_notification` (GPL-2.0-or-later); the feature events follow its
//! WIRELESS_DEVICE_STATUS and UNIFIED_BATTERY branches.

use crate::Report;
use crate::device::Device;
use crate::features::battery::{self, Battery};
use crate::features::{REPROG_CONTROLS_V4, THUMB_WHEEL, UNIFIED_BATTERY, WIRELESS_DEVICE_STATUS};

/// HID++ 1.0 sub id of a device connection notification.
const SUB_ID_CONNECTION: u8 = 0x41;
/// HID++ 1.0 sub id of the news that a device was unpaired, with this address.
const SUB_ID_UNPAIRED: u8 = 0x40;
const ADDRESS_UNPAIRED: u8 = 0x02;
/// Device index of the receiver itself.
const RECEIVER_INDEX: u8 = 0xFF;
/// Connection flags bit 6: the link is down.
const LINK_DOWN: u8 = 0x40;
/// Low nibble of the address: a non-zero sw_id means the report answers another program.
const SW_ID_MASK: u8 = 0x0F;
/// REPROG_CONTROLS_V4 event functions (`address >> 4`).
const REPROG_FN_BUTTONS: u8 = 0;
const REPROG_FN_RAW_XY: u8 = 1;
/// THUMB_WHEEL status event function; a status at or below this marks a new rotation (Solaar `diversion.py`).
const THUMB_FN_STATUS: u8 = 0;
const THUMB_STATUS_START_MAX: u8 = 1;
/// WIRELESS DEVICE STATUS status-broadcast `reconfiguration_needed` value.
const RECONFIGURATION_NEEDED: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Link {
        index: u8,
        online: bool,
    },
    /// The receiver says the device was unpaired (Solaar `notifications.py`): a link-down, and
    /// the receiver's list is out of date.
    Unpaired {
        index: u8,
    },
    /// The device lost its settings and wants them applied again.
    Reconfigure {
        index: u8,
    },
    Battery {
        index: u8,
        battery: Battery,
    },
    /// Diverted buttons currently held; unused slots are 0.
    Buttons {
        index: u8,
        cids: [u16; 4],
    },
    /// Raw mouse movement while diverted.
    RawXy {
        index: u8,
        dx: i16,
        dy: i16,
    },
    Thumb {
        index: u8,
        rotation: i16,
        start: bool,
    },
}

/// Feature indexes (not ids) of a device, for the features that raise events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FeatureMap {
    pub wireless_status: Option<u8>,
    pub battery: Option<u8>,
    pub reprog: Option<u8>,
    pub thumb: Option<u8>,
}

impl FeatureMap {
    pub fn of(dev: &Device) -> FeatureMap {
        let index_of = |id| dev.features().iter().find(|f| f.id == id).map(|f| f.index);
        FeatureMap {
            wireless_status: index_of(WIRELESS_DEVICE_STATUS),
            battery: index_of(UNIFIED_BATTERY),
            reprog: index_of(REPROG_CONTROLS_V4),
            thumb: index_of(THUMB_WHEEL),
        }
    }
}

/// `features_of(index)` gives the feature indexes of the device at that index, if known.
pub fn decode(r: &Report, features_of: impl Fn(u8) -> Option<FeatureMap>) -> Option<Event> {
    let index = r.device;
    if r.sub_id == SUB_ID_CONNECTION && r.address != 0 {
        return Some(Event::Link {
            index,
            online: r.params[0] & LINK_DOWN == 0,
        });
    }
    if r.sub_id == SUB_ID_UNPAIRED && r.address == ADDRESS_UNPAIRED && index != RECEIVER_INDEX {
        return Some(Event::Unpaired { index });
    }
    if r.address & SW_ID_MASK != 0 {
        return None;
    }
    let function = r.address >> 4;
    let map = features_of(index)?;
    let p = &r.params;
    let be = |i: usize| u16::from_be_bytes([p[i], p[i + 1]]);
    let sub = Some(r.sub_id);
    if function == 0 && sub == map.wireless_status && p[1] == RECONFIGURATION_NEEDED {
        Some(Event::Reconfigure { index })
    } else if function == 0 && sub == map.battery {
        Some(Event::Battery {
            index,
            battery: battery::decode(p),
        })
    } else if sub == map.reprog && function == REPROG_FN_BUTTONS {
        Some(Event::Buttons {
            index,
            cids: [be(0), be(2), be(4), be(6)],
        })
    } else if sub == map.reprog && function == REPROG_FN_RAW_XY {
        Some(Event::RawXy {
            index,
            dx: be(0) as i16,
            dy: be(2) as i16,
        })
    } else if sub == map.thumb && function == THUMB_FN_STATUS {
        Some(Event::Thumb {
            index,
            rotation: be(0) as i16,
            start: p[4] <= THUMB_STATUS_START_MAX,
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::battery::{BatteryLevel, Charging};

    const WIRELESS: u8 = 4;
    const BATTERY: u8 = 8;
    const REPROG: u8 = 9;
    const THUMB: u8 = 0x10;

    fn rep(hex: &str) -> Report {
        let mut bytes: Vec<u8> = hex
            .split_whitespace()
            .map(|b| u8::from_str_radix(b, 16).unwrap())
            .collect();
        if bytes[0] == 0x11 {
            bytes.resize(20, 0);
        }
        Report::decode(&bytes).unwrap()
    }

    fn map(index: u8) -> Option<FeatureMap> {
        (index == 1).then_some(FeatureMap {
            wireless_status: Some(WIRELESS),
            battery: Some(BATTERY),
            reprog: Some(REPROG),
            thumb: Some(THUMB),
        })
    }

    #[test]
    fn decode_link_up_and_down() {
        assert_eq!(
            decode(&rep("10 01 41 10 00 34 B0"), map),
            Some(Event::Link {
                index: 1,
                online: true
            })
        );
        assert_eq!(
            decode(&rep("10 01 41 10 40 34 B0"), map),
            Some(Event::Link {
                index: 1,
                online: false
            })
        );
    }

    /// Solaar: a 0x40 notice with address 2 says the device was unpaired.
    #[test]
    fn a_device_unpaired_notice_is_its_own_event() {
        assert_eq!(
            decode(&rep("10 02 40 02 00 00 00"), map),
            Some(Event::Unpaired { index: 2 })
        );
        // Other addresses of 0x40, and the receiver's own index, are no such news.
        assert_eq!(decode(&rep("10 02 40 01 00 00 00"), map), None);
        assert_eq!(decode(&rep("10 FF 40 02 00 00 00"), map), None);
    }

    #[test]
    fn decode_reconfigure() {
        assert_eq!(
            decode(&rep("11 01 04 00 01 01 01"), map),
            Some(Event::Reconfigure { index: 1 })
        );
        assert_eq!(decode(&rep("11 01 04 00 01 00 01"), map), None);
    }

    #[test]
    fn decode_battery_event() {
        assert_eq!(
            decode(&rep("11 01 08 00 32 04 00 00"), map),
            Some(Event::Battery {
                index: 1,
                battery: Battery {
                    percent: 50,
                    level: BatteryLevel::Good,
                    charging: Charging::Discharging,
                }
            })
        );
    }

    /// Frames recorded from an MX Master 3S on a Bolt receiver: gesture button
    /// press, movement while held, release, and thumb wheel left then right.
    #[test]
    fn real_input_decodes() {
        let frames = [
            "11 01 09 00 00 C3",
            "11 01 09 10 FF 23 00 48",
            "11 01 09 00 00 00",
            "11 01 10 00 FF FF 00 00 01 06",
            "11 01 10 00 00 01 00 4F 02 06",
        ];
        let events: Vec<_> = frames.iter().map(|f| decode(&rep(f), map)).collect();
        assert_eq!(
            events,
            [
                Some(Event::Buttons {
                    index: 1,
                    cids: [0xC3, 0, 0, 0]
                }),
                Some(Event::RawXy {
                    index: 1,
                    dx: -221,
                    dy: 72
                }),
                Some(Event::Buttons {
                    index: 1,
                    cids: [0; 4]
                }),
                Some(Event::Thumb {
                    index: 1,
                    rotation: -1,
                    start: true
                }),
                Some(Event::Thumb {
                    index: 1,
                    rotation: 1,
                    start: false
                }),
            ]
        );
    }

    /// Frames recorded from an MX Master 3S on a Bolt receiver switched off and on.
    #[test]
    fn real_reconnect_decodes() {
        let frames = [
            "10 01 41 10 42 34 B0",
            "10 01 41 10 02 34 B0",
            "11 01 04 00 01 01 01",
            "11 01 08 00 37 08",
        ];
        let events: Vec<_> = frames.iter().map(|f| decode(&rep(f), map)).collect();
        assert_eq!(
            events,
            [
                Some(Event::Link {
                    index: 1,
                    online: false
                }),
                Some(Event::Link {
                    index: 1,
                    online: true
                }),
                Some(Event::Reconfigure { index: 1 }),
                Some(Event::Battery {
                    index: 1,
                    battery: Battery {
                        percent: 55,
                        level: BatteryLevel::Full,
                        charging: Charging::Discharging,
                    }
                }),
            ]
        );
    }

    #[test]
    fn reply_with_sw_id_is_not_an_event() {
        assert_eq!(decode(&rep("11 01 08 1B 32 04 00 00"), map), None);
        assert_eq!(decode(&rep("11 01 04 1B 01 01 01"), map), None);
        assert_eq!(decode(&rep("11 01 09 1B 00 C3"), map), None);
        assert_eq!(decode(&rep("11 01 09 3B 00 C3 33"), map), None);
    }

    #[test]
    fn decode_diverted_buttons() {
        assert_eq!(
            decode(&rep("11 01 09 00 00 C3 00 53"), map),
            Some(Event::Buttons {
                index: 1,
                cids: [0xC3, 0x53, 0, 0]
            })
        );
        assert_eq!(
            decode(&rep("11 01 09 00"), map),
            Some(Event::Buttons {
                index: 1,
                cids: [0; 4]
            })
        );
    }

    #[test]
    fn decode_raw_xy() {
        assert_eq!(
            decode(&rep("11 01 09 10 FF F6 00 14"), map),
            Some(Event::RawXy {
                index: 1,
                dx: -10,
                dy: 20
            })
        );
    }

    #[test]
    fn decode_thumb() {
        assert_eq!(
            decode(&rep("11 01 10 00 FF FE 03 E8 01 00"), map),
            Some(Event::Thumb {
                index: 1,
                rotation: -2,
                start: true
            })
        );
        assert_eq!(
            decode(&rep("11 01 10 00 FF FE 03 E8 00 00"), map),
            Some(Event::Thumb {
                index: 1,
                rotation: -2,
                start: true
            })
        );
        assert_eq!(
            decode(&rep("11 01 10 00 FF FE 03 E8 02 00"), map),
            Some(Event::Thumb {
                index: 1,
                rotation: -2,
                start: false
            })
        );
    }

    #[test]
    fn analytics_event_is_ignored() {
        assert_eq!(decode(&rep("11 01 09 20 00 01 02 03"), map), None);
    }

    #[test]
    fn unknown_device_or_feature_is_not_an_event() {
        assert_eq!(decode(&rep("11 02 08 00 32 04 00 00"), map), None);
        assert_eq!(decode(&rep("11 01 0A 00 32 04 00 00"), map), None);
    }
}
