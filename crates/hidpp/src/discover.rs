//! Finds the hidraw nodes that speak HID++ by reading sysfs.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use crate::trace::TraceWriter;
use crate::{Channel, Error, Result};

/// USB vendor id of Logitech devices.
pub const LOGITECH_VENDOR_ID: u16 = 0x046D;
const SYS_CLASS_HIDRAW: &str = "/sys/class/hidraw";
/// The kernel driver that turns the wheel's high resolution on and divides what it sends.
const SYSTEM_WHEEL_DRIVER: &str = "logitech-hidpp-device";
/// The HID++ reports by id, short and long, each with the bits of its input data.
const HIDPP_REPORTS: [(u32, u32); 2] = [(0x10, 6 * 8), (0x11, 19 * 8)];
/// Logitech's usage page is 0xFF00 by cable and receiver, another vendor one by Bluetooth.
const VENDOR_PAGES: std::ops::RangeInclusive<u32> = 0xFF00..=0xFFFF;
/// Short item prefixes with the size bits cleared (HID 1.11 section 6.2.2).
const ITEM_USAGE_PAGE: u8 = 0x04;
const ITEM_REPORT_SIZE: u8 = 0x74;
const ITEM_REPORT_ID: u8 = 0x84;
const ITEM_REPORT_COUNT: u8 = 0x94;
const ITEM_INPUT: u8 = 0x80;
const ITEM_SIZE_BITS: u8 = 0x03;
/// Prefix of a long item: its data length and tag follow.
const ITEM_LONG: u8 = 0xFE;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HidNode {
    pub path: PathBuf,
    pub bus: u16,
    pub vendor: u16,
    pub product: u16,
    pub name: String,
    /// The kernel's Logitech driver drives this device: it turns the wheel's high resolution
    /// on and divides what the wheel sends.
    pub system_wheel: bool,
}

/// The first item of `desc` as `(prefix without size, value)` and what follows it; `None` when
/// the item is cut. A long item comes out with its own prefix and no value.
fn item(desc: &[u8]) -> Option<((u8, u32), &[u8])> {
    let (&prefix, rest) = desc.split_first()?;
    if prefix == ITEM_LONG {
        let len = usize::from(*rest.first()?);
        return Some(((ITEM_LONG, 0), rest.get(2 + len..)?));
    }
    let len = match prefix & ITEM_SIZE_BITS {
        3 => 4,
        n => usize::from(n),
    };
    let (data, rest) = rest.split_at_checked(len)?;
    let value = data.iter().rev().fold(0, |v, &b| v << 8 | u32::from(b));
    Some(((prefix & !ITEM_SIZE_BITS, value), rest))
}

/// True when the report descriptor declares a vendor usage page and an HID++ input report, as
/// Solaar `udev_impl.py` (GPL-2.0-or-later) tells by the report. A cut descriptor is not one.
pub fn is_hidpp_descriptor(mut desc: &[u8]) -> bool {
    let (mut vendor, mut id, mut size, mut count) = (false, 0, 0u32, 0u32);
    let mut bits = [0u32; HIDPP_REPORTS.len()];
    while !desc.is_empty() {
        let Some(((tag, value), rest)) = item(desc) else {
            return false;
        };
        desc = rest;
        match tag {
            ITEM_USAGE_PAGE => vendor |= VENDOR_PAGES.contains(&value),
            ITEM_REPORT_ID => id = value,
            ITEM_REPORT_SIZE => size = value,
            ITEM_REPORT_COUNT => count = value,
            ITEM_INPUT => {
                for (total, (report, _)) in bits.iter_mut().zip(HIDPP_REPORTS) {
                    if id == report {
                        *total = total.saturating_add(size.saturating_mul(count));
                    }
                }
            }
            _ => {}
        }
    }
    vendor
        && bits
            .iter()
            .zip(HIDPP_REPORTS)
            .any(|(n, (_, want))| *n == want)
}

fn uevent_value<'a>(uevent: &'a str, key: &str) -> Option<&'a str> {
    uevent
        .lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
}

/// Parses `HID_ID=0003:0000046D:0000C548` into `(bus, vendor, product)`.
pub fn parse_hid_id(uevent: &str) -> Option<(u16, u16, u16)> {
    let mut parts = uevent_value(uevent, "HID_ID")?.split(':');
    let mut next = || u32::from_str_radix(parts.next()?, 16).ok()?.try_into().ok();
    let ids = (next()?, next()?, next()?);
    parts.next().is_none().then_some(ids)
}

fn read_node(dir: &Path, hidraw: &str) -> Option<HidNode> {
    let device = dir.join(hidraw).join("device");
    let uevent = fs::read_to_string(device.join("uevent")).ok()?;
    let (bus, vendor, product) = parse_hid_id(&uevent)?;
    if vendor != LOGITECH_VENDOR_ID {
        return None;
    }
    let desc = fs::read(device.join("report_descriptor")).ok()?;
    let driver = fs::read_link(device.join("driver")).ok();
    let driver = driver.as_deref().and_then(Path::file_name);
    is_hidpp_descriptor(&desc).then(|| HidNode {
        path: Path::new("/dev").join(hidraw),
        bus,
        vendor,
        product,
        name: uevent_value(&uevent, "HID_NAME")
            .unwrap_or_default()
            .to_owned(),
        system_wheel: driver.is_some_and(|d| d == SYSTEM_WHEEL_DRIVER),
    })
}

/// Scans a `/sys/class/hidraw`-shaped directory.
///
/// Nodes whose sysfs files are missing or unreadable (e.g. unplugged mid-scan) are skipped.
pub fn scan_in(sys_class_hidraw: &Path) -> io::Result<Vec<HidNode>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(sys_class_hidraw)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.starts_with("hidraw") {
            names.push(name);
        }
    }
    names.sort();
    Ok(names
        .iter()
        .filter_map(|n| read_node(sys_class_hidraw, n))
        .collect())
}

pub fn scan() -> io::Result<Vec<HidNode>> {
    scan_in(Path::new(SYS_CLASS_HIDRAW))
}

/// Opens the node read+write as a [`Channel`].
pub fn open(node: &HidNode) -> Result<Channel> {
    open_path(&node.path, None)
}

/// Whether the node can be opened, without talking to the device.
pub fn check_access(node: &HidNode) -> Result<()> {
    open_file(&node.path).map(drop)
}

fn open_file(path: &Path) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| match e.kind() {
            io::ErrorKind::PermissionDenied => Error::Access(path.to_path_buf()),
            _ => Error::Io(e),
        })
}

/// Opens a hidraw path read+write, optionally recording every frame to `trace`.
pub fn open_path(path: &Path, trace: Option<TraceWriter>) -> Result<Channel> {
    let file = open_file(path)?;
    let reader = file.try_clone()?;
    Ok(match trace {
        Some(t) => {
            let (r, w) = t.wrap(reader, file);
            Channel::new(r, w)
        }
        None => Channel::new(reader, file),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOLT_HIDPP_DESC: [u8; 23] = [
        0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0x85, 0x10, 0x95, 0x06, 0x75, 0x08, 0x15, 0x00,
        0x26, 0xFF, 0x00, 0x09, 0x01, 0x81, 0x00, 0xC0,
    ];
    const MOUSE_DESC: [u8; 10] = [0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x85, 0x02, 0x09, 0x01];
    const UEVENT: &str =
        "DRIVER=hid-generic\nHID_ID=0003:0000046D:0000C548\nHID_NAME=Logitech USB Receiver\n";

    #[test]
    fn descriptor_detection() {
        assert!(is_hidpp_descriptor(&BOLT_HIDPP_DESC));
        assert!(!is_hidpp_descriptor(&MOUSE_DESC));
    }

    /// Report 0x11 alone, on vendor page 0xFF43, as a Bluetooth mouse may declare it: the
    /// mouse's own reports first, and the items of the long one in another order.
    const BLUETOOTH_DESC: [u8; 31] = [
        0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x85, 0x02, 0x75, 0x08, 0x95, 0x03, 0x81, 0x02, 0xC0,
        0x06, 0x43, 0xFF, 0xA1, 0x01, 0x95, 0x13, 0x75, 0x08, 0x85, 0x11, 0x09, 0x02, 0x81, 0x00,
        0xC0,
    ];

    #[test]
    fn a_bluetooth_descriptor_is_detected() {
        assert!(is_hidpp_descriptor(&BLUETOOTH_DESC));
    }

    /// `desc` with the bytes `from` replaced by `to`.
    fn with(desc: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
        let at = desc.windows(from.len()).position(|w| w == from).unwrap();
        [&desc[..at], to, &desc[at + from.len()..]].concat()
    }

    #[test]
    fn other_descriptors_are_not_detected() {
        const KEYBOARD: [u8; 19] = [
            0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x85, 0x01, 0x05, 0x07, 0x75, 0x01, 0x95, 0x08,
            0x81, 0x02, 0xC0, 0x05, 0x0C,
        ];
        assert!(!is_hidpp_descriptor(&KEYBOARD));
        for (from, to) in [
            // The same reports on a page that is not the vendor's.
            (&[0x06, 0x43, 0xFF][..], &[0x05, 0x0C][..]),
            // A vendor page with another report id, another length, or only as output.
            (&[0x85, 0x11], &[0x85, 0x12]),
            (&[0x95, 0x13], &[0x95, 0x3F]),
            (&[0x09, 0x02, 0x81, 0x00], &[0x09, 0x02, 0x91, 0x00]),
        ] {
            let other = with(&BLUETOOTH_DESC, from, to);
            assert!(!is_hidpp_descriptor(&other), "{to:02X?}");
        }
    }

    #[test]
    fn a_cut_descriptor_is_not_detected() {
        // Before the input item of the long report, and in the middle of an item.
        assert!(!is_hidpp_descriptor(&BLUETOOTH_DESC[..28]));
        assert!(!is_hidpp_descriptor(&BLUETOOTH_DESC[..29]));
        assert!(!is_hidpp_descriptor(&BOLT_HIDPP_DESC[..20]));
        // A long item that says more than there is.
        assert!(!is_hidpp_descriptor(&[0xFE, 0x09, 0x00, 0x01]));
    }

    #[test]
    fn the_system_drives_the_wheel_under_the_hidpp_driver() {
        let root = temp_dir("driver");
        for (name, driver) in [
            ("hidraw0", "logitech-hidpp-device"),
            ("hidraw1", "hid-generic"),
        ] {
            fake_node(&root, name, UEVENT, &BOLT_HIDPP_DESC);
            let target = Path::new("/sys/bus/hid/drivers").join(driver);
            std::os::unix::fs::symlink(target, root.join(name).join("device/driver")).unwrap();
        }
        fake_node(&root, "hidraw2", UEVENT, &BOLT_HIDPP_DESC);
        let system: Vec<bool> = scan_in(&root)
            .unwrap()
            .iter()
            .map(|n| n.system_wheel)
            .collect();
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(system, [true, false, false]);
    }

    #[test]
    fn hid_id_parsing() {
        assert_eq!(parse_hid_id(UEVENT), Some((0x0003, 0x046D, 0xC548)));
        assert_eq!(parse_hid_id("HID_NAME=x\n"), None);
        assert_eq!(parse_hid_id("HID_ID=0003:0000046D\n"), None);
        assert_eq!(parse_hid_id("HID_ID=0003:zzzz:0000C548\n"), None);
    }

    fn temp_dir(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hidpp-{}-{test}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fake_node(root: &Path, name: &str, uevent: &str, desc: &[u8]) {
        let dev = root.join(name).join("device");
        fs::create_dir_all(&dev).unwrap();
        fs::write(dev.join("uevent"), uevent).unwrap();
        fs::write(dev.join("report_descriptor"), desc).unwrap();
    }

    #[test]
    fn scan_in_keeps_only_hidpp_nodes() {
        let root = temp_dir("scan_in");
        fake_node(&root, "hidraw2", UEVENT, &BOLT_HIDPP_DESC);
        fake_node(&root, "hidraw1", UEVENT, &MOUSE_DESC);
        fake_node(
            &root,
            "hidraw0",
            "HID_ID=0003:00001234:00005678\nHID_NAME=Keyboard\n",
            &BOLT_HIDPP_DESC,
        );
        let nodes = scan_in(&root).unwrap();
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            nodes,
            vec![HidNode {
                path: PathBuf::from("/dev/hidraw2"),
                bus: 0x0003,
                vendor: 0x046D,
                product: 0xC548,
                name: "Logitech USB Receiver".into(),
                system_wheel: false,
            }]
        );
    }

    #[test]
    fn permission_error_names_path() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("perm");
        let path = dir.join("hidraw9");
        fs::write(&path, b"").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        // root bypasses file modes, so the check would be meaningless.
        let readable = fs::File::open(&path).is_ok();
        let node = HidNode {
            path: path.clone(),
            bus: 3,
            vendor: LOGITECH_VENDOR_ID,
            product: 0xC548,
            name: String::new(),
            system_wheel: false,
        };
        let result = open(&node);
        let check = check_access(&node);
        fs::remove_dir_all(&dir).unwrap();
        if readable {
            return;
        }
        assert!(matches!(check, Err(Error::Access(_))), "{check:?}");
        let err = result.err().expect("open must fail");
        assert!(matches!(err, Error::Access(ref p) if *p == path), "{err:?}");
        let msg = err.to_string();
        assert!(msg.contains(&path.display().to_string()), "{msg}");
        assert!(msg.contains("uaccess"), "{msg}");
    }

    /// Run with `cargo test -p hidpp discover -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a real machine with hidraw devices"]
    fn scan_real_machine() {
        for node in scan().unwrap() {
            println!("{node:#x?}");
        }
    }
}
