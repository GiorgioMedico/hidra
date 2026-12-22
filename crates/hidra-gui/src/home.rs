//! The home page: one card per device, a click opens its page.

use crate::buttons::descriptor_for;
use crate::picture::{cached, load_texture_in_background};
use adw::glib;
use adw::prelude::*;
use gtk::gdk;
use hidra_config::DeviceView;
use hidra_config::lang::{Text, tr, trf, txt};
use std::cell::RefCell;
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
const ICON_SIZE: i32 = 96;
const NOTHING_NOTE: Text = txt(
    "Connect a supported Logitech mouse through a Logi Bolt receiver. Bluetooth and Unifying receivers are not supported yet.",
);

/// What a card shows; the cards are rebuilt only when one of these changes.
type CardKey = (String, String, bool, String);

pub struct HomePage {
    page: adw::NavigationPage,
    stack: gtk::Stack,
    cards: gtk::FlowBox,
    empty: adw::StatusPage,
    pub problems: adw::Banner,
    shown: RefCell<Vec<CardKey>>,
    on_open: Box<dyn Fn(String)>,
}

impl HomePage {
    /// `on_open` gets the id of the device whose card was clicked.
    pub fn new(on_open: impl Fn(String) + 'static, menu: &gtk::MenuButton) -> Rc<HomePage> {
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
        let header = adw::HeaderBar::new();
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

    pub fn set_devices(self: &Rc<Self>, devices: &[DeviceView]) {
        let keys: Vec<CardKey> = devices.iter().map(card_key).collect();
        if *self.shown.borrow() == keys {
            return;
        }
        self.cards.remove_all();
        for d in devices {
            self.cards.append(&self.card(d));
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
    fn card(self: &Rc<Self>, d: &DeviceView) -> gtk::Button {
        let art = gtk::Box::builder()
            .css_classes(["home-card-art"])
            .halign(gtk::Align::Center)
            .build();
        art.append(&self.art(d));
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

    /// The descriptor's picture, or a plain mouse icon when there is none.
    // shortcut: a currentColor picture keeps the colour it had when drawn; no device has one, redraw on a style change if one does.
    fn art(&self, d: &DeviceView) -> gtk::Image {
        let art = gtk::Image::builder()
            .width_request(ART_WIDTH)
            .height_request(ART_HEIGHT)
            .pixel_size(ART_HEIGHT)
            .build();
        let Some(path) = descriptor_for(&d.name).and_then(|desc| desc.picture.clone()) else {
            show_art(&art, None);
            return art;
        };
        let fg = self.cards.color();
        if let Some(texture) = cached(&path, &fg) {
            show_art(&art, texture.ok());
            return art;
        }
        let later = art.clone();
        glib::spawn_future_local(async move {
            let texture = load_texture_in_background(path, fg).await;
            show_art(&later, texture.ok());
        });
        art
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

fn card_key(d: &DeviceView) -> CardKey {
    (d.id.clone(), d.name.clone(), d.online, battery_text(d))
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
