//! "Sequence": ordered steps, each picked in the action list (without sequences).

use super::{Changed, EditorCtx, Page, page_box};
use crate::summary::action_summary;
use adw::prelude::*;
use hidra_config::lang::{Text, tr, trf, txt};
use hidra_config::{Action, Step};
use std::cell::RefCell;
use std::rc::Rc;

const STEP_DELAY_MAX_MS: f64 = 5000.0;
const STEP_DELAY_INCREMENT_MS: f64 = 50.0;
/// The daemon's limit (`validate.rs`).
const SEQUENCE_MAX_STEPS: usize = 32;

const STEP_PADDING: i32 = 8;
const STEP_LINE_SPACING: i32 = 4;
const DELAY_TIP: Text = txt("Wait before the step, in milliseconds");

fn line() -> gtk::Box {
    gtk::Box::builder().spacing(6).build()
}

#[derive(Clone, Copy)]
enum Op {
    Up,
    Down,
    Edit,
    Remove,
}

/// Opens the action list for a step: title, the step's action, what the list may offer,
/// and what to do with the chosen action. Provided by the panel.
pub type Picker = Rc<dyn Fn(&str, &Action, EditorCtx, Rc<dyn Fn(Action)>)>;

/// The ordered steps; each is picked from an action list with `allow_sequence = false`.
struct Steps {
    list: gtk::ListBox,
    add: gtk::Button,
    state: RefCell<Vec<Step>>,
    ctx: Rc<EditorCtx>,
    changed: Changed,
    pick: Picker,
}

impl Steps {
    fn render(self: &Rc<Self>) {
        while let Some(row) = self.list.row_at_index(0) {
            self.list.remove(&row);
        }
        let n = self.state.borrow().len();
        for i in 0..n {
            self.list.append(&self.row(i, n));
        }
        self.add.set_sensitive(n < SEQUENCE_MAX_STEPS);
        (self.changed)();
    }

    /// A step in two lines, so it reads in the narrow panel: its name and the delete button,
    /// then the wait with its unit and the buttons that move and edit it.
    fn row(self: &Rc<Self>, i: usize, n: usize) -> gtk::Box {
        let step = self.state.borrow()[i].clone();
        let name = action_summary(&step.action);
        let title = gtk::Label::builder()
            .label(&name)
            .tooltip_text(&name)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let first = line();
        first.append(&title);
        first.append(&self.button("user-trash-symbolic", tr("Delete"), true, i, Op::Remove));
        let second = line();
        second.append(&self.delay_spin(i, step.delay_ms));
        second.append(
            &gtk::Label::builder()
                .label("ms")
                .css_classes(["dim-label"])
                .build(),
        );
        second.append(&gtk::Box::builder().hexpand(true).build());
        second.append(&self.button("go-up-symbolic", tr("Move up"), i > 0, i, Op::Up));
        second.append(&self.button("go-down-symbolic", tr("Move down"), i + 1 < n, i, Op::Down));
        second.append(&self.button("document-edit-symbolic", tr("Edit"), true, i, Op::Edit));
        let row = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(STEP_LINE_SPACING)
            .margin_top(STEP_PADDING)
            .margin_bottom(STEP_PADDING)
            .margin_start(STEP_PADDING)
            .margin_end(STEP_PADDING)
            .build();
        row.append(&first);
        row.append(&second);
        row
    }

    fn delay_spin(self: &Rc<Self>, i: usize, delay_ms: u32) -> gtk::SpinButton {
        let delay = gtk::SpinButton::with_range(0.0, STEP_DELAY_MAX_MS, STEP_DELAY_INCREMENT_MS);
        delay.set_value(f64::from(delay_ms));
        delay.set_valign(gtk::Align::Center);
        delay.set_tooltip_text(Some(DELAY_TIP.tr()));
        delay.update_property(&[gtk::accessible::Property::Label(DELAY_TIP.tr())]);
        let me = Rc::downgrade(self);
        delay.connect_value_changed(move |s| {
            if let Some(me) = me.upgrade() {
                if let Some(step) = me.state.borrow_mut().get_mut(i) {
                    step.delay_ms = s.value() as u32;
                }
                (me.changed)();
            }
        });
        delay
    }

    fn button(
        self: &Rc<Self>,
        icon: &str,
        tip: &str,
        enabled: bool,
        i: usize,
        op: Op,
    ) -> gtk::Button {
        let b = gtk::Button::builder()
            .icon_name(icon)
            .tooltip_text(tip)
            .css_classes(["flat"])
            .valign(gtk::Align::Center)
            .sensitive(enabled)
            .build();
        b.update_property(&[gtk::accessible::Property::Label(tip)]);
        let me = Rc::downgrade(self);
        b.connect_clicked(move |_| {
            if let Some(me) = me.upgrade() {
                match op {
                    Op::Up => me.swap(i, i - 1),
                    Op::Down => me.swap(i, i + 1),
                    Op::Edit => me.edit(i),
                    Op::Remove => me.remove(i),
                }
            }
        });
        b
    }

    fn swap(self: &Rc<Self>, a: usize, b: usize) {
        self.state.borrow_mut().swap(a, b);
        self.render();
    }

    fn remove(self: &Rc<Self>, i: usize) {
        self.state.borrow_mut().remove(i);
        self.render();
    }

    fn edit(self: &Rc<Self>, i: usize) {
        let Some(action) = self.state.borrow().get(i).map(|s| s.action.clone()) else {
            return;
        };
        let me = Rc::downgrade(self);
        self.open_editor(&trf("Step {n}", &[("n", &(i + 1))]), &action, move |new| {
            if let Some(me) = me.upgrade() {
                if let Some(step) = me.state.borrow_mut().get_mut(i) {
                    step.action = new;
                }
                me.render();
            }
        });
    }

    fn append(self: &Rc<Self>) {
        let me = Rc::downgrade(self);
        let blank = Action::Keys { keys: Vec::new() };
        self.open_editor(tr("New step"), &blank, move |action| {
            if let Some(me) = me.upgrade() {
                me.state.borrow_mut().push(Step {
                    delay_ms: 0,
                    action,
                });
                me.render();
            }
        });
    }

    fn open_editor(&self, title: &str, current: &Action, on_apply: impl Fn(Action) + 'static) {
        let ctx = EditorCtx {
            allow_sequence: false,
            allow_default: false,
            ..(*self.ctx).clone()
        };
        (self.pick)(title, current, ctx, Rc::new(on_apply));
    }
}

pub(super) fn page(init: &Action, ctx: &Rc<EditorCtx>, changed: &Changed, pick: &Picker) -> Page {
    let steps = match init {
        Action::Sequence { steps } => steps.clone(),
        _ => Vec::new(),
    };
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    list.set_placeholder(Some(
        &gtk::Label::builder()
            .label(tr("No steps"))
            .css_classes(["dim-label"])
            .margin_top(12)
            .margin_bottom(12)
            .build(),
    ));
    let add = gtk::Button::builder()
        .label(tr("Add step"))
        .halign(gtk::Align::Start)
        .build();
    let me = Rc::new(Steps {
        list,
        add,
        state: RefCell::new(steps),
        ctx: ctx.clone(),
        changed: changed.clone(),
        pick: pick.clone(),
    });
    let weak = Rc::downgrade(&me);
    me.add.connect_clicked(move |_| {
        if let Some(me) = weak.upgrade() {
            me.append();
        }
    });
    me.render();
    let page = page_box(tr(
        "Runs the actions one after the other, each after its wait.",
    ));
    page.append(&me.list);
    page.append(&me.add);
    Page {
        widget: page.upcast(),
        value: Box::new(move || {
            let steps = me.state.borrow().clone();
            (!steps.is_empty()).then_some(Action::Sequence { steps })
        }),
        sync: Box::new(|_| {}),
    }
}
