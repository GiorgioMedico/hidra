//! A device's page: header, the left menu and the pages it switches between.

use crate::easy_switch;
use crate::home::{battery_text, dot, set_dot};
use crate::messages::plain;
use adw::glib;
use adw::prelude::*;
use hidra_config::DeviceView;
use hidra_config::lang::{Text, tr, txt};
use std::cell::RefCell;

const MENU_WIDTH: i32 = 200;
const ICON_SIZE: i32 = 18;
const ROW_SPACING: i32 = 12;
const STATUS_SPACING: i32 = 8;
/// Page name in the `ViewStack`, menu label, symbolic icon.
const BATTERY_PAGE: &str = "battery";
pub const EASY_PAGE: &str = "easy-switch";
/// The pages that are the device's, not a profile's: the bar of applications is not for them.
const NO_APPS_BAR: [&str; 2] = [BATTERY_PAGE, EASY_PAGE];
const MENU: [(&str, Text, &str); 4] = [
    ("keys", txt("Buttons"), "input-mouse-symbolic"),
    (
        "pointer",
        txt("Pointer and scrolling"),
        "input-touchpad-symbolic",
    ),
    (BATTERY_PAGE, txt("Battery"), "battery-symbolic"),
    (EASY_PAGE, txt("Easy-Switch"), "computer-symbolic"),
];

pub struct DevicePage {
    pub page: adw::NavigationPage,
    /// The Buttons / Pointer / Battery / Easy-Switch pages; the menu drives it.
    pub pages: adw::ViewStack,
    /// The menu's row for Easy-Switch: only for a device that has channels.
    easy_row: gtk::ListBoxRow,
    easy_page: adw::ViewStackPage,
    title: adw::WindowTitle,
    battery: gtk::Label,
    dot: gtk::Label,
    /// The daemon's `errors` for the device: saved values it could not apply or had to
    /// drop. SetSettings succeeding does not mean the mouse took the value.
    errors: adw::Banner,
    logged: RefCell<Logged>,
    /// What is wrong with Hidra as a whole; as on the home page.
    pub problems: adw::Banner,
    /// Under the bar of applications: why the profiles cannot switch, if they cannot.
    pub switching: adw::Banner,
}

impl DevicePage {
    pub fn new(
        keys: &gtk::Widget,
        pointer: &gtk::Widget,
        battery: &gtk::Widget,
        easy: &gtk::Widget,
        apps: &gtk::Widget,
    ) -> DevicePage {
        let pages = adw::ViewStack::new();
        for (widget, (name, title, _)) in [keys, pointer, battery, easy].into_iter().zip(MENU) {
            pages.add_titled(widget, Some(name), title.tr());
        }
        let easy_page = pages.page(easy);
        easy_page.set_visible(false);
        let title = adw::WindowTitle::new("", "");
        let battery_label = gtk::Label::builder().css_classes(["dim-label"]).build();
        let dot = dot(true);
        let status = gtk::Box::builder().spacing(STATUS_SPACING).build();
        status.append(&battery_label);
        status.append(&dot);
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        header.pack_end(&status);
        let errors = adw::Banner::builder().use_markup(false).build();

        let body = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let (side, easy_row) = menu(&pages);
        body.append(&side);
        body.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        let switching = adw::Banner::builder().use_markup(false).build();
        // The profiles are for the buttons and the pointer; the battery is the mouse's.
        let top = gtk::Box::new(gtk::Orientation::Vertical, 0);
        top.append(apps);
        top.append(&switching);
        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        column.append(&top);
        column.append(&pages);
        pages.set_vexpand(true);
        column.set_hexpand(true);
        let show_top = {
            let top = top.clone();
            move |pages: &adw::ViewStack| {
                let name = pages.visible_child_name();
                top.set_visible(!NO_APPS_BAR.contains(&name.as_deref().unwrap_or_default()));
            }
        };
        show_top(&pages);
        pages.connect_visible_child_name_notify(show_top);
        body.append(&column);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        let problems = adw::Banner::builder().use_markup(false).build();
        view.add_top_bar(&problems);
        view.add_top_bar(&errors);
        view.set_content(Some(&body));
        DevicePage {
            page: adw::NavigationPage::new(&view, tr("Device")),
            pages,
            easy_row,
            easy_page,
            title,
            battery: battery_label,
            dot,
            errors,
            logged: RefCell::default(),
            problems,
            switching,
        }
    }

    /// Header and banner follow the daemon's view of the device.
    pub fn show(&self, d: &DeviceView) {
        self.page.set_title(&d.name);
        self.title.set_title(&d.name);
        self.battery.set_label(&battery_text(d));
        set_dot(&self.dot, d.online);
        let text = errors_text(&d.errors);
        for e in self.logged.borrow_mut().new_ones(&d.id, &d.errors) {
            eprintln!("hidra: {}: {e}", d.name);
        }
        self.errors.set_title(&text);
        self.errors.set_revealed(!d.errors.is_empty());
        let channels = easy_switch::available(d);
        self.easy_row.set_visible(channels);
        // Hiding the current page makes the stack show another one, and the menu follows.
        self.easy_page.set_visible(channels);
    }
}

/// The menu on the left, and the row of the page that is not always there; it and `pages`
/// always show the same page.
fn menu(pages: &adw::ViewStack) -> (gtk::Box, gtk::ListBoxRow) {
    let list = gtk::ListBox::builder()
        .css_classes(["navigation-sidebar", "device-menu"])
        .selection_mode(gtk::SelectionMode::Browse)
        .hexpand(true)
        .build();
    for (_, title, icon) in MENU {
        let row = gtk::Box::builder().spacing(ROW_SPACING).build();
        row.append(
            &gtk::Image::builder()
                .icon_name(icon)
                .pixel_size(ICON_SIZE)
                .build(),
        );
        row.append(
            &gtk::Label::builder()
                .label(title.tr())
                .xalign(0.0)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .hexpand(true)
                .build(),
        );
        list.append(&row);
    }
    let select = {
        let list = list.clone();
        move |name: Option<glib::GString>| {
            let at = MENU.iter().position(|(n, ..)| Some(*n) == name.as_deref());
            list.select_row(at.and_then(|i| list.row_at_index(i as i32)).as_ref());
        }
    };
    select(pages.visible_child_name());
    pages.connect_visible_child_name_notify(move |p| select(p.visible_child_name()));
    let pages = pages.clone();
    list.connect_row_selected(move |_, row| {
        if let Some((name, ..)) = row.and_then(|r| MENU.get(r.index() as usize)) {
            pages.set_visible_child_name(name);
        }
    });
    let side = gtk::Box::builder()
        .css_classes(["device-side"])
        .width_request(MENU_WIDTH)
        .hexpand(false)
        .build();
    side.append(&list);
    let easy = MENU.iter().position(|(n, ..)| *n == EASY_PAGE);
    let row = easy.and_then(|i| list.row_at_index(i as i32));
    (side, row.expect("the menu has the Easy-Switch row"))
}

/// The errors of the device shown that are already in the log.
#[derive(Default)]
struct Logged {
    id: String,
    errors: Vec<String>,
}

impl Logged {
    /// Those of `errors` to log now: once per change, not at every redraw.
    fn new_ones(&mut self, id: &str, errors: &[String]) -> Vec<String> {
        let before = std::mem::replace(
            self,
            Logged {
                id: id.into(),
                errors: errors.to_vec(),
            },
        );
        let logged = |e: &&String| before.id == id && before.errors.contains(e);
        errors.iter().filter(|e| !logged(e)).cloned().collect()
    }
}

/// One line per problem the daemon reported, in plain words, each said once.
fn errors_text(errors: &[String]) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in errors.iter().map(|e| plain(None, e)) {
        if !lines.contains(&line) {
            lines.push(line);
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_are_listed_one_per_line() {
        assert_eq!(errors_text(&[]), "");
        let two = [
            "dpi: device disconnected".to_string(),
            "wheel: device disconnected".to_string(),
        ];
        assert_eq!(
            errors_text(&two),
            "DPI: the device disconnected.\nWheel: the device disconnected."
        );
    }

    #[test]
    fn unknown_errors_are_one_line() {
        let two = [
            "dropped saved buttons.0x00C4: unknown key name KEY_X".to_string(),
            "dropped wheel".to_string(),
        ];
        assert_eq!(errors_text(&two), "Some saved settings were not applied.");
    }

    #[test]
    fn each_error_is_logged_once_also_behind_the_same_line() {
        let list = |e: &[&str]| e.iter().map(|e| (*e).to_string()).collect::<Vec<_>>();
        let (a, ab) = (list(&["dropped a"]), list(&["dropped a", "dropped b"]));
        assert_eq!(errors_text(&a), errors_text(&ab));
        let mut logged = Logged::default();
        assert_eq!(logged.new_ones("1", &a), a);
        assert!(logged.new_ones("1", &a).is_empty(), "a redraw");
        assert_eq!(logged.new_ones("1", &ab), ["dropped b"]);
        assert!(logged.new_ones("1", &[]).is_empty());
        assert_eq!(logged.new_ones("1", &a), a, "it came back");
        assert_eq!(logged.new_ones("2", &a), a, "another device");
    }

    #[test]
    fn known_causes_are_in_plain_words() {
        let one = ["dpi: device disconnected".to_string()];
        assert_eq!(errors_text(&one), "DPI: the device disconnected.");
    }
}
