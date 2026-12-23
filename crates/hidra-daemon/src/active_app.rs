//! Follows the application in front, which the GNOME Shell extension publishes on the session
//! bus, and tells it to `State::set_active_app`. The extension publishes, `hidrad` follows: a
//! restarted `hidrad` reads the current value, and nothing here starts the extension's name.

use crate::state::State;
use crate::worker::lock;
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use zbus::blocking::connection::Builder;
use zbus::blocking::fdo::DBusProxy;
use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::zvariant::OwnedValue;
use zbus::{MatchRule, message};

pub const SHELL_BUS_NAME: &str = "io.github.giorgiomedico.Hidra.Shell";
pub const SHELL_OBJECT_PATH: &str = "/io/github/giorgiomedico/Hidra/Shell";
pub const SHELL_INTERFACE: &str = "io.github.giorgiomedico.HidraShell1";
const PROPERTY: &str = "ActiveApp";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const BUS: &str = "org.freedesktop.DBus";

/// Longest wait for the extension to answer a read.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the focus must stay put before it counts.
pub const SETTLE: Duration = Duration::from_millis(150);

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

/// `first`, then whatever replaces it until nothing arrives for `quiet`: the last value.
pub fn settle(
    rx: &Receiver<Option<String>>,
    first: Option<String>,
    quiet: Duration,
) -> Option<String> {
    let mut last = first;
    loop {
        match rx.recv_timeout(quiet) {
            Ok(next) => last = next,
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return last,
        }
    }
}

/// Starts following. Without a session bus, or without the extension, the default profile
/// stays in force; a failure is logged once, nothing is retried.
pub fn spawn(state: Arc<Mutex<State>>) {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || apply_settled(&state, &rx));
    thread::spawn(move || match Follower::subscribe() {
        Ok(follower) => follower.run(&tx),
        Err(e) => eprintln!("hidrad: not following the active application: {e}"),
    });
}

/// Gives the state each value the focus settled on.
fn apply_settled(state: &Mutex<State>, rx: &Receiver<Option<String>>) {
    for first in rx {
        let app = settle(rx, first, SETTLE);
        lock(state).set_active_app(app);
    }
}

/// One connection, one ordered stream of the two kinds of signal that matter.
pub struct Follower {
    conn: Connection,
    messages: MessageIterator,
    tracker: Tracker,
}

impl Follower {
    /// Subscribes first and asks second, so that nothing said in between is lost.
    pub fn subscribe() -> zbus::Result<Follower> {
        // A stranger that owns the name and never answers must not hold this thread for good.
        let conn = Builder::session()?.method_timeout(CALL_TIMEOUT).build()?;
        let messages = MessageIterator::from(conn.clone());
        let bus = DBusProxy::new(&conn)?;
        let owner_rule = MatchRule::builder()
            .msg_type(message::Type::Signal)
            .sender(BUS)?
            .interface(BUS)?
            .member("NameOwnerChanged")?
            .add_arg(SHELL_BUS_NAME)?
            .build();
        // Whoever sends it: `handle` compares the sender with the owner.
        let property_rule = MatchRule::builder()
            .msg_type(message::Type::Signal)
            .interface(PROPERTIES)?
            .member("PropertiesChanged")?
            .path(SHELL_OBJECT_PATH)?
            .build();
        bus.add_match_rule(owner_rule)?;
        bus.add_match_rule(property_rule)?;
        let mut follower = Follower {
            conn,
            messages,
            tracker: Tracker::default(),
        };
        // Calls are made to the unique name: they start nothing.
        let owner = bus
            .get_name_owner(SHELL_BUS_NAME.try_into()?)
            .ok()
            .map(|name| name.to_string());
        follower.new_owner(owner);
        Ok(follower)
    }

    /// Sends the value now and after every change, until the bus goes or `tx` has no receiver.
    pub fn run(mut self, tx: &Sender<Option<String>>) {
        let mut sent = self.tracker.active();
        if tx.send(sent.clone()).is_err() {
            return;
        }
        while let Some(received) = self.messages.next() {
            let msg = match received {
                Ok(msg) => msg,
                Err(e) => {
                    eprintln!("hidrad: lost the active application feed: {e}");
                    break;
                }
            };
            self.handle(&msg);
            let now = self.tracker.active();
            if now != sent {
                sent = now.clone();
                if tx.send(now).is_err() {
                    return;
                }
            }
        }
        // No feed, no application: the default profile, not the last one.
        let _ = tx.send(None);
    }

    fn handle(&mut self, msg: &zbus::Message) {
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
                    self.new_owner(Some(new).filter(|o| !o.is_empty()));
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

    fn new_owner(&mut self, owner: Option<String>) {
        self.tracker.owner_changed(owner.clone());
        if let Some(owner) = owner {
            self.read(&owner);
        }
    }

    fn property_changed(&mut self, sender: &str, msg: &zbus::Message) {
        type Body = (String, HashMap<String, OwnedValue>, Vec<String>);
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
    fn read(&mut self, owner: &str) {
        match read_property(&self.conn, owner) {
            Ok(app) => self.tracker.app_changed(owner, app),
            Err(e) => eprintln!("hidrad: cannot read {PROPERTY} from the shell extension: {e}"),
        }
    }
}

fn read_property(conn: &Connection, owner: &str) -> zbus::Result<String> {
    let proxy = Proxy::new(conn, owner, SHELL_OBJECT_PATH, PROPERTIES)?;
    let value: OwnedValue = proxy.call("Get", &(SHELL_INTERFACE, PROPERTY))?;
    Ok(String::try_from(value)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::fixture;
    use hidra_config::BUS_NAME;
    use std::time::Instant;
    use zbus::fdo::RequestNameFlags;
    use zbus::zvariant::Value;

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

    #[test]
    fn a_burst_settles_on_the_last_value() {
        let (tx, rx) = mpsc::channel();
        for id in ["b", "c", "d"] {
            tx.send(app(id)).unwrap();
        }
        assert_eq!(settle(&rx, app("a"), Duration::from_millis(30)), app("d"));
        assert!(rx.try_recv().is_err(), "all of the burst was taken");
    }

    #[test]
    fn a_pause_ends_the_burst() {
        let (tx, rx) = mpsc::channel();
        let sender = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            tx.send(app("late")).unwrap();
        });
        assert_eq!(settle(&rx, app("a"), Duration::from_millis(30)), app("a"));
        assert_eq!(rx.recv().unwrap(), app("late"));
        sender.join().unwrap();
    }

    #[test]
    fn a_closed_channel_still_gives_the_last_value() {
        let (tx, rx) = mpsc::channel();
        tx.send(None).unwrap();
        drop(tx);
        assert_eq!(settle(&rx, app("a"), Duration::from_secs(5)), None);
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
            let conn = zbus::blocking::connection::Builder::session()
                .unwrap()
                .serve_at(SHELL_OBJECT_PATH, FakeShell(cell.clone()))
                .unwrap()
                .build()
                .unwrap();
            conn.request_name_with_flags(SHELL_BUS_NAME, RequestNameFlags::DoNotQueue.into())
                .unwrap();
            Publisher { conn, cell }
        }

        fn say(&self, app: &str) {
            *self.cell.lock().unwrap() = app.to_string();
            let changed = HashMap::from([(PROPERTY, Value::from(app))]);
            emit_changed(&self.conn, &changed, &[]);
        }

        fn stop(self) {
            self.conn.release_name(SHELL_BUS_NAME).unwrap();
        }
    }

    fn emit_changed(conn: &Connection, changed: &HashMap<&str, Value<'_>>, invalid: &[&str]) {
        let body = (SHELL_INTERFACE, changed, invalid);
        conn.emit_signal(
            None::<()>,
            SHELL_OBJECT_PATH,
            PROPERTIES,
            "PropertiesChanged",
            &body,
        )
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
        let client = Connection::session().unwrap();
        let activatable = DBusProxy::new(&client)
            .unwrap()
            .list_activatable_names()
            .unwrap();
        for name in [BUS_NAME, SHELL_BUS_NAME] {
            assert!(
                !activatable.iter().any(|n| n.as_str() == name),
                "this bus can start {name}: use a private bus without service directories"
            );
        }
        let f = fixture("follow", false, false);
        let state = f.api.state.clone();
        // Subscribed before the extension is there, as at login.
        let follower = Follower::subscribe().unwrap();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || follower.run(&tx));
        let for_loop = state.clone();
        thread::spawn(move || apply_settled(&for_loop, &rx));
        expect_app(&state, None);

        let shell = Publisher::start("a.desktop");
        expect_app(&state, Some("a.desktop"));
        shell.say("wm-class:B");
        expect_app(&state, Some("wm-class:B"));

        // Not the owner: believed by nobody.
        let spoof = Connection::session().unwrap();
        emit_changed(
            &spoof,
            &HashMap::from([(PROPERTY, Value::from("evil.desktop"))]),
            &[],
        );
        thread::sleep(SETTLE * 3);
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
