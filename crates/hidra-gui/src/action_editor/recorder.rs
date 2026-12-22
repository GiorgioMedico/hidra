//! "Key combination": the key recorder and the suggestion chips.

use super::entries::is_media;
use super::{Changed, Page, page_box};
use crate::keys::{Capture, Outcome, evdev_name, layout_key, normalise};
use crate::summary::key_name;
use adw::glib;
use adw::prelude::*;
use gtk::gdk;
use hidra_config::Action;
use hidra_config::lang::{Text, tr, txt};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The daemon's limit on key names per action (`validate.rs`).
const KEYS_MAX: usize = 8;
const SUGGESTIONS: [&[&str]; 3] = [
    &["KEY_LEFTMETA"],
    &["KEY_LEFTCTRL", "KEY_W"],
    &["KEY_LEFTALT", "KEY_TAB"],
];
const RECORDING: Text = txt("Recording · press the combination");
const IDLE: Text = txt("Click to record");
const RECORD_HELP: Text = txt("Esc to cancel · Backspace to clear");
const UNSUPPORTED: Text = txt("Key not supported: try another one");
const TOO_LONG: Text = txt("At most 8 keys: shorten the combination to use it");

/// The line under the recorder: why a key was ignored, why nothing is sent, or the help.
fn hint_text(recording: bool, unsupported: bool, len: usize) -> Option<&'static str> {
    match (recording, unsupported) {
        (true, true) => Some(UNSUPPORTED.tr()),
        (true, false) => Some(RECORD_HELP.tr()),
        (false, _) if len > KEYS_MAX => Some(TOO_LONG.tr()),
        _ => None,
    }
}

/// The recorder's state and the redraw of its widgets.
struct Recorder {
    combo: RefCell<Vec<String>>,
    live: RefCell<Option<Capture>>,
    caps: gtk::Box,
    hint: gtk::Label,
    /// The last key pressed has no evdev name.
    unsupported: Cell<bool>,
    changed: Changed,
}

impl Recorder {
    fn new(start: Vec<String>, changed: &Changed) -> Rc<Recorder> {
        Rc::new(Recorder {
            combo: RefCell::new(start),
            live: RefCell::default(),
            caps: gtk::Box::builder()
                .spacing(6)
                .halign(gtk::Align::Center)
                .build(),
            hint: gtk::Label::builder()
                .css_classes(["dim-label", "caption"])
                .xalign(0.0)
                .wrap(true)
                .build(),
            unsupported: Cell::new(false),
            changed: changed.clone(),
        })
    }

    fn show(&self) {
        match &*self.live.borrow() {
            Some(c) => fill_caps(&self.caps, &c.shown(), RECORDING.tr()),
            None => fill_caps(&self.caps, &self.combo.borrow(), IDLE.tr()),
        }
        let text = hint_text(
            self.live.borrow().is_some(),
            self.unsupported.get(),
            self.combo.borrow().len(),
        );
        self.hint.set_label(text.unwrap_or(""));
        self.hint.set_visible(text.is_some());
    }

    /// A key with no `KEY_*` name was pressed while recording.
    fn reject(&self) {
        self.unsupported.set(true);
        self.show();
    }

    fn start(&self, w: &gtk::Widget) {
        *self.live.borrow_mut() = Some(Capture::default());
        inhibit_shortcuts(w, true);
        self.show();
    }

    fn stop(&self, w: &gtk::Widget) {
        self.unsupported.set(false);
        if self.live.borrow_mut().take().is_some() {
            inhibit_shortcuts(w, false);
        }
        self.show();
    }

    /// A key event while recording; `w` is the recorder button.
    fn key(&self, w: &gtk::Widget, name: &str, press: bool) {
        self.unsupported.set(false);
        let outcome = match self.live.borrow_mut().as_mut() {
            Some(c) if press => c.press(name),
            Some(c) => c.release(name),
            None => return,
        };
        match outcome {
            Outcome::Pending => return self.show(),
            Outcome::Done(keys) => *self.combo.borrow_mut() = keys,
            Outcome::Clear => self.combo.borrow_mut().clear(),
            // Nothing was recorded: the combination stays what it was, and is not sent again.
            Outcome::Cancel => return self.stop(w),
        }
        self.stop(w);
        (self.changed)();
    }

    /// The clickable area showing the combination; it records while it has focus.
    fn button(self: &Rc<Self>) -> gtk::Button {
        let button = gtk::Button::builder()
            .child(&self.caps)
            .css_classes(["card", "recorder"])
            .build();
        // Capture phase: also keeps Esc from closing the panel while recording.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let me = self.clone();
        keys.connect_key_pressed(move |ctl, _, code, _| {
            if me.live.borrow().is_none() {
                return glib::Propagation::Proceed;
            }
            match (evdev_name(code), ctl.widget()) {
                (Some(name), Some(w)) => me.key(&w, &name, true),
                _ => me.reject(),
            }
            glib::Propagation::Stop
        });
        let me = self.clone();
        keys.connect_key_released(move |ctl, _, code, _| {
            if let (Some(name), Some(w)) = (evdev_name(code), ctl.widget()) {
                me.key(&w, &name, false);
            }
        });
        button.add_controller(keys);
        let focus = gtk::EventControllerFocus::new();
        let me = self.clone();
        focus.connect_leave(move |ctl| {
            if let Some(w) = ctl.widget() {
                me.stop(&w);
            }
        });
        button.add_controller(focus);
        let me = self.clone();
        button.connect_clicked(move |b| {
            if me.live.borrow().is_some() {
                me.stop(b.upcast_ref());
            } else {
                me.start(b.upcast_ref());
            }
        });
        button
    }

    fn suggestions(self: &Rc<Self>, recorder: &gtk::Button) -> gtk::Box {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        for combo in SUGGESTIONS {
            let keys: Vec<String> = combo.iter().map(|k| layout_key(k)).collect();
            let label: Vec<String> = keys.iter().map(|k| key_name(k)).collect();
            let chip = gtk::Button::builder().label(label.join(" + ")).build();
            let (me, recorder) = (self.clone(), recorder.downgrade());
            chip.connect_clicked(move |_| {
                *me.combo.borrow_mut() = keys.clone();
                if let Some(w) = recorder.upgrade() {
                    me.stop(w.upcast_ref());
                }
                (me.changed)();
            });
            row.append(&chip);
        }
        row
    }
}

fn keycap(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .css_classes(["keycap"])
        .build()
}

/// Replaces `row`'s children with a keycap per key, or `placeholder` when there are none.
fn fill_caps(row: &gtk::Box, keys: &[String], placeholder: &str) {
    while let Some(child) = row.first_child() {
        row.remove(&child);
    }
    if keys.is_empty() {
        row.append(
            &gtk::Label::builder()
                .label(placeholder)
                .css_classes(["dim-label"])
                .build(),
        );
    }
    for k in keys {
        row.append(&keycap(&key_name(k)));
    }
}

/// While recording, GNOME would take Super and Alt+Tab for itself.
fn inhibit_shortcuts(w: &gtk::Widget, on: bool) {
    let toplevel = w
        .native()
        .and_then(|n| n.surface())
        .and_then(|s| s.downcast::<gdk::Toplevel>().ok());
    if let Some(t) = toplevel {
        if on {
            t.inhibit_system_shortcuts(None::<&gdk::Event>);
        } else {
            t.restore_system_shortcuts();
        }
    }
}

/// The combination a recorder shows for `action`: none unless it is a plain key combination.
fn combo_of(action: &Action) -> Vec<String> {
    match action {
        Action::Keys { keys } if !is_media(keys) => normalise(keys.clone()),
        _ => Vec::new(),
    }
}

pub(super) fn page(init: &Action, changed: &Changed) -> Page {
    let rec = Recorder::new(combo_of(init), changed);
    let button = rec.button();
    rec.show();
    let page = page_box(tr(
        "When you press the button, the mouse presses this combination and holds it until you release it.",
    ));
    page.append(&button);
    page.append(&rec.hint);
    page.append(
        &gtk::Label::builder()
            .label(tr("Suggestions"))
            .css_classes(["heading"])
            .xalign(0.0)
            .build(),
    );
    page.append(&rec.suggestions(&button));
    let shown = rec.clone();
    Page {
        widget: page.upcast(),
        value: Box::new(move || {
            let keys = rec.combo.borrow().clone();
            (1..=KEYS_MAX)
                .contains(&keys.len())
                .then_some(Action::Keys { keys })
        }),
        sync: Box::new(move |a| {
            // Not while recording: the keys pressed now are the user's.
            if shown.live.borrow().is_none() {
                *shown.combo.borrow_mut() = combo_of(a);
                shown.show();
            }
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hint_explains_the_state() {
        assert_eq!(hint_text(true, false, 0), Some(RECORD_HELP.tr()));
        assert_eq!(hint_text(true, true, 0), Some(UNSUPPORTED.tr()));
        assert_eq!(hint_text(false, false, KEYS_MAX), None);
        assert_eq!(hint_text(false, true, KEYS_MAX + 1), Some(TOO_LONG.tr()));
    }
}
