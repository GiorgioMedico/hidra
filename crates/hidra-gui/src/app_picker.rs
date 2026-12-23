//! The dialog that adds an application: the installed ones, with icon and name and a search
//! field, those that already have a profile left out. Names come from desktop files, so they
//! are shown as plain text.

use adw::glib;
use adw::prelude::*;
use gtk::gio;
use hidra_config::lang::{Text, txt};
use hidra_config::{APP_TEXT_MAX, AppProfile, check_app};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::future::Future;
use std::rc::Rc;

const TITLE: Text = txt("Add an application");
const SEARCH_HINT: Text = txt("Search for an application");
const NO_MATCH: Text = txt("No results");
const NONE_LEFT: Text = txt("Every installed application is already here.");
const LAST_USED: Text = txt("Last used");
const NOT_HERE: Text = txt(
    "Not here, or its profile does not switch? Use the application for a moment, then come back: it will be at the top.",
);
const DIALOG_WIDTH: i32 = 420;
const DIALOG_HEIGHT: i32 = 560;
const ICON_SIZE: i32 = 32;
const MARGIN: i32 = 12;
const GENERIC_ICON: &str = "application-x-executable-symbolic";
const WM_CLASS: &str = "wm-class:";

/// An installed application as the picker lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub id: String,
    pub name: String,
    /// Shown under the name when another row has the same one.
    pub detail: Option<String>,
}

/// A name for the profile: what the application calls itself, without control characters and
/// within the limit; its id when that leaves nothing.
fn name_for(shown: &str, id: &str) -> String {
    let cleaned: String = shown
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let name: String = cleaned.trim().chars().take(APP_TEXT_MAX).collect();
    if name.is_empty() {
        id.to_string()
    } else {
        name
    }
}

/// Whether an installed entry can have a profile that is ever active: it is shown in menus,
/// and it does not run in a terminal (the window in front would be the terminal's).
pub fn listable(should_show: bool, terminal: bool) -> bool {
    should_show && !terminal
}

/// The ids of rows that have the same name (ignoring case) go under the name.
fn label_equal_names(list: &mut [Candidate]) {
    let key = |c: &Candidate| c.name.to_lowercase();
    let names: Vec<String> = list.iter().map(key).collect();
    for (c, name) in list.iter_mut().zip(&names) {
        if names.iter().filter(|n| *n == name).count() > 1 {
            c.detail = Some(c.id.clone());
        }
    }
}

/// The applications to offer from `(id, name, listable)`: each id once, those in `taken` and
/// those the daemon would refuse left out, by name.
pub fn candidates<'a>(
    installed: impl IntoIterator<Item = (&'a str, &'a str, bool)>,
    taken: &BTreeMap<String, AppProfile>,
) -> Vec<Candidate> {
    let mut list: Vec<Candidate> = Vec::new();
    for (id, shown, visible) in installed {
        let name = name_for(shown, id);
        let fits = visible && check_app(id, &name).is_ok();
        if fits && !taken.contains_key(id) && !list.iter().any(|c| c.id == id) {
            list.push(Candidate {
                id: id.to_string(),
                name,
                detail: None,
            });
        }
    }
    list.sort_by_cached_key(|c| (c.name.to_lowercase(), c.id.clone()));
    label_equal_names(&mut list);
    list
}

/// The application the service says was in front last, as a row: named by the installed
/// application with that id (`installed_name`), else by its class after `wm-class:`, else by
/// its id. `None`: there is none, it has a profile, or the daemon would refuse it.
pub fn last_used(
    id: &str,
    installed_name: Option<&str>,
    taken: &BTreeMap<String, AppProfile>,
) -> Option<Candidate> {
    let class = id.strip_prefix(WM_CLASS);
    if id.is_empty() || taken.contains_key(id) || class.is_some_and(|c| c.trim().is_empty()) {
        return None;
    }
    let shown = installed_name.or(class).unwrap_or(id);
    let name = name_for(shown, id);
    check_app(id, &name).ok()?;
    Some(Candidate {
        id: id.to_string(),
        name,
        detail: None,
    })
}

/// Whether `name` is what a search for `query` wants: every word of it is in the name,
/// ignoring case.
pub fn matches(name: &str, query: &str) -> bool {
    let name = name.to_lowercase();
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| name.contains(word))
}

/// The installed application with `id`, for its icon and name.
fn installed(id: &str) -> Option<gio::DesktopAppInfo> {
    gio::DesktopAppInfo::new(id)
}

/// Opens the dialog over `parent`. `on_pick` gets the id and the name of the one chosen.
/// `last` answers with the application that was in front last, if the service knows one: the
/// dialog does not wait for it, the row comes when it does. `follows`: the service is told of the
/// application in front, so using one brings it to the top.
pub fn choose(
    parent: &impl IsA<gtk::Widget>,
    taken: &BTreeMap<String, AppProfile>,
    follows: bool,
    last: impl Future<Output = Option<String>> + 'static,
    on_pick: impl Fn(String, String) + 'static,
) {
    let infos = gio::AppInfo::all();
    let ids: Vec<Option<String>> = infos
        .iter()
        .map(|i| i.id().map(|s| s.to_string()))
        .collect();
    let rows = infos.iter().zip(&ids).filter_map(|(info, id)| {
        let terminal = info
            .downcast_ref::<gio::DesktopAppInfo>()
            .is_some_and(|d| d.boolean("Terminal"));
        let name = info.display_name();
        let listed = listable(info.should_show(), terminal);
        Some((id.as_deref()?, name.to_string(), listed))
    });
    let rows: Vec<(&str, String, bool)> = rows.collect();
    let list = candidates(rows.iter().map(|(i, n, v)| (*i, n.as_str(), *v)), taken);
    let icons: Vec<Option<gio::Icon>> = list
        .iter()
        .map(|c| {
            infos
                .iter()
                .zip(&ids)
                .find(|(_, id)| id.as_deref() == Some(&c.id))
        })
        .map(|found| found.and_then(|(info, _)| info.icon()))
        .collect();
    let dialog = adw::Dialog::builder()
        .title(TITLE.tr())
        .content_width(DIALOG_WIDTH)
        .content_height(DIALOG_HEIGHT)
        .build();
    let on_pick: Rc<dyn Fn(String, String)> = Rc::new(on_pick);
    let view = body(&dialog, list, &icons, follows, &on_pick);
    dialog.set_child(Some(&view.widget));
    dialog.present(Some(parent));
    let taken = taken.clone();
    glib::spawn_future_local(async move {
        let Some(id) = last.await else { return };
        let name = installed(&id).map(|i| i.display_name().to_string());
        if let Some(c) = last_used(&id, name.as_deref(), &taken) {
            let icon = installed(&id).and_then(|i| i.icon());
            view.show_last(&c, icon.as_ref());
        }
    });
}

type ShowLast = Box<dyn Fn(&Candidate, Option<&gio::Icon>)>;

/// The dialog's content, and what can be added to it later.
struct Body {
    widget: adw::ToolbarView,
    show_last: ShowLast,
}

impl Body {
    fn show_last(&self, c: &Candidate, icon: Option<&gio::Icon>) {
        (self.show_last)(c, icon);
    }
}

fn body(
    dialog: &adw::Dialog,
    list: Vec<Candidate>,
    icons: &[Option<gio::Icon>],
    follows: bool,
    on_pick: &Rc<dyn Fn(String, String)>,
) -> Body {
    let search = gtk::SearchEntry::builder()
        .placeholder_text(SEARCH_HINT.tr())
        .margin_top(MARGIN)
        .margin_start(MARGIN)
        .margin_end(MARGIN)
        .margin_bottom(MARGIN)
        .build();
    let rows = list_box();
    let empty = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let none = if list.is_empty() { NONE_LEFT } else { NO_MATCH };
    empty.append(&note(none));
    empty.set_margin_top(MARGIN);
    empty.set_margin_bottom(MARGIN);
    rows.set_placeholder(Some(&empty));
    for (c, icon) in list.iter().zip(icons) {
        rows.append(&row(c, icon.as_ref(), dialog, on_pick));
    }
    // The group of the application used last: hidden until the service has answered.
    let last: Rc<RefCell<Option<Candidate>>> = Rc::default();
    let group = gtk::Box::new(gtk::Orientation::Vertical, 6);
    group.set_visible(false);
    group.append(&heading());
    let last_rows = list_box();
    group.append(&last_rows);
    let (names, query, taken_last) = (list.clone(), search.clone(), last.clone());
    rows.set_filter_func(move |row| {
        let found = names.get(row.index() as usize);
        let same_as_last =
            |c: &Candidate| taken_last.borrow().as_ref().is_some_and(|l| l.id == c.id);
        found.is_some_and(|c| matches(&c.name, &query.text()) && !same_as_last(c))
    });
    let refresh = {
        let (rows, group, empty) = (rows.clone(), group.clone(), empty.clone());
        let (last, search, last_rows) = (last.clone(), search.clone(), last_rows.clone());
        Rc::new(move || {
            rows.invalidate_filter();
            let shown = last
                .borrow()
                .as_ref()
                .is_some_and(|c| matches(&c.name, &search.text()));
            group.set_visible(shown);
            // The placeholder says nothing is here: not while the last-used row is.
            empty.set_visible(!shown);
            last_rows.set_visible(shown);
        })
    };
    let again = refresh.clone();
    search.connect_search_changed(move |_| again());
    // Enter in the field takes the first one that is left: the last used, or the list's.
    let (first, group_rows) = (rows.clone(), last_rows.clone());
    search.connect_activate(move |_| {
        if group_rows.is_visible()
            && let Some(row) = group_rows.row_at_index(0)
        {
            row.activate();
            return;
        }
        let mut at = 0;
        while let Some(row) = first.row_at_index(at) {
            if row.is_child_visible() {
                row.activate();
                return;
            }
            at += 1;
        }
    });
    search.connect_stop_search({
        let dialog = dialog.clone();
        move |_| {
            dialog.close();
        }
    });
    let inner = gtk::Box::new(gtk::Orientation::Vertical, MARGIN);
    inner.append(&group);
    inner.append(&rows);
    let scroll = gtk::ScrolledWindow::builder()
        .child(&inner)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    let top = gtk::Box::new(gtk::Orientation::Vertical, 0);
    top.append(&search);
    top.append(&scroll);
    if follows {
        let hint = note(NOT_HERE);
        hint.add_css_class("caption");
        hint.set_margin_top(MARGIN);
        hint.set_margin_bottom(MARGIN);
        top.append(&hint);
    }
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&top));
    search.grab_focus();
    let (dialog, on_pick) = (dialog.clone(), on_pick.clone());
    let show_last = move |c: &Candidate, icon: Option<&gio::Icon>| {
        last_rows.remove_all();
        last_rows.append(&row(c, icon, &dialog, &on_pick));
        last.replace(Some(c.clone()));
        refresh();
    };
    Body {
        widget: view,
        show_last: Box::new(show_last),
    }
}

fn note(text: Text) -> gtk::Label {
    gtk::Label::builder()
        .label(text.tr())
        .css_classes(["dim-label"])
        .wrap(true)
        .justify(gtk::Justification::Center)
        .margin_start(MARGIN)
        .margin_end(MARGIN)
        .build()
}

fn list_box() -> gtk::ListBox {
    gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .margin_start(MARGIN)
        .margin_end(MARGIN)
        .valign(gtk::Align::Start)
        .build()
}

fn heading() -> gtk::Label {
    gtk::Label::builder()
        .label(LAST_USED.tr())
        .css_classes(["heading"])
        .halign(gtk::Align::Start)
        .margin_start(MARGIN)
        .margin_top(2)
        .build()
}

/// A row: icon and name (and the id when the name is not the only one); choosing it closes
/// the dialog.
fn row(
    c: &Candidate,
    icon: Option<&gio::Icon>,
    dialog: &adw::Dialog,
    on_pick: &Rc<dyn Fn(String, String)>,
) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(&c.name)
        .use_markup(false)
        .title_lines(1)
        .subtitle_lines(1)
        .activatable(true)
        .build();
    if let Some(detail) = &c.detail {
        row.set_subtitle(detail);
    }
    let image = match icon {
        Some(icon) => gtk::Image::builder().gicon(icon).build(),
        None => gtk::Image::builder().icon_name(GENERIC_ICON).build(),
    };
    image.set_pixel_size(ICON_SIZE);
    row.add_prefix(&image);
    let (dialog, on_pick, c) = (dialog.clone(), on_pick.clone(), c.clone());
    row.connect_activated(move |_| {
        dialog.close();
        on_pick(c.id.clone(), c.name.clone());
    });
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    fn taken(ids: &[&str]) -> BTreeMap<String, AppProfile> {
        ids.iter()
            .map(|id| ((*id).to_string(), AppProfile::default()))
            .collect()
    }

    #[test]
    fn only_shown_applications_without_a_profile_are_offered_by_name() {
        let installed = [
            ("org.gnome.Terminal.desktop", "Terminal", true),
            ("hidden.desktop", "Hidden helper", false),
            ("firefox.desktop", "firefox", true),
            ("org.gnome.Files.desktop", "Files", true),
            ("org.gnome.Files.desktop", "Files again", true),
        ];
        let list = candidates(installed, &taken(&["org.gnome.Terminal.desktop"]));
        let ids: Vec<_> = list.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["org.gnome.Files.desktop", "firefox.desktop"]);
        assert_eq!(list[0].name, "Files");
    }

    #[test]
    fn a_name_the_daemon_would_refuse_is_made_fit_and_an_id_that_cannot_fit_is_left_out() {
        let long = "n".repeat(300);
        let list = candidates(
            [
                ("a.desktop", "Tab\tbed\nname ", true),
                ("b.desktop", "   ", true),
                ("c.desktop", long.as_str(), true),
                (long.as_str(), "Long id", true),
                ("", "No id", true),
            ],
            &taken(&[]),
        );
        let by_id = |id: &str| list.iter().find(|c| c.id == id).map(|c| c.name.clone());
        assert_eq!(by_id("a.desktop").as_deref(), Some("Tab bed name"));
        assert_eq!(
            by_id("b.desktop").as_deref(),
            Some("b.desktop"),
            "blanks: the id"
        );
        assert_eq!(by_id("c.desktop").map(|n| n.chars().count()), Some(255));
        assert_eq!(
            list.len(),
            3,
            "the id that cannot fit and the empty one are out"
        );
    }

    #[test]
    fn markup_in_a_name_is_just_text() {
        let list = candidates(
            [("x.desktop", "<b>Bold</b> & <i>co</i>", true)],
            &taken(&[]),
        );
        assert_eq!(list[0].name, "<b>Bold</b> & <i>co</i>");
    }

    #[test]
    fn search_takes_every_word_in_any_order_ignoring_case() {
        assert!(matches("GNOME Terminal", "term"));
        assert!(matches("GNOME Terminal", "terminal gnome"));
        assert!(matches("GNOME Terminal", ""));
        assert!(matches("GNOME Terminal", "  "));
        assert!(!matches("GNOME Terminal", "files"));
        assert!(!matches("GNOME Terminal", "term x"));
    }

    #[test]
    fn a_program_that_runs_in_a_terminal_is_not_offered() {
        // The window in front is the terminal's, so such a profile could never be active.
        assert!(listable(true, false));
        assert!(!listable(true, true));
        assert!(!listable(false, false));
    }

    #[test]
    fn rows_with_the_same_name_show_their_ids_and_the_others_do_not() {
        let list = candidates(
            [
                ("org.gnome.Files.desktop", "Files", true),
                ("org.example.files.desktop", "files", true),
                ("firefox.desktop", "Firefox", true),
            ],
            &taken(&[]),
        );
        let detail = |id: &str| list.iter().find(|c| c.id == id).unwrap().detail.clone();
        assert_eq!(
            detail("org.gnome.Files.desktop").as_deref(),
            Some("org.gnome.Files.desktop")
        );
        assert_eq!(
            detail("org.example.files.desktop").as_deref(),
            Some("org.example.files.desktop")
        );
        assert_eq!(detail("firefox.desktop"), None);
    }

    #[test]
    fn the_last_used_application_is_named_by_the_installed_one_or_by_its_id() {
        let mine = |id: &str, installed: Option<&str>| last_used(id, installed, &taken(&[]));
        let c = mine("org.gnome.Terminal.desktop", Some("Terminal")).unwrap();
        assert_eq!(
            (c.id.as_str(), c.name.as_str()),
            ("org.gnome.Terminal.desktop", "Terminal")
        );
        // Not installed: the class after `wm-class:`, or the id.
        assert_eq!(mine("wm-class:My Tool", None).unwrap().name, "My Tool");
        assert_eq!(mine("gone.desktop", None).unwrap().name, "gone.desktop");
        // None, one that has a profile, one the daemon would refuse.
        assert_eq!(mine("", None), None);
        assert_eq!(
            last_used("a.desktop", Some("A"), &taken(&["a.desktop"])),
            None
        );
        assert_eq!(mine(&"x".repeat(300), None), None);
        assert_eq!(mine("wm-class:", None), None);
    }
}
