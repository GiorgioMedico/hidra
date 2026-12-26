//! The "Pointer and scrolling" page: DPI, main wheel, SmartShift and the thumb wheel.
//! Every change is one partial settings overlay built by the pure functions below.

use crate::buttons::descriptor_for;
use crate::debounce::Debounce;
use crate::panel::{Edit, Request};
use crate::profile::{Field, MAIN_WHEEL, SAME_AS_ALL, SPEED, THUMB_WHEEL, can_reset, view_for};
use crate::rows::{descriptor_fits, read_only};
use crate::slider::leave_scroll_to_page;
use crate::summary::action_summary;
use crate::unmanaged::{self, mark_default};
use adw::prelude::*;
use hidra_config::lang::{Text, tr, trf, txt};
use hidra_config::{Action, Defaults, DeviceView, DpiView, ThumbWheelCfg};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const OFFLINE_NOTE: Text = txt("Device not connected");
const NO_CAPS_NOTE: Text = txt("Device features not read yet");
const UNBOUND: Text = txt("Default");
const PAGE_WIDTH: i32 = 1120;
const PAGE_MARGIN: i32 = 16;
const GROUP_SPACING: i32 = 22;
const CARD_SPACING: i32 = 14;
const CARD_PADDING: i32 = 20;
const CHIP_SPACING: i32 = 6;
const SCALE_WIDTH: i32 = 160;
/// Content width (the page, not the window) from which the cards sit in two columns.
const TWO_COLUMNS_FROM_SP: f64 = 900.0;
/// What the page lays out for at least; narrower than any window the app opens in.
const MIN_PAGE_WIDTH: i32 = 360;
const MIN_PAGE_HEIGHT: i32 = 240;
const DPI_PRESETS: [u16; 6] = [800, 1000, 1500, 2000, 3200, 4000];
/// What `SetSettings` accepts for the SmartShift threshold (hidra-config `validate`).
const SMARTSHIFT_MIN: f64 = 1.0;
const SMARTSHIFT_MAX: f64 = 254.0;
/// Thumb wheel clicks per action; the daemon only requires at least 1.
const INTERVAL_MIN: f64 = 1.0;
const INTERVAL_MAX: f64 = 10.0;
const INVERT_NOTE: Text = txt("Natural scrolling");
const HIRES_NOTE: Text = txt("Smoother scrolling in the apps that support it");
const HIRES_SYSTEM_NOTE: Text = txt("By Bluetooth the system takes care of this");
const SMARTSHIFT_NOTE: Text = txt("Switches to free spin by itself when you turn the wheel fast");
const THRESHOLD_NOTE: Text = txt("Lower = switches to free spin sooner");

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Left,
    Right,
}

/// What the page asks of the window.
pub struct Callbacks {
    /// Device id, the application whose profile it is for (`None`: the default one) and the
    /// partial settings to send.
    pub on_send: Box<dyn Fn(String, Option<String>, Value)>,
    /// The same, with a change worked out from the daemon's view when its turn comes.
    pub on_edit: Box<dyn Fn(String, Option<String>, Edit)>,
    /// Device id, application and the fields that go back to the default profile's values.
    pub on_inherit: Box<dyn Fn(String, String, Vec<Field>)>,
    pub on_edit_side: Box<dyn Fn(Side)>,
}

// --- Pure model ---------------------------------------------------------------------

/// The presets the range allows, in ascending order.
fn dpi_presets(range: &DpiView) -> Vec<u16> {
    DPI_PRESETS
        .into_iter()
        .filter(|p| match range {
            DpiView::Steps { min, max, step } => {
                (*min..=*max).contains(p) && (p - min).checked_rem(*step) == Some(0)
            }
            DpiView::List { list } => list.contains(p),
        })
        .collect()
}

/// `v` moved to the nearest value the range allows (slider drags are continuous).
fn snap_dpi(v: f64, min: u16, max: u16, step: u16) -> u16 {
    let step = f64::from(step.max(1));
    let n = ((v - f64::from(min)) / step).round();
    (f64::from(min) + n * step).clamp(f64::from(min), f64::from(max)) as u16
}

pub fn dpi_overlay(dpi: u16) -> Value {
    json!({"dpi": dpi})
}

pub fn wheel_overlay(inverted: bool, high_res: bool) -> Value {
    json!({"wheel": {"inverted": inverted, "high_res": high_res}})
}

/// Whether the resolution can be chosen, and the line under it. When the system drives it, it
/// is not: the switch keeps showing the saved value, the one a receiver gets.
fn hires_row(by_system: bool, unmanaged: bool) -> (bool, String) {
    match by_system {
        true => (false, HIRES_SYSTEM_NOTE.tr().to_string()),
        false => (true, mark_default(HIRES_NOTE.tr(), unmanaged)),
    }
}

pub fn smartshift_overlay(enabled: bool, threshold: u8) -> Value {
    json!({"smartshift": {"enabled": enabled, "threshold": threshold}})
}

/// The whole object: the daemon replaces `thumbwheel`, so a side left out becomes unbound.
pub fn thumb_overlay(cfg: &ThumbWheelCfg) -> Value {
    json!({"thumbwheel": cfg})
}

/// The thumb wheel as saved, or the descriptor's factory one when the daemon manages none.
pub fn thumb_cfg(view: &DeviceView, d: &Defaults) -> ThumbWheelCfg {
    unmanaged::thumbwheel(view.settings.thumbwheel.as_ref(), d)
}

/// The descriptor's factory values for `view`'s model (none known without a descriptor).
pub fn defaults_of(view: &DeviceView) -> Defaults {
    descriptor_for(&view.name)
        .filter(|d| descriptor_fits(view, d))
        .map_or_else(Defaults::default, |d| d.defaults.clone())
}

/// `cfg` with the switch's value and, only if the slider moved, its interval: a saved
/// interval the slider cannot show is passed through as it is.
pub fn thumb_update(cfg: &ThumbWheelCfg, inverted: bool, interval: Option<u16>) -> ThumbWheelCfg {
    ThumbWheelCfg {
        inverted,
        interval: interval.unwrap_or(cfg.interval),
        ..cfg.clone()
    }
}

/// `cfg` with one side changed; `Default` unbinds it (native horizontal scroll), as
/// the daemon rejects `default` inside a thumb wheel side.
pub fn with_side(cfg: &ThumbWheelCfg, side: Side, action: Action) -> ThumbWheelCfg {
    let action = (action != Action::Default).then_some(action);
    let mut out = cfg.clone();
    match side {
        Side::Left => out.left = action,
        Side::Right => out.right = action,
    }
    out
}

fn interval_text(n: u16) -> String {
    match n {
        1 => tr("One action per click").into(),
        n => trf("One action every {n} clicks", &[("n", &n)]),
    }
}

fn side_text(a: &Option<Action>) -> String {
    a.as_ref()
        .map_or_else(|| UNBOUND.tr().into(), action_summary)
}

// --- Page ---------------------------------------------------------------------------

fn scale(min: f64, max: f64) -> gtk::Scale {
    let s = gtk::Scale::with_range(gtk::Orientation::Horizontal, min, max, 1.0);
    s.set_digits(0);
    leave_scroll_to_page(&s);
    s.set_valign(gtk::Align::Center);
    s
}

fn row_scale(min: f64, max: f64, value_shown: bool) -> gtk::Scale {
    let s = scale(min, max);
    s.set_draw_value(value_shown);
    s.set_value_pos(gtk::PositionType::Right);
    s.set_width_request(SCALE_WIDTH);
    s
}

fn switch_row(title: &str, subtitle: &str) -> adw::SwitchRow {
    adw::SwitchRow::builder()
        .title(title)
        .subtitle(subtitle)
        .build()
}

/// The fields each "Same as all apps" button gives back, by card: speed, main wheel, thumb wheel.
const CARD_FIELDS: [&[Field]; 3] = [&SPEED, &MAIN_WHEEL, &THUMB_WHEEL];

fn same_button() -> gtk::Button {
    gtk::Button::builder()
        .label(SAME_AS_ALL.tr())
        .css_classes(["flat"])
        .valign(gtk::Align::Center)
        .visible(false)
        .build()
}

fn side_row(title: &str) -> (adw::ActionRow, gtk::Label) {
    let value = gtk::Label::builder().css_classes(["dim-label"]).build();
    let row = adw::ActionRow::builder()
        .title(title)
        .activatable(true)
        .build();
    row.add_suffix(&value);
    row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    (row, value)
}

pub struct PointerPage {
    root: gtk::Box,
    banner: adw::Banner,
    body: gtk::Box,
    /// As the daemon has it; the widgets show the profile of `app`.
    view: RefCell<Option<DeviceView>>,
    /// The profile shown and edited; `None`: the default one. Every send is for it.
    app: RefCell<Option<String>>,
    /// "Same as all apps" of the three cards.
    same: [gtk::Button; 3],
    /// True while widgets are set from the daemon's values: handlers do nothing then.
    updating: Cell<bool>,
    callbacks: Callbacks,
    dpi_label: gtk::Label,
    dpi_box: gtk::Box,
    dpi_scale: gtk::Scale,
    dpi_list: gtk::DropDown,
    /// The caption and the presets; hidden when the range has none.
    chips: gtk::Box,
    chip_flow: gtk::FlowBox,
    dpi_debounce: Debounce,
    invert: adw::SwitchRow,
    hires: adw::SwitchRow,
    smart: adw::SwitchRow,
    smart_row: adw::ActionRow,
    smart_scale: gtk::Scale,
    smart_debounce: Debounce,
    thumb: gtk::Box,
    thumb_invert: adw::SwitchRow,
    thumb_row: adw::ActionRow,
    thumb_scale: gtk::Scale,
    thumb_debounce: Debounce,
    left: (adw::ActionRow, gtk::Label),
    right: (adw::ActionRow, gtk::Label),
}

impl PointerPage {
    pub fn new(callbacks: Callbacks) -> Rc<PointerPage> {
        let page = Rc::new(PointerPage {
            root: gtk::Box::new(gtk::Orientation::Vertical, 0),
            banner: adw::Banner::new(""),
            body: gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(GROUP_SPACING)
                .build(),
            view: RefCell::new(None),
            app: RefCell::new(None),
            same: std::array::from_fn(|_| same_button()),
            updating: Cell::new(false),
            callbacks,
            dpi_label: gtk::Label::builder()
                .css_classes(["title-1"])
                .xalign(0.0)
                .build(),
            dpi_box: gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(CARD_SPACING)
                .margin_top(CARD_PADDING)
                .margin_bottom(CARD_PADDING)
                .margin_start(CARD_PADDING)
                .margin_end(CARD_PADDING)
                .hexpand(true)
                .build(),
            dpi_scale: scale(0.0, 1.0),
            dpi_list: gtk::DropDown::from_strings(&[]),
            chips: gtk::Box::new(gtk::Orientation::Vertical, CHIP_SPACING),
            chip_flow: gtk::FlowBox::builder()
                .selection_mode(gtk::SelectionMode::None)
                .column_spacing(CHIP_SPACING as u32)
                .row_spacing(CHIP_SPACING as u32)
                .max_children_per_line(DPI_PRESETS.len() as u32)
                .build(),
            dpi_debounce: Debounce::default(),
            invert: switch_row(tr("Invert direction"), INVERT_NOTE.tr()),
            hires: switch_row(tr("High resolution"), HIRES_NOTE.tr()),
            smart: switch_row(tr("SmartShift"), SMARTSHIFT_NOTE.tr()),
            smart_row: adw::ActionRow::builder()
                .title(tr("SmartShift threshold"))
                .subtitle(THRESHOLD_NOTE.tr())
                .build(),
            smart_scale: row_scale(SMARTSHIFT_MIN, SMARTSHIFT_MAX, true),
            smart_debounce: Debounce::default(),
            thumb: gtk::Box::new(gtk::Orientation::Vertical, 0),
            thumb_invert: switch_row(tr("Invert direction"), ""),
            thumb_row: adw::ActionRow::builder().title(tr("Sensitivity")).build(),
            thumb_scale: row_scale(INTERVAL_MIN, INTERVAL_MAX, false),
            thumb_debounce: Debounce::default(),
            left: side_row(tr("Left action")),
            right: side_row(tr("Right action")),
        });
        page.build();
        page.wire();
        page
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    fn build(&self) {
        self.dpi_scale.set_draw_value(false);
        let wheel = adw::PreferencesGroup::builder()
            .title(tr("Main wheel"))
            .header_suffix(&self.same[1])
            .build();
        self.smart_row.add_suffix(&self.smart_scale);
        for row in [&self.invert, &self.hires, &self.smart] {
            wheel.add(row);
        }
        wheel.add(&self.smart_row);
        let thumb = adw::PreferencesGroup::builder()
            .title(tr("Thumb wheel"))
            .header_suffix(&self.same[2])
            .build();
        self.thumb_row.add_suffix(&self.thumb_scale);
        thumb.add(&self.thumb_invert);
        thumb.add(&self.thumb_row);
        thumb.add(&self.left.0);
        thumb.add(&self.right.0);
        self.thumb.append(&thumb);

        // One column of cards; two from `TWO_COLUMNS_FROM_SP`: the speed on the left, the
        // wheels on the right.
        let wheels = gtk::Box::new(gtk::Orientation::Vertical, GROUP_SPACING);
        wheels.set_valign(gtk::Align::Start);
        wheels.append(&wheel);
        wheels.append(&self.thumb);
        let speed = self.dpi_group();
        speed.set_valign(gtk::Align::Start);
        self.body.append(&speed);
        self.body.append(&wheels);
        let clamp = adw::Clamp::builder()
            .maximum_size(PAGE_WIDTH)
            .margin_top(PAGE_MARGIN)
            .margin_bottom(PAGE_MARGIN)
            .margin_start(PAGE_MARGIN)
            .margin_end(PAGE_MARGIN)
            .child(&self.body)
            .build();
        let scroll = gtk::ScrolledWindow::builder()
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&clamp)
            .build();
        let bin = adw::BreakpointBin::builder()
            .width_request(MIN_PAGE_WIDTH)
            .height_request(MIN_PAGE_HEIGHT)
            .vexpand(true)
            .child(&scroll)
            .build();
        bin.add_breakpoint(self.two_columns());
        self.root.append(&self.banner);
        self.root.append(&bin);
    }

    fn two_columns(&self) -> adw::Breakpoint {
        let wide = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MinWidth,
            TWO_COLUMNS_FROM_SP,
            adw::LengthUnit::Sp,
        ));
        wide.add_setter(
            &self.body,
            "orientation",
            Some(&gtk::Orientation::Horizontal.to_value()),
        );
        wide.add_setter(&self.body, "homogeneous", Some(&true.to_value()));
        wide
    }

    fn dpi_group(&self) -> adw::PreferencesGroup {
        let caption = gtk::Label::builder()
            .label(tr("Pointer speed"))
            .xalign(0.0)
            .css_classes(["heading"])
            .build();
        self.dpi_box.append(&caption);
        self.dpi_box.append(&self.dpi_label);
        self.dpi_box.append(&self.dpi_scale);
        self.dpi_box.append(&self.dpi_list);
        self.chips.append(
            &gtk::Label::builder()
                .label(tr("Presets"))
                .xalign(0.0)
                .css_classes(["caption-heading"])
                .build(),
        );
        self.chips.append(&self.chip_flow);
        self.dpi_box.append(&self.chips);
        let card = gtk::Box::builder().css_classes(["card"]).build();
        card.append(&self.dpi_box);
        let group = adw::PreferencesGroup::builder()
            .title(tr("Pointer"))
            .header_suffix(&self.same[0])
            .build();
        group.add(&card);
        group
    }

    /// A handler that does nothing while the page is being set from the daemon's values.
    fn guarded(self: &Rc<Self>, f: impl Fn(&Rc<Self>) + 'static) -> impl Fn() + 'static {
        let weak = Rc::downgrade(self);
        move || {
            if let Some(p) = weak.upgrade().filter(|p| !p.updating.get()) {
                f(&p);
            }
        }
    }

    fn wire(self: &Rc<Self>) {
        let h = self.guarded(|p| p.send_wheel());
        self.invert.connect_active_notify(move |_| h());
        let h = self.guarded(|p| p.send_wheel());
        self.hires.connect_active_notify(move |_| h());
        let h = self.guarded(|p| p.send_smartshift());
        self.smart.connect_active_notify(move |_| h());
        let h = self.guarded(|p| {
            let page = p.clone();
            p.smart_debounce.run(move || page.send_smartshift());
        });
        self.smart_scale.connect_value_changed(move |_| h());
        let h = self.guarded(|p| p.send_thumb(None));
        self.thumb_invert.connect_active_notify(move |_| h());
        let h = self.guarded(|p| {
            p.thumb_row
                .set_subtitle(&interval_text(p.thumb_scale.value().round() as u16));
            let page = p.clone();
            p.thumb_debounce
                .run(move || page.send_thumb(Some(page.thumb_scale.value().round() as u16)));
        });
        self.thumb_scale.connect_value_changed(move |_| h());
        for (n, button) in self.same.iter().enumerate() {
            let h = self.guarded(move |p| p.inherit(n));
            button.connect_clicked(move |_| h());
        }
        for (row, side) in [(&self.left.0, Side::Left), (&self.right.0, Side::Right)] {
            let h = self.guarded(move |p| (p.callbacks.on_edit_side)(side));
            row.connect_activated(move |_| h());
        }
        let h = self.guarded(|p| p.dpi_scale_changed());
        self.dpi_scale.connect_value_changed(move |_| h());
        let h = self.guarded(|p| p.dpi_list_changed());
        self.dpi_list.connect_selected_notify(move |_| h());
    }

    fn send(&self, overlay: Value) {
        let id = self.view.borrow().as_ref().map(|v| v.id.clone());
        if let Some(id) = id {
            (self.callbacks.on_send)(id, self.app.borrow().clone(), overlay);
        }
    }

    /// "Same as all apps" of card `n`: its fields go back to the default profile's values.
    fn inherit(&self, n: usize) {
        let id = self.view.borrow().as_ref().map(|v| v.id.clone());
        let app = self.app.borrow().clone();
        if let (Some(id), Some(app)) = (id, app) {
            (self.callbacks.on_inherit)(id, app, CARD_FIELDS[n].to_vec());
        }
    }

    fn send_wheel(&self) {
        self.send(wheel_overlay(
            self.invert.is_active(),
            self.hires.is_active(),
        ));
    }

    fn send_smartshift(&self) {
        let threshold = self.smart_scale.value().round() as u8;
        self.send(smartshift_overlay(self.smart.is_active(), threshold));
    }

    /// `interval`: the slider's value if the user moved it, else the saved one goes out. The
    /// daemon replaces the whole thumb wheel object, so the sides in it are the daemon's at the
    /// edit's turn, not what the page knew when the user clicked.
    fn send_thumb(&self, interval: Option<u16>) {
        let id = self.view.borrow().as_ref().map(|v| v.id.clone());
        let Some(id) = id else { return };
        let inverted = self.thumb_invert.is_active();
        let edit: Edit = Box::new(move |view| {
            if read_only(view) {
                return None;
            }
            let cfg = thumb_cfg(view, &defaults_of(view));
            let overlay = thumb_overlay(&thumb_update(&cfg, inverted, interval));
            Some(Request::Set(overlay, None))
        });
        (self.callbacks.on_edit)(id, self.app.borrow().clone(), edit);
    }

    fn dpi_range(&self) -> Option<DpiView> {
        let view = self.view.borrow();
        view.as_ref()?.caps.as_ref()?.dpi.clone()
    }

    fn dpi_scale_changed(self: &Rc<Self>) {
        let Some(DpiView::Steps { min, max, step }) = self.dpi_range() else {
            return;
        };
        let dpi = snap_dpi(self.dpi_scale.value(), min, max, step);
        if f64::from(dpi) != self.dpi_scale.value() {
            self.updating.set(true);
            self.dpi_scale.set_value(f64::from(dpi));
            self.updating.set(false);
        }
        self.dpi_label.set_label(&format!("{dpi} DPI"));
        let page = self.clone();
        self.dpi_debounce.run(move || page.send(dpi_overlay(dpi)));
    }

    fn dpi_list_changed(&self) {
        if let Some(DpiView::List { list }) = self.dpi_range()
            && let Some(dpi) = list.get(self.dpi_list.selected() as usize)
        {
            self.send(dpi_overlay(*dpi));
        }
    }

    fn debounces(&self) -> [&Debounce; 3] {
        [
            &self.dpi_debounce,
            &self.smart_debounce,
            &self.thumb_debounce,
        ]
    }

    /// Sends what is still waiting.
    pub fn flush(&self) {
        for d in self.debounces() {
            d.flush();
        }
    }

    /// Shows `view`'s values for the profile of `app` (`None`: the default one); `None` for
    /// the view when no device is selected. A change of profile drops what waits: the caller
    /// sent it first, to the profile it was made for.
    pub fn set_device(self: &Rc<Self>, view: Option<&DeviceView>, app: Option<&str>) {
        let same = self.view.borrow().as_ref().map(|v| &v.id) == view.map(|v| &v.id)
            && self.app.borrow().as_deref() == app;
        if !same {
            for d in self.debounces() {
                d.cancel();
            }
        }
        *self.view.borrow_mut() = view.cloned();
        *self.app.borrow_mut() = app.map(str::to_string);
        self.updating.set(true);
        self.render();
        self.updating.set(false);
    }

    fn render(self: &Rc<Self>) {
        let raw = self.view.borrow();
        let app = self.app.borrow();
        let Some(view) = raw.as_ref().and_then(|r| view_for(r, app.as_deref())) else {
            self.banner.set_revealed(false);
            self.body.set_sensitive(false);
            return;
        };
        let view: &DeviceView = &view;
        self.banner.set_title(if view.online {
            NO_CAPS_NOTE.tr()
        } else {
            OFFLINE_NOTE.tr()
        });
        self.banner.set_revealed(read_only(view));
        self.body.set_sensitive(!read_only(view));
        for (button, fields) in self.same.iter().zip(CARD_FIELDS) {
            let offered = match (&*raw, &*app) {
                (Some(raw), Some(app)) => can_reset(raw, app, fields),
                _ => false,
            };
            button.set_visible(offered);
        }
        self.render_dpi(view);
        let d = defaults_of(view);
        self.render_wheel(view, &d);
        self.render_thumb(view, &d);
    }

    /// Values the daemon does not manage show the descriptor's factory ones, flagged.
    fn render_wheel(&self, view: &DeviceView, d: &Defaults) {
        let wheel = unmanaged::wheel(view.settings.wheel.as_ref(), d);
        let flag = view.settings.wheel.is_none();
        self.invert.set_active(wheel.inverted);
        self.invert
            .set_subtitle(&mark_default(INVERT_NOTE.tr(), flag));
        self.hires.set_active(wheel.high_res);
        let by_system = view.caps.as_ref().is_some_and(|c| c.wheel_by_system);
        let (choosable, note) = hires_row(by_system, flag);
        self.hires.set_sensitive(choosable);
        self.hires.set_subtitle(&note);
        let ss = unmanaged::smartshift(view.settings.smartshift.as_ref(), d);
        let flag = view.settings.smartshift.is_none();
        self.smart.set_active(ss.enabled);
        self.smart
            .set_subtitle(&mark_default(SMARTSHIFT_NOTE.tr(), flag));
        self.smart_row
            .set_subtitle(&mark_default(THRESHOLD_NOTE.tr(), flag));
        if !self.smart_debounce.pending() {
            self.smart_scale.set_value(f64::from(ss.threshold));
        }
    }

    fn render_dpi(self: &Rc<Self>, view: &DeviceView) {
        let range = view.caps.as_ref().and_then(|c| c.dpi.as_ref());
        let dpi = view.settings.dpi;
        self.dpi_box.set_sensitive(range.is_some());
        let steps = match range {
            Some(DpiView::Steps { min, max, step }) if min < max => Some((*min, *max, *step)),
            _ => None,
        };
        self.dpi_scale.set_visible(steps.is_some());
        self.dpi_list
            .set_visible(matches!(range, Some(DpiView::List { .. })));
        if let (Some((min, max, step)), false) = (steps, self.dpi_debounce.pending()) {
            self.dpi_scale.set_range(f64::from(min), f64::from(max));
            self.dpi_scale
                .set_increments(f64::from(step), f64::from(step) * 10.0);
            self.dpi_scale.set_value(f64::from(dpi.unwrap_or(min)));
        }
        if let Some(DpiView::List { list }) = range {
            let names: Vec<String> = list.iter().map(u16::to_string).collect();
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            self.dpi_list.set_model(Some(&gtk::StringList::new(&names)));
            let at = dpi.and_then(|d| list.iter().position(|v| *v == d));
            self.dpi_list
                .set_selected(at.map_or(gtk::INVALID_LIST_POSITION, |i| i as u32));
        }
        // The number is the slider's while its value waits to be sent.
        if !self.dpi_debounce.pending() {
            self.dpi_label
                .set_label(&dpi.map_or_else(|| "— DPI".into(), |d| format!("{d} DPI")));
        }
        self.render_chips(range, dpi);
    }

    fn render_chips(self: &Rc<Self>, range: Option<&DpiView>, dpi: Option<u16>) {
        self.chip_flow.remove_all();
        let presets = range.map(dpi_presets).unwrap_or_default();
        self.chips.set_visible(!presets.is_empty());
        for p in presets {
            let chip = gtk::Button::with_label(&p.to_string());
            if dpi == Some(p) {
                chip.add_css_class("suggested-action");
            }
            let weak = Rc::downgrade(self);
            chip.connect_clicked(move |_| {
                if let Some(page) = weak.upgrade() {
                    page.dpi_debounce.cancel(); // a drag just before must not win
                    page.send(dpi_overlay(p));
                }
            });
            self.chip_flow.append(&chip);
            // The button is the control: its box must not take a second Tab stop.
            if let Some(child) = self.chip_flow.last_child() {
                child.set_focusable(false);
            }
        }
    }

    fn render_thumb(&self, view: &DeviceView, d: &Defaults) {
        self.thumb
            .set_visible(view.caps.as_ref().is_some_and(|c| c.thumb_wheel));
        let cfg = thumb_cfg(view, d);
        let flag = view.settings.thumbwheel.is_none();
        self.thumb_invert.set_active(cfg.inverted);
        self.thumb_invert.set_subtitle(&mark_default("", flag));
        if !self.thumb_debounce.pending() {
            // A saved interval above the usual range must be shown, not clamped.
            self.thumb_scale
                .set_range(INTERVAL_MIN, INTERVAL_MAX.max(f64::from(cfg.interval)));
            self.thumb_scale.set_value(f64::from(cfg.interval));
            self.thumb_row
                .set_subtitle(&mark_default(&interval_text(cfg.interval), flag));
        }
        self.left.1.set_label(&side_text(&cfg.left));
        self.right.1.set_label(&side_text(&cfg.right));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpi_presets_filter() {
        let steps = DpiView::Steps {
            min: 200,
            max: 8000,
            step: 50,
        };
        assert_eq!(dpi_presets(&steps), DPI_PRESETS);
        let list = DpiView::List {
            list: vec![400, 800, 1600],
        };
        assert_eq!(dpi_presets(&list), [800]);
        // Off-grid presets drop out; a zero step must not divide by zero.
        let coarse = DpiView::Steps {
            min: 400,
            max: 2000,
            step: 400,
        };
        assert_eq!(dpi_presets(&coarse), [800, 2000]);
        let zero = DpiView::Steps {
            min: 200,
            max: 8000,
            step: 0,
        };
        assert!(dpi_presets(&zero).is_empty());
    }

    #[test]
    fn dpi_snaps_to_the_step() {
        assert_eq!(snap_dpi(1523.4, 200, 8000, 50), 1500);
        assert_eq!(snap_dpi(1526.0, 200, 8000, 50), 1550);
        assert_eq!(snap_dpi(100.0, 200, 8000, 50), 200);
        assert_eq!(snap_dpi(9000.0, 200, 8000, 50), 8000);
        assert_eq!(snap_dpi(333.0, 200, 8000, 0), 333);
    }

    #[test]
    fn the_resolution_the_system_drives_cannot_be_chosen() {
        let note = "By Bluetooth the system takes care of this";
        assert_eq!(hires_row(true, true), (false, note.to_string()));
        assert_eq!(hires_row(false, false), (true, HIRES_NOTE.tr().to_string()));
    }

    #[test]
    fn overlay_payloads() {
        assert_eq!(dpi_overlay(1500), json!({"dpi": 1500}));
        assert_eq!(
            wheel_overlay(true, false),
            json!({"wheel": {"inverted": true, "high_res": false}})
        );
        assert_eq!(
            smartshift_overlay(true, 20),
            json!({"smartshift": {"enabled": true, "threshold": 20}})
        );
        let key = |k: &str| Action::Keys {
            keys: vec![k.into()],
        };
        let cfg = ThumbWheelCfg {
            inverted: true,
            interval: 4,
            left: Some(key("KEY_LEFT")),
            right: Some(key("KEY_RIGHT")),
        };
        assert_eq!(
            thumb_overlay(&cfg),
            json!({"thumbwheel": {
                "inverted": true,
                "interval": 4,
                "left": {"type": "keys", "keys": ["KEY_LEFT"]},
                "right": {"type": "keys", "keys": ["KEY_RIGHT"]},
            }})
        );
    }

    #[test]
    fn default_unbinds_a_thumb_side() {
        let cfg = ThumbWheelCfg {
            inverted: false,
            interval: 2,
            left: Some(Action::Pan),
            right: None,
        };
        let key = Action::Keys {
            keys: vec!["KEY_A".into()],
        };
        let bound = with_side(&cfg, Side::Right, key.clone());
        assert_eq!(bound.right, Some(key));
        assert_eq!(bound.left, Some(Action::Pan));
        let cleared = with_side(&bound, Side::Left, Action::Default);
        assert_eq!(cleared.left, None);
        // The object sent leaves the side out, never `{"type":"default"}`.
        assert_eq!(thumb_overlay(&cleared)["thumbwheel"].get("left"), None);
    }

    #[test]
    fn thumb_update_passes_the_saved_interval_through() {
        let saved = ThumbWheelCfg {
            inverted: false,
            interval: 25, // beyond the slider's range
            left: Some(Action::Pan),
            right: None,
        };
        let toggled = thumb_update(&saved, true, None);
        assert_eq!((toggled.inverted, toggled.interval), (true, 25));
        assert_eq!(toggled.left, Some(Action::Pan));
        assert_eq!(thumb_update(&saved, false, Some(3)).interval, 3);
    }

    #[test]
    fn interval_text_is_singular_for_one() {
        assert_eq!(interval_text(1), "One action per click");
        assert_eq!(interval_text(2), "One action every 2 clicks");
    }
}
