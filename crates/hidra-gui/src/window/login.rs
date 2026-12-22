//! One offer to start Hidra at login, after the first saved change: without it the buttons go
//! back to their factory behaviour at the next login, which looks like a fault.

use super::shared::Shared;
use crate::login_files;
use crate::service::{LoginState, Systemd};
use adw::glib;
use hidra_config::lang::{Text, txt};
use std::rc::Rc;

const WILL_NOT_START: Text = txt("Hidra will not start at the next login.");
const TURN_ON: Text = txt("Turn on");
/// Longer than the default 5 s: it asks for a decision.
const OFFER_SECONDS: u32 = 10;

impl Shared {
    /// A change was saved. Once per run, and never after the user has said no. After a
    /// reinstall the units are off again without a no: it is offered again.
    pub(super) fn offer_login(self: &Rc<Self>) {
        if self.login_offered.replace(true) || login_files::turned_off() {
            return;
        }
        let Some(client) = self.client.get() else {
            return;
        };
        let (shared, conn) = (self.clone(), client.connection().clone());
        glib::spawn_future_local(async move {
            if let Ok(systemd) = Systemd::new(&conn).await
                && let Ok(state) = systemd.login_state().await
            {
                if state == LoginState::Off {
                    shared.show_login_offer(systemd);
                }
            } else {
                // systemd did not answer: asked again after the next change.
                shared.login_offered.set(false);
            }
        });
    }

    fn show_login_offer(self: &Rc<Self>, systemd: Systemd) {
        let Some(ui) = self.current() else { return };
        let toast = adw::Toast::builder()
            .title(WILL_NOT_START.tr())
            .button_label(TURN_ON.tr())
            .timeout(OFFER_SECONDS)
            .build();
        let shared = self.clone();
        toast.connect_button_clicked(move |_| {
            let (shared, systemd) = (shared.clone(), systemd.clone());
            glib::spawn_future_local(async move {
                if let Err(e) = systemd.set_login(true).await {
                    shared.toast(e.on_change().tr());
                }
            });
        });
        ui.toasts.add_toast(toast);
    }
}
