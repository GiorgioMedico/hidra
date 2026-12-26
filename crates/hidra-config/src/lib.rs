//! Hidra user configuration: the settings model and its `config.toml` storage, and the
//! language of the texts on screen.
//!
//! Independent of `hidpp`; the daemon converts between the two.

mod action;
mod bus;
mod descriptor;
pub mod lang;
mod logid;
mod model;
mod receiver;
mod store;
mod transfer;

pub use action::{Action, Direction, Gestures, Preset, Step, ThumbWheelCfg, preset_action};
pub use bus::{
    BUS_NAME, INTERFACE, LANGUAGE_CHANGED, OBJECT_PATH, PROBLEM_CONFIG, PROBLEM_CONFLICT,
    PROBLEM_INPUT, PROBLEM_RECEIVER, retry_delay,
};
pub use descriptor::{
    ControlDesc, ControlRef, Defaults, Descriptor, descriptor_dirs, find_descriptor,
    parse_descriptor,
};
pub use logid::{FromLogid, KeyRef, LeftOut, LocalDevice, LogidError, Place, from_logid};
pub use model::{
    APP_TEXT_MAX, APPS_MAX, AppProfile, BATTERY_LOW_PERCENT, BATTERY_REARM_PERCENT, BatteryView,
    CONFIG_VERSION, CapsView, Config, ControlView, DeviceConfig, DeviceView, DpiRangeView, DpiView,
    GESTURE_THRESHOLD_DEFAULT, GESTURE_THRESHOLD_RANGE, Settings, SmartShiftCfg, WheelCfg,
    check_app, parse_cid,
};
pub use receiver::{
    ChannelView, ChannelsView, ERR_BUSY, ERR_FULL, FAIL_FAILED, FAIL_FULL, FAIL_GONE,
    FAIL_NO_RECEIVER, FAIL_TIMEOUT, FoundView, PairedView, PairingView, ReceiverView,
};
pub use store::{LoadOutcome, backup_before_import, config_path, load, save};
pub use transfer::{IMPORT_MAX_BYTES, ImportError, export_text, parse_import};
