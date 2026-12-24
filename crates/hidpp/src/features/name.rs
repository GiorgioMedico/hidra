//! DEVICE NAME (0x0005): the marketing name, read in 16-byte chunks.

use crate::device::Device;
use crate::error::{Error, Result};
use crate::features::DEVICE_NAME;

const FN_LENGTH: u8 = 0;
const FN_CHUNK: u8 = 1;

pub fn get(dev: &Device) -> Result<String> {
    let len = usize::from(dev.call(DEVICE_NAME, FN_LENGTH, &[])?[0]);
    let mut name = Vec::with_capacity(len);
    while name.len() < len {
        let reply = dev.call(DEVICE_NAME, FN_CHUNK, &[name.len() as u8])?; // len <= 255
        let take = (len - name.len()).min(reply.len());
        name.extend_from_slice(&reply[..take]);
    }
    String::from_utf8(name)
        .map(|n| crate::printable(&n))
        .map_err(|e| Error::Malformed(format!("device name: {e}")))
}
