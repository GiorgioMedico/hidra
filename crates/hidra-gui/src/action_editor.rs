//! The sub-pages of the action panel: key recorder, command, scroll, DPI, Easy-Switch and
//! sequence. Each builds a widget and the `Action` it currently describes; the panel sends it.

pub mod entries;

mod dpi;
mod recorder;
mod sequence;

use adw::prelude::*;
use hidra_config::lang::{tr, trf};
use hidra_config::{Action, DeviceView, DpiView};
use std::rc::Rc;

pub use sequence::Picker;

const PAGE_MARGIN: i32 = 16;
const SCROLL_NOTCHES_MAX: f64 = 10.0;

/// What the device can do, as far as the editor needs to know.
#[derive(Clone)]
pub struct EditorCtx {
    /// `None`: range unknown, the DPI page says so.
    pub dpi: Option<DpiView>,
    /// The DPI the device has now: where a fixed value starts.
    pub dpi_now: Option<u16>,
    /// `None` (or 0): Easy-Switch is hidden.
    pub hosts: Option<u8>,
    /// False inside a sequence step and a gesture direction: the daemon rejects a nested
    /// sequence there.
    pub allow_sequence: bool,
    /// False where the daemon rejects `default`: inside a gesture or a sequence step.
    /// The thumb wheel sides take it as "unbound".
    pub allow_default: bool,
}

impl EditorCtx {
    /// What `view`'s device offers; sequences and `default` are allowed, callers narrow that.
    pub fn of(view: &DeviceView) -> EditorCtx {
        let caps = view.caps.as_ref();
        EditorCtx {
            dpi: caps.and_then(|c| c.dpi.clone()),
            dpi_now: view.settings.dpi,
            hosts: caps.and_then(|c| c.hosts),
            allow_sequence: true,
            allow_default: true,
        }
    }
}

pub type Changed = Rc<dyn Fn()>;

/// Puts a page's widgets to an action.
pub type SyncFn = Box<dyn Fn(&Action)>;

/// One sub-page's body and the action it currently describes (`None` = incomplete).
pub struct Page {
    pub widget: gtk::Widget,
    pub value: Box<dyn Fn() -> Option<Action>>,
    /// Sets the widgets to what `action` describes, for the pages that apply as they change
    /// (a rejected or undone value goes back to the daemon's). The others do nothing.
    pub sync: SyncFn,
}

/// The rows of the action list that open a sub-page.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Category {
    Keys,
    Command,
    Scroll,
    Dpi,
    Host,
    Sequence,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Category::Keys => tr("Key combination"),
            Category::Command => tr("Command"),
            Category::Scroll => tr("Scrolling"),
            Category::Dpi => tr("DPI"),
            Category::Host => tr("Easy-Switch"),
            Category::Sequence => tr("Sequence"),
        }
    }

    /// True for the pages that are filled in step by step: they have a "Save" button
    /// instead of sending as soon as the value is complete. Switching the DPI between a
    /// fixed value and a cycle must not change the button by itself.
    pub fn saves(self) -> bool {
        matches!(self, Category::Command | Category::Sequence | Category::Dpi)
    }

    /// True for the pages whose widgets move continuously (spin buttons): their changes
    /// go out 300 ms after the last one.
    pub fn debounced(self) -> bool {
        matches!(self, Category::Scroll)
    }
}

/// Everything a sub-page may need besides the action it starts from.
pub struct PageEnv {
    pub ctx: Rc<EditorCtx>,
    pub changed: Changed,
    /// Called when the user presses Enter in a text field.
    pub submit: Rc<dyn Fn()>,
    /// Opens the action list for a sequence step.
    pub pick: Picker,
}

pub fn build_page(c: Category, init: &Action, env: &PageEnv) -> Page {
    let changed = &env.changed;
    match c {
        Category::Keys => recorder::page(init, changed),
        Category::Command => command_page(init, changed, &env.submit),
        Category::Scroll => scroll_page(init, changed),
        Category::Dpi => dpi::page(init, &env.ctx, changed),
        Category::Host => host_page(init, env.ctx.hosts.unwrap_or(1), changed),
        Category::Sequence => sequence::page(init, &env.ctx, changed, &env.pick),
    }
}

/// A page body: one line of help, then the controls appended by the caller.
fn page_box(help: &str) -> gtk::Box {
    let b = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(PAGE_MARGIN)
        .margin_bottom(PAGE_MARGIN)
        .margin_start(PAGE_MARGIN)
        .margin_end(PAGE_MARGIN)
        .build();
    b.append(
        &gtk::Label::builder()
            .label(help)
            .css_classes(["dim-label"])
            .xalign(0.0)
            .wrap(true)
            .build(),
    );
    b
}

fn command_page(init: &Action, changed: &Changed, submit: &Rc<dyn Fn()>) -> Page {
    let row = adw::EntryRow::builder().title(tr("Command")).build();
    if let Action::Command { command } = init {
        row.set_text(command);
    }
    let changed = changed.clone();
    row.connect_changed(move |_| changed());
    let submit = submit.clone();
    row.connect_entry_activated(move |_| submit());
    let group = adw::PreferencesGroup::new();
    group.add(&row);
    let page = page_box(tr("Runs when you press the button."));
    page.append(&group);
    Page {
        widget: page.upcast(),
        value: Box::new(move || {
            let text = row.text();
            (!text.trim().is_empty()).then(|| Action::Command {
                command: text.to_string(),
            })
        }),
        sync: Box::new(|_| {}),
    }
}

fn spin_row(
    title: &str,
    subtitle: &str,
    min: f64,
    max: f64,
    value: f64,
    changed: &Changed,
) -> adw::SpinRow {
    let row = adw::SpinRow::with_range(min, max, 1.0);
    row.set_title(title);
    row.set_subtitle(subtitle);
    row.set_value(value);
    let changed = changed.clone();
    row.connect_value_notify(move |_| changed());
    row
}

/// The notches of a scroll action; none for anything else.
fn scroll_of(action: &Action) -> (i16, i16) {
    match action {
        Action::Scroll {
            vertical,
            horizontal,
        } => (*vertical, *horizontal),
        _ => (0, 0),
    }
}

fn scroll_page(init: &Action, changed: &Changed) -> Page {
    let (v, h) = scroll_of(init);
    let make = |title, sub, value: i16| {
        spin_row(
            title,
            sub,
            -SCROLL_NOTCHES_MAX,
            SCROLL_NOTCHES_MAX,
            value.into(),
            changed,
        )
    };
    let vertical = make(
        tr("Vertical"),
        tr("Notches: positive = up, negative = down"),
        v,
    );
    let horizontal = make(
        tr("Horizontal"),
        tr("Notches: positive = right, negative = left"),
        h,
    );
    let group = adw::PreferencesGroup::new();
    group.add(&vertical);
    group.add(&horizontal);
    let page = page_box(tr("Each press scrolls by the number of notches given."));
    page.append(&group);
    let (v2, h2) = (vertical.clone(), horizontal.clone());
    Page {
        widget: page.upcast(),
        value: Box::new(move || {
            let (vertical, horizontal) = (vertical.value() as i16, horizontal.value() as i16);
            (vertical != 0 || horizontal != 0).then_some(Action::Scroll {
                vertical,
                horizontal,
            })
        }),
        sync: Box::new(move |a| {
            let (v, h) = scroll_of(a);
            v2.set_value(v.into());
            h2.set_value(h.into());
        }),
    }
}

/// Selects the channel `action` switches to, or none.
fn select_host(list: &gtk::ListBox, action: &Action) {
    match action {
        Action::Host { host } if *host >= 1 => {
            list.select_row(list.row_at_index(i32::from(*host) - 1).as_ref());
        }
        _ => list.unselect_all(),
    }
}

/// One row per Easy-Switch channel; the one tapped is the value. A list rather than a spin
/// button: every channel, including the pre-selected one, can be chosen with one tap.
fn host_page(init: &Action, hosts: u8, changed: &Changed) -> Page {
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Single)
        .css_classes(["boxed-list"])
        .build();
    for n in 1..=hosts.max(1) {
        list.append(
            &adw::ActionRow::builder()
                .title(trf("Channel {n}", &[("n", &n)]))
                .build(),
        );
    }
    select_host(&list, init);
    let changed = changed.clone();
    list.connect_row_selected(move |_, _| changed());
    let page = page_box(tr("Switches the mouse to another computer."));
    page.append(&list);
    let all = list.clone();
    Page {
        widget: page.upcast(),
        value: Box::new(move || {
            let n = u8::try_from(list.selected_row()?.index() + 1).ok()?;
            Some(Action::Host { host: n })
        }),
        sync: Box::new(move |a| select_host(&all, a)),
    }
}
