//! The panel on the right of the Buttons page: a choice made in it applies at once. It holds a
//! navigation view: the action list of a button, the gesture page, the thumb wheel page and
//! the sub-pages they open.
//!
//! Every send is built when the user chooses, from the daemon's view of the device the panel
//! was opened for: it goes to that device or nowhere.

mod actions;
mod control;
mod gestures;
mod pending;
mod thumb;

use crate::action_editor::EditorCtx;
use crate::debounce::Debounce;
use crate::pointer::Side;
use crate::profile::{project, request, scoped, view_for};
use crate::rows::read_only;
use crate::summary::action_summary;
use adw::prelude::*;
use control::Control;
use hidra_config::lang::{Text, trf, txt};
use hidra_config::{Action, DeviceView};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

pub const PANEL_WIDTH: i32 = 340;
const CLOSE_TIP: Text = txt("Close");
const NOT_CONNECTED: Text = txt("The mouse is not connected");

/// A message for the toast: what was applied and, if it can be undone, how.
pub struct Notice {
    pub text: String,
    pub undo: Option<Rc<dyn Fn()>>,
}

/// What an edit asks the daemon for.
pub enum Request {
    /// A partial settings overlay; the notice is shown if the daemon accepts it.
    Set(Value, Option<Notice>),
    /// The same, for the profile of an application (its id).
    SetApp(String, Value, Option<Notice>),
    /// The application follows the default profile again in these `Settings` fields.
    ResetApp(String, Vec<&'static str>),
    Threshold(u16),
}

/// An edit is worked out from the daemon's view of the device when its turn comes, after
/// the previous edit was answered and the device read again. `None`: nothing to send.
pub type Edit = Box<dyn FnOnce(&DeviceView) -> Option<Request>>;

/// What a control does at its turn, from what it does then and from what the default profile
/// has for it (`None`: nothing to send).
type Make = Box<dyn FnOnce(&Action, &Action) -> Option<Action>>;

type ViewFn = Box<dyn Fn(&str) -> Option<DeviceView>>;
type EditFn = Box<dyn Fn(&str, Edit)>;

/// What the panel asks of the window.
pub struct Host {
    /// The daemon's current view of a device; `None` once it is gone.
    pub view: ViewFn,
    /// Puts an edit of a device in the line to the daemon.
    pub edit: EditFn,
    /// True while edits are on their way: the daemon's view is about to change.
    pub busy: Box<dyn Fn() -> bool>,
    pub toast: Box<dyn Fn(&str)>,
    pub open_pointer: Box<dyn Fn()>,
    /// The panel closed (by itself or by the user): the window drops the selection.
    pub closed: Box<dyn Fn()>,
}

impl Host {
    /// Puts `before` back in the profile it came from (`app`: not the one chosen now), on top
    /// of whatever the device holds when its turn comes.
    fn undo(&self, id: &str, app: Option<String>, ctl: Control, before: &Action) {
        if self.usable(id).is_none() {
            return (self.toast)(NOT_CONNECTED.tr());
        }
        let before = before.clone();
        let edit: Edit = Box::new(move |view| {
            (!read_only(view) && ctl.changes(view, &before))
                .then(|| Request::Set(ctl.overlay(view, &before), None))
        });
        (self.edit)(id, scoped(app, edit));
    }

    /// The device's view, if it exists and can take settings.
    fn usable(&self, id: &str) -> Option<DeviceView> {
        (self.view)(id).filter(|v| !read_only(v))
    }
}

pub struct Panel {
    nav: adw::NavigationView,
    widget: gtk::Box,
    /// The undo button of a toast keeps it: the toast can outlive the panel.
    host: Rc<Host>,
    /// The device the open pages belong to; `None` while closed.
    device: RefCell<Option<String>>,
    /// The application whose profile the open pages show and edit; `None`: the default one.
    /// Fixed while the panel is open: the window closes it before the choice changes.
    app: RefCell<Option<String>>,
    /// Update a page from the daemon's view; return false once the page is gone.
    refreshers: RefCell<Vec<Box<dyn Fn() -> bool>>>,
    debounces: RefCell<Vec<Rc<Debounce>>>,
}

/// What a page of the panel knows: its panel, the device and the control's name.
#[derive(Clone)]
pub struct Scope {
    panel: Weak<Panel>,
    pub device: Rc<str>,
    pub label: Rc<str>,
    /// The profile the pages were opened for. Kept here, not asked of the panel: a page's
    /// edit that is sent later (a debounce, when the panel closes) is still for this one.
    app: Option<String>,
}

impl Panel {
    pub fn new(host: Host) -> Rc<Panel> {
        let nav = adw::NavigationView::new();
        let widget = gtk::Box::builder()
            .css_classes(["action-panel"])
            .width_request(PANEL_WIDTH)
            .build();
        widget.append(&nav);
        nav.set_hexpand(true);
        Rc::new(Panel {
            nav,
            widget,
            host: Rc::new(host),
            device: RefCell::new(None),
            app: RefCell::new(None),
            refreshers: RefCell::default(),
            debounces: RefCell::default(),
        })
    }

    /// Escape: back one page, or close the panel from its first page. False (nothing
    /// done) while the panel is closed.
    pub fn escape(self: &Rc<Self>) -> bool {
        if !self.is_open() {
            return false;
        }
        if self.nav.navigation_stack().n_items() > 1 {
            self.nav.pop();
        } else {
            self.close(true);
        }
        true
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.widget
    }

    pub fn is_open(&self) -> bool {
        self.device.borrow().is_some()
    }

    /// The profile the pages opened next are for; the panel is closed.
    pub fn set_app(&self, app: Option<&str>) {
        *self.app.borrow_mut() = app.map(str::to_string);
    }

    fn app(&self) -> Option<String> {
        self.app.borrow().clone()
    }

    /// Starts the pages of a control: sends what is waiting from the old ones first.
    fn begin(self: &Rc<Self>, view: &DeviceView, label: &str) -> Scope {
        self.settle(true);
        self.refreshers.borrow_mut().clear();
        *self.device.borrow_mut() = Some(view.id.clone());
        Scope {
            panel: Rc::downgrade(self),
            device: view.id.as_str().into(),
            label: label.into(),
            app: self.app(),
        }
    }

    /// Runs (`flush`) or drops what the pages of the panel still have waiting.
    fn settle(&self, flush: bool) {
        let waiting = self.debounces.take();
        for d in waiting {
            if flush {
                d.flush();
            } else {
                d.cancel();
            }
        }
    }

    /// The action list of a button.
    pub fn open_button(self: &Rc<Self>, view: &DeviceView, label: &str, cid: u16) {
        let scope = self.begin(view, label);
        let ctl = Control::Button(cid);
        let target = actions::control_target(&scope, label, EditorCtx::of(view), ctl);
        self.nav
            .replace(&[actions::list_page(&scope, &target, true)]);
    }

    pub fn open_gestures(self: &Rc<Self>, view: &DeviceView, label: &str, cid: u16) {
        let scope = self.begin(view, label);
        self.nav.replace(&[gestures::page(&scope, view, cid)]);
    }

    pub fn open_thumb(self: &Rc<Self>, view: &DeviceView, label: &str) {
        let scope = self.begin(view, label);
        self.nav.replace(&[thumb::page(&scope, view)]);
    }

    /// The thumb wheel page with the action list of one side on top of it.
    pub fn open_thumb_side(self: &Rc<Self>, view: &DeviceView, label: &str, side: Side) {
        self.open_thumb(view, label);
        let device = self.device.borrow().clone();
        if let Some(device) = device {
            let scope = Scope {
                panel: Rc::downgrade(self),
                device: device.as_str().into(),
                label: label.into(),
                app: self.app(),
            };
            thumb::push_side(&scope, view, side);
        }
    }

    /// Closes the panel unless it is open for `id`.
    pub fn follow(self: &Rc<Self>, id: &str) {
        if self.device.borrow().as_deref().is_some_and(|d| d != id) {
            self.close(true);
        }
    }

    /// Closes the panel. What its pages still have waiting is sent (to the device they
    /// were opened for, if it can still take it) or dropped.
    pub fn close(self: &Rc<Self>, flush: bool) {
        if self.device.borrow_mut().take().is_none() {
            return;
        }
        self.settle(flush);
        self.refreshers.borrow_mut().clear();
        (self.host.closed)();
    }

    /// The daemon's view changed: the pages follow it. Offline or gone closes the panel.
    pub fn refresh(self: &Rc<Self>) {
        let Some(id) = self.device.borrow().clone() else {
            return;
        };
        match (self.host.view)(&id) {
            Some(v) if !read_only(&v) => {}
            _ => return self.close(false),
        }
        let mut kept = self.refreshers.take();
        kept.retain(|f| f());
        self.refreshers.borrow_mut().append(&mut kept);
    }

    /// Sends what `make` gives for `ctl` and offers to undo it. `make` gets what the control
    /// does at its turn, from the daemon's view then, and what the default profile has for it
    /// (`None`: nothing to send). Only what the user chose, and the profile it is for, are
    /// fixed when they click; an undo goes back to that profile.
    fn commit(&self, id: &str, app: Option<String>, label: &str, ctl: Control, make: Make) {
        let (host, device) = (self.host.clone(), id.to_string());
        let label = ctl.toast_label(label);
        let edit: Edit = Box::new(move |raw| {
            let view = view_for(raw, app.as_deref())?;
            if read_only(&view) {
                return None;
            }
            let before = ctl.current(&view);
            let action = make(&before, &ctl.current(raw)).filter(|a| ctl.changes(&view, a))?;
            let undo_app = app.clone();
            let undo: Rc<dyn Fn()> =
                Rc::new(move || host.undo(&device, undo_app.clone(), ctl, &before));
            let notice = Notice {
                text: trf(
                    "{control}: {action}",
                    &[("control", &label), ("action", &action_summary(&action))],
                ),
                undo: Some(undo),
            };
            let overlay = ctl.overlay(&view, &action);
            Some(request(app.as_deref(), overlay, Some(notice)))
        });
        (self.host.edit)(id, edit);
    }
}

impl Scope {
    fn panel(&self) -> Option<Rc<Panel>> {
        self.panel.upgrade()
    }

    /// The daemon's view of the device, offline or not, with the settings of the profile the
    /// panel is for. `None` once the device or the profile is gone.
    pub fn view(&self) -> Option<DeviceView> {
        let panel = self.panel()?;
        let raw = (panel.host.view)(&self.device)?;
        match &self.app {
            Some(app) => project(&raw, app),
            None => Some(raw),
        }
    }

    /// True when the pages are for an application's profile.
    pub fn is_app(&self) -> bool {
        self.app.is_some()
    }

    /// What the default profile has for `ctl`, when the pages are for an application.
    pub fn inherited(&self, ctl: Control) -> Option<Action> {
        let panel = self.panel()?;
        self.app.as_ref()?;
        (panel.host.view)(&self.device).map(|raw| ctl.current(&raw))
    }

    /// What `ctl` does according to the daemon (`Default` if it cannot be told).
    pub fn current(&self, ctl: Control) -> Action {
        self.view().map_or(Action::Default, |v| ctl.current(&v))
    }

    pub fn commit(&self, ctl: Control, action: &Action) {
        let action = action.clone();
        self.commit_with(ctl, move |_| Some(action));
    }

    /// Gives `ctl` what the default profile has.
    pub fn commit_inherited(&self, ctl: Control) {
        if let Some(p) = self.panel() {
            let make = |_: &Action, inherited: &Action| Some(inherited.clone());
            p.commit(
                &self.device,
                self.app.clone(),
                &self.label,
                ctl,
                Box::new(make),
            );
        }
    }

    /// Like `commit`, for a change of what the control does at its turn.
    pub fn commit_with(
        &self,
        ctl: Control,
        make: impl FnOnce(&Action) -> Option<Action> + 'static,
    ) {
        if let Some(p) = self.panel() {
            let make = move |before: &Action, _: &Action| make(before);
            p.commit(
                &self.device,
                self.app.clone(),
                &self.label,
                ctl,
                Box::new(make),
            );
        }
    }

    pub fn send_threshold(&self, v: u16) {
        let Some(p) = self.panel() else { return };
        (p.host.edit)(
            &self.device,
            Box::new(move |view| {
                (!read_only(view) && view.gesture_threshold != v).then_some(Request::Threshold(v))
            }),
        );
    }

    /// True while edits are on their way to the daemon.
    pub fn busy(&self) -> bool {
        self.panel().is_some_and(|p| (p.host.busy)())
    }

    /// Escape, for widgets that take the key themselves (a search field).
    pub fn escape(&self) {
        if let Some(p) = self.panel() {
            p.escape();
        }
    }

    pub fn push(&self, page: &adw::NavigationPage) {
        if let Some(p) = self.panel() {
            p.nav.push(page);
        }
    }

    /// Goes back to `page`, if it is still one of the panel's pages.
    pub fn pop_to(&self, page: &adw::NavigationPage) {
        let Some(p) = self.panel().filter(|p| p.is_open()) else {
            return;
        };
        let stack = p.nav.navigation_stack();
        if stack
            .iter::<adw::NavigationPage>()
            .flatten()
            .any(|q| q == *page)
        {
            p.nav.pop_to_page(page);
        }
    }

    pub fn visible(&self) -> Option<adw::NavigationPage> {
        self.panel()?.nav.visible_page()
    }

    /// A debounce that is sent, or dropped, when the panel closes.
    pub fn debounce(&self) -> Rc<Debounce> {
        let d = Rc::new(Debounce::default());
        if let Some(p) = self.panel() {
            let mut all = p.debounces.borrow_mut();
            // One that only the panel still holds belongs to a page that is gone.
            all.retain(|d| Rc::strong_count(d) > 1 || d.pending());
            all.push(d.clone());
        }
        d
    }

    /// Calls `f` whenever the daemon's view changes while the panel is open, until it
    /// returns false (its page is gone).
    pub fn on_refresh(&self, f: impl Fn() -> bool + 'static) {
        if let Some(p) = self.panel() {
            p.refreshers.borrow_mut().push(Box::new(f));
        }
    }

    pub fn open_pointer(&self) {
        if let Some(p) = self.panel() {
            (p.host.open_pointer)();
        }
    }

    pub fn close(&self) {
        if let Some(p) = self.panel() {
            p.close(true);
        }
    }
}

/// A page of the panel: a header with the title (and, on the first page, the close button)
/// over a scrolled body.
fn chrome(
    title: &str,
    body: &impl IsA<gtk::Widget>,
    closer: Option<&Scope>,
) -> adw::NavigationPage {
    let header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .title_widget(&adw::WindowTitle::new(title, ""))
        .build();
    if let Some(scope) = closer {
        header.set_show_back_button(false);
        let close = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text(CLOSE_TIP.tr())
            .css_classes(["flat"])
            .build();
        close.update_property(&[gtk::accessible::Property::Label(CLOSE_TIP.tr())]);
        let scope = scope.clone();
        close.connect_clicked(move |_| scope.close());
        header.pack_end(&close);
    }
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(
        &gtk::ScrolledWindow::builder()
            .child(body)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .build(),
    ));
    adw::NavigationPage::new(&view, title)
}

/// A vertical box with the panel's margins.
fn body() -> gtk::Box {
    const MARGIN: i32 = 16;
    const SPACING: i32 = 16;
    gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(SPACING)
        .margin_top(MARGIN)
        .margin_bottom(MARGIN)
        .margin_start(MARGIN)
        .margin_end(MARGIN)
        .build()
}
