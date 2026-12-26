//! One function per `hidractl` command. Output goes to `out` so tests can read it.

use hidpp::device::Device;
use hidpp::discover::{self, HidNode};
use hidpp::events::{self, FeatureMap};
use hidpp::features::{
    self, battery,
    dpi::{self, DpiRange},
    hires::{self, WheelFlags},
    host, name, reprog,
    smartshift::{self, WheelMode},
    thumb,
};
use hidpp::receiver::{self, BOLT_PRODUCT_ID, PING_TIMEOUT, Slot};
use hidpp::{Channel, Error, Report, Result};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

/// Device index of a Bluetooth or USB mouse that is not behind a receiver.
pub const DIRECT_INDEX: u8 = 0xFF;

/// Device index to use when `--index` is absent: the first online slot of a Bolt
/// receiver, or [`DIRECT_INDEX`] for any other node.
pub fn default_index(channel: &Channel, product: Option<u16>) -> Result<u8> {
    if product != Some(BOLT_PRODUCT_ID) {
        return Ok(DIRECT_INDEX);
    }
    receiver::scan(channel, PING_TIMEOUT)?
        .into_iter()
        .find_map(|s| match s {
            Slot::Online { index, .. } => Some(index),
            Slot::Offline { .. } | Slot::Silent { .. } => None,
        })
        .ok_or_else(|| Error::Invalid("no online device on receiver".into()))
}

/// A node a command may talk to, and its product id if it is a known one.
pub type Node = (PathBuf, Option<u16>);

/// The first of `nodes` where a device answers: a receiver with nothing online leaves its turn
/// to the next one. What was passed over is told on `err`; when none answers, the error is the
/// first one's. The reports are subscribed to before the device is opened, so none is lost.
pub fn first_answering(
    nodes: &[Node],
    index: Option<u8>,
    mut open: impl FnMut(&Path) -> Result<Arc<Channel>>,
    err: &mut impl Write,
) -> Result<(PathBuf, Device, Receiver<Report>)> {
    let mut passed = Vec::new();
    for (path, product) in nodes {
        match open(path).and_then(|channel| answering(channel, *product, index)) {
            Ok((dev, events)) => {
                for (other, e) in passed {
                    writeln!(err, "hidractl: passed over {other}: {e}")?;
                }
                return Ok((path.clone(), dev, events));
            }
            Err(e) => passed.push((path.display(), e)),
        }
    }
    let none = || Error::Invalid("no HID++ hidraw node found".into());
    Err(passed.into_iter().next().map_or_else(none, |(_, e)| e))
}

/// The device of a node, at `index` or at the default one.
fn answering(
    channel: Arc<Channel>,
    product: Option<u16>,
    index: Option<u8>,
) -> Result<(Device, Receiver<Report>)> {
    let events = channel.subscribe();
    let index = match index {
        Some(i) => i,
        None => default_index(&channel, product)?,
    };
    Ok((Device::open(channel, index)?, events))
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn print_features(dev: &Device, out: &mut impl Write) -> Result<()> {
    let (major, minor) = dev.protocol();
    writeln!(
        out,
        "protocol {major}.{minor}, {} features",
        dev.features().len()
    )?;
    writeln!(out, "index id     version flags name")?;
    for f in dev.features() {
        let name = features::name(f.id).unwrap_or("?");
        let (index, id, version, flags) = (f.index, f.id, f.version, f.flags);
        writeln!(
            out,
            "{index:<5} {id:#06x} {version:<7} {flags:#04x}  {name}"
        )?;
    }
    Ok(())
}

/// CHANGE HOST function 1 moves the mouse to another computer.
const CHANGE_HOST_SWITCH_FN: u8 = 1;

/// Writes to the device with no validation, except the host switch.
pub fn raw(
    dev: &Device,
    feature: u16,
    function: u8,
    params: &[u8],
    out: &mut impl Write,
) -> Result<()> {
    if feature == features::CHANGE_HOST && function == CHANGE_HOST_SWITCH_FN {
        return Err(Error::Invalid(
            "raw refuses the host switch: use `set host N --yes`".into(),
        ));
    }
    let index = dev
        .features()
        .iter()
        .find(|f| f.id == feature)
        .map_or(0, |f| f.index);
    let reply = dev.call(feature, function, params)?;
    writeln!(out, "index {index}\n{}", hex(&reply))?;
    Ok(())
}

pub fn ping_slots(channel: &Channel, out: &mut impl Write) -> Result<()> {
    for slot in receiver::scan(channel, PING_TIMEOUT)? {
        match slot {
            Slot::Online {
                index,
                protocol: (major, minor),
            } => writeln!(out, "slot {index}: protocol {major}.{minor}")?,
            Slot::Offline { index } | Slot::Silent { index } => {
                writeln!(out, "slot {index}: offline")?;
            }
        }
    }
    writeln!(out, "(empty slots are not shown)")?;
    Ok(())
}

/// Index a Bluetooth direct device may use in its notifications instead of [`DIRECT_INDEX`].
const BT_NOTIFICATION_INDEX: u8 = 0x00;

/// Print every report from `events` as hex, followed by its decoded [`events::Event`]
/// where it has one. Stops after `duration` or when the link closes. Only `dev`'s own
/// feature events decode; other devices' frames are printed as hex.
pub fn listen(
    events: &Receiver<Report>,
    dev: &Device,
    duration: Duration,
    out: &mut impl Write,
) -> Result<()> {
    let map = FeatureMap::of(dev);
    let own =
        |i: u8| i == dev.index() || (dev.index() == DIRECT_INDEX && i == BT_NOTIFICATION_INDEX);
    let deadline = Instant::now() + duration;
    // Err is a timeout or a closed link: both end the listening.
    while let Ok(r) = events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        write!(out, "{}", hex(&r.encode()))?;
        if let Some(e) = events::decode(&r, |i| own(i).then_some(map)) {
            write!(out, "  {e:?}")?;
        }
        writeln!(out)?;
        out.flush()?;
    }
    Ok(())
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

fn dpi_line(dev: &Device) -> Result<String> {
    let (current, default) = dpi::get(dev)?;
    let range = match dpi::supported(dev)? {
        DpiRange::Steps { min, max, step } => format!("{min}-{max} step {step}"),
        DpiRange::List(list) => format!("{} values", list.len()),
    };
    Ok(format!("{current} (default {default}, range {range})"))
}

fn smartshift_line(dev: &Device) -> Result<String> {
    let s = smartshift::get(dev)?;
    let mode = match s.mode {
        WheelMode::Freespin => "freespin",
        WheelMode::Ratchet => "ratchet",
    };
    Ok(format!(
        "{mode}, threshold {} (default {})",
        s.auto_disengage, s.default_auto_disengage
    ))
}

fn wheel_line(dev: &Device) -> Result<String> {
    let w = hires::get(dev)?;
    Ok(format!(
        "high-res {}, inverted {}, diverted {}",
        on_off(w.high_res),
        on_off(w.inverted),
        on_off(w.diverted)
    ))
}

fn hosts_line(dev: &Device) -> Result<String> {
    let (count, current) = host::current(dev)?;
    let names: Vec<_> = match host::channels(dev) {
        Err(Error::Unsupported(_)) => Vec::new(),
        other => other?.into_iter().map(|c| c.name).collect(),
    };
    let mut text = format!("{count}, current {}", u16::from(current) + 1);
    for (i, name) in names.iter().enumerate() {
        text += &format!("\n  {}: {}", i + 1, name.as_deref().unwrap_or("(empty)"));
    }
    Ok(text)
}

fn battery_line(dev: &Device) -> Result<String> {
    let b = battery::status(dev)?;
    Ok(format!("{}% ({:?}, {:?})", b.percent, b.level, b.charging))
}

/// Every button with its flags, then the thumb wheel. A feature the device lacks
/// prints `unsupported`.
pub fn controls(dev: &Device, out: &mut impl Write) -> Result<()> {
    match reprog::controls(dev) {
        Ok(list) => {
            for c in list {
                let flags = c.flag_names().join(", ");
                writeln!(out, "{:#06X} task {:#06X} {flags}", c.cid, c.task)?;
            }
        }
        Err(Error::Unsupported(_)) => writeln!(out, "Controls: unsupported")?,
        Err(e) => return Err(e),
    }
    match (thumb::info(dev), thumb::status(dev)) {
        (Ok(i), Ok(s)) => {
            writeln!(
                out,
                "Thumb wheel: native {}, diverted {}, direction {}, capabilities {:#04x}",
                i.native_res, i.diverted_res, i.default_direction, i.capabilities
            )?;
            writeln!(
                out,
                "Thumb wheel status: diverted {}, inverted {}",
                on_off(s.diverted),
                on_off(s.inverted)
            )?;
        }
        (Err(Error::Unsupported(_)), _) => writeln!(out, "Thumb wheel: unsupported")?,
        (Err(e), _) | (_, Err(e)) => return Err(e),
    }
    Ok(())
}

type Line = fn(&Device) -> Result<String>;

/// Print the device settings, one line per feature. A feature the device lacks
/// prints `unsupported`; any other error is printed on its line and counted.
/// Returns the number of lines that failed.
pub fn get(dev: &Device, out: &mut impl Write) -> Result<usize> {
    let mut failed = 0;
    let lines: [(&str, Line); 5] = [
        ("DPI", dpi_line),
        ("SmartShift", smartshift_line),
        ("Wheel", wheel_line),
        ("Hosts", hosts_line),
        ("Battery", battery_line),
    ];
    for (label, line) in lines {
        match line(dev) {
            Ok(value) => writeln!(out, "{label}: {value}")?,
            Err(Error::Unsupported(_)) => writeln!(out, "{label}: unsupported")?,
            Err(e) => {
                failed += 1;
                writeln!(out, "{label}: error: {e}")?;
            }
        }
    }
    Ok(failed)
}

fn dpi_allowed(range: &DpiRange, value: u16) -> bool {
    match *range {
        DpiRange::Steps { min, max, step } => {
            (min..=max).contains(&value) && (value - min).is_multiple_of(step)
        }
        DpiRange::List(ref list) => list.contains(&value),
    }
}

pub fn set_dpi(dev: &Device, value: u16, out: &mut impl Write) -> Result<()> {
    let range = dpi::supported(dev)?;
    if !dpi_allowed(&range, value) {
        return Err(Error::Invalid(format!(
            "DPI {value} not supported by the device ({range:?})"
        )));
    }
    dpi::set(dev, value)?;
    writeln!(out, "DPI set to {value}")?;
    Ok(())
}

/// Change the mode and/or threshold; the one not given keeps its current value.
pub fn set_smartshift(
    dev: &Device,
    mode: Option<WheelMode>,
    threshold: Option<u8>,
    out: &mut impl Write,
) -> Result<()> {
    if mode.is_none() && threshold.is_none() {
        return Err(Error::Invalid("give --mode and/or --threshold".into()));
    }
    let current = smartshift::get(dev)?;
    let (mode, threshold) = (
        mode.unwrap_or(current.mode),
        threshold.unwrap_or(current.auto_disengage),
    );
    smartshift::set(dev, mode, threshold)?;
    writeln!(out, "SmartShift set to {mode:?}, threshold {threshold}")?;
    Ok(())
}

/// Read-modify-write: flags not given (and `diverted`) keep their current value.
pub fn set_wheel(
    dev: &Device,
    hires: Option<bool>,
    invert: Option<bool>,
    out: &mut impl Write,
) -> Result<()> {
    if hires.is_none() && invert.is_none() {
        return Err(Error::Invalid("give --hires and/or --invert".into()));
    }
    let current = hires::get(dev)?;
    let flags = WheelFlags {
        high_res: hires.unwrap_or(current.high_res),
        inverted: invert.unwrap_or(current.inverted),
        ..current
    };
    hires::set(dev, flags)?;
    writeln!(
        out,
        "wheel: high-res {}, inverted {}",
        on_off(flags.high_res),
        on_off(flags.inverted)
    )?;
    Ok(())
}

/// Switch the mouse to host `number` (1-based). Sends only with `confirmed`.
/// The warning goes to `warn`, naming the device and its hidraw `node`.
pub fn set_host(
    dev: &Device,
    node: &Path,
    number: u8,
    confirmed: bool,
    warn: &mut impl Write,
) -> Result<()> {
    let (name, node) = (name::get(dev)?, node.display());
    if confirmed {
        writeln!(
            warn,
            "Warning: {name} ({node}) will leave this computer and connect to host {number}."
        )?;
    } else {
        writeln!(
            warn,
            "Warning: this would switch {name} ({node}) to host {number}; pass --yes to confirm."
        )?;
        return Err(Error::Invalid("nothing sent: pass --yes to confirm".into()));
    }
    let index = number
        .checked_sub(1)
        .ok_or_else(|| Error::Invalid("host numbers start at 1".into()))?;
    host::switch(dev, index)
}

fn describe_online(dev: &Device, out: &mut impl Write) -> Result<usize> {
    let (major, minor) = dev.protocol();
    let name = name::get(dev)?;
    let battery = match battery::status(dev) {
        Ok(b) => format!("battery {}%", b.percent),
        Err(Error::Unsupported(_)) => "battery unsupported".to_string(),
        Err(e) => return Err(e),
    };
    writeln!(out, "{name}, protocol {major}.{minor}, {battery}")?;
    Ok(0)
}

/// One line per device; a failing device prints its error and is counted.
fn list_node(node: &HidNode, out: &mut impl Write) -> Result<usize> {
    let channel = Arc::new(discover::open(node)?);
    let indexes = if node.product == BOLT_PRODUCT_ID {
        receiver::scan(&channel, PING_TIMEOUT)?
    } else {
        vec![Slot::Online {
            index: DIRECT_INDEX,
            protocol: (0, 0),
        }]
    };
    let mut failed = 0;
    for slot in indexes {
        match slot {
            Slot::Offline { index } | Slot::Silent { index } => {
                writeln!(out, "  slot {index}: offline")?;
            }
            Slot::Online { index, .. } => {
                write!(out, "  slot {index}: ")?;
                if let Err(e) =
                    Device::open(channel.clone(), index).and_then(|dev| describe_online(&dev, out))
                {
                    failed += 1;
                    writeln!(out, "error: {e}")?;
                }
            }
        }
    }
    Ok(failed)
}

/// Every HID++ node in [`sorted_nodes`] order, with its devices. Returns the failure count.
pub fn list(out: &mut impl Write) -> Result<usize> {
    let mut failed = 0;
    for node in sorted_nodes()? {
        let (path, vendor, product) = (node.path.display(), node.vendor, node.product);
        writeln!(out, "{path} {vendor:04x}:{product:04x} {}", node.name)?;
        match list_node(&node, out) {
            Ok(n) => failed += n,
            Err(e) => {
                failed += 1;
                writeln!(out, "  error: {e}")?;
            }
        }
    }
    Ok(failed)
}

/// The number in a `/dev/hidrawN` path, so `hidraw2` sorts before `hidraw10`.
fn hidraw_number(path: &Path) -> Option<u32> {
    let name = path.file_name()?.to_str()?;
    name.trim_start_matches(|c: char| !c.is_ascii_digit())
        .parse()
        .ok()
}

/// HID++ nodes in a deterministic order: Bolt receivers first, then by hidraw number, then by
/// path.
pub fn sorted_nodes() -> Result<Vec<HidNode>> {
    let mut nodes = discover::scan()?;
    nodes.sort_by_key(|n| {
        let other = n.product != BOLT_PRODUCT_ID;
        (other, hidraw_number(&n.path), n.path.clone())
    });
    Ok(nodes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidraw_nodes_sort_numerically() {
        let mut paths = ["/dev/hidraw10", "/dev/hidraw2", "/dev/hidraw1"].map(Path::new);
        paths.sort_by_key(|p| hidraw_number(p));
        assert_eq!(
            paths.map(|p| p.to_str().unwrap()),
            ["/dev/hidraw1", "/dev/hidraw2", "/dev/hidraw10"]
        );
    }
}
