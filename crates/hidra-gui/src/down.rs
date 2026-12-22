//! The "Service not running" page: a button that starts the service, no command to type.

use adw::prelude::*;
use hidra_config::lang::{Text, txt};
use std::cell::Cell;

const SPACING: i32 = 12;
const START_LABEL: Text = txt("Start Hidra");
const STARTING: Text = txt("Starting…");
pub const NOT_ACTIVE: Text = txt("Service not running");
pub const NOT_RUNNING: Text = txt("The Hidra service is not running. Start it to use Hidra.");
/// The session bus cannot be reached, so nothing is known of the service.
pub const NOT_CONNECTED: Text = txt("Connection failed");
pub const NO_BUS: Text = txt("Hidra cannot connect to the system. Log out and log in again.");

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Idle,
    Starting,
    /// A start did not work; the note says why. Stays until the user tries again or the
    /// service appears, even if the service comes and goes meanwhile.
    Failed,
}

pub struct DownPage {
    view: adw::ToolbarView,
    page: adw::StatusPage,
    start: gtk::Button,
    spinner: gtk::Spinner,
    note: gtk::Label,
    phase: Cell<Phase>,
}

impl DownPage {
    /// `on_start` runs when the button is clicked.
    pub fn new(on_start: impl Fn() + 'static, menu: &gtk::MenuButton) -> DownPage {
        let start = gtk::Button::builder()
            .label(START_LABEL.tr())
            .css_classes(["suggested-action", "pill"])
            .halign(gtk::Align::Center)
            .build();
        start.connect_clicked(move |_| on_start());
        let spinner = gtk::Spinner::builder().halign(gtk::Align::Center).build();
        let note = gtk::Label::builder()
            .wrap(true)
            .justify(gtk::Justification::Center)
            .build();
        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(SPACING)
            .build();
        for w in [
            start.upcast_ref::<gtk::Widget>(),
            spinner.upcast_ref(),
            note.upcast_ref(),
        ] {
            body.append(w);
        }
        let page = adw::StatusPage::builder()
            .icon_name("system-run-symbolic")
            .child(&body)
            .build();
        let view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        header.pack_end(menu);
        view.add_top_bar(&header);
        view.set_content(Some(&page));
        let down = DownPage {
            view,
            page,
            start,
            spinner,
            note,
            phase: Cell::new(Phase::Idle),
        };
        down.show_phase(Phase::Idle, "");
        down
    }

    pub fn widget(&self) -> &adw::ToolbarView {
        &self.view
    }

    /// The page for a service that is not there. A start under way, or one that failed,
    /// keeps its spinner or note.
    pub fn show(&self, title: &str, text: &str, can_start: bool) {
        self.page.set_title(title);
        self.page.set_description(Some(text));
        self.start.set_visible(can_start);
        if self.phase.get() == Phase::Idle {
            self.show_phase(Phase::Idle, "");
        }
    }

    pub fn starting(&self) {
        self.show_phase(Phase::Starting, STARTING.tr());
    }

    pub fn failed(&self, note: &str) {
        self.show_phase(Phase::Failed, note);
    }

    /// The service is there: the next time the page shows, it is a fresh one.
    pub fn reset(&self) {
        self.show_phase(Phase::Idle, "");
    }

    fn show_phase(&self, phase: Phase, note: &str) {
        self.phase.set(phase);
        let busy = phase == Phase::Starting;
        self.start.set_sensitive(!busy);
        self.spinner.set_spinning(busy);
        self.spinner.set_visible(busy);
        self.note.set_label(note);
        self.note.set_visible(!note.is_empty());
        self.note.set_css_classes(if phase == Phase::Failed {
            &["error"]
        } else {
            &["dim-label"]
        });
    }
}
