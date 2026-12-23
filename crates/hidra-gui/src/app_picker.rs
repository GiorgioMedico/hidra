//! The dialog that adds an application: the installed ones, with icon and name and a search
//! field, those that already have a profile left out. Names come from desktop files, so they
//! are shown as plain text.

use adw::prelude::*;
use gtk::gio;
use hidra_config::lang::{Text, txt};
use hidra_config::{APP_TEXT_MAX, AppProfile, check_app};
use std::collections::BTreeMap;
use std::rc::Rc;

const TITLE: Text = txt("Add an application");
const SEARCH_HINT: Text = txt("Search for an application");
const NO_MATCH: Text = txt("No results");
const NONE_LEFT: Text = txt("Every installed application is already here.");
const DIALOG_WIDTH: i32 = 420;
const DIALOG_HEIGHT: i32 = 560;
const ICON_SIZE: i32 = 32;
const MARGIN: i32 = 12;
const GENERIC_ICON: &str = "application-x-executable-symbolic";

/// An installed application as the picker lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub id: String,
    pub name: String,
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

/// The applications to offer from `(id, name, should_show)`: shown ones only, each id once,
/// those in `taken` and those the daemon would refuse left out, by name.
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
            });
        }
    }
    list.sort_by_cached_key(|c| (c.name.to_lowercase(), c.id.clone()));
    list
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

/// Opens the dialog over `parent`. `on_pick` gets the id and the name of the one chosen.
pub fn choose(
    parent: &impl IsA<gtk::Widget>,
    taken: &BTreeMap<String, AppProfile>,
    on_pick: impl Fn(String, String) + 'static,
) {
    let infos = gio::AppInfo::all();
    let ids: Vec<Option<String>> = infos
        .iter()
        .map(|i| i.id().map(|s| s.to_string()))
        .collect();
    let installed = infos.iter().zip(&ids).filter_map(|(info, id)| {
        let name = info.display_name();
        Some((id.as_deref()?, name.to_string(), info.should_show()))
    });
    let installed: Vec<(&str, String, bool)> = installed.collect();
    let list = candidates(
        installed.iter().map(|(i, n, v)| (*i, n.as_str(), *v)),
        taken,
    );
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
    dialog.set_child(Some(&body(&dialog, list, &icons, Rc::new(on_pick))));
    dialog.present(Some(parent));
}

fn body(
    dialog: &adw::Dialog,
    list: Vec<Candidate>,
    icons: &[Option<gio::Icon>],
    on_pick: Rc<dyn Fn(String, String)>,
) -> adw::ToolbarView {
    let search = gtk::SearchEntry::builder()
        .placeholder_text(SEARCH_HINT.tr())
        .margin_top(MARGIN)
        .margin_start(MARGIN)
        .margin_end(MARGIN)
        .margin_bottom(MARGIN)
        .build();
    let rows = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .margin_start(MARGIN)
        .margin_end(MARGIN)
        .margin_bottom(MARGIN)
        .valign(gtk::Align::Start)
        .build();
    let empty_text = if list.is_empty() { NONE_LEFT } else { NO_MATCH };
    let empty = gtk::Label::builder()
        .label(empty_text.tr())
        .css_classes(["dim-label"])
        .margin_top(MARGIN)
        .margin_bottom(MARGIN)
        .build();
    rows.set_placeholder(Some(&empty));
    for (c, icon) in list.iter().zip(icons) {
        rows.append(&row(c, icon.as_ref(), dialog, &on_pick));
    }
    let (names, query) = (list.clone(), search.clone());
    rows.set_filter_func(move |row| {
        let name = names.get(row.index() as usize).map(|c| c.name.as_str());
        name.is_some_and(|n| matches(n, &query.text()))
    });
    let filtered = rows.clone();
    search.connect_search_changed(move |_| filtered.invalidate_filter());
    // Enter in the field takes the first one that is left.
    let first = rows.clone();
    search.connect_activate(move |_| {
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
    let scroll = gtk::ScrolledWindow::builder()
        .child(&rows)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    let top = gtk::Box::new(gtk::Orientation::Vertical, 0);
    top.append(&search);
    top.append(&scroll);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&top));
    search.grab_focus();
    view
}

/// A row: icon and name; choosing it closes the dialog.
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
        .activatable(true)
        .build();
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
}
