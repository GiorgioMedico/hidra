//! What outlives a window: one in another language takes its place and goes on with the
//! same connection, devices, line of edits and start of the service.

use super::Ui;
use super::edits::Job;
use crate::client::Client;
use crate::queue::Queue;
use adw::glib;
use hidra_config::{DeviceView, ReceiverView};
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};

#[derive(Default)]
pub struct Shared {
    pub client: OnceCell<Client>,
    /// The devices the daemon reported.
    pub devices: RefCell<Vec<DeviceView>>,
    /// The receivers and what they list; `None` until read, and for a service that has none
    /// (an older one): then nothing about pairing is shown.
    pub receivers: RefCell<Option<Vec<ReceiverView>>>,
    /// Edits on their way to the daemon, one at a time.
    pub edits: RefCell<Queue<Job>>,
    /// The start the user asked for on the "down" page, until the daemon appears or it fails.
    pub start_task: RefCell<Option<glib::JoinHandle<()>>>,
    /// What the opening of the app starts was started.
    pub opened: Cell<bool>,
    /// The start at login was offered, or there was no need to.
    pub login_offered: Cell<bool>,
    /// The last question about problems had no answer.
    pub silent: Cell<bool>,
    current: RefCell<Weak<Ui>>,
}

impl Shared {
    /// The window the user sees. After every wait it may be another one.
    pub fn current(&self) -> Option<Rc<Ui>> {
        self.current.borrow().upgrade()
    }

    pub fn set_current(&self, ui: &Rc<Ui>) {
        self.current.replace(Rc::downgrade(ui));
    }

    pub fn device(&self, id: &str) -> Option<DeviceView> {
        self.devices.borrow().iter().find(|d| d.id == id).cloned()
    }

    pub fn toast(&self, text: &str) {
        let Some(ui) = self.current() else { return };
        // Daemon and bus text: `&` or `<` in it must not be read as markup.
        let toast = adw::Toast::builder().title(text).use_markup(false).build();
        ui.toasts.add_toast(toast);
    }
}
