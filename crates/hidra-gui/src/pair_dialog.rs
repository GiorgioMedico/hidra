//! The dialog that adds a device to a Logi Bolt receiver. It follows the service's one pairing
//! session (`GetPairing` and `PairingChanged`) and shows a page for each state. The mouse
//! being added cannot click here, and nothing on the screen times out: the service ends the
//! session, and the dialog shows how.

use crate::client::{Client, Refusal, Why};
use crate::receiver_dialog::{device_title, free_places, kind_icon, kind_label};
use adw::glib;
use adw::prelude::*;
use futures_util::{FutureExt, StreamExt};
use hidra_config::lang::{Text, tr, txt};
use hidra_config::{
    FAIL_FAILED, FAIL_FULL, FAIL_GONE, FAIL_NO_RECEIVER, FAIL_TIMEOUT, FoundView, PairingView,
    ReceiverView,
};
use pages::{Act, Action, DoneInfo};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::pin;
use std::rc::{Rc, Weak};
use std::time::Duration;

mod pages;

/// How often `StartPairing` is tried again while the service says `busy` (a session that was
/// just cancelled takes a moment to end on the receiver), and how long between tries.
pub const BUSY_TRIES: u32 = 12;
pub const BUSY_WAIT: Duration = Duration::from_millis(400);
/// More digits than a passkey has are not drawn.
const DIGITS_MAX: usize = 12;

const LEFT: Text = txt("Left click");
const RIGHT: Text = txt("Right click");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Click {
    Left,
    Right,
}

impl Click {
    pub fn word(self) -> &'static str {
        match self {
            Click::Left => LEFT.tr(),
            Click::Right => RIGHT.tr(),
        }
    }
}

/// A receiver the device can be added to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub receiver: String,
    /// As the heading of the receiver's group says: counted from 1 among all receivers.
    pub number: usize,
    pub free: u8,
}

/// Where the new device goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    NoReceiver,
    Full,
    One(String),
    /// Several receivers have a free place: the user chooses.
    Choose(Vec<Place>),
}

pub fn plan(receivers: &[ReceiverView]) -> Plan {
    let mut open: Vec<Place> = receivers
        .iter()
        .enumerate()
        .map(|(i, r)| Place {
            receiver: r.id.clone(),
            number: i + 1,
            free: free_places(r),
        })
        .filter(|p| p.free > 0)
        .collect();
    match (receivers.is_empty(), open.len()) {
        (true, _) => Plan::NoReceiver,
        (false, 0) => Plan::Full,
        (false, 1) => Plan::One(open.remove(0).receiver),
        _ => Plan::Choose(open),
    }
}

/// Why a session ended without a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Timeout,
    Failed,
    Gone,
    /// The session is over and nothing says how: the service was asked to cancel it, or lost it.
    Ended,
    /// A session is under way somewhere else.
    Busy,
    /// A reason this version does not know.
    Other,
    /// The search for devices could not start.
    NoSearch,
}

impl Reason {
    pub fn text(self) -> &'static str {
        match self {
            Reason::Timeout => tr(
                "No device was found. Check that it is in pairing mode and close to the receiver, then try again.",
            ),
            Reason::Failed => tr(
                "The device could not be connected. If it asked for a code, check that it was entered correctly, then try again.",
            ),
            Reason::Gone => {
                tr("The receiver was unplugged or Hidra stopped before the device was added.")
            }
            Reason::Ended => tr("Adding the device was stopped."),
            Reason::Busy => tr("A search for devices is still open. Try again in a moment."),
            Reason::Other => tr("The device could not be added."),
            Reason::NoSearch => tr(
                "Hidra could not start the search for devices. Check that the receiver is plugged in, then try again.",
            ),
        }
    }
}

fn reason(code: &str) -> Page {
    match code {
        FAIL_TIMEOUT => Page::Failed(Reason::Timeout),
        FAIL_FAILED => Page::Failed(Reason::Failed),
        FAIL_GONE => Page::Failed(Reason::Gone),
        FAIL_FULL => Page::Full,
        FAIL_NO_RECEIVER => Page::NoReceiver,
        _ => Page::Failed(Reason::Other),
    }
}

/// The page for a `StartPairing` the service refused.
pub fn refusal_page(r: &Refusal) -> Page {
    match r.why {
        Why::Full => Page::Full,
        Why::Busy => Page::Failed(Reason::Busy),
        Why::Unknown => Page::NoReceiver,
        Why::Gone => Page::Lost,
        Why::Io => Page::Problem(tr("The receiver did not answer. Try again.").to_string()),
        Why::Invalid | Why::Other => Page::Problem(r.text.clone()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundRow {
    pub key: u16,
    pub title: String,
    pub subtitle: String,
    pub icon: &'static str,
    pub kind: String,
}

/// What to tell the user when `ChooseDevice` was refused. The session shows the rest.
pub fn refused_connect(r: &Refusal) -> String {
    match r.why {
        // The service answers Invalid("unknown device") for a key that has left the list.
        Why::Unknown | Why::Invalid => tr("That device is no longer in the list.").to_string(),
        Why::Io => tr("The receiver did not answer. Try again.").to_string(),
        Why::Gone => r.text.clone(),
        Why::Busy | Why::Full | Why::Other => {
            tr("It could not be connected now. Try again.").to_string()
        }
    }
}

/// What the dialog shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    Starting,
    NoReceiver,
    Full,
    Choose(Vec<Place>),
    Searching(Vec<FoundRow>),
    Connecting(String),
    /// A mouse: click these in order, then both buttons. `marked` have been reported.
    Clicks {
        name: String,
        clicks: Vec<Click>,
        marked: usize,
    },
    /// A keyboard: type these, then Enter.
    Digits {
        name: String,
        digits: String,
    },
    Done {
        id: String,
        name: String,
    },
    Failed(Reason),
    /// The service went away.
    Lost,
    /// A session of a newer service than this app knows.
    Outdated,
    /// A call failed: the words for it.
    Problem(String),
}

impl Page {
    /// The name of the page in the dialog's stack: pages of one kind replace each other.
    pub fn kind(&self) -> &'static str {
        match self {
            Page::Starting => "starting",
            Page::NoReceiver => "no-receiver",
            Page::Full => "full",
            Page::Choose(_) => "choose",
            Page::Searching(_) => "searching",
            Page::Connecting(_) => "connecting",
            Page::Clicks { .. } => "clicks",
            Page::Digits { .. } => "digits",
            Page::Done { .. } => "done",
            Page::Failed(_) => "failed",
            Page::Lost => "lost",
            Page::Outdated => "outdated",
            Page::Problem(_) => "problem",
        }
    }
}

/// A failure of a search that never got going (nothing started or listed yet) is the search's;
/// once a device was listed, or the failure was already shown as the search's, it stays so.
pub fn refine(before: Option<&Page>, page: Page) -> Page {
    let never_started = match before {
        None | Some(Page::Starting | Page::Failed(Reason::NoSearch)) => true,
        Some(Page::Searching(rows)) => rows.is_empty(),
        Some(_) => false,
    };
    match page {
        Page::Failed(Reason::Failed) if never_started => Page::Failed(Reason::NoSearch),
        other => other,
    }
}

/// The page for what `GetPairing` said. `Idle` is a session that is over: the dialog is only
/// open to follow one, so it is never "nothing to show".
pub fn page_for(view: &PairingView) -> Page {
    match view {
        PairingView::Idle => Page::Failed(Reason::Ended),
        PairingView::Searching { found } => Page::Searching(found.iter().map(found_row).collect()),
        PairingView::Connecting { name } => Page::Connecting(name.clone()),
        PairingView::Passkey {
            name,
            digits: Some(digits),
            ..
        } => Page::Digits {
            name: name.clone(),
            digits: digits.chars().take(DIGITS_MAX).collect(),
        },
        PairingView::Passkey {
            name,
            clicks,
            pressed,
            ..
        } => {
            let clicks = clicks_from(clicks);
            Page::Clicks {
                name: name.clone(),
                marked: marked(*pressed, clicks.len()),
                clicks,
            }
        }
        PairingView::Done { id, name } => Page::Done {
            id: id.clone(),
            name: name.clone(),
        },
        PairingView::Failed { reason: code } => reason(code),
        PairingView::Unknown => Page::Outdated,
    }
}

fn found_row(f: &FoundView) -> FoundRow {
    let named = !f.name.trim().is_empty();
    FoundRow {
        key: f.key,
        title: device_title(&f.name, &f.kind),
        subtitle: if named {
            kind_label(&f.kind).to_string()
        } else {
            String::new()
        },
        icon: kind_icon(&f.kind),
        kind: f.kind.clone(),
    }
}

/// The clicks of a passkey; a word this version does not know is left out.
fn clicks_from(words: &[String]) -> Vec<Click> {
    let click = |w: &String| match w.as_str() {
        "left" => Some(Click::Left),
        "right" => Some(Click::Right),
        _ => None,
    };
    words.iter().filter_map(click).collect()
}

/// "Left, right, right": what a screen reader says for the arrows.
pub fn sequence_words(clicks: &[Click]) -> String {
    let words: Vec<&str> = clicks.iter().map(|c| c.word()).collect();
    words.join(", ")
}

/// "4, 8, 1": one digit at a time.
pub fn digits_words(digits: &str) -> String {
    let each: Vec<String> = digits.chars().map(String::from).collect();
    each.join(", ")
}

/// What the "done" page says: whether the service lists the device online with what it could
/// read from it, and whether the wait for that is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ready,
    GettingReady,
    /// The wait is over and the device is still not set up: it may only be slow.
    Slow,
    /// Set up, but Hidra has no description of it: it works, and there is nothing to show.
    Unsupported,
}

impl Outcome {
    pub fn of(set_up: bool, described: bool, waited: bool) -> Outcome {
        match (set_up, described, waited) {
            (true, true, _) => Outcome::Ready,
            // Set up, as a keyboard is by its caps, but there is no page for it.
            (true, false, _) => Outcome::Unsupported,
            (false, _, false) => Outcome::GettingReady,
            (false, _, true) => Outcome::Slow,
        }
    }

    pub fn text(self) -> &'static str {
        match self {
            Outcome::Ready => tr("It is ready to use."),
            Outcome::GettingReady => tr("Hidra is getting it ready…"),
            Outcome::Slow => {
                tr("It works with this computer. Hidra has not finished getting it ready.")
            }
            Outcome::Unsupported => {
                tr("It works with this computer, but Hidra cannot set it up yet.")
            }
        }
    }

    /// `Open` only when there is a page to open.
    pub fn button(self) -> &'static str {
        match self {
            Outcome::Ready => tr("Open"),
            Outcome::GettingReady | Outcome::Slow | Outcome::Unsupported => tr("Done"),
        }
    }
}

/// How many arrows to mark as pressed. What the receiver counts is not known for sure, so it
/// only marks: it never says that something went wrong or that the sequence is over.
pub fn marked(pressed: u32, len: usize) -> usize {
    usize::try_from(pressed).map_or(len, |p| p.min(len))
}

const TITLE: Text = txt("Add a device");
const OLD_SERVICE: Text =
    txt("This version of the Hidra service cannot add devices. Update Hidra.");
const DIALOG_WIDTH: i32 = 480;
const DIALOG_HEIGHT: i32 = 600;
/// How long the last page waits for the device list to show the new device ready.
const READY_WAIT: Duration = Duration::from_secs(15);
const FADE_MS: u32 = 150;

/// What the device list has for a unit id.
pub struct Listed {
    pub name: String,
    /// Online, and the service has read what it can do.
    pub set_up: bool,
    /// Hidra has a description of the device (buttons, picture): a page to open.
    pub described: bool,
    /// The receiver's word for its kind; empty when it has none.
    pub kind: String,
}

/// Asks the device list about a unit id.
type ListedOf = Box<dyn Fn(&str) -> Option<Listed>>;

/// What the dialog needs from the window.
pub struct Host {
    pub client: Client,
    /// Whether the service is on the bus: calling one that left would start it again.
    pub service_present: Box<dyn Fn() -> bool>,
    /// What the device list has for a unit id, when it lists the device.
    pub listed: ListedOf,
    /// Opens the device's page; false when there is none to open.
    pub open_device: Box<dyn Fn(&str) -> bool>,
    pub show_receivers: Box<dyn Fn()>,
    /// The dialog went away.
    pub on_closed: Box<dyn Fn()>,
}

pub struct PairDialog {
    dialog: adw::Dialog,
    stack: gtk::Stack,
    search: pages::Search,
    host: Host,
    shown: RefCell<Option<Page>>,
    /// A session may be open: closing the dialog ends it.
    session: Cell<bool>,
    task: RefCell<Option<glib::JoinHandle<()>>>,
    /// The kind of the device that was chosen, for the last page.
    kind: RefCell<String>,
    /// The last page has waited for the device to become ready, to no avail.
    waited: Cell<bool>,
    wait_timer: RefCell<Option<glib::SourceId>>,
    /// What the last page was drawn from.
    done: RefCell<Option<DoneInfo>>,
    me: Weak<PairDialog>,
}

impl PairDialog {
    pub fn new(host: Host) -> Rc<PairDialog> {
        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(FADE_MS)
            .vexpand(true)
            .build();
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        view.set_content(Some(&stack));
        let dialog = adw::Dialog::builder()
            .title(TITLE.tr())
            .content_width(DIALOG_WIDTH)
            .content_height(DIALOG_HEIGHT)
            .child(&view)
            .build();
        let me = Rc::new_cyclic(|me| PairDialog {
            dialog,
            stack,
            search: pages::Search::new(),
            host,
            shown: RefCell::new(None),
            session: Cell::new(false),
            task: RefCell::new(None),
            kind: RefCell::default(),
            waited: Cell::new(false),
            wait_timer: RefCell::new(None),
            done: RefCell::new(None),
            me: me.clone(),
        });
        let closed = Rc::downgrade(&me);
        me.dialog.connect_closed(move |_| {
            if let Some(me) = closed.upgrade() {
                me.closed();
            }
        });
        me
    }

    /// Opens the dialog over `parent` and starts looking for devices.
    pub fn present(self: &Rc<Self>, parent: &impl IsA<gtk::Widget>) {
        self.dialog.present(Some(parent));
        self.restart();
    }

    fn restart(self: &Rc<Self>) {
        let me = self.clone();
        self.spawn(async move { me.run().await });
    }

    /// One task at a time: it follows the session.
    fn spawn(&self, task: impl Future<Output = ()> + 'static) {
        let task = glib::spawn_future_local(task);
        if let Some(old) = self.task.replace(Some(task)) {
            old.abort();
        }
    }

    fn act(&self) -> Act {
        let me = self.me.clone();
        Rc::new(move |action| {
            if let Some(me) = me.upgrade() {
                me.on_action(action);
            }
        })
    }

    fn on_action(self: &Rc<Self>, action: Action) {
        match action {
            Action::TryAgain => self.restart(),
            Action::Begin(receiver) => {
                let me = self.clone();
                self.spawn(async move { me.begin(&receiver).await });
            }
            Action::Connect(key) => self.connect(key),
            Action::Finish { id, open } => {
                // Open never does nothing: with no page to open, the dialog stays and says so.
                if !open || (self.host.open_device)(&id) {
                    self.dialog.force_close();
                } else {
                    self.redraw_done();
                }
            }
            Action::ShowReceivers => {
                self.dialog.force_close();
                (self.host.show_receivers)();
            }
        }
    }

    /// `Connect` on a found device. The session shows what came of it; a refusal is a line.
    fn connect(self: &Rc<Self>, key: u16) {
        if let Some(Page::Searching(rows)) = &*self.shown.borrow() {
            let kind = rows.iter().find(|r| r.key == key).map(|r| r.kind.clone());
            self.kind.replace(kind.unwrap_or_default());
        }
        self.search.set_note(None);
        let (client, me) = (self.host.client.clone(), Rc::downgrade(self));
        glib::spawn_future_local(async move {
            if let Err(r) = client.choose_device(key).await {
                eprintln!("hidra: ChooseDevice: {}", r.text);
                if let Some(me) = me.upgrade() {
                    me.search.set_note(Some(&refused_connect(&r)));
                }
            }
        });
    }

    /// Which receiver, then the session.
    async fn run(self: Rc<Self>) {
        self.show(Page::Starting);
        if !(self.host.service_present)() {
            return self.show(Page::Lost);
        }
        let receivers = match self.host.client.receivers().await {
            Ok(Some(list)) => list,
            Ok(None) => return self.show(Page::Problem(OLD_SERVICE.tr().to_string())),
            Err(e) => return self.show(Page::Problem(e)),
        };
        match plan(&receivers) {
            Plan::NoReceiver => self.show(Page::NoReceiver),
            Plan::Full => self.show(Page::Full),
            Plan::Choose(places) => self.show(Page::Choose(places)),
            Plan::One(receiver) => self.begin(&receiver).await,
        }
    }

    /// Ends a session that is open already (another window, an app that crashed), starts a
    /// new one on `receiver` and shows every change of it until the dialog goes.
    async fn begin(self: &Rc<Self>, receiver: &str) {
        self.show(Page::Starting);
        let client = self.host.client.clone();
        // Subscribed before the first read, so no change is missed in between.
        let changes = match client.pairing_changes().await {
            Ok(changes) => changes,
            Err(e) => return self.show(Page::Problem(e)),
        };
        let mut changes = pin!(changes);
        self.session.set(true);
        match client.pairing().await {
            Ok(view) if view.active() => {
                if let Err(e) = client.cancel_pairing().await {
                    return self.show(Page::Problem(e));
                }
            }
            Ok(_) => {}
            Err(e) => return self.show(Page::Problem(e)),
        }
        if let Err(page) = self.start(receiver).await {
            return self.show(page);
        }
        loop {
            match client.pairing().await {
                Ok(PairingView::Unknown) => {
                    // A session this app cannot follow is not left open on the receiver.
                    self.session.set(false);
                    if let Err(e) = client.cancel_pairing().await {
                        eprintln!("hidra: CancelPairing: {e}");
                    }
                    return self.show(Page::Outdated);
                }
                Ok(view) => self.show(page_for(&view)),
                Err(e) => return self.show(Page::Problem(e)),
            }
            if changes.next().await.is_none() {
                return self.show(Page::Lost);
            }
            // One read answers every change that came meanwhile.
            while changes.next().now_or_never().flatten().is_some() {}
        }
    }

    /// `StartPairing`, again while the service says busy: a session that was just cancelled
    /// takes a moment to end on the receiver.
    async fn start(&self, receiver: &str) -> Result<(), Page> {
        let mut tried = 0;
        loop {
            match self.host.client.start_pairing(receiver).await {
                Ok(()) => return Ok(()),
                Err(r) if r.why == Why::Busy && tried < BUSY_TRIES => {
                    tried += 1;
                    glib::timeout_future(BUSY_WAIT).await;
                }
                Err(r) => return Err(refusal_page(&r)),
            }
        }
    }

    fn show(self: &Rc<Self>, page: Page) {
        if self.shown.borrow().as_ref() == Some(&page) {
            return;
        }
        let page = refine(self.shown.borrow().as_ref(), page);
        let before = self.shown.replace(Some(page.clone()));
        let same_kind = before.as_ref().map(Page::kind) == Some(page.kind());
        if self.only_marks_changed(before.as_ref(), &page) {
            return;
        }
        self.watch_ready(&page);
        let act = self.act();
        let focus = if let Page::Searching(rows) = &page {
            if !same_kind {
                self.search.reset();
                self.swap(page.kind(), self.search.root.clone().upcast(), false);
            }
            self.search.update(rows, &act)
        } else {
            let done = self.done_info(&page);
            let built = pages::build(&page, &act, done.as_ref());
            self.done.replace(done);
            self.swap(page.kind(), built.widget, same_kind);
            built.focus
        };
        if let Some(widget) = focus {
            glib::idle_add_local_once(move || {
                widget.grab_focus();
            });
        }
    }

    /// The keys of a passkey page that is shown: only which are pressed changed. The page
    /// stays as it is, with its focus, so a screen reader does not start over at each key.
    fn only_marks_changed(&self, before: Option<&Page>, page: &Page) -> bool {
        let (
            Some(Page::Clicks {
                name: n0,
                clicks: c0,
                ..
            }),
            Page::Clicks {
                name,
                clicks,
                marked,
            },
        ) = (before, page)
        else {
            return false;
        };
        let shown = self.stack.child_by_name(page.kind());
        match shown.filter(|_| n0 == name && c0 == clicks) {
            Some(shown) => {
                pages::set_marks(&shown, *marked);
                true
            }
            None => false,
        }
    }

    /// Puts `widget` in the place of the page of the same kind and shows it. Every page is the
    /// same width at most.
    fn swap(&self, kind: &str, widget: gtk::Widget, at_once: bool) {
        let fade = self.stack.transition_duration();
        if at_once {
            self.stack.set_transition_duration(0);
        }
        if let Some(old) = self.stack.child_by_name(kind) {
            self.stack.remove(&old);
        }
        let clamp = adw::Clamp::builder()
            .maximum_size(pages::CONTENT_WIDTH)
            .tightening_threshold(pages::CONTENT_WIDTH)
            .child(&widget)
            .build();
        self.stack.add_named(&clamp, Some(kind));
        self.stack.set_visible_child_name(kind);
        self.stack.set_transition_duration(fade);
    }

    /// What the last page says: by the device list, which may not have the device ready yet.
    fn done_info(&self, page: &Page) -> Option<DoneInfo> {
        let Page::Done { id, name } = page else {
            return None;
        };
        let listed = (self.host.listed)(id);
        let set_up = listed.as_ref().is_some_and(|l| l.set_up);
        let described = listed.as_ref().is_some_and(|l| l.described);
        let name = listed.as_ref().map_or(name.as_str(), |l| l.name.as_str());
        let kind = listed
            .as_ref()
            .map(|l| l.kind.clone())
            .filter(|k| !k.is_empty())
            .unwrap_or_else(|| self.kind.borrow().clone());
        Some(DoneInfo {
            id: id.clone(),
            title: device_title(name, &kind),
            icon: kind_icon(&kind),
            outcome: Outcome::of(set_up, described, self.waited.get()),
        })
    }

    /// Starts the wait for a new device to become ready when the last page appears, and ends
    /// it when another page takes its place.
    fn watch_ready(self: &Rc<Self>, page: &Page) {
        let done = matches!(page, Page::Done { .. });
        // Drawn again while waiting, or after: the wait goes on, or is over.
        if done && (self.wait_timer.borrow().is_some() || self.waited.get()) {
            return;
        }
        if let Some(timer) = self.wait_timer.take() {
            timer.remove();
        }
        self.waited.set(false);
        if done {
            let me = Rc::downgrade(self);
            let timer = glib::timeout_add_local_once(READY_WAIT, move || {
                if let Some(me) = me.upgrade() {
                    me.wait_timer.take();
                    me.waited.set(true);
                    me.redraw_done();
                }
            });
            self.wait_timer.replace(Some(timer));
        }
    }

    /// The device list changed: the last page may now say "Open".
    pub fn devices_changed(self: &Rc<Self>) {
        let page = self.shown.borrow().clone();
        if let Some(page @ Page::Done { .. }) = &page
            && self.done_info(page) != *self.done.borrow()
        {
            self.redraw_done();
        }
    }

    fn redraw_done(self: &Rc<Self>) {
        let page = self.shown.borrow().clone();
        if let Some(page @ Page::Done { .. }) = page {
            self.shown.replace(None);
            self.show(page);
        }
    }

    /// The service went away while a session may be under way.
    pub fn service_lost(self: &Rc<Self>) {
        let under_way = !matches!(
            self.shown.borrow().as_ref(),
            Some(
                Page::Failed(_)
                    | Page::Done { .. }
                    | Page::NoReceiver
                    | Page::Full
                    | Page::Problem(_)
                    | Page::Outdated
            )
        );
        if under_way {
            self.session.set(false);
            if let Some(task) = self.task.take() {
                task.abort();
            }
            self.show(Page::Lost);
        }
    }

    /// The dialog went away. A session that may be open is cancelled; if the app ends before
    /// that goes out, the service's own deadlines close it.
    fn closed(&self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        if let Some(timer) = self.wait_timer.take() {
            timer.remove();
        }
        if self.session.replace(false) && (self.host.service_present)() {
            let client = self.host.client.clone();
            glib::spawn_future_local(async move {
                if let Err(e) = client.cancel_pairing().await {
                    eprintln!("hidra: CancelPairing: {e}");
                }
            });
        }
        (self.host.on_closed)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidra_config::PairedView;

    fn receiver(id: &str, used: usize) -> ReceiverView {
        let devices = (0..used)
            .map(|i| PairedView {
                slot: i as u8 + 1,
                id: format!("{i}"),
                name: "x".into(),
                kind: "mouse".into(),
                online: true,
            })
            .collect();
        ReceiverView {
            id: id.into(),
            slots: 6,
            devices,
        }
    }

    fn failed(reason: &str) -> PairingView {
        PairingView::Failed {
            reason: reason.into(),
        }
    }

    #[test]
    fn the_receiver_is_asked_only_when_there_is_a_choice() {
        assert_eq!(plan(&[]), Plan::NoReceiver);
        assert_eq!(plan(&[receiver("a", 6)]), Plan::Full);
        assert_eq!(plan(&[receiver("a", 6), receiver("b", 6)]), Plan::Full);
        assert_eq!(plan(&[receiver("a", 0)]), Plan::One("a".into()));
        assert_eq!(
            plan(&[receiver("a", 6), receiver("b", 2)]),
            Plan::One("b".into())
        );
        let both = plan(&[receiver("a", 5), receiver("b", 2)]);
        let place = |r: &str, number, free| Place {
            receiver: r.into(),
            number,
            free,
        };
        assert_eq!(both, Plan::Choose(vec![place("a", 1, 1), place("b", 2, 4)]));
    }

    #[test]
    fn each_state_has_a_page() {
        let found = |name: &str| FoundView {
            key: 4,
            name: name.into(),
            kind: "mouse".into(),
        };
        assert_eq!(page_for(&PairingView::Idle), Page::Failed(Reason::Ended));
        let searching = PairingView::Searching {
            found: vec![found("M"), found("")],
        };
        let Page::Searching(rows) = page_for(&searching) else {
            panic!("a list of devices");
        };
        assert_eq!(rows[0].title, "M");
        assert_eq!(rows[0].subtitle, "Mouse");
        assert_eq!(
            (rows[1].title.as_str(), rows[1].subtitle.as_str()),
            ("Mouse", "")
        );
        assert_eq!(
            page_for(&PairingView::Connecting { name: "M".into() }),
            Page::Connecting("M".into())
        );
        let done = PairingView::Done {
            id: "A".into(),
            name: "M".into(),
        };
        assert_eq!(
            page_for(&done),
            Page::Done {
                id: "A".into(),
                name: "M".into()
            }
        );
    }

    #[test]
    fn a_failure_has_a_reason_and_an_unknown_one_a_generic_page() {
        assert_eq!(
            page_for(&failed(FAIL_TIMEOUT)),
            Page::Failed(Reason::Timeout)
        );
        assert_eq!(page_for(&failed(FAIL_FAILED)), Page::Failed(Reason::Failed));
        assert_eq!(page_for(&failed(FAIL_GONE)), Page::Failed(Reason::Gone));
        assert_eq!(page_for(&failed(FAIL_FULL)), Page::Full);
        assert_eq!(page_for(&failed(FAIL_NO_RECEIVER)), Page::NoReceiver);
        assert_eq!(
            page_for(&failed("from the future")),
            Page::Failed(Reason::Other)
        );
    }

    #[test]
    fn the_passkey_page_follows_the_digits_not_the_kind() {
        let passkey = |digits: Option<&str>, clicks: &[&str], pressed| PairingView::Passkey {
            name: "K".into(),
            digits: digits.map(str::to_string),
            clicks: clicks.iter().map(|c| (*c).to_string()).collect(),
            pressed,
        };
        assert_eq!(
            page_for(&passkey(Some("481592"), &[], 3)),
            Page::Digits {
                name: "K".into(),
                digits: "481592".into()
            }
        );
        assert_eq!(
            page_for(&passkey(None, &["left", "right", "sideways"], 1)),
            Page::Clicks {
                name: "K".into(),
                clicks: vec![Click::Left, Click::Right],
                marked: 1
            }
        );
        // Neither: the page still says something, it does not break.
        assert_eq!(
            page_for(&passkey(None, &[], 0)),
            Page::Clicks {
                name: "K".into(),
                clicks: vec![],
                marked: 0
            }
        );
    }

    #[test]
    fn marks_never_pass_the_arrows_and_never_mean_more_than_marked() {
        assert_eq!(marked(0, 10), 0);
        assert_eq!(marked(4, 10), 4);
        assert_eq!(marked(10, 10), 10);
        assert_eq!(marked(11, 10), 10, "it overshoots");
        assert_eq!(marked(u32::MAX, 10), 10);
        assert_eq!(marked(3, 0), 0);
    }

    #[test]
    fn the_sequence_and_the_digits_are_read_one_by_one() {
        let clicks = [Click::Left, Click::Right, Click::Right];
        assert_eq!(
            sequence_words(&clicks),
            "Left click, Right click, Right click"
        );
        assert_eq!(sequence_words(&[]), "");
        assert_eq!(digits_words("481"), "4, 8, 1");
        hidra_config::lang::with_language("it", || {
            assert_eq!(
                sequence_words(&clicks),
                "Clic sinistro, Clic destro, Clic destro"
            );
        });
    }

    #[test]
    fn a_long_passkey_does_not_break_the_page() {
        let view = PairingView::Passkey {
            name: "K".into(),
            digits: Some("1".repeat(500)),
            clicks: vec![],
            pressed: 0,
        };
        let Page::Digits { digits, .. } = page_for(&view) else {
            panic!("digits");
        };
        assert_eq!(digits.len(), DIGITS_MAX);
    }

    #[test]
    fn done_opens_a_page_only_when_the_device_is_ready_and_described() {
        // (set up, described, waited)
        assert_eq!(Outcome::of(true, true, false), Outcome::Ready);
        assert_eq!(Outcome::of(true, true, true), Outcome::Ready);
        // Set up but nothing to show for it (a keyboard): said at once, no Open.
        assert_eq!(Outcome::of(true, false, false), Outcome::Unsupported);
        assert_eq!(Outcome::of(true, false, true), Outcome::Unsupported);
        // Not set up yet: wait, and when the wait is over say only that it is not done.
        assert_eq!(Outcome::of(false, true, false), Outcome::GettingReady);
        assert_eq!(Outcome::of(false, false, false), Outcome::GettingReady);
        assert_eq!(Outcome::of(false, true, true), Outcome::Slow);
        assert_eq!(Outcome::of(false, false, true), Outcome::Slow);
        assert_eq!(Outcome::Ready.button(), "Open");
        for other in [Outcome::GettingReady, Outcome::Slow, Outcome::Unsupported] {
            assert_eq!(other.button(), "Done", "{other:?}");
        }
        assert_eq!(Outcome::Ready.text(), "It is ready to use.");
        assert_eq!(Outcome::GettingReady.text(), "Hidra is getting it ready…");
        assert!(Outcome::Unsupported.text().contains("cannot set it up yet"));
        assert!(!Outcome::Slow.text().contains("cannot set it up"));
    }

    #[test]
    fn a_search_that_could_not_start_does_not_ask_about_a_code() {
        let failed = Page::Failed(Reason::Failed);
        let searching = Page::Searching(vec![]);
        let connecting = Page::Connecting("M".into());
        for before in [Some(&Page::Starting), Some(&searching), None] {
            assert_eq!(
                refine(before, failed.clone()),
                Page::Failed(Reason::NoSearch),
                "{before:?}"
            );
        }
        for before in [
            &connecting,
            &Page::Digits {
                name: "K".into(),
                digits: "1".into(),
            },
        ] {
            assert_eq!(refine(Some(before), failed.clone()), failed);
        }
        // Read again, it is the same failure; a search that got going, or a pair that was
        // refused after a device was listed, is a device's failure.
        let no_search = Page::Failed(Reason::NoSearch);
        assert_eq!(refine(Some(&no_search), failed.clone()), no_search);
        let listed = Page::Searching(vec![FoundRow {
            key: 1,
            title: "M".into(),
            subtitle: String::new(),
            icon: "",
            kind: "mouse".into(),
        }]);
        assert_eq!(refine(Some(&listed), failed.clone()), failed);
        // Other reasons and other pages are as they were.
        let timeout = Page::Failed(Reason::Timeout);
        assert_eq!(refine(Some(&searching), timeout.clone()), timeout);
        assert_eq!(refine(Some(&searching), Page::Lost), Page::Lost);
        assert!(!Reason::NoSearch.text().contains("code"));
        assert!(Reason::Failed.text().contains("code"));
    }

    #[test]
    fn a_state_of_a_newer_service_has_a_page_of_its_own() {
        assert_eq!(page_for(&PairingView::Unknown), Page::Outdated);
        assert_eq!(Page::Outdated.kind(), "outdated");
    }

    #[test]
    fn a_refused_connect_says_something_a_user_can_use() {
        let refused = |why| Refusal {
            why,
            said: String::new(),
            text: "plain".into(),
        };
        assert!(refused_connect(&refused(Why::Unknown)).contains("no longer in the list"));
        assert!(refused_connect(&refused(Why::Io)).contains("did not answer"));
        assert!(refused_connect(&refused(Why::Invalid)).contains("no longer in the list"));
        assert!(refused_connect(&refused(Why::Other)).contains("could not be connected"));
        assert_eq!(refused_connect(&refused(Why::Gone)), "plain");
    }

    #[test]
    fn a_session_that_is_still_closing_is_not_called_another_device() {
        assert!(!Reason::Busy.text().contains("Another device"));
        assert!(Reason::Busy.text().contains("still open"));
    }

    #[test]
    fn a_refused_start_has_its_own_page() {
        let refused = |why| Refusal {
            why,
            said: String::new(),
            text: "plain".into(),
        };
        assert_eq!(refusal_page(&refused(Why::Full)), Page::Full);
        assert_eq!(
            refusal_page(&refused(Why::Busy)),
            Page::Failed(Reason::Busy)
        );
        assert_eq!(refusal_page(&refused(Why::Unknown)), Page::NoReceiver);
        assert_eq!(refusal_page(&refused(Why::Gone)), Page::Lost);
        assert_eq!(
            refusal_page(&refused(Why::Io)),
            Page::Problem("The receiver did not answer. Try again.".into())
        );
        assert_eq!(
            refusal_page(&refused(Why::Other)),
            Page::Problem("plain".into())
        );
    }
}
