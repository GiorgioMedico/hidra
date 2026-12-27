//! Whether GNOME Shell's extension of Hidra is there and on, so the profiles per application
//! can switch. It is asked of GNOME Shell on the session bus (`org.gnome.Shell.Extensions`);
//! every call is asynchronous and has a time limit, and the window never waits for them.
//! The app turns the extension on only when the user clicks; it never turns on, or off, the
//! extensions of the user as a whole.

use crate::client::{CALL_TIMEOUT, answered_within};
use futures_util::{Stream, StreamExt, stream};
use hidra_config::lang::{Text, txt};
use std::collections::HashMap;
use zbus::proxy::{Builder, CacheProperties};
use zbus::{Connection, OwnedVariant, Proxy, fdo};

/// The uuid of `gnome-extension/`.
pub const UUID: &str = "hidra@hidra-project";
const SHELL: &str = "org.gnome.Shell";
// The interface is served on the shell's own object, not under `/org/gnome/Shell/Extensions`.
const PATH: &str = "/org/gnome/Shell";
const INTERFACE: &str = "org.gnome.Shell.Extensions";

const NOT_GNOME: Text = txt("Switching by application works only on GNOME for now.");
const NOT_INSTALLED: Text = txt("Log out and back in to finish the installation of the profiles.");
const OFF: Text = txt("Profiles by application do not switch: the Hidra extension is off.");
const ALL_OFF: Text = txt(
    "Profiles by application do not switch: extensions are turned off in GNOME. Turn them on in the Extensions app.",
);
const BROKEN: Text = txt(
    "Profiles by application do not switch: GNOME Shell could not run the Hidra extension. Log out and back in, and if it stays, reinstall Hidra.",
);
const OUT_OF_DATE: Text = txt(
    "Profiles by application do not switch: the Hidra extension does not fit this version of GNOME. Update Hidra.",
);
const TURN_ON: Text = txt("Turn on");
pub const NOT_TURNED_ON: Text = txt("The extension could not be turned on.");

/// An extension's state as GNOME Shell numbers it (`GetExtensionInfo`, `state`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtState {
    Active,
    Inactive,
    Error,
    OutOfDate,
    /// Downloading, starting or stopping: it will say when it is done.
    Changing,
}

impl ExtState {
    /// `None`: a number the shell does not define (and `UNINSTALLED`, 99): nothing is installed.
    fn of(number: f64) -> Option<ExtState> {
        match number as i64 {
            1 => Some(ExtState::Active),
            2 | 6 => Some(ExtState::Inactive),
            3 => Some(ExtState::Error),
            4 => Some(ExtState::OutOfDate),
            5 | 7 | 8 => Some(ExtState::Changing),
            _ => None,
        }
    }
}

/// What was read from the shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    /// `None` when the shell has no such property (an older one).
    pub user_extensions: Option<bool>,
    /// `None`: the shell does not know the extension.
    pub state: Option<ExtState>,
}

/// Whether the profiles can switch, and if not, why.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Switching {
    /// Not asked yet, no answer, or the extension is changing state: nothing to say.
    #[default]
    Unknown,
    Works,
    NotGnome,
    /// Installed, but this session's shell has not looked for it yet.
    NotInstalled,
    Off,
    /// The user turned off all user extensions.
    AllOff,
    Broken,
    OutOfDate,
}

/// A line under the bar of applications.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    pub text: Text,
    /// The label of the button, if the line has one.
    pub button: Option<Text>,
}

impl Switching {
    pub fn line(self) -> Option<Line> {
        let (text, button) = match self {
            Switching::Unknown | Switching::Works => return None,
            Switching::NotGnome => (NOT_GNOME, None),
            Switching::NotInstalled => (NOT_INSTALLED, None),
            Switching::Off => (OFF, Some(TURN_ON)),
            Switching::AllOff => (ALL_OFF, None),
            Switching::Broken => (BROKEN, None),
            Switching::OutOfDate => (OUT_OF_DATE, None),
        };
        Some(Line { text, button })
    }
}

pub fn judge(r: &Reading) -> Switching {
    match r.state {
        None => Switching::NotInstalled,
        Some(ExtState::Error) => Switching::Broken,
        Some(ExtState::OutOfDate) => Switching::OutOfDate,
        Some(ExtState::Changing) => Switching::Unknown,
        Some(_) if r.user_extensions == Some(false) => Switching::AllOff,
        Some(ExtState::Active) => Switching::Works,
        Some(ExtState::Inactive) => Switching::Off,
    }
}

fn number(value: &OwnedVariant) -> Option<f64> {
    f64::try_from(value)
        .ok()
        .or_else(|| u32::try_from(value).ok().map(f64::from))
        .or_else(|| i32::try_from(value).ok().map(f64::from))
}

/// The state in an answer of `GetExtensionInfo`; an empty one is an extension the shell does
/// not know.
fn state_of(info: &HashMap<String, OwnedVariant>) -> Result<Option<ExtState>, String> {
    match info.get("state") {
        None if info.is_empty() => Ok(None),
        None => Err("the extension's info has no state".into()),
        Some(v) => number(v)
            .map(ExtState::of)
            .ok_or_else(|| "the extension's state is not a number".into()),
    }
}

async fn proxy<'c>(conn: &'c Connection) -> zbus::Result<Proxy<'c>> {
    Builder::new(conn)
        .destination(SHELL)
        .path(PATH)
        .interface(INTERFACE)
        // Read afresh each time: a cached value would be the one before the change.
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

/// The extension's state in the shell `proxy` talks to.
async fn read_from(proxy: &Proxy<'_>) -> Result<Reading, String> {
    let call = async {
        let info: HashMap<String, OwnedVariant> = proxy
            .call("GetExtensionInfo", &(UUID,))
            .await
            .map_err(|e| e.to_string())?;
        // A shell without the property is an old one: all its extensions are on.
        let user_extensions = proxy.get_property("UserExtensionsEnabled").await.ok();
        Ok(Reading {
            user_extensions,
            state: state_of(&info)?,
        })
    };
    answered_within(CALL_TIMEOUT, call).await
}

/// Whether the profiles can switch now. A shell that cannot be asked says nothing (and the
/// cause goes to the log).
pub async fn read(conn: &Connection) -> Switching {
    match gnome_present(conn).await {
        Ok(false) => return Switching::NotGnome,
        Ok(true) => {}
        Err(e) => {
            eprintln!("hidra: cannot ask the bus for GNOME Shell: {e}");
            return Switching::Unknown;
        }
    }
    let reading = match proxy(conn).await {
        Ok(p) => read_from(&p).await,
        Err(e) => Err(e.to_string()),
    };
    match reading {
        Ok(r) => judge(&r),
        Err(e) => {
            eprintln!("hidra: cannot read the state of the extension: {e}");
            Switching::Unknown
        }
    }
}

async fn gnome_present(conn: &Connection) -> Result<bool, String> {
    let ask = async {
        let bus = fdo::DBusProxy::new(conn).await?;
        Ok::<_, zbus::Error>(bus.name_has_owner(SHELL.try_into()?).await?)
    };
    answered_within(CALL_TIMEOUT, async { ask.await.map_err(|e| e.to_string()) }).await
}

async fn enable_with(proxy: &Proxy<'_>) -> Result<(), String> {
    let call = async {
        let done: bool = proxy
            .call("EnableExtension", &(UUID,))
            .await
            .map_err(|e| e.to_string())?;
        done.then_some(()).ok_or_else(|| "the shell refused".into())
    };
    answered_within(CALL_TIMEOUT, call).await
}

/// Turns the extension on (only ever from a click). The answer is a line for the log; the
/// state follows through `changes`.
pub async fn enable(conn: &Connection) -> Result<(), String> {
    let proxy = proxy(conn).await.map_err(|e| e.to_string())?;
    enable_with(&proxy).await
}

/// A tick whenever the answer of `read` may have changed: the shell comes or goes, an extension
/// changes state, or the user turns all extensions on or off.
pub async fn changes(conn: &Connection) -> zbus::Result<impl Stream<Item = ()> + use<>> {
    let bus = fdo::DBusProxy::new(conn).await?;
    let owner = bus
        .receive_name_owner_changed_with_args(&[(0, SHELL)])
        .await?;
    let extension = proxy(conn).await?;
    let states = extension.receive_signal("ExtensionStateChanged").await?;
    let properties = fdo::PropertiesProxy::builder(conn)
        .destination(SHELL)
        .path(PATH)
        .build()
        .await?;
    let properties = properties.receive_properties_changed().await?;
    let ticks = stream::select(owner.map(|_| ()), states.map(|_| ()));
    Ok(stream::select(ticks, properties.map(|_| ())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use zbus::{Str, Variant, interface};

    /// Written out, not taken from the code: a wrong path in both would pass (a real GNOME
    /// Shell serves the extensions interface on `/org/gnome/Shell`).
    const SHELL_PATH: &str = "/org/gnome/Shell";

    fn reading(user: Option<bool>, state: Option<ExtState>) -> Switching {
        judge(&Reading {
            user_extensions: user,
            state,
        })
    }

    #[test]
    fn nothing_is_said_while_it_works_or_is_not_known() {
        assert_eq!(Switching::default().line(), None);
        assert_eq!(
            reading(Some(true), Some(ExtState::Active)),
            Switching::Works
        );
        assert_eq!(Switching::Works.line(), None);
        assert_eq!(reading(None, Some(ExtState::Active)), Switching::Works);
        // Starting or stopping: it says when it is done.
        assert_eq!(
            reading(Some(true), Some(ExtState::Changing)),
            Switching::Unknown
        );
    }

    #[test]
    fn each_state_that_does_not_switch_has_its_own_line() {
        let lines = [
            (reading(Some(true), None), NOT_INSTALLED, false),
            (reading(Some(true), Some(ExtState::Inactive)), OFF, true),
            (
                reading(Some(false), Some(ExtState::Inactive)),
                ALL_OFF,
                false,
            ),
            (reading(Some(true), Some(ExtState::Error)), BROKEN, false),
            (
                reading(Some(true), Some(ExtState::OutOfDate)),
                OUT_OF_DATE,
                false,
            ),
            (Switching::NotGnome, NOT_GNOME, false),
        ];
        for (state, text, button) in lines {
            let line = state.line().expect("a line");
            assert_eq!(line.text, text);
            assert_eq!(line.button.is_some(), button, "{state:?}");
        }
    }

    #[test]
    fn only_the_off_extension_gets_a_button_and_all_off_never_is_turned_on_for_the_user() {
        assert_eq!(Switching::Off.line().and_then(|l| l.button), Some(TURN_ON));
        assert_eq!(Switching::AllOff.line().and_then(|l| l.button), None);
    }

    #[test]
    fn a_broken_or_old_extension_is_said_also_when_extensions_are_off() {
        assert_eq!(
            reading(Some(false), Some(ExtState::Error)),
            Switching::Broken
        );
        assert_eq!(reading(Some(false), None), Switching::NotInstalled);
    }

    #[test]
    fn the_shells_state_numbers() {
        let of = |n: f64| ExtState::of(n);
        assert_eq!(of(1.0), Some(ExtState::Active));
        assert_eq!(
            (of(2.0), of(6.0)),
            (Some(ExtState::Inactive), Some(ExtState::Inactive))
        );
        assert_eq!(of(3.0), Some(ExtState::Error));
        assert_eq!(of(4.0), Some(ExtState::OutOfDate));
        assert_eq!(
            (of(5.0), of(7.0), of(8.0)),
            (
                Some(ExtState::Changing),
                Some(ExtState::Changing),
                Some(ExtState::Changing)
            )
        );
        assert_eq!((of(99.0), of(0.0)), (None, None));
    }

    /// The part of the shell's interface the app uses, as the installed XML declares it
    /// (`/usr/share/dbus-1/interfaces/org.gnome.Shell.Extensions.xml`).
    struct FakeShell {
        state: Arc<Mutex<Option<f64>>>,
        user_extensions: bool,
        asked: Arc<Mutex<Vec<String>>>,
    }

    #[interface(name = "org.gnome.Shell.Extensions")]
    impl FakeShell {
        fn get_extension_info(&self, uuid: String) -> HashMap<String, OwnedVariant> {
            self.asked.lock().unwrap().push(format!("info {uuid}"));
            let mut info = HashMap::new();
            if let Some(state) = *self.state.lock().unwrap() {
                let text = |s: &str| Variant::from(Str::from(s.to_string())).try_into().unwrap();
                info.insert("uuid".to_string(), text(&uuid));
                info.insert(
                    "state".to_string(),
                    Variant::from(state).try_into().unwrap(),
                );
            }
            info
        }

        fn enable_extension(&mut self, uuid: String) -> bool {
            self.asked.lock().unwrap().push(format!("enable {uuid}"));
            *self.state.lock().unwrap() = Some(1.0);
            true
        }

        #[zbus(property)]
        fn user_extensions_enabled(&self) -> bool {
            self.user_extensions
        }
    }

    fn fake(state: Option<f64>, user_extensions: bool) -> (FakeShell, Arc<Mutex<Vec<String>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let shell = FakeShell {
            state: Arc::new(Mutex::new(state)),
            user_extensions,
            asked: asked.clone(),
        };
        (shell, asked)
    }

    /// What `read` makes of the fake, and what the fake was asked.
    fn ask(state: Option<f64>, user_extensions: bool) -> (Switching, Vec<String>) {
        crate::p2p::block_on(async {
            let (shell, asked) = fake(state, user_extensions);
            let (_server, client) = crate::p2p::pair(SHELL_PATH, shell).await;
            let proxy = proxy(&client).await.unwrap();
            let reading = read_from(&proxy).await.unwrap();
            let asked = asked.lock().unwrap().clone();
            (judge(&reading), asked)
        })
    }

    #[test]
    fn the_extension_is_read_by_its_uuid_from_what_the_shell_answers() {
        let (state, asked) = ask(Some(1.0), true);
        assert_eq!(state, Switching::Works);
        assert_eq!(asked, [format!("info {UUID}")]);
        assert_eq!(ask(Some(2.0), true).0, Switching::Off);
        assert_eq!(ask(Some(2.0), false).0, Switching::AllOff);
        assert_eq!(ask(Some(3.0), true).0, Switching::Broken);
        assert_eq!(ask(Some(4.0), true).0, Switching::OutOfDate);
        // An empty answer is an extension the shell has not found.
        assert_eq!(ask(None, true).0, Switching::NotInstalled);
    }

    #[test]
    fn turning_it_on_asks_for_that_extension_and_nothing_else() {
        crate::p2p::block_on(async {
            let (shell, asked) = fake(Some(2.0), true);
            let (_server, client) = crate::p2p::pair(SHELL_PATH, shell).await;
            enable(&client).await.unwrap();
            assert_eq!(asked.lock().unwrap().as_slice(), [format!("enable {UUID}")]);
            let proxy = proxy(&client).await.unwrap();
            assert_eq!(judge(&read_from(&proxy).await.unwrap()), Switching::Works);
        });
    }

    #[test]
    fn a_shell_that_serves_nothing_ends_in_an_error_not_a_wait() {
        crate::p2p::block_on(async {
            struct Other;
            #[interface(name = "org.example.Other")]
            impl Other {}
            let (_server, client) = crate::p2p::pair("/other", Other).await;
            let proxy = proxy(&client).await.unwrap();
            assert!(read_from(&proxy).await.is_err());
            assert!(enable_with(&proxy).await.is_err());
        });
    }

    /// The app's own code against a real GNOME Shell on a private bus (see the task 3 report
    /// for how it is started); prints what it makes of it. `HIDRA_SHELL_ENABLE=1` also clicks
    /// "Turn on". Refuses any bus that is not under /tmp.
    #[test]
    #[ignore = "needs a real gnome-shell on a private session bus"]
    fn against_a_real_shell() {
        let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_default();
        assert!(
            address.starts_with("unix:path=/tmp/") || address.starts_with("unix:abstract=/tmp/"),
            "not a private bus: {address}"
        );
        crate::p2p::block_on(async {
            let conn = Connection::session().await.unwrap();
            if std::env::var("HIDRA_SHELL_ENABLE").is_ok() {
                let mut ticks = Box::pin(changes(&conn).await.unwrap());
                println!("ENABLE: {:?}", enable(&conn).await);
                let tick = answered_within(Duration::from_secs(5), async {
                    ticks.next().await.ok_or_else(|| "closed".to_string())
                })
                .await;
                println!("TICK: {tick:?}");
            }
            println!("SWITCHING: {:?}", read(&conn).await);
        });
    }
}
