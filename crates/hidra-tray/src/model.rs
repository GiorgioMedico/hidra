//! What the top bar shows, as pure functions of what the daemon reported.

use hidra_config::lang::{Text, trf, txt};
use hidra_config::{BatteryView, DeviceView};

/// The widest label (`100%`), so the panel does not jiggle while it changes.
pub const LABEL_GUIDE: &str = "100%";
pub const SERVICE_DOWN: Text = txt("Service not running");
pub const LOADING: Text = txt("Loading…");
pub const NO_DEVICES: Text = txt("No devices");
pub const OPEN_APP: Text = txt("Open Hidra");
pub const QUIT: Text = txt("Quit");

/// What `hidrad` last told us.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    /// Not on the bus, or not answering.
    #[default]
    Down,
    /// On the bus, but the device list could not be read yet.
    Loading,
    Up(Vec<DeviceView>),
}

/// The online device with the lowest battery; offline devices and unknown levels are ignored.
pub fn lowest(devices: &[DeviceView]) -> Option<&BatteryView> {
    devices
        .iter()
        .filter(|d| d.online)
        .filter_map(|d| d.battery.as_ref())
        .min_by_key(|b| b.percent)
}

impl State {
    /// The text next to the icon; empty when no level is known.
    pub fn label(&self) -> String {
        match self {
            State::Up(devices) => {
                lowest(devices).map_or_else(String::new, |b| format!("{}%", b.percent))
            }
            State::Down | State::Loading => String::new(),
        }
    }

    /// One text per device row of the menu, in the daemon's order. A message row when
    /// there is nothing to list.
    pub fn lines(&self) -> Vec<String> {
        match self {
            State::Down => vec![SERVICE_DOWN.tr().to_string()],
            State::Loading => vec![LOADING.tr().to_string()],
            State::Up(d) if d.is_empty() => vec![NO_DEVICES.tr().to_string()],
            State::Up(d) => d.iter().map(device_line).collect(),
        }
    }

    pub fn has_devices(&self) -> bool {
        matches!(self, State::Up(d) if !d.is_empty())
    }
}

pub fn device_line(d: &DeviceView) -> String {
    let name = &d.name;
    match (&d.battery, d.online) {
        (_, false) => trf("{device}: not connected", &[("device", name)]),
        (None, true) => trf("{device}: connected", &[("device", name)]),
        (Some(b), true) if b.is_charging() => trf(
            "{device}: {percent}%, charging",
            &[("device", name), ("percent", &b.percent)],
        ),
        (Some(b), true) => trf(
            "{device}: {percent}%",
            &[("device", name), ("percent", &b.percent)],
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidra_config::lang::with_language;

    fn device(name: &str, online: bool, battery: Option<(u8, &str)>) -> DeviceView {
        let json = include_str!("../tests/fixtures/device.json");
        let mut d: DeviceView = serde_json::from_str(json).unwrap();
        d.name = name.into();
        d.online = online;
        d.battery = battery.map(|(percent, charging)| BatteryView {
            percent,
            level: "Good".into(),
            charging: charging.into(),
        });
        d
    }

    #[test]
    fn lowest_ignores_offline_and_unknown() {
        let list = vec![
            device("A", true, Some((80, "Discharging"))),
            device("B", false, Some((5, "Discharging"))),
            device("C", true, None),
            device("D", true, Some((30, "Charging"))),
        ];
        assert_eq!(lowest(&list).unwrap().percent, 30);
        assert!(lowest(&list[1..3]).is_none());
        assert!(lowest(&[]).is_none());
    }

    #[test]
    fn label_follows_the_lowest_device() {
        let s = State::Up(vec![
            device("A", true, Some((80, "Discharging"))),
            device("D", true, Some((30, "Charging"))),
        ]);
        assert_eq!(s.label(), "30%");
        for s in [
            State::Down,
            State::Loading,
            State::Up(vec![]),
            State::Up(vec![device("A", false, None)]),
        ] {
            assert_eq!(s.label(), "");
        }
    }

    #[test]
    fn menu_lines() {
        let s = State::Up(vec![
            device("MX Master 3S", true, Some((50, "Discharging"))),
            device("MX Master 3S", true, Some((60, "Charging"))),
            device("Mouse", false, Some((5, "Discharging"))),
            device("Tastiera", true, None),
        ]);
        assert_eq!(
            s.lines(),
            [
                "MX Master 3S: 50%",
                "MX Master 3S: 60%, charging",
                "Mouse: not connected",
                "Tastiera: connected",
            ]
        );
        assert_eq!(State::Down.lines(), ["Service not running"]);
        assert_eq!(State::Loading.lines(), ["Loading…"]);
        assert_eq!(State::Up(vec![]).lines(), ["No devices"]);
        with_language("it", || {
            assert_eq!(
                s.lines(),
                [
                    "MX Master 3S: 50%",
                    "MX Master 3S: 60%, in carica",
                    "Mouse: non connesso",
                    "Tastiera: connesso",
                ]
            );
            assert_eq!(State::Down.lines(), ["Servizio non attivo"]);
            assert_eq!(State::Loading.lines(), ["Caricamento…"]);
            assert_eq!(State::Up(vec![]).lines(), ["Nessun dispositivo"]);
            assert_eq!((OPEN_APP.tr(), QUIT.tr()), ("Apri Hidra", "Esci"));
        });
        assert!(!State::Loading.has_devices());
        assert!(!State::Down.has_devices() && s.has_devices());
    }
}
