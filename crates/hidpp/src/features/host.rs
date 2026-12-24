//! CHANGE HOST (0x1814) and HOSTS INFO (0x1815): Easy-Switch host channels.
//! Byte layouts follow Solaar (`hidpp20.py` `get_host_names`, `settings_templates.py`
//! `ChangeHost`). Host numbers are 0-based.

use crate::device::Device;
use crate::error::{Error, Result};
use crate::features::{CHANGE_HOST, HOSTS_INFO};
use std::time::{Duration, Instant};

const FN_CURRENT: u8 = 0;
const FN_SWITCH: u8 = 1;
const FN_INFO: u8 = 0;
const FN_HOST: u8 = 1;
const FN_NAME: u8 = 3;
/// HOSTS INFO capability flag: the device can report host names.
const CAP_HOST_NAMES: u8 = 0x01;
/// Name characters per fn3 reply (`[host, offset, chunk...]`).
const NAME_CHUNK: usize = 14;
const NAME_START: usize = 2;

/// `(host_count, current_host)`; reply `[count, current]`.
pub fn current(dev: &Device) -> Result<(u8, u8)> {
    let r = dev.call(CHANGE_HOST, FN_CURRENT, &[])?;
    Ok((r[0], r[1]))
}

/// Switch the device to `host`. The device leaves the channel and never
/// replies, so this only writes. `host >= count` is `Err(Invalid)`.
pub fn switch(dev: &Device, host: u8) -> Result<()> {
    switch_before(dev, host, Instant::now() + NO_DEADLINE)
}

/// A deadline that is never reached.
const NO_DEADLINE: Duration = Duration::from_secs(24 * 3600);

/// Like `switch`, but not after `deadline`: `Err(Invalid)` and nothing is sent.
pub fn switch_before(dev: &Device, host: u8, deadline: Instant) -> Result<()> {
    let (count, _) = current(dev)?;
    if host >= count {
        return Err(Error::Invalid(format!(
            "host {host} out of range (device has {count})"
        )));
    }
    if Instant::now() >= deadline {
        return Err(Error::Invalid("too late: nothing was sent".into()));
    }
    dev.send(CHANGE_HOST, FN_SWITCH, &[host])
}

/// One entry per host channel; `None` = not paired or no name stored.
pub fn names(dev: &Device) -> Result<Vec<Option<String>>> {
    let r = dev.call(HOSTS_INFO, FN_INFO, &[])?;
    let (flags, count) = (r[0], r[2]);
    if flags & CAP_HOST_NAMES == 0 {
        return Ok(vec![None; count.into()]);
    }
    // Same order as the recorded session: all descriptors first, then the names.
    let infos = (0..count)
        .map(|host| dev.call(HOSTS_INFO, FN_HOST, &[host]))
        .collect::<Result<Vec<_>>>()?;
    infos
        .iter()
        .zip(0..)
        .map(|(info, host)| host_name(dev, host, info))
        .collect()
}

/// One Easy-Switch host channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Channel {
    /// The device has a computer on this channel (the status of HOSTS INFO fn1).
    pub paired: bool,
    /// What the device stored; `None` for no name, or when it cannot report names.
    pub name: Option<String>,
}

/// One entry per host channel, with whether it is paired. A device that cannot report names
/// still tells what is paired.
pub fn channels(dev: &Device) -> Result<Vec<Channel>> {
    let r = dev.call(HOSTS_INFO, FN_INFO, &[])?;
    let (flags, count) = (r[0], r[2]);
    let infos = (0..count)
        .map(|host| dev.call(HOSTS_INFO, FN_HOST, &[host]))
        .collect::<Result<Vec<_>>>()?;
    infos
        .iter()
        .zip(0..)
        .map(|(info, host)| {
            let name = match flags & CAP_HOST_NAMES {
                0 => None,
                _ => host_name(dev, host, info)?,
            };
            Ok(Channel {
                paired: info[1] != 0,
                name,
            })
        })
        .collect()
}

/// `info` is the fn1 reply: `[host, status, bus, pages, name_len, name_max]`.
fn host_name(dev: &Device, host: u8, info: &[u8; 16]) -> Result<Option<String>> {
    let (status, name_len) = (info[1], usize::from(info[4]));
    if status == 0 || name_len == 0 {
        return Ok(None);
    }
    let mut name = Vec::with_capacity(name_len);
    while name.len() < name_len {
        // Offset fits in u8: name.len() < name_len <= 255.
        let r = dev.call(HOSTS_INFO, FN_NAME, &[host, name.len() as u8])?;
        let take = (name_len - name.len()).min(NAME_CHUNK);
        name.extend_from_slice(&r[NAME_START..NAME_START + take]);
    }
    Ok(Some(String::from_utf8_lossy(&name).into_owned()))
}
