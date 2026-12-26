//! The converter on whole files. Every file here is invented.

use super::*;
use crate::action::Gestures;
use crate::model::Settings;

const MOUSE: &str = "MX Master 3S";
const STEPS: DpiView = DpiView::Steps {
    min: 200,
    max: 8000,
    step: 50,
};
const SMARTSHIFT: SmartShiftCfg = SmartShiftCfg {
    enabled: true,
    threshold: 17,
};

fn key(wanted: KeyRef) -> Option<String> {
    const KEYS: [(&str, u32); 4] = [
        ("KEY_A", 30),
        ("KEY_B", 48),
        ("KEY_UP", 103),
        ("KEY_LEFTCTRL", 29),
    ];
    let found = KEYS.iter().find(|(name, code)| match wanted {
        KeyRef::Name(n) => n == *name,
        KeyRef::Code(c) => c == *code,
    });
    found.map(|(name, _)| (*name).to_string())
}

fn mouse<'a>(id: &'a str, name: &'a str) -> LocalDevice<'a> {
    LocalDevice {
        id,
        name,
        dpi: Some(&STEPS),
        smartshift: Some(&SMARTSHIFT),
    }
}

fn convert(text: &str) -> FromLogid {
    from_logid(text, &[mouse("ID1", MOUSE)], key).unwrap()
}

fn entry(body: &str) -> String {
    format!("devices: ({{ name: \"{MOUSE}\"; {body} }});")
}

/// The settings and what is left out, for one device with `body`.
fn one(body: &str) -> (Settings, Vec<(Place, String)>) {
    let mut got = convert(&entry(body));
    let device = got.config.devices.remove("ID1").unwrap();
    let left = got.left_out.into_iter().map(|l| (l.place, l.what));
    (device.default, left.collect())
}

fn left(list: &[(Place, &str)]) -> Vec<(Place, String)> {
    list.iter().map(|(p, w)| (*p, (*w).to_string())).collect()
}

fn keys(names: &[&str]) -> Action {
    Action::Keys {
        keys: names.iter().map(|n| (*n).to_string()).collect(),
    }
}

fn button(cid: u16) -> Place {
    Place::Button {
        cid,
        direction: None,
    }
}

fn toward(cid: u16, direction: Direction) -> Place {
    Place::Button {
        cid,
        direction: Some(direction),
    }
}

/// `action` on the button `0x53`.
fn bound(action: &str) -> (Option<Action>, Vec<(Place, String)>) {
    let body = format!("buttons: ({{ cid: 0x53; action: {action}; }});");
    let (mut settings, left) = one(&body);
    (settings.buttons.remove("0x0053"), left)
}

/// An invented file with the quirks of the example that logiops publishes.
const QUIRKS: &str = include_str!("../../../../tests/fixtures/logid-quirks.cfg");

#[test]
fn a_file_with_the_quirks_of_the_published_example_converts() {
    let got = convert(QUIRKS);
    assert_eq!(got.left_out, []);
    let device = &got.config.devices["ID1"];
    assert_eq!(device.name, MOUSE);
    assert_eq!(device.gesture_threshold, None);
    let settings = &device.default;
    assert_eq!(settings.dpi, Some(1200));
    assert_eq!(
        settings.smartshift,
        Some(SmartShiftCfg {
            enabled: true,
            threshold: 20
        })
    );
    assert_eq!(
        settings.wheel,
        Some(WheelCfg {
            high_res: false,
            inverted: true
        })
    );
    assert_eq!(settings.thumbwheel, None);
    let gestures = Action::Gestures(Gestures {
        up: Some(Box::new(keys(&["KEY_UP"]))),
        right: Some(Box::new(Action::SmartshiftToggle)),
        ..Gestures::default()
    });
    assert_eq!(settings.buttons["0x00C3"], gestures);
    assert_eq!(settings.buttons["0x00C4"], keys(&["KEY_LEFTCTRL", "KEY_A"]));
    assert_eq!(settings.buttons.len(), 2);
    assert!(got.config.extra.is_empty());
}

#[test]
fn only_the_devices_here_and_nothing_about_the_others() {
    let text = "devices: (
        { name: \"Another Mouse\"; dpi: 400; nonsense: 1; smartshift: { on: false; }; },
        { name: \"MX Master 3S\"; dpi: 800; },
        { name: \"MX Master 3S\"; dpi: 1600; }
    );";
    let got = convert(text);
    assert_eq!(got.left_out, []);
    assert_eq!(got.config.devices.len(), 1);
    // The first entry of a name, as logiops.
    assert_eq!(got.config.devices["ID1"].default.dpi, Some(800));
}

#[test]
fn two_devices_of_the_name_both_get_it_and_it_is_said_once() {
    let text = entry("dpi: 800; ignored: 1;");
    let both = [mouse("A", MOUSE), mouse("B", MOUSE), mouse("C", "Other")];
    let got = from_logid(&text, &both, key).unwrap();
    assert!(got.config.devices.keys().eq(["A", "B"]));
    assert_eq!(got.left_out.len(), 1);
}

#[test]
fn no_device_here_and_no_libconfig_are_errors() {
    for text in [
        "",
        "devices: ();",
        "devices: 1;",
        "devices: ({ name: \"Other\"; });",
        "devices: ({ name: 1; }, 2, {});",
    ] {
        let got = from_logid(text, &[mouse("A", MOUSE)], key);
        assert_eq!(got.unwrap_err(), LogidError::NoDeviceHere, "{text}");
    }
    assert_eq!(
        from_logid(&entry("dpi: 800;"), &[], key).unwrap_err(),
        LogidError::NoDeviceHere
    );
    let got = from_logid("devices: (\n", &[], key).unwrap_err();
    assert!(matches!(got, LogidError::Syntax { line: 2, .. }), "{got:?}");
}

#[test]
fn of_the_profiles_the_default_one() {
    let body = "
        default_profile: \"work\";
        dpi: 400;
        profiles: (
            { name: \"games\"; dpi: 3200; },
            { name: \"work\"; dpi: 1600; odd: 1; },
            { name: \"Work\"; }
        );";
    let (settings, left_out) = one(body);
    assert_eq!(settings.dpi, Some(1600));
    let want = left(&[
        (Place::Device, "dpi"),
        (Place::Device, "games"),
        (Place::Device, "Work"),
        (Place::Device, "odd"),
    ]);
    assert_eq!(left_out, want);
    // Without the name of the default one logiops reads the entry itself.
    let (settings, left_out) = one("dpi: 400; profiles: ({ name: \"a\"; dpi: 800; });");
    assert_eq!(settings.dpi, Some(400));
    assert_eq!(left_out, left(&[(Place::Device, "profiles")]));
    // A default that is not there is an empty one.
    let (settings, _) = one("default_profile: \"x\"; profiles: ({ name: \"a\"; dpi: 800; });");
    assert_eq!(settings, Settings::default());
}

#[test]
fn dpi_is_one_number_the_device_can_do() {
    let dpi = |text: &str| one(&format!("dpi: {text};"));
    for (text, want) in [
        ("1000", Some(1000)),
        ("1024", Some(1000)),
        ("1025", Some(1050)),
        ("100", Some(200)),
        ("60000", Some(8000)),
        ("0", None),
        ("[0, 800]", Some(800)),
        ("()", None),
    ] {
        assert_eq!(dpi(text), (dpi_of(want), vec![]), "{text}");
    }
    assert_eq!(
        dpi("[800, 1600]"),
        (dpi_of(Some(800)), left(&[(Place::Dpi, "dpi")]))
    );
    for text in ["-400", "70000", "\"800\"", "800.0", "[\"800\"]", "{}"] {
        assert_eq!(
            dpi(text),
            (dpi_of(None), left(&[(Place::Dpi, "dpi")])),
            "{text}"
        );
    }
}

fn dpi_of(dpi: Option<u16>) -> Settings {
    Settings {
        dpi,
        ..Settings::default()
    }
}

#[test]
fn a_dpi_is_rounded_as_the_range_says() {
    assert_eq!(closest(1000, None), 1000);
    let list = DpiView::List {
        list: vec![400, 800, 1600],
    };
    assert_eq!(closest(800, Some(&list)), 800);
    assert_eq!(closest(1100, Some(&list)), 800);
    assert_eq!(closest(9000, Some(&list)), 1600);
    let empty = DpiView::List { list: Vec::new() };
    assert_eq!(closest(9000, Some(&empty)), 9000);
    // A top that is not on a step is not gone past.
    let uneven = DpiView::Steps {
        min: 100,
        max: 1000,
        step: 400,
    };
    assert_eq!(closest(1000, Some(&uneven)), 900);
    let wide = DpiView::Steps {
        min: 0,
        max: u16::MAX,
        step: u16::MAX,
    };
    assert_eq!(closest(u16::MAX - 1, Some(&wide)), u16::MAX);
    let no_step = DpiView::Steps {
        min: 0,
        max: 100,
        step: 0,
    };
    assert_eq!(closest(50, Some(&no_step)), 50);
}

#[test]
fn smartshift_off_is_not_turned_into_always_ratchet() {
    for text in ["{ on: false; }", "{ on: FALSE; threshold: 30; }"] {
        let (settings, left_out) = one(&format!("smartshift: {text};"));
        assert_eq!(settings.smartshift, None, "{text}");
        assert_eq!(left_out, left(&[(Place::SmartShift, "on = false")]));
    }
}

#[test]
fn smartshift_on_takes_a_threshold_hidra_accepts() {
    let threshold = |text: &str| {
        let (settings, left_out) = one(&format!("smartshift: {text};"));
        let smartshift = settings.smartshift.unwrap();
        assert!(smartshift.enabled);
        (smartshift.threshold, left_out)
    };
    for (text, want) in [
        ("{ on: true; threshold: 30; }", 30),
        ("{ threshold: 0; }", 1),
        ("{ threshold: 255; }", 254),
        ("{ threshold: 100000; }", 254),
        // Without one, the one the mouse has.
        ("{ on: true; }", 17),
        ("{}", 17),
    ] {
        assert_eq!(threshold(text), (want, vec![]), "{text}");
    }
    let torque = left(&[(Place::SmartShift, "torque")]);
    assert_eq!(threshold("{ torque: 50; }"), (17, torque));
    let wrong = left(&[(Place::SmartShift, "on"), (Place::SmartShift, "threshold")]);
    assert_eq!(threshold("{ on: 0; threshold: -1; }"), (17, wrong));
    let unknown = LocalDevice {
        smartshift: None,
        ..mouse("ID1", MOUSE)
    };
    let got = from_logid(&entry("smartshift: {};"), &[unknown], key).unwrap();
    let default = got.config.devices["ID1"].default.smartshift.clone();
    assert_eq!(default.unwrap().threshold, 10);
}

#[test]
fn hiresscroll_is_a_bool_or_a_group() {
    let wheel = |high_res, inverted| Some(WheelCfg { high_res, inverted });
    let of = |text: &str| {
        let (settings, left_out) = one(&format!("hiresscroll: {text};"));
        (settings.wheel, left_out)
    };
    assert_eq!(of("true"), (wheel(true, false), vec![]));
    assert_eq!(of("false"), (wheel(false, false), vec![]));
    assert_eq!(of("{}"), (wheel(true, false), vec![]));
    assert_eq!(
        of("{ invert: true; target: false; }"),
        (wheel(true, true), vec![])
    );
    let want = left(&[
        (Place::Wheel, "target"),
        (Place::Wheel, "up"),
        (Place::Wheel, "down"),
    ]);
    assert_eq!(
        of("{ hires: false; target: true; up: {}; down: {}; }"),
        (wheel(false, false), want)
    );
    assert_eq!(of("1"), (None, left(&[(Place::Wheel, "hiresscroll")])));
}

fn thumb(body: &str) -> (ThumbWheelCfg, Vec<(Place, String)>) {
    let (settings, left_out) = one(&format!("thumbwheel: {{ {body} }};"));
    (settings.thumbwheel.unwrap(), left_out)
}

/// One side of the thumb wheel.
fn side(mode: &str, interval: &str, key: &str) -> String {
    format!(
        "{{ mode: \"{mode}\"; {interval} action: {{ type: \"Keypress\"; keys: \"{key}\"; }}; }}"
    )
}

fn wheel_cfg(inverted: bool, interval: u16, sides: [Option<&str>; 2]) -> ThumbWheelCfg {
    let [left, right] = sides.map(|k| k.map(|k| keys(&[k])));
    ThumbWheelCfg {
        inverted,
        interval,
        left,
        right,
    }
}

#[test]
fn the_thumb_wheel_scrolls_keys_only_when_diverted() {
    let left_side = side("OnInterval", "interval: 3;", "KEY_A");
    let right_side = side("onfewpixels", "interval: 3;", "KEY_B");
    let both = format!("left: {left_side}; right: {right_side};");
    let (got, left_out) = thumb(&format!("divert: true; invert: true; {both}"));
    assert_eq!(got, wheel_cfg(true, 3, [Some("KEY_A"), Some("KEY_B")]));
    assert_eq!(left_out, []);
    // Without it logiops does nothing with them.
    let (got, left_out) = thumb(&format!("divert: false; {both}"));
    assert_eq!(got, wheel_cfg(false, 2, [None, None]));
    assert_eq!(left_out, []);
}

#[test]
fn one_interval_for_both_sides_of_the_thumb_wheel() {
    let left_side = side("OnInterval", "interval: 0;", "KEY_A");
    let right_side = side("OnInterval", "interval: 100000;", "KEY_B");
    let (got, left_out) = thumb(&format!(
        "divert: true; left: {left_side}; right: {right_side};"
    ));
    assert_eq!(got, wheel_cfg(false, 1, [Some("KEY_A"), Some("KEY_B")]));
    assert_eq!(left_out, left(&[(Place::ThumbRight, "interval")]));
    let (got, _) = thumb(&format!("divert: true; right: {right_side};"));
    assert_eq!(got, wheel_cfg(false, u16::MAX, [None, Some("KEY_B")]));
}

#[test]
fn what_the_thumb_wheel_cannot_do_is_left_out() {
    let axis = "{ mode: \"Axis\"; axis: \"REL_X\"; }";
    let no_interval = side("OnInterval", "", "KEY_A");
    let (got, left_out) = thumb(&format!(
        "divert: true; left: {axis}; right: {no_interval}; proxy: {{}}; touch: {{}}; tap: {{}};"
    ));
    assert_eq!(got, wheel_cfg(false, 2, [None, None]));
    let want = left(&[
        (Place::ThumbWheel, "proxy"),
        (Place::ThumbWheel, "touch"),
        (Place::ThumbWheel, "tap"),
        (Place::ThumbLeft, "Axis"),
        (Place::ThumbRight, "OnInterval"),
    ]);
    assert_eq!(left_out, want);
    let (_, left_out) = thumb("divert: true; left: { mode: \"NoPress\"; }; right: 1;");
    assert_eq!(left_out, left(&[(Place::ThumbRight, "right")]));
}

#[test]
fn keys_go_in_order_and_an_unknown_one_goes_alone() {
    let press = |keys: &str| bound(&format!("{{ type: \"KEYPRESS\"; keys: {keys}; }}"));
    let ab = keys(&["KEY_B", "KEY_A"]);
    assert_eq!(press("[\"KEY_B\", \"KEY_A\"]"), (Some(ab.clone()), vec![]));
    // By number, and mixed in a list.
    assert_eq!(press("(48, \"KEY_A\")"), (Some(ab), vec![]));
    assert_eq!(press("30"), (Some(keys(&["KEY_A"])), vec![]));
    assert_eq!(
        press("[\"KEY_NOPE\", \"KEY_A\", 9999, -1]"),
        (
            Some(keys(&["KEY_A"])),
            left(&[
                (button(0x53), "KEY_NOPE"),
                (button(0x53), "9999"),
                (button(0x53), "-1"),
            ])
        )
    );
    let dropped = left(&[(button(0x53), "KEYPRESS")]);
    assert_eq!(press("[]"), (None, dropped.clone()));
    let nine = format!("[{}]", ["\"KEY_A\""; 9].join(","));
    assert_eq!(press(&nine), (None, dropped));
    let eight = format!("[{}]", ["\"KEY_A\""; 8].join(","));
    assert_eq!(press(&eight).1, []);
}

#[test]
fn the_other_actions() {
    let cycle = |dpis: &str| bound(&format!("{{ type: \"cycledpi\"; {dpis} }}"));
    let values = vec![400, 1050];
    assert_eq!(
        cycle("dpis: [400, 0, 1025]; sensor: 0;"),
        (Some(Action::DpiCycle { values }), vec![])
    );
    let dropped = left(&[(button(0x53), "cycledpi")]);
    assert_eq!(cycle("dpis: [];"), (None, dropped.clone()));
    assert_eq!(cycle(""), (None, dropped));
    assert_eq!(
        bound("{ type: \"ToggleSmartShift\"; }"),
        (Some(Action::SmartshiftToggle), vec![])
    );
    let host = |host: &str| bound(&format!("{{ type: \"ChangeHost\"; host: {host}; }}"));
    // logiops counts from 1, as Hidra.
    assert_eq!(host("2"), (Some(Action::Host { host: 2 }), vec![]));
    for text in ["\"next\"", "\"prev\"", "0", "256"] {
        let want = left(&[(button(0x53), "ChangeHost")]);
        assert_eq!(host(text), (None, want), "{text}");
    }
    for kind in [
        "None",
        "ToggleHiresScroll",
        "ChangeDPI",
        "ChangeProfile",
        "Fly",
    ] {
        let got = bound(&format!("{{ type: \"{kind}\"; inc: 50; }}"));
        assert_eq!(got, (None, left(&[(button(0x53), kind)])), "{kind}");
    }
}

#[test]
fn left_and_right_click_are_never_bound() {
    let action = "action: { type: \"ToggleSmartShift\"; };";
    let (settings, left_out) = one(&format!(
        "buttons: ({{ cid: 0x50; {action} }}, {{ cid: 0x51; {action} }}, {{ cid: 0x52; }});"
    ));
    assert_eq!(settings.buttons.len(), 0);
    let want = left(&[
        (button(0x50), "ToggleSmartShift"),
        (button(0x51), "ToggleSmartShift"),
    ]);
    assert_eq!(left_out, want);
}

/// A gesture entry: `ToggleSmartShift` in `mode`.
fn gesture(direction: &str, mode: &str, more: &str) -> String {
    format!(
        "{{ direction: \"{direction}\"; mode: \"{mode}\"; {more} action: {{ type: \"ToggleSmartShift\"; }}; }}"
    )
}

fn gestures(list: &[String]) -> String {
    format!(
        "buttons: ({{ cid: 0xc3; action: {{ type: \"Gestures\"; gestures: ({}); }}; }});",
        list.join(",")
    )
}

#[test]
fn gestures_that_act_once_are_brought() {
    let body = gestures(&[
        gesture("uP", "onrelease", ""),
        gesture("Down", "OnThreshold", ""),
        gesture("Left", "OnInterval", "interval: 3;"),
        gesture("Right", "OnFewPixels", "interval: 3;"),
        gesture("None", "Axis", ""),
        gesture("UP", "Axis", ""),
        gesture("Sideways", "OnRelease", ""),
    ]);
    let (settings, left_out) = one(&body);
    let toggle = || Some(Box::new(Action::SmartshiftToggle));
    let want = Action::Gestures(Gestures {
        up: toggle(),
        down: toggle(),
        ..Gestures::default()
    });
    assert_eq!(settings.buttons["0x00C3"], want);
    let want = left(&[
        (toward(0xC3, Direction::Left), "OnInterval"),
        (toward(0xC3, Direction::Right), "OnFewPixels"),
        (toward(0xC3, Direction::None), "Axis"),
        (button(0xC3), "Sideways"),
    ]);
    assert_eq!(left_out, want);
}

#[test]
fn a_gesture_button_with_nothing_brought_is_not_bound() {
    for list in [
        vec![gesture("None", "NoPress", "")],
        vec!["{ direction: \"Up\"; mode: \"OnRelease\"; }".to_string()],
        vec![],
    ] {
        let (settings, left_out) = one(&gestures(&list));
        assert_eq!(settings.buttons.len(), 0, "{list:?}");
        assert_eq!(left_out, []);
    }
}

#[test]
fn one_gesture_distance_for_the_device() {
    let distance = |thresholds: [&str; 3]| {
        let [up, down, click] = thresholds;
        let body = gestures(&[
            gesture("Up", "OnRelease", up),
            gesture("Down", "OnRelease", down),
            gesture("None", "OnRelease", click),
        ]);
        let got = convert(&entry(&body));
        let left = got.left_out.into_iter().map(|l| (l.place, l.what));
        let threshold = got.config.devices["ID1"].gesture_threshold;
        (threshold, left.collect::<Vec<_>>())
    };
    let t = "threshold: 80;";
    assert_eq!(distance([t, t, "threshold: 5;"]), (Some(80), vec![]));
    assert_eq!(distance([t, "", ""]), (Some(80), vec![]));
    assert_eq!(distance(["", "", t]), (None, vec![]));
    let once = left(&[(Place::Device, "threshold")]);
    for pair in [
        [t, "threshold: 90;", ""],
        ["threshold: 9;", "threshold: 9;", ""],
        ["threshold: 501;", "", ""],
        ["threshold: \"80\";", "", ""],
    ] {
        assert_eq!(distance(pair), (None, once.clone()), "{pair:?}");
    }
}

#[test]
fn unknown_names_and_ignore_are_left_out_wherever_used() {
    let text = "
        io_timeout: 500.0; workers: 4; ignore: [0xc52b]; colour: 1;
        devices: ({
            name: \"MX Master 3S\"; a: 1;
            smartshift: { b: 1; };
            hiresscroll: { c: 1; };
            thumbwheel: { d: 1; };
            buttons: ({ cid: 0x53; e: 1; action: { type: \"Keypress\"; keys: 30; f: 1; }; });
        });";
    let got = convert(text);
    let left_out: Vec<_> = got
        .left_out
        .into_iter()
        .map(|l| (l.place, l.what))
        .collect();
    let want = left(&[
        (Place::File, "ignore"),
        (Place::File, "colour"),
        (Place::Device, "a"),
        (Place::SmartShift, "b"),
        (Place::Wheel, "c"),
        (Place::ThumbWheel, "d"),
        (button(0x53), "e"),
        (button(0x53), "f"),
    ]);
    assert_eq!(left_out, want);
}

#[test]
fn a_value_of_the_wrong_type_is_left_out_not_an_error() {
    let body = "
        smartshift: 1; thumbwheel: \"x\"; buttons: (1, { cid: \"0x53\"; }, { cid: 0x10000; },
        { cid: 0x53; action: 1; }, { cid: 0x56; action: {}; });";
    let (settings, left_out) = one(body);
    assert_eq!(settings, Settings::default());
    let want = left(&[
        (Place::SmartShift, "smartshift"),
        (Place::ThumbWheel, "thumbwheel"),
        (Place::Device, "buttons"),
        (Place::Device, "cid"),
        (button(0x53), "action"),
        (button(0x56), "type"),
    ]);
    assert_eq!(left_out, want);
    let (_, left_out) = one("buttons: 1;");
    assert_eq!(left_out, left(&[(Place::Device, "buttons")]));
}

#[test]
fn a_button_bound_in_both_is_one_binding_after_a_merge() {
    let got = convert(&entry(
        "buttons: ({ cid: 0xc3; action: { type: \"ToggleSmartShift\"; }; });",
    ));
    let mut mine = got.config.clone();
    let settings = &mut mine.devices.get_mut("ID1").unwrap().default;
    settings.buttons = [("0x00c3".to_string(), Action::Pan)].into();
    let (merged, changed) = mine.imported(&got.config, false);
    assert_eq!(changed, ["ID1"]);
    let buttons = &merged.devices["ID1"].default.buttons;
    assert_eq!(buttons.len(), 1, "{buttons:?}");
    assert_eq!(buttons["0x00C3"], Action::SmartshiftToggle);
}

#[test]
fn a_long_file_of_what_is_left_out_is_quick() {
    let many: String = (0..20_000).map(|i| format!("n{i}: 1; ")).collect();
    let keys = "\"x\",".repeat(100_000);
    let text = entry(&format!(
        "{many} buttons: ({{ cid: 0x53; action: {{ type: \"Keypress\"; keys: [{keys}]; }}; }});"
    ));
    let begin = std::time::Instant::now();
    let got = convert(&text);
    assert!(begin.elapsed() < std::time::Duration::from_secs(1));
    // The same thing is said once.
    assert_eq!(got.left_out.len(), 20_002);
}
