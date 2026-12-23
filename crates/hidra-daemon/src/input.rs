//! The input engine: pure state machine from decoded button, raw-XY and thumb-wheel
//! events to `Intent`s. No I/O; the worker feeds events in and the executor performs
//! the intents.

use std::collections::BTreeMap;

use hidra_config::{Action, Direction, Settings, ThumbWheelCfg, parse_cid};

/// Scroll hi-res units per raw-XY count while panning.
const PAN_HI_PER_COUNT: i32 = 3;
/// Raw-XY counts of vertical travel per `Intent::Zoom` step.
const ZOOM_COUNTS_PER_STEP: i32 = 50;
/// The MX Master 3S reports a negative rotation when the thumb wheel turns right
/// (checked on a real one).
const THUMB_RIGHT_IS_NEGATIVE: bool = true;

/// What a device's buttons and thumb wheel do, compiled from sanitized settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bindings {
    pub buttons: BTreeMap<u16, Action>,
    pub thumb: Option<ThumbWheelCfg>,
    pub threshold: u16,
}

/// True for the actions that need raw XY while their button is held.
pub fn wants_raw_xy(a: &Action) -> bool {
    matches!(a, Action::Gestures(_) | Action::Pan | Action::Zoom)
}

impl Bindings {
    /// Takes already-sanitized settings. `Default` entries are dropped (factory behaviour).
    pub fn compile(s: &Settings, threshold: u16) -> Bindings {
        let buttons = s
            .buttons
            .iter()
            .filter(|(_, a)| **a != Action::Default)
            .filter_map(|(k, a)| Some((parse_cid(k)?, a.clone())))
            .collect();
        let thumb = s.thumbwheel.clone().map(|mut t| {
            t.left = t.left.filter(|a| *a != Action::Default);
            t.right = t.right.filter(|a| *a != Action::Default);
            t
        });
        let thumb = thumb.filter(|t| t.left.is_some() || t.right.is_some());
        Bindings {
            buttons,
            thumb,
            threshold,
        }
    }

    pub fn none() -> Bindings {
        Bindings::default()
    }
}

#[derive(Debug, PartialEq)]
pub enum Intent {
    Press(Action),
    Release(Action),
    Tap(Action),
    Scroll {
        vertical_hi: i32,
        horizontal_hi: i32,
    },
    Zoom(i32),
}

#[derive(Debug)]
struct Owner {
    cid: u16,
    action: Action,
    dx: i32,
    dy: i32,
}

#[derive(Debug, Default)]
pub struct InputState {
    /// Pressed CIDs, each with the `Keys` action pressed for it, so it is released even
    /// after the bindings changed.
    held: Vec<(u16, Option<Action>)>,
    /// The one button that gets raw XY: its CID and action, as pressed, and the sums of
    /// dx and dy.
    owner: Option<Owner>,
    thumb_acc: i32,
}

impl InputState {
    /// Diff the pressed CIDs against the last set.
    pub fn buttons(&mut self, b: &Bindings, cids: [u16; 4]) -> Vec<Intent> {
        let now: Vec<u16> = cids.into_iter().filter(|&c| c != 0).collect();
        let mut out = Vec::new();
        let held = std::mem::take(&mut self.held);
        for (cid, keys) in held.iter().filter(|(c, _)| !now.contains(c)) {
            out.extend(keys.clone().map(Intent::Release));
            self.release_owner(b, *cid, &mut out);
        }
        let mut new_held: Vec<_> = held.into_iter().filter(|(c, _)| now.contains(c)).collect();
        let pressed: Vec<u16> = now
            .iter()
            .copied()
            .filter(|c| !new_held.iter().any(|(h, _)| h == c))
            .collect();
        for cid in &pressed {
            let mut keys = None;
            match b.buttons.get(cid) {
                Some(a @ Action::Keys { .. }) => {
                    out.push(Intent::Press(a.clone()));
                    keys = Some(a.clone());
                }
                Some(a) if wants_raw_xy(a) => {
                    self.owner.get_or_insert(Owner {
                        cid: *cid,
                        action: a.clone(),
                        dx: 0,
                        dy: 0,
                    });
                }
                Some(a) => out.push(Intent::Tap(a.clone())),
                // Not ours: its release may never come (a control that is undiverted now).
                None => continue,
            }
            new_held.push((*cid, keys));
        }
        self.held = new_held;
        out
    }

    /// The raw-XY owner was released: fire its gesture, if any, and free the slot.
    fn release_owner(&mut self, b: &Bindings, cid: u16, out: &mut Vec<Intent>) {
        let Some(owner) = self.owner.take_if(|o| o.cid == cid) else {
            return;
        };
        if let Action::Gestures(g) = &owner.action {
            let dir = direction(owner.dx, owner.dy, b.threshold);
            out.extend(
                g.resolve(dir)
                    .filter(|a| *a != Action::Default)
                    .map(Intent::Tap),
            );
        }
    }

    pub fn raw_xy(&mut self, dx: i16, dy: i16) -> Vec<Intent> {
        let (dx, dy) = (i32::from(dx), i32::from(dy));
        let Some(owner) = self.owner.as_mut() else {
            return Vec::new();
        };
        // The action it had when pressed, so a switch cannot change its meaning half way.
        match owner.action {
            Action::Gestures(_) => {
                owner.dx += dx;
                owner.dy += dy;
                Vec::new()
            }
            Action::Pan if dx != 0 || dy != 0 => vec![Intent::Scroll {
                vertical_hi: -dy * PAN_HI_PER_COUNT,
                horizontal_hi: dx * PAN_HI_PER_COUNT,
            }],
            Action::Zoom => {
                let sy = &mut owner.dy;
                *sy += dy;
                let mut out = Vec::new();
                while sy.abs() >= ZOOM_COUNTS_PER_STEP {
                    // Up (dy < 0) zooms in.
                    out.push(Intent::Zoom(-sy.signum()));
                    *sy -= sy.signum() * ZOOM_COUNTS_PER_STEP;
                }
                out
            }
            _ => Vec::new(),
        }
    }

    pub fn thumb(&mut self, b: &Bindings, rotation: i16, start: bool) -> Vec<Intent> {
        let Some(t) = &b.thumb else {
            return Vec::new();
        };
        if start {
            self.thumb_acc = 0;
        }
        let sign = if THUMB_RIGHT_IS_NEGATIVE { -1 } else { 1 };
        self.thumb_acc += sign * i32::from(rotation);
        let interval = i32::from(t.interval.max(1));
        let mut out = Vec::new();
        while self.thumb_acc.abs() >= interval {
            let side = if self.thumb_acc > 0 {
                &t.right
            } else {
                &t.left
            };
            out.extend(side.clone().map(Intent::Tap));
            self.thumb_acc -= self.thumb_acc.signum() * interval;
        }
        out
    }

    /// Nothing is held and no gesture is under way.
    pub fn is_idle(&self) -> bool {
        self.held.is_empty() && self.owner.is_none()
    }

    /// New bindings under a switch: what is held on a control they no longer divert goes up and
    /// is forgotten, and so does a gesture on it, because its release will not be reported.
    /// What stays diverted goes on with the action it was pressed with.
    pub fn drop_undiverted(&mut self, b: &Bindings) -> Vec<Intent> {
        let mut out = Vec::new();
        let (kept, gone): (Vec<_>, Vec<_>) = std::mem::take(&mut self.held)
            .into_iter()
            .partition(|(cid, _)| b.buttons.contains_key(cid));
        out.extend(
            gone.into_iter()
                .filter_map(|(_, keys)| keys)
                .map(Intent::Release),
        );
        self.held = kept;
        self.owner.take_if(|o| !b.buttons.contains_key(&o.cid));
        out
    }

    /// Link down, host switch or shutdown: release held keys, drop any gesture unfired.
    pub fn reset(&mut self, _b: &Bindings) -> Vec<Intent> {
        let out = self
            .held
            .iter()
            .filter_map(|(_, keys)| keys.clone())
            .map(Intent::Release)
            .collect();
        *self = InputState::default();
        out
    }
}

/// Logiops gesture model: below `threshold` it is a click, a tie goes vertical.
fn direction(dx: i32, dy: i32, threshold: u16) -> Direction {
    if dx.abs().max(dy.abs()) < i32::from(threshold) {
        Direction::None
    } else if dx.abs() > dy.abs() {
        if dx > 0 {
            Direction::Right
        } else {
            Direction::Left
        }
    } else if dy < 0 {
        Direction::Up
    } else {
        Direction::Down
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidra_config::Config;

    const EXAMPLE_CONFIG: &str = include_str!("../../../tests/fixtures/example-config.toml");
    const THRESHOLD: u16 = 50;
    const GESTURE: u16 = 0xC3;

    fn keys(names: &[&str]) -> Action {
        Action::Keys {
            keys: names.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    fn example() -> Bindings {
        let cfg: Config = toml::from_str(EXAMPLE_CONFIG).unwrap();
        Bindings::compile(&cfg.devices["12345678"].default, THRESHOLD)
    }

    fn with_button(cid: u16, a: Action) -> Bindings {
        Bindings {
            buttons: BTreeMap::from([(cid, a)]),
            thumb: None,
            threshold: THRESHOLD,
        }
    }

    /// Press the gesture button, move by `moves`, release; the intents of the release.
    fn gesture(moves: &[(i16, i16)]) -> Vec<Intent> {
        let (b, mut st) = (example(), InputState::default());
        st.buttons(&b, [GESTURE, 0, 0, 0]);
        for &(dx, dy) in moves {
            assert!(st.raw_xy(dx, dy).is_empty());
        }
        st.buttons(&b, [0; 4])
    }

    #[test]
    fn keys_held_while_button_held() {
        let (b, mut st) = (example(), InputState::default());
        let back = keys(&["KEY_LEFTALT", "KEY_LEFT"]);
        assert_eq!(
            st.buttons(&b, [0x53, 0, 0, 0]),
            [Intent::Press(back.clone())]
        );
        assert!(st.buttons(&b, [0x53, 0, 0, 0]).is_empty());
        assert_eq!(st.buttons(&b, [0; 4]), [Intent::Release(back)]);
    }

    #[test]
    fn gesture_directions() {
        type Case = (&'static [(i16, i16)], &'static [&'static str]);
        let cases: [Case; 6] = [
            (
                &[(0, -30), (0, -30)],
                &["KEY_LEFTCTRL", "KEY_LEFTSHIFT", "KEY_T"],
            ),
            (&[(70, -60)], &["KEY_LEFTCTRL", "KEY_LEFTALT", "KEY_RIGHT"]),
            (
                &[(-40, 5), (-40, 5)],
                &["KEY_LEFTCTRL", "KEY_LEFTALT", "KEY_LEFT"],
            ),
            (&[(0, 60)], &["KEY_LEFTMETA", "KEY_D"]),
            (&[(49, 0)], &["KEY_LEFTMETA"]),
            (&[(50, 50)], &["KEY_LEFTMETA", "KEY_D"]),
        ];
        for (moves, want) in cases {
            assert_eq!(gesture(moves), [Intent::Tap(keys(want))], "{moves:?}");
        }
    }

    #[test]
    fn gesture_direction_without_action_emits_nothing() {
        let g = hidra_config::Gestures {
            up: Some(Box::new(keys(&["KEY_A"]))),
            ..Default::default()
        };
        let b = with_button(GESTURE, Action::Gestures(g));
        let mut st = InputState::default();
        st.buttons(&b, [GESTURE, 0, 0, 0]);
        st.raw_xy(0, 90);
        assert!(st.buttons(&b, [0; 4]).is_empty());
    }

    #[test]
    fn pan_scrolls_both_axes() {
        let b = with_button(GESTURE, Action::Pan);
        let mut st = InputState::default();
        assert!(st.buttons(&b, [GESTURE, 0, 0, 0]).is_empty());
        assert_eq!(
            st.raw_xy(4, -2),
            [Intent::Scroll {
                vertical_hi: 6,
                horizontal_hi: 12
            }]
        );
        assert!(st.buttons(&b, [0; 4]).is_empty());
        assert!(st.raw_xy(4, -2).is_empty());
    }

    #[test]
    fn zoom_steps() {
        let b = with_button(GESTURE, Action::Zoom);
        let mut st = InputState::default();
        st.buttons(&b, [GESTURE, 0, 0, 0]);
        let out: Vec<Intent> = (0..3).flat_map(|_| st.raw_xy(0, -40)).collect();
        assert_eq!(out, [Intent::Zoom(1), Intent::Zoom(1)]);
        // Remainder (-20) is kept: 30 more counts up make a third step.
        assert_eq!(st.raw_xy(0, -30), [Intent::Zoom(1)]);
        assert_eq!(st.raw_xy(0, 120), [Intent::Zoom(-1), Intent::Zoom(-1)]);
    }

    fn thumb_bindings() -> Bindings {
        example()
    }

    #[test]
    fn thumb_interval() {
        let (b, mut st) = (thumb_bindings(), InputState::default());
        let right = keys(&["KEY_VOLUMEUP"]);
        let left = keys(&["KEY_VOLUMEDOWN"]);
        assert!(st.thumb(&b, -1, false).is_empty());
        assert_eq!(st.thumb(&b, -1, false), [Intent::Tap(right.clone())]);
        assert_eq!(st.thumb(&b, -3, false), [Intent::Tap(right.clone())]);
        // Remainder is 1; a new stroke discards it.
        assert!(st.thumb(&b, -1, true).is_empty());
        assert_eq!(st.thumb(&b, -1, false), [Intent::Tap(right)]);
        assert_eq!(st.thumb(&b, 2, true), [Intent::Tap(left)]);
    }

    #[test]
    fn reset_mid_gesture_fires_nothing() {
        let (b, mut st) = (example(), InputState::default());
        st.buttons(&b, [GESTURE, 0, 0, 0]);
        st.raw_xy(0, -90);
        assert!(st.reset(&b).is_empty());
        assert!(st.buttons(&b, [0; 4]).is_empty());
    }

    #[test]
    fn reset_releases_held_keys() {
        let (b, mut st) = (example(), InputState::default());
        st.buttons(&b, [0x53, 0x56, 0, 0]);
        assert_eq!(
            st.reset(&b),
            [
                Intent::Release(keys(&["KEY_LEFTALT", "KEY_LEFT"])),
                Intent::Release(keys(&["KEY_LEFTALT", "KEY_RIGHT"])),
            ]
        );
        assert!(st.reset(&b).is_empty());
    }

    #[test]
    fn thumb_without_actions_is_not_bound() {
        let s = Settings {
            thumbwheel: Some(ThumbWheelCfg {
                inverted: true,
                interval: 2,
                left: None,
                right: None,
            }),
            ..Settings::default()
        };
        assert!(Bindings::compile(&s, THRESHOLD).thumb.is_none());
        assert!(Bindings::none().thumb.is_none());
    }

    #[test]
    fn default_action_is_dropped() {
        let s = Settings {
            buttons: BTreeMap::from([("0x0053".to_string(), Action::Default)]),
            ..Settings::default()
        };
        let b = Bindings::compile(&s, THRESHOLD);
        assert!(b.buttons.is_empty());
        assert!(
            InputState::default()
                .buttons(&b, [0x53, 0, 0, 0])
                .is_empty()
        );
    }

    #[test]
    fn non_key_action_taps_on_press() {
        let b = with_button(0x56, Action::SmartshiftToggle);
        let mut st = InputState::default();
        assert_eq!(
            st.buttons(&b, [0x56, 0, 0, 0]),
            [Intent::Tap(Action::SmartshiftToggle)]
        );
        assert!(st.buttons(&b, [0; 4]).is_empty());
    }

    #[test]
    fn release_after_rebind_still_releases() {
        let (b, mut st) = (example(), InputState::default());
        let back = keys(&["KEY_LEFTALT", "KEY_LEFT"]);
        st.buttons(&b, [0x53, 0, 0, 0]);
        assert_eq!(
            st.buttons(&Bindings::none(), [0; 4]),
            [Intent::Release(back.clone())]
        );
        st.buttons(&b, [0x53, 0, 0, 0]);
        assert_eq!(st.reset(&Bindings::none()), [Intent::Release(back)]);
    }

    #[test]
    fn thumb_default_sides_not_bound() {
        let thumb = |left, right| Settings {
            thumbwheel: Some(ThumbWheelCfg {
                inverted: false,
                interval: 2,
                left,
                right,
            }),
            ..Settings::default()
        };
        let d = Some(Action::Default);
        assert!(
            Bindings::compile(&thumb(d.clone(), d.clone()), THRESHOLD)
                .thumb
                .is_none()
        );
        let t = Bindings::compile(&thumb(d, Some(Action::Pan)), THRESHOLD)
            .thumb
            .unwrap();
        assert_eq!((t.left, t.right), (None, Some(Action::Pan)));
    }

    #[test]
    fn second_raw_xy_button_does_not_steal() {
        let mut b = example();
        b.buttons.insert(0xC4, Action::Pan);
        let mut st = InputState::default();
        st.buttons(&b, [GESTURE, 0, 0, 0]);
        assert!(st.buttons(&b, [GESTURE, 0xC4, 0, 0]).is_empty());
        assert!(st.raw_xy(0, -90).is_empty());
        // Releasing the non-owner leaves the gesture running.
        assert!(st.buttons(&b, [GESTURE, 0, 0, 0]).is_empty());
        assert_eq!(
            st.buttons(&b, [0; 4]),
            [Intent::Tap(keys(&[
                "KEY_LEFTCTRL",
                "KEY_LEFTSHIFT",
                "KEY_T"
            ]))]
        );
    }

    #[test]
    fn owner_release_frees_raw_xy_for_next_button() {
        let mut b = example();
        b.buttons.insert(0xC4, Action::Pan);
        let mut st = InputState::default();
        st.buttons(&b, [GESTURE, 0, 0, 0]);
        st.buttons(&b, [0; 4]);
        st.buttons(&b, [0xC4, 0, 0, 0]);
        assert_eq!(
            st.raw_xy(1, 0),
            [Intent::Scroll {
                vertical_hi: 0,
                horizontal_hi: 3
            }]
        );
    }

    #[test]
    fn a_control_that_is_not_bound_is_not_held() {
        let mut st = InputState::default();
        assert!(st.buttons(&Bindings::none(), [0x53, 0, 0, 0]).is_empty());
        assert!(st.is_idle(), "its release may never be reported");
    }

    #[test]
    fn new_bindings_release_what_they_no_longer_divert() {
        let mut old = with_button(0x53, keys(&["KEY_A"]));
        old.buttons.insert(0x56, Action::Pan);
        let mut st = InputState::default();
        st.buttons(&old, [0x53, 0x56, 0, 0]);
        let mut new = with_button(0x56, Action::Pan);
        let out = st.drop_undiverted(&new);
        assert_eq!(out, [Intent::Release(keys(&["KEY_A"]))]);
        assert!(!st.is_idle(), "0x56 is still held and still diverted");
        new.buttons.clear();
        assert!(st.drop_undiverted(&new).is_empty());
        assert!(st.is_idle());
    }

    #[test]
    fn a_gesture_keeps_its_meaning_through_a_switch() {
        let old = with_button(GESTURE, Action::Pan);
        let mut st = InputState::default();
        st.buttons(&old, [GESTURE, 0, 0, 0]);
        // The control is bound as a zoom now, and is still diverted.
        let new = with_button(GESTURE, Action::Zoom);
        assert!(st.drop_undiverted(&new).is_empty());
        assert_eq!(
            st.raw_xy(1, 0),
            [Intent::Scroll {
                vertical_hi: 0,
                horizontal_hi: 3
            }]
        );
        // And one on a control that is not diverted any more is dropped.
        let none = with_button(0x53, Action::Pan);
        st.drop_undiverted(&none);
        assert!(st.raw_xy(1, 0).is_empty());
        assert!(st.is_idle());
    }
}
