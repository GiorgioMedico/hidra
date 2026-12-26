//! The buttons of a logiops profile: their actions and gestures.

use std::collections::{BTreeMap, BTreeSet};

use super::syntax::{Group, Value};
use super::{Convert, KeyRef, Place, find};
use crate::action::{Action, Direction, Gestures};
use crate::model::GESTURE_THRESHOLD_RANGE;

/// The most keys of one action the service takes.
const KEYS_MAX: usize = 8;
/// Left and right click, which Hidra never diverts.
const CLICKS: [u16; 2] = [0x50, 0x51];
const DIRECTIONS: [(&str, Direction); 5] = [
    ("None", Direction::None),
    ("Up", Direction::Up),
    ("Down", Direction::Down),
    ("Left", Direction::Left),
    ("Right", Direction::Right),
];
const GESTURE_NAMES: [&str; 7] = [
    "direction",
    "mode",
    "threshold",
    "action",
    "interval",
    "axis",
    "axis_multiplier",
];

impl Convert<'_> {
    /// `distances` gets every gesture threshold written for a move.
    pub(super) fn buttons(
        &mut self,
        value: &Value,
        distances: &mut Vec<Option<i64>>,
    ) -> BTreeMap<String, Action> {
        let mut out = BTreeMap::new();
        let Some(list) = value.as_list() else {
            self.leave(Place::Device, "buttons");
            return out;
        };
        let mut seen = BTreeSet::new();
        for item in list {
            let Some(button) = item.as_group() else {
                self.leave(Place::Device, "buttons");
                continue;
            };
            let cid = find(button, "cid").and_then(Value::as_int);
            let Some(cid) = cid.and_then(|c| u16::try_from(c).ok()) else {
                self.leave(Place::Device, "cid");
                continue;
            };
            // The first entry of a control, as logiops.
            if seen.insert(cid)
                && let Some(action) = self.button(button, cid, distances)
            {
                out.insert(format!("0x{cid:04X}"), action);
            }
        }
        out
    }

    fn button(
        &mut self,
        button: &Group,
        cid: u16,
        distances: &mut Vec<Option<i64>>,
    ) -> Option<Action> {
        let place = Place::Button {
            cid,
            direction: None,
        };
        self.known(button, place, &["cid", "action"]);
        let action = self.take(button, "action", place, Value::as_group)?;
        let kind = self.kind(action, place)?;
        if CLICKS.contains(&cid) {
            self.leave(place, kind);
            None
        } else if kind.eq_ignore_ascii_case("Gestures") {
            self.gestures(action, cid, distances)
        } else {
            self.action(action, place)
        }
    }

    fn kind<'v>(&mut self, action: &'v Group, place: Place) -> Option<&'v str> {
        let kind = find(action, "type").and_then(Value::as_str);
        if kind.is_none() {
            self.leave(place, "type");
        }
        kind
    }

    /// Any action but `Gestures`, which only a button has.
    pub(super) fn action(&mut self, group: &Group, place: Place) -> Option<Action> {
        let kind = self.kind(group, place)?;
        match kind.to_ascii_lowercase().as_str() {
            "keypress" => {
                self.known(group, place, &["type", "keys"]);
                self.keypress(group, kind, place)
            }
            "cycledpi" => {
                self.known(group, place, &["type", "dpis", "sensor"]);
                self.cycle(group, kind, place)
            }
            "togglesmartshift" => {
                self.known(group, place, &["type"]);
                Some(Action::SmartshiftToggle)
            }
            "changehost" => {
                self.known(group, place, &["type", "host"]);
                self.host(group, kind, place)
            }
            _ => {
                self.leave(place, kind);
                None
            }
        }
    }

    /// An unknown key goes by itself, as logiops skips it.
    fn keypress(&mut self, group: &Group, kind: &str, place: Place) -> Option<Action> {
        let written = match find(group, "keys") {
            Some(Value::List(list)) => list.as_slice(),
            Some(one) => std::slice::from_ref(one),
            None => &[],
        };
        let mut keys = Vec::new();
        for value in written {
            match (self.key_name(value), value) {
                (Some(name), _) => keys.push(name),
                (None, Value::Str(name)) => self.leave(place, name),
                (None, Value::Int(code)) => self.leave(place, &code.to_string()),
                (None, _) => self.leave(place, "keys"),
            }
        }
        if keys.is_empty() || keys.len() > KEYS_MAX {
            self.leave(place, kind);
            return None;
        }
        Some(Action::Keys { keys })
    }

    fn key_name(&self, value: &Value) -> Option<String> {
        match value {
            Value::Str(name) => (self.key)(KeyRef::Name(name)),
            Value::Int(code) => (self.key)(KeyRef::Code(u32::try_from(*code).ok()?)),
            _ => None,
        }
    }

    fn cycle(&mut self, group: &Group, kind: &str, place: Place) -> Option<Action> {
        let written = self.take(group, "dpis", place, Value::as_list);
        let mut values = Vec::new();
        for value in written.unwrap_or_default() {
            match self.round(value) {
                Some(dpi) => values.push(dpi),
                None if *value == Value::Int(0) => {}
                None => self.leave(place, "dpis"),
            }
        }
        if values.is_empty() {
            self.leave(place, kind);
            return None;
        }
        Some(Action::DpiCycle { values })
    }

    /// logiops counts the computers from 1, as Hidra; "next" and "prev" it has not.
    fn host(&mut self, group: &Group, kind: &str, place: Place) -> Option<Action> {
        let host = find(group, "host").and_then(Value::as_int);
        let host = host.and_then(|h| u8::try_from(h).ok()).filter(|h| *h > 0);
        if host.is_none() {
            self.leave(place, kind);
        }
        host.map(|host| Action::Host { host })
    }

    /// The moves Hidra can do as logiops; `None` if there is none.
    fn gestures(
        &mut self,
        action: &Group,
        cid: u16,
        distances: &mut Vec<Option<i64>>,
    ) -> Option<Action> {
        let button = Place::Button {
            cid,
            direction: None,
        };
        self.known(action, button, &["type", "gestures"]);
        let list = self.take(action, "gestures", button, Value::as_list)?;
        let mut out = Gestures::default();
        let mut seen = Vec::new();
        for item in list {
            let Some(gesture) = item.as_group() else {
                self.leave(button, "gestures");
                continue;
            };
            let Some(direction) = self.direction(gesture, button) else {
                continue;
            };
            if seen.contains(&direction) {
                continue;
            }
            seen.push(direction);
            if direction != Direction::None
                && let Some(threshold) = find(gesture, "threshold")
            {
                distances.push(threshold.as_int());
            }
            let place = Place::Button {
                cid,
                direction: Some(direction),
            };
            *slot(&mut out, direction) = self.gesture(gesture, place).map(Box::new);
        }
        (out != Gestures::default()).then_some(Action::Gestures(out))
    }

    fn direction(&mut self, gesture: &Group, button: Place) -> Option<Direction> {
        let Some(word) = find(gesture, "direction").and_then(Value::as_str) else {
            self.leave(button, "direction");
            return None;
        };
        let found = DIRECTIONS
            .iter()
            .find(|(name, _)| word.eq_ignore_ascii_case(name));
        if found.is_none() {
            self.leave(button, word);
        }
        found.map(|(_, direction)| *direction)
    }

    /// The mode of a gesture, after its unknown settings are left out.
    pub(super) fn mode<'v>(&mut self, gesture: &'v Group, place: Place) -> Option<&'v str> {
        self.known(gesture, place, &GESTURE_NAMES);
        let mode = find(gesture, "mode").and_then(Value::as_str);
        if mode.is_none() {
            self.leave(place, "mode");
        }
        mode
    }

    /// What one direction of a button does, if Hidra does it the same way: once.
    fn gesture(&mut self, gesture: &Group, place: Place) -> Option<Action> {
        let mode = self.mode(gesture, place)?;
        if mode.eq_ignore_ascii_case("NoPress") {
            return None;
        }
        let once = ["OnRelease", "OnThreshold"]
            .iter()
            .any(|m| mode.eq_ignore_ascii_case(m));
        if !once {
            self.leave(place, mode);
            return None;
        }
        let action = self.take(gesture, "action", place, Value::as_group)?;
        self.action(action, place)
    }

    /// Hidra has one gesture distance for a device: the file's, if all it writes are one.
    pub(super) fn distance(&mut self, written: &[Option<i64>]) -> Option<u16> {
        let first = *written.first()?;
        let distance = first
            .and_then(|d| u16::try_from(d).ok())
            .filter(|d| GESTURE_THRESHOLD_RANGE.contains(d));
        if distance.is_none() || written.iter().any(|w| *w != first) {
            self.leave(Place::Device, "threshold");
            return None;
        }
        distance
    }
}

fn slot(gestures: &mut Gestures, direction: Direction) -> &mut Option<Box<Action>> {
    match direction {
        Direction::None => &mut gestures.none,
        Direction::Up => &mut gestures.up,
        Direction::Down => &mut gestures.down,
        Direction::Left => &mut gestures.left,
        Direction::Right => &mut gestures.right,
    }
}
