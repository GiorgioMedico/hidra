//! `HIDRA_TIMING=1`: prints to stderr how long after the start of `main` each step of the
//! startup ended, for the startup measurement. The renderer, and with it the graphics card,
//! is set up between "window built" and "renderer ready".

use adw::prelude::*;
use std::cell::Cell;
use std::sync::OnceLock;
use std::time::Instant;

static START: OnceLock<Instant> = OnceLock::new();

fn enabled(value: Option<&str>) -> bool {
    value == Some("1")
}

fn on() -> bool {
    enabled(std::env::var("HIDRA_TIMING").ok().as_deref())
}

fn line(step: &str, ms: f64) -> String {
    format!("hidra: {step} after {ms:.1} ms")
}

/// First thing in `main`.
pub fn start() {
    let _ = START.set(Instant::now());
}

/// Prints that `step` ended now, if `HIDRA_TIMING=1`.
pub fn mark(step: &str) {
    let Some(start) = START.get() else { return };
    if on() {
        eprintln!("{}", line(step, start.elapsed().as_secs_f64() * 1000.0));
    }
}

/// `mark`, only the first time.
fn mark_once(step: &'static str) -> impl Fn() {
    let done = Cell::new(false);
    move || {
        if !done.replace(true) {
            mark(step);
        }
    }
}

/// Marks what happens to `window` until its first frame is drawn.
pub fn follow(window: &impl IsA<gtk::Widget>) {
    if !on() {
        return;
    }
    let ready = mark_once("renderer ready");
    window.connect_realize(move |w| {
        ready();
        let frame = mark_once("first frame");
        if let Some(clock) = w.frame_clock() {
            clock.connect_after_paint(move |_| frame());
        }
    });
    let map = mark_once("first map");
    window.connect_map(move |_| map());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_enables_it() {
        assert!(enabled(Some("1")));
        assert!(!enabled(Some("0")));
        assert!(!enabled(Some("")));
        assert!(!enabled(None));
    }

    #[test]
    fn line_has_milliseconds() {
        assert_eq!(
            line("first map", 123.456),
            "hidra: first map after 123.5 ms"
        );
    }
}
