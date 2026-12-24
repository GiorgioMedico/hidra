//! Adding and removing devices on the receiver and switching the Easy-Switch channel: the
//! window's side of the dialogs. The service does the work; the window asks, shows what it
//! answers, and reads the lists again after anything that may have changed them.

use super::Ui;
use crate::buttons::descriptor_for;
use crate::easy_switch::{self, Moving, computer_name};
use crate::pair_dialog::{Host, Listed, PairDialog};
use crate::receiver_dialog::{
    Callbacks, ReceiversDialog, Removal, device_title, is_current, removal_of, remove_question,
    still_asked, unpair_outcome,
};
use adw::glib;
use adw::prelude::*;
use hidra_config::lang::tr;
use hidra_config::{DeviceView, PairedView};
use std::rc::{Rc, Weak};
use std::time::Duration;

const CANCEL: &str = "cancel";
const REMOVE: &str = "remove";
const SWITCH: &str = "switch";
/// A switch that the device never shows is not "moving" for ever.
const MOVING_FOR: Duration = Duration::from_secs(20);

/// The Easy-Switch page's `Switch` button.
pub(super) fn easy_callback(me: &Weak<Ui>) -> impl Fn(u8) + 'static {
    let me = me.clone();
    move |channel| {
        if let Some(ui) = me.upgrade() {
            ui.switch_clicked(channel);
        }
    }
}

/// An alert with a cancel response (the default and the close one) and `confirm`.
fn confirm(
    heading: &str,
    body: &str,
    confirm: (&str, &str),
    destructive: bool,
) -> adw::AlertDialog {
    let dialog = adw::AlertDialog::builder()
        .heading(heading)
        .heading_use_markup(false)
        .body(body)
        .body_use_markup(false)
        .close_response(CANCEL)
        .default_response(CANCEL)
        .build();
    dialog.add_responses(&[(CANCEL, tr("Cancel")), confirm]);
    let look = if destructive {
        adw::ResponseAppearance::Destructive
    } else {
        adw::ResponseAppearance::Suggested
    };
    dialog.set_response_appearance(confirm.0, look);
    dialog
}

impl Ui {
    /// Reads the receivers' lists, and shows what depends on them. A failed read leaves what
    /// was shown: the next change of the service reads again.
    pub(super) async fn read_receivers(self: &Rc<Self>) {
        let Some(client) = self.shared.client.get().cloned() else {
            return;
        };
        let list = client.receivers().await;
        // The service left meanwhile: its answer is old.
        if !self.reads.borrow().present() {
            return;
        }
        match list {
            Ok(list) => {
                self.shared.receivers.replace(list);
                self.render_receivers();
            }
            Err(e) => eprintln!("hidra: ListReceivers: {e}"),
        }
    }

    fn render_receivers(&self) {
        let receivers = self.shared.receivers.borrow();
        let can_add = receivers.is_some();
        let present = receivers.as_ref().is_some_and(|r| !r.is_empty());
        self.home.set_pairing(can_add, present);
        self.render_home();
        self.menus[0].set_receivers_shown(can_add);
        if let Some(dialog) = &*self.receivers_dialog.borrow() {
            dialog.update(receivers.as_deref());
        }
    }

    /// The service left: what it had open is over, and what was read from it is old.
    pub(super) fn service_gone(&self) {
        self.shared.receivers.take();
        self.render_receivers();
        if let Some(dialog) = &*self.pair_dialog.borrow() {
            dialog.service_lost();
        }
        if let Some(dialog) = &*self.receivers_dialog.borrow() {
            dialog.service_lost();
        }
        self.moving.take();
    }

    /// "Add device": the dialog that finds a device and connects it.
    pub(super) fn add_device(self: &Rc<Self>) {
        let Some(client) = self.shared.client.get().cloned() else {
            return;
        };
        if self.pair_dialog.borrow().is_some() {
            return;
        }
        let ui = Rc::downgrade(self);
        let (present, closed, open, receivers) = (ui.clone(), ui.clone(), ui.clone(), ui.clone());
        let shared = self.shared.clone();
        let host = Host {
            client,
            service_present: Box::new(move || {
                present
                    .upgrade()
                    .is_some_and(|ui| ui.reads.borrow().present())
            }),
            listed: Box::new(move |id| {
                let d = shared.device(id)?;
                let receivers = shared.receivers.borrow();
                let kind = receivers
                    .iter()
                    .flatten()
                    .flat_map(|r| &r.devices)
                    .find(|p| p.id == id)
                    .map(|p| p.kind.clone());
                Some(Listed {
                    set_up: d.online && d.caps.is_some(),
                    described: descriptor_for(&d.name).is_some(),
                    name: d.name,
                    kind: kind.unwrap_or_default(),
                })
            }),
            open_device: Box::new(move |id| open.upgrade().is_some_and(|ui| ui.open_device(id))),
            show_receivers: Box::new(move || {
                if let Some(ui) = receivers.upgrade() {
                    glib::idle_add_local_once(move || ui.show_receivers());
                }
            }),
            on_closed: Box::new(move || {
                if let Some(ui) = closed.upgrade() {
                    ui.pair_dialog.take();
                }
            }),
        };
        let dialog = PairDialog::new(host);
        self.pair_dialog.replace(Some(dialog.clone()));
        dialog.present(&self.toasts);
    }

    /// "Devices on the receiver": the list, with a button to remove each device.
    pub(super) fn show_receivers(self: &Rc<Self>) {
        if self.receivers_dialog.borrow().is_some() {
            return;
        }
        let (remove, add, closed) = (
            Rc::downgrade(self),
            Rc::downgrade(self),
            Rc::downgrade(self),
        );
        let dialog = ReceiversDialog::new(Callbacks {
            on_remove: Box::new(move |receiver, device| {
                if let Some(ui) = remove.upgrade() {
                    ui.confirm_removal(receiver, device);
                }
            }),
            on_add: Box::new(move || {
                if let Some(ui) = add.upgrade() {
                    ui.close_receivers();
                    glib::idle_add_local_once(move || ui.add_device());
                }
            }),
            on_closed: Box::new(move || {
                if let Some(ui) = closed.upgrade() {
                    ui.receivers_dialog.take();
                }
            }),
        });
        let receivers = self.shared.receivers.borrow().clone();
        dialog.present(&self.toasts, receivers.as_deref().unwrap_or_default());
        self.receivers_dialog.replace(Some(dialog));
        // What the window knows may be a moment old.
        let ui = self.clone();
        glib::spawn_future_local(async move { ui.read_receivers().await });
    }

    fn close_receivers(&self) {
        if let Some(dialog) = self.receivers_dialog.take() {
            dialog.close();
        }
    }

    /// `Remove` was clicked: asks, then unpairs.
    fn confirm_removal(self: &Rc<Self>, receiver: String, device: PairedView) {
        let Some(dialog) = self.receivers_dialog.borrow().clone() else {
            return;
        };
        let title = device_title(&device.name, &device.kind);
        let receivers = self.shared.receivers.borrow().clone().unwrap_or_default();
        let removal = removal_of(&receivers, &receiver, &device);
        let (heading, body) = remove_question(&title, removal);
        let ask = confirm(&heading, &body, (REMOVE, tr("Remove")), true);
        let ui = self.clone();
        dialog.hold(true);
        glib::spawn_future_local(async move {
            let answer = ask.choose_future(Some(dialog.widget())).await;
            dialog.hold(false);
            if answer != REMOVE {
                return;
            }
            // The mouse may have changed channel meanwhile: another question, not answered.
            let now = ui.shared.receivers.borrow().clone().unwrap_or_default();
            if !still_asked(&now, &receiver, &device, removal) {
                let text = tr("The list had changed, so nothing was removed.");
                ui.tell(&dialog, text);
                return;
            }
            ui.unpair(&dialog, &receiver, &device, &title, removal)
                .await;
        });
    }

    /// A line for the user: in `dialog` if that is the one open, else in the window (the
    /// dialog was closed, and perhaps opened again, meanwhile).
    fn tell(&self, dialog: &Rc<ReceiversDialog>, text: &str) {
        if is_current(&self.receivers_dialog, dialog) {
            dialog.toast(text);
        } else {
            self.toast(text);
        }
    }

    async fn unpair(
        self: &Rc<Self>,
        dialog: &Rc<ReceiversDialog>,
        receiver: &str,
        d: &PairedView,
        title: &str,
        removal: Removal,
    ) {
        let Some(client) = self.shared.client.get().cloned() else {
            return;
        };
        if !self.reads.borrow().present() {
            return;
        }
        dialog.set_busy(true);
        let result = client.unpair(receiver, d.slot, &d.id).await;
        if let Err(r) = &result {
            // The service's own words are for the log; the user gets the plain ones.
            eprintln!("hidra: Unpair: {:?}: {}", r.why, r.text);
        }
        // Whatever the answer, the list is what is true now.
        self.read_receivers().await;
        self.refresh().await;
        dialog.set_busy(false);
        self.tell(dialog, &unpair_outcome(&result, title, removal));
    }

    /// Shows the open device's Easy-Switch page, and ends a switch that the device shows.
    pub(super) fn show_channels(&self, d: &DeviceView) {
        let settled = self
            .moving
            .borrow()
            .as_ref()
            .is_some_and(|m| easy_switch::settled(m, d));
        if settled {
            self.stop_moving();
        }
        self.easy.set_device(Some(d), self.moving.borrow().as_ref());
    }

    fn stop_moving(&self) {
        self.moving.take();
        if let Some(timer) = self.moving_timer.take() {
            timer.remove();
        }
    }

    /// `Switch` on a channel: asks first, the mouse leaves this computer.
    pub(super) fn switch_clicked(self: &Rc<Self>, channel: u8) {
        let Some(d) = self.open_view() else { return };
        let Some(channels) = d.caps.as_ref().and_then(|c| c.channels.as_ref()) else {
            return;
        };
        let (from, target) = (channels.current, computer_name(channels, channel, d.online));
        let here = easy_switch::seems_here(channels, channel);
        let (heading, body) = easy_switch::question(&d.name, &target, from, here);
        let ask = confirm(&heading, &body, (SWITCH, tr("Switch")), false);
        let (ui, id) = (self.clone(), d.id);
        glib::spawn_future_local(async move {
            if ask.choose_future(Some(&ui.toasts)).await != SWITCH {
                return;
            }
            ui.switch(
                &id,
                Moving {
                    id: id.clone(),
                    from,
                    to: channel,
                },
            )
            .await;
        });
    }

    async fn switch(self: &Rc<Self>, id: &str, moving: Moving) {
        let Some(client) = self.shared.client.get().cloned() else {
            return;
        };
        if !self.reads.borrow().present() {
            return;
        }
        let to = moving.to;
        match client.switch_channel(id, to).await {
            Ok(()) => {
                self.moving.replace(Some(moving));
                let me = Rc::downgrade(self);
                let timer = glib::timeout_add_local_once(MOVING_FOR, move || {
                    if let Some(ui) = me.upgrade() {
                        ui.moving_timer.take();
                        ui.moving.take();
                        ui.render_device();
                    }
                });
                if let Some(old) = self.moving_timer.replace(Some(timer)) {
                    old.remove();
                }
                self.render_device();
            }
            Err(r) => {
                eprintln!("hidra: SwitchChannel: {:?}: {}", r.why, r.text);
                self.toast(&easy_switch::refusal_text(&r));
                // The answer may have come too late: what the device shows is the truth.
                self.refresh().await;
            }
        }
    }
}
