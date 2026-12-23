//! The action list (rows that apply at once) and the sub-pages its rows open.

use super::pending::{Due, due};
use super::{Control, Scope, body, chrome};
use crate::action_editor::entries::{
    Choice, Entry, Section, current_entry, entries, visible_sections,
};
use crate::action_editor::{Category, Changed, EditorCtx, PageEnv, Picker, build_page};
use crate::profile::SAME_AS_ALL;
use crate::summary::action_summary;
use adw::glib;
use adw::prelude::*;
use hidra_config::Action;
use hidra_config::lang::{Text, txt};
use std::cell::{Cell, OnceCell};
use std::rc::Rc;

const SEARCH_HINT: Text = txt("Search for an action");
const NO_MATCH: Text = txt("No results");
const SAVE: Text = txt("Save");

/// What a list of actions is for.
#[derive(Clone)]
pub struct Target {
    pub title: String,
    pub ctx: EditorCtx,
    /// The action that gets the check mark.
    pub current: Rc<dyn Fn() -> Action>,
    /// Called with the chosen action; it sends it, or stores it in a draft.
    pub apply: Rc<dyn Fn(Action)>,
    /// The page to return to once a row applied; `None` stays on the list.
    pub back_to: Option<adw::NavigationPage>,
    /// True when a sub-page must hand its value over once, when it is left or saved,
    /// instead of at every change (a sequence step).
    pub deferred: bool,
    /// The control, when an application's profile may give it back to the default profile's.
    pub inherit: Option<Control>,
}

/// The target of a control that is sent as it is chosen.
pub fn control_target(scope: &Scope, title: &str, ctx: EditorCtx, ctl: Control) -> Target {
    let (current, apply) = (scope.clone(), scope.clone());
    Target {
        title: title.into(),
        ctx,
        current: Rc::new(move || current.current(ctl)),
        apply: Rc::new(move |a| apply.commit(ctl, &a)),
        back_to: None,
        deferred: false,
        inherit: Some(ctl),
    }
}

/// "Same as all apps": for an application's control, the row that gives it what the default
/// profile has. `None` for the default profile, and where that binds nothing: the plain
/// `Default` row says the same then.
pub fn inherit_group(
    scope: &Scope,
    ctl: Control,
    back_to: Option<adw::NavigationPage>,
) -> Option<adw::PreferencesGroup> {
    let want = scope.inherited(ctl).filter(|a| *a != Action::Default)?;
    let row = adw::ActionRow::builder()
        .title(SAME_AS_ALL.tr())
        .subtitle(glib::markup_escape_text(&action_summary(&want)))
        .activatable(true)
        .build();
    let check = gtk::Image::builder()
        .icon_name("object-select-symbolic")
        .visible(false)
        .build();
    row.add_suffix(&check);
    let apply = scope.clone();
    row.connect_activated(move |_| {
        apply.commit_inherited(ctl);
        if let Some(back) = &back_to {
            apply.pop_to(back);
        }
    });
    let (shown, mark) = (scope.clone(), check.downgrade());
    let update = move || {
        mark.upgrade().is_some_and(|c| {
            c.set_visible(shown.current(ctl) == want);
            true
        })
    };
    update();
    scope.on_refresh(update);
    let group = adw::PreferencesGroup::new();
    group.add(&row);
    Some(group)
}

/// One entry's row and the check mark inside it.
struct EntryRow {
    row: adw::ActionRow,
    check: gtk::Image,
}

fn entry_row(e: &Entry) -> EntryRow {
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(&e.label))
        .activatable(true)
        .build();
    if !e.detail.is_empty() {
        row.add_suffix(
            &gtk::Label::builder()
                .label(&e.detail)
                .css_classes(["dim-label"])
                .build(),
        );
    }
    let check = gtk::Image::builder()
        .icon_name("object-select-symbolic")
        .visible(false)
        .build();
    row.add_suffix(&check);
    if matches!(e.choice, Choice::Open(_)) {
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    }
    EntryRow { row, check }
}

/// Check marks and subtitles from `current`: a checked row applied, a sub-page row shows
/// what its page set up.
fn mark_current(entries: &[Entry], rows: &[EntryRow], current: &Action) {
    let at = current_entry(entries, current);
    for (i, (e, r)) in entries.iter().zip(rows).enumerate() {
        let here = at == Some(i);
        match e.choice {
            Choice::Apply(_) => r.check.set_visible(here),
            Choice::Open(_) => {
                let text = if here {
                    action_summary(current)
                } else {
                    String::new()
                };
                r.row.set_subtitle(&glib::markup_escape_text(&text));
            }
        }
    }
}

/// The list: heading, search field and one group per section. `root` pages get the
/// close button.
pub fn list_page(scope: &Scope, t: &Target, root: bool) -> adw::NavigationPage {
    let entries = Rc::new(entries(&t.ctx));
    let search = gtk::SearchEntry::builder()
        .placeholder_text(SEARCH_HINT.tr())
        .build();
    let content = body();
    content.append(&search);
    let same = t
        .inherit
        .and_then(|ctl| inherit_group(scope, ctl, t.back_to.clone()));
    if let Some(group) = &same {
        content.append(group);
    }
    let rows: Rc<Vec<EntryRow>> = Rc::new(entries.iter().map(entry_row).collect());
    let mut groups = Vec::new();
    for section in Section::ALL {
        let group = adw::PreferencesGroup::builder()
            .title(section.title())
            .build();
        for (e, r) in entries
            .iter()
            .zip(rows.iter())
            .filter(|(e, _)| e.section == section)
        {
            group.add(&r.row);
            connect_row(scope, t, e, &r.row);
        }
        content.append(&group);
        groups.push((section, group));
    }
    let empty = gtk::Label::builder()
        .label(NO_MATCH.tr())
        .css_classes(["dim-label"])
        .visible(false)
        .build();
    content.append(&empty);
    let (e2, r2) = (entries.clone(), rows.clone());
    search.connect_search_changed(move |s| {
        let shown = visible_sections(&e2, &s.text());
        for (i, r) in r2.iter().enumerate() {
            r.row
                .set_visible(shown.iter().any(|(_, rows)| rows.contains(&i)));
        }
        for (section, group) in &groups {
            group.set_visible(shown.iter().any(|(s, _)| s == section));
        }
        empty.set_visible(shown.is_empty());
    });
    search.connect_stop_search({
        let scope = scope.clone();
        move |_| scope.escape()
    });
    let current = t.current.clone();
    let update =
        move |entries: &[Entry], rows: &[EntryRow]| mark_current(entries, rows, &current());
    update(&entries, &rows);
    // Weakly: the search field's closure owns them, so they go with the page.
    let (e, r) = (Rc::downgrade(&entries), Rc::downgrade(&rows));
    scope.on_refresh(move || match (e.upgrade(), r.upgrade()) {
        (Some(e), Some(r)) => {
            update(&e, &r);
            true
        }
        _ => false,
    });
    chrome(&t.title, &content, root.then_some(scope))
}

fn connect_row(scope: &Scope, t: &Target, e: &Entry, row: &adw::ActionRow) {
    let (scope, t, choice) = (scope.clone(), t.clone(), e.choice.clone());
    row.connect_activated(move |_| match &choice {
        Choice::Apply(a) => {
            (t.apply)(a.clone());
            if let Some(back) = &t.back_to {
                scope.pop_to(back);
            }
        }
        Choice::Open(cat) => open_sub(&scope, &t, *cat),
    });
}

/// The action list for a sequence step, pushed on top of the sequence page; choosing a
/// row stores the action in the step and goes back.
fn picker(scope: &Scope) -> Picker {
    let scope = scope.clone();
    Rc::new(move |title, current, ctx, on_choose| {
        let current = current.clone();
        let target = Target {
            title: title.into(),
            ctx,
            current: Rc::new(move || current.clone()),
            apply: on_choose,
            back_to: scope.visible(),
            deferred: true,
            inherit: None,
        };
        scope.push(&list_page(&scope, &target, false));
    })
}

/// What a sub-page has: its value, and the "Save" state.
struct Sub {
    target: Target,
    scope: Scope,
    cat: Category,
    value: OnceCell<Box<dyn Fn() -> Option<Action>>>,
    /// Puts the page's widgets back to an action, e.g. what the daemon has.
    sync: OnceCell<crate::action_editor::SyncFn>,
    /// Off while the page is built or set back: its widgets report values then.
    armed: Cell<bool>,
    debounce: Rc<crate::debounce::Debounce>,
    save: gtk::Button,
}

impl Sub {
    fn value(&self) -> Option<Action> {
        self.value.get().and_then(|f| f())
    }

    /// What the page owes the daemon now; what is current is asked of the daemon each time.
    /// While edits are on their way the view may be out of date: then nothing is compared
    /// (a step's list is not the daemon's, it always is).
    fn due(&self, debounced: bool) -> Due {
        let stale = self.scope.busy() && !self.target.deferred;
        let current = (!stale).then(|| (self.target.current)());
        due(self.value(), current.as_ref(), debounced)
    }

    /// A widget of the page changed.
    fn changed(self: &Rc<Self>) {
        if !self.armed.get() {
            return;
        }
        self.save.set_sensitive(self.due(false) != Due::Nothing);
        if self.cat.saves() || self.target.deferred {
            return;
        }
        match self.due(self.cat.debounced()) {
            // Back at the current value, or no longer complete: what waits is stale.
            Due::Nothing => self.debounce.cancel(),
            Due::Now(v) => (self.target.apply)(v),
            Due::Later(v) => {
                let apply = self.target.apply.clone();
                self.debounce.run(move || apply(v));
            }
        }
    }

    /// "Save", or Enter in the command field.
    fn save(&self) {
        let Due::Now(v) = self.due(false) else { return };
        self.save.set_sensitive(false);
        (self.target.apply)(v);
        if let Some(back) = &self.target.back_to {
            self.scope.pop_to(back);
        }
    }

    /// The page is left. A step's sub-page hands its value over now, once, and the panel goes
    /// back to the page it was for (after the pop that is going on: a page cannot be popped
    /// from its own `hidden` signal).
    fn left(&self) {
        if !self.target.deferred || self.cat.saves() {
            return;
        }
        if let Due::Now(v) = self.due(false) {
            (self.target.apply)(v);
            if let Some(back) = self.target.back_to.clone() {
                let scope = self.scope.clone();
                glib::idle_add_local_once(move || scope.pop_to(&back));
            }
        }
    }

    /// The daemon's view changed: "Save" follows it, and a page whose value the daemon
    /// does not have (rejected, undone, changed elsewhere) goes back to what it has. A page
    /// being filled in is left alone.
    fn refreshed(&self) {
        if self.cat.saves() {
            return self.save.set_sensitive(self.due(false) != Due::Nothing);
        }
        let waiting = self.debounce.pending() || self.scope.busy();
        if self.target.deferred || waiting || !self.armed.get() {
            return;
        }
        let current = (self.target.current)();
        if self.value().is_some_and(|v| v != current)
            && let Some(sync) = self.sync.get()
        {
            self.armed.set(false);
            sync(&current);
            self.armed.set(true);
        }
    }
}

/// Pushes the sub-page of `cat`, filled from the current action.
fn open_sub(scope: &Scope, t: &Target, cat: Category) {
    let save = gtk::Button::builder()
        .label(SAVE.tr())
        .css_classes(["suggested-action", "pill"])
        .halign(gtk::Align::Center)
        .sensitive(false)
        .visible(cat.saves())
        .build();
    let sub = Rc::new(Sub {
        target: t.clone(),
        scope: scope.clone(),
        cat,
        value: OnceCell::new(),
        sync: OnceCell::new(),
        armed: Cell::new(false),
        debounce: scope.debounce(),
        save,
    });
    let weak = Rc::downgrade(&sub);
    let changed: Changed = {
        let weak = weak.clone();
        Rc::new(move || {
            if let Some(s) = weak.upgrade() {
                s.changed();
            }
        })
    };
    let submit: Rc<dyn Fn()> = {
        let weak = weak.clone();
        Rc::new(move || {
            if let Some(s) = weak.upgrade() {
                s.save();
            }
        })
    };
    let mut ctx = t.ctx.clone();
    ctx.dpi_now = scope.view().and_then(|v| v.settings.dpi);
    let env = PageEnv {
        ctx: Rc::new(ctx),
        changed,
        submit: submit.clone(),
        pick: picker(scope),
    };
    let built = build_page(cat, &(t.current)(), &env);
    let _ = sub.value.set(built.value);
    let _ = sub.sync.set(built.sync);
    sub.armed.set(true);
    sub.save.set_sensitive(sub.due(false) != Due::Nothing);
    sub.save.connect_clicked(move |_| submit());
    scope.on_refresh(move || {
        weak.upgrade().is_some_and(|s| {
            s.refreshed();
            true
        })
    });
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&built.widget);
    content.append(&sub.save);
    // The page's widgets hold `changed` weakly: the page owns the state.
    let nav_page = chrome(cat.label(), &content, None);
    nav_page.connect_hidden(move |_| sub.left());
    scope.push(&nav_page);
}
