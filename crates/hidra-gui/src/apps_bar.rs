//! The bar of applications at the top of a device's page: "All apps", one toggle per
//! application profile, and a button to add one. The toggles are one group, so the one chosen
//! is marked and a screen reader reads them as a choice. The names are the user's or an
//! application's: they are shown as plain text, shortened, never read as markup.

use adw::glib;
use adw::prelude::*;
use hidra_config::AppProfile;
use hidra_config::lang::{Text, txt};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

const ALL_APPS: Text = txt("All apps");
const ADD_APP: Text = txt("Add an application");
const REMOVE: Text = txt("Remove");
const REMOVE_TIP: Text = txt("Remove the profile of this application");
const BAR_LABEL: Text = txt("Applications");
const ICON_SIZE: i32 = 16;
const CHIP_SPACING: i32 = 8;
const NAME_CHARS: i32 = 22;
const GENERIC_ICON: &str = "application-x-executable-symbolic";

/// What the bar asks of the window.
pub struct Callbacks {
    /// A toggle was chosen: an application's id, or `None` for "All apps".
    pub on_choose: Box<dyn Fn(Option<String>)>,
    pub on_add: Box<dyn Fn()>,
    /// The chosen application's profile is to be removed.
    pub on_remove: Box<dyn Fn(String)>,
}

/// One application of the bar: its id and what the user sees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub name: String,
}

/// The profiles in the order of the bar: by name, ignoring case, then by id.
pub fn entries(apps: &BTreeMap<String, AppProfile>) -> Vec<Entry> {
    let mut list: Vec<Entry> = apps
        .iter()
        .map(|(id, p)| Entry {
            id: id.clone(),
            name: p.name.clone(),
        })
        .collect();
    list.sort_by_cached_key(|e| (e.name.to_lowercase(), e.id.clone()));
    list
}

pub struct AppsBar {
    root: gtk::Box,
    scroller: gtk::ScrolledWindow,
    chips: gtk::Box,
    remove: gtk::Button,
    /// What the toggles are built from, so a change that is not about them keeps them (and
    /// their focus and scroll position).
    built: RefCell<Vec<Entry>>,
    /// The toggles, "All apps" first, then as `built`.
    toggles: RefCell<Vec<gtk::ToggleButton>>,
    chosen: RefCell<Option<String>>,
    /// True while the toggles are set from the window's choice: they report nothing then.
    updating: Cell<bool>,
    callbacks: Callbacks,
}

impl AppsBar {
    pub fn new(callbacks: Callbacks) -> Rc<AppsBar> {
        let chips = gtk::Box::builder()
            .spacing(CHIP_SPACING)
            .accessible_role(gtk::AccessibleRole::Group)
            .build();
        chips.update_property(&[gtk::accessible::Property::Label(BAR_LABEL.tr())]);
        let scroller = gtk::ScrolledWindow::builder()
            .child(&chips)
            .hexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .build();
        let add = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text(ADD_APP.tr())
            .css_classes(["flat", "circular"])
            .valign(gtk::Align::Center)
            .build();
        add.update_property(&[gtk::accessible::Property::Label(ADD_APP.tr())]);
        let remove = gtk::Button::builder()
            .label(REMOVE.tr())
            .tooltip_text(REMOVE_TIP.tr())
            .css_classes(["flat"])
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        let root = gtk::Box::builder()
            .spacing(CHIP_SPACING)
            .css_classes(["apps-bar"])
            .build();
        root.append(&scroller);
        root.append(&remove);
        root.append(&add);
        let bar = Rc::new(AppsBar {
            root,
            scroller,
            chips,
            remove,
            built: RefCell::default(),
            toggles: RefCell::default(),
            chosen: RefCell::default(),
            updating: Cell::new(false),
            callbacks,
        });
        add.connect_clicked({
            let bar = Rc::downgrade(&bar);
            move |_| {
                if let Some(bar) = bar.upgrade() {
                    (bar.callbacks.on_add)();
                }
            }
        });
        bar.remove.connect_clicked({
            let bar = Rc::downgrade(&bar);
            move |_| {
                let app = bar.upgrade().and_then(|b| b.chosen.borrow().clone());
                if let (Some(bar), Some(app)) = (bar.upgrade(), app) {
                    (bar.callbacks.on_remove)(app);
                }
            }
        });
        bar.rebuild(&[]);
        bar
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// Shows the profiles `apps` and marks `chosen` (`None`: "All apps"). `editable`: the device
    /// takes settings now, so a profile can be removed (an undo would be refused otherwise).
    pub fn set(
        self: &Rc<Self>,
        apps: &BTreeMap<String, AppProfile>,
        chosen: Option<&str>,
        editable: bool,
    ) {
        let list = entries(apps);
        if *self.built.borrow() != list {
            self.rebuild(&list);
        }
        *self.chosen.borrow_mut() = chosen.map(str::to_string);
        self.remove.set_visible(chosen.is_some());
        self.remove.set_sensitive(editable);
        let at = chosen.and_then(|c| list.iter().position(|e| e.id == c));
        self.updating.set(true);
        let toggles = self.toggles.borrow();
        if let Some(toggle) = toggles
            .get(at.map_or(0, |i| i + 1))
            .filter(|t| !t.is_active())
        {
            toggle.set_active(true);
            self.reveal(toggle);
        }
        self.updating.set(false);
    }

    fn rebuild(self: &Rc<Self>, list: &[Entry]) {
        while let Some(child) = self.chips.first_child() {
            self.chips.remove(&child);
        }
        let mut toggles = Vec::new();
        let mut group: Option<gtk::ToggleButton> = None;
        let all = std::iter::once((None, ALL_APPS.tr().to_string(), None));
        let apps = list
            .iter()
            .map(|e| (Some(e.id.clone()), e.name.clone(), Some(icon_of(&e.id))));
        for (id, name, icon) in all.chain(apps) {
            let toggle = chip(&name, icon.as_ref());
            toggle.set_group(group.as_ref());
            group.get_or_insert_with(|| toggle.clone());
            let bar = Rc::downgrade(self);
            toggle.connect_toggled(move |t| {
                let Some(bar) = bar.upgrade().filter(|b| !b.updating.get()) else {
                    return;
                };
                if t.is_active() {
                    (bar.callbacks.on_choose)(id.clone());
                } else if bar.toggles.borrow().len() == 1 {
                    // A group of one lets its button be switched off: it stays chosen.
                    bar.updating.set(true);
                    t.set_active(true);
                    bar.updating.set(false);
                }
            });
            self.chips.append(&toggle);
            toggles.push(toggle);
        }
        *self.toggles.borrow_mut() = toggles;
        *self.built.borrow_mut() = list.to_vec();
    }

    /// Scrolls to `toggle` once it has its place.
    fn reveal(&self, toggle: &gtk::ToggleButton) {
        let (toggle, chips, bar) = (
            toggle.clone(),
            self.chips.clone(),
            self.scroller.hadjustment(),
        );
        glib::idle_add_local_once(move || {
            let Some(b) = toggle.compute_bounds(&chips) else {
                return;
            };
            let (x, end) = (f64::from(b.x()), f64::from(b.x() + b.width()));
            if x < bar.value() {
                bar.set_value(x);
            } else if end > bar.value() + bar.page_size() {
                bar.set_value(end - bar.page_size());
            }
        });
    }
}

/// The icon of an application: its own, or a generic one when it is not installed (or has no
/// desktop file, as a `wm-class:` one).
fn icon_of(id: &str) -> gtk::gio::Icon {
    gtk::gio::DesktopAppInfo::new(id)
        .and_then(|info| info.icon())
        .unwrap_or_else(|| gtk::gio::ThemedIcon::new(GENERIC_ICON).upcast())
}

/// A toggle with a name, and an icon for an application. The name is cut at the end if it is
/// long; the tooltip has all of it.
fn chip(name: &str, icon: Option<&gtk::gio::Icon>) -> gtk::ToggleButton {
    let content = gtk::Box::builder().spacing(CHIP_SPACING).build();
    if let Some(icon) = icon {
        content.append(
            &gtk::Image::builder()
                .gicon(icon)
                .pixel_size(ICON_SIZE)
                .build(),
        );
    }
    // A short name is shown whole and keeps its width (the bar scrolls); a long one is cut.
    let label = gtk::Label::builder().label(name).use_markup(false).build();
    if name.chars().count() > NAME_CHARS as usize {
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.set_width_chars(NAME_CHARS);
        label.set_max_width_chars(NAME_CHARS);
    }
    content.append(&label);
    let toggle = gtk::ToggleButton::builder()
        .child(&content)
        .css_classes(["app-chip"])
        .tooltip_text(name)
        .build();
    toggle.update_property(&[gtk::accessible::Property::Label(name)]);
    toggle
}

/// Used by the window to give the new application's name to the user in a line.
pub fn short(name: &str) -> String {
    const MAX: usize = 40;
    if name.chars().count() <= MAX {
        return name.to_string();
    }
    let cut: String = name.chars().take(MAX).collect();
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str) -> AppProfile {
        AppProfile {
            name: name.into(),
            ..AppProfile::default()
        }
    }

    #[test]
    fn the_bar_is_in_name_order_ignoring_case() {
        let apps = BTreeMap::from([
            ("b.desktop".to_string(), app("firefox")),
            ("a.desktop".to_string(), app("Terminal")),
            ("c.desktop".to_string(), app("Files")),
            ("d.desktop".to_string(), app("files")),
        ]);
        let names: Vec<_> = entries(&apps).into_iter().map(|e| e.id).collect();
        assert_eq!(names, ["c.desktop", "d.desktop", "b.desktop", "a.desktop"]);
    }

    #[test]
    fn a_long_name_is_cut_for_a_line_and_a_short_one_is_not() {
        assert_eq!(short("Terminal"), "Terminal");
        let long = "x".repeat(255);
        assert_eq!(short(&long).chars().count(), 41);
        assert!(short(&long).ends_with('…'));
    }
}
