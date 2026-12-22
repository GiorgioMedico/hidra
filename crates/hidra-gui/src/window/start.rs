//! Starting the service: when the app is opened, and with the "Start Hidra" button of the
//! down page.

use super::Ui;
use crate::service::{self, Failure, Systemd};
use adw::glib;
use hidra_config::lang::{Text, txt};
use std::rc::Rc;
use std::time::Duration;

/// How long the daemon gets to show up on the bus after systemd started it.
const START_WAIT: Duration = Duration::from_secs(10);
const START_REFUSED: Text = txt("Hidra could not be started.");
const START_SILENT: Text =
    txt("Hidra was started but the service does not answer. Try again in a moment.");

impl Ui {
    /// The bus said whether the service is there. The first time, the app was just opened:
    /// starts what is installed and not running.
    pub(super) fn start_on_opening(self: &Rc<Self>, up: bool) {
        if self.shared.opened.replace(true) {
            return;
        }
        if !up {
            return self.start_service(false);
        }
        let Some(client) = self.shared.client.get() else {
            return;
        };
        let conn = client.connection().clone();
        glib::spawn_future_local(async move {
            if let Ok(systemd) = Systemd::new(&conn).await {
                systemd.start_tray().await;
            }
        });
    }

    /// Asks systemd to start the units, then waits for the daemon. If the user `asked` for it,
    /// a unit that is not there is an error; when the app does it by itself, it is not.
    pub(super) fn start_service(self: &Rc<Self>, asked: bool) {
        let Some(client) = self.shared.client.get() else {
            return;
        };
        let shared = self.shared.clone();
        let conn = client.connection().clone();
        self.down.starting();
        let task = glib::spawn_future_local(async move {
            let started = match Systemd::new(&conn).await {
                Ok(systemd) => systemd.start().await,
                Err(e) => Err(e),
            };
            let note = match started {
                // The page goes away by itself when the daemon's name appears.
                Ok(()) => {
                    glib::timeout_future(START_WAIT).await;
                    Some(START_SILENT)
                }
                Err(Failure::NotInstalled) => asked.then_some(service::NOT_INSTALLED),
                Err(Failure::NoAnswer | Failure::Refused) => Some(START_REFUSED),
            };
            shared.start_task.take(); // it is over
            if let Some(ui) = shared.current() {
                match note {
                    Some(note) => ui.down.failed(note.tr()),
                    None => ui.down.reset(),
                }
            }
        });
        if let Some(old) = self.shared.start_task.replace(Some(task)) {
            old.abort();
        }
    }

    /// The daemon is on the bus: a start in progress is over.
    pub(super) fn service_appeared(&self) {
        if let Some(task) = self.shared.start_task.take() {
            task.abort();
        }
        self.down.reset();
    }
}
