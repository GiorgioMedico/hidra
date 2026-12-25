//! The "Easy-Switch" page of a device: the computers its channels are paired with, which one
//! is in use, and a button to send the device to another. Channel names are what the device
//! has stored: shown as plain text.

use crate::client::{Refusal, Why};
use crate::receiver_dialog::glue_name;
use adw::prelude::*;
use hidra_config::lang::{Text, tr, trf, txt};
use hidra_config::{ChannelsView, DeviceView};
use std::cell::RefCell;

const INTRO: Text = txt(
    "The computers this mouse can connect to. Switching sends it to another one, and it stops working here.",
);
const IN_USE: Text = txt("In use now");
const SWITCH: Text = txt("Switch");
const EMPTY: Text = txt("Empty");
const PAGE_WIDTH: i32 = 560;
const PAGE_MARGIN: i32 = 24;
const SPACING: i32 = 18;

/// Whether the device has an Easy-Switch page.
pub fn available(d: &DeviceView) -> bool {
    d.caps
        .as_ref()
        .and_then(|c| c.channels.as_ref())
        .is_some_and(|c| !c.channels.is_empty())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// The device is on this channel.
    Current,
    /// Another computer is here: the device can go to it.
    Switchable,
    /// Nothing is paired on the channel.
    Empty,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub number: u8,
    pub name: String,
    pub state: State,
}

/// What a Bolt receiver is called when no program gave the channel a computer's name: it is the
/// same for all of them, so it does not tell one computer from another.
const RECEIVER_NAME: &str = "Logitech Bolt receiver";

/// What the device stored for channel `number` (from 1), if it stored a computer's name.
fn stored_name(c: &ChannelsView, number: u8) -> Option<&str> {
    usize::from(number)
        .checked_sub(1)
        .and_then(|i| c.channels.get(i))
        .and_then(|ch| ch.name.as_deref())
        .map(str::trim)
        .filter(|n| !n.is_empty() && *n != RECEIVER_NAME)
}

/// The name of channel `number` (from 1): what the device stored, else "This computer" for the
/// one in use and "Computer {n}" for another. A device that is not connected is in use on no
/// channel as far as this computer knows.
pub fn computer_name(c: &ChannelsView, number: u8, online: bool) -> String {
    match stored_name(c, number) {
        Some(name) => name.to_string(),
        None if number == c.current && online => tr("This computer").to_string(),
        None => trf("Computer {n}", &[("n", &number)]),
    }
}

/// Whether `target` has the name of the channel in use: it may be this computer too.
pub fn seems_here(c: &ChannelsView, target: u8) -> bool {
    target != c.current
        && stored_name(c, target).is_some()
        && stored_name(c, target) == stored_name(c, c.current)
}

/// What the page says when the device is not connected to this computer.
pub fn offline_note(c: &ChannelsView) -> String {
    trf(
        "The mouse is not connected to this computer now. Press its Easy-Switch button until light {n} is on.",
        &[("n", &c.current)],
    )
}

pub fn rows(c: &ChannelsView, online: bool) -> Vec<Row> {
    c.channels
        .iter()
        .zip(1u8..)
        .map(|(ch, number)| {
            let state = match (number == c.current && online, ch.paired) {
                (true, _) => State::Current,
                (false, true) => State::Switchable,
                (false, false) => State::Empty,
            };
            let name = if state == State::Empty {
                EMPTY.tr().to_string()
            } else {
                computer_name(c, number, online)
            };
            Row {
                number,
                name,
                state,
            }
        })
        .collect()
}

/// What to do to put something on a channel that has nothing.
pub fn how_to_fill(number: u8) -> String {
    trf(
        "Nothing is connected here. On the mouse, press the Easy-Switch button until light {n} is on, hold it for 3 seconds, then connect it from the other computer.",
        &[("n", &number)],
    )
}

/// The question before a switch, with how to come back. `seems_here`: the channel has the
/// name of the one in use, so it may be this computer.
pub fn question(device: &str, target: &str, from: u8, seems_here: bool) -> (String, String) {
    let heading = trf(
        "Switch {device} to {computer}?",
        &[
            ("device", &glue_name(device)),
            ("computer", &glue_name(target)),
        ],
    );
    let values: &[(&str, &dyn std::fmt::Display)] =
        &[("device", &device), ("computer", &target), ("n", &from)];
    let body = if seems_here {
        trf(
            "This channel seems to be this computer too. If {device} leaves, press the Easy-Switch button under the mouse until light {n} is on to bring it back.",
            values,
        )
    } else {
        trf(
            "{device} will leave this computer and connect to {computer}. To bring it back, press the Easy-Switch button under the mouse until light {n} is on.",
            values,
        )
    };
    (heading, body)
}

/// A switch that was sent and not seen through yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moving {
    pub id: String,
    pub from: u8,
    pub to: u8,
}

/// Whether the device's view shows what the switch did: it left, or it is on another channel.
/// Until then the device can still show as connected: the request only went out.
pub fn settled(m: &Moving, d: &DeviceView) -> bool {
    let current = d
        .caps
        .as_ref()
        .and_then(|c| c.channels.as_ref())
        .map(|c| c.current);
    d.id != m.id || !d.online || current != Some(m.from)
}

pub fn moving_text(device: &str, target: &str) -> String {
    trf(
        "{device} is moving to {computer}. It stops working here in a moment.",
        &[("device", &device), ("computer", &target)],
    )
}

/// Why a switch was not done, in words.
pub fn refusal_text(r: &Refusal) -> String {
    let said = r.said.as_str();
    match r.why {
        Why::Io => tr("The mouse did not answer. It may not have switched.").to_string(),
        Why::Unknown => tr("The device is no longer available.").to_string(),
        Why::Invalid if said.contains("offline") => tr("The mouse is not connected.").to_string(),
        Why::Invalid if said.contains("current") => {
            tr("The mouse is already on this computer.").to_string()
        }
        Why::Invalid if said.contains("empty") => {
            tr("Nothing is connected on that channel.").to_string()
        }
        Why::Invalid => tr("The mouse could not be switched.").to_string(),
        Why::Busy | Why::Full | Why::Gone | Why::Other => r.text.clone(),
    }
}

/// What the page is drawn from: a change in none of it needs no redraw.
type Shown = (Vec<Row>, bool, Option<u8>);

pub struct EasySwitchPage {
    root: gtk::ScrolledWindow,
    group: adw::PreferencesGroup,
    banner: adw::Banner,
    rows: RefCell<Vec<adw::ActionRow>>,
    shown: RefCell<Option<Shown>>,
    on_switch: Box<dyn Fn(u8)>,
}

impl EasySwitchPage {
    /// `on_switch` gets the channel whose `Switch` was clicked.
    pub fn new(on_switch: impl Fn(u8) + 'static) -> std::rc::Rc<EasySwitchPage> {
        let group = adw::PreferencesGroup::builder().build();
        let banner = adw::Banner::builder().use_markup(false).build();
        let intro = gtk::Label::builder()
            .label(INTRO.tr())
            .css_classes(["dim-label"])
            .wrap(true)
            .xalign(0.0)
            .build();
        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(SPACING)
            .build();
        column.append(&intro);
        column.append(&group);
        let clamp = adw::Clamp::builder()
            .maximum_size(PAGE_WIDTH)
            .margin_top(PAGE_MARGIN)
            .margin_bottom(PAGE_MARGIN)
            .margin_start(PAGE_MARGIN)
            .margin_end(PAGE_MARGIN)
            .child(&column)
            .build();
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body.append(&banner);
        body.append(&clamp);
        let root = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&body)
            .build();
        std::rc::Rc::new(EasySwitchPage {
            root,
            group,
            banner,
            rows: RefCell::default(),
            shown: RefCell::new(None),
            on_switch: Box::new(on_switch),
        })
    }

    pub fn widget(&self) -> &gtk::ScrolledWindow {
        &self.root
    }

    /// Shows the device's channels; `moving` is a switch that was sent.
    pub fn set_device(self: &std::rc::Rc<Self>, d: Option<&DeviceView>, moving: Option<&Moving>) {
        let channels = d
            .and_then(|d| d.caps.as_ref())
            .and_then(|c| c.channels.as_ref());
        let (Some(d), Some(channels)) = (d, channels) else {
            return;
        };
        let banner = match moving {
            Some(m) => Some(moving_text(
                &d.name,
                &computer_name(channels, m.to, d.online),
            )),
            None if !d.online => Some(offline_note(channels)),
            None => None,
        };
        self.banner.set_title(banner.as_deref().unwrap_or(""));
        self.banner.set_revealed(banner.is_some());
        let key = (rows(channels, d.online), d.online, moving.map(|m| m.to));
        if self.shown.borrow().as_ref() == Some(&key) {
            return;
        }
        for row in self.rows.take() {
            self.group.remove(&row);
        }
        let usable = d.online && moving.is_none();
        for row in &key.0 {
            let widget = self.row(row, usable);
            self.group.add(&widget);
            self.rows.borrow_mut().push(widget);
        }
        self.shown.replace(Some(key));
    }

    fn row(self: &std::rc::Rc<Self>, row: &Row, usable: bool) -> adw::ActionRow {
        let widget = adw::ActionRow::builder()
            .title(&row.name)
            .use_markup(false)
            .title_lines(1)
            .build();
        let number = gtk::Label::builder()
            .label(row.number.to_string())
            .css_classes(["channel-number"])
            .valign(gtk::Align::Center)
            .build();
        number.update_property(&[gtk::accessible::Property::Label(&trf(
            "Channel {n}",
            &[("n", &row.number)],
        ))]);
        if row.state == State::Current {
            number.add_css_class("current");
        }
        widget.add_prefix(&number);
        match row.state {
            State::Current => widget.add_suffix(
                &gtk::Label::builder()
                    .label(IN_USE.tr())
                    .css_classes(["in-use"])
                    .valign(gtk::Align::Center)
                    .build(),
            ),
            State::Empty => {
                widget.add_css_class("empty-channel");
                widget.set_subtitle(&how_to_fill(row.number));
                widget.set_subtitle_lines(0);
            }
            State::Switchable => widget.add_suffix(&self.switch_button(row, usable)),
        }
        widget
    }

    fn switch_button(self: &std::rc::Rc<Self>, row: &Row, usable: bool) -> gtk::Button {
        let button = gtk::Button::builder()
            .label(SWITCH.tr())
            .valign(gtk::Align::Center)
            .sensitive(usable)
            .build();
        let label = trf("Switch to {computer}", &[("computer", &row.name)]);
        button.update_property(&[gtk::accessible::Property::Label(&label)]);
        let (me, number) = (std::rc::Rc::downgrade(self), row.number);
        button.connect_clicked(move |_| {
            if let Some(me) = me.upgrade() {
                (me.on_switch)(number);
            }
        });
        button
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidra_config::ChannelView;
    use hidra_config::lang::with_language;

    fn view(current: u8, channels: &[(Option<&str>, bool)]) -> ChannelsView {
        ChannelsView {
            current,
            channels: channels
                .iter()
                .map(|(name, paired)| ChannelView {
                    name: name.map(str::to_string),
                    paired: *paired,
                })
                .collect(),
        }
    }

    fn device(channels: Option<ChannelsView>) -> DeviceView {
        let mut d: DeviceView =
            serde_json::from_str(include_str!("../tests/fixtures/device.json")).unwrap();
        d.caps.as_mut().unwrap().channels = channels;
        d
    }

    #[test]
    fn the_page_exists_only_for_a_device_with_channels() {
        assert!(!available(&device(None)));
        assert!(!available(&device(Some(view(1, &[])))));
        assert!(available(&device(Some(view(1, &[(None, true)])))));
        let mut no_caps = device(None);
        no_caps.caps = None;
        assert!(!available(&no_caps));
    }

    #[test]
    fn a_channel_without_a_name_is_this_computer_or_a_numbered_one() {
        let c = view(
            2,
            &[(Some("Laptop"), true), (None, true), (Some("  "), true)],
        );
        assert_eq!(computer_name(&c, 1, true), "Laptop");
        assert_eq!(computer_name(&c, 2, true), "This computer");
        assert_eq!(
            computer_name(&c, 2, false),
            "Computer 2",
            "a device that left is not on this computer"
        );
        assert_eq!(computer_name(&c, 3, true), "Computer 3");
        assert_eq!(
            computer_name(&c, 0, true),
            "Computer 0",
            "out of range does not panic"
        );
        assert_eq!(computer_name(&c, 9, true), "Computer 9");
        with_language("it", || {
            assert_eq!(computer_name(&c, 3, true), "Computer 3")
        });
    }

    #[test]
    fn rows_say_which_is_in_use_which_can_be_switched_to_and_which_is_empty() {
        let c = view(1, &[(Some("Desk"), true), (None, true), (None, false)]);
        let r = rows(&c, true);
        assert_eq!(r.len(), 3);
        assert_eq!(
            (r[0].number, r[0].state, r[0].name.as_str()),
            (1, State::Current, "Desk")
        );
        assert_eq!(
            (r[1].state, r[1].name.as_str()),
            (State::Switchable, "Computer 2")
        );
        assert_eq!((r[2].state, r[2].name.as_str()), (State::Empty, "Empty"));
        // What is in use is never "empty", whatever the flag.
        assert_eq!(
            rows(&view(3, &[(None, true), (None, true), (None, false)]), true)[2].state,
            State::Current
        );
        // Not connected: nothing is "in use now", and a channel is not "this computer".
        let off = rows(&c, false);
        assert_eq!(off[0].state, State::Switchable);
        assert_eq!(off[0].name, "Desk");
        assert_eq!(off[2].state, State::Empty);
        let unnamed = view(2, &[(None, true), (None, true)]);
        assert_eq!(rows(&unnamed, false)[1].name, "Computer 2");
    }

    #[test]
    fn an_empty_channel_says_how_to_fill_it() {
        let how = how_to_fill(3);
        assert!(how.contains("light 3"));
        assert!(how.contains("Easy-Switch button"));
        assert!(how.contains("3 seconds"));
    }

    #[test]
    fn the_question_says_how_to_come_back() {
        let (heading, body) = question("MX Master 3S", "Laptop", 1, false);
        assert_eq!(heading, "Switch MX\u{a0}Master\u{a0}3S to Laptop?");
        assert!(body.contains("leave this computer"));
        assert!(body.contains("button under the mouse until light 1 is on"));
    }

    #[test]
    fn a_channel_with_the_name_of_the_one_in_use_may_be_this_computer() {
        let c = view(
            1,
            &[
                (Some("Desk"), true),
                (Some("Desk"), true),
                (Some("Laptop"), true),
            ],
        );
        assert!(seems_here(&c, 2));
        assert!(!seems_here(&c, 3));
        assert!(!seems_here(&c, 1), "the channel in use is not another one");
        let unnamed = view(1, &[(None, true), (None, true)]);
        assert!(!seems_here(&unnamed, 2), "no name says nothing");
        let receivers = view(
            1,
            &[
                (Some("Logitech Bolt receiver"), true),
                (Some("Logitech Bolt receiver"), true),
            ],
        );
        assert!(!seems_here(&receivers, 2), "every receiver has this name");
        assert_eq!(rows(&receivers, true)[0].name, "This computer");
        assert_eq!(rows(&receivers, true)[1].name, "Computer 2");
        let (_, body) = question("M", "Desk", 1, true);
        assert!(body.starts_with("This channel seems to be this computer too."));
        assert!(!body.contains("will leave this computer"));
        assert!(body.contains("until light 1 is on"));
    }

    #[test]
    fn a_device_that_is_not_connected_says_how_to_bring_it_here() {
        let c = view(2, &[(None, true), (None, true)]);
        assert_eq!(
            offline_note(&c),
            "The mouse is not connected to this computer now. Press its Easy-Switch button until light 2 is on."
        );
    }

    #[test]
    fn a_switch_is_settled_when_the_device_left_or_changed_channel() {
        let m = Moving {
            id: "TEST0001".into(),
            from: 1,
            to: 2,
        };
        let c = |current| Some(view(current, &[(None, true), (None, true), (None, false)]));
        let mut d = device(c(1));
        assert!(
            !settled(&m, &d),
            "still online on the same channel: it is moving"
        );
        d.online = false;
        assert!(settled(&m, &d));
        let mut d = device(c(2));
        d.online = true;
        assert!(settled(&m, &d));
        let other = Moving {
            id: "OTHER".into(),
            ..m.clone()
        };
        assert!(
            settled(&other, &device(c(1))),
            "another device's change says nothing"
        );
        assert!(settled(&m, &device(None)), "no channels any more");
    }

    #[test]
    fn a_refused_switch_has_a_reason_a_user_can_use() {
        let refused = |why, said: &str| Refusal {
            why,
            said: said.into(),
            text: "plain".into(),
        };
        let text = |why, said: &str| refusal_text(&refused(why, said));
        assert!(text(Why::Invalid, "the device is offline").contains("not connected"));
        assert!(text(Why::Invalid, "this is the current channel").contains("already"));
        assert!(text(Why::Invalid, "the channel is empty").contains("Nothing is connected"));
        assert!(text(Why::Invalid, "channel out of range").contains("could not be switched"));
        assert!(text(Why::Io, "no answer in time").contains("may not have switched"));
        assert_eq!(text(Why::Other, ""), "plain");
    }
}
