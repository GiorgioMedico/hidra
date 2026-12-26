//! A `logid.cfg` as an import: converted for the devices here, and what is left out said in
//! the words of the pages. Its words are someone else's text.

use super::Texts;
use super::shown::{Summary, shown, summarize};
use crate::buttons::descriptor_for;
use crate::gestures::TILES;
use crate::keys::file_key;
use crate::rows::format_cid;
use hidra_config::lang::{Text, tr, tr_device, trf, txt};
use hidra_config::{
    Config, ControlRef, Descriptor, DeviceConfig, DeviceView, Direction, FromLogid, LeftOut,
    LocalDevice, LogidError, Place, export_text, from_logid,
};
use std::collections::BTreeMap;
use std::rc::Rc;

/// This many lines of what is left out are shown, then how many there are more.
const LINES_MAX: usize = 100;

pub const NOT_LOGID: Text = txt("This is not a logiops settings file.");
const NOTHING_HERE: Text = txt("There are no settings for your devices in this file.");
const FILE: Text = txt("File");

/// The settings file texts to import and what the question says of them, or what to tell the
/// user.
pub fn converted(text: &str, devices: &[DeviceView]) -> Result<(Texts, Summary), Text> {
    let local: Vec<_> = devices.iter().map(local_device).collect();
    let got = convert(text, &local)?;
    // A half written wheel is completed from the mouse's own for a merge only.
    let bare = local.iter().map(|d| LocalDevice {
        wheel: None,
        thumbwheel: None,
        ..*d
    });
    let texts = Texts {
        merge: settings_file(&got.config)?,
        replace: Some(settings_file(
            &convert(text, &bare.collect::<Vec<_>>())?.config,
        )?),
    };
    let known = local.iter().map(|d| (d.id.to_string(), d.name.to_string()));
    let mut summary = summarize(&got.config, &known.collect());
    let descriptors: Vec<_> = devices
        .iter()
        .filter(|d| got.config.devices.contains_key(&d.id))
        .filter_map(|d| descriptor_for(&d.name))
        .collect();
    summary.left_out = lines(&got.left_out, &descriptors, &got.config.devices);
    Ok((texts, summary))
}

fn convert(text: &str, local: &[LocalDevice]) -> Result<FromLogid, Text> {
    from_logid(text, local, file_key).map_err(|e| {
        eprintln!("hidra: cannot import the logiops settings: {e:?}");
        match e {
            LogidError::Syntax { .. } => NOT_LOGID,
            LogidError::NoDeviceHere => NOTHING_HERE,
        }
    })
}

fn settings_file(config: &Config) -> Result<String, Text> {
    export_text(config).map_err(|e| {
        eprintln!("hidra: cannot write the converted settings: {e}");
        NOT_LOGID
    })
}

fn local_device(view: &DeviceView) -> LocalDevice<'_> {
    LocalDevice {
        id: &view.id,
        name: &view.name,
        dpi: view.caps.as_ref().and_then(|c| c.dpi.as_ref()),
        smartshift: view.settings.smartshift.as_ref(),
        wheel: view.settings.wheel.as_ref(),
        thumbwheel: view.settings.thumbwheel.as_ref(),
    }
}

/// One line for each thing left out: where, in the user's words, and the word of the file. If
/// the file sets more than one device of `set`, the line says which.
fn lines(
    left_out: &[LeftOut],
    descriptors: &[Rc<Descriptor>],
    set: &BTreeMap<String, DeviceConfig>,
) -> Vec<String> {
    let line = |item: &LeftOut| {
        let place = place_name(item.place, descriptors);
        let word = shown(&item.what);
        let said = trf(
            "{control}: {action}",
            &[("control", &place), ("action", &word)],
        );
        let device = item.device.as_deref().filter(|_| set.len() > 1);
        match device.and_then(|id| set.get(id)) {
            Some(device) => {
                let name = shown(&device.name);
                trf(
                    "{control}: {action}",
                    &[("control", &name), ("action", &said)],
                )
            }
            None => said,
        }
    };
    let mut lines: Vec<_> = left_out.iter().take(LINES_MAX).map(line).collect();
    if left_out.len() > LINES_MAX {
        lines.push(format!("… +{}", left_out.len() - LINES_MAX));
    }
    lines
}

fn place_name(place: Place, descriptors: &[Rc<Descriptor>]) -> String {
    let thumb = tr("Thumb wheel");
    match place {
        Place::File => FILE.tr().to_string(),
        Place::Device => tr("Device").to_string(),
        Place::Dpi => tr("DPI").to_string(),
        Place::SmartShift => tr("SmartShift").to_string(),
        Place::Wheel => tr("Wheel").to_string(),
        Place::ThumbWheel => thumb.to_string(),
        Place::ThumbLeft => toward(thumb, Direction::Left),
        Place::ThumbRight => toward(thumb, Direction::Right),
        Place::Button { cid, direction } => {
            let button = button_name(cid, descriptors);
            match direction {
                Some(direction) => toward(&button, direction),
                None => button,
            }
        }
    }
}

/// A control and the way it is moved.
fn toward(control: &str, direction: Direction) -> String {
    let side = TILES.iter().find(|(d, ..)| *d == direction);
    match side {
        Some((.., name)) => format!("{control}, {}", name.tr()),
        None => control.to_string(),
    }
}

/// As the Buttons page calls it.
fn button_name(cid: u16, descriptors: &[Rc<Descriptor>]) -> String {
    let mut controls = descriptors.iter().flat_map(|d| &d.controls);
    match controls.find(|c| c.control == ControlRef::Cid(cid)) {
        Some(control) => tr_device(&control.label).to_string(),
        None => trf("Button {id}", &[("id", &format_cid(cid))]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidra_config::{Action, ThumbWheelCfg, WheelCfg, parse_descriptor, parse_import};
    use std::path::Path;

    fn device() -> DeviceView {
        serde_json::from_str(include_str!("../../../tests/fixtures/device.json")).unwrap()
    }

    fn mx() -> Vec<Rc<Descriptor>> {
        let text = include_str!("../../../../../devices/mx-master-3s/device.toml");
        vec![Rc::new(parse_descriptor(Path::new("."), text).unwrap())]
    }

    fn left(list: &[(Place, &str)]) -> Vec<LeftOut> {
        let item = |(place, what): &(Place, &str)| LeftOut {
            device: None,
            place: *place,
            what: (*what).to_string(),
        };
        list.iter().map(item).collect()
    }

    #[test]
    fn the_file_becomes_a_settings_file_for_the_device_here() {
        let cfg = "devices: ({ name: \"MX Master 3S\"; dpi: 1225; smartshift: { on: false; }; \
                   buttons: ({ cid: 0x53; action: { type: \"Keypress\"; keys: [\"KEY_A\"]; }; }); });";
        let (text, summary) = converted(cfg, &[device()]).unwrap();
        let config = parse_import(&text.merge).unwrap();
        let settings = &config.devices["TEST0001"].default;
        assert_eq!(settings.dpi, Some(1250));
        assert_eq!(settings.smartshift, None);
        assert_eq!(settings.buttons.len(), 1);
        assert_eq!(summary.devices, "MX Master 3S");
        assert!(summary.commands.is_empty() && !summary.key_sequences);
        assert_eq!(summary.left_out, ["SmartShift: on = false"]);
    }

    /// Another mouse, beside the fixture's.
    fn other(id: &str, name: &str) -> DeviceView {
        DeviceView {
            id: id.to_string(),
            name: name.to_string(),
            ..device()
        }
    }

    #[test]
    fn with_more_than_one_device_each_line_says_which() {
        let entry = |name| format!("{{ name: \"{name}\"; smartshift: {{ on: false; }}; }}");
        let both = [device(), other("B", "MX Anywhere 3S")];
        let cfg = format!(
            "ignore: 1; devices: ({}, {});",
            entry("MX Master 3S"),
            entry("MX Anywhere 3S")
        );
        let (_, summary) = converted(&cfg, &both).unwrap();
        assert_eq!(
            summary.left_out,
            [
                "File: ignore",
                "MX Master 3S: SmartShift: on = false",
                "MX Anywhere 3S: SmartShift: on = false",
            ]
        );
        // The same mouse twice: a line for each.
        let twins = [device(), other("B", "MX Master 3S")];
        let cfg = format!("devices: ({});", entry("MX Master 3S"));
        let (_, summary) = converted(&cfg, &twins).unwrap();
        assert_eq!(
            summary.left_out,
            ["MX Master 3S: SmartShift: on = false"; 2]
        );
        // One set by the file, whatever else is connected: as for one.
        let (_, summary) = converted(&cfg, &both).unwrap();
        assert_eq!(summary.left_out, ["SmartShift: on = false"]);
    }

    #[test]
    fn what_the_file_does_not_write_stays_as_on_the_mouse() {
        let mut mine = device();
        mine.settings.wheel = Some(WheelCfg {
            high_res: false,
            inverted: true,
        });
        mine.settings.thumbwheel = Some(ThumbWheelCfg {
            inverted: true,
            interval: 7,
            left: Some(Action::Pan),
            right: None,
        });
        let cfg = "devices: ({ name: \"MX Master 3S\"; hiresscroll: true; \
                   thumbwheel: { invert: false; }; });";
        let (text, _) = converted(cfg, &[mine.clone()]).unwrap();
        let got = parse_import(&text.merge).unwrap().devices["TEST0001"]
            .default
            .clone();
        assert_eq!(
            got.wheel,
            Some(WheelCfg {
                high_res: true,
                inverted: true
            })
        );
        let thumb = got.thumbwheel.unwrap();
        assert_eq!((thumb.inverted, thumb.interval), (false, 7));
        assert_eq!(thumb.left, Some(Action::Pan));
        // Replacing takes the file alone.
        let replaced = parse_import(&text.replace.unwrap()).unwrap();
        let got = &replaced.devices["TEST0001"].default;
        assert!(!got.wheel.as_ref().unwrap().inverted);
        assert_eq!(got.thumbwheel.as_ref().unwrap().left, None);
    }

    #[test]
    fn a_file_that_cannot_be_imported_says_why() {
        let here = [device()];
        for (cfg, why) in [
            ("version = 1\n[devices.A]\n", NOT_LOGID),
            ("devices: ();", NOTHING_HERE),
        ] {
            assert_eq!(converted(cfg, &here).unwrap_err(), why, "{cfg}");
        }
        let cfg = "devices: ({ name: \"MX Master 3S\"; });";
        assert_eq!(converted(cfg, &[]).unwrap_err(), NOTHING_HERE);
    }

    #[test]
    fn places_are_the_words_of_the_pages() {
        let button = |cid, direction| Place::Button { cid, direction };
        let items = left(&[
            (Place::File, "ignore"),
            (Place::Device, "games"),
            (Place::Dpi, "dpi"),
            (Place::SmartShift, "torque"),
            (Place::Wheel, "target"),
            (Place::ThumbWheel, "tap"),
            (Place::ThumbLeft, "Axis"),
            (Place::ThumbRight, "interval"),
            (button(0x53, None), "ChangeDPI"),
            (button(0xC3, Some(Direction::Up)), "Axis"),
            (button(0xC3, Some(Direction::None)), "OnInterval"),
            (button(0xFD, None), "None"),
        ]);
        assert_eq!(
            lines(&items, &mx(), &BTreeMap::new()),
            [
                "File: ignore",
                "Device: games",
                "DPI: dpi",
                "SmartShift: torque",
                "Wheel: target",
                "Thumb wheel: tap",
                "Thumb wheel, Left: Axis",
                "Thumb wheel, Right: interval",
                "Back button: ChangeDPI",
                "Gesture button, Up: Axis",
                "Gesture button, Click only: OnInterval",
                "Button 0x00FD: None",
            ]
        );
        // A device with no description of its own.
        assert_eq!(
            lines(&items[8..9], &[], &BTreeMap::new()),
            ["Button 0x0053: ChangeDPI"]
        );
    }

    #[test]
    fn the_words_of_the_file_are_plain_and_the_list_is_short() {
        let long = "x".repeat(200);
        let items = left(&[(Place::Device, "a\u{202e}b\nc"), (Place::Device, &long)]);
        let got = lines(&items, &[], &BTreeMap::new());
        assert_eq!(got[0], "Device: a b c");
        assert!(
            got[1].chars().count() < 80 && got[1].ends_with('…'),
            "{}",
            got[1]
        );
        let many = vec![items[0].clone(); LINES_MAX + 3];
        let got = lines(&many, &[], &BTreeMap::new());
        assert_eq!(got.len(), LINES_MAX + 1);
        assert_eq!(got.last().unwrap(), "… +3");
    }
}
