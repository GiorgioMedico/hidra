//! Finds the hidraw nodes that speak HID++ by reading sysfs.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use crate::trace::TraceWriter;
use crate::{Channel, Error, Result};

/// USB vendor id of Logitech devices.
pub const LOGITECH_VENDOR_ID: u16 = 0x046D;
const SYS_CLASS_HIDRAW: &str = "/sys/class/hidraw";
/// Vendor-defined usage page 0xFF00, as the item bytes `06 00 FF`.
const USAGE_PAGE_VENDOR: [u8; 3] = [0x06, 0x00, 0xFF];
/// Report id items for the HID++ short (0x10) and long (0x11) reports.
const REPORT_ID_ITEMS: [[u8; 2]; 2] = [[0x85, 0x10], [0x85, 0x11]];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HidNode {
    pub path: PathBuf,
    pub bus: u16,
    pub vendor: u16,
    pub product: u16,
    pub name: String,
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// True when the report descriptor declares the vendor usage page and an HID++ report id.
pub fn is_hidpp_descriptor(desc: &[u8]) -> bool {
    contains(desc, &USAGE_PAGE_VENDOR) && REPORT_ID_ITEMS.iter().any(|id| contains(desc, id))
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
    is_hidpp_descriptor(&desc).then(|| HidNode {
        path: Path::new("/dev").join(hidraw),
        bus,
        vendor,
        product,
        name: uevent_value(&uevent, "HID_NAME")
            .unwrap_or_default()
            .to_owned(),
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

    const BOLT_HIDPP_DESC: [u8; 20] = [
        0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0x85, 0x10, 0x95, 0x06, 0x75, 0x08, 0x15, 0x00,
        0x26, 0xFF, 0x00, 0x09, 0x01,
    ];
    const MOUSE_DESC: [u8; 10] = [0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x85, 0x02, 0x09, 0x01];
    const UEVENT: &str =
        "DRIVER=hid-generic\nHID_ID=0003:0000046D:0000C548\nHID_NAME=Logitech USB Receiver\n";

    #[test]
    fn descriptor_detection() {
        assert!(is_hidpp_descriptor(&BOLT_HIDPP_DESC));
        assert!(!is_hidpp_descriptor(&MOUSE_DESC));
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
