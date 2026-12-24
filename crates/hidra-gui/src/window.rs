//! Main window: state, D-Bus calls, and the "service not running" page. The home page and a
//! device's page are in `home` and `nav`.

use crate::apps_bar::AppsBar;
use crate::battery::BatteryPage;
use crate::buttons::{ButtonsPage, Callbacks, descriptor_for};
use crate::client::{Client, Event};
use crate::down::{self, DownPage};
use crate::easy_switch::{EasySwitchPage, Moving};
use crate::home::{self, HomePage};
use crate::menu::MainMenu;
use crate::nav::DevicePage;
use crate::pair_dialog::PairDialog;
use crate::panel::{Host, Panel};
use crate::pointer::{self, PointerPage, Side};
use crate::profile::{reset_fields, scoped};
use crate::receiver_dialog::{ReceiversDialog, device_title};
use crate::rows::{Kind, build_rows, read_only};
use crate::service::Systemd;
use crate::shell::Switching;
use crate::timing;
use adw::glib;
use adw::prelude::*;
use futures_util::StreamExt;
use gtk::gdk;
use hidra_config::lang::{Text, load_choice, set_current, tr, trf, txt};
use hidra_config::{ControlRef, DeviceView};
use std::cell::{Cell, RefCell};
use std::pin::pin;
use std::rc::{Rc, Weak};
use std::time::Duration;

const RETRY_DELAY: Duration = Duration::from_secs(2);
const UPDATES_LOST: Text = txt("Updates from the service stopped, trying again…");
const PRESENCE_LOST: Text = txt("Lost track of the service, trying again…");
const WINDOW_WIDTH: i32 = 1240;
const WINDOW_HEIGHT: i32 = 800;
/// A device page with the panel open: narrower, it would be cut.
const WINDOW_MIN_WIDTH: i32 = 880;

mod edits;
mod language;
mod login;
mod pairing;
mod profiles;
mod reads;
mod shared;
mod start;
mod transfer;

use language::main_menu;
use pairing::easy_callback;
use reads::{Page, Reads, loading_page};
use shared::Shared;

pub struct Ui {
    shared: Rc<Shared>,
    /// The device whose page is open; `None` on the home page.
    selected: RefCell<Option<String>>,
    toasts: adw::ToastOverlay,
    root: gtk::Stack,
    down: DownPage,
    /// On the home page and on the "down" page.
    menus: [Rc<MainMenu>; 2],
    nav: adw::NavigationView,
    home: Rc<HomePage>,
    device: DevicePage,
    apps_bar: Rc<AppsBar>,
    /// The application whose profile the pages of the open device show; `None`: "All apps".
    profile: RefCell<Option<String>>,
    /// Whether the profiles can switch, as GNOME Shell last said.
    switching: Cell<Switching>,
    /// Counts the questions to the shell: only the last answer counts.
    shell_asked: Cell<u32>,
    shell_task: RefCell<Option<glib::JoinHandle<()>>>,
    buttons: Rc<ButtonsPage>,
    pointer: Rc<PointerPage>,
    battery_page: BatteryPage,
    easy: Rc<EasySwitchPage>,
    /// A switch of the open device's channel that was sent, until the device shows it.
    moving: RefCell<Option<Moving>>,
    moving_timer: RefCell<Option<glib::SourceId>>,
    /// The dialogs, while they are open.
    pair_dialog: RefCell<Option<Rc<PairDialog>>>,
    receivers_dialog: RefCell<Option<Rc<ReceiversDialog>>>,
    panel: Rc<Panel>,
    /// The toast with an undo button, so the next one replaces it.
    last_notice: RefCell<Option<adw::Toast>>,
    reads: RefCell<Reads>,
    /// The next try after a failed read of the list; at most one.
    retry: RefCell<Option<glib::SourceId>>,
    /// The next look at the problems shown; at most one.
    recheck: RefCell<Option<glib::SourceId>>,
    /// Watches the service (`start`) and, while it is there, its devices (`watch`).
    follower: RefCell<Option<glib::JoinHandle<()>>>,
    watcher: RefCell<Option<glib::JoinHandle<()>>>,
}

pub fn load_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(include_str!("style.css"));
    gtk::style_context_add_provider_for_display(
        &gdk::Display::default().expect("GTK opened a display at startup"),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

pub fn present(app: &adw::Application) {
    if let Some(w) = app.active_window() {
        w.present();
        return;
    }
    set_current(load_choice());
    let (_, window) = open(app, Rc::default());
    timing::mark("window built");
    timing::follow(&window);
    window.present();
}

/// A window, not on screen yet, that follows the service. `shared` is what the window it takes
/// the place of leaves to it.
fn open(app: &adw::Application, shared: Rc<Shared>) -> (Rc<Ui>, adw::ApplicationWindow) {
    let ui = Rc::new_cyclic(|me| Ui::new(me, shared));
    ui.shared.set_current(&ui);
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Hidra")
        .default_width(WINDOW_WIDTH)
        .default_height(WINDOW_HEIGHT)
        .width_request(WINDOW_MIN_WIDTH)
        .content(&ui.toasts)
        .build();
    // The user may have closed the other program, or opened one, while away.
    let me = Rc::downgrade(&ui);
    window.connect_is_active_notify(move |window| {
        if window.is_active()
            && let Some(ui) = me.upgrade()
            && ui.reads.borrow().present()
        {
            ui.ask_problems();
            ui.ask_shell();
        }
    });
    let follower = glib::spawn_future_local(start(ui.clone()));
    ui.follower.replace(Some(follower));
    (ui, window)
}

async fn start(ui: Rc<Ui>) {
    let client = match ui.shared.client.get().cloned() {
        Some(client) => Ok(client),
        None => Client::connect().await,
    };
    match client {
        Ok(client) => {
            let _ = ui.shared.client.set(client.clone());
            if let Ok(systemd) = Systemd::new(client.connection()).await {
                for menu in &ui.menus {
                    menu.set_systemd(systemd.clone());
                }
            }
            ui.start_shell(client.connection().clone());
            run(ui, client).await;
        }
        Err(e) => {
            eprintln!("hidra: session bus: {e}");
            ui.down
                .show(down::NOT_CONNECTED.tr(), down::NO_BUS.tr(), false);
            ui.root.set_visible_child_name(Page::Down.name());
        }
    }
}

/// Follows the service: while it is present, `watch` keeps the devices current.
/// A failed or ended presence watch is retried, never left silent.
async fn run(ui: Rc<Ui>, client: Client) {
    loop {
        match client.service_presence().await {
            Ok(presence) => {
                let mut presence = pin!(presence);
                while let Some(up) = presence.next().await {
                    // Aborting also drops a refresh still in flight for the old owner.
                    if let Some(w) = ui.watcher.take() {
                        w.abort();
                    }
                    ui.service_changed(up);
                    ui.start_on_opening(up);
                    if up {
                        let watcher = glib::spawn_future_local(watch(ui.clone(), client.clone()));
                        ui.watcher.replace(Some(watcher));
                    }
                }
            }
            Err(e) => eprintln!("hidra: cannot watch the service: {e}"),
        }
        ui.toast(PRESENCE_LOST.tr());
        glib::timeout_future(RETRY_DELAY).await;
    }
}

/// Lives while the service is present: (re)subscribes to `DeviceChanged` and
/// `ReceiversChanged`, reloads, then applies changes; if the subscription fails or ends,
/// tells the user and tries again.
async fn watch(ui: Rc<Ui>, client: Client) {
    loop {
        match client.events().await {
            // Subscribed first, so a change during the reload is not missed.
            Ok(events) => {
                ui.refresh().await;
                ui.read_receivers().await;
                let mut events = pin!(events);
                while let Some(event) = events.next().await {
                    ui.apply(&client, event).await;
                }
            }
            Err(e) => eprintln!("hidra: cannot subscribe to the service's signals: {e}"),
        }
        ui.toast(UPDATES_LOST.tr());
        glib::timeout_future(RETRY_DELAY).await;
    }
}

impl Ui {
    /// What the service announced. A receiver's list changing can change what the devices
    /// are (`paired` has no signal of its own), so both are read again.
    async fn apply(self: &Rc<Self>, client: &Client, event: Event) {
        let current = self.reads.borrow_mut().changed();
        match event {
            Event::Device(id) => match client.device(&id).await {
                Ok(device) if current => {
                    self.upsert(device);
                    self.ask_problems();
                }
                _ => self.refresh().await, // removed, or busy: reload everything
            },
            Event::Receivers => {
                self.read_receivers().await;
                self.refresh().await;
            }
        }
    }
}

impl Ui {
    fn new(me: &Weak<Ui>, shared: Rc<Shared>) -> Ui {
        let buttons = ButtonsPage::new(buttons_callbacks(me));
        let pointer = PointerPage::new(pointer_callbacks(me));
        let battery_page = BatteryPage::new();
        let easy = EasySwitchPage::new(easy_callback(me));
        let panel = Panel::new(panel_host(me, &shared));
        buttons.set_panel(panel.widget());
        let apps_bar = AppsBar::new(profiles::apps_callbacks(me));
        let device = DevicePage::new(
            buttons.widget().upcast_ref(),
            pointer.widget().upcast_ref(),
            battery_page.widget().upcast_ref(),
            easy.widget().upcast_ref(),
            apps_bar.widget().upcast_ref(),
        );
        let turn_on = me.clone();
        device.switching.connect_button_clicked(move |_| {
            if let Some(ui) = turn_on.upgrade() {
                ui.turn_extension_on();
            }
        });
        let (open, add) = (me.clone(), me.clone());
        let menus = [main_menu(me, &shared, true), main_menu(me, &shared, false)];
        let home = HomePage::new(
            move |id| {
                if let Some(ui) = open.upgrade() {
                    ui.open_device(&id);
                }
            },
            move || {
                if let Some(ui) = add.upgrade() {
                    ui.add_device();
                }
            },
            menus[0].button(),
        );
        let nav = adw::NavigationView::new();
        nav.replace(&[home.page().clone()]);
        let starter = me.clone();
        let me = me.clone();
        nav.connect_popped(move |_, page| {
            // A card clicked while the page slid away has already opened it again.
            let reopened = |ui: &Ui| ui.nav.visible_page().as_ref() == Some(&ui.device.page);
            if let Some(ui) = me
                .upgrade()
                .filter(|ui| *page == ui.device.page && !reopened(ui))
            {
                ui.selected.take();
                // Sends what the pages still have waiting, for the profile it was made for.
                ui.settle_pending();
                ui.forget_profile();
                ui.buttons.clear_selection();
                ui.device.pages.set_visible_child_name("keys");
            }
        });
        let ui = Ui {
            shared,
            selected: RefCell::default(),
            toasts: adw::ToastOverlay::new(),
            root: gtk::Stack::new(),
            down: DownPage::new(
                move || {
                    if let Some(ui) = starter.upgrade() {
                        ui.start_service(true);
                    }
                },
                menus[1].button(),
            ),
            menus,
            nav,
            home,
            device,
            apps_bar,
            profile: RefCell::new(None),
            switching: Cell::new(Switching::Unknown),
            shell_asked: Cell::new(0),
            shell_task: RefCell::new(None),
            buttons,
            pointer,
            battery_page,
            easy,
            moving: RefCell::new(None),
            moving_timer: RefCell::new(None),
            pair_dialog: RefCell::new(None),
            receivers_dialog: RefCell::new(None),
            panel,
            last_notice: RefCell::new(None),
            reads: RefCell::default(),
            retry: RefCell::new(None),
            recheck: RefCell::new(None),
            follower: RefCell::new(None),
            watcher: RefCell::new(None),
        };
        // The first one is the first frame.
        ui.root
            .add_named(&loading_page(), Some(Page::Loading.name()));
        ui.root.add_named(ui.down.widget(), Some(Page::Down.name()));
        ui.root.add_named(&ui.nav, Some(Page::Main.name()));
        ui.toasts.set_child(Some(&ui.root));
        ui
    }

    pub fn toast(&self, text: &str) {
        self.shared.toast(text);
    }

    /// For pages: a `set` call failed. Show the daemon's text and snap back to its values.
    pub async fn set_failed(self: &Rc<Self>, error: &str) {
        self.toast(error);
        self.refresh().await;
    }

    fn upsert(&self, device: DeviceView) {
        let mut devices = self.shared.devices.borrow().clone();
        match devices.iter_mut().find(|d| d.id == device.id) {
            Some(slot) => *slot = device,
            None => devices.push(device),
        }
        self.set_devices(devices);
    }

    /// A device that is gone while its page is open takes the user back to the home page.
    fn set_devices(&self, devices: Vec<DeviceView>) {
        let left = {
            let mut selected = self.selected.borrow_mut();
            selected.take_if(|id| !devices.iter().any(|d| d.id == *id && home::listed(d)))
        };
        // A page that closes because the receiver no longer lists its device says why.
        let removed = left
            .as_ref()
            .and_then(|id| devices.iter().find(|d| d.id == *id))
            .map(|d| device_title(&d.name, ""));
        self.shared.devices.replace(devices);
        if left.is_some() {
            self.nav.pop_to_page(self.home.page());
        }
        if let Some(name) = removed {
            self.toast(&trf(
                "{name} is no longer on the receiver. Its settings are kept.",
                &[("name", &name)],
            ));
        }
        self.render();
    }

    /// The cards: the devices that are listed, each with the kind a receiver gave it.
    fn render_home(&self) {
        let shown: Vec<DeviceView> = self
            .shared
            .devices
            .borrow()
            .iter()
            .filter(|d| home::listed(d))
            .cloned()
            .collect();
        let kinds = home::kinds_of(
            self.shared
                .receivers
                .borrow()
                .as_deref()
                .unwrap_or_default(),
        );
        self.home.set_devices(&shown, &kinds);
    }

    fn render(&self) {
        self.render_home();
        self.render_device();
        self.panel.refresh();
        if let Some(dialog) = &*self.pair_dialog.borrow() {
            dialog.devices_changed();
        }
    }

    fn open_view(&self) -> Option<DeviceView> {
        self.shared.device(self.selected.borrow().as_deref()?)
    }

    /// The open device's page. With none open it keeps showing the last one, so the page
    /// does not go blank while it slides away.
    fn render_device(&self) {
        let Some(d) = self.open_view() else { return };
        self.keep_profile(&d);
        let app = self.profile.borrow().clone();
        self.panel.follow(&d.id);
        self.device.show(&d);
        self.apps_bar.set(&d.apps, app.as_deref(), !read_only(&d));
        self.buttons.set_device(Some(&d), app.as_deref());
        self.pointer.set_device(Some(&d), app.as_deref());
        self.battery_page.set_device(Some(&d));
        self.show_channels(&d);
        self.show_switching(&d);
    }

    /// A card was clicked: show that device's page.
    fn open_device(&self, id: &str) -> bool {
        if self.shared.device(id).is_none_or(|d| !home::listed(&d)) {
            return false;
        }
        if self.selected.replace(Some(id.to_string())).as_deref() != Some(id) {
            self.settle_pending();
            self.forget_profile();
        }
        self.render_device();
        if self.nav.visible_page().as_ref() != Some(&self.device.page) {
            self.nav.push(&self.device.page);
        }
        true
    }

    /// A control was selected on the Buttons page: opens its panel. False when it has none, or
    /// the device cannot take settings now (the controls are insensitive then too).
    fn open_panel(&self, control: ControlRef, kind: Kind) -> bool {
        let Some(view) = self.open_view() else {
            return false;
        };
        if read_only(&view) {
            return false;
        }
        let label = control_label(&view, control);
        match (control, kind) {
            (ControlRef::Cid(cid), Kind::Gestures) => {
                self.panel.open_gestures(&view, &label, cid);
            }
            (ControlRef::Cid(cid), _) => self.panel.open_button(&view, &label, cid),
            (ControlRef::ThumbWheel, _) if has_thumb_wheel(&view) => {
                self.panel.open_thumb(&view, &label);
            }
            _ => return false,
        }
        true
    }

    /// The Pointer page asked to edit one thumb wheel side: Buttons shows it in its panel.
    fn edit_thumb_side(&self, side: Side) {
        let Some(view) = self.open_view() else {
            return;
        };
        if read_only(&view) || !has_thumb_wheel(&view) {
            return;
        }
        self.device.pages.set_visible_child_name("keys");
        let label = control_label(&view, ControlRef::ThumbWheel);
        self.buttons.select(ControlRef::ThumbWheel);
        self.panel.open_thumb_side(&view, &label, side);
        self.buttons.show_panel(true);
    }
}

fn has_thumb_wheel(view: &DeviceView) -> bool {
    view.caps.as_ref().is_some_and(|c| c.thumb_wheel)
}

/// The descriptor's name for a control, or a generic one.
fn control_label(view: &DeviceView, control: ControlRef) -> String {
    let rows = build_rows(view, descriptor_for(&view.name).as_deref());
    rows.into_iter()
        .find(|r| r.control == control)
        .map_or_else(|| tr("Button").to_string(), |r| r.label)
}

fn pointer_callbacks(me: &Weak<Ui>) -> pointer::Callbacks {
    let (send, edit, same, side) = (me.clone(), me.clone(), me.clone(), me.clone());
    pointer::Callbacks {
        on_send: Box::new(move |id, app, overlay| {
            if let Some(ui) = send.upgrade() {
                ui.shared
                    .enqueue(&id, scoped(app, edits::settings(overlay)));
            }
        }),
        on_edit: Box::new(move |id, app, e| {
            if let Some(ui) = edit.upgrade() {
                ui.shared.enqueue(&id, scoped(app, e));
            }
        }),
        on_inherit: Box::new(move |id, app, fields| {
            if let Some(ui) = same.upgrade() {
                ui.shared.enqueue(&id, reset_fields(app, fields));
            }
        }),
        on_edit_side: Box::new(move |s| {
            if let Some(ui) = side.upgrade() {
                ui.edit_thumb_side(s);
            }
        }),
    }
}

fn buttons_callbacks(me: &Weak<Ui>) -> Callbacks {
    let (open, close, pointer, reset) = (me.clone(), me.clone(), me.clone(), me.clone());
    let escape = me.clone();
    Callbacks {
        on_open_panel: Box::new(move |control, kind| {
            open.upgrade()
                .is_some_and(|ui| ui.open_panel(control, kind))
        }),
        on_close_panel: Box::new(move || {
            if let Some(ui) = close.upgrade() {
                ui.panel.close(true);
            }
        }),
        on_open_pointer: Box::new(move || {
            if let Some(ui) = pointer.upgrade() {
                ui.device.pages.set_visible_child_name("pointer");
            }
        }),
        on_reset: Box::new(move |id, edit| {
            if let Some(ui) = reset.upgrade() {
                ui.shared.enqueue(&id, edit);
            }
        }),
        on_escape: Box::new(move || escape.upgrade().is_some_and(|ui| ui.panel.escape())),
    }
}

/// What the panel needs from the window: the daemon's view, and the line of edits.
fn panel_host(me: &Weak<Ui>, shared: &Rc<Shared>) -> Host {
    let [view, edit, busy, toast] = std::array::from_fn(|_| shared.clone());
    let (pointer, closed) = (me.clone(), me.clone());
    Host {
        view: Box::new(move |id| view.device(id)),
        edit: Box::new(move |id, e| edit.enqueue(id, e)),
        busy: Box::new(move || busy.edits.borrow().busy()),
        toast: Box::new(move |text| toast.toast(text)),
        open_pointer: Box::new(move || {
            if let Some(ui) = pointer.upgrade() {
                ui.device.pages.set_visible_child_name("pointer");
            }
        }),
        closed: Box::new(move || {
            if let Some(ui) = closed.upgrade() {
                ui.buttons.clear_selection();
                ui.buttons.show_panel(false);
            }
        }),
    }
}
