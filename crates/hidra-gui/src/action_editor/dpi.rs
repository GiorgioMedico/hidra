//! "DPI": a fixed value or an editable cycle, both checked against the device's range.

use super::{Changed, EditorCtx, Page, page_box};
use crate::keys::{dpi_range_usable, dpi_valid, validate_cycle};
use adw::prelude::*;
use hidra_config::lang::{Text, tr, txt};
use hidra_config::{Action, DpiView};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

const NO_DPI_NOTE: Text = txt("Connect the device to choose the DPI");

/// A value picker for the range: a spin for min/max/step, a drop-down for a list.
fn dpi_input(
    range: &DpiView,
    init: u16,
    changed: &Changed,
) -> (gtk::Widget, Box<dyn Fn() -> Option<u16>>) {
    match range {
        DpiView::Steps { min, max, step } => {
            let row = adw::SpinRow::with_range(f64::from(*min), f64::from(*max), f64::from(*step));
            row.set_snap_to_ticks(true);
            row.set_title(tr("DPI"));
            row.set_value(f64::from(if dpi_valid(init, range) { init } else { *min }));
            let changed = changed.clone();
            row.connect_value_notify(move |_| changed());
            (
                row.clone().upcast(),
                Box::new(move || Some(row.value() as u16)),
            )
        }
        DpiView::List { list } => {
            let names: Vec<String> = list.iter().map(u16::to_string).collect();
            let model = gtk::StringList::new(&names.iter().map(String::as_str).collect::<Vec<_>>());
            let row = adw::ComboRow::builder()
                .title(tr("DPI"))
                .model(&model)
                .build();
            row.set_selected(list.iter().position(|d| *d == init).unwrap_or(0) as u32);
            let changed = changed.clone();
            row.connect_selected_notify(move |_| changed());
            let list = list.clone();
            (
                row.clone().upcast(),
                Box::new(move || list.get(row.selected() as usize).copied()),
            )
        }
    }
}

/// The editable chip list of a DPI cycle.
struct Cycle {
    range: DpiView,
    values: RefCell<Vec<u16>>,
    flow: gtk::FlowBox,
    error: gtk::Label,
    changed: Changed,
}

impl Cycle {
    fn render(self: &Rc<Self>) {
        while let Some(child) = self.flow.first_child() {
            self.flow.remove(&child);
        }
        for v in self.values.borrow().iter().copied() {
            self.flow.append(&self.chip(v));
        }
        let problem = validate_cycle(&self.values.borrow(), &self.range).err();
        self.error.set_label(problem.as_deref().unwrap_or(""));
        self.error.set_visible(problem.is_some());
        (self.changed)();
    }

    fn chip(self: &Rc<Self>, value: u16) -> gtk::Box {
        let chip = gtk::Box::builder().spacing(4).css_classes(["chip"]).build();
        chip.append(&gtk::Label::new(Some(&value.to_string())));
        let remove = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .css_classes(["flat", "circular"])
            .tooltip_text(tr("Remove"))
            .build();
        let me: Weak<Cycle> = Rc::downgrade(self);
        remove.connect_clicked(move |_| {
            if let Some(me) = me.upgrade() {
                me.values.borrow_mut().retain(|v| *v != value);
                me.render();
            }
        });
        chip.append(&remove);
        chip
    }

    fn add(self: &Rc<Self>, value: u16) {
        let mut v = self.values.borrow_mut();
        v.push(value);
        v.sort_unstable();
        v.dedup();
        drop(v);
        self.render();
    }
}

/// A new cycle starts from the DPI the device has now (if the range allows it), not from
/// the lowest value.
fn cycle_seed(now: u16, range: &DpiView) -> Vec<u16> {
    if dpi_valid(now, range) {
        vec![now]
    } else {
        Vec::new()
    }
}

fn cycle_section(
    range: &DpiView,
    init: Vec<u16>,
    now: u16,
    changed: &Changed,
) -> (gtk::Box, Rc<Cycle>) {
    let mut values = init;
    values.sort_unstable();
    values.dedup();
    let cycle = Rc::new(Cycle {
        range: range.clone(),
        values: RefCell::new(values),
        flow: gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(8)
            .build(),
        error: gtk::Label::builder()
            .css_classes(["error"])
            .xalign(0.0)
            .build(),
        changed: changed.clone(),
    });
    let group = adw::PreferencesGroup::new();
    let ignore: Changed = Rc::new(|| {});
    let (input, get) = dpi_input(range, now, &ignore);
    group.add(&input);
    let add = gtk::Button::builder()
        .label(tr("Add value"))
        .halign(gtk::Align::Start)
        .build();
    let me = Rc::downgrade(&cycle);
    add.connect_clicked(move |_| {
        if let (Some(me), Some(v)) = (me.upgrade(), get()) {
            me.add(v);
        }
    });
    let section = gtk::Box::new(gtk::Orientation::Vertical, 12);
    section.append(&cycle.flow);
    section.append(&cycle.error);
    section.append(&group);
    section.append(&add);
    cycle.render();
    (section, cycle)
}

/// "Fixed value" / "Cycle" toggles over a stack of the two sections; returns the
/// whole widget and the "Cycle" toggle (active = cycle mode).
fn mode_switch(
    cycle_first: bool,
    fixed: &impl IsA<gtk::Widget>,
    cycle: &impl IsA<gtk::Widget>,
    changed: &Changed,
) -> (gtk::Box, gtk::ToggleButton) {
    let fixed_btn = gtk::ToggleButton::with_label(tr("Fixed value"));
    let cycle_btn = gtk::ToggleButton::with_label(tr("Cycle"));
    cycle_btn.set_group(Some(&fixed_btn));
    cycle_btn.set_active(cycle_first);
    fixed_btn.set_active(!cycle_first);
    let modes = gtk::Box::builder()
        .css_classes(["linked"])
        .halign(gtk::Align::Start)
        .build();
    modes.append(&fixed_btn);
    modes.append(&cycle_btn);
    let stack = gtk::Stack::new();
    stack.add_named(fixed, Some("fixed"));
    stack.add_named(cycle, Some("cycle"));
    stack.set_visible_child_name(if cycle_first { "cycle" } else { "fixed" });
    cycle_btn.connect_toggled({
        let (stack, changed) = (stack.downgrade(), changed.clone());
        move |b| {
            if let Some(stack) = stack.upgrade() {
                stack.set_visible_child_name(if b.is_active() { "cycle" } else { "fixed" });
            }
            changed();
        }
    });
    let whole = gtk::Box::new(gtk::Orientation::Vertical, 12);
    whole.append(&modes);
    whole.append(&stack);
    (whole, cycle_btn)
}

pub(super) fn page(init: &Action, ctx: &EditorCtx, changed: &Changed) -> Page {
    let page = page_box(tr("Each press sets the pointer resolution."));
    let Some(range) = ctx.dpi.as_ref().filter(|r| dpi_range_usable(r)) else {
        page.append(
            &gtk::Label::builder()
                .label(NO_DPI_NOTE.tr())
                .xalign(0.0)
                .build(),
        );
        return Page {
            widget: page.upcast(),
            value: Box::new(|| None),
            sync: Box::new(|_| {}),
        };
    };
    // A fixed value starts from the DPI the device has now, not from the lowest one.
    let now = ctx.dpi_now.unwrap_or(0);
    let (dpi, cycle_values) = match init {
        Action::Dpi { dpi } => (*dpi, cycle_seed(now, range)),
        Action::DpiCycle { values } => (now, values.clone()),
        _ => (now, cycle_seed(now, range)),
    };
    let (input, get_fixed) = dpi_input(range, dpi, changed);
    let group = adw::PreferencesGroup::new();
    group.add(&input);
    let (cycle_box, cycle) = cycle_section(range, cycle_values, now, changed);
    let cycle_first = matches!(init, Action::DpiCycle { .. });
    let (modes, cycle_btn) = mode_switch(cycle_first, &group, &cycle_box, changed);
    page.append(&modes);
    let range = range.clone();
    Page {
        widget: page.upcast(),
        value: Box::new(move || {
            if cycle_btn.is_active() {
                let values = validate_cycle(&cycle.values.borrow(), &range).ok()?;
                return Some(Action::DpiCycle { values });
            }
            get_fixed()
                .filter(|d| dpi_valid(*d, &range))
                .map(|dpi| Action::Dpi { dpi })
        }),
        sync: Box::new(|_| {}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_cycle_starts_from_the_current_dpi() {
        let range = DpiView::Steps {
            min: 200,
            max: 8000,
            step: 50,
        };
        assert_eq!(cycle_seed(1500, &range), vec![1500]);
        // Unknown (0) or not allowed by the range: empty, not a made-up value.
        assert!(cycle_seed(0, &range).is_empty());
        assert!(cycle_seed(1510, &range).is_empty());
    }
}
