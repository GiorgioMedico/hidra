//! The "Battery" page: a ring gauge with the charge, the charging state and the
//! low-battery note.

use adw::prelude::*;
use hidra_config::lang::{Text, tr, trf, txt};
use hidra_config::{BATTERY_LOW_PERCENT, BATTERY_REARM_PERCENT, BatteryView, DeviceView};
use std::cell::Cell;
use std::f64::consts::{FRAC_PI_2, TAU};
use std::rc::Rc;

const OFFLINE: Text = txt("Device not connected · last known value");
const UNKNOWN: Text = txt("Level not available");
const LOW: Text = txt("Battery almost empty");
const NO_VALUE: &str = "—";
const PAGE_WIDTH: i32 = 480;
const PAGE_MARGIN: i32 = 24;
const SPACING: i32 = 12;
const RING_SIZE: i32 = 200;
const RING_WIDTH: f64 = 16.0;
/// The unfilled part of the ring is the ring colour at this opacity.
const TRACK_ALPHA: f64 = 0.18;

/// Sweep of the ring in radians for a charge in percent; a full turn at 100% and above.
fn ring_angle(percent: f64) -> f64 {
    percent.clamp(0.0, 100.0) / 100.0 * TAU
}

/// The daemon sends the `Debug` names of the HID++ enums.
fn charging_text(s: &str) -> &str {
    match s {
        "Discharging" => tr("Discharging"),
        "Charging" => tr("Charging"),
        "AlmostFull" => tr("Almost charged"),
        "Full" => tr("Fully charged"),
        "SlowCharging" => tr("Charging slowly"),
        "Error" => tr("Battery error"),
        other => other,
    }
}

/// The coarse level the device reports: a word for the charge, not for "how full".
fn level_text(s: &str) -> &str {
    match s {
        "Empty" => tr("empty charge"),
        "Critical" => tr("critical charge"),
        "Low" => tr("low charge"),
        "Good" => tr("good charge"),
        "Full" => tr("full charge"),
        other => other,
    }
}

/// What makes the daemon raise its low-battery notice, minus the "armed once" state.
fn is_low(b: &BatteryView) -> bool {
    let low = b.percent <= BATTERY_LOW_PERCENT || matches!(b.level.as_str(), "Low" | "Critical");
    !b.is_charging() && b.percent < BATTERY_REARM_PERCENT && low
}

fn note() -> String {
    trf(
        "Hidra shows a notification when the charge drops to {low}% or less while not \
         charging. It is ready again from {rearm}% up or while charging.",
        &[
            ("low", &BATTERY_LOW_PERCENT),
            ("rearm", &BATTERY_REARM_PERCENT),
        ],
    )
}

fn detail(b: &BatteryView) -> String {
    // "Fully charged · full charge" says it twice.
    if b.charging == "Full" && b.level == "Full" {
        return charging_text(&b.charging).into();
    }
    format!("{} · {}", charging_text(&b.charging), level_text(&b.level))
}

pub struct BatteryPage {
    root: gtk::ScrolledWindow,
    ring: gtk::DrawingArea,
    sweep: Rc<Cell<f64>>,
    percent: gtk::Label,
    detail: gtk::Label,
    status: gtk::Label,
}

impl BatteryPage {
    pub fn new() -> BatteryPage {
        let sweep = Rc::new(Cell::new(0.0));
        let ring = gtk::DrawingArea::builder()
            .css_classes(["battery-ring"])
            .content_width(RING_SIZE)
            .content_height(RING_SIZE)
            .halign(gtk::Align::Center)
            .build();
        let angle = sweep.clone();
        ring.set_draw_func(move |area, cr, w, h| draw_ring(area, cr, w, h, angle.get()));
        let percent = gtk::Label::builder()
            .css_classes(["battery-percent"])
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        let gauge = gtk::Overlay::builder().child(&ring).build();
        gauge.add_overlay(&percent);
        let detail = gtk::Label::builder().css_classes(["title-4"]).build();
        let status = gtk::Label::builder()
            .css_classes(["battery-status"])
            .wrap(true)
            .justify(gtk::Justification::Center)
            .build();
        let note = gtk::Label::builder()
            .label(note())
            .css_classes(["battery-note"])
            .wrap(true)
            .xalign(0.0)
            .build();
        let card = gtk::Box::builder()
            .css_classes(["card"])
            .margin_top(SPACING)
            .build();
        card.append(&note);
        let column = gtk::Box::new(gtk::Orientation::Vertical, SPACING);
        for w in [
            gauge.upcast_ref::<gtk::Widget>(),
            detail.upcast_ref(),
            status.upcast_ref(),
            card.upcast_ref(),
        ] {
            column.append(w);
        }
        let clamp = adw::Clamp::builder()
            .maximum_size(PAGE_WIDTH)
            .valign(gtk::Align::Center)
            .margin_top(PAGE_MARGIN)
            .margin_bottom(PAGE_MARGIN)
            .margin_start(PAGE_MARGIN)
            .margin_end(PAGE_MARGIN)
            .child(&column)
            .build();
        let root = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&clamp)
            .build();
        BatteryPage {
            root,
            ring,
            sweep,
            percent,
            detail,
            status,
        }
    }

    pub fn widget(&self) -> &gtk::ScrolledWindow {
        &self.root
    }

    /// Shows `view`'s battery; offline keeps the last value the daemon knows.
    pub fn set_device(&self, view: Option<&DeviceView>) {
        let battery = view.and_then(|v| v.battery.as_ref());
        match battery {
            Some(b) => {
                self.percent
                    .set_label(&trf("{percent}%", &[("percent", &b.percent)]));
                self.detail.set_label(&detail(b));
                self.sweep.set(ring_angle(f64::from(b.percent)));
            }
            None => {
                self.percent.set_label(NO_VALUE);
                self.detail.set_label("");
                self.sweep.set(0.0);
            }
        }
        self.detail.set_visible(battery.is_some());
        let low = battery.is_some_and(is_low);
        self.ring.set_css_classes(&ring_classes(low, view));
        self.ring.queue_draw();
        // The red ring is not the only cue: the number and a line of text say it too.
        self.percent.set_css_classes(if low {
            &["battery-percent", "low"]
        } else {
            &["battery-percent"]
        });
        let status = match view {
            Some(v) if !v.online => OFFLINE.tr(),
            Some(_) if battery.is_none() => UNKNOWN.tr(),
            _ if low => LOW.tr(),
            _ => "",
        };
        self.status.set_css_classes(if status == LOW.tr() {
            &["battery-status", "low"]
        } else {
            &["battery-status"]
        });
        self.status.set_label(status);
        self.status.set_visible(!status.is_empty());
    }
}

fn ring_classes(low: bool, view: Option<&DeviceView>) -> Vec<&'static str> {
    let mut classes = vec!["battery-ring"];
    if low {
        classes.push("low");
    }
    if view.is_some_and(|v| !v.online) {
        classes.push("offline");
    }
    classes
}

/// A track and an arc from 12 o'clock, both in the colour the stylesheet gives the widget.
fn draw_ring(area: &gtk::DrawingArea, cr: &gtk::cairo::Context, w: i32, h: i32, sweep: f64) {
    let c = area.color();
    let (x, y) = (f64::from(w) / 2.0, f64::from(h) / 2.0);
    let radius = (x.min(y)) - RING_WIDTH / 2.0;
    cr.set_line_width(RING_WIDTH);
    cr.set_line_cap(gtk::cairo::LineCap::Round);
    cr.set_source_rgba(
        f64::from(c.red()),
        f64::from(c.green()),
        f64::from(c.blue()),
        TRACK_ALPHA,
    );
    cr.arc(x, y, radius, 0.0, TAU);
    // A cairo error here only means a missing frame; there is nothing to recover.
    let _ = cr.stroke();
    if sweep > 0.0 {
        cr.set_source_rgba(
            f64::from(c.red()),
            f64::from(c.green()),
            f64::from(c.blue()),
            f64::from(c.alpha()),
        );
        cr.arc(x, y, radius, -FRAC_PI_2, -FRAC_PI_2 + sweep);
        let _ = cr.stroke();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidra_config::lang::with_language;
    use std::f64::consts::{PI, TAU};

    fn view(percent: u8, level: &str, charging: &str) -> BatteryView {
        BatteryView {
            percent,
            level: level.into(),
            charging: charging.into(),
        }
    }

    #[test]
    fn ring_angle_clamps_to_a_full_turn() {
        assert_eq!(ring_angle(0.0), 0.0);
        assert!((ring_angle(50.0) - PI).abs() < 1e-9);
        assert!((ring_angle(100.0) - TAU).abs() < 1e-9);
        // The daemon passes the raw byte through.
        assert!((ring_angle(255.0) - TAU).abs() < 1e-9);
        assert_eq!(ring_angle(-5.0), 0.0);
    }

    /// Every level and charging state the daemon can send (`Debug` of the hidpp enums).
    #[test]
    fn every_level_has_words() {
        assert_eq!(
            detail(&view(78, "Good", "Discharging")),
            "Discharging · good charge"
        );
        with_language("it", || {
            let levels = [
                ("Empty", "carica esaurita"),
                ("Critical", "carica critica"),
                ("Low", "carica bassa"),
                ("Good", "carica buona"),
                ("Full", "carica completa"),
            ];
            for (level, text) in levels {
                assert_eq!(level_text(level), text);
                assert!(!detail(&view(55, level, "Discharging")).contains("livello"));
            }
            let states = [
                ("Discharging", "In scarica"),
                ("Charging", "In carica"),
                ("AlmostFull", "Quasi carica"),
                ("Full", "Ricarica completata"),
                ("SlowCharging", "In carica lenta"),
                ("Error", "Errore della batteria"),
            ];
            for (state, text) in states {
                assert_eq!(charging_text(state), text);
            }
            assert_eq!(
                detail(&view(78, "Good", "Discharging")),
                "In scarica · carica buona"
            );
            assert_eq!(detail(&view(100, "Full", "Full")), "Ricarica completata");
        });
    }

    #[test]
    fn low_follows_the_daemon_rule() {
        assert!(is_low(&view(10, "Good", "Discharging")));
        assert!(is_low(&view(15, "Low", "Discharging")));
        assert!(!is_low(&view(11, "Good", "Discharging")));
        // Charging, or back at the re-arm level, is not low.
        assert!(!is_low(&view(5, "Critical", "Charging")));
        assert!(!is_low(&view(20, "Low", "Discharging")));
        assert!(!is_low(&view(40, "Low", "Discharging")));
    }

    #[test]
    fn note_uses_the_shared_constants() {
        let n = note();
        assert!(n.contains(&format!("{BATTERY_LOW_PERCENT}%")));
        assert!(n.contains(&format!("{BATTERY_REARM_PERCENT}%")));
    }
}
