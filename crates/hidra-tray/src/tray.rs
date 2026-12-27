//! The StatusNotifierItem and its menu, over `ksni`.

use crate::model::{self, State};
use ksni::menu::{MenuItem, StandardItem};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const APP_BINARY: &str = "hidra";
const TRAY_ID: &str = "hidra-tray";
const TITLE: &str = "Hidra";
/// The Hidra symbolic icon, in every state.
const APP_ICON: &str = "io.github.giorgiomedico.Hidra-symbolic";
/// Folder of the icon when it is not installed (running from the source tree).
const ICONS_DIR_VAR: &str = "HIDRA_ICONS_DIR";

#[derive(Default)]
pub struct HidraTray {
    pub state: State,
}

impl ksni::Tray for HidraTray {
    // A left click opens the menu at once: with an `Activate` method GNOME's extension
    // waits out the double-click time first.
    const MENU_ON_ACTIVATE: bool = true;

    fn id(&self) -> String {
        TRAY_ID.into()
    }

    fn title(&self) -> String {
        TITLE.into()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::Hardware
    }

    fn icon_name(&self) -> String {
        APP_ICON.into()
    }

    fn icon_theme_path(&self) -> String {
        icons_dir(std::env::var_os(ICONS_DIR_VAR))
    }

    // Read by screen readers.
    fn icon_accessible_desc(&self) -> String {
        self.state.lines().join(", ")
    }

    fn x_ayatana_label(&self) -> String {
        self.state.label()
    }

    fn x_ayatana_label_guide(&self) -> String {
        model::LABEL_GUIDE.into()
    }

    /// Middle click.
    fn secondary_activate(&mut self, _x: i32, _y: i32, token: Option<String>) {
        open_hidra(token);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let enabled = self.state.has_devices();
        let mut items: Vec<MenuItem<Self>> = self
            .state
            .lines()
            .into_iter()
            .map(|line| {
                StandardItem {
                    label: escape(&line),
                    enabled,
                    activate: Box::new(|_, token| open_hidra(token)),
                    ..Default::default()
                }
                .into()
            })
            .collect();
        items.push(MenuItem::Separator);
        items.push(
            StandardItem {
                label: model::OPEN_APP.tr().into(),
                activate: Box::new(|_, token| open_hidra(token)),
                ..Default::default()
            }
            .into(),
        );
        items.push(
            StandardItem {
                label: model::QUIT.tr().into(),
                activate: Box::new(|_, _| std::process::exit(0)),
                ..Default::default()
            }
            .into(),
        );
        items
    }
}

/// Where the host looks for the icon besides the theme; empty (what `ksni` sends by default)
/// for an installed one.
fn icons_dir(env: Option<OsString>) -> String {
    env.map_or_else(String::new, |dir| dir.to_string_lossy().into_owned())
}

/// dbusmenu reads `_` as an access key marker; `__` is a literal one.
fn escape(label: &str) -> String {
    label.replace('_', "__")
}

/// `hidra` next to this executable if it is there, else the one in `PATH`.
fn app_program(exe: &Path) -> PathBuf {
    let sibling = exe.with_file_name(APP_BINARY);
    if sibling.is_file() {
        sibling
    } else {
        PathBuf::from(APP_BINARY)
    }
}

/// Starts `hidra` detached. The app is single-instance: a second start raises its window.
fn open_hidra(token: Option<String>) {
    let program = std::env::current_exe()
        .map(|exe| app_program(&exe))
        .unwrap_or_else(|_| PathBuf::from(APP_BINARY));
    let mut cmd = Command::new(&program);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Its own process group: closing the tray or its terminal does not close the app.
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    // Lets the window come to the front on Wayland.
    if let Some(token) = token {
        cmd.env("XDG_ACTIVATION_TOKEN", token);
    }
    match cmd.spawn() {
        // A second start exits at once; reap it so it is not left a zombie.
        Ok(mut child) => {
            std::thread::spawn(move || child.wait().map(drop));
        }
        Err(e) => eprintln!("hidra-tray: cannot start {}: {e}", program.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidra_config::{BatteryView, DeviceView};
    use ksni::Tray;

    fn device(online: bool, percent: u8, charging: &str) -> State {
        let json = include_str!("../tests/fixtures/device.json");
        let mut d: DeviceView = serde_json::from_str(json).unwrap();
        d.online = online;
        d.battery = Some(BatteryView {
            percent,
            level: "Good".into(),
            charging: charging.into(),
        });
        State::Up(vec![d])
    }

    #[test]
    fn the_icon_is_always_the_logo() {
        for state in [
            State::Down,
            State::Loading,
            State::Up(vec![]),
            device(true, 5, "Discharging"),
            device(true, 60, "Charging"),
            device(false, 60, "Discharging"),
        ] {
            let tray = HidraTray { state };
            assert_eq!(
                tray.icon_name(),
                "io.github.giorgiomedico.Hidra-symbolic",
                "{:?}",
                tray.state
            );
        }
    }

    #[test]
    fn icons_come_from_the_theme_unless_a_folder_is_given() {
        assert_eq!(icons_dir(None), "");
        assert_eq!(icons_dir(Some("/src/data/icons".into())), "/src/data/icons");
    }

    #[test]
    fn underscores_are_escaped_for_the_menu() {
        assert_eq!(escape("MX_Keys S"), "MX__Keys S");
        assert_eq!(escape("MX Master 3S: 50%"), "MX Master 3S: 50%");
    }

    #[test]
    fn app_is_looked_up_next_to_the_tray_first() {
        let dir = std::env::temp_dir().join(format!("hidra-tray-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("hidra-tray");
        assert_eq!(app_program(&exe), PathBuf::from("hidra"));
        std::fs::write(dir.join("hidra"), "").unwrap();
        assert_eq!(app_program(&exe), dir.join("hidra"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
