//! The dialog that adds a device to a Logi Bolt receiver. It follows the service's one pairing
//! session (`GetPairing` and `PairingChanged`) and shows a page for each state. The mouse
//! being added cannot click here, and nothing on the screen times out: the service ends the
//! session, and the dialog shows how.

use crate::buttons::descriptor_for;
use crate::client::{CALL_TIMEOUT, Client, Refusal, Why, answered_within};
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

const LEFT: Text = txt("Left");
const RIGHT: Text = txt("Right");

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
            Reason::Busy => {
                tr("Another device is being added. Wait until that is over, then try again.")
            }
            Reason::Other => tr("The device could not be added."),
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
        Why::Invalid | Why::Io | Why::Other => Page::Problem(r.text.clone()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundRow {
    pub key: u16,
    pub title: String,
    pub subtitle: String,
    pub icon: &'static str,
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
    /// A call failed: the words for it.
    Problem(String),
}

/// The page for what `GetPairing` said. `Idle` is a session that is over: the dialog is only
/// open to follow one, so it is never "nothing to show".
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
            Page::Problem(_) => "problem",
        }
    }
}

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

/// What the "done" page says, by whether Hidra can set the device up and whether the service
/// lists it yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ready,
    GettingReady,
    Unsupported,
}

impl Outcome {
    pub fn of(supported: bool, listed: bool) -> Outcome {
        match (supported, listed) {
            (false, _) => Outcome::Unsupported,
            (true, false) => Outcome::GettingReady,
            (true, true) => Outcome::Ready,
        }
    }

    pub fn text(self) -> &'static str {
        match self {
            Outcome::Ready => tr("It is ready to use."),
            Outcome::GettingReady => tr("Hidra is getting it ready…"),
            Outcome::Unsupported => {
                tr("It works with this computer, but Hidra cannot set it up yet.")
            }
        }
    }

    /// `Open` only when there is a page to open.
    pub fn button(self) -> &'static str {
        match self {
            Outcome::Ready => tr("Open"),
            Outcome::GettingReady | Outcome::Unsupported => tr("Done"),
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
const DIALOG_HEIGHT: i32 = 560;
const FADE_MS: u32 = 150;
/// A cancel on the way out of the app waits this long for the service.
const QUIT_WAIT: Duration = Duration::from_secs(1);

/// Asks the device list for the name of a unit id.
type NameOf = Box<dyn Fn(&str) -> Option<String>>;

/// What the dialog needs from the window.
pub struct Host {
    pub client: Client,
    /// Whether the service is on the bus: calling one that left would start it again.
    pub service_present: Box<dyn Fn() -> bool>,
    /// The name the device list has for a unit id, when it lists the device.
    pub listed: NameOf,
    pub open_device: Box<dyn Fn(&str)>,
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
            Action::Connect(key) => {
                let client = self.host.client.clone();
                glib::spawn_future_local(async move {
                    // The session shows what came of it; a refusal is only for the log.
                    if let Err(r) = client.choose_device(key).await {
                        eprintln!("hidra: ChooseDevice: {}", r.text);
                    }
                });
            }
            Action::Finish { id, open } => {
                self.dialog.force_close();
                if open {
                    (self.host.open_device)(&id);
                }
            }
            Action::ShowReceivers => {
                self.dialog.force_close();
                (self.host.show_receivers)();
            }
        }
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
        let before = self.shown.replace(Some(page.clone()));
        let same_kind = before.as_ref().map(Page::kind) == Some(page.kind());
        let act = self.act();
        let focus = if let Page::Searching(rows) = &page {
            if !same_kind {
                self.search.reset();
                self.swap(page.kind(), self.search.root.clone().upcast(), false);
            }
            self.search.update(rows, &act)
        } else {
            let built = pages::build(&page, &act, self.done_info(&page).as_ref());
            self.swap(page.kind(), built.widget, same_kind);
            built.focus
        };
        if let Some(widget) = focus {
            glib::idle_add_local_once(move || {
                widget.grab_focus();
            });
        }
    }

    /// Puts `widget` in the place of the page of the same kind and shows it.
    fn swap(&self, kind: &str, widget: gtk::Widget, at_once: bool) {
        let fade = self.stack.transition_duration();
        if at_once {
            self.stack.set_transition_duration(0);
        }
        if let Some(old) = self.stack.child_by_name(kind) {
            self.stack.remove(&old);
        }
        self.stack.add_named(&widget, Some(kind));
        self.stack.set_visible_child_name(kind);
        self.stack.set_transition_duration(fade);
    }

    /// What the last page says: by the device list, which may not have the device yet.
    fn done_info(&self, page: &Page) -> Option<DoneInfo> {
        let Page::Done { id, name } = page else {
            return None;
        };
        let listed = (self.host.listed)(id);
        let name = listed.clone().unwrap_or_else(|| name.clone());
        let supported = descriptor_for(&name).is_some();
        Some(DoneInfo {
            id: id.clone(),
            title: device_title(&name, ""),
            outcome: Outcome::of(supported, listed.is_some()),
        })
    }

    /// The device list changed: the last page may now say "Open".
    pub fn devices_changed(self: &Rc<Self>) {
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

    fn closed(&self) {
        if let Some(task) = self.task.take() {
            task.abort();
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

    /// The window is closing with the dialog open: the cancel goes out before the app ends.
    pub fn cancel_now(&self) {
        if self.session.replace(false) && (self.host.service_present)() {
            let cancel = answered_within(
                QUIT_WAIT.min(CALL_TIMEOUT),
                self.host.client.cancel_pairing(),
            );
            if let Err(e) = glib::MainContext::default().block_on(cancel) {
                eprintln!("hidra: CancelPairing: {e}");
            }
        }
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
        assert_eq!(sequence_words(&clicks), "Left, Right, Right");
        assert_eq!(sequence_words(&[]), "");
        assert_eq!(digits_words("481"), "4, 8, 1");
        hidra_config::lang::with_language("it", || {
            assert_eq!(sequence_words(&clicks), "Sinistra, Destra, Destra");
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
    fn done_opens_a_page_only_when_there_is_one() {
        assert_eq!(Outcome::of(true, true), Outcome::Ready);
        assert_eq!(Outcome::of(true, false), Outcome::GettingReady);
        assert_eq!(Outcome::of(false, true), Outcome::Unsupported);
        assert_eq!(Outcome::of(false, false), Outcome::Unsupported);
        assert_eq!(Outcome::Ready.button(), "Open");
        assert_eq!(Outcome::GettingReady.button(), "Done");
        assert_eq!(Outcome::Unsupported.button(), "Done");
        assert!(Outcome::Unsupported.text().contains("cannot set it up yet"));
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
            Page::Problem("plain".into())
        );
    }
}
