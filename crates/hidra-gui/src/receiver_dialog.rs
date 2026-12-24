//! "Devices on the receiver": what each Logi Bolt receiver has paired, and a button to remove
//! a device. Names come from the receiver: shown as plain text, shortened.

use crate::client::{Refusal, Why};
use adw::prelude::*;
use hidra_config::lang::{Text, tr, trf, txt};
use hidra_config::{PairedView, ReceiverView};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const TITLE: Text = txt("Devices on the receiver");
const NO_RECEIVER: Text = txt("Plug in the Logi Bolt receiver.");
const EMPTY: Text = txt("No devices are paired with this receiver.");
const REMOVE: Text = txt("Remove");
const ADD: Text = txt("Add device");
const LOST: Text = txt("The service stopped. Close this window and open it again.");
const DIALOG_WIDTH: i32 = 480;
const MARGIN: i32 = 18;
const SPACING: i32 = 18;
const ICON_SIZE: i32 = 24;
const TOAST_SECONDS: u32 = 5;

/// The `kind` of a paired device in words.
pub fn kind_label(kind: &str) -> &'static str {
    match kind {
        "mouse" => tr("Mouse"),
        "keyboard" => tr("Keyboard"),
        "numpad" => tr("Number pad"),
        "trackball" => tr("Trackball"),
        "touchpad" => tr("Touchpad"),
        _ => tr("Device"),
    }
}

pub fn kind_icon(kind: &str) -> &'static str {
    match kind {
        "keyboard" => "input-keyboard-symbolic",
        "numpad" => "input-dialpad-symbolic",
        "touchpad" => "input-touchpad-symbolic",
        "mouse" | "trackball" => "input-mouse-symbolic",
        _ => "input-gaming-symbolic",
    }
}

/// What a device is called on screen: its name, or its kind when the receiver has none.
pub fn device_title(name: &str, kind: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        kind_label(kind).to_string()
    } else {
        name.to_string()
    }
}

/// How many more devices the receiver takes.
pub fn free_places(r: &ReceiverView) -> u8 {
    let used = u8::try_from(r.devices.len()).unwrap_or(u8::MAX);
    r.slots.saturating_sub(used)
}

pub fn places_text(free: u8) -> String {
    match free {
        0 => tr("No free places").to_string(),
        1 => tr("1 free place").to_string(),
        n => trf("{n} free places", &[("n", &n)]),
    }
}

/// The heading of a receiver's group: none when there is only one.
pub fn group_title(index: usize, total: usize) -> Option<String> {
    (total > 1).then(|| trf("Receiver {n}", &[("n", &(index + 1))]))
}

/// "Mouse · Connected" under a device's name.
pub fn status_text(d: &PairedView) -> String {
    let state = if d.online {
        tr("Connected")
    } else {
        tr("Not connected")
    };
    format!("{} · {state}", kind_label(&d.kind))
}

/// Whether removing the device in `slot` of `receiver` leaves no mouse connected: it is a
/// connected mouse and no other receiver, or slot, has one.
pub fn only_connected_mouse(receivers: &[ReceiverView], receiver: &str, slot: u8) -> bool {
    let mut connected = receivers.iter().flat_map(|r| {
        let id = r.id.as_str();
        r.devices
            .iter()
            .filter(|d| d.online && d.kind == "mouse")
            .map(move |d| (id, d.slot))
    });
    connected.next() == Some((receiver, slot)) && connected.next().is_none()
}

/// The question before a removal: heading and body.
pub fn remove_question(name: &str, only_mouse: bool) -> (String, String) {
    let heading = trf("Remove {name}?", &[("name", &name)]);
    let body = if only_mouse {
        trf(
            "{name} is the only mouse connected now. Once it is removed it stops working on this computer, and you will need another mouse or the keyboard to add it again. Its settings in Hidra are kept.",
            &[("name", &name)],
        )
    } else {
        trf(
            "{name} stops working on this computer until you add it again. Its settings in Hidra are kept.",
            &[("name", &name)],
        )
    };
    (heading, body)
}

/// What to tell the user once `Unpair` answered. The list is read again whatever it was.
pub fn unpair_outcome(result: &Result<(), Refusal>, name: &str) -> String {
    match result {
        Ok(()) => trf("{name} was removed", &[("name", &name)]),
        Err(r) => match r.why {
            Why::Io => trf(
                "It is not certain that {name} was removed. The list shows what is true now.",
                &[("name", &name)],
            ),
            Why::Busy => tr("A device is being added. Try again when that is over.").to_string(),
            Why::Invalid => tr("The list had changed, so nothing was removed.").to_string(),
            Why::Unknown => tr("The receiver is no longer there.").to_string(),
            Why::Full | Why::Gone | Why::Other => r.text.clone(),
        },
    }
}

/// What the dialog asks of the window.
pub struct Callbacks {
    /// `Remove` on a device: its receiver and the device.
    pub on_remove: Box<dyn Fn(String, PairedView)>,
    /// `Add device`.
    pub on_add: Box<dyn Fn()>,
    /// The dialog went away.
    pub on_closed: Box<dyn Fn()>,
}

pub struct ReceiversDialog {
    dialog: adw::Dialog,
    toasts: adw::ToastOverlay,
    body: gtk::Box,
    shown: RefCell<Option<Vec<ReceiverView>>>,
    /// An `Unpair` is under way: no second one.
    busy: Cell<bool>,
    lost: Cell<bool>,
    callbacks: Callbacks,
}

impl ReceiversDialog {
    pub fn new(callbacks: Callbacks) -> Rc<ReceiversDialog> {
        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(SPACING)
            .margin_top(MARGIN)
            .margin_bottom(MARGIN)
            .margin_start(MARGIN)
            .margin_end(MARGIN)
            .build();
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .child(&body)
            .build();
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&scroll));
        let view = adw::ToolbarView::builder()
            .width_request(DIALOG_WIDTH)
            .build();
        view.add_top_bar(&adw::HeaderBar::new());
        view.set_content(Some(&toasts));
        let dialog = adw::Dialog::builder()
            .title(TITLE.tr())
            .follows_content_size(true)
            .child(&view)
            .build();
        let me = Rc::new(ReceiversDialog {
            dialog,
            toasts,
            body,
            shown: RefCell::new(None),
            busy: Cell::new(false),
            lost: Cell::new(false),
            callbacks,
        });
        let closed = Rc::downgrade(&me);
        me.dialog.connect_closed(move |_| {
            if let Some(me) = closed.upgrade() {
                (me.callbacks.on_closed)();
            }
        });
        me
    }

    /// The dialog, as the parent of a question over it.
    pub fn widget(&self) -> &adw::Dialog {
        &self.dialog
    }

    pub fn present(self: &Rc<Self>, parent: &impl IsA<gtk::Widget>, receivers: &[ReceiverView]) {
        self.update(Some(receivers));
        self.dialog.present(Some(parent));
    }

    pub fn close(&self) {
        self.dialog.force_close();
    }

    /// Shows the list the service gave; `None` when it cannot be read any more.
    pub fn update(self: &Rc<Self>, receivers: Option<&[ReceiverView]>) {
        let list = receivers.map(<[ReceiverView]>::to_vec);
        if *self.shown.borrow() == list {
            return;
        }
        while let Some(child) = self.body.first_child() {
            self.body.remove(&child);
        }
        match &list {
            Some(list) if !list.is_empty() => self.fill(list),
            Some(_) => self.body.append(&status(NO_RECEIVER.tr())),
            None => self.body.append(&status(LOST.tr())),
        }
        self.shown.replace(list);
    }

    pub fn toast(&self, text: &str) {
        let toast = adw::Toast::builder()
            .title(text)
            .use_markup(false)
            .timeout(TOAST_SECONDS)
            .build();
        self.toasts.add_toast(toast);
    }

    /// The service stopped: the list is old and nothing can be removed.
    pub fn service_lost(self: &Rc<Self>) {
        self.lost.set(true);
        self.update(None);
    }

    pub fn set_busy(self: &Rc<Self>, busy: bool) {
        self.busy.set(busy);
        // Rebuilt: the buttons are insensitive meanwhile.
        let list = self.shown.take();
        self.update(list.as_deref());
    }

    fn fill(self: &Rc<Self>, list: &[ReceiverView]) {
        for (i, receiver) in list.iter().enumerate() {
            self.body
                .append(&self.group(receiver, group_title(i, list.len())));
        }
        if list.iter().any(|r| free_places(r) > 0) {
            let add = gtk::Button::builder()
                .label(ADD.tr())
                .css_classes(["pill", "suggested-action"])
                .halign(gtk::Align::Center)
                .sensitive(!self.busy.get())
                .build();
            let me = Rc::downgrade(self);
            add.connect_clicked(move |_| {
                if let Some(me) = me.upgrade() {
                    (me.callbacks.on_add)();
                }
            });
            self.body.append(&add);
        }
    }

    fn group(
        self: &Rc<Self>,
        receiver: &ReceiverView,
        title: Option<String>,
    ) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder()
            .description(places_text(free_places(receiver)))
            .build();
        if let Some(title) = title {
            group.set_title(&title);
        }
        for device in &receiver.devices {
            group.add(&self.row(&receiver.id, device));
        }
        if receiver.devices.is_empty() {
            group.add(&adw::ActionRow::builder().title(EMPTY.tr()).build());
        }
        group
    }

    fn row(self: &Rc<Self>, receiver: &str, d: &PairedView) -> adw::ActionRow {
        let title = device_title(&d.name, &d.kind);
        let row = adw::ActionRow::builder()
            .title(&title)
            .use_markup(false)
            .subtitle(status_text(d))
            .title_lines(1)
            .subtitle_lines(1)
            .build();
        row.add_prefix(
            &gtk::Image::builder()
                .icon_name(kind_icon(&d.kind))
                .pixel_size(ICON_SIZE)
                .build(),
        );
        let remove = gtk::Button::builder()
            .label(REMOVE.tr())
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .sensitive(!self.busy.get() && !self.lost.get())
            .build();
        let label = trf("Remove {name}", &[("name", &title)]);
        remove.update_property(&[gtk::accessible::Property::Label(&label)]);
        let (me, receiver, d) = (Rc::downgrade(self), receiver.to_string(), d.clone());
        remove.connect_clicked(move |_| {
            if let Some(me) = me.upgrade() {
                (me.callbacks.on_remove)(receiver.clone(), d.clone());
            }
        });
        row.add_suffix(&remove);
        row
    }
}

fn status(text: &str) -> adw::StatusPage {
    adw::StatusPage::builder()
        .icon_name("input-mouse-symbolic")
        .title(text)
        .css_classes(["compact"])
        .vexpand(true)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidra_config::lang::with_language;

    fn dev(slot: u8, name: &str, kind: &str, online: bool) -> PairedView {
        PairedView {
            slot,
            id: format!("ID{slot}"),
            name: name.into(),
            kind: kind.into(),
            online,
        }
    }

    fn receiver(id: &str, devices: Vec<PairedView>) -> ReceiverView {
        ReceiverView {
            id: id.into(),
            slots: 6,
            devices,
        }
    }

    fn refused(why: Why) -> Result<(), Refusal> {
        Err(Refusal {
            why,
            said: String::new(),
            text: "plain".into(),
        })
    }

    #[test]
    fn a_device_without_a_name_is_shown_by_its_kind() {
        assert_eq!(device_title("MX Master 3S", "mouse"), "MX Master 3S");
        assert_eq!(device_title("", "mouse"), "Mouse");
        assert_eq!(device_title("  ", "keyboard"), "Keyboard");
        assert_eq!(device_title("", "other"), "Device");
        assert_eq!(device_title("", "never-heard-of"), "Device");
        with_language("it", || {
            assert_eq!(device_title("", "keyboard"), "Tastiera")
        });
    }

    #[test]
    fn free_places_count_what_the_receiver_lists() {
        let mut r = receiver("a", vec![]);
        assert_eq!(free_places(&r), 6);
        r.devices = (1..=6).map(|s| dev(s, "x", "mouse", true)).collect();
        assert_eq!(free_places(&r), 0);
        r.devices.push(dev(7, "x", "mouse", true));
        assert_eq!(free_places(&r), 0, "more than it holds is not negative");
        assert_eq!(places_text(0), "No free places");
        assert_eq!(places_text(1), "1 free place");
        assert_eq!(places_text(4), "4 free places");
    }

    #[test]
    fn receivers_have_headings_only_when_there_are_several() {
        assert_eq!(group_title(0, 1), None);
        assert_eq!(group_title(1, 2).as_deref(), Some("Receiver 2"));
    }

    #[test]
    fn a_row_says_the_kind_and_whether_it_is_connected() {
        assert_eq!(
            status_text(&dev(1, "M", "mouse", true)),
            "Mouse · Connected"
        );
        assert_eq!(
            status_text(&dev(1, "K", "keyboard", false)),
            "Keyboard · Not connected"
        );
    }

    #[test]
    fn the_only_connected_mouse_is_found_across_receivers() {
        let a = receiver(
            "a",
            vec![dev(1, "M", "mouse", true), dev(2, "K", "keyboard", true)],
        );
        let b = receiver("b", vec![dev(1, "N", "mouse", false)]);
        let all = [a.clone(), b];
        assert!(only_connected_mouse(&all, "a", 1));
        assert!(!only_connected_mouse(&all, "a", 2), "a keyboard");
        assert!(
            !only_connected_mouse(&all, "b", 1),
            "not connected: not the one"
        );
        let two = [a, receiver("b", vec![dev(3, "N", "mouse", true)])];
        assert!(!only_connected_mouse(&two, "a", 1), "another one works");
        assert!(!only_connected_mouse(&[], "a", 1));
    }

    #[test]
    fn the_question_says_what_happens_and_is_stronger_for_the_only_mouse() {
        let (heading, body) = remove_question("MX Master 3S", false);
        assert_eq!(heading, "Remove MX Master 3S?");
        assert!(body.contains("stops working on this computer until you add it again"));
        assert!(body.contains("settings in Hidra are kept"));
        let (_, strong) = remove_question("MX Master 3S", true);
        assert!(strong.contains("only mouse connected now"));
        assert!(strong.contains("another mouse or the keyboard"));
        assert!(strong.contains("settings in Hidra are kept"));
    }

    #[test]
    fn an_unpair_that_may_have_happened_is_not_called_done_or_failed() {
        assert_eq!(unpair_outcome(&Ok(()), "M"), "M was removed");
        let io = unpair_outcome(&refused(Why::Io), "M");
        assert!(io.starts_with("It is not certain that M was removed"));
        assert!(!io.contains("plain"));
        assert!(unpair_outcome(&refused(Why::Busy), "M").contains("being added"));
        assert!(unpair_outcome(&refused(Why::Invalid), "M").contains("nothing was removed"));
        assert!(unpair_outcome(&refused(Why::Unknown), "M").contains("receiver"));
        assert_eq!(unpair_outcome(&refused(Why::Other), "M"), "plain");
    }
}
