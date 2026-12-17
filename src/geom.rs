//! Rectangles, easing, and the fan layout. Pure math, no Win32 calls.

use std::f32::consts::PI;

use windows_sys::Win32::Foundation::RECT;

/// Integer rectangle in screen or client pixels (right/bottom exclusive).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }

    pub fn area(&self) -> i64 {
        self.width().max(0) as i64 * self.height().max(0) as i64
    }

    pub fn is_empty(&self) -> bool {
        self.width() <= 0 || self.height() <= 0
    }

    pub fn intersect(&self, o: &Rect) -> Rect {
        Rect {
            left: self.left.max(o.left),
            top: self.top.max(o.top),
            right: self.right.min(o.right),
            bottom: self.bottom.min(o.bottom),
        }
    }

    pub fn union(&self, o: &Rect) -> Rect {
        Rect {
            left: self.left.min(o.left),
            top: self.top.min(o.top),
            right: self.right.max(o.right),
            bottom: self.bottom.max(o.bottom),
        }
    }

    pub fn inflate(&self, d: i32) -> Rect {
        Rect { left: self.left - d, top: self.top - d, right: self.right + d, bottom: self.bottom + d }
    }

    pub fn offset(&self, dx: i32, dy: i32) -> Rect {
        Rect { left: self.left + dx, top: self.top + dy, right: self.right + dx, bottom: self.bottom + dy }
    }

    pub fn to_win(self) -> RECT {
        RECT { left: self.left, top: self.top, right: self.right, bottom: self.bottom }
    }
}

impl From<RECT> for Rect {
    fn from(r: RECT) -> Self {
        Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
    }
}

/// Intersection area divided by the smaller rectangle's area: 1.0 when one
/// rectangle sits entirely inside the other, 0.0 when they don't touch.
pub fn overlap_ratio(a: &Rect, b: &Rect) -> f32 {
    let smaller = a.area().min(b.area());
    if smaller == 0 {
        return 0.0;
    }
    a.intersect(b).area() as f32 / smaller as f32
}

/// Float rectangle used while animating.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }

    pub fn lerp(a: RectF, b: RectF, t: f32) -> RectF {
        RectF { x: lerp(a.x, b.x, t), y: lerp(a.y, b.y, t), w: lerp(a.w, b.w, t), h: lerp(a.h, b.h, t) }
    }

    pub fn inflate(&self, d: f32) -> RectF {
        RectF { x: self.x - d, y: self.y - d, w: self.w + 2.0 * d, h: self.h + 2.0 * d }
    }

    pub fn scale_about_center(&self, s: f32) -> RectF {
        let (cx, cy) = self.center();
        let (w, h) = (self.w * s, self.h * s);
        RectF { x: cx - w / 2.0, y: cy - h / 2.0, w, h }
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    pub fn to_rect(self) -> Rect {
        Rect {
            left: self.x.round() as i32,
            top: self.y.round() as i32,
            right: self.right().round() as i32,
            bottom: self.bottom().round() as i32,
        }
    }
}

impl From<Rect> for RectF {
    fn from(r: Rect) -> Self {
        RectF { x: r.left as f32, y: r.top as f32, w: r.width() as f32, h: r.height() as f32 }
    }
}

pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

pub fn clamp01(t: f32) -> f32 {
    t.clamp(0.0, 1.0)
}

pub fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

pub fn ease_in_out_cubic(t: f32) -> f32 {
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }
}

/// How far each card is offset from the previous one, as a fraction of the
/// previous card's width. Below 1.0 the cards overlap like a hand of cards.
pub const FAN_STEP: f32 = 0.58;

/// Lays out one card per aspect ratio (width / height) in an overlapping arc,
/// centered on `anchor` (the window the gesture was drawn on) and kept inside
/// `bounds`. The middle card sits highest; the outer cards drop along the arc.
pub fn fan_layout(aspects: &[f32], anchor: RectF, bounds: RectF, scale: f32) -> Vec<RectF> {
    let n = aspects.len();
    if n == 0 {
        return Vec::new();
    }
    let aspects: Vec<f32> = aspects.iter().map(|a| a.clamp(0.4, 2.6)).collect();
    let span = |h: f32| aspects[..n - 1].iter().map(|a| a * h * FAN_STEP).sum::<f32>() + aspects[n - 1] * h;

    // Room above the fan for the hover lift and the title label.
    let head = 56.0 * scale;
    let mut h = (anchor.h * 0.5).max(140.0 * scale).min((bounds.h - head) * 0.8);
    if span(h) > bounds.w {
        h *= bounds.w / span(h);
    }
    let arc = if n > 1 { h * 0.16 } else { 0.0 };
    let total = span(h);
    let left = (anchor.center().0 - total / 2.0).clamp(bounds.x, (bounds.right() - total).max(bounds.x));
    let block = h + arc;
    let top = (anchor.center().1 - block / 2.0).clamp(bounds.y + head, (bounds.bottom() - block).max(bounds.y + head));

    let mid = (n - 1) as f32 / 2.0;
    let mut x = left;
    aspects
        .iter()
        .enumerate()
        .map(|(i, &a)| {
            let d = if n > 1 { (i as f32 - mid) / mid } else { 0.0 };
            let card = RectF { x, y: top + arc * d * d, w: a * h, h };
            x += a * h * FAN_STEP;
            card
        })
        .collect()
}

/// Packs cards of equal height and the given aspect ratios (width / height)
/// into left-aligned rows inside `area`, like a wall of plugin previews. Picks
/// the tallest height between `min_h` and `max_h` that fits; at `min_h` the
/// rows may run past the bottom.
pub fn flow_layout(aspects: &[f32], area: RectF, gap: f32, min_h: f32, max_h: f32) -> Vec<RectF> {
    let place = |h: f32| -> (Vec<RectF>, f32) {
        let (mut x, mut y) = (0.0f32, 0.0f32);
        let mut out = Vec::with_capacity(aspects.len());
        for &a in aspects {
            let w = (a * h).min(area.w);
            if x > 0.0 && x + w > area.w {
                x = 0.0;
                y += h + gap;
            }
            out.push(RectF { x: area.x + x, y: area.y + y, w, h });
            x += w + gap;
        }
        let bottom = if aspects.is_empty() { 0.0 } else { y + h };
        (out, bottom)
    };
    if place(max_h).1 <= area.h {
        return place(max_h).0;
    }
    let (mut lo, mut hi) = (min_h, max_h);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if place(mid).1 <= area.h { lo = mid } else { hi = mid }
    }
    place(lo.floor()).0
}

/// A damped spring for one value. Each step uses the exact solution of the
/// spring's motion, so it moves the same at any frame rate and can't blow up
/// after a long stall.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spring {
    pub pos: f32,
    pub vel: f32,
}

impl Spring {
    pub fn new(pos: f32) -> Spring {
        Spring { pos, vel: 0.0 }
    }

    /// Moves toward `target` for `dt` seconds. `freq` is the undamped angular
    /// frequency (radians per second; higher is snappier); `damping` 1.0 is
    /// critical (no overshoot), below it overshoots a little. Above 1.0 is
    /// treated as 1.0.
    pub fn step(&mut self, target: f32, dt: f32, freq: f32, damping: f32) {
        if dt <= 0.0 || freq <= 0.0 {
            return;
        }
        let (w, z) = (freq, damping.clamp(0.0, 1.0));
        let (x0, v0) = (self.pos - target, self.vel);
        let decay = (-z * w * dt).exp();
        let (x, v) = if z > 0.999 {
            let c = v0 + w * x0;
            ((x0 + c * dt) * decay, (v0 - w * c * dt) * decay)
        } else {
            let wd = w * (1.0 - z * z).sqrt();
            let (s, c) = (wd * dt).sin_cos();
            (decay * (x0 * c + (v0 + z * w * x0) / wd * s), decay * (v0 * c - (w * w * x0 + z * w * v0) / wd * s))
        };
        self.pos = target + x;
        self.vel = v;
    }

    /// Snaps to `target` once further motion would be invisible. True when at rest.
    pub fn settle(&mut self, target: f32, eps: f32) -> bool {
        if (self.pos - target).abs() < eps && self.vel.abs() < eps * 10.0 {
            self.pos = target;
            self.vel = 0.0;
        }
        self.pos == target && self.vel == 0.0
    }
}

/// Four springs moving a rectangle.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SpringRect {
    pub x: Spring,
    pub y: Spring,
    pub w: Spring,
    pub h: Spring,
}

impl SpringRect {
    pub fn new(r: RectF) -> SpringRect {
        SpringRect { x: Spring::new(r.x), y: Spring::new(r.y), w: Spring::new(r.w), h: Spring::new(r.h) }
    }

    pub fn rect(&self) -> RectF {
        RectF { x: self.x.pos, y: self.y.pos, w: self.w.pos.max(1.0), h: self.h.pos.max(1.0) }
    }

    /// Steps all four springs; true when the rectangle has come to rest on `to`.
    pub fn step(&mut self, to: RectF, dt: f32, freq: f32, damping: f32) -> bool {
        let mut rest = true;
        for (s, t) in [(&mut self.x, to.x), (&mut self.y, to.y), (&mut self.w, to.w), (&mut self.h, to.h)] {
            s.step(t, dt, freq, damping);
            rest &= s.settle(t, 0.05);
        }
        rest
    }
}

/// How far a rectangle of half-size (hw, hh) reaches from its center along
/// the unit direction (ux, uy).
fn reach(hw: f32, hh: f32, ux: f32, uy: f32) -> f32 {
    hw * ux.abs() + hh * uy.abs()
}

/// Whether two rectangles come closer than `gap` to each other.
fn crowded(a: &RectF, b: &RectF, gap: f32) -> bool {
    a.x < b.right() + gap && b.x < a.right() + gap && a.y < b.bottom() + gap && b.y < a.bottom() + gap
}

/// Cards of height `h` and the given aspect ratios on `rings` rings around a
/// circle of radius `hole` at `center`. Directions spread evenly, then lean
/// toward the long axis of `bounds`, so a wide monitor gets more cards beside
/// the circle than above and below it (`tilt` 0 spreads them evenly). Each card's nearest edge sits `gap`
/// outside the circle (or outside the ring inside it), so the rings hug it.
#[allow(clippy::too_many_arguments)]
fn ring_place(
    aspects: &[f32],
    center: (f32, f32),
    hole: f32,
    bounds: RectF,
    gap: f32,
    h: f32,
    rings: usize,
    tilt: f32,
) -> Vec<RectF> {
    let n = aspects.len();
    let rings = rings.clamp(1, n.max(1));
    let avg_w = aspects.iter().sum::<f32>() / n.max(1) as f32 * h;
    // Cards per ring in proportion to each ring's circumference, inner first.
    let size = |j: usize| hole + gap + (j as f32 + 0.5) * (avg_w.max(h) + gap);
    let total: f32 = (0..rings).map(size).sum();
    let mut counts = Vec::with_capacity(rings);
    let (mut acc, mut given) = (0.0f32, 0usize);
    for j in 0..rings {
        acc += size(j) / total * n as f32;
        let upto = if j + 1 == rings { n } else { (acc.round() as usize).clamp(given + 1, n - (rings - j - 1)) };
        counts.push(upto - given);
        given = upto;
    }
    let aspect = (bounds.w / bounds.h.max(1.0)).clamp(0.25, 4.0);
    let mut out = Vec::with_capacity(n);
    let mut first = 0;
    for (j, &count) in counts.iter().enumerate() {
        // Outer rings lean further toward the long axis, where the room is.
        let lean = aspect.powf(tilt * (1.0 + 0.5 * j as f32));
        // Four cards go in the corners rather than straight above and below;
        // alternate rings are staggered by half a step.
        let offset = if count % 4 == 0 { 0.5 } else { 0.0 } + 0.5 * (j % 2) as f32;
        for k in 0..count {
            let (hw, hh) = (aspects[first + k] * h / 2.0, h / 2.0);
            // Start on the left and go clockwise (screen y points down).
            let t = PI + 2.0 * PI * (k as f32 + offset) / count as f32;
            let (dx, dy) = (t.cos() * lean, t.sin());
            let len = dx.hypot(dy).max(1e-6);
            let (ux, uy) = (dx / len, dy / len);
            let inner = j as f32 * (2.0 * reach(avg_w / 2.0, h / 2.0, ux, uy) + gap);
            let d = hole + gap + inner + reach(hw, hh, ux, uy);
            let (cx, cy) = (center.0 + ux * d, center.1 + uy * d);
            out.push(RectF { x: cx - hw, y: cy - hh, w: 2.0 * hw, h });
        }
        first += count;
    }
    out
}

fn ring_fits(cards: &[RectF], bounds: &RectF, gap: f32) -> bool {
    let inside = |r: &RectF| {
        r.x >= bounds.x - 0.5
            && r.y >= bounds.y - 0.5
            && r.right() <= bounds.right() + 0.5
            && r.bottom() <= bounds.bottom() + 0.5
    };
    cards.iter().all(inside)
        && (0..cards.len()).all(|i| (i + 1..cards.len()).all(|k| !crowded(&cards[i], &cards[k], gap)))
}

/// Lays cards (aspect ratios, width / height) out in a compact ring around a
/// circle of radius `hole` at `center`, inside `bounds`: one ring while they
/// fit, more rings when there are many. Picks the largest card height between
/// `min_h` and `max_h` that keeps the cards `gap / 2` apart, off the circle
/// and on screen. None when even `min_h` doesn't fit.
pub fn ring_layout(
    aspects: &[f32],
    center: (f32, f32),
    hole: f32,
    bounds: RectF,
    gap: f32,
    min_h: f32,
    max_h: f32,
) -> Option<Vec<RectF>> {
    let n = aspects.len();
    if n == 0 {
        return Some(Vec::new());
    }
    let aspects: Vec<f32> = aspects.iter().map(|a| a.clamp(0.4, 2.6)).collect();
    let place = |h: f32, rings: usize, tilt: f32| ring_place(&aspects, center, hole, bounds, gap, h, rings, tilt);
    let mut best: Option<(f32, usize, f32)> = None;
    // Fewest rings first; on each, lean toward the long axis, then less.
    let tries = (1..=n.min(4)).flat_map(|rings| [1.0, 0.5, 0.0].map(|tilt| (rings, tilt)));
    for (rings, tilt) in tries {
        let fits = |h: f32| ring_fits(&place(h, rings, tilt), &bounds, gap / 2.0);
        let h = if fits(max_h) {
            max_h
        } else if !fits(min_h) {
            continue;
        } else {
            let (mut lo, mut hi) = (min_h, max_h);
            for _ in 0..16 {
                let mid = (lo + hi) / 2.0;
                if fits(mid) { lo = mid } else { hi = mid }
            }
            lo
        };
        // Another ring has to buy clearly bigger cards to be worth it.
        if best.is_none_or(|(b, r, _)| h > b * if rings > r { 1.08 } else { 1.001 }) {
            best = Some((h, rings, tilt));
        }
        if h >= max_h {
            break;
        }
    }
    best.map(|(h, rings, tilt)| place(h, rings, tilt))
}

/// The restored launcher's grow, kept so tests can measure `zoom` against it.
/// Where a hovered card grew to so it can be read: about `want_h` tall (and
/// at least `min_grow` times its size), pulled toward `toward` (the sphere) as
/// far as it can go while still covering its own spot, and kept inside
/// `bounds`. Because it always covers its spot, a cursor over the card stays
/// over it the whole time it grows and shrinks.
#[cfg(test)]
pub fn focus_rect(card: RectF, want_h: f32, min_grow: f32, toward: (f32, f32), bounds: RectF) -> RectF {
    let grow = (want_h / card.h.max(1.0)).max(min_grow);
    let grow = grow.min(bounds.w / card.w.max(1.0)).min(bounds.h / card.h.max(1.0)).max(1.0);
    let (w, h) = (card.w * grow, card.h * grow);
    let (cx, cy) = card.center();
    // How far the center can move on each axis and still cover the card.
    let (sx, sy) = ((w - card.w) / 2.0, (h - card.h) / 2.0);
    let x = cx + (toward.0 - cx).clamp(-sx, sx) - w / 2.0;
    let y = cy + (toward.1 - cy).clamp(-sy, sy) - h / 2.0;
    RectF {
        x: x.clamp(bounds.x, (bounds.right() - w).max(bounds.x)),
        y: y.clamp(bounds.y, (bounds.bottom() - h).max(bounds.y)),
        w,
        h,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Springs.

    fn run(freq: f32, damping: f32, hz: f32, secs: f32) -> Spring {
        let mut s = Spring::new(0.0);
        let dt = 1.0 / hz;
        for _ in 0..(secs * hz).round() as usize {
            s.step(100.0, dt, freq, damping);
        }
        s
    }

    #[test]
    fn spring_reaches_its_target() {
        let s = run(14.0, 0.8, 60.0, 2.0);
        assert!((s.pos - 100.0).abs() < 0.1, "{s:?}");
    }

    #[test]
    fn spring_moves_the_same_at_any_frame_rate() {
        for secs in [0.1f32, 0.2, 0.5] {
            let slow = run(14.0, 0.8, 30.0, secs);
            let fast = run(14.0, 0.8, 120.0, secs);
            assert!((slow.pos - fast.pos).abs() < 0.01, "{secs}s: {} vs {}", slow.pos, fast.pos);
        }
    }

    #[test]
    fn critically_damped_spring_does_not_overshoot() {
        let mut s = Spring::new(0.0);
        for _ in 0..200 {
            s.step(100.0, 1.0 / 60.0, 20.0, 1.0);
            assert!(s.pos <= 100.0 + 1e-3, "{s:?}");
        }
    }

    #[test]
    fn spring_survives_a_long_stall() {
        let mut s = Spring::new(0.0);
        s.step(100.0, 0.5, 30.0, 0.8);
        assert!(s.pos.is_finite() && s.pos > 50.0 && s.pos < 130.0, "{s:?}");
    }

    #[test]
    fn spring_rect_settles_exactly() {
        let to = RectF { x: 10.0, y: 20.0, w: 300.0, h: 200.0 };
        let mut r = SpringRect::new(RectF { x: 500.0, y: 500.0, w: 10.0, h: 10.0 });
        let mut rest = false;
        for _ in 0..240 {
            rest = r.step(to, 1.0 / 60.0, 14.0, 0.85);
        }
        assert!(rest);
        assert_eq!(r.rect(), to);
    }

    // Ring layout.

    const WIDE: RectF = RectF { x: 40.0, y: 88.0, w: 3360.0, h: 1250.0 };
    const TALL: RectF = RectF { x: 40.0, y: 88.0, w: 1000.0, h: 1700.0 };

    fn check_ring(cards: &[RectF], center: (f32, f32), hole: f32, bounds: &RectF, gap: f32) {
        for (i, c) in cards.iter().enumerate() {
            assert!(inside(c, bounds), "card {i} {c:?} leaves {bounds:?}");
            // Nearest point of the card to the center stays outside the circle.
            let nx = center.0.clamp(c.x, c.right());
            let ny = center.1.clamp(c.y, c.bottom());
            let d = (nx - center.0).hypot(ny - center.1);
            assert!(d >= hole + gap * 0.99, "card {i} {c:?} cuts into the sphere: {d}");
            for (k, o) in cards.iter().enumerate().skip(i + 1) {
                assert!(!crowded(c, o, gap / 2.0 - 0.01), "cards {i} and {k} touch: {c:?} {o:?}");
            }
        }
    }

    fn ring(n: usize, aspect: f32, bounds: RectF, hole: f32) -> (Vec<RectF>, (f32, f32)) {
        let center = bounds.center();
        let cards = ring_layout(&vec![aspect; n], center, hole, bounds, 22.0, 56.0, 230.0)
            .unwrap_or_else(|| panic!("{n} cards don't fit in {bounds:?}"));
        check_ring(&cards, center, hole, &bounds, 22.0);
        (cards, center)
    }

    #[test]
    fn ring_of_nothing_is_empty() {
        assert!(ring_layout(&[], (0.0, 0.0), 100.0, WIDE, 22.0, 56.0, 230.0).unwrap().is_empty());
    }

    #[test]
    fn one_card_hugs_the_sphere() {
        let (cards, center) = ring(1, 1.6, WIDE, 400.0);
        let c = cards[0];
        assert_eq!(c.h, 230.0);
        // On the left, its right edge one gap from the sphere.
        assert!((center.0 - c.right() - 422.0).abs() < 1.0, "{c:?}");
        assert!((c.center().1 - center.1).abs() < 1.0);
    }

    #[test]
    fn two_cards_sit_left_and_right() {
        let (cards, center) = ring(2, 1.6, WIDE, 400.0);
        assert!(cards[0].right() < center.0 && cards[1].x > center.0, "{cards:?}");
    }

    #[test]
    fn ring_stays_compact_on_an_ultrawide() {
        // Five windows on a 3440-wide monitor: close around the sphere, not
        // pushed out to the far edges.
        let (cards, center) = ring(5, 1.78, WIDE, 420.0);
        for c in &cards {
            let far = (c.center().0 - center.0).abs();
            assert!(far < 420.0 + 22.0 + 230.0 * 1.78 + 1.0, "{c:?} is {far} px out");
        }
    }

    #[test]
    fn many_cards_shrink_or_add_rings_and_never_overlap() {
        for n in [3, 8, 16, 24, 40] {
            ring(n, 1.6, WIDE, 320.0);
        }
        for n in [3, 8, 16] {
            ring(n, 1.6, TALL, 320.0);
        }
        // A crowded portrait monitor may not fit a ring; the launcher then
        // falls back to rows beside the sphere. Whatever comes back is sound.
        for n in [24, 40] {
            if let Some(cards) = ring_layout(&vec![1.6; n], TALL.center(), 320.0, TALL, 22.0, 56.0, 230.0) {
                check_ring(&cards, TALL.center(), 320.0, &TALL, 22.0);
            }
        }
    }

    #[test]
    fn more_cards_never_get_bigger() {
        let mut last = f32::MAX;
        for n in [1, 4, 10, 20, 30] {
            let (cards, _) = ring(n, 1.6, WIDE, 420.0);
            assert!(cards[0].h <= last + 0.5, "{n}: {} after {last}", cards[0].h);
            last = cards[0].h;
        }
    }

    #[test]
    fn mixed_aspects_fit_in_portrait() {
        let aspects = [0.5, 2.4, 1.0, 1.78, 0.75, 2.0, 1.33];
        let center = TALL.center();
        let cards = ring_layout(&aspects, center, 300.0, TALL, 22.0, 56.0, 230.0).expect("fits");
        check_ring(&cards, center, 300.0, &TALL, 22.0);
    }

    #[test]
    fn ring_gives_up_when_nothing_fits() {
        let tiny = RectF { x: 0.0, y: 0.0, w: 400.0, h: 400.0 };
        assert!(ring_layout(&[1.6; 12], (200.0, 200.0), 180.0, tiny, 22.0, 56.0, 230.0).is_none());
    }

    // Focus.

    #[test]
    fn focus_grows_covers_its_spot_and_leans_toward_the_sphere() {
        let card = RectF { x: 200.0, y: 500.0, w: 240.0, h: 150.0 };
        let sphere = (1700.0, 700.0);
        let f = focus_rect(card, 400.0, 1.4, sphere, WIDE);
        assert!((f.h - 400.0).abs() < 0.5);
        assert!((f.w / f.h - card.w / card.h).abs() < 1e-3, "keeps its aspect");
        assert!(f.x <= card.x && f.y <= card.y && f.right() >= card.right() && f.bottom() >= card.bottom());
        assert!(f.center().0 > card.center().0, "pulled toward the sphere");
        // Every step between the two still covers the spot.
        for k in 0..=10 {
            let r = RectF::lerp(card, f, k as f32 / 10.0);
            assert!(r.x <= card.x + 0.01 && r.right() >= card.right() - 0.01);
        }
    }

    #[test]
    fn focus_stays_on_screen_near_an_edge() {
        let card = RectF { x: 45.0, y: 1100.0, w: 300.0, h: 200.0 };
        let f = focus_rect(card, 600.0, 1.4, WIDE.center(), WIDE);
        assert!(inside(&f, &WIDE), "{f:?}");
        assert!(f.x <= card.x && f.bottom() >= card.bottom() - 0.5);
    }

    #[test]
    fn big_card_still_grows_a_little() {
        let card = RectF { x: 600.0, y: 400.0, w: 400.0, h: 300.0 };
        let f = focus_rect(card, 200.0, 1.15, (1700.0, 700.0), WIDE);
        assert!((f.h - 345.0).abs() < 0.5, "{f:?}");
    }

    #[test]
    fn flow_fills_rows_left_to_right() {
        let area = RectF { x: 10.0, y: 20.0, w: 400.0, h: 1000.0 };
        let cards = flow_layout(&[1.0; 5], area, 10.0, 20.0, 100.0);
        assert_eq!(cards[0].x, 10.0);
        assert_eq!(cards[1].x, 120.0);
        // 100 + 10 per card: three fit in 400, the fourth wraps.
        assert_eq!(cards[3].x, 10.0);
        assert_eq!(cards[3].y, 130.0);
    }

    #[test]
    fn flow_shrinks_to_fit_height() {
        let area = RectF { x: 0.0, y: 0.0, w: 500.0, h: 200.0 };
        let cards = flow_layout(&[1.6; 30], area, 8.0, 10.0, 300.0);
        let bottom = cards.iter().map(|c| c.bottom()).fold(0.0, f32::max);
        assert!(bottom <= 200.0 + 0.5, "bottom {bottom}");
        assert!(cards[0].h > 30.0, "shrunk more than needed: {}", cards[0].h);
    }

    const SCREEN: RectF = RectF { x: 0.0, y: 0.0, w: 1920.0, h: 1040.0 };

    fn inside(r: &RectF, b: &RectF) -> bool {
        r.x >= b.x - 0.5 && r.y >= b.y - 0.5 && r.right() <= b.right() + 0.5 && r.bottom() <= b.bottom() + 0.5
    }

    #[test]
    fn overlap_ratio_full_partial_none() {
        let a = Rect { left: 0, top: 0, right: 100, bottom: 100 };
        let inner = Rect { left: 10, top: 10, right: 50, bottom: 50 };
        let half = Rect { left: 50, top: 0, right: 150, bottom: 100 };
        let apart = Rect { left: 200, top: 0, right: 300, bottom: 100 };
        assert_eq!(overlap_ratio(&a, &inner), 1.0);
        assert_eq!(overlap_ratio(&a, &half), 0.5);
        assert_eq!(overlap_ratio(&a, &apart), 0.0);
    }

    #[test]
    fn single_card_centers_on_anchor() {
        let anchor = RectF { x: 400.0, y: 200.0, w: 800.0, h: 600.0 };
        let cards = fan_layout(&[4.0 / 3.0], anchor, SCREEN, 1.0);
        let (cx, cy) = cards[0].center();
        assert!((cx - anchor.center().0).abs() < 1.0);
        assert!((cy - anchor.center().1).abs() < 1.0);
    }

    #[test]
    fn many_wide_cards_stay_on_screen() {
        let anchor = RectF { x: 0.0, y: 0.0, w: 960.0, h: 1040.0 };
        let cards = fan_layout(&[2.5; 7], anchor, SCREEN, 1.5);
        assert_eq!(cards.len(), 7);
        for c in &cards {
            assert!(inside(c, &SCREEN), "{c:?} leaves the screen");
        }
    }

    #[test]
    fn middle_card_is_highest() {
        let anchor = RectF { x: 480.0, y: 0.0, w: 960.0, h: 1040.0 };
        let cards = fan_layout(&[1.6; 5], anchor, SCREEN, 1.0);
        assert!(cards[2].y < cards[1].y && cards[1].y < cards[0].y);
        assert_eq!(cards[0].y, cards[4].y);
    }

    #[test]
    fn cards_overlap_left_to_right() {
        let anchor = RectF { x: 480.0, y: 0.0, w: 960.0, h: 1040.0 };
        let cards = fan_layout(&[1.6; 3], anchor, SCREEN, 1.0);
        assert!(cards[1].x > cards[0].x && cards[1].x < cards[0].right());
    }
}
