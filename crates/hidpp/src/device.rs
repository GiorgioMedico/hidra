//! A HID++ 2.0 device behind a channel: protocol version and feature table.

use crate::features::{FEATURE_SET, ROOT};
use crate::{Channel, DEFAULT_TIMEOUT, Error, Report, Result};
use std::sync::Arc;
use std::time::Duration;

/// Software id put in every request, so responses are told apart from other programs'.
/// Solaar cycles sw_id 0x2..0xF, so a concurrent Solaar request to the same
/// feature/function with 0x0B could be taken as ours (low impact: same data kind).
pub const SW_ID: u8 = 0x0B;
/// Echoed by the device in a ping reply.
pub const PING_MARK: u8 = 0x5A;

const ROOT_INDEX: u8 = 0;
const ROOT_GET_FEATURE: u8 = 0;
const ROOT_PING: u8 = 1;
const FEATURE_SET_GET_COUNT: u8 = 0;
const FEATURE_SET_GET_ID: u8 = 1;
const MAX_FUNCTION: u8 = 0x0F;
const MAX_PARAMS: usize = 16;
const FLAGS_OBSOLETE: u8 = 0x80;
const FLAGS_HIDDEN: u8 = 0x40;
const FLAGS_INTERNAL: u8 = 0x20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeatureInfo {
    pub id: u16,
    pub index: u8,
    pub version: u8,
    /// Bit 7 obsolete, bit 6 hidden, bit 5 internal.
    pub flags: u8,
}

impl FeatureInfo {
    pub fn obsolete(&self) -> bool {
        self.flags & FLAGS_OBSOLETE != 0
    }
    pub fn hidden(&self) -> bool {
        self.flags & FLAGS_HIDDEN != 0
    }
    pub fn internal(&self) -> bool {
        self.flags & FLAGS_INTERNAL != 0
    }
}

pub struct Device {
    channel: Arc<Channel>,
    index: u8,
    protocol: (u8, u8),
    features: Vec<FeatureInfo>,
}

fn address(function: u8) -> u8 {
    function << 4 | SW_ID
}

/// ROOT ping: the protocol version `(major, minor)` of the device at `index`.
pub fn ping(channel: &Channel, index: u8, timeout: Duration) -> Result<(u8, u8)> {
    let req = Report::new_long(index, ROOT_INDEX, address(ROOT_PING), &[0, 0, PING_MARK]);
    let p = channel.request(req, timeout)?.params;
    if p[2] != PING_MARK {
        return Err(Error::Malformed(format!(
            "ping reply does not echo the mark: {:#04x}",
            p[2]
        )));
    }
    Ok((p[0], p[1]))
}

fn root_call(
    channel: &Channel,
    index: u8,
    feature_index: u8,
    function: u8,
    params: &[u8],
) -> Result<[u8; 16]> {
    let req = Report::new_long(index, feature_index, address(function), params);
    Ok(channel.request(req, DEFAULT_TIMEOUT)?.params)
}

fn read_table(channel: &Channel, index: u8) -> Result<Vec<FeatureInfo>> {
    let [set_index, ..] = root_call(
        channel,
        index,
        ROOT_INDEX,
        ROOT_GET_FEATURE,
        &FEATURE_SET.to_be_bytes(),
    )?;
    if set_index == 0 {
        return Err(Error::Unsupported(FEATURE_SET));
    }
    let [count, ..] = root_call(channel, index, set_index, FEATURE_SET_GET_COUNT, &[])?;
    // Index 0 is ROOT, which the count does not include.
    let mut table = vec![FeatureInfo {
        id: ROOT,
        index: ROOT_INDEX,
        version: 0,
        flags: 0,
    }];
    for i in 1..=count {
        let p = root_call(channel, index, set_index, FEATURE_SET_GET_ID, &[i])?;
        table.push(FeatureInfo {
            id: u16::from_be_bytes([p[0], p[1]]),
            index: i,
            flags: p[2],
            version: p[3],
        });
    }
    Ok(table)
}

impl Device {
    pub fn open(channel: Arc<Channel>, index: u8) -> Result<Device> {
        let protocol = ping(&channel, index, DEFAULT_TIMEOUT)?;
        let features = read_table(&channel, index)?;
        Ok(Device {
            channel,
            index,
            protocol,
            features,
        })
    }

    pub fn protocol(&self) -> (u8, u8) {
        self.protocol
    }

    pub fn index(&self) -> u8 {
        self.index
    }

    pub fn features(&self) -> &[FeatureInfo] {
        &self.features
    }

    pub fn has(&self, id: u16) -> bool {
        self.features.iter().any(|f| f.id == id)
    }

    fn request(&self, feature: u16, function: u8, params: &[u8]) -> Result<Report> {
        let info = self
            .features
            .iter()
            .find(|f| f.id == feature)
            .ok_or(Error::Unsupported(feature))?;
        if function > MAX_FUNCTION || params.len() > MAX_PARAMS {
            return Err(Error::Invalid(format!(
                "function {function} with {} parameter bytes does not fit a long report",
                params.len()
            )));
        }
        Ok(Report::new_long(
            self.index,
            info.index,
            address(function),
            params,
        ))
    }

    pub fn call(&self, feature: u16, function: u8, params: &[u8]) -> Result<[u8; 16]> {
        let req = self.request(feature, function, params)?;
        Ok(self.channel.request(req, DEFAULT_TIMEOUT)?.params)
    }

    /// Like [`call`](Self::call) but does not wait for a reply.
    pub fn send(&self, feature: u16, function: u8, params: &[u8]) -> Result<()> {
        self.channel.send(self.request(feature, function, params)?)
    }
}
