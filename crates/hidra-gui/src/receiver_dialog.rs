//! "Devices on the receiver": what each Logi Bolt receiver has paired, and a button to remove
//! a device. Names come from the receiver: shown as plain text, shortened.

use crate::client::{Refusal, Why};
use adw::glib;
use adw::prelude::*;
use hidra_config::lang::{Text, tr, trf, txt};
use hidra_config::{PairedView, ReceiverView};
use std::cell::{Cell, RefCell};
use std::fmt::Display;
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
        _ => "preferences-other-symbolic",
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

/// The slots of `receiver` that hold the same device as `d`, `d` included, by slot. One device
/// takes a slot for each Easy-Switch channel it is paired on; they share an id and a name. A
/// device with no id is alone.
pub fn same_device<'a>(receiver: &'a ReceiverView, d: &PairedView) -> Vec<&'a PairedView> {
    let mut same: Vec<&PairedView> = receiver
        .devices
        .iter()
        .filter(|o| o.slot == d.slot || (!d.id.is_empty() && o.id == d.id))
        .collect();
    same.sort_by_key(|o| o.slot);
    same
}

/// The devices in the order they are shown: the slots of one device next to each other, at the
/// place of its first slot.
pub fn display_order(devices: &[PairedView]) -> Vec<PairedView> {
    let mut sorted = devices.to_vec();
    sorted.sort_by_key(|d| d.slot);
    let mut placed = vec![false; sorted.len()];
    let mut out = Vec::with_capacity(sorted.len());
    for i in 0..sorted.len() {
        if placed[i] {
            continue;
        }
        placed[i] = true;
        out.push(sorted[i].clone());
        for j in i + 1..sorted.len() {
            if !placed[j] && !sorted[i].id.is_empty() && sorted[j].id == sorted[i].id {
                placed[j] = true;
                out.push(sorted[j].clone());
            }
        }
    }
    out
}

fn same_on_another_channel(kind: &str) -> &'static str {
    match kind {
        "mouse" => tr("Same mouse, on another Easy-Switch channel"),
        "keyboard" => tr("Same keyboard, on another Easy-Switch channel"),
        "numpad" => tr("Same number pad, on another Easy-Switch channel"),
        "trackball" => tr("Same trackball, on another Easy-Switch channel"),
        "touchpad" => tr("Same touchpad, on another Easy-Switch channel"),
        _ => tr("Same device, on another Easy-Switch channel"),
    }
}

/// The line under a device's name: its kind (unless the name already is the kind), whether it
/// is connected, and, for a device on several slots, which one this is. `same` is
/// `same_device` of the slot.
pub fn status_text(d: &PairedView, same: &[&PairedView], named: bool) -> String {
    let mut parts = Vec::new();
    if named {
        parts.push(kind_label(&d.kind).to_string());
    }
    let others_online = same.iter().any(|o| o.slot != d.slot && o.online);
    if d.online {
        parts.push(tr("Connected").to_string());
    } else if others_online {
        parts.push(same_on_another_channel(&d.kind).to_string());
    } else {
        parts.push(tr("Not connected").to_string());
        if same.len() > 1 {
            let i = same.iter().position(|o| o.slot == d.slot).unwrap_or(0) + 1;
            parts.push(trf("pairing {i} of {n}", &[("i", &i), ("n", &same.len())]));
        }
    }
    parts.join(" · ")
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

/// What a removal takes away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removal {
    /// The device has this one slot.
    Alone { only_mouse: bool },
    /// One of `total` slots of a device, not the one in use: it keeps working on the others.
    Unused { total: usize },
    /// The slot in use of a device that has `total`.
    InUse { total: usize },
}

impl Removal {
    pub fn partial(self) -> bool {
        !matches!(self, Removal::Alone { .. })
    }
}

pub fn removal_of(receivers: &[ReceiverView], receiver: &str, d: &PairedView) -> Removal {
    let total = receivers
        .iter()
        .find(|r| r.id == receiver)
        .map_or(1, |r| same_device(r, d).len());
    match (total, d.online) {
        (0 | 1, _) => Removal::Alone {
            only_mouse: only_connected_mouse(receivers, receiver, d.slot),
        },
        (total, true) => Removal::InUse { total },
        (total, false) => Removal::Unused { total },
    }
}

/// The question before a removal: heading and body.
pub fn remove_question(name: &str, removal: Removal) -> (String, String) {
    let n: &[(&str, &dyn Display)] = &[("name", &name)];
    match removal {
        Removal::Alone { only_mouse: true } => (
            trf("Remove {name}?", n),
            trf(
                "{name} is the only mouse connected now. Once it is removed it stops working on this computer, and you will need another mouse or the keyboard to add it again. Its settings in Hidra are kept.",
                n,
            ),
        ),
        Removal::Alone { only_mouse: false } => (
            trf("Remove {name}?", n),
            trf(
                "{name} stops working on this computer until you add it again. Its settings in Hidra are kept.",
                n,
            ),
        ),
        Removal::Unused { total: 2 } => (
            trf("Remove the unused pairing of {name}?", n),
            trf(
                "{name} is paired with this computer on two Easy-Switch channels. This removes the one not in use: it keeps working here on the other.",
                n,
            ),
        ),
        Removal::Unused { total } => (
            trf("Remove the unused pairing of {name}?", n),
            trf(
                "{name} is paired with this computer on {n} Easy-Switch channels. This removes one that is not in use: it keeps working here on the others.",
                &[("name", &name), ("n", &total)],
            ),
        ),
        Removal::InUse { total: 2 } => (
            trf("Remove the pairing in use of {name}?", n),
            trf(
                "{name} stops working here until you press its Easy-Switch button to go to its other channel on this computer. Its settings in Hidra are kept.",
                n,
            ),
        ),
        Removal::InUse { .. } => (
            trf("Remove the pairing in use of {name}?", n),
            trf(
                "{name} stops working here until you press its Easy-Switch button to go to one of its other channels on this computer. Its settings in Hidra are kept.",
                n,
            ),
        ),
    }
}

/// What to tell the user once `Unpair` answered. The list is read again whatever it was.
pub fn unpair_outcome(result: &Result<(), Refusal>, name: &str, removal: Removal) -> String {
    let n: &[(&str, &dyn Display)] = &[("name", &name)];
    match result {
        Ok(()) if removal.partial() => trf("One pairing of {name} was removed", n),
        Ok(()) => trf("{name} was removed", n),
        Err(r) => match r.why {
            Why::Io if removal.partial() => trf(
                "It is not certain that the pairing of {name} was removed. Check the list.",
                n,
            ),
            Why::Io => trf(
                "It is not certain that {name} was removed. Check the list.",
                n,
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

/// A row of the list, by the slot it shows.
struct RowHandle {
    receiver: String,
    slot: u8,
    row: adw::ActionRow,
    remove: gtk::Button,
}

/// What the dialog has on screen while it shows a list.
struct Shown {
    /// What the widgets below were made from: another shape is a rebuild, anything else is
    /// updated in place so a focused button, or a click under way, stays.
    shape: Vec<Shape>,
    groups: Vec<adw::PreferencesGroup>,
    rows: Vec<RowHandle>,
    add: Option<gtk::Button>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Shape {
    receiver: String,
    slots: Vec<(u8, String)>,
    room: bool,
}

fn shape_of(list: &[ReceiverView]) -> Vec<Shape> {
    list.iter()
        .map(|r| Shape {
            receiver: r.id.clone(),
            slots: display_order(&r.devices)
                .into_iter()
                .map(|d| (d.slot, d.id))
                .collect(),
            room: free_places(r) > 0,
        })
        .collect()
}

pub struct ReceiversDialog {
    dialog: adw::Dialog,
    note: adw::Banner,
    note_timer: RefCell<Option<glib::SourceId>>,
    body: gtk::Box,
    list: RefCell<Option<Vec<ReceiverView>>>,
    shown: RefCell<Option<Shown>>,
    /// An `Unpair` is under way: no second one.
    busy: Cell<bool>,
    /// The list cannot be read: nothing can be removed from it.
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
            .vexpand(true)
            .child(&body)
            .build();
        // A banner, not a toast: it cannot cover a button or make the dialog wider.
        let note = adw::Banner::builder().use_markup(false).build();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        // The clamp keeps a long note (German) from asking for more than the dialog's width.
        let clamp = adw::Clamp::builder()
            .maximum_size(DIALOG_WIDTH)
            .tightening_threshold(DIALOG_WIDTH)
            .child(&note)
            .build();
        content.append(&clamp);
        content.append(&scroll);
        let view = adw::ToolbarView::builder()
            .width_request(DIALOG_WIDTH)
            .build();
        view.add_top_bar(&adw::HeaderBar::new());
        view.set_content(Some(&content));
        let dialog = adw::Dialog::builder()
            .title(TITLE.tr())
            .follows_content_size(true)
            .child(&view)
            .build();
        let me = Rc::new(ReceiversDialog {
            dialog,
            note,
            note_timer: RefCell::new(None),
            body,
            list: RefCell::new(None),
            shown: RefCell::new(None),
            busy: Cell::new(false),
            lost: Cell::new(false),
            callbacks,
        });
        let closed = Rc::downgrade(&me);
        me.dialog.connect_closed(move |_| {
            if let Some(me) = closed.upgrade() {
                if let Some(timer) = me.note_timer.take() {
                    timer.remove();
                }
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
        // A list that came back after the service went away makes the buttons work again.
        self.lost.set(list.is_none());
        if *self.list.borrow() == list {
            return;
        }
        match &list {
            Some(list) if !list.is_empty() => self.show_list(list),
            other => {
                self.clear();
                let text = if other.is_some() { NO_RECEIVER } else { LOST };
                self.body.append(&status(text.tr()));
            }
        }
        self.list.replace(list);
        self.apply_busy();
    }

    /// A line over the list that goes by itself.
    pub fn toast(self: &Rc<Self>, text: &str) {
        self.note.set_title(text);
        self.note.set_revealed(true);
        let me = Rc::downgrade(self);
        let timer = glib::timeout_add_seconds_local_once(TOAST_SECONDS, move || {
            if let Some(me) = me.upgrade() {
                me.note_timer.take();
                me.note.set_revealed(false);
            }
        });
        if let Some(old) = self.note_timer.replace(Some(timer)) {
            old.remove();
        }
    }

    /// The service stopped: the list is old and nothing can be removed.
    pub fn service_lost(self: &Rc<Self>) {
        self.update(None);
    }

    pub fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        self.apply_busy();
    }

    fn apply_busy(&self) {
        let usable = !self.busy.get() && !self.lost.get();
        if let Some(shown) = &*self.shown.borrow() {
            for h in &shown.rows {
                h.remove.set_sensitive(usable);
            }
            if let Some(add) = &shown.add {
                add.set_sensitive(usable);
            }
        }
    }

    fn clear(&self) {
        self.shown.take();
        while let Some(child) = self.body.first_child() {
            self.body.remove(&child);
        }
    }

    /// The `Remove` button that has the focus, as the slot it belongs to.
    fn focused(&self) -> Option<(String, u8)> {
        let focus = gtk::prelude::RootExt::focus(&self.dialog.root()?)?;
        let shown = self.shown.borrow();
        let h = shown.as_ref()?.rows.iter().find(|h| h.remove == focus)?;
        Some((h.receiver.clone(), h.slot))
    }

    fn show_list(self: &Rc<Self>, list: &[ReceiverView]) {
        let shape = shape_of(list);
        let same_shape = self.shown.borrow().as_ref().map(|s| &s.shape) == Some(&shape);
        if same_shape {
            self.refresh(list);
            return;
        }
        let focused = self.focused();
        self.clear();
        let mut shown = Shown {
            shape,
            groups: Vec::new(),
            rows: Vec::new(),
            add: None,
        };
        for (i, receiver) in list.iter().enumerate() {
            let group = adw::PreferencesGroup::new();
            if let Some(title) = group_title(i, list.len()) {
                group.set_title(&title);
            }
            for d in display_order(&receiver.devices) {
                let handle = self.row(receiver, &d);
                group.add(&handle.row);
                shown.rows.push(handle);
            }
            if receiver.devices.is_empty() {
                group.add(&adw::ActionRow::builder().title(EMPTY.tr()).build());
            }
            self.body.append(&group);
            shown.groups.push(group);
        }
        if list.iter().any(|r| free_places(r) > 0) {
            shown.add = Some(self.add_button());
        }
        let wanted = focused.and_then(|(r, slot)| {
            let h = shown
                .rows
                .iter()
                .find(|h| h.receiver == r && h.slot == slot)?;
            Some(h.remove.clone())
        });
        self.shown.replace(Some(shown));
        self.refresh(list);
        if let Some(button) = wanted {
            glib::idle_add_local_once(move || {
                button.grab_focus();
            });
        }
    }

    /// What can change with the widgets as they are: the words and the free places.
    fn refresh(&self, list: &[ReceiverView]) {
        let shown = self.shown.borrow();
        let Some(shown) = shown.as_ref() else { return };
        for (receiver, group) in list.iter().zip(&shown.groups) {
            group.set_description(Some(&places_text(free_places(receiver))));
            for d in &receiver.devices {
                if let Some(h) = shown
                    .rows
                    .iter()
                    .find(|h| h.receiver == receiver.id && h.slot == d.slot)
                {
                    describe(h, receiver, d);
                }
            }
        }
    }

    fn add_button(self: &Rc<Self>) -> gtk::Button {
        let add = gtk::Button::builder()
            .label(ADD.tr())
            .css_classes(["pill", "suggested-action"])
            .halign(gtk::Align::Center)
            .build();
        let me = Rc::downgrade(self);
        add.connect_clicked(move |_| {
            if let Some(me) = me.upgrade() {
                (me.callbacks.on_add)();
            }
        });
        self.body.append(&add);
        add
    }

    fn row(self: &Rc<Self>, receiver: &ReceiverView, d: &PairedView) -> RowHandle {
        // Two lines: "Same keyboard, on another Easy-Switch channel" is long.
        let row = adw::ActionRow::builder()
            .use_markup(false)
            .title_lines(1)
            .subtitle_lines(2)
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
            .build();
        let (me, id, slot) = (Rc::downgrade(self), receiver.id.clone(), d.slot);
        remove.connect_clicked(move |_| {
            if let Some(me) = me.upgrade() {
                // The device as the list has it now: the row is updated in place.
                let now = me.list.borrow().as_ref().and_then(|list| {
                    let r = list.iter().find(|r| r.id == id)?;
                    r.devices.iter().find(|d| d.slot == slot).cloned()
                });
                if let Some(d) = now {
                    (me.callbacks.on_remove)(id.clone(), d);
                }
            }
        });
        row.add_suffix(&remove);
        RowHandle {
            receiver: receiver.id.clone(),
            slot: d.slot,
            row,
            remove,
        }
    }
}

/// Title, line and accessible name of a row, from what the receiver says.
fn describe(h: &RowHandle, receiver: &ReceiverView, d: &PairedView) {
    let title = device_title(&d.name, &d.kind);
    let same = same_device(receiver, d);
    h.row.set_title(&title);
    h.row
        .set_subtitle(&status_text(d, &same, !d.name.trim().is_empty()));
    let label = if same.len() > 1 {
        let i = same.iter().position(|o| o.slot == d.slot).unwrap_or(0) + 1;
        trf(
            "Remove pairing {i} of {name}",
            &[("i", &i), ("name", &title)],
        )
    } else {
        trf("Remove {name}", &[("name", &title)])
    };
    h.remove
        .update_property(&[gtk::accessible::Property::Label(&label)]);
}

/// A line in the middle of the dialog. No big icon: a symbolic icon at that size is blurry.
fn status(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .wrap(true)
        .justify(gtk::Justification::Center)
        .css_classes(["title-3"])
        .vexpand(true)
        .valign(gtk::Align::Center)
        .margin_top(MARGIN)
        .margin_bottom(MARGIN)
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

    fn twin(slot: u8, id: &str, kind: &str, online: bool) -> PairedView {
        PairedView {
            slot,
            id: id.into(),
            name: "MX".into(),
            kind: kind.into(),
            online,
        }
    }

    fn line(r: &ReceiverView, slot: u8) -> String {
        let d = r.devices.iter().find(|d| d.slot == slot).unwrap();
        status_text(d, &same_device(r, d), true)
    }

    #[test]
    fn a_row_says_the_kind_and_whether_it_is_connected() {
        let r = receiver(
            "a",
            vec![dev(1, "M", "mouse", true), dev(2, "K", "keyboard", false)],
        );
        assert_eq!(line(&r, 1), "Mouse · Connected");
        assert_eq!(line(&r, 2), "Keyboard · Not connected");
        // A device with no name is shown by its kind: the line does not say it again.
        let d = dev(3, "", "mouse", false);
        assert_eq!(status_text(&d, &[&d], false), "Not connected");
    }

    #[test]
    fn a_device_on_two_channels_takes_two_slots_and_says_which_is_in_use() {
        let r = receiver(
            "a",
            vec![
                twin(1, "U1", "mouse", false),
                twin(2, "U2", "keyboard", true),
                twin(3, "U1", "mouse", true),
                twin(4, "U2", "keyboard", false),
            ],
        );
        let slots = |d: &PairedView| {
            same_device(&r, d)
                .iter()
                .map(|o| o.slot)
                .collect::<Vec<_>>()
        };
        assert_eq!(slots(&r.devices[0]), [1, 3]);
        assert_eq!(slots(&r.devices[1]), [2, 4]);
        assert_eq!(line(&r, 3), "Mouse · Connected");
        assert_eq!(
            line(&r, 1),
            "Mouse · Same mouse, on another Easy-Switch channel"
        );
        assert_eq!(
            line(&r, 4),
            "Keyboard · Same keyboard, on another Easy-Switch channel",
            "the connected one is slot 2"
        );
        let order: Vec<u8> = display_order(&r.devices).iter().map(|d| d.slot).collect();
        assert_eq!(order, [1, 3, 2, 4], "the slots of a device stay together");
        assert_eq!(free_places(&r), 2, "each slot is a place taken");
    }

    #[test]
    fn with_none_connected_each_slot_says_its_number_and_three_slots_work() {
        let r = receiver(
            "a",
            vec![
                twin(2, "U1", "mouse", false),
                twin(4, "U1", "mouse", false),
                twin(5, "U1", "mouse", false),
            ],
        );
        assert_eq!(line(&r, 2), "Mouse · Not connected · pairing 1 of 3");
        assert_eq!(line(&r, 5), "Mouse · Not connected · pairing 3 of 3");
        let mut on = r.clone();
        on.devices[1].online = true;
        assert_eq!(
            line(&on, 2),
            "Mouse · Same mouse, on another Easy-Switch channel"
        );
        assert_eq!(
            line(&on, 5),
            "Mouse · Same mouse, on another Easy-Switch channel"
        );
    }

    #[test]
    fn devices_without_an_id_are_never_taken_for_the_same_one() {
        let r = receiver(
            "a",
            vec![twin(1, "", "mouse", true), twin(2, "", "mouse", false)],
        );
        assert_eq!(same_device(&r, &r.devices[0]).len(), 1);
        assert_eq!(display_order(&r.devices).len(), 2);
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
        let (heading, body) = remove_question("MX Master 3S", Removal::Alone { only_mouse: false });
        assert_eq!(heading, "Remove MX Master 3S?");
        assert!(body.contains("stops working on this computer until you add it again"));
        assert!(body.contains("settings in Hidra are kept"));
        let (_, strong) = remove_question("MX Master 3S", Removal::Alone { only_mouse: true });
        assert!(strong.contains("only mouse connected now"));
        assert!(strong.contains("another mouse or the keyboard"));
        assert!(strong.contains("settings in Hidra are kept"));
    }

    #[test]
    fn a_device_with_other_slots_is_never_the_only_mouse_and_is_asked_about_by_pairing() {
        let r = receiver(
            "a",
            vec![
                twin(1, "U1", "mouse", false),
                twin(2, "U1", "mouse", true),
                twin(3, "U1", "mouse", false),
            ],
        );
        let all = [r.clone()];
        let by = |i: usize| removal_of(&all, "a", &r.devices[i]);
        assert_eq!(by(0), Removal::Unused { total: 3 });
        assert_eq!(by(1), Removal::InUse { total: 3 });
        let lone = receiver("b", vec![dev(1, "M", "mouse", true)]);
        assert_eq!(
            removal_of(std::slice::from_ref(&lone), "b", &lone.devices[0]),
            Removal::Alone { only_mouse: true }
        );

        let (h, b) = remove_question("M", Removal::Unused { total: 2 });
        assert_eq!(h, "Remove the unused pairing of M?");
        assert!(b.contains("on two Easy-Switch channels"));
        assert!(b.contains("keeps working here on the other."));
        let (_, b) = remove_question("M", Removal::Unused { total: 3 });
        assert!(b.contains("on 3 Easy-Switch channels"));
        assert!(b.contains("on the others."));
        let (h, b) = remove_question("M", Removal::InUse { total: 2 });
        assert_eq!(h, "Remove the pairing in use of M?");
        assert!(b.contains("go to its other channel on this computer"));
        assert!(!b.contains("only mouse"));
        let (_, b) = remove_question("M", Removal::InUse { total: 3 });
        assert!(b.contains("go to one of its other channels"));
    }

    #[test]
    fn an_unpair_that_may_have_happened_is_not_called_done_or_failed() {
        let alone = Removal::Alone { only_mouse: false };
        assert_eq!(unpair_outcome(&Ok(()), "M", alone), "M was removed");
        let part = Removal::Unused { total: 2 };
        assert_eq!(
            unpair_outcome(&Ok(()), "M", part),
            "One pairing of M was removed"
        );
        let io = unpair_outcome(&refused(Why::Io), "M", alone);
        assert_eq!(io, "It is not certain that M was removed. Check the list.");
        assert!(unpair_outcome(&refused(Why::Io), "M", part).contains("pairing of M"));
        assert!(unpair_outcome(&refused(Why::Busy), "M", alone).contains("being added"));
        assert!(unpair_outcome(&refused(Why::Invalid), "M", alone).contains("nothing was removed"));
        assert!(unpair_outcome(&refused(Why::Unknown), "M", alone).contains("receiver"));
        assert_eq!(unpair_outcome(&refused(Why::Other), "M", alone), "plain");
    }
}
