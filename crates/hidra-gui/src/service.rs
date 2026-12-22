//! The units of the service and of the top bar icon in the user's systemd, over the session
//! bus: start them, and read or change whether they start at login. The icon only follows: an
//! installation from source may not have its unit. The user never sees systemd's own messages:
//! they name the unit and its paths.

use crate::client::CALL_TIMEOUT;
use crate::login_files;
use adw::glib;
use hidra_config::lang::{Text, tr, txt};
use std::future::Future;
use std::io;
use zbus::{Connection, Proxy};

const UNIT: &str = "hidrad.service";
const TRAY_UNIT: &str = "hidra-tray.service";
const BUS: &str = "org.freedesktop.systemd1";
const PATH: &str = "/org/freedesktop/systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
/// `StartUnit` mode: queue the job, replacing a conflicting queued one.
const START_MODE: &str = "replace";

const CHANGE_REFUSED: Text = txt("The start at login could not be changed.");
pub const NOT_INSTALLED: Text = txt("The service is not installed correctly. Reinstall Hidra.");

/// Whether the service starts at login, as systemd's unit file state says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginState {
    On,
    Off,
    NotInstalled,
    /// The unit exists but cannot be enabled (masked, or no `[Install]`).
    Blocked,
}

/// Why a call to systemd did not work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    NotInstalled,
    NoAnswer,
    Refused,
}

impl Failure {
    /// What to say when the start at login could not be changed.
    pub fn on_change(self) -> Text {
        match self {
            Failure::NotInstalled => NOT_INSTALLED,
            Failure::NoAnswer | Failure::Refused => CHANGE_REFUSED,
        }
    }
}

/// What the "Start Hidra at login" switch shows.
#[derive(Debug, PartialEq, Eq)]
pub struct SwitchView {
    pub on: bool,
    pub enabled: bool,
    pub note: &'static str,
}

pub fn login_state(unit_file_state: &str) -> LoginState {
    match unit_file_state {
        "enabled" | "enabled-runtime" => LoginState::On,
        "disabled" | "linked" | "linked-runtime" | "indirect" => LoginState::Off,
        _ => LoginState::Blocked,
    }
}

/// A runtime link (in `/run`) is not removed by a plain disable.
fn needs_runtime_disable(unit_file_state: &str) -> bool {
    unit_file_state == "enabled-runtime"
}

pub fn switch_view(state: Result<LoginState, Failure>) -> SwitchView {
    let (on, enabled, note) = match state {
        Ok(LoginState::On) => (true, true, ""),
        Ok(LoginState::Off) => (false, true, ""),
        Ok(LoginState::NotInstalled) | Err(Failure::NotInstalled) => {
            (false, false, NOT_INSTALLED.tr())
        }
        Ok(LoginState::Blocked) => (
            false,
            false,
            tr("The system does not allow changing this setting."),
        ),
        Err(Failure::NoAnswer) => (false, false, crate::client::NO_ANSWER.tr()),
        Err(Failure::Refused) => (
            false,
            false,
            tr("The state of the service could not be read."),
        ),
    };
    SwitchView { on, enabled, note }
}

/// By the last part of the D-Bus error name. `ENOENT` is what `GetUnitFileState` answers
/// for a unit file that does not exist.
fn classify(name: &str) -> Failure {
    match name.rsplit('.').next().unwrap_or(name) {
        "NoSuchUnit" | "LoadFailed" | "FileNotFound" | "ENOENT" => Failure::NotInstalled,
        "NoReply" | "Timeout" => Failure::NoAnswer,
        _ => Failure::Refused,
    }
}

fn failure(e: zbus::Error) -> Failure {
    match e {
        zbus::Error::MethodError(name, msg, _) => {
            eprintln!("hidra: systemd: {name}: {}", msg.unwrap_or_default());
            classify(name.as_str())
        }
        other => {
            eprintln!("hidra: systemd: {other}");
            Failure::Refused
        }
    }
}

/// `call`'s result; `NoAnswer` if systemd does not answer in time.
async fn answered<T>(call: impl Future<Output = zbus::Result<T>>) -> Result<T, Failure> {
    glib::future_with_timeout(CALL_TIMEOUT, async { call.await.map_err(failure) })
        .await
        .unwrap_or(Err(Failure::NoAnswer))
}

#[derive(Clone)]
pub struct Systemd(Proxy<'static>);

impl Systemd {
    pub async fn new(conn: &Connection) -> Result<Systemd, Failure> {
        let proxy = Proxy::new(conn, BUS, PATH, MANAGER).await;
        proxy.map(Systemd).map_err(failure)
    }

    async fn file_state(&self, unit: &str) -> Result<String, Failure> {
        answered(self.0.call::<_, _, String>("GetUnitFileState", &(unit,))).await
    }

    pub async fn login_state(&self) -> Result<LoginState, Failure> {
        match self.file_state(UNIT).await {
            Ok(state) => Ok(login_state(&state)),
            Err(Failure::NotInstalled) => Ok(LoginState::NotInstalled),
            Err(f) => Err(f),
        }
    }

    /// Queues the start jobs; the daemon's bus name appearing is what says it worked.
    pub async fn start(&self) -> Result<(), Failure> {
        self.start_unit(UNIT).await?;
        self.start_tray().await;
        Ok(())
    }

    /// Does nothing if the icon is there. Hidra works without it: a failure is only logged.
    pub async fn start_tray(&self) {
        let _ = self.start_unit(TRAY_UNIT).await;
    }

    async fn start_unit(&self, unit: &str) -> Result<(), Failure> {
        answered(self.0.call_method("StartUnit", &(unit, START_MODE)))
            .await
            .map(drop)
    }

    async fn disable(&self, files: &[&str], runtime: bool) -> Result<(), Failure> {
        let files = files.to_vec();
        answered(self.0.call_method("DisableUnitFiles", &(&files, runtime)))
            .await
            .map(drop)
    }

    /// The user's decision: enables or disables the units for login, with the autostart entry
    /// that starts them where the units alone would not, then reloads systemd so it sees the
    /// change.
    pub async fn set_login(&self, on: bool) -> Result<(), Failure> {
        // First, and back if the unit does not follow: the two never disagree.
        login_files::set_autostart(on).map_err(unwritten)?;
        if let Err(e) = self.set_unit_login(UNIT, on).await {
            login_files::set_autostart(!on).map_err(unwritten)?;
            return Err(e);
        }
        let tray = self.set_unit_login(TRAY_UNIT, on).await;
        answered(self.0.call_method("Reload", &())).await?;
        if_installed(tray)?;
        // Not a failure of the switch: at worst the offer comes once more.
        let _ = login_files::remember(on).map_err(unwritten);
        Ok(())
    }

    async fn set_unit_login(&self, unit: &str, on: bool) -> Result<(), Failure> {
        // A `Vec`: zbus sends a fixed-size array as a struct, not as the `as` systemd wants.
        let files = vec![unit];
        if on {
            let args = (&files, false, false);
            answered(self.0.call_method("EnableUnitFiles", &args)).await?;
        } else {
            self.disable(&files, false).await?;
            if needs_runtime_disable(&self.file_state(unit).await?) {
                self.disable(&files, true).await?;
            }
        }
        Ok(())
    }
}

/// A unit that is not there has nothing to change.
fn if_installed(changed: Result<(), Failure>) -> Result<(), Failure> {
    match changed {
        Err(Failure::NotInstalled) => Ok(()),
        other => other,
    }
}

fn unwritten(e: io::Error) -> Failure {
    eprintln!("hidra: start at login: {e}");
    Failure::Refused
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_file_state_to_login_state() {
        for (s, want) in [
            ("enabled", LoginState::On),
            ("enabled-runtime", LoginState::On),
            ("disabled", LoginState::Off),
            ("linked", LoginState::Off),
            ("indirect", LoginState::Off),
            ("masked", LoginState::Blocked),
            ("static", LoginState::Blocked),
            ("", LoginState::Blocked),
            ("whatever", LoginState::Blocked),
        ] {
            assert_eq!(login_state(s), want, "{s}");
        }
    }

    #[test]
    fn only_a_runtime_link_needs_the_second_disable() {
        assert!(needs_runtime_disable("enabled-runtime"));
        for s in [
            "enabled",
            "disabled",
            "linked",
            "linked-runtime",
            "masked",
            "",
        ] {
            assert!(!needs_runtime_disable(s), "{s}");
        }
    }

    #[test]
    fn only_a_missing_icon_is_no_error() {
        assert_eq!(if_installed(Ok(())), Ok(()));
        assert_eq!(if_installed(Err(Failure::NotInstalled)), Ok(()));
        for f in [Failure::Refused, Failure::NoAnswer] {
            assert_eq!(if_installed(Err(f)), Err(f));
        }
    }

    #[test]
    fn login_state_to_switch() {
        let on = switch_view(Ok(LoginState::On));
        assert_eq!((on.on, on.enabled, on.note), (true, true, ""));
        let off = switch_view(Ok(LoginState::Off));
        assert_eq!((off.on, off.enabled, off.note), (false, true, ""));
        for gone in [Ok(LoginState::NotInstalled), Err(Failure::NotInstalled)] {
            let v = switch_view(gone);
            assert_eq!(
                (v.on, v.enabled, v.note),
                (false, false, NOT_INSTALLED.tr())
            );
        }
        for dead in [
            Ok(LoginState::Blocked),
            Err(Failure::NoAnswer),
            Err(Failure::Refused),
        ] {
            let v = switch_view(dead);
            assert!(!v.enabled && !v.on && !v.note.is_empty());
        }
    }

    #[test]
    fn systemd_error_names() {
        for (name, want) in [
            ("org.freedesktop.systemd1.NoSuchUnit", Failure::NotInstalled),
            ("org.freedesktop.systemd1.LoadFailed", Failure::NotInstalled),
            (
                "org.freedesktop.DBus.Error.FileNotFound",
                Failure::NotInstalled,
            ),
            ("System.Error.ENOENT", Failure::NotInstalled),
            ("org.freedesktop.DBus.Error.NoReply", Failure::NoAnswer),
            (
                "org.freedesktop.DBus.Error.ServiceUnknown",
                Failure::Refused,
            ),
            ("org.freedesktop.DBus.Error.AccessDenied", Failure::Refused),
            ("org.freedesktop.systemd1.UnitMasked", Failure::Refused),
        ] {
            assert_eq!(classify(name), want, "{name}");
        }
    }
}
