//! FW VERSION (0x0003): the unit id that identifies one physical device.
//!
//! The fn0 reply layout `[entity_count, unit_id 4, transport 2, model_id 6, ..]`
//! follows Solaar `hidpp20.py` `get_ids` (GPL-2.0-or-later).

use crate::device::Device;
use crate::error::Result;
use crate::features::FW_VERSION;

const FN_GET_INFO: u8 = 0;
const UNIT_ID: std::ops::Range<usize> = 1..5;
const MODEL_ID: std::ops::Range<usize> = 7..13;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// Per-unit id (printed on the label), uppercase hex.
    pub unit_id: String,
    /// Model id, uppercase hex.
    pub model_id: String,
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

pub fn identity(dev: &Device) -> Result<Identity> {
    let reply = dev.call(FW_VERSION, FN_GET_INFO, &[])?;
    Ok(Identity {
        unit_id: hex(&reply[UNIT_ID]),
        model_id: hex(&reply[MODEL_ID]),
    })
}
