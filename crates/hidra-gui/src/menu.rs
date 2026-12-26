//! The main menu: whether Hidra starts at login, and the language. The switch shows what
//! systemd says each time the menu opens, and goes back to it if systemd refuses.

use crate::service::{Failure, LoginState, Systemd, switch_view};
use adw::prelude::*;
use hidra_config::lang::{Choice, Text, tr, txt};
use std::cell::{Cell, OnceCell};
use std::rc::Rc;

mod language;
mod transfer;

pub use transfer::{Pick, logid_path};

const POPOVER_WIDTH: i32 = 340;
const MARGIN: i32 = 6;
const ROW_SPACING: i32 = 12;
const SWITCH_TITLE: Text = txt("Start Hidra at login");
const RECEIVERS: Text = txt("Devices on the receiver");
/// The keys that activate a button.
const TOGGLE_KEYS: [gtk::gdk::Key; 5] = [
    gtk::gdk::Key::space,
    gtk::gdk::Key::KP_Space,
    gtk::gdk::Key::Return,
    gtk::gdk::Key::KP_Enter,
    gtk::gdk::Key::ISO_Enter,
];

/// Which operation on systemd is current. A read answers only if nothing newer started, and
/// nothing starts while a change is under way: a late answer is never shown.
#[derive(Default)]
struct Ops {
    latest: Cell<u64>,
    changing: Cell<bool>,
}

impl Ops {
    /// A token for a read, or `None` while a change is under way (it ends with a read).
    fn start_read(&self) -> Option<u64> {
        if self.changing.get() {
            return None;
        }
        self.latest.set(self.latest.get() + 1);
        Some(self.latest.get())
    }

    /// A token for a change, or `None` if one is under way. Reads still waiting go stale.
    fn start_change(&self) -> Option<u64> {
        if self.changing.replace(true) {
            return None;
        }
        self.latest.set(self.latest.get() + 1);
        Some(self.latest.get())
    }

    fn end_change(&self) {
        self.changing.set(false);
    }

    fn is_current(&self, token: u64) -> bool {
        self.latest.get() == token
    }
}

/// Which toggle key is down: a held one acts once.
#[derive(Default)]
struct HeldKey(Cell<Option<gtk::gdk::Key>>);

impl HeldKey {
    /// False for a repeat of a toggle key that is still down.
    fn press(&self, key: gtk::gdk::Key) -> bool {
        !TOGGLE_KEYS.contains(&key) || self.0.replace(Some(key)) != Some(key)
    }

    fn release(&self, key: gtk::gdk::Key) {
        if self.0.get() == Some(key) {
            self.0.set(None);
        }
    }

    /// A popover that closes with the key down never sees the release.
    fn clear(&self) {
        self.0.set(None);
    }
}

pub struct MainMenu {
    button: gtk::MenuButton,
    /// The row: a button that a screen reader sees as the switch. Clicks, keys and accessible
    /// activation are all its `clicked`.
    row: gtk::Button,
    /// Only shows the state. GtkSwitch has no key bindings of its own, and a popover, unlike
    /// a window, does not lend it one for Space.
    switch: gtk::Switch,
    /// Why the switch cannot be used.
    note: gtk::Label,
    /// "Devices on the receiver": shown for a service that can pair.
    receivers: gtk::Box,
    systemd: OnceCell<Systemd>,
    ops: Ops,
    toast: Box<dyn Fn(&str)>,
}

impl MainMenu {
    /// `on_language` gets the language chosen, if it is another one. `on_file` gets the settings
    /// file row clicked, after the menu closed; the rows are insensitive if `has_service` is
    /// false. `on_receivers` is the row of the devices on the receiver, after the menu closed.
    pub fn new(
        toast: impl Fn(&str) + 'static,
        on_language: impl Fn(Choice) + Clone + 'static,
        on_file: impl Fn(Pick) + Clone + 'static,
        on_receivers: impl Fn() + 'static,
        has_service: bool,
    ) -> Rc<MainMenu> {
        let switch = gtk::Switch::builder()
            .valign(gtk::Align::Center)
            .can_target(false)
            .can_focus(false)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        let title = gtk::Label::builder()
            .label(SWITCH_TITLE.tr())
            .xalign(0.0)
            .hexpand(true)
            .build();
        let content = gtk::Box::builder().spacing(ROW_SPACING).build();
        content.append(&title);
        content.append(&switch);
        // Insensitive until the first read answers.
        let row = gtk::Button::builder()
            .child(&content)
            .css_classes(["card", "menu-row"])
            .accessible_role(gtk::AccessibleRole::Switch)
            .sensitive(false)
            .build();
        row.update_property(&[gtk::accessible::Property::Label(SWITCH_TITLE.tr())]);
        let note = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .visible(false)
            .css_classes(["caption"])
            .build();
        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(MARGIN)
            .margin_top(MARGIN)
            .margin_bottom(MARGIN)
            .margin_start(MARGIN)
            .margin_end(MARGIN)
            .build();
        body.append(&row);
        body.append(&note);
        // As the rows of the settings file: a card with a flat row.
        let receivers_row = gtk::Button::builder()
            .child(
                &gtk::Label::builder()
                    .label(RECEIVERS.tr())
                    .xalign(0.0)
                    .build(),
            )
            .css_classes(["flat"])
            .build();
        let receivers = gtk::Box::builder()
            .css_classes(["card", "menu-choices"])
            .visible(false)
            .build();
        receivers.append(&receivers_row);
        body.append(&receivers);
        body.append(&language::section(on_language));
        let popover = gtk::Popover::builder()
            .child(&body)
            .width_request(POPOVER_WIDTH)
            .build();
        let leaving = popover.downgrade();
        receivers_row.connect_clicked(move |_| {
            if let Some(popover) = leaving.upgrade() {
                popover.popdown();
            }
            on_receivers();
        });
        let closing = popover.downgrade();
        let picked = move |pick| {
            if let Some(popover) = closing.upgrade() {
                popover.popdown();
            }
            on_file(pick);
        };
        body.append(&transfer::section(has_service, picked));
        // On the popover: the row is insensitive, so without the focus, when a key that
        // changed it is released.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let held = Rc::new(HeldKey::default());
        let down = held.clone();
        keys.connect_key_pressed(move |_, key, _, _| (!down.press(key)).into());
        let up = held.clone();
        keys.connect_key_released(move |_, key, _, _| up.release(key));
        popover.add_controller(keys);
        popover.connect_closed(move |_| held.clear());
        let button = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text(tr("Main menu"))
            .primary(true)
            .popover(&popover)
            .build();
        button.update_property(&[gtk::accessible::Property::Label(tr("Main menu"))]);
        let menu = Rc::new(MainMenu {
            button,
            row,
            switch,
            note,
            receivers,
            systemd: OnceCell::new(),
            ops: Ops::default(),
            toast: Box::new(toast),
        });
        // The read may answer before or after the popover is on screen; focus on either.
        let me = Rc::downgrade(&menu);
        popover.connect_map(move |_| {
            if let Some(m) = me.upgrade().filter(|m| m.row.is_sensitive()) {
                m.row.grab_focus();
            }
        });
        let me = Rc::downgrade(&menu);
        popover.connect_show(move |_| {
            if let Some(m) = me.upgrade() {
                gtk::glib::spawn_future_local(async move { m.refresh().await });
            }
        });
        let me = Rc::downgrade(&menu);
        menu.row.connect_clicked(move |_| {
            if let Some(m) = me.upgrade() {
                let on = !m.switch.is_active();
                m.set_on(on);
                gtk::glib::spawn_future_local(async move { m.change(on).await });
            }
        });
        menu
    }

    pub fn button(&self) -> &gtk::MenuButton {
        &self.button
    }

    /// The row of the devices on the receiver is for a service that can pair.
    pub fn set_receivers_shown(&self, shown: bool) {
        self.receivers.set_visible(shown);
    }

    /// Without it the switch stays off, with a note.
    pub fn set_systemd(&self, systemd: Systemd) {
        let _ = self.systemd.set(systemd);
    }

    async fn read(&self) -> Result<LoginState, Failure> {
        match self.systemd.get() {
            Some(s) => s.login_state().await,
            None => Err(Failure::Refused),
        }
    }

    /// Reads the state and shows it. Nothing is changed. Does nothing while a change is
    /// under way: that ends with its own read.
    async fn refresh(&self) {
        let Some(token) = self.ops.start_read() else {
            return;
        };
        self.row.set_sensitive(false);
        let state = self.read().await;
        if self.ops.is_current(token) {
            self.show(state);
        }
    }

    /// The user moved the switch: ask systemd, then show what it says either way.
    async fn change(&self, on: bool) {
        let Some(token) = self.ops.start_change() else {
            return;
        };
        self.row.set_sensitive(false);
        let done = match self.systemd.get() {
            Some(s) => s.set_login(on).await,
            None => Err(Failure::Refused),
        };
        if let Err(e) = done {
            (self.toast)(e.on_change().tr());
        }
        let state = self.read().await;
        self.ops.end_change();
        if self.ops.is_current(token) {
            self.show(state);
        }
    }

    fn show(&self, state: Result<LoginState, Failure>) {
        let v = switch_view(state);
        self.set_on(v.on);
        self.note.set_label(v.note);
        self.note.set_visible(!v.note.is_empty());
        self.row.set_sensitive(v.enabled);
        let open = self.button.popover().is_some_and(|p| p.is_visible());
        if v.enabled && open {
            // The row lost the focus while it was insensitive.
            self.row.grab_focus();
        }
    }

    fn set_on(&self, on: bool) {
        self.switch.set_active(on);
        let checked = if on {
            gtk::AccessibleTristate::True
        } else {
            gtk::AccessibleTristate::False
        };
        self.row
            .update_state(&[gtk::accessible::State::Checked(checked)]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk::gdk::Key;

    #[test]
    fn a_held_key_acts_once() {
        let held = HeldKey::default();
        assert!(held.press(Key::space));
        assert!(!held.press(Key::space), "repeat");
        assert!(held.press(Key::Return), "another key");
        assert!(!held.press(Key::Return));
        held.release(Key::Tab);
        assert!(!held.press(Key::Return), "still down");
        held.release(Key::Return);
        assert!(held.press(Key::Return));
        held.clear();
        assert!(held.press(Key::Return), "the popover closed meanwhile");
        assert!(held.press(Key::Tab) && held.press(Key::Tab), "not a toggle");
    }

    #[test]
    fn a_newer_read_makes_an_older_one_stale() {
        let ops = Ops::default();
        let first = ops.start_read().unwrap();
        let second = ops.start_read().unwrap();
        assert!(!ops.is_current(first));
        assert!(ops.is_current(second));
    }

    #[test]
    fn no_read_while_a_change_is_under_way() {
        let ops = Ops::default();
        let change = ops.start_change().unwrap();
        assert_eq!(ops.start_read(), None);
        assert_eq!(ops.start_change(), None, "one change at a time");
        assert!(ops.is_current(change));
        ops.end_change();
        assert!(ops.start_read().is_some());
    }

    #[test]
    fn a_change_makes_a_read_in_flight_stale() {
        let ops = Ops::default();
        let read = ops.start_read().unwrap();
        let change = ops.start_change().unwrap();
        assert!(!ops.is_current(read));
        assert!(ops.is_current(change));
    }
}
