//! `hiresscroll` and `thumbwheel`. logiops changes only what they write, so the rest stays as
//! the mouse has it here.

use super::syntax::{Group, Value};
use super::{Convert, Place, find};
use crate::action::{Action, ThumbWheelCfg};
use crate::model::WheelCfg;

/// The interval of a thumb wheel that does nothing by itself, as a settings file without one.
const THUMB_INTERVAL_DEFAULT: u16 = 2;

/// What one side of the thumb wheel asks for.
enum Side {
    /// Not written, or left out: the one here stays.
    Unset,
    /// `NoPress`.
    Nothing,
    /// An action, and how far the wheel turns for each.
    Does(Action, u16),
}

impl Side {
    fn put(self, here: &mut Option<Action>) {
        match self {
            Side::Unset => {}
            Side::Nothing => *here = None,
            Side::Does(action, _) => *here = Some(action),
        }
    }
}

impl Convert<'_> {
    /// A bool is the resolution alone: logiops leaves the direction as it is.
    pub(super) fn wheel(&mut self, value: &Value, local: Option<&WheelCfg>) -> Option<WheelCfg> {
        let (high_res, inverted) = match value {
            Value::Bool(high_res) => (Some(*high_res), None),
            Value::Group(group) => self.wheel_group(group),
            _ => {
                self.leave(Place::Wheel, "hiresscroll");
                return None;
            }
        };
        if high_res.is_none() && inverted.is_none() {
            return None;
        }
        Some(WheelCfg {
            high_res: high_res.or(local.map(|l| l.high_res)).unwrap_or(true),
            inverted: inverted.or(local.map(|l| l.inverted)).unwrap_or(false),
        })
    }

    /// The `hires` and `invert` the group writes.
    fn wheel_group(&mut self, group: &Group) -> (Option<bool>, Option<bool>) {
        let place = Place::Wheel;
        self.known(group, place, &["hires", "invert", "target", "up", "down"]);
        let high_res = self.take(group, "hires", place, Value::as_bool);
        let inverted = self.take(group, "invert", place, Value::as_bool);
        if self.take(group, "target", place, Value::as_bool) == Some(true) {
            self.leave(place, "target");
        }
        for name in ["up", "down"] {
            if find(group, name).is_some() {
                self.leave(place, name);
            }
        }
        (high_res, inverted)
    }

    /// `None` if the group sets nothing. Without `divert` logiops leaves the wheel to scroll,
    /// whatever its sides say.
    pub(super) fn thumbwheel(
        &mut self,
        group: &Group,
        local: Option<&ThumbWheelCfg>,
    ) -> Option<ThumbWheelCfg> {
        let place = Place::ThumbWheel;
        let names = ["divert", "invert", "left", "right", "proxy", "touch", "tap"];
        self.known(group, place, &names);
        for name in ["proxy", "touch", "tap"] {
            if find(group, name).is_some() {
                self.leave(place, name);
            }
        }
        let inverted = self.take(group, "invert", place, Value::as_bool);
        let divert = self.take(group, "divert", place, Value::as_bool);
        let mut wheel = local.cloned().unwrap_or(ThumbWheelCfg {
            inverted: false,
            interval: THUMB_INTERVAL_DEFAULT,
            left: None,
            right: None,
        });
        wheel.inverted = inverted.unwrap_or(wheel.inverted);
        let brought = divert == Some(true) && self.sides(group, &mut wheel);
        (brought || inverted.is_some() || divert == Some(false)).then_some(wheel)
    }

    /// Puts on `wheel` what the sides of a diverted one do. `false` if the file brings none.
    fn sides(&mut self, group: &Group, wheel: &mut ThumbWheelCfg) -> bool {
        let listed = self.left_out.len();
        let left = self.side(group, "left", Place::ThumbLeft);
        let right = self.side(group, "right", Place::ThumbRight);
        let interval = match (&left, &right) {
            (Side::Does(_, one), other) => {
                if matches!(other, Side::Does(_, second) if second != one) {
                    self.leave(Place::ThumbRight, "interval");
                }
                Some(*one)
            }
            (_, Side::Does(_, one)) => Some(*one),
            _ => None,
        };
        let Some(interval) = interval else {
            if self.left_out.len() == listed {
                self.leave(Place::ThumbWheel, "divert");
            }
            return false;
        };
        wheel.interval = interval;
        left.put(&mut wheel.left);
        right.put(&mut wheel.right);
        true
    }

    fn side(&mut self, wheel: &Group, name: &str, place: Place) -> Side {
        let Some(gesture) = self.take(wheel, name, place, Value::as_group) else {
            return Side::Unset;
        };
        let Some(mode) = self.mode(gesture, place) else {
            return Side::Unset;
        };
        if mode.eq_ignore_ascii_case("NoPress") {
            return Side::Nothing;
        }
        let repeats = ["OnInterval", "OnFewPixels"]
            .iter()
            .any(|m| mode.eq_ignore_ascii_case(m));
        let action = find(gesture, "action").and_then(Value::as_group);
        let interval = find(gesture, "interval").and_then(Value::as_int);
        let (true, Some(action), Some(interval)) = (repeats, action, interval) else {
            self.leave(place, mode);
            return Side::Unset;
        };
        let interval = u16::try_from(interval.clamp(1, i64::from(u16::MAX))).unwrap_or(u16::MAX);
        let action = self.action(action, place);
        action.map_or(Side::Unset, |action| Side::Does(action, interval))
    }
}
