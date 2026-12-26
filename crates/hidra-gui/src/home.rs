//! The home page: one card per device, a click opens its page.

use crate::buttons::descriptor_for;
use crate::picture::{cached, load_texture_in_background};
use crate::receiver_dialog::kind_icon;
use adw::glib;
use adw::prelude::*;
use gtk::gdk;
use hidra_config::lang::{Text, tr, trf, txt};
use hidra_config::{DeviceView, ReceiverView};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

const CARD_WIDTH: i32 = 300;
const CARD_HEIGHT: i32 = 360;
const ART_WIDTH: i32 = 240;
const ART_HEIGHT: i32 = 260;
const CARD_GAP: u32 = 24;
const PAGE_MARGIN: i32 = 32;
const MAX_PER_ROW: u32 = 8;
const STATUS_SPACING: i32 = 8;
const CARD_SPACING: i32 = 10;
const CARD_MARGIN_TOP: i32 = 14;
const CARD_MARGIN_BOTTOM: i32 = 18;
const CARD_MARGIN_SIDE: i32 = 14;
/// A symbolic icon is drawn small, in a round badge: at a large size it looks blurry.
const ICON_SIZE: i32 = 56;
const ADD_DEVICE: Text = txt("Add device");
const NOTHING_NOTE: Text = txt(
    "Connect a supported Logitech mouse through a Logi Bolt receiver, or by Bluetooth in the system settings. Unifying receivers are not supported yet.",
);

/// What a card shows; the cards are rebuilt only when one of these changes.
type CardKey = (String, String, bool, String, String);

/// The kind each receiver gives a paired device, by unit id: what the card of a device with no
/// picture draws. A device on several receivers has the first that says.
pub fn kinds_of(receivers: &[ReceiverView]) -> BTreeMap<String, String> {
    let mut kinds = BTreeMap::new();
    for d in receivers.iter().flat_map(|r| &r.devices) {
        if !d.id.is_empty() {
            kinds.entry(d.id.clone()).or_insert_with(|| d.kind.clone());
        }
    }
    kinds
}

/// The icon of a device with no picture: that of its kind, a mouse when no receiver said.
pub fn fallback_icon(kind: Option<&str>) -> &'static str {
    match kind {
        Some(kind) if !kind.is_empty() => kind_icon(kind),
        _ => "input-mouse-symbolic",
    }
}

/// Whether the home page shows the device: one that is offline and that the user removed in
/// Hidra (no receiver lists it any more) is hidden, and only its saved settings are left.
pub fn listed(d: &DeviceView) -> bool {
    d.online || d.paired != Some(false)
}

pub struct HomePage {
    page: adw::NavigationPage,
    stack: gtk::Stack,
    cards: gtk::FlowBox,
    empty: adw::StatusPage,
    /// "Add device", in the header and on the empty page: shown for a service that can pair.
    add: [gtk::Button; 2],
    pub problems: adw::Banner,
    shown: RefCell<Vec<CardKey>>,
    on_open: Box<dyn Fn(String)>,
}

impl HomePage {
    /// `on_open` gets the id of the device whose card was clicked, `on_add` is called by
    /// "Add device".
    pub fn new(
        on_open: impl Fn(String) + 'static,
        on_add: impl Fn() + Clone + 'static,
        menu: &gtk::MenuButton,
    ) -> Rc<HomePage> {
        let cards = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .homogeneous(true)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .column_spacing(CARD_GAP)
            .row_spacing(CARD_GAP)
            .max_children_per_line(MAX_PER_ROW)
            .margin_top(PAGE_MARGIN)
            .margin_bottom(PAGE_MARGIN)
            .margin_start(PAGE_MARGIN)
            .margin_end(PAGE_MARGIN)
            .build();
        let stack = gtk::Stack::new();
        stack.add_named(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .child(&cards)
                .build(),
            Some("cards"),
        );
        let empty = adw::StatusPage::builder()
            .icon_name("input-mouse-symbolic")
            .title(tr("No devices"))
            .description(NOTHING_NOTE.tr())
            .build();
        stack.add_named(&empty, Some("empty"));
        stack.set_visible_child_name("empty");
        let header_add = gtk::Button::builder()
            .child(
                &adw::ButtonContent::builder()
                    .icon_name("list-add-symbolic")
                    .label(ADD_DEVICE.tr())
                    .build(),
            )
            .tooltip_text(ADD_DEVICE.tr())
            .visible(false)
            .build();
        let empty_add = gtk::Button::builder()
            .label(ADD_DEVICE.tr())
            .css_classes(["pill", "suggested-action"])
            .halign(gtk::Align::Center)
            .visible(false)
            .build();
        empty.set_child(Some(&empty_add));
        let add = [header_add, empty_add];
        for button in &add {
            let on_add = on_add.clone();
            button.connect_clicked(move |_| on_add());
        }
        let header = adw::HeaderBar::new();
        header.pack_start(&add[0]);
        header.pack_end(menu);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        let problems = adw::Banner::builder().use_markup(false).build();
        view.add_top_bar(&problems);
        view.set_content(Some(&stack));
        Rc::new(HomePage {
            page: adw::NavigationPage::new(&view, "Hidra"),
            stack,
            cards,
            empty,
            add,
            problems,
            shown: RefCell::default(),
            on_open: Box::new(on_open),
        })
    }

    pub fn page(&self) -> &adw::NavigationPage {
        &self.page
    }

    /// "Connect a mouse" is wrong advice when the receiver cannot be read.
    pub fn set_connect_note(&self, on: bool) {
        self.empty.set_description(on.then_some(NOTHING_NOTE.tr()));
    }

    /// `can_add`: the service can pair, so "Add device" is shown. `present`: a receiver is
    /// plugged in, so it is offered on the empty page too.
    pub fn set_pairing(&self, can_add: bool, present: bool) {
        self.add[0].set_visible(can_add);
        self.add[1].set_visible(can_add && present);
    }

    /// `kinds`: what the receivers say each device is, by unit id (see `kinds_of`).
    pub fn set_devices(self: &Rc<Self>, devices: &[DeviceView], kinds: &BTreeMap<String, String>) {
        let kind_of = |d: &DeviceView| kinds.get(&d.id).cloned().unwrap_or_default();
        let keys: Vec<CardKey> = devices.iter().map(|d| card_key(d, kind_of(d))).collect();
        if *self.shown.borrow() == keys {
            return;
        }
        self.cards.remove_all();
        for d in devices {
            self.cards.append(&self.card(d, &kind_of(d)));
            // The card is the control: the box around it must not take a second Tab stop.
            if let Some(child) = self.cards.last_child() {
                child.set_focusable(false);
            }
        }
        // One card must not be laid out as the first of a full row.
        self.cards
            .set_max_children_per_line((devices.len() as u32).clamp(1, MAX_PER_ROW));
        self.stack
            .set_visible_child_name(if devices.is_empty() { "empty" } else { "cards" });
        *self.shown.borrow_mut() = keys;
    }

    /// The device picture, its name, battery and connection dot; dimmed when not connected.
    fn card(self: &Rc<Self>, d: &DeviceView, kind: &str) -> gtk::Button {
        let art = gtk::Box::builder()
            .css_classes(["home-card-art"])
            .halign(gtk::Align::Center)
            .build();
        art.append(&self.art(d, kind));
        let name = gtk::Label::builder()
            .label(&d.name)
            .css_classes(["title-2"])
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(CARD_SPACING)
            .margin_top(CARD_MARGIN_TOP)
            .margin_bottom(CARD_MARGIN_BOTTOM)
            .margin_start(CARD_MARGIN_SIDE)
            .margin_end(CARD_MARGIN_SIDE)
            .build();
        content.append(&art);
        content.append(&name);
        content.append(&status_row(d));
        let card = gtk::Button::builder()
            .child(&content)
            .width_request(CARD_WIDTH)
            .height_request(CARD_HEIGHT)
            .build();
        card.set_css_classes(if d.online {
            &["home-card"]
        } else {
            &["home-card", "offline"]
        });
        card.update_property(&[gtk::accessible::Property::Label(&format!(
            "{}, {}",
            d.name,
            battery_text(d)
        ))]);
        let (page, id) = (Rc::downgrade(self), d.id.clone());
        card.connect_clicked(move |_| {
            if let Some(page) = page.upgrade() {
                (page.on_open)(id.clone());
            }
        });
        card
    }

    /// The descriptor's picture, or the icon of the device's kind in a badge when there is none.
    // shortcut: a currentColor picture keeps the colour it had when drawn; no device has one, redraw on a style change if one does.
    fn art(&self, d: &DeviceView, kind: &str) -> gtk::Widget {
        let Some(path) = descriptor_for(&d.name).and_then(|desc| desc.picture.clone()) else {
            return icon_badge(fallback_icon(Some(kind)));
        };
        let art = gtk::Image::builder()
            .width_request(ART_WIDTH)
            .height_request(ART_HEIGHT)
            .pixel_size(ART_HEIGHT)
            .build();
        let fg = self.cards.color();
        if let Some(texture) = cached(&path, &fg) {
            show_art(&art, texture.ok());
            return art.upcast();
        }
        let later = art.clone();
        glib::spawn_future_local(async move {
            let texture = load_texture_in_background(path, fg).await;
            show_art(&later, texture.ok());
        });
        art.upcast()
    }
}

/// The picture, or the mouse icon for `None`. A GtkImage, not a GtkPicture: it asks for
/// `pixel_size`, not for the texture's size.
fn show_art(art: &gtk::Image, texture: Option<gdk::Texture>) {
    match texture {
        Some(t) => art.set_paintable(Some(&t)),
        None => {
            art.set_pixel_size(ICON_SIZE);
            art.set_icon_name(Some("input-mouse-symbolic"));
        }
    }
}

fn card_key(d: &DeviceView, kind: String) -> CardKey {
    (
        d.id.clone(),
        d.name.clone(),
        d.online,
        battery_text(d),
        kind,
    )
}

/// A round badge with a small icon, where a picture of the device would be.
fn icon_badge(icon: &str) -> gtk::Widget {
    let badge = gtk::Box::builder()
        .css_classes(["home-icon-badge"])
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    badge.append(
        &gtk::Image::builder()
            .icon_name(icon)
            .pixel_size(ICON_SIZE)
            .hexpand(true)
            .vexpand(true)
            .build(),
    );
    let room = gtk::Box::builder()
        .width_request(ART_WIDTH)
        .height_request(ART_HEIGHT)
        .build();
    room.append(&badge);
    room.upcast()
}

/// Battery text and connection dot, side by side.
fn status_row(d: &DeviceView) -> gtk::Box {
    let status = gtk::Box::builder()
        .spacing(STATUS_SPACING)
        .halign(gtk::Align::Center)
        .build();
    status.append(
        &gtk::Label::builder()
            .label(battery_text(d))
            .css_classes(["dim-label"])
            .build(),
    );
    status.append(&dot(d.online));
    status
}

pub fn battery_text(d: &DeviceView) -> String {
    match (&d.battery, d.online) {
        (_, false) => tr("Not connected").into(),
        (Some(b), true) => trf("{percent}%", &[("percent", &b.percent)]),
        (None, true) => String::new(),
    }
}

pub fn dot(online: bool) -> gtk::Label {
    let l = gtk::Label::builder()
        .label("●")
        .valign(gtk::Align::Center)
        .build();
    set_dot(&l, online);
    l
}

pub fn set_dot(l: &gtk::Label, online: bool) {
    l.set_css_classes(&["dot", if online { "online" } else { "offline" }]);
    let text = if online {
        tr("Connected")
    } else {
        tr("Not connected")
    };
    l.set_tooltip_text(Some(text));
    // The "●" glyph alone would be read out as a symbol.
    l.update_property(&[gtk::accessible::Property::Label(text)]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(online: bool, paired: Option<bool>) -> DeviceView {
        let mut d: DeviceView =
            serde_json::from_str(include_str!("../tests/fixtures/device.json")).unwrap();
        d.online = online;
        d.paired = paired;
        d
    }

    #[test]
    fn a_device_with_no_picture_has_the_icon_of_its_kind_when_a_receiver_gave_one() {
        use hidra_config::{PairedView, ReceiverView};
        let paired = |slot, id: &str, kind: &str| PairedView {
            slot,
            id: id.into(),
            name: "x".into(),
            kind: kind.into(),
            online: true,
        };
        let receivers = [
            ReceiverView {
                id: "a".into(),
                slots: 6,
                devices: vec![paired(1, "K1", "keyboard"), paired(2, "M1", "mouse")],
            },
            ReceiverView {
                id: "b".into(),
                slots: 6,
                devices: vec![paired(1, "K1", "other"), paired(2, "", "mouse")],
            },
        ];
        let kinds = kinds_of(&receivers);
        assert_eq!(kinds.get("K1").map(String::as_str), Some("keyboard"));
        assert_eq!(kinds.get("M1").map(String::as_str), Some("mouse"));
        assert_eq!(kinds.get(""), None, "no id, no kind");
        assert_eq!(fallback_icon(Some("keyboard")), "input-keyboard-symbolic");
        assert_eq!(fallback_icon(Some("mouse")), "input-mouse-symbolic");
        // Nothing known: what the page always showed.
        assert_eq!(fallback_icon(None), "input-mouse-symbolic");
        assert_eq!(fallback_icon(Some("")), "input-mouse-symbolic");
    }

    #[test]
    fn only_an_offline_device_that_no_receiver_lists_is_hidden() {
        assert!(listed(&device(true, Some(true))));
        assert!(
            listed(&device(false, Some(true))),
            "paired but off: dimmed card"
        );
        assert!(listed(&device(false, None)), "not known: shown as before");
        assert!(listed(&device(true, Some(false))), "online wins");
        assert!(!listed(&device(false, Some(false))));
    }
}
