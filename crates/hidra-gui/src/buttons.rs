//! The "Buttons" page: device picture with a dot and a label per control, "Restore defaults",
//! and the side panel that opens when a control is selected.

use crate::panel::{Edit, Request};
use crate::picture::{DevicePicture, Hotspot, load_texture};
use crate::profile::{BUTTONS_PAGE, SAME_AS_ALL, can_reset, reset_fields, view_for};
use crate::rows::{Access, Kind, Row, build_rows, read_only, reset_overlay, resettable_keys};
use adw::glib;
use adw::prelude::*;
use gtk::gdk;
use hidra_config::lang::{Text, tr, trf, txt};
use hidra_config::{ControlRef, Descriptor, DeviceView, find_descriptor};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

const PICTURE_MIN_WIDTH: i32 = 300;
const PICTURE_MIN_HEIGHT: i32 = 240;
const PLAIN_LIST_WIDTH: i32 = 480;
const PLAIN_MARGIN: i32 = 24;
const ROW_SPACING: i32 = 8;
const FOOTER_MARGIN: i32 = 12;
const FIXED_TIP: Text = txt("Cannot be changed: it always stays the click");
const SAME_HEADING: Text = txt("Same as all apps?");
const SAME_BODY: Text =
    txt("All buttons and the thumb wheel of this application do what they do for all apps.");
const OFFLINE_NOTE: Text = txt("The device is not connected: the actions are shown read-only.");
const NO_CAPS_NOTE: Text =
    txt("The device's features have not been read yet: the actions are shown read-only.");

/// What the page asks of the window.
pub struct Callbacks {
    /// A control was selected: open its panel. False: nothing opened, drop the selection.
    pub on_open_panel: Box<dyn Fn(ControlRef, Kind) -> bool>,
    /// The selected control was clicked again.
    pub on_close_panel: Box<dyn Fn()>,
    /// Escape was pressed on the page: true if the panel took it (went back or closed).
    pub on_escape: Box<dyn Fn() -> bool>,
    pub on_open_pointer: Box<dyn Fn()>,
    /// Device id and the edit that restores the factory buttons, or gives an application's
    /// buttons back to the default profile's.
    pub on_reset: Box<dyn Fn(String, Edit)>,
}

pub struct ButtonsPage {
    /// The picture area and, beside it, the panel.
    bin: gtk::Box,
    /// Shows the panel; closed until a control is selected. The picture area keeps the
    /// rest of the width, whatever it is.
    revealer: gtk::Revealer,
    root: gtk::Box,
    banner: adw::Banner,
    body: gtk::Box,
    reset: gtk::Button,
    view: RefCell<Option<DeviceView>>,
    /// The profile the buttons are shown for; `None`: the default one.
    app: RefCell<Option<String>>,
    selected: Cell<Option<ControlRef>>,
    /// Hotspots and callouts of the current render, to move the selection in place.
    marks: RefCell<Vec<(ControlRef, gtk::Widget)>>,
    /// The window's key controller is in place (it is added once, the first time the page
    /// has a window).
    window_keys: Cell<bool>,
    callbacks: Callbacks,
}

impl ButtonsPage {
    pub fn new(callbacks: Callbacks) -> Rc<ButtonsPage> {
        let page = Rc::new(ButtonsPage {
            bin: gtk::Box::new(gtk::Orientation::Horizontal, 0),
            revealer: gtk::Revealer::builder()
                .transition_type(gtk::RevealerTransitionType::SlideLeft)
                // Set, or the panel's own hexpand would claim half the free width.
                .hexpand(false)
                .build(),
            root: gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .hexpand(true)
                .width_request(PICTURE_MIN_WIDTH)
                .height_request(PICTURE_MIN_HEIGHT)
                .css_classes(["picture-area"])
                .build(),
            banner: adw::Banner::new(""),
            body: gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .vexpand(true)
                .build(),
            reset: gtk::Button::builder()
                .label(tr("Restore defaults"))
                .css_classes(["flat"])
                .halign(gtk::Align::Start)
                .margin_top(FOOTER_MARGIN)
                .margin_bottom(FOOTER_MARGIN)
                .margin_start(FOOTER_MARGIN)
                .build(),
            view: RefCell::new(None),
            app: RefCell::new(None),
            selected: Cell::new(None),
            marks: RefCell::default(),
            window_keys: Cell::new(false),
            callbacks,
        });
        page.root.append(&page.banner);
        page.root.append(&page.body);
        page.root.append(&page.reset);
        page.bin.append(&page.root);
        page.bin.append(&page.revealer);
        page.on_escape();
        page.reset.connect_clicked({
            let page = Rc::downgrade(&page);
            move |_| {
                if let Some(page) = page.upgrade() {
                    page.confirm_reset();
                }
            }
        });
        page.redraw_on_style_change();
        page
    }

    /// Forgets the selected control, e.g. when the device page is left.
    pub fn clear_selection(&self) {
        self.selected.set(None);
        for (_, w) in self.marks.borrow().iter() {
            w.remove_css_class("selected");
        }
    }

    /// A picture that takes the text colour is drawn again when the style changes.
    /// After a pass of the main loop: the widget's colour is not updated yet when the
    /// notification arrives.
    fn redraw_on_style_change(self: &Rc<Self>) {
        let style = adw::StyleManager::default();
        let handler = Cell::new(Some(style.connect_dark_notify({
            let page = Rc::downgrade(self);
            move |_| {
                let page = page.clone();
                glib::idle_add_local_once(move || {
                    if let Some(page) = page.upgrade() {
                        page.render();
                    }
                });
            }
        })));
        // The style manager outlives the window.
        self.bin.connect_destroy(move |_| {
            if let Some(handler) = handler.take() {
                style.disconnect(handler);
            }
        });
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.bin
    }

    pub fn set_panel(&self, panel: &impl IsA<gtk::Widget>) {
        self.revealer.set_child(Some(panel));
    }

    pub fn show_panel(&self, show: bool) {
        self.revealer.set_reveal_child(show);
    }

    /// Escape anywhere on the page belongs to the panel while it is open; with it closed
    /// the key goes on and leaves the device page. A button that turns insensitive (Save
    /// after a save) drops the focus to the window, so the key is also caught there.
    fn on_escape(self: &Rc<Self>) {
        self.bin.add_controller(self.escape_keys());
        let weak = Rc::downgrade(self);
        self.bin.connect_root_notify(move |bin| {
            let Some(page) = weak.upgrade().filter(|p| !p.window_keys.get()) else {
                return;
            };
            if let Some(root) = bin.root() {
                page.window_keys.set(true);
                root.upcast_ref::<gtk::Widget>()
                    .add_controller(page.escape_keys());
            }
        });
    }

    fn escape_keys(self: &Rc<Self>) -> gtk::EventControllerKey {
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, _| match weak.upgrade() {
            Some(page)
                if key == gdk::Key::Escape
                    && page.bin.is_mapped()
                    && (page.callbacks.on_escape)() =>
            {
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
        keys
    }

    /// Marks `control` as the selected one, as a click does.
    pub fn select(&self, control: ControlRef) {
        self.selected.set(Some(control));
        for (c, w) in self.marks.borrow().iter() {
            if *c == control {
                w.add_css_class("selected");
            } else {
                w.remove_css_class("selected");
            }
        }
    }

    /// Shows `view`'s buttons for the profile of `app` (`None`: the default one); `None` for
    /// the view when no device is selected.
    pub fn set_device(self: &Rc<Self>, view: Option<&DeviceView>, app: Option<&str>) {
        let unchanged = match (&*self.view.borrow(), view) {
            (Some(old), Some(new)) => {
                same_buttons_state(old, new) && self.app.borrow().as_deref() == app
            }
            (None, None) => true,
            _ => false,
        };
        if !unchanged {
            if self.view.borrow().as_ref().map(|v| &v.id) != view.map(|v| &v.id) {
                self.selected.set(None);
            }
            *self.view.borrow_mut() = view.cloned();
            *self.app.borrow_mut() = app.map(str::to_string);
            self.render();
        }
    }

    fn render(self: &Rc<Self>) {
        while let Some(child) = self.body.first_child() {
            self.body.remove(&child);
        }
        self.marks.borrow_mut().clear();
        let raw = self.view.borrow();
        let app = self.app.borrow();
        let Some(view) = raw.as_ref().and_then(|r| view_for(r, app.as_deref())) else {
            self.banner.set_revealed(false);
            self.reset.set_sensitive(false);
            return;
        };
        let view: &DeviceView = &view;
        let desc = descriptor_for(&view.name);
        let rows = build_rows(view, desc.as_deref());
        self.banner.set_title(if !view.online {
            OFFLINE_NOTE.tr()
        } else {
            NO_CAPS_NOTE.tr()
        });
        self.banner.set_revealed(read_only(view));
        self.reset.set_label(if app.is_some() {
            SAME_AS_ALL.tr()
        } else {
            tr("Restore defaults")
        });
        let anything_to_reset = match (&*raw, &*app) {
            (Some(raw), Some(app)) => !read_only(view) && can_reset(raw, app, &BUTTONS_PAGE),
            _ => !resettable_keys(view, &rows).is_empty(),
        };
        self.reset.set_sensitive(anything_to_reset);
        let texture = desc.as_deref().and_then(|d| self.texture(d));
        match texture {
            Some(t) if rows.iter().any(|r| r.pos.is_some()) => self.body_with_picture(&t, &rows),
            _ => self.body_plain(&rows),
        }
    }

    /// The descriptor's picture in the widget's current text colour, or `None`.
    fn texture(&self, d: &Descriptor) -> Option<gdk::Texture> {
        load_texture(d.picture.as_deref()?, &self.root.color()).ok()
    }

    /// The picture over the whole area, with a label beside it for every control.
    fn body_with_picture(self: &Rc<Self>, texture: &gdk::Texture, rows: &[Row]) {
        let (index, spots): (Vec<usize>, Vec<Hotspot>) = rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| Some((i, self.hotspot(r)?)))
            .unzip();
        let weak = Rc::downgrade(self);
        let owned: Vec<Row> = index.iter().map(|&i| rows[i].clone()).collect();
        let picture = DevicePicture::new(texture, &spots, move |n| {
            if let Some(page) = weak.upgrade() {
                page.activate(&owned[n]);
            }
        });
        let mut marks = self.marks.borrow_mut();
        for (n, &i) in index.iter().enumerate() {
            let control = rows[i].control;
            marks.push((control, picture.dots[n].clone().upcast()));
            marks.push((control, picture.labels[n].clone().upcast()));
        }
        drop(marks);
        picture
            .widget
            .set_size_request(PICTURE_MIN_WIDTH, PICTURE_MIN_HEIGHT);
        self.body.append(&picture.widget);
    }

    fn body_plain(self: &Rc<Self>, rows: &[Row]) {
        let rows: Vec<&Row> = rows.iter().collect();
        self.body.append(&self.grid(&rows));
    }

    fn hotspot(&self, r: &Row) -> Option<Hotspot> {
        let (x, y) = r.pos?;
        Some(Hotspot {
            x,
            y,
            name: r.label.clone(),
            action: r.summary.clone(),
            tooltip: trf(
                "{control}: {action}",
                &[("control", &r.label), ("action", &r.summary)],
            ),
            selected: self.selected.get() == Some(r.control),
            sensitive: r.access == Access::Editable,
        })
    }

    /// The plain list: one callout per row, for devices without a picture.
    fn grid(self: &Rc<Self>, rows: &[&Row]) -> adw::Clamp {
        let grid = gtk::Grid::builder().row_spacing(ROW_SPACING).build();
        for (i, r) in rows.iter().enumerate() {
            grid.attach(&self.callout(r), 0, i as i32, 1, 1);
        }
        adw::Clamp::builder()
            .maximum_size(PLAIN_LIST_WIDTH)
            .valign(gtk::Align::Start)
            .margin_top(PLAIN_MARGIN)
            .margin_start(PLAIN_MARGIN)
            .margin_end(PLAIN_MARGIN)
            .child(&grid)
            .build()
    }

    fn callout(self: &Rc<Self>, r: &Row) -> gtk::Button {
        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text.append(
            &gtk::Label::builder()
                .label(&r.label)
                .css_classes(["caption", "dim-label"])
                .xalign(0.0)
                .build(),
        );
        text.append(
            &gtk::Label::builder()
                .label(&r.summary)
                .css_classes(["heading"])
                .xalign(0.0)
                .wrap(true)
                .build(),
        );
        let b = gtk::Button::builder()
            .child(&text)
            .css_classes(["card", "callout"])
            .hexpand(true)
            .sensitive(r.access == Access::Editable)
            .build();
        if r.access == Access::Fixed {
            b.set_tooltip_text(Some(FIXED_TIP.tr()));
        }
        if self.selected.get() == Some(r.control) {
            b.add_css_class("selected");
        }
        self.marks
            .borrow_mut()
            .push((r.control, b.clone().upcast()));
        let (weak, row) = (Rc::downgrade(self), r.clone());
        b.connect_clicked(move |_| {
            if let Some(page) = Weak::upgrade(&weak) {
                page.activate(&row);
            }
        });
        b
    }

    /// A hotspot or callout was clicked. The same control again closes its panel; the
    /// main wheel has no panel and goes to the Pointer page.
    fn activate(self: &Rc<Self>, r: &Row) {
        if r.control == ControlRef::Wheel {
            self.clear_selection();
            (self.callbacks.on_close_panel)();
            (self.callbacks.on_open_pointer)();
        } else if self.selected.get() == Some(r.control) {
            self.clear_selection();
            (self.callbacks.on_close_panel)();
        } else {
            // In place: rebuilding would drop the keyboard focus.
            self.select(r.control);
            if (self.callbacks.on_open_panel)(r.control, r.kind) {
                self.show_panel(true);
            } else {
                self.clear_selection();
            }
        }
    }

    /// What the reset button sends, as an edit worked out at its turn: the factory buttons, or
    /// an application following the default profile again in its buttons and thumb wheel.
    /// `None`: nothing to do.
    fn reset_edit(&self) -> Option<(String, Edit)> {
        let raw = self.view.borrow();
        let raw = raw.as_ref()?;
        let rows = build_rows(raw, descriptor_for(&raw.name).as_deref());
        let edit: Edit = match &*self.app.borrow() {
            Some(app) => can_reset(raw, app, &BUTTONS_PAGE)
                .then(|| reset_fields(app.clone(), BUTTONS_PAGE.to_vec()))?,
            None => {
                let keys = resettable_keys(raw, &rows);
                let overlay = reset_overlay(&keys);
                (!keys.is_empty())
                    .then(|| -> Edit { Box::new(move |_| Some(Request::Set(overlay, None))) })?
            }
        };
        Some((raw.id.clone(), edit))
    }

    /// The device and profile the page is for now.
    fn asking(&self) -> Option<Asked> {
        let id = self.view.borrow().as_ref()?.id.clone();
        Some(Asked {
            id,
            app: self.app.borrow().clone(),
        })
    }

    fn confirm_reset(self: &Rc<Self>) {
        let Some(asked) = self.asking() else { return };
        if self.reset_edit().is_none() {
            return;
        }
        let for_app = self.app.borrow().is_some();
        let (heading, body) = if for_app {
            (SAME_HEADING.tr(), SAME_BODY.tr())
        } else {
            (
                tr("Restore the defaults?"),
                tr(
                    "All buttons go back to their factory function. The thumb wheel stays as it is.",
                ),
            )
        };
        let dialog = adw::AlertDialog::builder()
            .heading(heading)
            .body(body)
            .close_response("cancel")
            .default_response("cancel")
            .build();
        dialog.add_responses(&[("cancel", tr("Cancel")), ("reset", tr("Restore"))]);
        // Giving buttons back to the default profile loses little; the factory reset does not.
        let appearance = if for_app {
            adw::ResponseAppearance::Suggested
        } else {
            adw::ResponseAppearance::Destructive
        };
        dialog.set_response_appearance("reset", appearance);
        let (page, parent) = (Rc::downgrade(self), self.reset.clone());
        glib::spawn_future_local(async move {
            if dialog.choose_future(Some(&parent)).await != "reset" {
                return;
            }
            // Worked out again: the dialog took time, and the view may have changed. If the
            // device or the profile did, the answer was for something else: nothing is sent.
            if let Some(page) = page.upgrade()
                && still_asked(&asked, page.asking())
                && let Some((id, edit)) = page.reset_edit()
            {
                (page.callbacks.on_reset)(id, edit);
            }
        });
    }
}

/// What a question was asked about.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Asked {
    id: String,
    app: Option<String>,
}

/// Whether the answer to a question asked about `asked` still applies to `now`.
fn still_asked(asked: &Asked, now: Option<Asked>) -> bool {
    now.as_ref() == Some(asked)
}

/// Battery and the like change often and do not concern this page.
fn same_buttons_state(a: &DeviceView, b: &DeviceView) -> bool {
    a.id == b.id
        && a.name == b.name
        && a.online == b.online
        && a.caps == b.caps
        && a.settings.buttons == b.settings.buttons
        && a.settings.thumbwheel == b.settings.thumbwheel
        && a.apps == b.apps
}

thread_local! {
    /// `find_descriptor` logs every malformed file each time, so look each model up once.
    static DESCRIPTORS: RefCell<HashMap<String, Option<Rc<Descriptor>>>> = RefCell::default();
}

pub fn descriptor_for(model: &str) -> Option<Rc<Descriptor>> {
    DESCRIPTORS.with(|c| {
        c.borrow_mut()
            .entry(model.to_string())
            .or_insert_with(|| find_descriptor(model).map(Rc::new))
            .clone()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(id: &str, app: Option<&str>) -> Asked {
        Asked {
            id: id.into(),
            app: app.map(str::to_string),
        }
    }

    #[test]
    fn an_answer_applies_only_to_the_device_and_profile_it_was_asked_about() {
        let q = asked("A", Some("t.desktop"));
        assert!(still_asked(&q, Some(asked("A", Some("t.desktop")))));
        // Another profile, All apps, another device, nothing open: do nothing.
        assert!(!still_asked(&q, Some(asked("A", Some("f.desktop")))));
        assert!(!still_asked(&q, Some(asked("A", None))));
        assert!(!still_asked(&q, Some(asked("B", Some("t.desktop")))));
        assert!(!still_asked(&q, None));
        assert!(!still_asked(
            &asked("A", None),
            Some(asked("A", Some("t.desktop")))
        ));
    }
}
