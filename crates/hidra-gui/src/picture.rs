//! The device picture with a round button per control over it, a label beside it, and a
//! thin leader line from each label to its dot. Geometry is in `layout`.

use crate::layout::{self, LABELS_MIN_AREA_W, Plan};
use adw::prelude::*;
use gtk::{gdk, gdk_pixbuf, gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Must equal the `.hotspot` content size in style.css (14px) plus its 2px borders.
const HOTSPOT_SIZE: i32 = 18;
/// Leader lines stop this far from the dot's rim.
const LABEL_TEXT_SPACING: i32 = 1;
const LINE_GAP: f64 = 3.0;
const LINE_WIDTH: f64 = 1.2;
const LINE_WIDTH_ON: f64 = 2.0;
/// A neutral grey: the line crosses both the window and the dark body of the mouse.
const LINE_RGBA: (f64, f64, f64, f64) = (0.56, 0.57, 0.6, 0.9);
/// The SVG is rasterised at this multiple of its own size, so it stays sharp when scaled up.
const SVG_RENDER_SCALE: i32 = 3;
/// Longest side the SVG is rasterised to, whatever size it declares.
const SVG_MAX_SIDE: i32 = 4096;

/// One control: `(x, y)` as fractions of the picture, and what its label says.
pub struct Hotspot {
    pub x: f32,
    pub y: f32,
    pub name: String,
    pub action: String,
    pub tooltip: String,
    pub selected: bool,
    pub sensitive: bool,
}

pub struct DevicePicture {
    pub widget: adw::BreakpointBin,
    /// One per spot, in order.
    pub dots: Vec<gtk::Button>,
    /// One per spot, in order; hidden when the area is narrower than `LABELS_MIN_AREA_W`.
    pub labels: Vec<gtk::Button>,
}

/// An area size in pixels and the plan made for it.
type PlanFor = ((i32, i32), Rc<Plan>);

/// The plan for the area size it was last asked about: one allocation asks for every child.
struct Planner {
    picture: (f64, f64),
    spots: Vec<(f32, f32)>,
    last: RefCell<Option<PlanFor>>,
}

impl Planner {
    fn get(&self, w: i32, h: i32) -> Rc<Plan> {
        let mut last = self.last.borrow_mut();
        match &*last {
            Some((size, plan)) if *size == (w, h) => plan.clone(),
            _ => {
                let plan = Rc::new(layout::plan(
                    self.picture,
                    (f64::from(w), f64::from(h)),
                    &self.spots,
                ));
                *last = Some(((w, h), plan.clone()));
                plan
            }
        }
    }
}

impl DevicePicture {
    /// `on_click` gets the index into `spots`.
    pub fn new(
        texture: &gdk::Texture,
        spots: &[Hotspot],
        on_click: impl Fn(usize) + 'static,
    ) -> DevicePicture {
        let picture = gtk::Picture::for_paintable(texture);
        picture.set_content_fit(gtk::ContentFit::Fill);
        picture.set_can_shrink(true);
        picture.set_can_target(false);
        let lines = gtk::DrawingArea::builder()
            .can_target(false)
            .css_classes(["leader-lines"])
            .build();
        let overlay = gtk::Overlay::new();
        overlay.add_overlay(&picture);
        overlay.add_overlay(&lines);
        let on_click = Rc::new(on_click);
        let hovered = Rc::new(Cell::new(None));
        let dots: Vec<gtk::Button> = spots.iter().map(dot_button).collect();
        let labels: Vec<gtk::Button> = spots.iter().map(label_button).collect();
        for (i, (d, l)) in dots.iter().zip(&labels).enumerate() {
            for b in [d, l] {
                let on_click = on_click.clone();
                b.connect_clicked(move |_| on_click(i));
                track_hover(b, i, &hovered, &lines);
                // The line takes the accent with the selection, set by the page as a class.
                let lines = lines.clone();
                b.connect_css_classes_notify(move |_| lines.queue_draw());
                overlay.add_overlay(b);
            }
        }
        let planner = Rc::new(Planner {
            picture: (f64::from(texture.width()), f64::from(texture.height())),
            spots: spots.iter().map(|s| (s.x, s.y)).collect(),
            last: RefCell::new(None),
        });
        place_children(&overlay, &planner, &picture, &dots, &labels);
        draw_lines(&lines, &planner, &dots, &hovered);
        DevicePicture {
            widget: breakpoint_bin(&overlay, &labels),
            dots,
            labels,
        }
    }
}

fn dot_button(s: &Hotspot) -> gtk::Button {
    let b = gtk::Button::builder()
        .css_classes(["hotspot"])
        .tooltip_text(&s.tooltip)
        .sensitive(s.sensitive)
        .halign(gtk::Align::Start)
        .valign(gtk::Align::Start)
        .build();
    b.update_property(&[gtk::accessible::Property::Label(&s.tooltip)]);
    if s.selected {
        b.add_css_class("selected");
    }
    b
}

/// The name in small dim text over the current action in bold, next to the dot.
fn label_button(s: &Hotspot) -> gtk::Button {
    let text = gtk::Box::new(gtk::Orientation::Vertical, LABEL_TEXT_SPACING);
    // Text hugs the leader line: right-aligned on the left of the picture.
    let (xalign, justify) = if layout::is_left(s.x) {
        (1.0, gtk::Justification::Right)
    } else {
        (0.0, gtk::Justification::Left)
    };
    let name = gtk::Label::builder()
        .label(&s.name)
        .css_classes(["caption", "dim-label"])
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .xalign(xalign)
        .build();
    let action = gtk::Label::builder()
        .label(unbreakable_shortcuts(&s.action))
        .css_classes(["heading"])
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .lines(2)
        .xalign(xalign)
        .justify(justify)
        .build();
    text.set_valign(gtk::Align::Center);
    text.append(&name);
    text.append(&action);
    let b = gtk::Button::builder()
        .child(&text)
        .css_classes(["flat", "hotspot-label"])
        .tooltip_text(&s.tooltip)
        .sensitive(s.sensitive)
        .build();
    b.update_property(&[gtk::accessible::Property::Label(&s.tooltip)]);
    if s.selected {
        b.add_css_class("selected");
    }
    b
}

/// "Ctrl + C" must not break after the "+": the label may only wrap between actions.
fn unbreakable_shortcuts(text: &str) -> String {
    text.replace(" + ", "\u{a0}+\u{a0}")
}

/// Hovering a dot or its label accents the leader line.
fn track_hover(
    b: &gtk::Button,
    i: usize,
    hovered: &Rc<Cell<Option<usize>>>,
    lines: &gtk::DrawingArea,
) {
    let motion = gtk::EventControllerMotion::new();
    let set = |on: bool| {
        let (hovered, lines) = (hovered.clone(), lines.clone());
        move |_: &gtk::EventControllerMotion| {
            hovered.set(on.then_some(i));
            lines.queue_draw();
        }
    };
    motion.connect_enter({
        let f = set(true);
        move |m, _, _| f(m)
    });
    motion.connect_leave(set(false));
    b.add_controller(motion);
}

/// The picture, dots and labels go where `layout::plan` says for the overlay's size.
fn place_children(
    overlay: &gtk::Overlay,
    planner: &Rc<Planner>,
    picture: &gtk::Picture,
    dots: &[gtk::Button],
    labels: &[gtk::Button],
) {
    let (picture, dots, labels) = (picture.clone(), dots.to_vec(), labels.to_vec());
    let planner = planner.clone();
    overlay.connect_get_child_position(move |ov, child| {
        let plan = planner.get(ov.width(), ov.height());
        if child == picture.upcast_ref::<gtk::Widget>() {
            let (x, y, w, h) = plan.picture;
            return Some(rect(x, y, w, h));
        }
        if let Some(i) = dots
            .iter()
            .position(|b| b.upcast_ref::<gtk::Widget>() == child)
        {
            let (cx, cy) = plan.dots[i];
            let half = f64::from(HOTSPOT_SIZE / 2);
            return Some(rect(
                cx - half,
                cy - half,
                f64::from(HOTSPOT_SIZE),
                f64::from(HOTSPOT_SIZE),
            ));
        }
        let i = labels
            .iter()
            .position(|b| b.upcast_ref::<gtk::Widget>() == child)?;
        let l = plan.labels[i]?;
        Some(rect(l.x, l.y, l.w, l.h))
    });
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> gdk::Rectangle {
    gdk::Rectangle::new(
        x.round() as i32,
        y.round() as i32,
        w.round() as i32,
        h.round() as i32,
    )
}

/// Thin lines from each label to its dot; accent while the control is selected or hovered.
fn draw_lines(
    area: &gtk::DrawingArea,
    planner: &Rc<Planner>,
    dots: &[gtk::Button],
    hovered: &Rc<Cell<Option<usize>>>,
) {
    let (planner, dots, hovered) = (planner.clone(), dots.to_vec(), hovered.clone());
    area.set_draw_func(move |area, cr, w, h| {
        let plan = planner.get(w, h);
        // `.leader-lines` sets the CSS colour to the accent: libadwaita 1.5 has no accent API.
        let accent = area.color();
        for (i, label) in plan.labels.iter().enumerate() {
            let Some(label) = label else { continue };
            let on = hovered.get() == Some(i) || dots[i].has_css_class("selected");
            let (ax, ay) = label.anchor();
            let (dx, dy) = plan.dots[i];
            let (vx, vy) = (ax - dx, ay - dy);
            let len = vx.hypot(vy).max(1.0);
            let stop = f64::from(HOTSPOT_SIZE) / 2.0 + LINE_GAP;
            if on {
                cr.set_source_rgba(
                    f64::from(accent.red()),
                    f64::from(accent.green()),
                    f64::from(accent.blue()),
                    1.0,
                );
                cr.set_line_width(LINE_WIDTH_ON);
            } else {
                let (r, g, b, a) = LINE_RGBA;
                cr.set_source_rgba(r, g, b, a);
                cr.set_line_width(LINE_WIDTH);
            }
            cr.move_to(ax, ay);
            cr.line_to(dx + vx / len * stop, dy + vy / len * stop);
            let _ = cr.stroke();
        }
    });
}

/// Hides the labels when the area is narrower than `LABELS_MIN_AREA_W`; the dots stay.
fn breakpoint_bin(overlay: &gtk::Overlay, labels: &[gtk::Button]) -> adw::BreakpointBin {
    let bin = adw::BreakpointBin::new();
    bin.set_child(Some(overlay));
    bin.set_hexpand(true);
    bin.set_vexpand(true);
    let narrow = adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        LABELS_MIN_AREA_W - 1.0,
        adw::LengthUnit::Px,
    );
    let bp = adw::Breakpoint::new(narrow);
    for l in labels {
        bp.add_setter(l, "visible", Some(&false.to_value()));
    }
    bin.add_breakpoint(bp);
    bin
}

type Loaded = Result<gdk::Texture, String>;

thread_local! {
    /// Every picture, for the last foreground colour it was asked in: a change of the device
    /// state must not decode the SVG again.
    static CACHE: RefCell<HashMap<PathBuf, (String, Loaded)>> = RefCell::default();
}

/// The picture at `path`, with `currentColor` replaced by `fg` (the SVGs are line art that
/// takes the text colour, and GTK's own loader would draw black on a dark window).
pub fn load_texture(path: &Path, fg: &gdk::RGBA) -> Loaded {
    cached(path, fg).unwrap_or_else(|| remember(path, fg, decode(path, fg)))
}

/// As `load_texture`, but the window stays alive meanwhile: an SVG takes 0.1 s and more.
pub async fn load_texture_in_background(path: PathBuf, fg: gdk::RGBA) -> Loaded {
    let file = path.clone();
    let r = gio::spawn_blocking(move || decode(&file, &fg)).await;
    let r = r.unwrap_or_else(|_| Err("the decoder panicked".into()));
    remember(&path, &fg, r)
}

/// The picture if it was loaded in this colour last.
pub fn cached(path: &Path, fg: &gdk::RGBA) -> Option<Loaded> {
    CACHE.with_borrow(|c| {
        let (colour, r) = c.get(path)?;
        (*colour == fg.to_string()).then(|| r.clone())
    })
}

fn remember(path: &Path, fg: &gdk::RGBA, r: Loaded) -> Loaded {
    if let Err(e) = &r {
        eprintln!("hidra: picture {}: {e}", path.display());
    }
    CACHE.with_borrow_mut(|c| c.insert(path.to_path_buf(), (fg.to_string(), r.clone())));
    r
}

fn decode(path: &Path, fg: &gdk::RGBA) -> Loaded {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let is_svg = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("svg"));
    if !is_svg {
        return gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes))
            .map_err(|e| e.to_string());
    }
    let text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
    // gdk-pixbuf only recognises an SVG whose `<svg` starts within the first 256 bytes, so
    // a long licence comment before it would make the file "unsupported".
    let root = text.find("<svg").ok_or("not an SVG: no <svg element")?;
    let svg = text[root..].replace("currentColor", &fg.to_string());
    let loader = gdk_pixbuf::PixbufLoader::with_type("svg").map_err(|e| e.to_string())?;
    loader.connect_size_prepared(|l, w, h| {
        let scale = (SVG_MAX_SIDE / w.max(h).max(1)).clamp(1, SVG_RENDER_SCALE);
        l.set_size(w.saturating_mul(scale), h.saturating_mul(scale));
    });
    let written = loader.write(svg.as_bytes());
    let closed = loader.close();
    written.and(closed).map_err(|e| e.to_string())?;
    let pixbuf = loader.pixbuf().ok_or("the SVG has no image")?;
    Ok(gdk::Texture::for_pixbuf(&pixbuf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_picture_stays_for_the_last_colour() {
        let (a, b) = (Path::new("a.svg"), Path::new("b.svg"));
        let (black, white) = (gdk::RGBA::BLACK, gdk::RGBA::WHITE);
        let failed = |why: &str| Err::<gdk::Texture, _>(why.to_string());
        let _ = remember(a, &black, failed("a"));
        let _ = remember(b, &black, failed("b"));
        assert_eq!(cached(a, &black).map(Result::err), Some(Some("a".into())));
        assert_eq!(cached(b, &black).map(Result::err), Some(Some("b".into())));
        assert!(cached(a, &white).is_none());
        let _ = remember(a, &white, failed("a white"));
        assert!(cached(a, &white).is_some());
        assert!(cached(a, &black).is_none(), "one colour each: old ones go");
    }

    #[test]
    fn shortcuts_wrap_only_between_actions() {
        assert_eq!(unbreakable_shortcuts("Ctrl + C"), "Ctrl\u{a0}+\u{a0}C");
        assert_eq!(unbreakable_shortcuts("A / B"), "A / B");
    }
}
