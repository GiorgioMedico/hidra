//! The widgets of the add dialog, a function per page. Everything here works from the keyboard
//! and from a mouse that is not the one being added.

use super::{Click, FoundRow, Outcome, Page, Place, Reason, digits_words, sequence_words};
use crate::buttons::descriptor_for;
use crate::picture::{cached, load_texture_in_background};
use crate::receiver_dialog::places_text;
use adw::glib;
use adw::prelude::*;
use hidra_config::lang::{Text, tr, trf, txt};
use std::cell::RefCell;
use std::rc::Rc;

const SEARCHING: Text = txt("Searching for devices…");
const HOW_TO: Text = txt("Hold the Easy-Switch button for 3 seconds, until its light blinks fast.");
const FOUND: Text = txt("Devices found");
const CONNECT: Text = txt("Connect");
const TRY_AGAIN: Text = txt("Try again");
const NOT_ADDED: Text = txt("Could not add the device");
const BOTH_BUTTONS: Text = txt("Then press both buttons together.");
const THEN_ENTER: Text = txt("Then press Enter.");
const PAGE_MARGIN: i32 = 28;
const PAGE_SPACING: i32 = 14;
const TEXT_CHARS: i32 = 40;
/// Titles are bigger type: fewer characters keep the dialog at its width.
const TITLE_CHARS: i32 = 30;
const BADGE_ICON: i32 = 40;
const SMALL_BADGE_ICON: i32 = 24;
const SPINNER_SIZE: i32 = 40;
const LINE_SPINNER: i32 = 20;
const ICON_SIZE: i32 = 24;
const ART_SIZE: i32 = 150;
const KEY_ICON: i32 = 28;
/// Arrows per row: ten make two rows of five.
const KEYS_PER_ROW: u32 = 5;
const GRID_GAP: i32 = 6;
const LIST_HEIGHT: i32 = 200;
/// More room above the first page: it has the most empty space.
const SEARCH_TOP: i32 = 12;

/// What a button on a page asks of the dialog.
#[derive(Clone)]
pub enum Action {
    TryAgain,
    Connect(u16),
    Begin(String),
    /// `Done` or `Open` on the last page.
    Finish {
        id: String,
        open: bool,
    },
    ShowReceivers,
}

pub type Act = Rc<dyn Fn(Action)>;

/// A page, and the widget that takes the focus when it is shown.
pub struct Built {
    pub widget: gtk::Widget,
    pub focus: Option<gtk::Widget>,
}

/// What the last page needs from the window.
pub struct DoneInfo {
    pub id: String,
    pub title: String,
    pub outcome: Outcome,
}

pub fn build(page: &Page, act: &Act, done: Option<&DoneInfo>) -> Built {
    match page {
        Page::Starting => spinner_page(tr("Getting ready…"), None),
        Page::NoReceiver => message(
            "dialog-warning-symbolic",
            Tone::Warning,
            tr("Plug in the Logi Bolt receiver."),
            tr("Hidra cannot see a receiver. Plug it into a USB port, then try again."),
            Some((TRY_AGAIN.tr(), Action::TryAgain)),
            act,
        ),
        Page::Full => message(
            "dialog-information-symbolic",
            Tone::Plain,
            tr("The receiver is full"),
            tr(
                "A Logi Bolt receiver holds up to 6 devices. Remove one that you no longer use to make room.",
            ),
            Some((tr("Devices on the receiver"), Action::ShowReceivers)),
            act,
        ),
        Page::Choose(places) => choose(places, act),
        // Kept by the dialog, see `Search`.
        Page::Searching(_) => Built {
            widget: gtk::Box::new(gtk::Orientation::Vertical, 0).upcast(),
            focus: None,
        },
        Page::Connecting(name) => spinner_page(
            &trf("Connecting to {name}…", &[("name", name)]),
            Some(tr("Keep it close to the receiver.")),
        ),
        Page::Clicks {
            name,
            clicks,
            marked,
        } => clicks_page(name, clicks, *marked),
        Page::Digits { name, digits } => digits_page(name, digits),
        Page::Done { .. } => finished(done, act),
        Page::Failed(reason) => failed(*reason, act),
        Page::Lost => message(
            "dialog-warning-symbolic",
            Tone::Warning,
            tr("Hidra's service stopped"),
            tr("Adding the device was cancelled. Try again in a moment."),
            Some((TRY_AGAIN.tr(), Action::TryAgain)),
            act,
        ),
        Page::Problem(text) => message(
            "dialog-warning-symbolic",
            Tone::Warning,
            NOT_ADDED.tr(),
            text,
            Some((TRY_AGAIN.tr(), Action::TryAgain)),
            act,
        ),
    }
}

#[derive(Clone, Copy)]
enum Tone {
    Plain,
    Warning,
    Success,
}

impl Tone {
    fn css(self) -> &'static str {
        match self {
            Tone::Plain => "plain",
            Tone::Warning => "warning",
            Tone::Success => "success",
        }
    }
}

/// A round badge with an icon.
fn badge(icon: &str, tone: Tone) -> gtk::Widget {
    let image = gtk::Image::builder()
        .icon_name(icon)
        .pixel_size(BADGE_ICON)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    let ring = gtk::Box::builder()
        .css_classes(["pair-badge", tone.css()])
        .halign(gtk::Align::Center)
        .build();
    ring.append(&image);
    ring.upcast()
}

fn title_label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .css_classes(["title-2"])
        .wrap(true)
        .justify(gtk::Justification::Center)
        .max_width_chars(TITLE_CHARS)
        .build()
}

fn text_label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .css_classes(["dim-label"])
        .wrap(true)
        .justify(gtk::Justification::Center)
        .max_width_chars(TEXT_CHARS)
        .build()
}

fn column() -> gtk::Box {
    gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(PAGE_SPACING)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .margin_top(PAGE_MARGIN)
        .margin_bottom(PAGE_MARGIN)
        .margin_start(PAGE_MARGIN)
        .margin_end(PAGE_MARGIN)
        .vexpand(true)
        .build()
}

fn pill(label: &str, on_click: impl Fn() + 'static) -> gtk::Button {
    let button = gtk::Button::builder()
        .label(label)
        .css_classes(["pill", "suggested-action"])
        .halign(gtk::Align::Center)
        .margin_top(PAGE_SPACING)
        .build();
    button.connect_clicked(move |_| on_click());
    button
}

/// Icon, title, text and perhaps one button.
fn message(
    icon: &str,
    tone: Tone,
    title: &str,
    text: &str,
    button: Option<(&str, Action)>,
    act: &Act,
) -> Built {
    let body = column();
    body.append(&badge(icon, tone));
    body.append(&title_label(title));
    body.append(&text_label(text));
    let mut focus = None;
    if let Some((label, action)) = button {
        let act = act.clone();
        let button = pill(label, move || act(action.clone()));
        body.append(&button);
        focus = Some(button.upcast());
    }
    Built {
        widget: body.upcast(),
        focus,
    }
}

fn spinner(label: &str, size: i32) -> gtk::Spinner {
    let spinner = gtk::Spinner::builder()
        .spinning(true)
        .width_request(size)
        .height_request(size)
        .halign(gtk::Align::Center)
        .build();
    spinner.update_property(&[gtk::accessible::Property::Label(label)]);
    spinner
}

fn spinner_page(title: &str, text: Option<&str>) -> Built {
    let body = column();
    body.append(&spinner(title, SPINNER_SIZE));
    body.append(&title_label(title));
    if let Some(text) = text {
        body.append(&text_label(text));
    }
    Built {
        widget: body.upcast(),
        focus: None,
    }
}

fn choose(places: &[Place], act: &Act) -> Built {
    let body = column();
    body.append(&title_label(tr("Which receiver?")));
    body.append(&text_label(tr(
        "More than one receiver has room for a device.",
    )));
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .width_request(320)
        .margin_top(PAGE_SPACING)
        .build();
    let mut first = None;
    for place in places {
        let row = adw::ActionRow::builder()
            .title(trf("Receiver {n}", &[("n", &place.number)]))
            .subtitle(places_text(place.free))
            .activatable(true)
            .build();
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        let (act, id) = (act.clone(), place.receiver.clone());
        row.connect_activated(move |_| act(Action::Begin(id.clone())));
        list.append(&row);
        first.get_or_insert(row);
    }
    body.append(&list);
    Built {
        widget: body.upcast(),
        focus: first.map(Cast::upcast),
    }
}

fn failed(reason: Reason, act: &Act) -> Built {
    message(
        "dialog-warning-symbolic",
        Tone::Warning,
        NOT_ADDED.tr(),
        reason.text(),
        Some((TRY_AGAIN.tr(), Action::TryAgain)),
        act,
    )
}

/// One arrow: its place in the sequence, the arrow and the word.
fn key(n: usize, click: Click, pressed: bool) -> gtk::Box {
    let icon = match click {
        Click::Left => "go-previous-symbolic",
        Click::Right => "go-next-symbolic",
    };
    let cell = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .css_classes(["passkey-key"])
        .accessible_role(gtk::AccessibleRole::Presentation)
        .build();
    if pressed {
        cell.add_css_class("pressed");
    }
    cell.append(
        &gtk::Label::builder()
            .label(n.to_string())
            .css_classes(["caption", "dim-label"])
            .build(),
    );
    cell.append(
        &gtk::Image::builder()
            .icon_name(icon)
            .pixel_size(KEY_ICON)
            .build(),
    );
    // Caption size: "Nach rechts" must not push the dialog wider than its width.
    cell.append(
        &gtk::Label::builder()
            .label(click.word())
            .css_classes(["caption"])
            .build(),
    );
    cell
}

fn clicks_page(name: &str, clicks: &[Click], marked: usize) -> Built {
    let body = column();
    body.append(&title_label(&trf(
        "Click the buttons of {name} in this order",
        &[("name", &name)],
    )));
    let grid = gtk::Grid::builder()
        .column_spacing(GRID_GAP)
        .row_spacing(GRID_GAP)
        .column_homogeneous(true)
        .halign(gtk::Align::Center)
        .focusable(true)
        .accessible_role(gtk::AccessibleRole::Group)
        .margin_top(PAGE_SPACING)
        .build();
    for (i, click) in clicks.iter().enumerate() {
        let (row, col) = (i as u32 / KEYS_PER_ROW, i as u32 % KEYS_PER_ROW);
        grid.attach(
            &key(i + 1, *click, i < marked),
            col as i32,
            row as i32,
            1,
            1,
        );
    }
    // The words, read in one go; the marks are not part of it: they are only a hint.
    let said = trf(
        "Click in this order: {sequence}. Then press both buttons together.",
        &[("sequence", &sequence_words(clicks))],
    );
    grid.update_property(&[gtk::accessible::Property::Label(&said)]);
    body.append(&grid);
    body.append(&both_buttons());
    Built {
        focus: Some(grid.clone().upcast()),
        widget: body.upcast(),
    }
}

fn both_buttons() -> gtk::Box {
    let line = gtk::Box::builder()
        .spacing(8)
        .halign(gtk::Align::Center)
        .margin_top(PAGE_SPACING)
        .build();
    line.append(
        &gtk::Image::builder()
            .icon_name("input-mouse-symbolic")
            .pixel_size(ICON_SIZE)
            .build(),
    );
    line.append(
        &gtk::Label::builder()
            .label(BOTH_BUTTONS.tr())
            .css_classes(["heading"])
            .build(),
    );
    line
}

fn digits_page(name: &str, digits: &str) -> Built {
    let body = column();
    body.append(&title_label(&trf(
        "Type this code on {name}",
        &[("name", &name)],
    )));
    let row = gtk::Box::builder()
        .spacing(GRID_GAP)
        .halign(gtk::Align::Center)
        .focusable(true)
        .accessible_role(gtk::AccessibleRole::Group)
        .margin_top(PAGE_SPACING)
        .build();
    for digit in digits.chars() {
        row.append(
            &gtk::Label::builder()
                .label(digit.to_string())
                .css_classes(["passkey-digit"])
                .accessible_role(gtk::AccessibleRole::Presentation)
                .build(),
        );
    }
    let said = trf(
        "Type this code, then press Enter: {digits}",
        &[("digits", &digits_words(digits))],
    );
    row.update_property(&[gtk::accessible::Property::Label(&said)]);
    body.append(&row);
    body.append(&text_label(THEN_ENTER.tr()));
    Built {
        focus: Some(row.clone().upcast()),
        widget: body.upcast(),
    }
}

/// The picture of the device Hidra knows, else the icon of its kind.
fn art(title: &str) -> gtk::Image {
    let art = gtk::Image::builder()
        .pixel_size(ART_SIZE)
        .icon_name("input-mouse-symbolic")
        .halign(gtk::Align::Center)
        .build();
    let Some(path) = descriptor_for(title).and_then(|d| d.picture.clone()) else {
        return art;
    };
    let fg = art.color();
    if let Some(Ok(texture)) = cached(&path, &fg) {
        art.set_paintable(Some(&texture));
        return art;
    }
    let later = art.clone();
    glib::spawn_future_local(async move {
        if let Ok(texture) = load_texture_in_background(path, fg).await {
            later.set_paintable(Some(&texture));
        }
    });
    art
}

fn finished(done: Option<&DoneInfo>, act: &Act) -> Built {
    let Some(done) = done else {
        return spinner_page(tr("Getting ready…"), None);
    };
    let body = column();
    // The picture of the device with a check on it.
    let check = badge("object-select-symbolic", Tone::Success);
    check.add_css_class("small");
    if let Some(image) = check.first_child().and_downcast::<gtk::Image>() {
        image.set_pixel_size(SMALL_BADGE_ICON);
    }
    check.set_halign(gtk::Align::End);
    check.set_valign(gtk::Align::End);
    let picture = gtk::Overlay::builder()
        .halign(gtk::Align::Center)
        .child(&art(&done.title))
        .build();
    picture.add_overlay(&check);
    body.append(&picture);
    body.append(&title_label(&trf(
        "{name} is connected",
        &[("name", &done.title)],
    )));
    body.append(&text_label(done.outcome.text()));
    let (act, id, open) = (act.clone(), done.id.clone(), done.outcome == Outcome::Ready);
    let button = pill(done.outcome.button(), move || {
        act(Action::Finish {
            id: id.clone(),
            open,
        });
    });
    body.append(&button);
    Built {
        widget: body.upcast(),
        focus: Some(button.upcast()),
    }
}

/// The search page: kept while the dialog searches, so a device that is found does not
/// rebuild the list under the user's hand.
pub struct Search {
    pub root: gtk::Box,
    list: gtk::ListBox,
    /// The heading and the list: only once something is found.
    found: gtk::Box,
    rows: RefCell<Vec<(u16, adw::ActionRow)>>,
}

impl Search {
    pub fn new() -> Search {
        let root = column();
        root.set_valign(gtk::Align::Fill);
        // The list fills the width; the texts stay centred.
        root.set_halign(gtk::Align::Fill);
        root.set_margin_top(SEARCH_TOP);
        root.append(&badge("system-search-symbolic", Tone::Plain));
        root.append(&title_label(HOW_TO.tr()));
        let status = gtk::Box::builder()
            .spacing(10)
            .halign(gtk::Align::Center)
            .margin_top(6)
            .build();
        status.append(&spinner(SEARCHING.tr(), LINE_SPINNER));
        status.append(
            &gtk::Label::builder()
                .label(SEARCHING.tr())
                .css_classes(["dim-label"])
                .build(),
        );
        root.append(&status);
        let heading = gtk::Label::builder()
            .label(FOUND.tr())
            .css_classes(["heading"])
            .halign(gtk::Align::Start)
            .build();
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .valign(gtk::Align::Start)
            .build();
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_height(LIST_HEIGHT)
            .vexpand(true)
            .child(&list)
            .build();
        let found = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .margin_top(PAGE_SPACING)
            .visible(false)
            .vexpand(true)
            .build();
        found.append(&heading);
        found.append(&scroll);
        root.append(&found);
        Search {
            root,
            list,
            found,
            rows: RefCell::default(),
        }
    }

    /// Rows come and go in place. The first device that shows up gets the focus: the user may
    /// be on a keyboard, and the mouse being added cannot click.
    /// A search that starts shows no device of an earlier one.
    pub fn reset(&self) {
        self.rows.take();
        self.list.remove_all();
        self.found.set_visible(false);
    }

    pub fn update(&self, found: &[FoundRow], act: &Act) -> Option<gtk::Widget> {
        let was_empty = self.rows.borrow().is_empty();
        self.rows.borrow_mut().retain(|(key, row)| {
            let kept = found.iter().any(|f| f.key == *key);
            if !kept {
                self.list.remove(row);
            }
            kept
        });
        let mut first = None;
        for (at, f) in found.iter().enumerate() {
            let known = self
                .rows
                .borrow()
                .iter()
                .find(|(k, _)| *k == f.key)
                .map(|(_, r)| r.clone());
            match known {
                Some(row) => {
                    row.set_title(&f.title);
                    row.set_subtitle(&f.subtitle);
                    row.set_subtitle_lines(1);
                    row.set_visible(true);
                }
                None => {
                    let (row, button) = found_row(f, act);
                    self.list.insert(&row, at as i32);
                    self.rows.borrow_mut().push((f.key, row));
                    first.get_or_insert(button);
                }
            }
        }
        self.found.set_visible(!found.is_empty());
        first.filter(|_| was_empty).map(Cast::upcast)
    }
}

fn found_row(f: &FoundRow, act: &Act) -> (adw::ActionRow, gtk::Button) {
    let row = adw::ActionRow::builder()
        .title(&f.title)
        .use_markup(false)
        .subtitle(&f.subtitle)
        .title_lines(1)
        .subtitle_lines(1)
        .build();
    row.add_prefix(
        &gtk::Image::builder()
            .icon_name(f.icon)
            .pixel_size(ICON_SIZE)
            .build(),
    );
    let button = gtk::Button::builder()
        .label(CONNECT.tr())
        .valign(gtk::Align::Center)
        .css_classes(["suggested-action"])
        .build();
    let label = trf("Connect {name}", &[("name", &f.title)]);
    button.update_property(&[gtk::accessible::Property::Label(&label)]);
    let (act, key) = (act.clone(), f.key);
    button.connect_clicked(move |_| act(Action::Connect(key)));
    row.add_suffix(&button);
    row.set_activatable_widget(Some(&button));
    (row, button)
}
