//! The gesture page: how the gesture button acts when held and moved. A mode applies as
//! soon as it is chosen; a custom set with no direction yet is only shown, never sent.

use super::actions::{Target, inherit_group, list_page};
use super::{Control, Scope, body, chrome};
use crate::action_editor::EditorCtx;
use crate::debounce::Debounce;
use crate::gestures::{
    MODE_ROWS, Mode, NO_ACTION, THRESHOLD_MAX, THRESHOLD_MIN, TILES, checked_row, complete,
    edit_direction, mode_action, mode_note, mode_of, queued, resolved,
};
use crate::slider::leave_scroll_to_page;
use crate::summary::action_summary;
use adw::glib;
use adw::prelude::*;
use hidra_config::lang::{Text, tr, trf, txt};
use hidra_config::{Action, DeviceView, Direction, Preset};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

const HELP: Text = txt(
    "Hold the button under your thumb and move the mouse. Without movement it is just a click.",
);
const SAME_DISTANCE: Text = txt("The movement threshold is the same for all apps.");
const CLEAR_TIP: Text = txt("Remove action");
const OTHER_TITLE: Text = txt("Other action");
/// Presets are the first rows of `MODE_ROWS`.
const PRESET_ROWS: usize = 4;

struct Gestures {
    scope: Scope,
    cid: u16,
    ctx: EditorCtx,
    /// A custom set that is not complete: the daemon's action it was made from, and the set.
    /// Shown until the daemon's action changes.
    draft: RefCell<Option<(Action, Action)>>,
    checks: Vec<gtk::Image>,
    dirs: Vec<(Direction, adw::ActionRow, gtk::Button)>,
    dirs_group: adw::PreferencesGroup,
    note: gtk::Label,
    scale: gtk::Scale,
    updating: Cell<bool>,
    threshold: Rc<Debounce>,
}

pub fn page(scope: &Scope, view: &DeviceView, cid: u16) -> adw::NavigationPage {
    let g = Rc::new(Gestures::new(scope, view, cid));
    let content = body();
    content.append(
        &gtk::Label::builder()
            .label(HELP.tr())
            .css_classes(["dim-label"])
            .xalign(0.0)
            .wrap(true)
            .build(),
    );
    if let Some(same) = inherit_group(scope, Control::Button(cid), None) {
        content.append(&same);
    }
    g.add_modes(&content);
    content.append(&g.note);
    content.append(&g.dirs_group);
    // One per device, not per application: not offered in an application's profile.
    if scope.is_app() {
        content.append(&same_distance());
    } else {
        content.append(&g.threshold_card());
    }
    g.render();
    let weak = Rc::downgrade(&g);
    scope.on_refresh(move || {
        weak.upgrade().is_some_and(|g| {
            g.render();
            true
        })
    });
    let nav_page = chrome(&scope.label, &content, Some(scope));
    nav_page.connect_hidden(move |_| {
        let _ = &g;
    });
    nav_page
}

impl Gestures {
    fn new(scope: &Scope, view: &DeviceView, cid: u16) -> Gestures {
        let scale = gtk::Scale::with_range(
            gtk::Orientation::Horizontal,
            THRESHOLD_MIN,
            THRESHOLD_MAX,
            1.0,
        );
        scale.set_digits(0);
        scale.set_draw_value(true);
        scale.set_value_pos(gtk::PositionType::Right);
        leave_scroll_to_page(&scale);
        let dirs_group = adw::PreferencesGroup::builder()
            .title(tr("Directions"))
            .build();
        Gestures {
            scope: scope.clone(),
            cid,
            ctx: EditorCtx::of(view),
            draft: RefCell::new(None),
            checks: MODE_ROWS
                .iter()
                .map(|_| {
                    gtk::Image::builder()
                        .icon_name("object-select-symbolic")
                        .visible(false)
                        .build()
                })
                .collect(),
            dirs: TILES
                .iter()
                .map(|(d, arrow, name)| direction_row(*d, arrow, name.tr()))
                .collect(),
            dirs_group,
            note: gtk::Label::builder()
                .css_classes(["dim-label"])
                .xalign(0.0)
                .wrap(true)
                .build(),
            scale,
            updating: Cell::new(false),
            threshold: scope.debounce(),
        }
    }

    /// What the daemon says the button does.
    fn daemon(&self) -> Action {
        self.scope.current(Control::Button(self.cid))
    }

    /// What the page shows: the unfinished custom set while the daemon's action is still the
    /// one it was made from, else the daemon's.
    fn shown(&self) -> Action {
        let daemon = self.daemon();
        match &*self.draft.borrow() {
            Some((base, draft)) if *base == daemon => draft.clone(),
            _ => daemon,
        }
    }

    /// Applies `change`: sent if it gives a whole action, else kept as the draft. What goes
    /// out is `change` applied to the daemon's action when its turn comes, so two quick
    /// changes both count; only an unfinished set the user was building is fixed now.
    fn set(&self, change: impl Fn(&Action) -> Action + 'static) {
        let next = change(&self.shown());
        if complete(&next) {
            let building = self.building();
            self.draft.take();
            self.scope
                .commit_with(Control::Button(self.cid), move |daemon| {
                    queued(building.as_ref(), daemon, &change)
                });
        } else {
            *self.draft.borrow_mut() = Some((self.daemon(), next));
        }
        self.render();
    }

    /// The unfinished custom set, while the daemon's action is still the one it was made from.
    fn building(&self) -> Option<Action> {
        let daemon = self.daemon();
        let draft = self.draft.borrow();
        draft
            .as_ref()
            .filter(|(base, _)| *base == daemon)
            .map(|(_, d)| d.clone())
    }

    fn add_modes(self: &Rc<Self>, content: &gtk::Box) {
        for (title, range) in [
            (tr("Preset"), 0..PRESET_ROWS),
            (tr("Mode"), PRESET_ROWS..MODE_ROWS.len()),
        ] {
            let group = adw::PreferencesGroup::builder().title(title).build();
            for i in range {
                let row = adw::ActionRow::builder()
                    .title(MODE_ROWS[i].2.tr())
                    .activatable(true)
                    .build();
                row.add_suffix(&self.checks[i]);
                if MODE_ROWS[i].0 == Mode::Other {
                    row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
                }
                let weak = Rc::downgrade(self);
                row.connect_activated(move |_| {
                    if let Some(g) = weak.upgrade() {
                        g.choose(i);
                    }
                });
                group.add(&row);
            }
            content.append(&group);
        }
        self.wire_directions();
    }

    fn choose(self: &Rc<Self>, row: usize) {
        let (mode, preset, _) = MODE_ROWS[row];
        if mode == Mode::Other {
            return self.pick_other();
        }
        let preset = preset.unwrap_or(Preset::Media);
        self.set(move |prev| mode_action(mode, preset, prev));
    }

    /// "Other action": one plain action for the whole button.
    fn pick_other(self: &Rc<Self>) {
        let ctx = EditorCtx {
            allow_sequence: true,
            allow_default: false,
            ..self.ctx.clone()
        };
        let (shown, apply) = (Rc::downgrade(self), Rc::downgrade(self));
        let current: Rc<dyn Fn() -> Action> = Rc::new(move || {
            let now = shown.upgrade().map_or(Action::Default, |g| g.shown());
            if mode_of(&now) == Mode::Other {
                now
            } else {
                Action::Default
            }
        });
        let target = Target {
            title: OTHER_TITLE.tr().into(),
            ctx,
            current,
            apply: Rc::new(move |a| {
                if let Some(g) = apply.upgrade() {
                    g.set(move |_| a.clone());
                }
            }),
            back_to: self.scope.visible(),
            deferred: false,
            inherit: None,
        };
        self.scope.push(&list_page(&self.scope, &target, false));
    }

    fn edit_direction(self: &Rc<Self>, d: Direction) {
        let name = TILES
            .iter()
            .find(|(t, ..)| *t == d)
            .map_or(tr("Gesture"), |t| t.2.tr());
        // No sequence and no "Default" here: the daemon rejects both inside a gesture.
        let ctx = EditorCtx {
            allow_sequence: false,
            allow_default: false,
            ..self.ctx.clone()
        };
        let (cur, apply): (Weak<Self>, Weak<Self>) = (Rc::downgrade(self), Rc::downgrade(self));
        let target = Target {
            title: trf("Gesture: {direction}", &[("direction", &name)]),
            ctx,
            current: Rc::new(move || {
                cur.upgrade()
                    .and_then(|g| resolved(&g.shown(), d))
                    .unwrap_or(Action::Default)
            }),
            apply: Rc::new(move |a| {
                if let Some(g) = apply.upgrade() {
                    g.set(move |cur| edit_direction(cur, d, Some(a.clone())));
                }
            }),
            back_to: self.scope.visible(),
            deferred: false,
            inherit: None,
        };
        self.scope.push(&list_page(&self.scope, &target, false));
    }

    fn wire_directions(self: &Rc<Self>) {
        for (d, row, clear) in &self.dirs {
            self.dirs_group.add(row);
            let (weak, d) = (Rc::downgrade(self), *d);
            row.connect_activated(move |_| {
                if let Some(g) = weak.upgrade() {
                    g.edit_direction(d);
                }
            });
            let weak = Rc::downgrade(self);
            clear.connect_clicked(move |_| {
                if let Some(g) = weak.upgrade() {
                    g.set(move |cur| edit_direction(cur, d, None));
                }
            });
        }
    }

    /// Every widget is set from what the page shows, inside the guard flag.
    fn render(&self) {
        let shown = self.shown();
        let at = checked_row(&shown);
        for (i, check) in self.checks.iter().enumerate() {
            check.set_visible(at == Some(i));
        }
        let mode = mode_of(&shown);
        let tiles = matches!(mode, Mode::Preset | Mode::Custom);
        self.dirs_group.set_visible(tiles);
        self.note.set_visible(!tiles);
        self.note.set_label(&mode_note(mode, &shown));
        for (d, row, clear) in &self.dirs {
            let now = resolved(&shown, *d);
            clear.set_visible(now.is_some());
            let text = now
                .as_ref()
                .map_or_else(|| NO_ACTION.tr().into(), action_summary);
            row.set_subtitle(&glib::markup_escape_text(&text));
        }
        if let (false, Some(view)) = (self.threshold.pending(), self.scope.view()) {
            self.updating.set(true);
            let v = f64::from(view.gesture_threshold).clamp(THRESHOLD_MIN, THRESHOLD_MAX);
            self.scale.set_value(v);
            self.updating.set(false);
        }
    }

    fn threshold_card(self: &Rc<Self>) -> gtk::Box {
        let card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .css_classes(["card", "threshold"])
            .build();
        card.append(
            &gtk::Label::builder()
                .label(tr("Movement threshold"))
                .xalign(0.0)
                .css_classes(["heading"])
                .build(),
        );
        card.append(
            &gtk::Label::builder()
                .label(tr(
                    "How far to move the mouse before it counts as a gesture",
                ))
                .css_classes(["dim-label", "caption"])
                .xalign(0.0)
                .wrap(true)
                .build(),
        );
        card.append(&self.scale);
        let weak = Rc::downgrade(self);
        self.scale.connect_value_changed(move |s| {
            let Some(g) = weak.upgrade().filter(|g| !g.updating.get()) else {
                return;
            };
            let (scope, v) = (g.scope.clone(), s.value().round() as u16);
            g.threshold.run(move || scope.send_threshold(v));
        });
        card
    }
}

fn same_distance() -> gtk::Label {
    gtk::Label::builder()
        .label(SAME_DISTANCE.tr())
        .css_classes(["dim-label", "caption"])
        .xalign(0.0)
        .wrap(true)
        .build()
}

/// A row for one direction with its summary as subtitle and the button that clears it.
fn direction_row(
    d: Direction,
    arrow: &str,
    name: &str,
) -> (Direction, adw::ActionRow, gtk::Button) {
    let row = adw::ActionRow::builder()
        .title(format!("{arrow}  {name}"))
        .activatable(true)
        .build();
    let clear = gtk::Button::builder()
        .icon_name("edit-clear-symbolic")
        .css_classes(["flat", "circular"])
        .valign(gtk::Align::Center)
        .tooltip_text(CLEAR_TIP.tr())
        .build();
    clear.update_property(&[gtk::accessible::Property::Label(CLEAR_TIP.tr())]);
    row.add_suffix(&clear);
    row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    (d, row, clear)
}
