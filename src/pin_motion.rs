//! Pinned icons making way for a grown window preview. Pure math, no Win32
//! calls.
//!
//! The launcher grows a hovered window's preview in front of the sphere. Pins
//! it would cover slide out to just past its edge and come back when it
//! shrinks; pins well clear of it never move. Each frame the caller passes
//! every pin's own spot (its home, wherever the sphere has turned it) and the
//! preview's outline as drawn; it gets back an offset per pin, which it adds to
//! the home for painting and hit testing alike.
//!
//! How a covered pin moves:
//! - It heads for the nearest point of the preview's edge (inflated by the
//!   pin's own half size, so the whole pin clears), a little past it.
//! - It remembers where on the edge it went (an anchor). As the sphere turns
//!   the pin's home across the preview, the anchor slides around the edge to
//!   wherever is nearest now, instead of jumping through the preview to the
//!   other side. Halfway round it keeps going the way it started.
//! - Pins just outside the edge are nudged a little, so nothing snaps at the
//!   edge; pins deeper under the preview land a little further out, so they
//!   keep their order rather than pile up on the edge.
//! - Where the nearest spot would leave the usable area, it takes the nearest
//!   spot along the edge that doesn't. With no room anywhere, it stays home,
//!   hidden behind the preview.
//!
//! Every motion is a critically damped spring stepped with its exact
//! solution, so it never overshoots or oscillates and moves the same at any
//! frame rate. Leaving is quicker than coming back. Each pin's spring is a
//! little faster or slower than its neighbours', by its index, so a crowd
//! doesn't move in lockstep. With Windows' animations off everything goes
//! straight to where it belongs.

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use crate::geom::{RectF, Spring};

/// Covered pins rest this far (at 96 DPI) past the preview's edge, and pins
/// up to twice this far outside it are nudged a little.
const CLEAR: f32 = 8.0;
/// Deeper pins land further out, by this fraction of how deep they are, up to
/// MAX_SPREAD of their size.
const SPREAD: f32 = 0.25;
const MAX_SPREAD: f32 = 0.6;
/// Springs, in radians per second: making way (and following the edge while
/// it moves), and going home.
const EJECT_FREQ: f32 = 16.0;
const RETURN_FREQ: f32 = 9.0;
/// How fast (at 96 DPI, pixels per second) an anchor goes round the edge when
/// the nearest spot jumps to another side. Slower moves it just follows.
const SLIDE_SPEED: f32 = 1400.0;
/// Each pin's springs are up to this much faster or slower than the base.
const VARIETY: f32 = 0.12;
/// Focus progress over which the pins' moves fade in (and out on the way back).
const FADE_IN: f32 = 0.25;
/// Longest spring step, seconds.
const SUBSTEP: f32 = 1.0 / 240.0;
/// Offsets (pixels) and anchor distances (fractions of the edge) too small to see.
const REST: f32 = 0.25;
const REST_SLIDE: f32 = 0.002;
/// An anchor that has to go further round than this (a fraction of the edge)
/// keeps the direction it set off in, so it can't dither halfway round.
const COMMITTED: f32 = 0.35;

/// One pinned icon this frame.
#[derive(Clone, Copy, Debug)]
pub struct Pin {
    /// Stable for as long as the launcher is open: the pin's index.
    pub id: usize,
    /// Its own center, before any offset, and its drawn size, in pixels.
    pub x: f32,
    pub y: f32,
    pub size: f32,
    /// Drawn at all. A hidden pin goes straight home, unseen.
    pub shown: bool,
}

/// The grown preview the pins make way for, as drawn this frame.
#[derive(Clone, Copy, Debug)]
pub struct Obstacle {
    /// Which preview it is (the window card's index). Pins forget where they
    /// went round the last one when it changes.
    pub key: usize,
    /// Its outline, already including any rim or gap to keep clear.
    pub rect: RectF,
    /// Corner radius, pixels.
    pub radius: f32,
    /// How far it has grown, 0 at its own spot to 1 grown (a little past 1
    /// when the spring overshoots).
    pub progress: f32,
}

/// Everything one frame depends on.
pub struct Input<'a> {
    pub pins: &'a [Pin],
    pub obstacle: Option<Obstacle>,
    /// Where pins may be drawn: the whole pin stays inside, or doesn't move.
    pub bounds: RectF,
    /// The pin under the cursor holds still, so it can't slide out from under it.
    pub held: Option<usize>,
    /// Windows' animations are on.
    pub motion: bool,
    /// DPI scale (1.0 at 96 DPI).
    pub scale: f32,
    /// Seconds since the last frame.
    pub dt: f32,
}

#[derive(Clone, Copy, Default)]
struct PinState {
    x: Spring,
    y: Spring,
    /// Where it was heading last frame.
    goal: (f32, f32),
    anchor: Option<Anchor>,
}

/// Where on the preview's edge a covered pin went, as a fraction of the way
/// round it, and which way it set off round it (0 when not going round).
#[derive(Clone, Copy)]
struct Anchor {
    at: f32,
    dir: f32,
}

/// Offsets for the pinned icons; see the module comment.
pub struct PinMotion {
    pins: Vec<PinState>,
    /// The obstacle the anchors are on.
    key: Option<usize>,
    /// Anything is off home or moving.
    active: bool,
    /// Anchors slide round the edge (always, outside tests, which compare it
    /// with going straight for the nearest edge).
    slide: bool,
}

impl PinMotion {
    pub fn new() -> PinMotion {
        PinMotion { pins: Vec::new(), key: None, active: false, slide: true }
    }

    /// Every pin at home and still, and nothing to make way for: painting
    /// can skip this frame's offsets, and `step` returns at once.
    pub fn is_still(&self) -> bool {
        !self.active
    }

    /// How far pin `id` is drawn from its home, in pixels.
    pub fn offset(&self, id: usize) -> (f32, f32) {
        self.pins.get(id).map_or((0.0, 0.0), |p| (p.x.pos, p.y.pos))
    }

    /// Where pin `pin` is drawn this frame.
    pub fn center(&self, pin: &Pin) -> (f32, f32) {
        let (dx, dy) = self.offset(pin.id);
        (pin.x + dx, pin.y + dy)
    }

    /// Sends everything home at once, as when the launcher opens.
    pub fn reset(&mut self) {
        self.pins.clear();
        self.key = None;
        self.active = false;
    }

    /// Moves every pin one frame. Returns whether anything is still off home
    /// or moving (the same as `!is_still()`).
    pub fn step(&mut self, input: &Input) -> bool {
        let weight = input.obstacle.map_or(0.0, |o| smoothstep(o.progress / FADE_IN));
        if weight <= 0.0 && !self.active {
            return false;
        }
        if let Some(most) = input.pins.iter().map(|p| p.id).max()
            && most >= self.pins.len()
        {
            self.pins.resize(most + 1, PinState::default());
        }
        let key = input.obstacle.filter(|_| weight > 0.0).map(|o| o.key);
        if key != self.key {
            // Another preview (or none): anchors on the old one mean nothing.
            self.pins.iter_mut().for_each(|p| p.anchor = None);
            self.key = key;
        }
        let mut active = weight > 0.0;
        for pin in input.pins {
            let id = pin.id;
            if input.held == Some(id) {
                let st = &mut self.pins[id];
                (st.x.vel, st.y.vel) = (0.0, 0.0);
                st.goal = (st.x.pos, st.y.pos);
                active |= st.x.pos != 0.0 || st.y.pos != 0.0;
                continue;
            }
            let quick = !input.motion || !pin.shown;
            let target = match input.obstacle.filter(|_| weight > 0.0 && pin.shown) {
                Some(o) => self.target(pin, &o, weight, input, quick),
                None => {
                    self.pins[id].anchor = None;
                    (0.0, 0.0)
                }
            };
            let st = &mut self.pins[id];
            if quick {
                (st.x, st.y) = (Spring::new(target.0), Spring::new(target.1));
            } else {
                let home = target == (0.0, 0.0);
                let freq = if home { RETURN_FREQ } else { EJECT_FREQ } * variety(id);
                // The target moves as the preview grows: follow it as if it
                // moved steadily from last frame's, in short steps, so a slow
                // frame rate doesn't lag further behind.
                let steps = (input.dt / SUBSTEP).ceil().clamp(1.0, 16.0);
                let from = st.goal;
                for k in 1..=steps as usize {
                    let t = k as f32 / steps;
                    let to = (from.0 + (target.0 - from.0) * t, from.1 + (target.1 - from.1) * t);
                    st.x.step(to.0, input.dt / steps, freq, 1.0);
                    st.y.step(to.1, input.dt / steps, freq, 1.0);
                }
                for (s, t) in [(&mut st.x, target.0), (&mut st.y, target.1)] {
                    s.settle(t, REST);
                }
            }
            st.goal = target;
            active |= st.x.pos != 0.0 || st.y.pos != 0.0 || st.x.vel != 0.0 || st.y.vel != 0.0;
            active |= st.anchor.is_some();
        }
        // Pins no longer passed (filtered out) go home too.
        if !active {
            self.pins.iter_mut().for_each(|p| *p = PinState::default());
        }
        self.active = active;
        active
    }

    /// Where pin `pin` should be drawn relative to its home, with the
    /// obstacle grown in by `weight`; moves its anchor along the edge.
    fn target(&mut self, pin: &Pin, o: &Obstacle, weight: f32, input: &Input, quick: bool) -> (f32, f32) {
        let st = &mut self.pins[pin.id];
        let shape = Shape::new(o.rect, o.radius, pin.size / 2.0);
        let band = 2.0 * CLEAR * input.scale;
        let depth = shape.sdf(pin.x, pin.y);
        if depth >= band && st.anchor.is_none() {
            return (0.0, 0.0);
        }
        // How far past the edge it lands: CLEAR for one just under it, a bit
        // more for deeper ones, rising smoothly to `depth` (where it is
        // already) at the band's outer edge.
        let past = if depth >= 0.0 {
            let t = (1.0 - depth / band).max(0.0);
            depth + band / 2.0 * t * t
        } else {
            band / 2.0 + (-depth * SPREAD).min(pin.size * MAX_SPREAD)
        };
        let half = pin.size / 2.0;
        let room = RectF {
            x: input.bounds.x + half,
            y: input.bounds.y + half,
            w: input.bounds.w - pin.size,
            h: input.bounds.h - pin.size,
        };
        let nearest = shape.param(pin.x, pin.y);
        let prefer = st.anchor.map_or(0.0, |a| a.dir);
        let Some(goal) = shape.reachable(nearest, past, room, prefer) else {
            // No room anywhere: stay home, behind the preview.
            st.anchor = None;
            return (0.0, 0.0);
        };
        let slide = self.slide;
        // A pin that just came under the edge starts from wherever it's drawn.
        let (px, py) = (pin.x + st.x.pos, pin.y + st.y.pos);
        let a = st.anchor.get_or_insert_with(|| Anchor { at: shape.param(px, py), dir: 0.0 });
        let mut way = wrap(goal - a.at);
        if way.abs() > COMMITTED && a.dir != 0.0 && way.signum() != a.dir {
            way += a.dir;
        }
        if way.abs() > 0.1 && a.dir == 0.0 {
            a.dir = way.signum();
        } else if way.abs() < 0.02 {
            a.dir = 0.0;
        }
        if quick || !slide {
            a.at = goal;
        } else {
            let most = SLIDE_SPEED * input.scale * variety(pin.id) * input.dt / shape.length();
            a.at = (a.at + way.clamp(-most, most)).rem_euclid(1.0);
        }
        // Going round a corner that's out of the room, it keeps to the room.
        let (lx, ly) = shape.landing(a.at, past);
        let (lx, ly) = (lx.clamp(room.x, room.right().max(room.x)), ly.clamp(room.y, room.bottom().max(room.y)));
        if depth >= band && wrap(goal - a.at).abs() < REST_SLIDE {
            st.anchor = None;
        }
        ((lx - pin.x) * weight, (ly - pin.y) * weight)
    }
}

/// 0 at or below 0, 1 at or above 1, easing in and out between.
fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// A fraction of the way round, as the shorter way: -0.5 to 0.5.
fn wrap(d: f32) -> f32 {
    d - d.round()
}

/// A pin's springs' speed relative to the base, from its index: spread over
/// 1 - VARIETY to 1 + VARIETY, neighbours far apart.
fn variety(id: usize) -> f32 {
    let t = (id as f32 * 0.618_034).fract();
    1.0 + VARIETY * (2.0 * t - 1.0)
}

/// A rounded rectangle grown by a margin, walked round clockwise (on screen)
/// from the top of its right side. Positions along it are fractions of the
/// way round, 0 to 1.
#[derive(Clone, Copy, Debug)]
struct Shape {
    cx: f32,
    cy: f32,
    /// Half size of the straight part, and the corner radius.
    ix: f32,
    iy: f32,
    r: f32,
}

impl Shape {
    fn new(rect: RectF, radius: f32, margin: f32) -> Shape {
        let (hw, hh) = ((rect.w / 2.0).max(0.0), (rect.h / 2.0).max(0.0));
        let r = radius.clamp(0.0, hw.min(hh));
        let (cx, cy) = rect.center();
        Shape { cx, cy, ix: hw - r, iy: hh - r, r: r + margin.max(0.0) }
    }

    /// The lengths of its eight pieces: right side, corner, bottom, corner,
    /// left, corner, top, corner.
    fn pieces(&self) -> [f32; 8] {
        let arc = self.r * FRAC_PI_2;
        let (v, h) = (2.0 * self.iy, 2.0 * self.ix);
        [v, arc, h, arc, v, arc, h, arc]
    }

    fn length(&self) -> f32 {
        (4.0 * (self.ix + self.iy) + TAU * self.r).max(1e-3)
    }

    /// Signed distance from (x, y) to the edge: negative inside.
    fn sdf(&self, x: f32, y: f32) -> f32 {
        let (qx, qy) = ((x - self.cx).abs() - self.ix, (y - self.cy).abs() - self.iy);
        qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - self.r
    }

    /// The position along the edge nearest (x, y).
    fn param(&self, x: f32, y: f32) -> f32 {
        let (px, py) = (x - self.cx, y - self.cy);
        let (qx, qy) = (px.abs() - self.ix, py.abs() - self.iy);
        let [v, arc, h, ..] = self.pieces();
        let s = if qx > 0.0 && qy > 0.0 {
            // A corner: by the angle out from its center.
            let a = (py.signum() * qy).atan2(px.signum() * qx).rem_euclid(TAU);
            let (start, from) = match (px >= 0.0, py >= 0.0) {
                (true, true) => (v, 0.0),
                (false, true) => (v + arc + h, FRAC_PI_2),
                (false, false) => (2.0 * v + 2.0 * arc + h, PI),
                (true, false) => (2.0 * v + 3.0 * arc + 2.0 * h, 3.0 * FRAC_PI_2),
            };
            start + self.r * (a - from).clamp(0.0, FRAC_PI_2)
        } else if qx >= qy {
            let y = py.clamp(-self.iy, self.iy);
            if px >= 0.0 { y + self.iy } else { v + arc + h + arc + (self.iy - y) }
        } else {
            let x = px.clamp(-self.ix, self.ix);
            if py >= 0.0 { v + arc + (self.ix - x) } else { 2.0 * v + 3.0 * arc + h + (x + self.ix) }
        };
        (s / self.length()).rem_euclid(1.0)
    }

    /// The point `past` pixels outside the edge at position `at` along it.
    fn landing(&self, at: f32, past: f32) -> (f32, f32) {
        let mut t = at.rem_euclid(1.0) * self.length();
        let pieces = self.pieces();
        let (ix, iy, r) = (self.ix, self.iy, self.r);
        for (k, &len) in pieces.iter().enumerate() {
            if t > len && k < 7 {
                t -= len;
                continue;
            }
            let t = t.min(len);
            let corner = |cx: f32, cy: f32, from: f32| {
                let a = from + if r > 0.0 { t / r } else { 0.0 };
                let (s, c) = a.sin_cos();
                (cx + (r + past) * c, cy + (r + past) * s)
            };
            let (x, y) = match k {
                0 => (ix + r + past, -iy + t),
                1 => corner(ix, iy, 0.0),
                2 => (ix - t, iy + r + past),
                3 => corner(-ix, iy, FRAC_PI_2),
                4 => (-ix - r - past, iy - t),
                5 => corner(-ix, -iy, PI),
                6 => (-ix + t, -iy - r - past),
                _ => corner(ix, -iy, 3.0 * FRAC_PI_2),
            };
            return (self.cx + x, self.cy + y);
        }
        unreachable!()
    }

    /// The position along the edge nearest `at` whose landing `past` the edge
    /// is inside `room`: `at` itself when it is, else the first one along the
    /// edge either way (the shorter way; `prefer`'s way, then clockwise, on a
    /// tie). None when there's none.
    fn reachable(&self, at: f32, past: f32, room: RectF, prefer: f32) -> Option<f32> {
        const STEPS: usize = 48;
        let fits = |u: f32| {
            let (x, y) = self.landing(u, past);
            x >= room.x && x <= room.right() && y >= room.y && y <= room.bottom()
        };
        if room.w < 0.0 || room.h < 0.0 {
            return None;
        }
        if fits(at) {
            return Some(at);
        }
        let way = |dir: f32| {
            let mut out = at;
            for k in 1..=STEPS / 2 {
                let u = at + dir * k as f32 / STEPS as f32;
                if fits(u) {
                    // Close in on where it starts to fit.
                    let (mut lo, mut hi) = (out, u);
                    for _ in 0..10 {
                        let mid = (lo + hi) / 2.0;
                        if fits(mid) { hi = mid } else { lo = mid }
                    }
                    return Some(((hi - at).abs(), hi.rem_euclid(1.0)));
                }
                out = u;
            }
            None
        };
        let first = if prefer < 0.0 { -1.0 } else { 1.0 };
        match (way(first), way(-first)) {
            (Some(a), Some(b)) => Some(if b.0 < a.0 - 1e-4 { b.1 } else { a.1 }),
            (a, b) => a.or(b).map(|w| w.1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::{self, Spring};
    use crate::sphere;
    use std::time::Instant;

    // The shape.

    fn shape() -> Shape {
        Shape::new(RectF { x: 100.0, y: 200.0, w: 400.0, h: 240.0 }, 30.0, 20.0)
    }

    #[test]
    fn landings_go_round_the_edge_without_gaps() {
        let s = shape();
        let n = 2000;
        let mut prev = s.landing(0.0, 0.0);
        let step = s.length() / n as f32;
        for k in 1..=n {
            let p = s.landing(k as f32 / n as f32, 0.0);
            let d = (p.0 - prev.0).hypot(p.1 - prev.1);
            assert!(d <= step * 1.01 + 1e-3, "gap of {d} at {k}");
            assert!(s.sdf(p.0, p.1).abs() < 0.05, "off the edge at {k}: {}", s.sdf(p.0, p.1));
            prev = p;
        }
    }

    #[test]
    fn the_nearest_position_lands_back_on_the_point() {
        let s = shape();
        for k in 0..500 {
            let u = k as f32 / 500.0;
            for past in [0.0, 5.0, 40.0] {
                let (x, y) = s.landing(u, past);
                let back = s.param(x, y);
                assert!(wrap(back - u).abs() < 1e-3, "{u} -> {back} ({past} past)");
                assert!((s.sdf(x, y) - past).abs() < 0.05);
            }
        }
    }

    #[test]
    fn square_corners_and_a_circle_work_too() {
        for (w, h, r) in [(300.0, 200.0, 0.0), (200.0, 200.0, 100.0), (0.0, 0.0, 0.0)] {
            let s = Shape::new(RectF { x: 0.0, y: 0.0, w, h }, r, 10.0);
            for k in 0..100 {
                let (x, y) = s.landing(k as f32 / 100.0, 3.0);
                assert!(x.is_finite() && y.is_finite());
                assert!((s.sdf(x, y) - 3.0).abs() < 0.05, "{w}x{h} r{r}: {}", s.sdf(x, y));
            }
        }
    }

    // A launcher-like scene: a sphere of pins turning under a preview that
    // grows from a card beside it.

    struct Scene {
        center: (f32, f32),
        radius: f32,
        homes: Vec<sphere::Vec3>,
        icon: f32,
        bounds: RectF,
        spot: RectF,
        grown: RectF,
        spin: f32,
    }

    /// `n` pins on a `w` x `h` monitor with a card in the ring around the
    /// sphere at `angle` degrees (clockwise from the right), the sphere
    /// spinning at the launcher's idle speed or not.
    fn scene(n: usize, (w, h): (f32, f32), angle: f32, spin: bool) -> Scene {
        let content = RectF { x: 40.0, y: 88.0, w: w - 80.0, h: h - 162.0 };
        let side = content.w.min(content.h);
        let want = 76.0 * 1.33 / 0.52 * (n.max(8) as f32 / (4.0 * PI)).sqrt();
        let radius = want.clamp(0.16 * side, 0.30 * side) * 0.85;
        let spacing = radius * (4.0 * PI / n.max(8) as f32).sqrt();
        let icon = (0.52 * spacing / 1.33).clamp(36.0, 128.0) * 1.5;
        let center = (content.x + content.w / 2.0, content.y + content.h / 2.0);
        // Like the launcher's ring: just clear of the icons at the rim.
        let (card_w, card_h) = (300.0, 190.0);
        let (s, c) = angle.to_radians().sin_cos();
        let hole = radius * 1.04 + icon * 0.5 + 22.0;
        let reach = (card_w / 2.0 * c.abs() + card_h / 2.0 * s.abs()).min(card_w / 2.0);
        let (sx, sy) = (center.0 + (hole + reach) * c, center.1 + (hole + reach) * s);
        let spot = RectF { x: sx - card_w / 2.0, y: sy - card_h / 2.0, w: card_w, h: card_h };
        let grown = geom::focus_rect(spot, 420.0f32.min(content.h * 0.6), 1.25, center, content);
        // Pins are drawn within the sphere's own square.
        let half = radius * 1.08 + icon * 1.34 * 1.12 / 2.0 + 14.0;
        let bounds = RectF { x: center.0 - half, y: center.1 - half, w: 2.0 * half, h: 2.0 * half };
        Scene {
            center,
            radius,
            homes: sphere::points(n),
            icon,
            bounds,
            spot,
            grown,
            spin: if spin { 0.16 } else { 0.0 },
        }
    }

    #[derive(Default, Debug)]
    struct Stats {
        /// Fastest a pin moved relative to its home, pixels per second.
        top_speed: f32,
        /// Biggest jump relative to home in one frame, pixels.
        top_jump: f32,
        /// Times a pin went behind the grown preview (its centre a quarter
        /// of its size inside) while the preview held still: crossing
        /// through it to the other side rather than going round.
        dives: u32,
        /// Pin-seconds spent with the centre behind the still preview.
        hidden: f32,
        /// Pins behind it at the end of the hold (no room for them).
        under: usize,
        /// Total distance travelled relative to home, pixels, per pin moved.
        travel: f32,
        moved: usize,
        /// Seconds after the preview started shrinking until all were home.
        settle: f32,
        /// Pins still moving more than 0.1 px a frame in the last second of a
        /// stationary preview over a still sphere.
        restless: usize,
        /// Pins whose home stays at least 3 CLEARs clear of the grown
        /// preview the whole time, yet moved.
        far_moved: usize,
        /// Offsets 0.3 s after it started growing, and at the end of the
        /// hold, for frame-rate comparisons.
        snapshot: Vec<(f32, f32)>,
        rested: Vec<(f32, f32)>,
        /// Microseconds per step while the preview is up.
        us: f32,
    }

    /// Grows the card for `hold` seconds, then shrinks it, at `hz`, and
    /// measures. With `slide` false, anchors jump straight to the nearest
    /// edge (the alternative this design was picked over).
    fn run(sc: &Scene, hz: f32, hold: f32, slide: bool, motion: bool) -> Stats {
        let dt = 1.0 / hz;
        let mut m = PinMotion::new();
        m.slide = slide;
        let mut focus = Spring::new(0.0);
        let mut rot = sphere::IDENTITY;
        let mut st = Stats::default();
        let n = sc.homes.len();
        let mut prev: Vec<(f32, f32)> = vec![(0.0, 0.0); n];
        let mut travel = vec![0.0f32; n];
        let mut far = vec![true; n];
        // Counted as already behind until the preview holds still.
        let mut behind = vec![true; n];
        let mut left_at = None;
        let mut busy = 0.0f32;
        let mut busy_frames = 0;
        let total = hold + 3.0;
        let frames = (total * hz).round() as usize;
        let mut last_second: Vec<f32> = vec![0.0; n];
        for f in 0..frames {
            let t = f as f32 * dt;
            let grow = t < hold;
            focus.step(if grow { 1.0 } else { 0.0 }, dt, 17.0, 0.82);
            focus.settle(if grow { 1.0 } else { 0.0 }, 0.002);
            if !grow && left_at.is_none() {
                left_at = Some(t);
            }
            rot = sphere::drag(&rot, sc.spin * sc.radius * dt, 0.0, sc.radius);
            let pins: Vec<Pin> = sc
                .homes
                .iter()
                .enumerate()
                .map(|(id, &h)| {
                    let p = sphere::apply(&rot, h);
                    let (ox, oy, k) = sphere::project(p, sc.radius);
                    Pin { id, x: sc.center.0 + ox, y: sc.center.1 + oy, size: sc.icon * k / 1.34, shown: true }
                })
                .collect();
            let p = focus.pos.clamp(0.0, 1.05);
            let rect = RectF::lerp(sc.spot, sc.grown, p);
            let obstacle =
                (p > 0.0).then_some(Obstacle { key: 0, rect, radius: 0.1 * rect.w.min(rect.h), progress: p });
            let started = Instant::now();
            m.step(&Input { pins: &pins, obstacle, bounds: sc.bounds, held: None, motion, scale: 1.0, dt });
            if obstacle.is_some() {
                busy += started.elapsed().as_secs_f32();
                busy_frames += 1;
            }
            for pin in &pins {
                let o = m.offset(pin.id);
                let d = (o.0 - prev[pin.id].0).hypot(o.1 - prev[pin.id].1);
                st.top_jump = st.top_jump.max(d);
                st.top_speed = st.top_speed.max(d / dt);
                travel[pin.id] += d;
                let g = Shape::new(sc.grown, 0.1 * sc.grown.w.min(sc.grown.h), pin.size / 2.0);
                if g.sdf(pin.x, pin.y) < 6.0 * CLEAR {
                    far[pin.id] = false;
                }
                if grow && p > 0.99 {
                    let (cx, cy) = m.center(pin);
                    let depth = Shape::new(rect, 0.1 * rect.w.min(rect.h), 0.0).sdf(cx, cy);
                    if depth < 0.0 {
                        st.hidden += dt;
                    }
                    let deep = depth < -pin.size / 4.0;
                    if deep && !behind[pin.id] {
                        st.dives += 1;
                    }
                    behind[pin.id] = deep;
                    if t + dt >= hold && depth < 0.0 {
                        st.under += 1;
                    }
                } else {
                    behind[pin.id] = true;
                }
                if grow && t > hold - 1.0 {
                    last_second[pin.id] = last_second[pin.id].max(d);
                }
                prev[pin.id] = o;
            }
            if (t - 0.3).abs() < dt / 2.0 {
                st.snapshot = pins.iter().map(|p| m.offset(p.id)).collect();
            }
            if grow {
                st.rested = pins.iter().map(|p| m.offset(p.id)).collect();
            }
            if let Some(l) = left_at
                && st.settle == 0.0
                && m.is_still()
            {
                st.settle = t - l;
            }
        }
        st.moved = travel.iter().filter(|&&d| d > 0.5).count();
        st.travel = travel.iter().sum::<f32>() / st.moved.max(1) as f32;
        st.far_moved = (0..n).filter(|&i| far[i] && travel[i] > 0.0).count();
        st.restless = last_second.iter().filter(|&&d| d > 0.1).count();
        st.us = busy * 1e6 / busy_frames.max(1) as f32;
        st
    }

    fn report(label: &str, s: &Stats) {
        println!(
            "{label:<44} moved {:>2}  travel {:>5.0} px  top {:>5.0} px/s  jump {:>4.1} px  dives {:>3}  hidden {:>5.2} pin-s  under {:>2}  settle {:.2} s  restless {:>2}  {:>5.1} us/frame",
            s.moved, s.travel, s.top_speed, s.top_jump, s.dives, s.hidden, s.under, s.settle, s.restless, s.us
        );
    }

    /// The evidence for sliding over jumping to the nearest edge, and the
    /// numbers for every case. `cargo test pin_motion -- --nocapture` prints them.
    #[test]
    fn sliding_beats_jumping_to_the_nearest_edge() {
        let (mut slide_dives, mut jump_dives) = (0, 0);
        for (label, n, size, at, spin) in [
            ("12 pins, card left, idle spin", 12, (2560.0, 1440.0), 180.0, true),
            ("40 pins, card left, idle spin", 40, (2560.0, 1440.0), 180.0, true),
            ("40 pins, card top-right corner, spin", 40, (2560.0, 1440.0), -40.0, true),
            ("40 pins, portrait, card bottom, spin", 40, (1440.0, 2560.0), 90.0, true),
            ("40 pins, card left, still sphere", 40, (2560.0, 1440.0), 180.0, false),
            ("64 pins, 1920x1080, card left, spin", 64, (1920.0, 1080.0), 200.0, true),
        ] {
            let sc = scene(n, size, at, spin);
            let slide = run(&sc, 60.0, 4.0, true, true);
            let jump = run(&sc, 60.0, 4.0, false, true);
            report(&format!("{label}: slide"), &slide);
            report(&format!("{label}: nearest edge"), &jump);
            slide_dives += slide.dives;
            jump_dives += jump.dives;
            assert_eq!(slide.far_moved, 0, "{label}: far pins moved");
            assert!(slide.settle > 0.0 && slide.settle < 2.0, "{label}: settles in {}", slide.settle);
            if !spin {
                assert_eq!(slide.restless, 0, "{label}: pins restless under a still preview");
            }
            assert!(slide.top_jump < 40.0, "{label}: jump {}", slide.top_jump);
        }
        println!("dives behind the preview: slide {slide_dives}, nearest edge {jump_dives}");
        assert!(slide_dives < jump_dives, "sliding should go round more: {slide_dives} vs {jump_dives}");
    }

    #[test]
    fn moves_the_same_at_30_60_and_120_hz() {
        let sc = scene(40, (2560.0, 1440.0), 180.0, false);
        let apart = |a: &[(f32, f32)], b: &[(f32, f32)]| {
            a.iter().zip(b).map(|(a, b)| (a.0 - b.0).hypot(a.1 - b.1)).fold(0.0, f32::max)
        };
        for slide in [true, false] {
            let runs: Vec<Stats> = [30.0, 60.0, 120.0].iter().map(|&hz| run(&sc, hz, 2.0, slide, true)).collect();
            for (hz, r) in [30, 60, 120].iter().zip(&runs) {
                report(&format!("{hz} Hz{}", if slide { "" } else { ", nearest edge" }), r);
            }
            let fine = &runs[2];
            for (hz, r) in [(30, &runs[0]), (60, &runs[1])] {
                let moving = apart(&r.snapshot, &fine.snapshot);
                let rested = apart(&r.rested, &fine.rested);
                println!(
                    "  {hz} Hz vs 120 Hz: at 0.3 s {moving:.1} px apart, at rest {rested:.2} px, settle {:+.3} s",
                    r.settle - fine.settle
                );
                // Mid-move a slower frame rate sees the preview, and the moment
                // a pin comes under it, up to a frame later: within a frame
                // and a half of the fastest pin. At rest they're the same.
                let frame = fine.top_speed / hz as f32;
                assert!(moving < 1.5 * frame, "{hz} Hz: {moving} px apart at 0.3 s (a frame is {frame} px)");
                assert!(rested < 0.5, "{hz} Hz: {rested} px apart at rest");
                assert!((r.settle - fine.settle).abs() < 0.05, "{hz} Hz: settles {} vs {}", r.settle, fine.settle);
            }
        }
    }

    #[test]
    fn without_animations_pins_go_straight_there() {
        let sc = scene(40, (2560.0, 1440.0), 180.0, false);
        let r = run(&sc, 60.0, 2.0, true, false);
        report("reduced motion", &r);
        // The preview itself still grows, so pins follow it frame by frame;
        // once it's gone they're home in a frame.
        assert!(r.settle < 0.6, "{}", r.settle);
        assert_eq!(r.restless, 0);
    }

    #[test]
    fn covered_pins_clear_the_preview_and_far_ones_stay() {
        let sc = scene(40, (2560.0, 1440.0), 180.0, false);
        let mut m = PinMotion::new();
        let pins: Vec<Pin> = sc
            .homes
            .iter()
            .enumerate()
            .map(|(id, &h)| {
                let (ox, oy, k) = sphere::project(h, sc.radius);
                Pin { id, x: sc.center.0 + ox, y: sc.center.1 + oy, size: sc.icon * k / 1.34, shown: true }
            })
            .collect();
        let o = Obstacle { key: 0, rect: sc.grown, radius: 30.0, progress: 1.0 };
        for _ in 0..120 {
            m.step(&Input {
                pins: &pins,
                obstacle: Some(o),
                bounds: sc.bounds,
                held: None,
                motion: true,
                scale: 1.0,
                dt: 1.0 / 60.0,
            });
        }
        let mut covered = 0;
        for p in &pins {
            let s = Shape::new(o.rect, o.radius, p.size / 2.0);
            let (cx, cy) = m.center(p);
            let off = m.offset(p.id);
            if s.sdf(p.x, p.y) > 2.0 * CLEAR {
                assert_eq!(off, (0.0, 0.0), "pin {} is clear but moved", p.id);
            }
            if s.sdf(p.x, p.y) < 0.0 {
                covered += 1;
                let half = p.size / 2.0;
                let inside = cx >= sc.bounds.x + half - 0.5
                    && cx <= sc.bounds.right() - half + 0.5
                    && cy >= sc.bounds.y + half - 0.5
                    && cy <= sc.bounds.bottom() - half + 0.5;
                assert!(inside, "pin {} left the bounds: {cx},{cy}", p.id);
                if off != (0.0, 0.0) {
                    assert!(s.sdf(cx, cy) > CLEAR - 0.5, "pin {} still covered: {}", p.id, s.sdf(cx, cy));
                }
            }
        }
        assert!(covered > 3, "the scene should cover some pins: {covered}");
    }

    #[test]
    fn a_preview_bigger_than_the_room_leaves_pins_home() {
        let bounds = RectF { x: 0.0, y: 0.0, w: 600.0, h: 600.0 };
        let pins: Vec<Pin> =
            (0..12).map(|id| Pin { id, x: 100.0 + 40.0 * id as f32, y: 300.0, size: 60.0, shown: true }).collect();
        let mut m = PinMotion::new();
        let o =
            Obstacle { key: 0, rect: RectF { x: -50.0, y: -50.0, w: 700.0, h: 700.0 }, radius: 40.0, progress: 1.0 };
        for _ in 0..60 {
            m.step(&Input {
                pins: &pins,
                obstacle: Some(o),
                bounds,
                held: None,
                motion: true,
                scale: 1.0,
                dt: 1.0 / 60.0,
            });
        }
        for p in &pins {
            assert_eq!(m.offset(p.id), (0.0, 0.0));
        }
    }

    #[test]
    fn a_preview_against_the_edge_sends_pins_the_other_way() {
        // The preview covers the room's left two thirds: covered pins go right.
        let bounds = RectF { x: 0.0, y: 0.0, w: 900.0, h: 600.0 };
        let pins: Vec<Pin> =
            (0..10).map(|id| Pin { id, x: 60.0 + 50.0 * id as f32, y: 300.0, size: 50.0, shown: true }).collect();
        let mut m = PinMotion::new();
        let o =
            Obstacle { key: 0, rect: RectF { x: -40.0, y: -40.0, w: 640.0, h: 680.0 }, radius: 20.0, progress: 1.0 };
        for _ in 0..120 {
            m.step(&Input {
                pins: &pins,
                obstacle: Some(o),
                bounds,
                held: None,
                motion: true,
                scale: 1.0,
                dt: 1.0 / 60.0,
            });
        }
        for p in &pins {
            let (x, _) = m.center(p);
            assert!(x > 600.0 + 25.0, "pin {} at {x}", p.id);
        }
    }

    #[test]
    fn a_held_pin_stays_put_and_the_rest_come_home() {
        let sc = scene(40, (2560.0, 1440.0), 180.0, false);
        let pins: Vec<Pin> = sc
            .homes
            .iter()
            .enumerate()
            .map(|(id, &h)| {
                let (ox, oy, k) = sphere::project(h, sc.radius);
                Pin { id, x: sc.center.0 + ox, y: sc.center.1 + oy, size: sc.icon * k / 1.34, shown: true }
            })
            .collect();
        let mut m = PinMotion::new();
        let o = Obstacle { key: 0, rect: sc.grown, radius: 30.0, progress: 1.0 };
        let input = |obstacle, held| Input {
            pins: &pins,
            obstacle,
            bounds: sc.bounds,
            held,
            motion: true,
            scale: 1.0,
            dt: 1.0 / 60.0,
        };
        for _ in 0..60 {
            m.step(&input(Some(o), None));
        }
        let held = pins.iter().map(|p| p.id).find(|&i| m.offset(i) != (0.0, 0.0)).expect("something moved");
        let at = m.offset(held);
        for _ in 0..120 {
            m.step(&input(None, Some(held)));
        }
        assert_eq!(m.offset(held), at);
        assert!(pins.iter().filter(|p| p.id != held).all(|p| m.offset(p.id) == (0.0, 0.0)));
        assert!(!m.is_still());
        for _ in 0..120 {
            m.step(&input(None, None));
        }
        assert!(m.is_still());
    }

    #[test]
    fn hopping_between_previews_stays_smooth() {
        // The cursor crosses two cards every 0.1 s, so the preview keeps
        // switching sides before anything settles.
        let a = scene(40, (2560.0, 1440.0), 180.0, true);
        let b = scene(40, (2560.0, 1440.0), 0.0, true);
        let mut m = PinMotion::new();
        let (mut fa, mut fb) = (Spring::new(0.0), Spring::new(0.0));
        let mut prev = vec![(0.0f32, 0.0f32); 40];
        let mut top = 0.0f32;
        let dt = 1.0 / 120.0;
        for f in 0..720 {
            let on_a = (f / 12) % 2 == 0 && f < 480;
            let on_b = (f / 12) % 2 == 1 && f < 480;
            fa.step(if on_a { 1.0 } else { 0.0 }, dt, 17.0, 0.82);
            fb.step(if on_b { 1.0 } else { 0.0 }, dt, 17.0, 0.82);
            let pins: Vec<Pin> = a
                .homes
                .iter()
                .enumerate()
                .map(|(id, &h)| {
                    let (ox, oy, k) = sphere::project(h, a.radius);
                    Pin { id, x: a.center.0 + ox, y: a.center.1 + oy, size: a.icon * k / 1.34, shown: true }
                })
                .collect();
            // The one in front is the one hovered last.
            let (sc, key, p) = if on_a || (!on_b && fa.pos > fb.pos) { (&a, 0, fa.pos) } else { (&b, 1, fb.pos) };
            let rect = RectF::lerp(sc.spot, sc.grown, p.clamp(0.0, 1.05));
            let obstacle = (p > 0.001).then_some(Obstacle { key, rect, radius: 20.0, progress: p });
            m.step(&Input { pins: &pins, obstacle, bounds: a.bounds, held: None, motion: true, scale: 1.0, dt });
            for p in &pins {
                let o = m.offset(p.id);
                assert!(o.0.is_finite() && o.1.is_finite());
                top = top.max((o.0 - prev[p.id].0).hypot(o.1 - prev[p.id].1));
                prev[p.id] = o;
            }
        }
        println!("hopping: biggest move in a frame {top:.1} px");
        assert!(top < 30.0, "{top}");
        assert!(m.is_still(), "home within two seconds of the last hop");
    }

    #[test]
    fn idle_frames_do_no_work() {
        let sc = scene(40, (2560.0, 1440.0), 180.0, true);
        let pins: Vec<Pin> =
            (0..40).map(|id| Pin { id, x: sc.center.0, y: sc.center.1, size: 80.0, shown: true }).collect();
        let mut m = PinMotion::new();
        let input = Input {
            pins: &pins,
            obstacle: None,
            bounds: sc.bounds,
            held: None,
            motion: true,
            scale: 1.0,
            dt: 1.0 / 60.0,
        };
        let started = Instant::now();
        for _ in 0..100_000 {
            assert!(!m.step(&input));
        }
        let ns = started.elapsed().as_nanos() as f32 / 100_000.0;
        println!("idle step: {ns:.0} ns");
        assert!(m.pins.is_empty(), "no state for pins that never moved");
    }
}
