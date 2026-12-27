//! Follows the application in front, which the GNOME Shell extension publishes on the session
//! bus, and tells it to `State::set_active_app`. The extension publishes, `hidrad` follows: a
//! restarted `hidrad` reads the current value, and nothing here starts the extension's name.

use crate::state::State;
use crate::worker::lock;
use futures_util::StreamExt;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use zbus::connection::Builder;
use zbus::fdo::DBusProxy;
use zbus::{Connection, MatchRule, MessageStream, OwnedVariant, Proxy, message};

pub const SHELL_BUS_NAME: &str = "io.github.giorgiomedico.Hidra.Shell";
pub const SHELL_OBJECT_PATH: &str = "/io/github/giorgiomedico/Hidra/Shell";
pub const SHELL_INTERFACE: &str = "io.github.giorgiomedico.HidraShell1";
const PROPERTY: &str = "ActiveApp";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const BUS: &str = "org.freedesktop.DBus";

/// Longest wait for the extension to answer a read.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// Who owns the extension's name and what they last said.
#[derive(Default)]
pub struct Tracker {
    owner: Option<String>,
    app: String,
}

impl Tracker {
    /// A new owner starts with nothing said; the caller then reads its value.
    pub fn owner_changed(&mut self, owner: Option<String>) {
        self.owner = owner;
        self.app.clear();
    }

    /// Ignored unless `sender` is the unique name that owns the extension's name now.
    pub fn app_changed(&mut self, sender: &str, app: String) {
        if self.owner.as_deref() == Some(sender) {
            self.app = app;
        }
    }

    /// `None` when there is no extension or no application in front.
    pub fn active(&self) -> Option<String> {
        let said = self.owner.is_some() && !self.app.is_empty();
        said.then(|| self.app.clone())
    }
}

/// Starts following. Without a session bus, or without the extension, the default profile
/// stays in force; a failure is logged once, nothing is retried. Every change is passed on: the
/// worker waits for the focus to settle.
pub fn spawn(state: Arc<Mutex<State>>) {
    thread::spawn(move || {
        zbus::block_on(async {
            match Follower::subscribe().await {
                Ok(follower) => follower.run(&state).await,
                Err(e) => eprintln!("hidrad: not following the active application: {e}"),
            }
        });
    });
}

/// One connection, one ordered stream of the two kinds of signal that matter.
pub struct Follower {
    conn: Connection,
    messages: MessageStream,
    tracker: Tracker,
}

impl Follower {
    /// Subscribes first and asks second, so that nothing said in between is lost.
    pub async fn subscribe() -> zbus::Result<Follower> {
        // A stranger that owns the name and never answers must not hold this thread for good.
        let conn = Builder::session()
            .method_timeout(CALL_TIMEOUT)
            .build()
            .await?;
        let messages = MessageStream::from(&conn);
        let bus = DBusProxy::new(&conn).await?;
        let owner_rule = MatchRule::builder()
            .msg_type(message::Type::Signal)
            .sender(BUS)
            .interface(BUS)
            .member("NameOwnerChanged")
            .add_arg(SHELL_BUS_NAME)
            .build()?;
        // Whoever sends it: `handle` compares the sender with the owner.
        let property_rule = MatchRule::builder()
            .msg_type(message::Type::Signal)
            .interface(PROPERTIES)
            .member("PropertiesChanged")
            .path(SHELL_OBJECT_PATH)
            .build()?;
        bus.add_match_rule(owner_rule).await?;
        bus.add_match_rule(property_rule).await?;
        let mut follower = Follower {
            conn,
            messages,
            tracker: Tracker::default(),
        };
        // Calls are made to the unique name: they start nothing.
        let owner = bus
            .get_name_owner(SHELL_BUS_NAME.try_into()?)
            .await
            .ok()
            .map(|name| name.to_string());
        follower.new_owner(owner).await;
        Ok(follower)
    }

    /// Tells the state the value now and after every change, until the bus goes.
    pub async fn run(mut self, state: &Mutex<State>) {
        let mut told = self.tracker.active();
        lock(state).set_active_app(told.clone());
        while let Some(received) = self.messages.next().await {
            let msg = match received {
                Ok(msg) => msg,
                Err(e) => {
                    eprintln!("hidrad: lost the active application feed: {e}");
                    break;
                }
            };
            self.handle(&msg).await;
            let now = self.tracker.active();
            if now != told {
                told = now;
                lock(state).set_active_app(told.clone());
            }
        }
        // No feed, no application: the default profile, not the last one.
        lock(state).set_active_app(None);
    }

    async fn handle(&mut self, msg: &zbus::Message) {
        let header = msg.header();
        if header.message_type() != message::Type::Signal {
            return;
        }
        match header.member().map(|m| m.as_str()) {
            Some("NameOwnerChanged") => {
                let Ok((name, _old, new)) = msg.body().deserialize::<(String, String, String)>()
                else {
                    return;
                };
                if name == SHELL_BUS_NAME {
                    self.new_owner(Some(new).filter(|o| !o.is_empty())).await;
                }
            }
            Some("PropertiesChanged") => {
                let Some(sender) = header.sender().map(|s| s.to_string()) else {
                    return;
                };
                self.property_changed(&sender, msg);
            }
            _ => {}
        }
    }

    async fn new_owner(&mut self, owner: Option<String>) {
        self.tracker.owner_changed(owner.clone());
        if let Some(owner) = owner {
            self.read(&owner).await;
        }
    }

    fn property_changed(&mut self, sender: &str, msg: &zbus::Message) {
        type Body = (String, HashMap<String, OwnedVariant>, Vec<String>);
        let Ok((interface, mut changed, _)) = msg.body().deserialize::<Body>() else {
            return;
        };
        if interface != SHELL_INTERFACE {
            return;
        }
        // The extension always sends the value, never an invalidation: nothing to read here, and
        // nothing a stranger's signal can make this thread wait for.
        if let Some(Ok(app)) = changed.remove(PROPERTY).map(String::try_from) {
            self.tracker.app_changed(sender, app);
        }
    }

    /// An owner that does not answer counts as no application in front; the next change of
    /// owner or of the property corrects it. Not retried here.
    async fn read(&mut self, owner: &str) {
        match read_property(&self.conn, owner).await {
            Ok(app) => self.tracker.app_changed(owner, app),
            Err(e) => eprintln!("hidrad: cannot read {PROPERTY} from the shell extension: {e}"),
        }
    }
}

async fn read_property(conn: &Connection, owner: &str) -> zbus::Result<String> {
    let proxy = Proxy::new(conn, owner, SHELL_OBJECT_PATH, PROPERTIES).await?;
    let value: OwnedVariant = proxy.call("Get", &(SHELL_INTERFACE, PROPERTY)).await?;
    String::try_from(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::fixture;
    use hidra_config::BUS_NAME;
    use std::time::Instant;
    use zbus::fdo::RequestNameFlags;
    use zbus::{Variant, block_on};

    const SHELL: &str = ":1.7";

    fn app(id: &str) -> Option<String> {
        Some(id.to_string())
    }

    #[test]
    fn no_owner_means_no_app() {
        let mut t = Tracker::default();
        assert_eq!(t.active(), None);
        t.owner_changed(Some(SHELL.into()));
        assert_eq!(t.active(), None, "nothing said yet");
        t.app_changed(SHELL, "a.desktop".into());
        assert_eq!(t.active(), app("a.desktop"));
        t.owner_changed(None);
        assert_eq!(t.active(), None);
    }

    #[test]
    fn empty_value_means_no_app() {
        let mut t = Tracker::default();
        t.owner_changed(Some(SHELL.into()));
        t.app_changed(SHELL, "a.desktop".into());
        t.app_changed(SHELL, String::new());
        assert_eq!(t.active(), None);
    }

    #[test]
    fn only_the_owner_is_believed() {
        let mut t = Tracker::default();
        t.app_changed(":1.9", "early.desktop".into());
        assert_eq!(t.active(), None, "no owner yet");
        t.owner_changed(Some(SHELL.into()));
        t.app_changed(":1.9", "spoof.desktop".into());
        assert_eq!(t.active(), None);
        t.app_changed(SHELL, "a.desktop".into());
        t.app_changed(":1.9", "spoof.desktop".into());
        assert_eq!(t.active(), app("a.desktop"));
    }

    #[test]
    fn a_new_owner_forgets_the_old_value() {
        let mut t = Tracker::default();
        t.owner_changed(Some(SHELL.into()));
        t.app_changed(SHELL, "a.desktop".into());
        t.owner_changed(Some(":1.8".into()));
        assert_eq!(t.active(), None);
        // The old owner's late word is not the new one's.
        t.app_changed(SHELL, "a.desktop".into());
        assert_eq!(t.active(), None);
    }

    /// What the extension serves: one property, read from a shared cell.
    struct FakeShell(Arc<Mutex<String>>);

    #[zbus::interface(name = "io.github.giorgiomedico.HidraShell1")]
    impl FakeShell {
        #[zbus(property)]
        fn active_app(&self) -> String {
            self.0.lock().unwrap().clone()
        }
    }

    struct Publisher {
        conn: Connection,
        cell: Arc<Mutex<String>>,
    }

    impl Publisher {
        /// Serves the object, then owns the name, as the extension does.
        fn start(app: &str) -> Publisher {
            let cell = Arc::new(Mutex::new(app.to_string()));
            let shell = FakeShell(cell.clone());
            let conn = block_on(async {
                let served = Builder::session().serve_at(SHELL_OBJECT_PATH, shell);
                let conn = served.build().await.unwrap();
                conn.request_name_with_flags(SHELL_BUS_NAME, RequestNameFlags::DO_NOT_QUEUE)
                    .await
                    .unwrap();
                conn
            });
            Publisher { conn, cell }
        }

        fn say(&self, app: &str) {
            *self.cell.lock().unwrap() = app.to_string();
            let changed = HashMap::from([(PROPERTY, Variant::from(app))]);
            emit_changed(&self.conn, &changed, &[]);
        }

        fn stop(self) {
            block_on(self.conn.release_name(SHELL_BUS_NAME)).unwrap();
        }
    }

    fn emit_changed(conn: &Connection, changed: &HashMap<&str, Variant<'_>>, invalid: &[&str]) {
        let body = (SHELL_INTERFACE, changed, invalid);
        block_on(conn.emit_signal(
            None::<()>,
            SHELL_OBJECT_PATH,
            PROPERTIES,
            "PropertiesChanged",
            &body,
        ))
        .unwrap();
    }

    /// Waits for what the follower, a thread of its own, has told the state.
    fn expect_app(state: &Arc<Mutex<State>>, want: Option<&str>) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let now = lock(state).active_app.clone();
            if now.as_deref() == want {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "active app {now:?}, wanted {want:?}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// The follower against a fake extension on a real bus: it comes later, says things,
    /// is spoofed, goes, and comes back.
    #[test]
    #[ignore = "needs a private bus that cannot start services: dbus-run-session --config-file=<a session bus config with no servicedir and no standard_session_servicedirs> -- <this test binary> --ignored follows_the_extension, with a temporary HOME; never the real session bus, where an installed hidrad could be started"]
    fn follows_the_extension() {
        let activatable = block_on(async {
            let client = Connection::session().await.unwrap();
            let bus = DBusProxy::new(&client).await.unwrap();
            bus.list_activatable_names().await.unwrap()
        });
        for name in [BUS_NAME, SHELL_BUS_NAME] {
            assert!(
                !activatable.iter().any(|n| n.as_str() == name),
                "this bus can start {name}: use a private bus without service directories"
            );
        }
        let f = fixture("follow", false, false);
        let state = f.api.state.clone();
        // Subscribed before the extension is there, as at login.
        let follower = block_on(Follower::subscribe()).unwrap();
        let followed = state.clone();
        thread::spawn(move || block_on(follower.run(&followed)));
        expect_app(&state, None);

        let shell = Publisher::start("a.desktop");
        expect_app(&state, Some("a.desktop"));
        shell.say("wm-class:B");
        expect_app(&state, Some("wm-class:B"));

        // Not the owner: believed by nobody.
        let spoof = block_on(Connection::session()).unwrap();
        emit_changed(
            &spoof,
            &HashMap::from([(PROPERTY, Variant::from("evil.desktop"))]),
            &[],
        );
        thread::sleep(Duration::from_millis(300));
        expect_app(&state, Some("wm-class:B"));
        shell.say("c.desktop");
        expect_app(&state, Some("c.desktop"));

        // An invalidation from a stranger makes nobody read anything and changes nothing.
        emit_changed(&spoof, &HashMap::new(), &[PROPERTY]);
        shell.say("d.desktop");
        expect_app(&state, Some("d.desktop"));

        shell.say("");
        expect_app(&state, None);
        shell.say("e.desktop");
        expect_app(&state, Some("e.desktop"));
        shell.stop();
        expect_app(&state, None);

        let again = Publisher::start("f.desktop");
        expect_app(&state, Some("f.desktop"));
        drop(again);
        expect_app(&state, None);
    }
}
