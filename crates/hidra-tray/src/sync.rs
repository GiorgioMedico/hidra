//! What to show and when to ask again, as a pure state machine. "Service not running" is
//! only for a daemon that is not on the bus; a failed read of a daemon that is there keeps
//! what was shown and is retried with a growing delay.

use crate::model::State;
use hidra_config::{DeviceView, retry_delay};
use std::time::Duration;

#[derive(Debug, Default)]
pub struct Tracker {
    shown: State,
    failures: u32,
}

impl Tracker {
    pub fn shown(&self) -> &State {
        &self.shown
    }

    /// The daemon left the bus (or was never there): nothing to retry.
    pub fn daemon_absent(&mut self) {
        self.shown = State::Down;
        self.failures = 0;
    }

    /// The daemon appeared or said something changed: the next failure starts the delays over.
    pub fn daemon_active(&mut self) {
        self.failures = 0;
        if self.shown == State::Down {
            self.shown = State::Loading;
        }
    }

    /// Records the answer of `ListDevices` from a daemon that is on the bus. Returns the
    /// delay after which to ask again, `None` when no retry is needed.
    pub fn answer(&mut self, list: Result<Vec<DeviceView>, String>) -> Option<Duration> {
        match list {
            Ok(devices) => {
                self.shown = State::Up(devices);
                self.failures = 0;
                None
            }
            Err(_) => {
                self.failures += 1;
                if !matches!(self.shown, State::Up(_)) {
                    self.shown = State::Loading;
                }
                Some(retry_delay(self.failures))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(name: &str) -> DeviceView {
        let json = include_str!("../tests/fixtures/device.json");
        let mut d: DeviceView = serde_json::from_str(json).unwrap();
        d.name = name.into();
        d
    }

    fn secs(n: u64) -> Option<Duration> {
        Some(Duration::from_secs(n))
    }

    #[test]
    fn first_failure_shows_loading_not_service_down() {
        let mut s = Tracker::default();
        s.daemon_active();
        assert_eq!(s.answer(Err("timeout".into())), secs(2));
        assert_eq!(s.shown(), &State::Loading);
        assert_eq!(s.answer(Err("timeout".into())), secs(4));
        assert_eq!(s.answer(Err("bad json".into())), secs(8));
        assert_eq!(s.shown(), &State::Loading);
    }

    #[test]
    fn a_failure_keeps_the_devices_already_shown() {
        let mut s = Tracker::default();
        s.daemon_active();
        assert_eq!(s.answer(Ok(vec![device("A")])), None);
        let before = s.shown().clone();
        assert_eq!(s.answer(Err("timeout".into())), secs(2));
        assert_eq!(s.shown(), &before);
    }

    #[test]
    fn success_stops_the_retries_and_resets_the_delay() {
        let mut s = Tracker::default();
        s.daemon_active();
        s.answer(Err("x".into()));
        s.answer(Err("x".into()));
        assert_eq!(s.answer(Ok(vec![])), None);
        assert_eq!(s.shown(), &State::Up(vec![]));
        assert_eq!(s.answer(Err("x".into())), secs(2));
    }

    #[test]
    fn a_change_signal_starts_the_delays_over() {
        let mut s = Tracker::default();
        s.daemon_active();
        s.answer(Err("x".into()));
        s.answer(Err("x".into()));
        s.daemon_active();
        assert_eq!(s.answer(Err("x".into())), secs(2));
    }

    #[test]
    fn only_a_missing_daemon_is_service_down() {
        let mut s = Tracker::default();
        assert_eq!(s.shown(), &State::Down);
        s.daemon_active();
        s.answer(Ok(vec![device("A")]));
        s.daemon_absent();
        assert_eq!(s.shown(), &State::Down);
        // Back on the bus but not answering: loading, not the old devices and not down.
        s.daemon_active();
        assert_eq!(s.shown(), &State::Loading);
        assert_eq!(s.answer(Err("x".into())), secs(2));
        assert_eq!(s.shown(), &State::Loading);
    }

    #[test]
    fn leaving_the_bus_forgets_the_failures() {
        let mut s = Tracker::default();
        s.daemon_active();
        s.answer(Err("x".into()));
        s.answer(Err("x".into()));
        s.daemon_absent();
        s.daemon_active();
        assert_eq!(s.answer(Err("x".into())), secs(2));
    }
}
