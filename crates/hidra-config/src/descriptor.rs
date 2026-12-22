//! Per-device descriptors (`devices/<name>/device.toml`): the picture, factory defaults and
//! the clickable controls of one mouse model, so a new device needs data files, not code.
//!
//! The file is data from disk: every problem is returned as `Err`, never a panic.

use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

const DESCRIPTOR_FILE: &str = "device.toml";
const SCHEMA_VERSION: u32 = 1;
const DEFAULT_DATA_DIRS: &str = "/usr/local/share:/usr/share";
const APP_DEVICES_SUBDIR: &str = "hidra/devices";

#[derive(Debug, Clone, PartialEq)]
pub struct Descriptor {
    pub model: String,
    /// Directory holding `device.toml`; `picture` is resolved against it.
    pub dir: PathBuf,
    /// Any image GTK can load (SVG or PNG).
    pub picture: Option<PathBuf>,
    pub defaults: Defaults,
    pub controls: Vec<ControlDesc>,
}

/// Factory values shown as "default". Every field is optional.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Defaults {
    pub dpi: Option<u16>,
    pub wheel_invert: Option<bool>,
    pub wheel_hires: Option<bool>,
    pub smartshift: Option<bool>,
    pub smartshift_threshold: Option<u8>,
    pub thumbwheel_invert: Option<bool>,
}

/// TOML: an integer (REPROG CONTROLS CID), `"wheel"` or `"thumbwheel"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RawControl")]
pub enum ControlRef {
    Cid(u16),
    Wheel,
    ThumbWheel,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawControl {
    Cid(i64),
    Name(String),
}

impl TryFrom<RawControl> for ControlRef {
    type Error = String;

    fn try_from(raw: RawControl) -> Result<Self, String> {
        match raw {
            RawControl::Cid(n) => u16::try_from(n)
                .map(ControlRef::Cid)
                .map_err(|_| format!("control id {n} is outside 0..=65535")),
            RawControl::Name(s) if s == "wheel" => Ok(ControlRef::Wheel),
            RawControl::Name(s) if s == "thumbwheel" => Ok(ControlRef::ThumbWheel),
            RawControl::Name(s) => Err(format!(
                "unknown control \"{s}\" (expected an integer, \"wheel\" or \"thumbwheel\")"
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlDesc {
    pub control: ControlRef,
    /// In English, like `default`; show both with `lang::tr_device`.
    pub label: String,
    /// The factory behaviour, as a label.
    pub default: String,
    #[serde(default = "default_true")]
    pub remap: bool,
    #[serde(default)]
    pub gestures: bool,
    /// Hotspot centre as a fraction (0.0..=1.0) of the picture width, from the left.
    pub x: f32,
    /// Hotspot centre as a fraction (0.0..=1.0) of the picture height, from the top.
    pub y: f32,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    schema: u32,
    model: String,
    picture: Option<PathBuf>,
    #[serde(default)]
    defaults: Defaults,
    #[serde(default, rename = "control")]
    controls: Vec<ControlDesc>,
}

pub fn parse_descriptor(dir: &Path, text: &str) -> Result<Descriptor, String> {
    let file: File = toml::from_str(text).map_err(|e| format!("invalid {DESCRIPTOR_FILE}: {e}"))?;
    if file.schema != SCHEMA_VERSION {
        return Err(format!(
            "unsupported schema {} (expected {SCHEMA_VERSION})",
            file.schema
        ));
    }
    if let Some(p) = &file.picture
        && !p.components().all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(format!(
            "picture \"{}\" must be a relative path inside the device directory",
            p.display()
        ));
    }
    check_controls(&file.controls)?;
    Ok(Descriptor {
        model: file.model,
        dir: dir.to_path_buf(),
        picture: file.picture.map(|p| dir.join(p)),
        defaults: file.defaults,
        controls: file.controls,
    })
}

fn check_controls(controls: &[ControlDesc]) -> Result<(), String> {
    for (i, c) in controls.iter().enumerate() {
        if !(0.0..=1.0).contains(&c.x) || !(0.0..=1.0).contains(&c.y) {
            return Err(format!(
                "control \"{}\": x = {}, y = {} must be within 0.0..=1.0",
                c.label, c.x, c.y
            ));
        }
        if controls[..i].iter().any(|o| o.control == c.control) {
            return Err(format!(
                "control \"{}\": {:?} is listed twice",
                c.label, c.control
            ));
        }
    }
    Ok(())
}

/// Directories that contain `<name>/device.toml` subdirectories, in lookup order.
pub fn descriptor_dirs() -> Vec<PathBuf> {
    dirs_from(|k| std::env::var_os(k))
}

fn dirs_from(env: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let set = |k: &str| env(k).filter(|v| !v.is_empty());
    let mut dirs = Vec::new();
    if let Some(d) = set("HIDRA_DEVICES_DIR") {
        dirs.push(PathBuf::from(d));
    }
    let data_home = set("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    dirs.extend(data_home.map(|d| d.join(APP_DEVICES_SUBDIR)));
    let data_dirs = set("XDG_DATA_DIRS").unwrap_or_else(|| DEFAULT_DATA_DIRS.into());
    dirs.extend(
        std::env::split_paths(&data_dirs)
            .filter(|d| !d.as_os_str().is_empty())
            .map(|d| d.join(APP_DEVICES_SUBDIR)),
    );
    #[cfg(debug_assertions)]
    dirs.push(PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../devices"
    )));
    dirs
}

/// The first descriptor whose `model` equals `model` exactly.
///
/// Unreadable or malformed descriptors are reported on stderr and skipped.
pub fn find_descriptor(model: &str) -> Option<Descriptor> {
    descriptor_dirs().iter().find_map(|dir| find_in(dir, model))
}

fn find_in(parent: &Path, model: &str) -> Option<Descriptor> {
    let mut subdirs: Vec<PathBuf> = fs::read_dir(parent)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join(DESCRIPTOR_FILE).is_file())
        .collect();
    subdirs.sort();
    subdirs.into_iter().find_map(|dir| {
        let path = dir.join(DESCRIPTOR_FILE);
        let parsed = fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|text| parse_descriptor(&dir, &text));
        match parsed {
            Ok(d) if d.model == model => Some(d),
            Ok(_) => None,
            Err(e) => {
                eprintln!("hidra: skipping {}: {e}", path.display());
                None
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// Serialises tests that change process environment variables.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    const MINIMAL: &str = r#"
schema = 1
model = "Test Mouse"
[[control]]
control = 0x50
label = "Left"
default = "Click"
x = 0.5
y = 0.5
"#;

    fn repo_dir() -> PathBuf {
        PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../devices/mx-master-3s"
        ))
    }

    #[test]
    fn mx_master_3s_descriptor_parses() {
        let dir = repo_dir();
        let text = fs::read_to_string(dir.join(DESCRIPTOR_FILE)).unwrap();
        let d = parse_descriptor(&dir, &text).unwrap();
        assert_eq!(d.model, "MX Master 3S");
        assert_eq!(d.controls.len(), 9);
        let refs: Vec<ControlRef> = d.controls.iter().map(|c| c.control).collect();
        for cid in [0x50, 0x51, 0x52, 0x53, 0x56, 0xC3, 0xC4] {
            assert!(refs.contains(&ControlRef::Cid(cid)), "missing CID {cid:#x}");
        }
        assert!(refs.contains(&ControlRef::Wheel) && refs.contains(&ControlRef::ThumbWheel));
        for c in &d.controls {
            let fixed = matches!(c.control, ControlRef::Cid(0x50 | 0x51));
            assert_eq!(c.remap, !fixed, "{}", c.label);
            assert_eq!(
                c.gestures,
                c.control == ControlRef::Cid(0xC3),
                "{}",
                c.label
            );
            assert!((0.0..=1.0).contains(&c.x) && (0.0..=1.0).contains(&c.y));
        }
        assert_eq!(d.defaults.dpi, Some(1000));
        assert!(d.picture.is_some_and(|p| p.is_file()));
    }

    #[test]
    fn descriptor_rejects_bad_input() {
        let dir = Path::new("/nonexistent");
        let cases = [
            (MINIMAL.replace("x = 0.5", "x = 1.5"), "within 0.0..=1.0"),
            (
                format!("{MINIMAL}{}", &MINIMAL[MINIMAL.find("[[").unwrap()..]),
                "twice",
            ),
            (format!("{MINIMAL}bogus = 1\n"), "bogus"),
            (MINIMAL.replace("schema = 1", "schema = 2"), "schema"),
            (MINIMAL.replace("0x50", "70000"), "outside"),
            (MINIMAL.replace("0x50", "\"scroll\""), "unknown control"),
            (
                MINIMAL.replace(
                    "model = \"Test Mouse\"",
                    "picture = \"../x.svg\"\nmodel = \"M\"",
                ),
                "relative",
            ),
            ("not toml [".to_string(), "invalid"),
        ];
        for (text, needle) in cases {
            let err = parse_descriptor(dir, &text).unwrap_err();
            assert!(err.contains(needle), "{needle:?} not in {err:?}");
        }
        assert!(parse_descriptor(dir, MINIMAL).is_ok());
    }

    #[test]
    #[expect(unsafe_code, reason = "changing the environment is unsafe")]
    fn find_descriptor_uses_env_dir() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!("hidra-desc-{}", std::process::id()));
        let sub = root.join("test-mouse");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join(DESCRIPTOR_FILE), MINIMAL).unwrap();
        // SAFETY: env access in this module's tests is serialised by ENV_LOCK.
        unsafe { std::env::set_var("HIDRA_DEVICES_DIR", &root) };
        let found = find_descriptor("Test Mouse");
        let unknown = find_descriptor("No Such Mouse");
        // SAFETY: as above.
        unsafe { std::env::remove_var("HIDRA_DEVICES_DIR") };
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(found.map(|d| d.dir), Some(sub));
        assert_eq!(unknown, None);
    }

    #[test]
    fn dirs_follow_xdg_order() {
        let env = |k: &str| match k {
            "HIDRA_DEVICES_DIR" => Some("/override".into()),
            "HOME" => Some("/home/u".into()),
            "XDG_DATA_DIRS" => Some("/a:/b".into()),
            _ => None,
        };
        let dirs = dirs_from(env);
        assert_eq!(
            dirs[..4],
            [
                PathBuf::from("/override"),
                PathBuf::from("/home/u/.local/share/hidra/devices"),
                PathBuf::from("/a/hidra/devices"),
                PathBuf::from("/b/hidra/devices"),
            ]
        );
    }
}
