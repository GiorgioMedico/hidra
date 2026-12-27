//! Low-battery monitor and the desktop notice it triggers.

use crate::state::battery_view;
use hidpp::features::battery::{Battery, BatteryLevel};
use hidra_config::lang::{load_choice, set_current, set_current_in, tr, trf};
use hidra_config::{BATTERY_LOW_PERCENT, BATTERY_REARM_PERCENT};
use zbus::{Connection, Proxy, Variant};

const APP_NAME: &str = "Hidra";
const APP_ICON: &str = "io.github.giorgiomedico.Hidra";
const NOTIFY_DEST: &str = "org.freedesktop.Notifications";
const NOTIFY_PATH: &str = "/org/freedesktop/Notifications";
const SYSTEMD_DEST: &str = "org.freedesktop.systemd1";
const SYSTEMD_PATH: &str = "/org/freedesktop/systemd1";
const SYSTEMD_MANAGER: &str = "org.freedesktop.systemd1.Manager";
/// Let the notification server pick the timeout.
const EXPIRE_DEFAULT_MS: i32 = -1;

/// Fires once per discharge: it re-arms when the device charges or recovers.
pub struct LowBattery {
    armed: bool,
}

impl Default for LowBattery {
    fn default() -> Self {
        LowBattery { armed: true }
    }
}

impl LowBattery {
    /// True exactly when a low-battery notice must be shown.
    pub fn observe(&mut self, b: &Battery) -> bool {
        if battery_view(b).is_charging() || b.percent >= BATTERY_REARM_PERCENT {
            self.armed = true;
            return false;
        }
        let low = b.percent <= BATTERY_LOW_PERCENT
            || matches!(b.level, BatteryLevel::Low | BatteryLevel::Critical);
        let fire = self.armed && low;
        if fire {
            self.armed = false;
        }
        fire
    }
}

/// Summary and body of the notice, in the app's words.
fn notice(name: &str, percent: u8) -> (&'static str, String) {
    (
        tr("Battery almost empty"),
        trf(
            "{device}: {percent}%",
            &[("device", &name), ("percent", &percent)],
        ),
    )
}

/// The variables of the session, `NAME=value`, as systemd has them now. Those of `hidrad` are
/// older: it can start before the desktop tells systemd the user's language.
async fn session_env(conn: &Connection) -> zbus::Result<Vec<String>> {
    let systemd = Proxy::new(conn, SYSTEMD_DEST, SYSTEMD_PATH, SYSTEMD_MANAGER).await?;
    systemd.get_property("Environment").await
}

fn variable(env: &[String], name: &str) -> Option<String> {
    let mut pairs = env.iter().filter_map(|v| v.split_once('='));
    pairs
        .find(|(n, _)| *n == name)
        .map(|(_, value)| value.to_string())
}

/// Shows the low-battery notice in the language chosen in the app, which may have changed
/// since the last one. Failure is logged, never fatal.
pub async fn notify_low(conn: &Connection, name: &str, percent: u8) {
    match session_env(conn).await {
        Ok(env) => set_current_in(load_choice(), |name| {
            variable(&env, name).or_else(|| std::env::var(name).ok())
        }),
        Err(e) => {
            eprintln!("hidrad: cannot read the session's language from systemd: {e}");
            set_current(load_choice());
        }
    }
    let (summary, body) = notice(name, percent);
    let args = (
        APP_NAME,
        0u32,
        APP_ICON,
        summary,
        body,
        Vec::<&str>::new(),
        std::collections::HashMap::<&str, Variant>::new(),
        EXPIRE_DEFAULT_MS,
    );
    let sent = conn
        .call_method(
            Some(NOTIFY_DEST),
            NOTIFY_PATH,
            Some(NOTIFY_DEST),
            "Notify",
            &args,
        )
        .await;
    if let Err(e) = sent {
        eprintln!("hidrad: cannot show the low-battery notice for {name}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidpp::features::battery::Charging;
    use hidra_config::lang::with_language;

    /// The words the app's battery page uses for the same state.
    #[test]
    fn notice_is_translated() {
        let body = "MX Master 3S: 9%".to_string();
        assert_eq!(
            notice("MX Master 3S", 9),
            ("Battery almost empty", body.clone())
        );
        with_language("it", || {
            assert_eq!(notice("MX Master 3S", 9), ("Batteria quasi scarica", body));
        });
    }

    #[test]
    fn variables_are_found_by_their_whole_name() {
        let env = ["LANGUAGE=it:en", "LANG=it_IT.UTF-8", "ODD", "A=b=c"].map(String::from);
        assert_eq!(variable(&env, "LANG").as_deref(), Some("it_IT.UTF-8"));
        assert_eq!(variable(&env, "LANGUAGE").as_deref(), Some("it:en"));
        assert_eq!(variable(&env, "A").as_deref(), Some("b=c"));
        assert_eq!(variable(&env, "LC_ALL"), None);
        assert_eq!(variable(&env, "ODD"), None);
    }

    fn battery(percent: u8, charging: Charging) -> Battery {
        Battery {
            percent,
            level: BatteryLevel::Good,
            charging,
        }
    }

    #[test]
    fn low_battery_notifies_once_and_rearms() {
        use Charging::{Charging as Yes, Discharging as No};
        let mut monitor = LowBattery::default();
        let steps = [
            (50, No, false),
            (10, No, true),
            (9, No, false),
            (5, No, false),
            (5, Yes, false),
            (30, No, false),
            (9, No, true),
        ];
        for (percent, charging, expect) in steps {
            assert_eq!(
                monitor.observe(&battery(percent, charging)),
                expect,
                "{percent}% {charging:?}"
            );
        }
    }

    #[test]
    fn low_level_fires_even_with_a_high_percentage() {
        let mut monitor = LowBattery::default();
        let b = Battery {
            percent: 15,
            level: BatteryLevel::Low,
            charging: Charging::Discharging,
        };
        assert!(monitor.observe(&b));
    }

    /// The decoder maps "no level bits" to Empty, so Empty alone says nothing.
    #[test]
    fn no_level_bits_at_50_is_not_low() {
        let mut monitor = LowBattery::default();
        let b = Battery {
            percent: 50,
            level: BatteryLevel::Empty,
            charging: Charging::Discharging,
        };
        assert!(!monitor.observe(&b));
    }

    /// At 50 % the re-arm rule already returns early; 15 % is where Empty would matter.
    #[test]
    fn no_level_bits_at_15_is_not_low() {
        let mut monitor = LowBattery::default();
        let b = Battery {
            percent: 15,
            level: BatteryLevel::Empty,
            charging: Charging::Discharging,
        };
        assert!(!monitor.observe(&b));
    }
}
