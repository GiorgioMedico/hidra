//! Another language: saved, told to the top bar icon, and shown at once by a new window in
//! the place of this one.

use super::shared::Shared;
use super::{Ui, open};
use crate::menu::MainMenu;
use adw::glib;
use adw::prelude::*;
use hidra_config::lang::{Choice, Text, save_choice, set_current, txt};
use std::rc::{Rc, Weak};

const NOT_SAVED: Text = txt("The language could not be saved.");

/// The main menu of one page; `has_service` is false on the page that says there is none.
pub(super) fn main_menu(me: &Weak<Ui>, shared: &Rc<Shared>, has_service: bool) -> Rc<MainMenu> {
    let (shared, language, file, receivers) = (shared.clone(), me.clone(), me.clone(), me.clone());
    MainMenu::new(
        move |text| shared.toast(text),
        move |choice| {
            if let Some(ui) = language.upgrade() {
                ui.change_language(choice);
            }
        },
        move |pick| {
            if let Some(ui) = file.upgrade() {
                ui.settings_file(pick);
            }
        },
        move || {
            if let Some(ui) = receivers.upgrade() {
                ui.show_receivers();
            }
        },
        has_service,
    )
}

impl Ui {
    /// The user chose a language in the menu.
    pub(super) fn change_language(self: &Rc<Self>, choice: Choice) {
        if let Err(e) = save_choice(choice) {
            eprintln!("hidra: cannot save the language: {e}");
            return self.toast(NOT_SAVED.tr());
        }
        set_current(choice);
        if let Some(client) = self.shared.client.get().cloned() {
            glib::spawn_future_local(async move {
                if let Err(e) = client.language_changed().await {
                    eprintln!("hidra: LanguageChanged: {e}");
                }
            });
        }
        // Not from inside the click: the button goes away with the window.
        let ui = self.clone();
        glib::idle_add_local_once(move || ui.replace_window());
    }

    /// A new window of the same size, on the home page, instead of this one.
    fn replace_window(&self) {
        let old = self.toasts.root().and_downcast::<adw::ApplicationWindow>();
        let Some((old, app)) = old.and_then(|w| {
            let app = w.application().and_downcast::<adw::Application>()?;
            Some((w, app))
        }) else {
            return;
        };
        let (ui, new) = open(&app, self.shared.clone());
        if self.shared.start_task.borrow().is_some() {
            ui.down.starting();
        }
        self.retire();
        let (width, height) = old.default_size();
        new.set_default_size(width, height);
        new.set_maximized(old.is_maximized());
        new.set_fullscreened(old.is_fullscreen());
        // Before the old one goes: the app ends with its last window.
        new.present();
        old.destroy();
    }

    /// Sends what the pages still have waiting, and stops following the bus. The edits in
    /// the line, and a start under way, go on for the new window.
    fn retire(&self) {
        self.panel.close(true);
        self.pointer.flush();
        for task in [&self.follower, &self.watcher, &self.shell_task] {
            if let Some(task) = task.take() {
                task.abort();
            }
        }
        self.stop_reads();
    }
}
