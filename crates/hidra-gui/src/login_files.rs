//! The files that go with the start at login, in the user's configuration: an autostart entry
//! for a desktop that never reaches `graphical-session.target`, and the user's "no".

use adw::glib;
use hidra_config::config_path;
use std::path::{Path, PathBuf};
use std::{fs, io};

const AUTOSTART_FILE: &str = "io.github.giorgiomedico.Hidra.Login.desktop";
/// It asks systemd first: whatever turned the units off (this app, `systemctl`, a removal of
/// the package) turned this off too. With the units already running it does nothing.
const AUTOSTART: &str =
    include_str!("../../../packaging/autostart/io.github.giorgiomedico.Hidra.Login.desktop");
/// Only the packages need the entry: units from source are the developer's own.
const PACKAGED_UNIT: &str = "/usr/lib/systemd/user/hidrad.service";
/// Beside the configuration, empty: the user turned the start at login off.
const TURNED_OFF_FILE: &str = "login-off";

/// Writes the autostart entry, or deletes it.
pub fn set_autostart(on: bool) -> io::Result<()> {
    let path = glib::user_config_dir()
        .join("autostart")
        .join(AUTOSTART_FILE);
    let packaged = Path::new(PACKAGED_UNIT).exists();
    put(&path, (on && packaged).then_some(AUTOSTART))
}

/// Whether the user said no to the start at login, the last time they chose.
pub fn turned_off() -> bool {
    turned_off_path().exists()
}

pub fn remember(on: bool) -> io::Result<()> {
    put(&turned_off_path(), (!on).then_some(""))
}

fn turned_off_path() -> PathBuf {
    config_path().with_file_name(TURNED_OFF_FILE)
}

/// `path` with `text` in it, or not there.
fn put(path: &Path, text: Option<&str>) -> io::Result<()> {
    let Some(text) = text else {
        return match fs::remove_file(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            done => done,
        };
    };
    path.parent().map_or(Ok(()), fs::create_dir_all)?;
    fs::write(path, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_written_and_deleted() {
        let root = std::env::temp_dir().join(format!("hidra-login-{}", std::process::id()));
        let path = root.join("autostart").join(AUTOSTART_FILE);
        put(&path, None).unwrap(); // not there: nothing to do
        for _ in 0..2 {
            put(&path, Some(AUTOSTART)).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), AUTOSTART);
        }
        // A file where the folder should be.
        assert!(put(&path.join("x"), Some("")).is_err());
        put(&path, None).unwrap();
        assert!(!path.exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_no_is_beside_the_configuration() {
        assert_eq!(turned_off_path().parent(), config_path().parent());
    }
}
