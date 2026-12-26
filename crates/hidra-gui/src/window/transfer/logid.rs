//! A `logid.cfg` as an import: converted for the devices here, and what is left out said in
//! the words of the pages. Its words are someone else's text.

use super::shown::{Summary, shown, summarize};
use crate::buttons::descriptor_for;
use crate::gestures::TILES;
use crate::keys::file_key;
use crate::rows::format_cid;
use hidra_config::lang::{Text, tr, tr_device, trf, txt};
use hidra_config::{
    ControlRef, Descriptor, DeviceView, Direction, LeftOut, LocalDevice, LogidError, Place,
    export_text, from_logid,
};
use std::rc::Rc;

/// This many lines of what is left out are shown, then how many there are more.
const LINES_MAX: usize = 100;

pub const NOT_LOGID: Text = txt("This is not a logiops settings file.");
const NOTHING_HERE: Text = txt("There are no settings for your devices in this file.");
const FILE: Text = txt("File");

/// The settings file text to import and what the question says of it, or what to tell the
/// user.
pub fn converted(text: &str, devices: &[DeviceView]) -> Result<(String, Summary), Text> {
    let local: Vec<_> = devices.iter().map(local_device).collect();
    let got = from_logid(text, &local, file_key).map_err(|e| {
        eprintln!("hidra: cannot import the logiops settings: {e:?}");
        match e {
            LogidError::Syntax { .. } => NOT_LOGID,
            LogidError::NoDeviceHere => NOTHING_HERE,
        }
    })?;
    let settings = export_text(&got.config).map_err(|e| {
        eprintln!("hidra: cannot write the converted settings: {e}");
        NOT_LOGID
    })?;
    let known = local.iter().map(|d| (d.id.to_string(), d.name.to_string()));
    let mut summary = summarize(&got.config, &known.collect());
    let descriptors: Vec<_> = devices
        .iter()
        .filter(|d| got.config.devices.contains_key(&d.id))
        .filter_map(|d| descriptor_for(&d.name))
        .collect();
    summary.left_out = lines(&got.left_out, &descriptors);
    Ok((settings, summary))
}

fn local_device(view: &DeviceView) -> LocalDevice<'_> {
    LocalDevice {
        id: &view.id,
        name: &view.name,
        dpi: view.caps.as_ref().and_then(|c| c.dpi.as_ref()),
        smartshift: view.settings.smartshift.as_ref(),
    }
}

/// One line for each thing left out: where, in the user's words, and the word of the file.
fn lines(left_out: &[LeftOut], descriptors: &[Rc<Descriptor>]) -> Vec<String> {
    let line = |item: &LeftOut| {
        let place = place_name(item.place, descriptors);
        let word = shown(&item.what);
        trf(
            "{control}: {action}",
            &[("control", &place), ("action", &word)],
        )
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
    use hidra_config::{parse_descriptor, parse_import};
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
        let config = parse_import(&text).unwrap();
        let settings = &config.devices["TEST0001"].default;
        assert_eq!(settings.dpi, Some(1250));
        assert_eq!(settings.smartshift, None);
        assert_eq!(settings.buttons.len(), 1);
        assert_eq!(summary.devices, "MX Master 3S");
        assert!(summary.commands.is_empty() && !summary.key_sequences);
        assert_eq!(summary.left_out, ["SmartShift: on = false"]);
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
            lines(&items, &mx()),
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
        assert_eq!(lines(&items[8..9], &[]), ["Button 0x0053: ChangeDPI"]);
    }

    #[test]
    fn the_words_of_the_file_are_plain_and_the_list_is_short() {
        let long = "x".repeat(200);
        let items = left(&[(Place::Device, "a\u{202e}b\nc"), (Place::Device, &long)]);
        let got = lines(&items, &[]);
        assert_eq!(got[0], "Device: a b c");
        assert!(
            got[1].chars().count() < 80 && got[1].ends_with('…'),
            "{}",
            got[1]
        );
        let many = vec![items[0].clone(); LINES_MAX + 3];
        let got = lines(&many, &[]);
        assert_eq!(got.len(), LINES_MAX + 1);
        assert_eq!(got.last().unwrap(), "… +3");
    }
}
