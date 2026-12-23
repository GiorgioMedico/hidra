//! Reading and writing `config.toml`.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::model::{CONFIG_VERSION, Config};

const FILE_NAME: &str = "config.toml";
const MAX_BACKUP_SUFFIX: u32 = 100;

#[derive(Debug, PartialEq)]
pub enum LoadOutcome {
    Loaded(Config),
    Missing,
    /// The file was moved to `backup`; the caller runs with `Config::default()`.
    Corrupt {
        backup: PathBuf,
        reason: String,
    },
    /// The file exists but could not be read or moved aside, and was left untouched.
    /// The caller must run with `Config::default()` and must NOT call `save()` for this
    /// path, or the user's file would be overwritten (`hidrad` runs read-only).
    Unusable {
        reason: String,
    },
}

pub fn config_path() -> PathBuf {
    path_from(
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
    )
}

fn path_from(xdg: Option<OsString>, home: Option<OsString>) -> PathBuf {
    let base = match (xdg.filter(|v| !v.is_empty()), home) {
        (Some(xdg), _) => PathBuf::from(xdg),
        (None, Some(home)) => PathBuf::from(home).join(".config"),
        // shortcut: no HOME means a relative path, daemon always runs in a user session
        (None, None) => PathBuf::from(".config"),
    };
    base.join("hidra").join(FILE_NAME)
}

/// A readable but invalid file is moved aside (`Corrupt`), never overwritten or deleted.
/// A file that cannot be read or moved is left alone (`Unusable`).
pub fn load(path: &Path) -> LoadOutcome {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return LoadOutcome::Missing,
        Err(e) => {
            return LoadOutcome::Unusable {
                reason: format!("cannot read {}: {e}", path.display()),
            };
        }
    };
    match parse(&bytes) {
        Ok(cfg) => LoadOutcome::Loaded(cfg),
        Err(reason) => quarantine(path, reason),
    }
}

fn parse(bytes: &[u8]) -> Result<Config, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| format!("not UTF-8: {e}"))?;
    let cfg: Config = toml::from_str(text).map_err(|e| e.to_string())?;
    if cfg.version != CONFIG_VERSION {
        return Err(format!("unsupported version {}", cfg.version));
    }
    Ok(cfg)
}

fn quarantine(path: &Path, reason: String) -> LoadOutcome {
    match move_aside(path) {
        Ok(backup) => LoadOutcome::Corrupt { backup, reason },
        Err(e) => LoadOutcome::Unusable {
            reason: format!("{reason} (and could not move it aside: {e})"),
        },
    }
}

/// Renames `path` to the first free `<name>.bad-<unix_ts>[-n]`.
fn move_aside(path: &Path) -> io::Result<PathBuf> {
    for attempt in 0..=MAX_BACKUP_SUFFIX {
        let backup = numbered(path, "bad", attempt);
        // check-then-rename race is acceptable: hidrad is the only writer
        if !backup.exists() {
            fs::rename(path, &backup)?;
            return Ok(backup);
        }
    }
    Err(io::Error::other("too many existing backups"))
}

/// `<name>.<tag>-<unix_ts>`, and `-<attempt>` after it from the second try on.
fn numbered(path: &Path, tag: &str, attempt: u32) -> PathBuf {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut name = path.file_name().unwrap_or(OsStr::new(FILE_NAME)).to_owned();
    name.push(format!(".{tag}-{secs}"));
    if attempt > 0 {
        name.push(format!("-{attempt}"));
    }
    path.with_file_name(name)
}

/// Copies the config file to the first free `<name>.before-import-<unix_ts>[-n]` beside it,
/// before an import overwrites it. `None` when there is no file yet. A link is copied by
/// content. A failed copy leaves no partial backup.
pub fn backup_before_import(path: &Path) -> io::Result<Option<PathBuf>> {
    let mut source = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    for attempt in 0..=MAX_BACKUP_SUFFIX {
        let backup = numbered(path, "before-import", attempt);
        let created = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&backup);
        let mut dest = match created {
            Ok(dest) => dest,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let copied = io::copy(&mut source, &mut dest).and_then(|_| dest.sync_all());
        if let Err(e) = copied {
            let _ = fs::remove_file(&backup); // best effort: the copy error is the one to report
            return Err(e);
        }
        return Ok(Some(backup));
    }
    Err(io::Error::other("too many existing backups"))
}

pub fn save(path: &Path, cfg: &Config) -> io::Result<()> {
    let text = toml::to_string(cfg).map_err(io::Error::other)?;
    write_atomic(path, &text)
}

/// Writes `<name>.tmp` next to `path`, fsyncs it, then renames it over `path`. Creates the
/// directory if it is not there. A `path` that is a link stays one: its target is written.
pub(crate) fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    // Fails for a file that is not there yet, and for a link to nothing, which is replaced.
    let real = fs::canonicalize(path);
    let path = real.as_deref().unwrap_or(path);
    let mut tmp_name = path.file_name().unwrap_or(OsStr::new(FILE_NAME)).to_owned();
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    let mut file = fs::File::create(&tmp)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    const EXAMPLE: &str = r#"
version = 1
[devices.12345678]
name = "MX Master 3S"
[devices.12345678.default]
dpi = 1500
smartshift = { enabled = true, threshold = 10 }
wheel = { high_res = false, inverted = false }
"#;

    fn temp_dir(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hidra-config-{}-{test}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn corrupt_backup(out: LoadOutcome) -> (PathBuf, String) {
        match out {
            LoadOutcome::Corrupt { backup, reason } => (backup, reason),
            other => panic!("expected Corrupt, got {other:?}"),
        }
    }

    #[test]
    fn roundtrip_example() {
        let parsed: Config = toml::from_str(EXAMPLE).unwrap();
        assert_eq!(parsed.devices["12345678"].default.dpi, Some(1500));
        let again: Config = toml::from_str(&toml::to_string(&parsed).unwrap()).unwrap();
        assert_eq!(parsed, again);
    }

    #[test]
    fn missing_file_is_missing() {
        let dir = temp_dir("missing");
        assert_eq!(load(&dir.join("config.toml")), LoadOutcome::Missing);
    }

    #[test]
    fn load_reads_valid_file() {
        let dir = temp_dir("valid");
        let path = dir.join("config.toml");
        fs::write(&path, EXAMPLE).unwrap();
        let expected: Config = toml::from_str(EXAMPLE).unwrap();
        assert_eq!(load(&path), LoadOutcome::Loaded(expected));
    }

    #[test]
    fn corrupt_config_is_preserved() {
        let dir = temp_dir("corrupt");
        let path = dir.join("config.toml");
        fs::write(&path, "dpi = [").unwrap();
        let (backup, _) = corrupt_backup(load(&path));
        assert_eq!(fs::read(&backup).unwrap(), b"dpi = [");
        assert!(!path.exists());
        assert_eq!(backup.parent(), Some(dir.as_path()));
        let name = backup.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("config.toml.bad-"), "{name}");
    }

    #[test]
    fn wrong_version_is_corrupt() {
        let dir = temp_dir("version");
        let path = dir.join("config.toml");
        fs::write(&path, "version = 2\n").unwrap();
        let (backup, reason) = corrupt_backup(load(&path));
        assert!(reason.contains("unsupported version"), "{reason}");
        assert!(backup.exists());
    }

    #[test]
    fn unknown_settings_key_is_rejected() {
        let dir = temp_dir("unknown");
        let path = dir.join("config.toml");
        let text = EXAMPLE.replace("dpi = 1500", "dpii = 1");
        fs::write(&path, text).unwrap();
        assert!(matches!(load(&path), LoadOutcome::Corrupt { .. }));
    }

    #[test]
    fn unknown_top_level_key_is_accepted() {
        let dir = temp_dir("toplevel");
        let path = dir.join("config.toml");
        fs::write(&path, "version = 1\nfuture = true\n").unwrap();
        assert!(matches!(load(&path), LoadOutcome::Loaded(_)));
    }

    #[test]
    fn unknown_top_level_keys_survive_a_save() {
        let dir = temp_dir("extra");
        let path = dir.join("config.toml");
        let text = "version = 1\nfuture = true\n[apps.firefox]\ndpi = 800\n\
                    [devices.12345678]\nname = \"MX Master 3S\"\n[devices.12345678.default]\ndpi = 1500\n";
        fs::write(&path, text).unwrap();
        let LoadOutcome::Loaded(cfg) = load(&path) else {
            panic!("config must load");
        };
        save(&path, &cfg).unwrap();
        let saved: toml::Table = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["future"], toml::Value::Boolean(true));
        assert_eq!(saved["apps"]["firefox"]["dpi"], toml::Value::Integer(800));
        assert_eq!(load(&path), LoadOutcome::Loaded(cfg));
    }

    #[test]
    fn save_is_atomic() {
        let dir = temp_dir("save");
        let path = dir.join("sub").join("config.toml");
        let cfg: Config = toml::from_str(EXAMPLE).unwrap();
        save(&path, &cfg).unwrap();
        assert!(!dir.join("sub").join("config.toml.tmp").exists());
        assert_eq!(load(&path), LoadOutcome::Loaded(cfg.clone()));
        save(&path, &Config::default()).unwrap();
        assert_eq!(load(&path), LoadOutcome::Loaded(Config::default()));
    }

    #[test]
    fn save_writes_through_a_link() {
        let dir = temp_dir("link");
        let (real, path) = (dir.join("dotfiles.toml"), dir.join("config.toml"));
        fs::write(&real, EXAMPLE).unwrap();
        std::os::unix::fs::symlink("dotfiles.toml", &path).unwrap();
        save(&path, &Config::default()).unwrap();
        assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
        assert_eq!(load(&real), LoadOutcome::Loaded(Config::default()));
    }

    fn is_root() -> bool {
        // permission tests are meaningless as root
        fs::metadata("/proc/self").is_ok_and(|m| std::os::unix::fs::MetadataExt::uid(&m) == 0)
    }

    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn rename_failure_is_unusable() {
        if is_root() {
            return;
        }
        let dir = temp_dir("rename_fail");
        let path = dir.join("config.toml");
        fs::write(&path, "dpi = [").unwrap();
        set_mode(&dir, 0o555);
        let out = load(&path);
        set_mode(&dir, 0o755);
        assert!(matches!(out, LoadOutcome::Unusable { .. }), "{out:?}");
        assert_eq!(fs::read(&path).unwrap(), b"dpi = [");
    }

    #[test]
    fn unreadable_is_unusable_and_untouched() {
        if is_root() {
            return;
        }
        let dir = temp_dir("unreadable");
        let path = dir.join("config.toml");
        fs::write(&path, EXAMPLE).unwrap();
        set_mode(&path, 0o000);
        let out = load(&path);
        set_mode(&path, 0o644);
        assert!(matches!(out, LoadOutcome::Unusable { .. }), "{out:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), EXAMPLE);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[test]
    fn second_backup_does_not_overwrite_first() {
        let dir = temp_dir("two_backups");
        let path = dir.join("config.toml");
        fs::write(&path, "first = [").unwrap();
        let (first, _) = corrupt_backup(load(&path));
        fs::write(&path, "second = [").unwrap();
        let (second, _) = corrupt_backup(load(&path));
        assert_ne!(first, second);
        assert_eq!(fs::read(&first).unwrap(), b"first = [");
        assert_eq!(fs::read(&second).unwrap(), b"second = [");
    }

    #[test]
    fn backup_before_import_copies_beside_the_file() {
        let dir = temp_dir("backup");
        let path = dir.join("config.toml");
        fs::write(&path, EXAMPLE).unwrap();
        let backup = backup_before_import(&path).unwrap().unwrap();
        assert_eq!(backup.parent(), Some(dir.as_path()));
        let name = backup.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("config.toml.before-import-"), "{name}");
        assert_eq!(fs::read_to_string(&backup).unwrap(), EXAMPLE);
        assert_eq!(fs::read_to_string(&path).unwrap(), EXAMPLE);
    }

    #[test]
    fn backup_before_import_does_not_overwrite_a_taken_name() {
        let dir = temp_dir("backup_taken");
        let path = dir.join("config.toml");
        fs::write(&path, "first").unwrap();
        let first = backup_before_import(&path).unwrap().unwrap();
        fs::write(&path, "second").unwrap();
        // The clock may tick between the two: take the name of the next second too.
        let first_name = first.to_str().unwrap();
        let (stem, secs) = first_name.rsplit_once('-').unwrap();
        let next = format!("{stem}-{}", secs.parse::<u64>().unwrap() + 1);
        fs::write(&next, "taken").unwrap();
        let second = backup_before_import(&path).unwrap().unwrap();
        // Whichever second it is, both names were taken.
        assert!(second.to_str().unwrap().ends_with("-1"), "{second:?}");
        assert_eq!(fs::read(&first).unwrap(), b"first");
        assert_eq!(fs::read(&second).unwrap(), b"second");
        assert_eq!(fs::read(&next).unwrap(), b"taken");
    }

    #[test]
    fn backup_before_import_without_a_file_is_none() {
        let dir = temp_dir("backup_none");
        assert_eq!(
            backup_before_import(&dir.join("config.toml")).unwrap(),
            None
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    }

    #[test]
    fn backup_before_import_of_a_link_copies_the_content() {
        let dir = temp_dir("backup_link");
        let (real, path) = (dir.join("dotfiles.toml"), dir.join("config.toml"));
        fs::write(&real, EXAMPLE).unwrap();
        std::os::unix::fs::symlink("dotfiles.toml", &path).unwrap();
        let backup = backup_before_import(&path).unwrap().unwrap();
        assert!(!fs::symlink_metadata(&backup).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(&backup).unwrap(), EXAMPLE);
    }

    #[test]
    fn backup_before_import_failure_is_an_error() {
        if is_root() {
            return;
        }
        let dir = temp_dir("backup_fail");
        let path = dir.join("config.toml");
        fs::write(&path, EXAMPLE).unwrap();
        set_mode(&dir, 0o555);
        let out = backup_before_import(&path);
        set_mode(&dir, 0o755);
        assert!(out.is_err(), "{out:?}");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[test]
    fn config_path_prefers_xdg_then_home() {
        let some = |s: &str| Some(OsString::from(s));
        assert_eq!(
            path_from(some("/x"), some("/h")),
            PathBuf::from("/x/hidra/config.toml")
        );
        assert_eq!(
            path_from(None, some("/h")),
            PathBuf::from("/h/.config/hidra/config.toml")
        );
        assert_eq!(
            path_from(some(""), some("/h")),
            PathBuf::from("/h/.config/hidra/config.toml")
        );
    }
}
