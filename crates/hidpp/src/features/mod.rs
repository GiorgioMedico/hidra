//! HID++ 2.0 feature ids and their names, and one module per feature.
//!
//! Function numbers and byte layouts follow the public HID++ 2.0 feature
//! specifications as implemented in Solaar (`logitech_receiver/hidpp20.py`,
//! `settings_templates.py`).

pub mod battery;
pub mod dpi;
pub mod fw;
pub mod hires;
pub mod host;
pub mod name;
pub mod reprog;
pub mod smartshift;
pub mod thumb;

pub const ROOT: u16 = 0x0000;
pub const FEATURE_SET: u16 = 0x0001;
pub const FW_VERSION: u16 = 0x0003;
pub const DEVICE_NAME: u16 = 0x0005;
pub const FRIENDLY_NAME: u16 = 0x0007;
pub const UNIFIED_BATTERY: u16 = 0x1004;
pub const REPROG_CONTROLS_V4: u16 = 0x1B04;
pub const CHANGE_HOST: u16 = 0x1814;
pub const HOSTS_INFO: u16 = 0x1815;
pub const WIRELESS_DEVICE_STATUS: u16 = 0x1D4B;
pub const SMART_SHIFT: u16 = 0x2110;
pub const HIRES_WHEEL: u16 = 0x2121;
pub const THUMB_WHEEL: u16 = 0x2150;
pub const ADJUSTABLE_DPI: u16 = 0x2201;

const NAMES: [(u16, &str); 14] = [
    (ROOT, "ROOT"),
    (FEATURE_SET, "FEATURE SET"),
    (FW_VERSION, "FW VERSION"),
    (DEVICE_NAME, "DEVICE NAME"),
    (FRIENDLY_NAME, "FRIENDLY NAME"),
    (UNIFIED_BATTERY, "UNIFIED BATTERY"),
    (REPROG_CONTROLS_V4, "REPROG CONTROLS V4"),
    (CHANGE_HOST, "CHANGE HOST"),
    (HOSTS_INFO, "HOSTS INFO"),
    (WIRELESS_DEVICE_STATUS, "WIRELESS DEVICE STATUS"),
    (SMART_SHIFT, "SMART SHIFT"),
    (HIRES_WHEEL, "HIRES WHEEL"),
    (THUMB_WHEEL, "THUMB WHEEL"),
    (ADJUSTABLE_DPI, "ADJUSTABLE DPI"),
];

pub fn name(id: u16) -> Option<&'static str> {
    NAMES.iter().find(|(i, _)| *i == id).map(|(_, n)| *n)
}
