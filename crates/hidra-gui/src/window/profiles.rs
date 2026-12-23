//! The application profiles of the open device: the choice in the bar, adding and removing a
//! profile (jobs of the line of edits, so edits made before go first), and the line that says
//! when the profiles cannot switch.

use super::Ui;
use super::shared::Shared;
use crate::app_picker;
use crate::apps_bar::{self, short};
use crate::client::Client;
use crate::panel::Notice;
use crate::profile::restore_overlay;
use crate::rows::read_only;
use crate::shell;
use adw::glib;
use futures_util::StreamExt;
use hidra_config::AppProfile;
use hidra_config::lang::trf;
use std::pin::pin;
use std::rc::{Rc, Weak};
use std::time::Duration;
use zbus::Connection;

/// Pause before the shell is watched again after its signals could not be had or ended.
const SHELL_RETRY: Duration = Duration::from_secs(5);

/// What the bar asks of the line of edits.
pub enum AppsJob {
    Add {
        id: String,
        app: String,
        name: String,
    },
    Remove {
        id: String,
        app: String,
    },
    /// A removed profile, with what it had.
    Restore {
        id: String,
        app: String,
        profile: AppProfile,
    },
}

pub(super) fn apps_callbacks(me: &Weak<Ui>) -> apps_bar::Callbacks {
    let (choose, add, remove) = (me.clone(), me.clone(), me.clone());
    apps_bar::Callbacks {
        on_choose: Box::new(move |app| {
            if let Some(ui) = choose.upgrade() {
                ui.choose_profile(app);
            }
        }),
        on_add: Box::new(move || {
            if let Some(ui) = add.upgrade() {
                ui.pick_app();
            }
        }),
        on_remove: Box::new(move |app| {
            if let Some(ui) = remove.upgrade() {
                ui.remove_profile(&app);
            }
        }),
    }
}

/// `AddApp`, then what the profile had: the profile comes back whole, or the first error stops.
pub async fn restore(
    client: &Client,
    id: &str,
    app: &str,
    profile: &AppProfile,
) -> Result<(), String> {
    client.add_app(id, app, &profile.name).await?;
    match restore_overlay(&profile.settings) {
        Some(overlay) => client.set_app(id, app, &overlay).await,
        None => Ok(()),
    }
}

impl Ui {
    /// The user chose "All apps" (`None`) or an application in the bar. What the pages still
    /// have waiting is sent first, to the profile it was made for.
    pub(super) fn choose_profile(&self, app: Option<String>) {
        if *self.profile.borrow() == app {
            return;
        }
        self.settle_pending();
        self.panel.set_app(app.as_deref());
        self.profile.replace(app);
        self.render_device();
    }

    /// Back to "All apps", e.g. when another device is opened.
    pub(super) fn forget_profile(&self) {
        self.profile.take();
        self.panel.set_app(None);
    }

    /// The profile chosen, if it is still there; if not, "All apps" and the panel closes.
    pub(super) fn keep_profile(&self, view: &hidra_config::DeviceView) {
        let gone = self
            .profile
            .borrow()
            .as_ref()
            .is_some_and(|app| !view.apps.contains_key(app));
        if gone {
            self.panel.close(false);
            self.forget_profile();
        }
    }

    /// `+`: the dialog with the installed applications.
    fn pick_app(self: &Rc<Self>) {
        let Some(view) = self.open_view() else { return };
        let (shared, id) = (self.shared.clone(), view.id.clone());
        let client = self.shared.client.get().cloned();
        let last = async move {
            // No method (an older service), no answer or none: just no group.
            let asked = client?.last_app().await.ok()?;
            (!asked.is_empty()).then_some(asked)
        };
        let follows = self.switching.get() == shell::Switching::Works;
        app_picker::choose(&self.nav, &view.apps, follows, last, move |app, name| {
            shared.push(super::edits::Job::Apps(AppsJob::Add {
                id: id.clone(),
                app,
                name,
            }));
        });
    }

    fn remove_profile(&self, app: &str) {
        let Some(view) = self.open_view().filter(|v| !read_only(v)) else {
            return;
        };
        // Edits made for the profile before this go first, then it is removed.
        self.settle_pending();
        let job = AppsJob::Remove {
            id: view.id,
            app: app.to_string(),
        };
        self.shared.push(super::edits::Job::Apps(job));
    }

    /// Shows the profile `app` of device `id`, if that device is open and has it.
    fn show_profile(&self, id: &str, app: &str) {
        let has = self
            .open_view()
            .is_some_and(|v| v.id == id && v.apps.contains_key(app));
        if has {
            self.choose_profile(Some(app.to_string()));
        }
    }

    /// The line under the bar, for what the shell said last.
    pub(super) fn show_switching(&self, view: &hidra_config::DeviceView) {
        let wanted = !view.apps.is_empty() || self.profile.borrow().is_some();
        let line = wanted.then(|| self.switching.get().line()).flatten();
        let banner = &self.device.switching;
        match line {
            Some(line) => {
                banner.set_title(line.text.tr());
                banner.set_button_label(line.button.map(|b| b.tr()));
                banner.set_revealed(true);
            }
            None => banner.set_revealed(false),
        }
    }

    /// Asks the shell again, without waiting for it.
    pub(super) fn ask_shell(self: &Rc<Self>) {
        let Some(conn) = self.shell_connection() else {
            return;
        };
        let ui = self.clone();
        glib::spawn_future_local(async move { ui.read_shell(&conn).await });
    }

    fn shell_connection(&self) -> Option<Connection> {
        self.shared.client.get().map(|c| c.connection().clone())
    }

    async fn read_shell(&self, conn: &Connection) {
        let ask = self.shell_asked.get() + 1;
        self.shell_asked.set(ask);
        let now = shell::read(conn).await;
        // An older answer must not overwrite a newer one.
        if self.shell_asked.get() == ask {
            self.switching.set(now);
            if let Some(view) = self.open_view() {
                self.show_switching(&view);
            }
        }
    }

    /// The button of the line: turns the extension on, as the user asked.
    pub(super) fn turn_extension_on(self: &Rc<Self>) {
        let Some(conn) = self.shell_connection() else {
            return;
        };
        let ui = self.clone();
        glib::spawn_future_local(async move {
            if let Err(e) = shell::enable(&conn).await {
                eprintln!("hidra: cannot turn the extension on: {e}");
                ui.toast(shell::NOT_TURNED_ON.tr());
            }
            ui.read_shell(&conn).await;
        });
    }

    /// Follows the shell while the window lives: the state now, and at every change.
    pub(super) fn start_shell(self: &Rc<Self>, conn: Connection) {
        let task = glib::spawn_future_local(watch_shell(self.clone(), conn));
        self.shell_task.replace(Some(task));
    }
}

async fn watch_shell(ui: Rc<Ui>, conn: Connection) {
    let mut failures = 0;
    loop {
        match shell::changes(&conn).await {
            Ok(changes) => {
                // Subscribed first, so a change while reading is not missed.
                failures = 0;
                ui.read_shell(&conn).await;
                let mut changes = pin!(changes);
                while changes.next().await.is_some() {
                    ui.read_shell(&conn).await;
                }
            }
            Err(e) => {
                if failures == 0 {
                    eprintln!("hidra: cannot follow GNOME Shell: {e}");
                }
                failures += 1;
                ui.read_shell(&conn).await;
            }
        }
        glib::timeout_future(SHELL_RETRY).await;
    }
}

impl Shared {
    pub(super) async fn run_apps(self: &Rc<Self>, job: AppsJob) {
        match job {
            AppsJob::Add { id, app, name } => self.add_app(&id, &app, &name).await,
            AppsJob::Remove { id, app } => self.remove_app(&id, &app).await,
            AppsJob::Restore { id, app, profile } => self.restore_app(&id, &app, profile).await,
        }
    }

    async fn add_app(self: &Rc<Self>, id: &str, app: &str, name: &str) {
        let Some(client) = self.client.get().cloned() else {
            return;
        };
        let done = client.add_app(id, app, name).await;
        self.profile_changed(id, done, Some(app)).await;
    }

    async fn remove_app(self: &Rc<Self>, id: &str, app: &str) {
        let Some(client) = self.client.get().cloned() else {
            return;
        };
        // What it has now, at its turn: edits before this one are in.
        let Some(profile) = self.device(id).and_then(|d| d.apps.get(app).cloned()) else {
            return;
        };
        let done = client.remove_app(id, app).await;
        let removed = done.is_ok();
        self.profile_changed(id, done, None).await;
        if let (true, Some(ui)) = (removed, self.current()) {
            let text = trf("{app} removed", &[("app", &short(&profile.name))]);
            let undo = self.undo_remove(id, app, profile);
            ui.notify(Notice {
                text,
                undo: Some(undo),
            });
        }
    }

    async fn restore_app(self: &Rc<Self>, id: &str, app: &str, profile: AppProfile) {
        let Some(client) = self.client.get().cloned() else {
            return;
        };
        let done = restore(&client, id, app, &profile).await;
        self.profile_changed(id, done, Some(app)).await;
    }

    /// After a call about a profile: the device is read again (also after an error, which may
    /// have done part of it), the error is said, and `show` is the profile to choose.
    async fn profile_changed(
        self: &Rc<Self>,
        id: &str,
        done: Result<(), String>,
        show: Option<&str>,
    ) {
        let Some(ui) = self.current() else { return };
        match done {
            Ok(()) => ui.reread(id).await,
            Err(e) => return ui.set_failed(&e).await,
        }
        if let Some(app) = show {
            ui.show_profile(id, app);
        }
    }

    fn undo_remove(self: &Rc<Self>, id: &str, app: &str, profile: AppProfile) -> Rc<dyn Fn()> {
        let (shared, id, app) = (self.clone(), id.to_string(), app.to_string());
        Rc::new(move || {
            let job = AppsJob::Restore {
                id: id.clone(),
                app: app.clone(),
                profile: profile.clone(),
            };
            shared.push(super::edits::Job::Apps(job));
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidra_config::{Action, OBJECT_PATH, Settings};
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};
    use zbus::interface;

    /// The three methods of the daemon the profiles use, recording what they were called with.
    struct FakeDaemon {
        calls: Arc<Mutex<Vec<String>>>,
        refuse_add: bool,
    }

    #[interface(name = "io.github.giorgiomedico.Hidra1")]
    impl FakeDaemon {
        fn add_app(&self, id: String, app: String, name: String) -> zbus::fdo::Result<()> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("AddApp {id} {app} {name}"));
            if self.refuse_add {
                return Err(zbus::fdo::Error::Failed("no".into()));
            }
            Ok(())
        }

        fn set_app_settings(&self, id: String, app: String, json: String) {
            self.calls
                .lock()
                .unwrap()
                .push(format!("SetAppSettings {id} {app} {json}"));
        }

        fn last_app(&self) -> String {
            self.calls.lock().unwrap().push("LastApp".to_string());
            "wm-class:Odd".to_string()
        }

        fn reset_app_settings(&self, id: String, app: String, fields: Vec<String>) {
            self.calls
                .lock()
                .unwrap()
                .push(format!("ResetAppSettings {id} {app} {}", fields.join(",")));
        }
    }

    /// A service from before `ResetAppSettings`.
    struct OldDaemon;

    #[interface(name = "io.github.giorgiomedico.Hidra1")]
    impl OldDaemon {
        fn add_app(&self, _id: String, _app: String, _name: String) {}
    }

    fn call_restore(profile: &AppProfile, refuse_add: bool) -> (Result<(), String>, Vec<String>) {
        crate::p2p::block_on(async {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let daemon = FakeDaemon {
                calls: calls.clone(),
                refuse_add,
            };
            let (_server, client) = crate::p2p::pair(OBJECT_PATH, daemon).await;
            let client = Client::over(client).await.unwrap();
            let done = restore(&client, "TEST0001", "a.desktop", profile).await;
            let calls = calls.lock().unwrap().clone();
            (done, calls)
        })
    }

    fn had() -> AppProfile {
        AppProfile {
            name: "Terminal".into(),
            settings: Settings {
                dpi: Some(1600),
                buttons: BTreeMap::from([("0x0053".into(), Action::Default)]),
                ..Settings::default()
            },
        }
    }

    #[test]
    fn a_removed_profile_comes_back_by_add_app_and_then_its_settings() {
        let (done, calls) = call_restore(&had(), false);
        assert_eq!(done, Ok(()));
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], "AddApp TEST0001 a.desktop Terminal");
        let (head, json) = calls[1].split_at(calls[1].find('{').unwrap());
        assert_eq!(head, "SetAppSettings TEST0001 a.desktop ");
        let sent: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(
            sent,
            serde_json::json!({"dpi": 1600, "buttons": {"0x0053": {"type": "default"}}})
        );
    }

    #[test]
    fn a_profile_with_nothing_in_it_is_just_added() {
        let (done, calls) = call_restore(
            &AppProfile {
                name: "Files".into(),
                ..AppProfile::default()
            },
            false,
        );
        assert_eq!(done, Ok(()));
        assert_eq!(calls, ["AddApp TEST0001 a.desktop Files"]);
    }

    #[test]
    fn when_the_add_is_refused_nothing_is_set() {
        let (done, calls) = call_restore(&had(), true);
        assert!(done.is_err());
        assert_eq!(calls.len(), 1);
    }

    #[test]
    fn a_reset_goes_to_the_service_with_its_field_names() {
        crate::p2p::block_on(async {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let daemon = FakeDaemon {
                calls: calls.clone(),
                refuse_add: false,
            };
            let (_server, client) = crate::p2p::pair(OBJECT_PATH, daemon).await;
            let client = Client::over(client).await.unwrap();
            let done = client
                .reset_app("TEST0001", "a.desktop", &["buttons", "thumbwheel"])
                .await;
            assert_eq!(done, Ok(()));
            assert_eq!(
                *calls.lock().unwrap(),
                ["ResetAppSettings TEST0001 a.desktop buttons,thumbwheel"]
            );
        });
    }

    #[test]
    fn the_last_app_is_asked_of_the_service_and_an_older_one_just_has_none() {
        crate::p2p::block_on(async {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let daemon = FakeDaemon {
                calls,
                refuse_add: false,
            };
            let (_server, client) = crate::p2p::pair(OBJECT_PATH, daemon).await;
            let client = Client::over(client).await.unwrap();
            assert_eq!(client.last_app().await.as_deref(), Ok("wm-class:Odd"));
            let (_old, client) = crate::p2p::pair(OBJECT_PATH, OldDaemon).await;
            let client = Client::over(client).await.unwrap();
            assert!(client.last_app().await.is_err());
        });
    }

    #[test]
    fn an_older_service_answers_with_an_error_and_nothing_else_breaks() {
        crate::p2p::block_on(async {
            let (_server, client) = crate::p2p::pair(OBJECT_PATH, OldDaemon).await;
            let client = Client::over(client).await.unwrap();
            let done = client.reset_app("TEST0001", "a.desktop", &["dpi"]).await;
            assert_eq!(done, Err(crate::messages::BUS_GENERIC.tr().to_string()));
        });
    }
}
