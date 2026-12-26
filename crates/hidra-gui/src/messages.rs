//! Plain words for the errors the daemon and the bus can return. Text not listed here is
//! never shown: a fixed line takes its place, and the callers log the original.

use crate::client::NO_ANSWER;
use hidra_config::lang::{Text, tr, trf, txt};
use hidra_config::{
    ImportError, PROBLEM_CONFIG, PROBLEM_CONFLICT, PROBLEM_INPUT, PROBLEM_RECEIVER,
};

/// What the daemon's own errors are called (`ApiError`); anything else on the bus is
/// systemd's, the bus's or zbus's, and its text may carry a path or an address.
const DAEMON_ERRORS: &str = "io.github.giorgiomedico.Hidra1.Error.";
/// For a bus error that is not the daemon's and has no line of its own.
pub const BUS_GENERIC: Text = txt("Hidra cannot talk to the service.");
/// For an error of the daemon on a change that has no line of its own.
pub const REFUSED: Text = txt("The service refused the change.");
/// For an entry of a device's `errors` that has no line of its own.
const NOT_APPLIED: Text = txt("Some saved settings were not applied.");

/// A D-Bus error by the last part of its name (the daemon's own and the bus's).
const BY_NAME: [(&str, Text); 5] = [
    ("UnknownDevice", txt("The device is no longer available.")),
    (
        "BadJson",
        txt("The service did not understand the request."),
    ),
    ("ServiceUnknown", txt("The Hidra service is not running.")),
    ("NameHasNoOwner", txt("The Hidra service is not running.")),
    ("NoReply", NO_ANSWER),
];

const NOT_SAVED: Text = txt("The settings could not be saved.");

/// The daemon's texts for a whole message, by a part of it. Some carry a file path.
const BY_TEXT: [(&str, Text); 8] = [
    (
        "config is read-only",
        txt("The service cannot save the settings: the configuration was not usable at startup."),
    ),
    ("cannot save ", NOT_SAVED),
    // An import copies the config file first; nothing is changed if that fails.
    ("cannot back up ", NOT_SAVED),
    (
        "worker is gone",
        txt("Settings saved, but not sent to the device. Reconnect it."),
    ),
    (
        "unknown: connect the device first",
        txt("Connect the device to change this setting."),
    ),
    (
        "no profile for this app",
        txt("This application has no profile any more."),
    ),
    (
        "application profiles per device",
        txt("A device cannot have more application profiles."),
    ),
    // `ImportSettings` says it with other words.
    (
        "too many app profiles",
        txt("A device cannot have more application profiles."),
    ),
];

/// The step that is the whole setup of a device.
const SETUP: &str = "setup";
/// What a failed step was, as the daemon names it in `"{what}: {cause}"`.
const WHATS: [(&str, Text); 6] = [
    (SETUP, txt("Settings")),
    ("dpi", txt("DPI")),
    ("smartshift", txt("SmartShift")),
    ("wheel", txt("Wheel")),
    ("main wheel", txt("Wheel")),
    ("thumb wheel", txt("Thumb wheel")),
];
const CONTROL_PREFIX: &str = "control ";
const A_KEY: Text = txt("Button");

const NO_REPLY: &str = "timed out waiting";
const REFUSAL: &str = "HID++";
/// The cause of a failed step (`hidpp::Error`'s text), by a part of it.
const CAUSES: [(&str, Text); 6] = [
    (NO_REPLY, txt("{setting}: the device did not answer.")),
    (
        "device disconnected",
        txt("{setting}: the device disconnected."),
    ),
    (REFUSAL, txt("{setting}: the device refused the value.")),
    (
        "feature 0x",
        txt("{setting}: the device does not support this feature."),
    ),
    (
        "malformed report",
        txt("{setting}: unexpected answer from the device."),
    ),
    (
        "I/O error",
        txt("{setting}: communication error with the device."),
    ),
];

pub const NOT_SETTINGS: Text = txt("This is not a Hidra settings file.");
const NEWER_VERSION: Text =
    txt("This file comes from a newer version of Hidra. Update Hidra and try again.");

/// Why a file is refused as settings, for the user.
pub fn import_refusal(e: &ImportError) -> Text {
    match e {
        ImportError::NotSettings(_) => NOT_SETTINGS,
        ImportError::NewerVersion => NEWER_VERSION,
    }
}

/// `text` from the daemon or the bus, in plain words. `name` is the D-Bus error name;
/// without one, `text` is an entry of a device's `errors`.
pub fn plain(name: Option<&str>, text: &str) -> String {
    let foreign = name.is_some_and(|n| !n.starts_with(DAEMON_ERRORS));
    let last = name.and_then(|n| n.rsplit('.').next());
    let named = BY_NAME.iter().find(|(n, _)| Some(*n) == last);
    let listed = BY_TEXT.iter().find(|(part, _)| text.contains(part));
    if foreign && named.is_none() {
        return BUS_GENERIC.tr().to_string();
    }
    named
        .or(listed)
        .map(|(_, say)| say.tr().to_string())
        .or_else(|| step_failure(text))
        .unwrap_or_else(|| {
            let unknown = if name.is_some() {
                REFUSED.tr()
            } else {
                NOT_APPLIED.tr()
            };
            unknown.to_string()
        })
}

/// One line per `ListProblems` code: what is wrong and what to do about it. A code this
/// version does not know is left out.
pub fn problems_text(codes: &[String]) -> String {
    let lines: Vec<String> = codes.iter().filter_map(|c| problem(c)).collect();
    lines.join("\n")
}

fn problem(code: &str) -> Option<String> {
    if let Some(program) = code.strip_prefix(PROBLEM_CONFLICT) {
        let program = if program == "solaar" {
            "Solaar"
        } else {
            program
        };
        return Some(trf(
            "{program} is open too and controls the same mouse. Close it to avoid conflicts.",
            &[("program", &program)],
        ));
    }
    let text = match code {
        PROBLEM_RECEIVER => tr(
            "Hidra is not allowed to use the receiver or the Bluetooth mouse. Reinstall Hidra and restart the computer.",
        ),
        PROBLEM_INPUT => tr(
            "Hidra cannot send keys and scrolling, so the button actions do not work. Reinstall Hidra and restart the computer.",
        ),
        PROBLEM_CONFIG => tr(
            "Your saved settings could not be read, so Hidra started with new ones. The old file was kept.",
        ),
        _ => return None,
    };
    Some(text.to_string())
}

/// "dpi: timed out waiting for the device" and the like.
fn step_failure(text: &str) -> Option<String> {
    let (what, cause) = text.split_once(": ")?;
    let what = if what.starts_with(CONTROL_PREFIX) {
        A_KEY
    } else {
        WHATS.iter().find(|(w, _)| *w == what)?.1
    };
    // A setup fails while it reads the device: there is no value that could be refused.
    let cause = if text.starts_with(SETUP) && cause.contains(REFUSAL) {
        NO_REPLY
    } else {
        cause
    };
    let sentence = CAUSES.iter().find(|(part, _)| cause.contains(part))?.1;
    Some(sentence.trf(&[("setting", &what.tr())]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidra_config::lang::with_language;

    const ERROR: &str = "io.github.giorgiomedico.Hidra1.Error";

    #[test]
    fn too_many_profiles_has_one_line_for_adding_and_for_importing() {
        let say = |t: &str| plain(Some(&format!("{ERROR}.Invalid")), t);
        let line = "A device cannot have more application profiles.";
        assert_eq!(say("at most 64 application profiles per device"), line);
        // What an import of more than the limit answers.
        assert_eq!(say("too many app profiles"), line);
    }

    #[test]
    fn named_errors() {
        let say = |n: &str, t: &str| plain(Some(&format!("{ERROR}.{n}")), t);
        // The daemon's message for UnknownDevice is only the id.
        assert_eq!(say("UnknownDevice", "TEST0001"), BY_NAME[0].1.tr());
        assert_eq!(
            say("BadJson", "expected value at line 1"),
            BY_NAME[1].1.tr()
        );
        assert_eq!(
            plain(
                Some("org.freedesktop.DBus.Error.ServiceUnknown"),
                "The name is not activatable"
            ),
            "The Hidra service is not running."
        );
        assert_eq!(
            plain(Some("org.freedesktop.DBus.Error.NoReply"), ""),
            NO_ANSWER.tr()
        );
    }

    #[test]
    fn saving_errors_hide_the_path() {
        let io = |t: &str| plain(Some(&format!("{ERROR}.Io")), t);
        assert_eq!(
            io("cannot save /home/a/.config/hidra/config.toml: Permission denied (os error 13)"),
            "The settings could not be saved."
        );
        assert!(
            io("config is read-only (the config file was unusable at startup); settings not saved")
                .starts_with("The service cannot save")
        );
        assert!(io("saved, but the device worker is gone").contains("Reconnect it"));
    }

    #[test]
    fn import_errors_in_plain_words() {
        let say = |e| import_refusal(&e).tr();
        assert_eq!(
            say(ImportError::NotSettings("expected value at line 1".into())),
            "This is not a Hidra settings file."
        );
        assert!(say(ImportError::NewerVersion).starts_with("This file comes from a newer"));
        let io = |t: &str| plain(Some(&format!("{ERROR}.Io")), t);
        assert_eq!(
            io("cannot back up /home/a/.config/hidra/config.toml: No space left on device"),
            "The settings could not be saved."
        );
        // The worker text is the daemon's, and says the settings were kept.
        assert!(io("saved, but the device worker is gone").starts_with("Settings saved"));
    }

    #[test]
    fn device_not_seen_yet() {
        let t = "capabilities of TEST0001 unknown: connect the device first";
        assert_eq!(
            plain(Some(&format!("{ERROR}.Invalid")), t),
            "Connect the device to change this setting."
        );
        assert!(
            plain(None, "DPI range of X unknown: connect the device first").starts_with("Connect")
        );
    }

    #[test]
    fn failed_steps_name_the_setting() {
        assert_eq!(
            plain(None, "dpi: timed out waiting for the device"),
            "DPI: the device did not answer."
        );
        assert_eq!(
            plain(None, "setup: timed out waiting for the device"),
            "Settings: the device did not answer."
        );
        // No value was sent.
        assert_eq!(
            plain(None, "setup: HID++ 2.0 error code 0x05"),
            "Settings: the device did not answer."
        );
        assert_eq!(
            plain(None, "control 0x00c3: HID++ 2.0 error code 0x05"),
            "Button: the device refused the value."
        );
        assert_eq!(
            plain(
                None,
                "thumb wheel: feature 0x2150 not supported by the device"
            ),
            "Thumb wheel: the device does not support this feature."
        );
        assert_eq!(
            plain(None, "main wheel: device disconnected"),
            "Wheel: the device disconnected."
        );
        assert_eq!(
            plain(None, "smartshift: malformed report: short"),
            "SmartShift: unexpected answer from the device."
        );
        assert!(
            plain(None, "wheel: I/O error: broken pipe").starts_with("Wheel: communication error")
        );
    }

    #[test]
    fn unknown_text_is_never_shown() {
        for t in [
            "could not apply dpi",
            "dpi: dpi 1525 is not supported by the device",
            "buttons.0x00C4: unknown key name KEY_X",
            "dropped saved smartshift: threshold 0 is outside 1..=254",
            "a: b: c",
            "",
        ] {
            assert_eq!(plain(None, t), NOT_APPLIED.tr(), "{t}");
        }
        assert_eq!(
            plain(
                Some(&format!("{ERROR}.Invalid")),
                "dpi: dpi 1525 is not supported by the device"
            ),
            REFUSED.tr()
        );
    }

    #[test]
    fn bus_errors_that_are_not_the_daemons_are_generic() {
        for (name, text) in [
            (
                "org.freedesktop.DBus.Error.AccessDenied",
                "denied for /run/user/1000/bus",
            ),
            ("org.freedesktop.DBus.Error.UnknownMethod", "no such method"),
            ("x.y.Odd", "words"),
        ] {
            assert_eq!(plain(Some(name), text), BUS_GENERIC.tr());
        }
        // Still named: the bus's own "daemon not there" and "no answer".
        assert_eq!(
            plain(Some("org.freedesktop.DBus.Error.ServiceUnknown"), "x"),
            "The Hidra service is not running."
        );
        assert!(!BUS_GENERIC.tr().contains('/'));
    }

    #[test]
    fn problems_say_what_to_do() {
        let say = |codes: &[&str]| {
            let codes: Vec<String> = codes.iter().map(|c| (*c).to_string()).collect();
            problems_text(&codes)
        };
        let conflicts = ["conflict:logid", "a-newer-code", "conflict:solaar"];
        assert_eq!(say(&[]), "");
        assert_eq!(
            say(&["receiver-no-access"]),
            "Hidra is not allowed to use the receiver or the Bluetooth mouse. Reinstall Hidra and \
             restart the computer."
        );
        assert_eq!(
            say(&["input-no-access"]),
            "Hidra cannot send keys and scrolling, so the button actions do not work. Reinstall \
             Hidra and restart the computer."
        );
        assert_eq!(
            say(&["config-set-aside"]),
            "Your saved settings could not be read, so Hidra started with new ones. The old file \
             was kept."
        );
        assert_eq!(
            say(&conflicts),
            "logid is open too and controls the same mouse. Close it to avoid conflicts.\n\
             Solaar is open too and controls the same mouse. Close it to avoid conflicts."
        );
        with_language("it", || {
            assert_eq!(
                say(&["receiver-no-access"]),
                "Hidra non ha il permesso di usare il ricevitore o il mouse Bluetooth. Reinstalla \
                 Hidra e riavvia il computer."
            );
            assert_eq!(
                say(&["input-no-access"]),
                "Hidra non può inviare tasti e scorrimento, quindi le azioni dei tasti non \
                 funzionano. Reinstalla Hidra e riavvia il computer."
            );
            assert_eq!(
                say(&conflicts),
                "È aperto anche logid, che comanda lo stesso mouse. Chiudilo per evitare \
                 conflitti.\n\
                 È aperto anche Solaar, che comanda lo stesso mouse. Chiudilo per evitare \
                 conflitti."
            );
        });
    }

    #[test]
    fn failed_steps_in_italian() {
        with_language("it", || {
            assert_eq!(
                plain(None, "thumb wheel: timed out waiting for the device"),
                "Rotella laterale: il dispositivo non ha risposto."
            );
            assert_eq!(
                plain(None, "control 0x00c3: device disconnected"),
                "Tasto: il dispositivo si è disconnesso."
            );
        });
    }

    #[test]
    fn nothing_mapped_shows_a_path_or_a_command() {
        let samples = [
            "cannot save /home/a/b: denied",
            "config is read-only (see config.toml)",
            "dpi: timed out waiting for the device",
            "dpi: feature 0x2201 not supported by the device",
        ];
        let all = BY_NAME
            .iter()
            .chain(&BY_TEXT)
            .map(|(_, s)| s.tr().to_string());
        let mapped = samples.iter().map(|t| plain(None, t)).chain(all);
        for s in mapped {
            for bad in ["/", "systemctl", "README", "toml", "hidraw"] {
                assert!(!s.contains(bad), "{s}");
            }
        }
    }
}
