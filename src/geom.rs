//! Rectangles, easing, and the fan layout. Pure math, no Win32 calls.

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

#[cfg(test)]
mod tests {
    use super::*;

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
