//! Where the Buttons page puts things: the picture, a dot per control and a label beside the
//! picture. Pure geometry, so it is tested without a display.

/// Free space kept around the picture and the labels.
pub const MARGIN: f64 = 20.0;
pub const LABEL_H: f64 = 62.0;
/// Between the picture and a label (the leader line starts there).
pub const LABEL_GAP: f64 = 16.0;
pub const LABEL_MIN_W: f64 = 140.0;
pub const LABEL_MAX_W: f64 = 220.0;
/// Below this width of the picture area the labels are hidden and only the dots remain.
pub const LABELS_MIN_AREA_W: f64 = 640.0;
/// Controls with `x` below this are labelled on the left of the picture.
const LEFT_OF: f32 = 0.5;

/// True when the label of a control at fraction `x` of the picture sits on its left.
pub fn is_left(x: f32) -> bool {
    x < LEFT_OF
}

/// Top of each label for wanted centres `ys` (in the same order): labels `item_h` tall, at
/// least `item_h` apart, inside `0..=height` when they fit, each as near as possible to its
/// wanted centre. If they cannot all fit they are spread evenly over the height instead.
pub fn spread(ys: &[f64], item_h: f64, height: f64) -> Vec<f64> {
    let mut order: Vec<usize> = (0..ys.len()).collect();
    order.sort_by(|&a, &b| ys[a].total_cmp(&ys[b]));
    if ys.len() as f64 * item_h > height {
        return evenly(&order, item_h, height);
    }
    let mut blocks: Vec<Block> = Vec::new();
    for i in order {
        blocks.push(Block {
            members: vec![i],
            sum: ys[i] - item_h / 2.0,
        });
        // Neighbours that overlap are merged, until none do.
        while let [.., prev, last] = blocks.as_slice() {
            if prev.top(item_h, height) + prev.len() * item_h <= last.top(item_h, height) + 1e-9 {
                break;
            }
            let last = blocks.pop().expect("two blocks");
            blocks.last_mut().expect("two blocks").absorb(last, item_h);
        }
    }
    let mut tops = vec![0.0; ys.len()];
    for b in &blocks {
        for (slot, &i) in b.members.iter().enumerate() {
            tops[i] = b.top(item_h, height) + slot as f64 * item_h;
        }
    }
    tops
}

/// Too many labels for the height: the first at the top, the last at the bottom.
fn evenly(order: &[usize], item_h: f64, height: f64) -> Vec<f64> {
    let step = if order.len() > 1 {
        (height - item_h).max(0.0) / (order.len() - 1) as f64
    } else {
        0.0
    };
    let mut tops = vec![0.0; order.len()];
    for (rank, &i) in order.iter().enumerate() {
        tops[i] = rank as f64 * step;
    }
    tops
}

/// Labels that touch, stacked: placed at the mean of their wanted tops, kept in range.
struct Block {
    /// Indices into the input, top to bottom.
    members: Vec<usize>,
    /// Sum of wanted tops, each minus the offset of its slot inside the block.
    sum: f64,
}

impl Block {
    fn len(&self) -> f64 {
        self.members.len() as f64
    }

    fn top(&self, item_h: f64, height: f64) -> f64 {
        (self.sum / self.len()).clamp(0.0, height - self.len() * item_h)
    }

    fn absorb(&mut self, below: Block, item_h: f64) {
        self.sum += below.sum - self.len() * below.len() * item_h;
        self.members.extend(below.members);
    }
}

/// Centre of a hotspot in widget coordinates: the picture is painted `Contain`-fitted and
/// centred, so the fractions `x`, `y` apply to that rectangle, not to the widget.
pub fn hotspot_rect(
    picture_w: f64,
    picture_h: f64,
    widget_w: f64,
    widget_h: f64,
    x: f64,
    y: f64,
) -> (f64, f64) {
    if picture_w <= 0.0 || picture_h <= 0.0 {
        return (0.0, 0.0);
    }
    let scale = (widget_w / picture_w).min(widget_h / picture_h);
    let (w, h) = (picture_w * scale, picture_h * scale);
    ((widget_w - w) / 2.0 + x * w, (widget_h - h) / 2.0 + y * h)
}

/// A label's box in area coordinates, and the side of the picture it is on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LabelBox {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub left: bool,
}

impl LabelBox {
    /// Where the leader line starts: the middle of the edge facing the picture.
    pub fn anchor(&self) -> (f64, f64) {
        let x = if self.left { self.x + self.w } else { self.x };
        (x, self.y + self.h / 2.0)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    /// Picture rectangle `(x, y, w, h)`.
    pub picture: (f64, f64, f64, f64),
    /// Dot centre of each spot, in input order.
    pub dots: Vec<(f64, f64)>,
    /// Label of each spot; all `None` when the area is too narrow for labels.
    pub labels: Vec<Option<LabelBox>>,
}

/// Lays out a `pic` (width, height) picture with one dot per spot (fractions of the
/// picture) in an `area` (width, height).
pub fn plan(pic: (f64, f64), area: (f64, f64), spots: &[(f32, f32)]) -> Plan {
    let with_labels = area.0 >= LABELS_MIN_AREA_W;
    let side = if with_labels {
        MARGIN + LABEL_GAP + LABEL_MIN_W
    } else {
        MARGIN
    };
    let avail = (
        (area.0 - 2.0 * side).max(1.0),
        (area.1 - 2.0 * MARGIN).max(1.0),
    );
    let scale = if pic.0 > 0.0 && pic.1 > 0.0 {
        (avail.0 / pic.0).min(avail.1 / pic.1)
    } else {
        0.0
    };
    let (w, h) = (pic.0 * scale, pic.1 * scale);
    let (x, y) = ((area.0 - w) / 2.0, (area.1 - h) / 2.0);
    let dots: Vec<(f64, f64)> = spots
        .iter()
        .map(|&(sx, sy)| {
            let (dx, dy) = hotspot_rect(pic.0, pic.1, w, h, f64::from(sx), f64::from(sy));
            (x + dx, y + dy)
        })
        .collect();
    let labels = if with_labels {
        place_labels(spots, &dots, (x, w), area.1)
    } else {
        vec![None; spots.len()]
    };
    Plan {
        picture: (x, y, w, h),
        dots,
        labels,
    }
}

/// A label for each spot, in a column on its side of the picture (`x`, width), as near as
/// possible to its dot.
fn place_labels(
    spots: &[(f32, f32)],
    dots: &[(f64, f64)],
    picture: (f64, f64),
    area_h: f64,
) -> Vec<Option<LabelBox>> {
    let (x, w) = picture;
    let label_w = (x - LABEL_GAP - MARGIN).min(LABEL_MAX_W);
    let mut labels = vec![None; spots.len()];
    for left in [true, false] {
        let ids: Vec<usize> = (0..spots.len())
            .filter(|&i| is_left(spots[i].0) == left)
            .collect();
        let ys: Vec<f64> = ids.iter().map(|&i| dots[i].1 - MARGIN).collect();
        let tops = spread(&ys, LABEL_H, area_h - 2.0 * MARGIN);
        let lx = if left {
            x - LABEL_GAP - label_w
        } else {
            x + w + LABEL_GAP
        };
        for (i, top) in ids.into_iter().zip(tops) {
            labels[i] = Some(LabelBox {
                x: lx,
                y: top + MARGIN,
                w: label_w,
                h: LABEL_H,
                left,
            });
        }
    }
    labels
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: f64 = 56.0;

    fn no_overlap(tops: &[f64]) {
        let mut s = tops.to_vec();
        s.sort_by(f64::total_cmp);
        for w in s.windows(2) {
            assert!(w[1] - w[0] >= H - 1e-9, "{tops:?}");
        }
    }

    #[test]
    fn three_at_one_height_do_not_overlap() {
        let tops = spread(&[200.0, 200.0, 200.0], H, 600.0);
        no_overlap(&tops);
        // Centred on the wanted height as a group.
        let mid = tops[1] + H / 2.0;
        assert!((mid - 200.0).abs() < 1e-9, "{tops:?}");
    }

    #[test]
    fn order_is_kept() {
        let ys = [300.0, 120.0, 130.0, 125.0, 500.0];
        let tops = spread(&ys, H, 600.0);
        no_overlap(&tops);
        let order = |v: &[f64]| {
            let mut i: Vec<usize> = (0..v.len()).collect();
            i.sort_by(|&a, &b| v[a].total_cmp(&v[b]).then(a.cmp(&b)));
            i
        };
        assert_eq!(order(&tops), order(&ys));
    }

    #[test]
    fn spread_input_is_unchanged() {
        let ys = [100.0, 200.0, 400.0];
        let tops = spread(&ys, H, 600.0);
        for (t, y) in tops.iter().zip(ys) {
            assert!((t + H / 2.0 - y).abs() < 1e-9, "{tops:?}");
        }
    }

    #[test]
    fn last_item_near_the_bottom_is_pushed_up() {
        let tops = spread(&[590.0], H, 600.0);
        assert!((tops[0] - (600.0 - H)).abs() < 1e-9, "{tops:?}");
        let tops = spread(&[560.0, 590.0], H, 600.0);
        no_overlap(&tops);
        assert!(tops.iter().all(|t| *t >= -1e-9 && *t <= 600.0 - H + 1e-9));
        let tops = spread(&[5.0], H, 600.0);
        assert!(tops[0].abs() < 1e-9);
    }

    #[test]
    fn too_many_items_are_evenly_spaced() {
        let tops = spread(&[10.0, 20.0, 30.0, 40.0], H, 100.0);
        assert_eq!(tops.len(), 4);
        let step = tops[1] - tops[0];
        assert!(step > 0.0);
        for w in tops.windows(2) {
            assert!((w[1] - w[0] - step).abs() < 1e-9, "{tops:?}");
        }
        assert!(tops[0].abs() < 1e-9 && (tops[3] - (100.0 - H)).abs() < 1e-9);
        // Even less room than one item: still no panic.
        assert_eq!(spread(&[1.0, 2.0], H, 10.0).len(), 2);
    }

    #[test]
    fn empty_input() {
        assert!(spread(&[], H, 600.0).is_empty());
    }

    const SPOTS: [(f32, f32); 9] = [
        (0.438, 0.250),
        (0.732, 0.264),
        (0.559, 0.271),
        (0.266, 0.675),
        (0.288, 0.594),
        (0.170, 0.686),
        (0.559, 0.343),
        (0.559, 0.174),
        (0.32, 0.458),
    ];

    #[test]
    fn labels_fit_and_never_overlap() {
        for area in [
            (1040.0, 640.0),
            (700.0, 440.0),
            (640.0, 420.0),
            (1500.0, 900.0),
        ] {
            let p = plan((560.0, 720.0), area, &SPOTS);
            let boxes: Vec<LabelBox> = p.labels.iter().map(|l| l.expect("labels shown")).collect();
            for b in &boxes {
                assert!(b.x >= 0.0 && b.x + b.w <= area.0, "{area:?} {b:?}");
                assert!(b.y >= 0.0 && b.y + b.h <= area.1, "{area:?} {b:?}");
                assert!(b.w >= LABEL_MIN_W, "{area:?} {b:?}");
            }
            for (i, a) in boxes.iter().enumerate() {
                for b in &boxes[i + 1..] {
                    let apart = a.left != b.left || (a.y - b.y).abs() >= LABEL_H - 1e-9;
                    assert!(apart, "{area:?} {a:?} {b:?}");
                }
            }
        }
    }

    #[test]
    fn narrow_area_has_dots_only() {
        let p = plan((560.0, 720.0), (639.0, 500.0), &SPOTS);
        assert!(p.labels.iter().all(Option::is_none));
        let (x, y, w, h) = p.picture;
        assert!(x >= 0.0 && x + w <= 639.0 && y >= 0.0 && y + h <= 500.0);
        for (dx, dy) in p.dots {
            assert!(dx >= x && dx <= x + w && dy >= y && dy <= y + h);
        }
    }

    #[test]
    fn sides_follow_x() {
        let p = plan((560.0, 720.0), (1040.0, 640.0), &SPOTS);
        for (s, l) in SPOTS.iter().zip(&p.labels) {
            assert_eq!(l.expect("label").left, s.0 < 0.5);
        }
    }

    fn close(a: (f64, f64), b: (f64, f64)) {
        assert!(
            (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9,
            "{a:?} != {b:?}"
        );
    }

    #[test]
    fn hotspot_position() {
        // Letterboxed: 2:1 picture in a square widget, bars above and below.
        close(
            hotspot_rect(200.0, 100.0, 400.0, 400.0, 0.5, 0.5),
            (200.0, 200.0),
        );
        close(
            hotspot_rect(200.0, 100.0, 400.0, 400.0, 0.0, 0.0),
            (0.0, 100.0),
        );
        close(
            hotspot_rect(200.0, 100.0, 400.0, 400.0, 1.0, 1.0),
            (400.0, 300.0),
        );
        // Pillarboxed: 1:2 picture in a wide widget, bars left and right.
        close(
            hotspot_rect(100.0, 200.0, 400.0, 200.0, 0.0, 0.0),
            (150.0, 0.0),
        );
        close(
            hotspot_rect(100.0, 200.0, 400.0, 200.0, 1.0, 0.25),
            (250.0, 50.0),
        );
        // Exact fit and a smaller widget: pure scaling.
        close(
            hotspot_rect(640.0, 340.0, 320.0, 170.0, 0.25, 0.5),
            (80.0, 85.0),
        );
        // No picture yet: no panic, no NaN.
        close(hotspot_rect(0.0, 0.0, 400.0, 400.0, 0.5, 0.5), (0.0, 0.0));
    }
}
