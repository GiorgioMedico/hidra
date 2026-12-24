//! Reading the device list: which page the window shows meanwhile, and when a failed read
//! is tried again.

use super::Ui;
use crate::down;
use crate::messages::problems_text;
use adw::glib;
use adw::prelude::*;
use hidra_config::lang::{Text, txt};
use hidra_config::{DeviceView, PROBLEM_RECEIVER, retry_delay};
use std::rc::Rc;
use std::time::Duration;

const LOADING: Text = txt("Loading…");
/// How often a shown problem is looked at again: quitting Solaar tells the service nothing.
const PROBLEM_RECHECK: Duration = Duration::from_secs(3);
const SPINNER_SIZE: i32 = 32;
const SPACING: i32 = 12;

/// The root pages, by their name in the stack.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Page {
    Loading,
    Down,
    Main,
}

impl Page {
    pub fn name(self) -> &'static str {
        match self {
            Page::Loading => "loading",
            Page::Down => "down",
            Page::Main => "main",
        }
    }
}

/// What is known of the service. "Service not running" is only for a bus that said the name
/// has no owner; the devices, or that there are none, only for a list that was read.
#[derive(Debug, Default)]
pub struct Reads {
    /// `None` until the bus answers.
    present: Option<bool>,
    loaded: bool,
    failures: u32,
}

impl Reads {
    pub fn page(&self) -> Page {
        match (self.present, self.loaded) {
            (Some(false), _) => Page::Down,
            (Some(true), true) => Page::Main,
            _ => Page::Loading,
        }
    }

    /// The bus said whether the service is there. The devices of one that left are old.
    pub fn service(&mut self, up: bool) {
        self.present = Some(up);
        self.loaded &= up;
        self.failures = 0;
    }

    pub fn present(&self) -> bool {
        self.present == Some(true)
    }

    /// The service said a device changed: the next failure starts the delays over. True if
    /// that device can be put in the list, false if the whole list is still to be read.
    pub fn changed(&mut self) -> bool {
        self.loaded && std::mem::take(&mut self.failures) == 0
    }

    pub fn succeeded(&mut self) {
        self.loaded = true;
        self.failures = 0;
    }

    /// The delay before the next try, and whether this is the first failure in a row.
    pub fn failed(&mut self) -> (Duration, bool) {
        self.failures += 1;
        (retry_delay(self.failures), self.failures == 1)
    }
}

impl Ui {
    pub(super) fn show_page(&self) {
        let page = self.reads.borrow().page();
        self.root.set_visible_child_name(page.name());
    }

    /// The bus said whether the service is there: now, or because that changed.
    pub(super) fn service_changed(&self, up: bool) {
        self.stop_retry();
        self.reads.borrow_mut().service(up);
        if !up {
            self.service_gone();
        }
        if up {
            self.service_appeared();
        } else {
            self.down
                .show(down::NOT_ACTIVE.tr(), down::NOT_RUNNING.tr(), true);
            self.show_problems(&[]);
        }
        self.show_page();
    }

    /// Reloads every device from the daemon; a failed read is tried again later.
    pub async fn refresh(self: &Rc<Self>) {
        let Some(client) = self.shared.client.get() else {
            return;
        };
        let list = client.devices().await;
        // The service left meanwhile: its answer is old, and there is nobody to ask again.
        if !self.reads.borrow().present() {
            return;
        }
        self.stop_retry();
        match list {
            Ok(devices) => {
                self.reads.borrow_mut().succeeded();
                self.set_devices(devices);
                self.show_page();
                self.ask_problems();
            }
            Err(e) => {
                let (delay, first) = self.reads.borrow_mut().failed();
                if first {
                    self.toast(&e);
                }
                self.retry_after(delay);
            }
        }
    }

    /// Asks the service what keeps the devices from working, and shows it.
    pub(super) fn ask_problems(self: &Rc<Self>) {
        let ui = self.clone();
        // Asking a service that left would start it again: the bus activates it.
        if !ui.reads.borrow().present() {
            return;
        }
        glib::spawn_future_local(async move {
            let Some(client) = ui.shared.client.get() else {
                return;
            };
            let codes = client.problems().await;
            // Asked again every few seconds: one line for a service that stays silent.
            let silent = ui.shared.silent.replace(codes.is_err());
            if let (Err(e), false) = (&codes, silent) {
                eprintln!("hidra: ListProblems: {e}");
            }
            let codes = codes.ok();
            if !ui.reads.borrow().present() {
                return;
            }
            // Without an answer, what was shown is still the best known.
            if let Some(codes) = &codes {
                ui.show_problems(codes);
            }
            if ask_again(codes.as_deref(), &ui.shared.devices.borrow()) {
                ui.recheck_problems();
            }
        });
    }

    /// One timer at most.
    fn recheck_problems(self: &Rc<Self>) {
        if self.recheck.borrow().is_some() {
            return;
        }
        let me = Rc::downgrade(self);
        let timer = glib::timeout_add_local_once(PROBLEM_RECHECK, move || {
            if let Some(ui) = me.upgrade() {
                ui.recheck.take(); // it has fired: no longer there to remove
                ui.ask_problems();
            }
        });
        self.recheck.replace(Some(timer));
    }

    fn show_problems(&self, codes: &[String]) {
        let text = problems_text(codes);
        for banner in [&self.home.problems, &self.device.problems] {
            // An empty title would shrink the banner while it slides away.
            if !text.is_empty() {
                banner.set_title(&text);
            }
            banner.set_revealed(!text.is_empty());
        }
        let blocked = codes.iter().any(|c| c == PROBLEM_RECEIVER);
        self.home.set_connect_note(!blocked);
    }

    fn retry_after(self: &Rc<Self>, delay: Duration) {
        let me = Rc::downgrade(self);
        let timer = glib::timeout_add_local_once(delay, move || {
            if let Some(ui) = me.upgrade() {
                ui.retry.take(); // it has fired: no longer there to remove
                glib::spawn_future_local(async move { ui.refresh().await });
            }
        });
        self.retry.replace(Some(timer));
    }

    /// The window is going: no timer is left, and an answer still to come is dropped, as
    /// from a service that is not there.
    pub(super) fn stop_reads(&self) {
        self.stop_retry();
        if let Some(timer) = self.recheck.take() {
            timer.remove();
        }
        self.reads.take();
    }

    fn stop_retry(&self) {
        if let Some(timer) = self.retry.take() {
            timer.remove();
        }
    }
}

/// Whether to look at the problems again without a sign from the service: it gives none when
/// one is solved, nor for a receiver plugged in that it may not open.
fn ask_again(codes: Option<&[String]>, devices: &[DeviceView]) -> bool {
    !devices.iter().any(|d| d.online) || codes.is_none_or(|c| !c.is_empty())
}

/// A spinner and "Loading…": says nothing about the service or the devices.
pub fn loading_page() -> adw::ToolbarView {
    let spinner = gtk::Spinner::builder()
        .spinning(true)
        .width_request(SPINNER_SIZE)
        .height_request(SPINNER_SIZE)
        .build();
    let label = gtk::Label::builder()
        .label(LOADING.tr())
        .css_classes(["dim-label"])
        .build();
    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(SPACING)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    body.append(&spinner);
    body.append(&label);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&body));
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn only_a_name_without_owner_is_service_down() {
        let mut r = Reads::default();
        assert_eq!(r.page(), Page::Loading, "the bus has not answered yet");
        r.service(false);
        assert_eq!(r.page(), Page::Down);
        r.service(true);
        assert_eq!(r.page(), Page::Loading);
        r.failed();
        assert_eq!(r.page(), Page::Loading, "there, but not answering");
    }

    #[test]
    fn devices_show_only_after_a_read_that_worked() {
        let mut r = Reads::default();
        r.service(true);
        r.succeeded();
        assert_eq!(r.page(), Page::Main);
        r.failed();
        assert_eq!(r.page(), Page::Main, "a later failure keeps them");
        r.service(false);
        r.service(true);
        assert_eq!(
            r.page(),
            Page::Loading,
            "a new service: the old ones are old"
        );
    }

    #[test]
    fn delays_grow_and_start_over() {
        let mut r = Reads::default();
        r.service(true);
        assert_eq!(r.failed(), (secs(2), true));
        assert_eq!(r.failed(), (secs(4), false));
        r.succeeded();
        assert_eq!(r.failed(), (secs(2), true));
        r.changed();
        assert_eq!(r.failed(), (secs(2), true));
        r.service(false);
        r.service(true);
        assert_eq!(r.failed(), (secs(2), true));
    }

    #[test]
    fn problems_are_asked_again_while_they_can_change_unannounced() {
        let one = ["receiver-no-access".to_string()];
        let device = include_str!("../../tests/fixtures/device.json");
        let online = [crate::client::parse_device(device).unwrap()];
        let mut offline = online.clone();
        offline[0].online = false;
        assert!(ask_again(Some(&one), &online), "it may be solved");
        assert!(ask_again(None, &online), "the answer did not come");
        assert!(ask_again(Some(&[]), &[]), "a receiver may be plugged in");
        assert!(
            ask_again(Some(&[]), &offline),
            "a saved mouse is no receiver"
        );
        assert!(!ask_again(Some(&[]), &online), "all is well");
    }

    #[test]
    fn one_changed_device_needs_a_current_list() {
        let mut r = Reads::default();
        r.service(true);
        assert!(!r.changed(), "nothing read yet");
        r.succeeded();
        assert!(r.changed());
        r.failed();
        assert!(!r.changed(), "the last read failed");
    }
}
