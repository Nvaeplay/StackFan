//! The glass contour around each of the launcher's live window previews,
//! rendered in software.
//!
//! A preview's inside is its window's own live DWM thumbnail, sharp, clipped
//! to a rounded rectangle (see `previews`). The rim is everything around that
//! clip: a narrow lip of transparent glass that fits the clip exactly, lit from
//! the top left (a specular edge on that side, dimmer on the far side), and a
//! soft shadow under it that deepens as the preview lifts toward the viewer.
//!
//! Two contours, picked in the tray menu (`launcher.contour`):
//! - **Slim:** a thin lip with a crisp specular line and circular corners a
//!   tenth of the shorter side. The window's content keeps every pixel.
//! - **Lens:** a fuller bevel, shaded as a convex lens edge, with slightly
//!   rounder corners and a one-pixel highlight just inside the clip.
//!
//! Rims of all previews are drawn into one per-pixel alpha layer above every
//! preview. Each is drawn back to front, and each preview first clears its own
//! inside, so a rim behind a preview never shows over it.

use crate::geom::{Rect, RectF};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Contour {
    Slim,
    Lens,
}

impl Contour {
    pub const ALL: [Contour; 2] = [Contour::Slim, Contour::Lens];

    pub fn id(self) -> &'static str {
        match self {
            Contour::Slim => "slim",
            Contour::Lens => "lens",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Contour::Slim => "Slim rim (default)",
            Contour::Lens => "Lens bevel",
        }
    }
}

/// A contour at a DPI scale, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub contour: Contour,
    /// Width of the glass lip outside the clip.
    pub lip: f32,
    /// Corner radius: this fraction of the preview's shorter side, at least `corner_min`.
    pub corner: f32,
    pub corner_min: f32,
    /// Shadow strength (0-1) and how far it fades out, resting and lifted.
    pub shadow: f32,
    pub shadow_reach: (f32, f32),
    /// How far down the shadow falls when lifted.
    pub drop: f32,
}

impl Look {
    pub fn new(contour: Contour, scale: f32) -> Look {
        match contour {
            Contour::Slim => Look {
                contour,
                lip: 2.0 * scale,
                corner: 0.10,
                corner_min: 6.0 * scale,
                shadow: 0.45,
                shadow_reach: (5.0 * scale, 12.0 * scale),
                drop: 6.0 * scale,
            },
            Contour::Lens => Look {
                contour,
                lip: 5.0 * scale,
                corner: 0.12,
                corner_min: 8.0 * scale,
                shadow: 0.50,
                shadow_reach: (6.0 * scale, 13.0 * scale),
                drop: 7.0 * scale,
            },
        }
    }

    /// The clip's corner radius for a preview `w` x `h`.
    pub fn radius(&self, w: f32, h: f32) -> f32 {
        (self.corner * w.min(h)).max(self.corner_min).min(w.min(h) / 2.0)
    }

    /// How far past the clip a rim can touch at `depth` (0 resting, 1 lifted).
    pub fn reach(&self, depth: f32) -> f32 {
        let d = depth.clamp(0.0, 1.0);
        let fade = self.shadow_reach.0 + (self.shadow_reach.1 - self.shadow_reach.0) * d;
        self.lip + 2.2 * fade + self.drop * d + 2.0
    }
}

/// One preview's rim as drawn this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    /// The clip: where the live preview shows.
    pub content: RectF,
    pub radius: f32,
    /// 0 resting at its spot, 1 lifted (grown).
    pub depth: f32,
    pub opacity: f32,
}

impl Shape {
    /// The pixels this rim can touch at all.
    pub fn bounds(&self, look: &Look) -> Rect {
        let r = look.reach(self.depth);
        let c = self.content;
        Rect {
            left: (c.x - r).floor() as i32,
            top: (c.y - r).floor() as i32,
            right: (c.right() + r).ceil() as i32,
            bottom: (c.bottom() + r + look.drop * self.depth).ceil() as i32,
        }
    }
}

/// Toward the light, which comes from the top left.
const LIGHT: (f32, f32) = (-0.42, -0.91);
/// The lip's glass tint (linear-ish 0-1 RGB), a cool near-white.
const GLASS: [f32; 3] = [0.80, 0.86, 0.97];

/// Signed distance to a rounded rectangle, negative inside.
pub fn sd(x: f32, y: f32, r: RectF, radius: f32) -> f32 {
    let (cx, cy) = r.center();
    let (qx, qy) = ((x - cx).abs() - r.w / 2.0 + radius, (y - cy).abs() - r.h / 2.0 + radius);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius
}

/// The outward direction of the rounded rectangle's edge nearest (x, y).
fn normal(x: f32, y: f32, r: RectF, radius: f32) -> (f32, f32) {
    let (cx, cy) = r.center();
    let (dx, dy) = (x - cx, y - cy);
    let (qx, qy) = (dx.abs() - r.w / 2.0 + radius, dy.abs() - r.h / 2.0 + radius);
    let (nx, ny) = if qx > 0.0 && qy > 0.0 {
        let l = qx.hypot(qy).max(1e-6);
        (qx / l, qy / l)
    } else if qx > qy {
        (1.0, 0.0)
    } else {
        (0.0, 1.0)
    };
    (nx * dx.signum(), ny * dy.signum())
}

/// Premultiplied color and alpha of the rim at signed distance `d` from the
/// clip, facing `facing` (-1 away from the light, 1 toward it). None: clear.
fn lip_color(look: &Look, d: f32, facing: f32, depth: f32) -> (f32, [f32; 3]) {
    let lip = look.lip;
    let t = (d / lip).clamp(0.0, 1.0);
    let lit = facing.max(0.0);
    let (alpha, white) = match look.contour {
        Contour::Slim => {
            // Thin glass: faint body, a crisp line where the light catches it,
            // a little brighter at the outer edge (fresnel).
            let body = 0.20 + 0.08 * (1.0 - facing.abs());
            let spec = 0.62 * lit.powi(3) * (1.0 - (t - 0.45).abs() * 1.4).clamp(0.0, 1.0);
            let fresnel = 0.10 * (t - 0.5).max(0.0) * 2.0;
            let shade = 0.10 * (-facing).max(0.0);
            (body + spec + fresnel + 0.06 * depth, (0.62 + spec + fresnel - shade).clamp(0.0, 1.0))
        }
        Contour::Lens => {
            // A convex bevel: the surface tilts outward toward the edge, so
            // the light catches a band partway across on the lit side and the
            // far side darkens toward its outer edge.
            let tilt = t;
            let spec = 0.70 * lit.powi(2) * (-((tilt - 0.42) / 0.24).powi(2)).exp();
            let inner = 0.16 * (1.0 - t).powi(2);
            let shade = 0.30 * (-facing).max(0.0) * tilt;
            let body = 0.30 + 0.08 * (1.0 - t);
            (body + spec + inner + 0.06 * depth, (0.58 + spec + inner - shade).clamp(0.0, 1.0))
        }
    };
    let a = alpha.clamp(0.0, 0.92);
    let rgb = [GLASS[0] * white, GLASS[1] * white, GLASS[2] * white];
    (a, rgb)
}

/// What a rim does to one canvas pixel: multiply by `.0` / 256, then add
/// `.1` (premultiplied B, G, R, A).
type Effect = (u32, [u32; 4]);

/// Leaves a pixel as it is.
const KEEP: Effect = (256, [0; 4]);
/// Clears a pixel: the preview covers it.
const CLEAR_PX: Effect = (0, [0; 4]);

/// Corners shaded for one (radius, depth, opacity), offsets from each
/// corner's edges, reusable by every shape on whole pixels that has those.
struct Corners {
    key: (u32, u32, u32),
    /// Per corner (top left, top right, bottom left, bottom right): first
    /// column and row relative to the corner's edges, width, and effects.
    patches: [(i32, i32, i32, Vec<Effect>); 4],
}

/// Draws `shape`'s rim onto a premultiplied BGRA canvas, touching only
/// pixels inside `clip`. Clears the preview's own inside first. `cache`
/// keeps corners shaded for earlier shapes of the same redraw.
///
/// Along a straight edge every pixel of a row (top and bottom) or of a
/// column (the sides) gets the same effect, so it's worked out once and
/// reused; only the corners are shaded pixel by pixel.
fn draw_with(canvas: &mut [u8], cw: usize, ch: usize, clip: Rect, shape: &Shape, look: &Look, cache: &mut Vec<Corners>) {
    let b = shape.bounds(look).intersect(&clip).intersect(&Rect { left: 0, top: 0, right: cw as i32, bottom: ch as i32 });
    if b.is_empty() {
        return;
    }
    let c = shape.content;
    let radius = shape.radius.clamp(0.0, c.w.min(c.h) / 2.0);
    let drop = look.drop * shape.depth.clamp(0.0, 1.0);
    let effect = |x: f32, y: f32| effect(shape, look, x, y);
    let px = |x: i32| x as f32 + 0.5;
    // Columns past the corners (where top and bottom rows are all alike) and
    // rows past the corners and the dropped shadow's corners (where each
    // side's columns are all alike).
    let (mid_l, mid_r) = ((c.x + radius + 1.0).ceil() as i32, (c.right() - radius - 1.0).floor() as i32);
    let (mid_t, mid_b) = ((c.y + radius + drop + 1.0).ceil() as i32, (c.bottom() - radius - 1.0).floor() as i32);
    // Each side's band of columns, from the edge of the bounds to two pixels
    // inside the clip; the rest of a straight row is the preview's inside.
    let (band_l, band_r) = ((c.x + 2.0).ceil() as i32, (c.right() - 2.0).floor() as i32);
    let (band_l, band_r) = (band_l.clamp(b.left, b.right), band_r.clamp(band_l.clamp(b.left, b.right), b.right));
    let mid_y = (mid_t + mid_b) / 2;
    // Corner pixels, from the cache when the shape sits on whole pixels.
    let full = shape.bounds(look);
    let whole = c.x.fract() == 0.0 && c.y.fract() == 0.0 && c.w.fract() == 0.0 && c.h.fract() == 0.0;
    let key = (radius.to_bits(), shape.depth.clamp(0.0, 1.0).to_bits(), shape.opacity.clamp(0.0, 1.0).to_bits());
    let (cl, ct, cr, cb) = (c.x as i32, c.y as i32, c.right() as i32, c.bottom() as i32);
    let corners = whole.then(|| {
        if let Some(k) = cache.iter().position(|k| k.key == key) {
            return k;
        }
        let patch = |x0: i32, x1: i32, y0: i32, y1: i32, ox: i32, oy: i32| {
            let fx: Vec<Effect> =
                (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y))).map(|(x, y)| effect(px(x), px(y))).collect();
            (x0 - ox, y0 - oy, (x1 - x0).max(0), fx)
        };
        let patches = [
            patch(full.left, mid_l, full.top, mid_t, cl, ct),
            patch(mid_r, full.right, full.top, mid_t, cr, ct),
            patch(full.left, mid_l, mid_b, full.bottom, cl, cb),
            patch(mid_r, full.right, mid_b, full.bottom, cr, cb),
        ];
        cache.push(Corners { key, patches });
        cache.len() - 1
    });
    let corner = |x: i32, y: i32| -> Effect {
        if let Some(k) = corners {
            let n = (x >= mid_r) as usize + 2 * (y >= mid_b) as usize;
            let (ox, oy) = ([cl, cr][n & 1], [ct, cb][n >> 1]);
            let (x0, y0, w, fx) = &cache[k].patches[n];
            let (dx, dy) = (x - ox - x0, y - oy - y0);
            if dx >= 0 && dy >= 0 && dx < *w {
                if let Some(&e) = fx.get((dy * w + dx) as usize) {
                    return e;
                }
            }
        }
        effect(px(x), px(y))
    };
    let side: Vec<Effect> = (b.left..band_l).chain(band_r..b.right).map(|x| effect(px(x), px(mid_y))).collect();
    for py in b.top..b.bottom {
        let row = &mut canvas[py as usize * cw * 4..(py as usize + 1) * cw * 4];
        let at = |x: i32| x as usize * 4;
        if py >= mid_t && py < mid_b {
            for (x, &e) in (b.left..band_l).chain(band_r..b.right).zip(&side) {
                if e != KEEP {
                    let o = at(x);
                    apply(&mut row[o..o + 4], e);
                }
            }
            row[band_l as usize * 4..band_r as usize * 4].fill(0);
        } else {
            let (l, r) = (mid_l.clamp(b.left, b.right), mid_r.clamp(mid_l.clamp(b.left, b.right), b.right));
            let mid = effect(px((mid_l + mid_r) / 2), px(py));
            for x in (b.left..l).chain(r..b.right) {
                let e = corner(x, py);
                if e != KEEP {
                    let o = at(x);
                    apply(&mut row[o..o + 4], e);
                }
            }
            apply_span(&mut row[l as usize * 4..r as usize * 4], mid);
        }
    }
}

/// What `shape`'s rim does to the canvas pixel centered at (x, y).
fn effect(shape: &Shape, look: &Look, x: f32, y: f32) -> Effect {
    let c = shape.content;
    let radius = shape.radius.clamp(0.0, c.w.min(c.h) / 2.0);
    let depth = shape.depth.clamp(0.0, 1.0);
    let opacity = shape.opacity.clamp(0.0, 1.0);
    let fade = look.shadow_reach.0 + (look.shadow_reach.1 - look.shadow_reach.0) * depth;
    let drop = look.drop * depth;
    let shadow_a = look.shadow * (0.55 + 0.45 * depth) * opacity;
    let d = sd(x, y, c, radius);
    // Well inside: the preview covers it. Out of reach: nothing.
    if d < -1.5 {
        return CLEAR_PX;
    }
    if d > look.reach(depth) {
        return KEEP;
    }
    // How much of this pixel the live preview covers (DComp's soft edge).
    let covered = (0.5 - d).clamp(0.0, 1.0);
    // The rim of whatever is behind is hidden under the preview.
    let keep = 1.0 - covered;
    let (mut mul, mut add) = (keep, [0f32; 4]);
    let mut over = |a: f32, rgb: [f32; 3]| {
        if a <= 0.0 {
            return;
        }
        let bgr = [rgb[2], rgb[1], rgb[0], 1.0];
        for k in 0..4 {
            add[k] = bgr[k] * 255.0 * a + add[k] * (1.0 - a);
        }
        mul *= 1.0 - a;
    };
    // The shadow, under the lip and offset down.
    let ds = sd(x, y - drop, c, radius);
    if ds > -1.0 && d > look.lip - 1.0 {
        let outside_lip = (d - look.lip + 0.5).clamp(0.0, 1.0);
        let k = (ds.max(0.0) / fade.max(0.5)).powi(2);
        over(shadow_a * (-k).exp() * outside_lip, [0.0, 0.0, 0.0]);
    }
    // The lip, with soft inner and outer edges.
    if d > -1.0 && d < look.lip + 0.5 {
        let (nx, ny) = normal(x, y, c, radius);
        let facing = nx * LIGHT.0 + ny * LIGHT.1;
        let outer = (look.lip - d + 0.5).clamp(0.0, 1.0);
        let (a, rgb) = lip_color(look, d.max(0.0), facing, depth);
        over(a * outer * keep * opacity, rgb);
        // Lens: a hairline of light just inside the clip on the lit side.
        if look.contour == Contour::Lens && d < 0.0 {
            over(0.28 * facing.max(0.0).powi(2) * covered * (1.0 + d).clamp(0.0, 1.0) * opacity, [1.0, 1.0, 1.0]);
        }
    }
    let q = |v: f32| (v + 0.5).clamp(0.0, 255.0) as u32;
    ((mul * 256.0 + 0.5).clamp(0.0, 256.0) as u32, [q(add[0]), q(add[1]), q(add[2]), q(add[3])])
}

fn apply(out: &mut [u8], (mul, add): Effect) {
    for k in 0..4 {
        out[k] = ((out[k] as u32 * mul + 128) / 256 + add[k]).min(255) as u8;
    }
}

/// Applies `e` to every pixel of `span`.
fn apply_span(span: &mut [u8], e: Effect) {
    if e == KEEP {
        return;
    }
    if e.0 == 0 {
        let px = [e.1[0] as u8, e.1[1] as u8, e.1[2] as u8, e.1[3] as u8];
        if px == [0; 4] {
            span.fill(0);
        } else {
            for out in span.chunks_exact_mut(4) {
                out.copy_from_slice(&px);
            }
        }
        return;
    }
    for out in span.chunks_exact_mut(4) {
        apply(out, e);
    }
}

/// Draws `shapes` back to front into `clip`, clearing it first.
pub fn draw_all(canvas: &mut [u8], cw: usize, ch: usize, clip: Rect, shapes: &[Shape], look: &Look) {
    let clip = clip.intersect(&Rect { left: 0, top: 0, right: cw as i32, bottom: ch as i32 });
    if clip.is_empty() {
        return;
    }
    for y in clip.top..clip.bottom {
        canvas[(y as usize * cw + clip.left as usize) * 4..(y as usize * cw + clip.right as usize) * 4].fill(0);
    }
    let mut cache = Vec::new();
    for s in shapes {
        draw_with(canvas, cw, ch, clip, s, look, &mut cache);
    }
}

/// What changed between two frames' shapes (each listed back to front), as
/// one rectangle to redraw, or None if nothing did: shapes that came, went
/// or moved, and shapes still there whose stacking changed.
pub fn dirty(old: &[Shape], new: &[Shape], look: &Look) -> Option<Rect> {
    let mut out: Option<Rect> = None;
    let mut add = |r: Rect| out = Some(out.map_or(r, |o| o.union(&r)));
    for s in old.iter().filter(|s| !new.contains(s)).chain(new.iter().filter(|s| !old.contains(s))) {
        add(s.bounds(look));
    }
    let kept_old: Vec<&Shape> = old.iter().filter(|s| new.contains(s)).collect();
    let kept_new: Vec<&Shape> = new.iter().filter(|s| old.contains(s)).collect();
    for (a, b) in kept_old.iter().zip(&kept_new) {
        if a != b {
            add(a.bounds(look));
            add(b.bounds(look));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canvas(w: usize, h: usize) -> Vec<u8> {
        vec![0; w * h * 4]
    }

    fn alpha(c: &[u8], w: usize, x: i32, y: i32) -> u8 {
        c[(y as usize * w + x as usize) * 4 + 3]
    }

    fn shape(x: f32, y: f32, w: f32, h: f32, look: &Look, depth: f32) -> Shape {
        let content = RectF { x, y, w, h };
        Shape { content, radius: look.radius(w, h), depth, opacity: 1.0 }
    }

    #[test]
    fn the_inside_stays_clear_and_the_lip_fits_the_clip() {
        for contour in Contour::ALL {
            for scale in [1.0, 1.5, 2.0] {
                let look = Look::new(contour, scale);
                let (w, h) = (400, 300);
                let mut c = canvas(w, h);
                let s = shape(100.0, 80.0, 200.0, 120.0, &look, 0.0);
                draw_all(&mut c, w, h, Rect { left: 0, top: 0, right: w as i32, bottom: h as i32 }, &[s], &look);
                // Inside the clip, a pixel in: nothing over the live content
                // (the lens hairline is only the outermost pixel).
                for (x, y) in [(200, 140), (102, 140), (297, 140), (200, 82), (200, 197)] {
                    assert_eq!(alpha(&c, w, x, y), 0, "{contour:?}@{scale}: ({x},{y})");
                }
                // The lip shows just outside the left and top edges.
                assert!(alpha(&c, w, 99, 140) > 20, "{contour:?}@{scale}: lip left");
                assert!(alpha(&c, w, 200, 79) > 20, "{contour:?}@{scale}: lip top");
                // Past the corner's curve and its lip: only faint shadow.
                let k = ((look.radius(200.0, 120.0) + look.lip) * (1.0 - 0.5f32.sqrt()) + 2.0) as i32;
                let (x, y) = (100 - k + 2, 80 - k + 2);
                assert!(sd(x as f32 + 0.5, y as f32 + 0.5, s.content, s.radius) > look.lip + 0.5);
                assert!(alpha(&c, w, x, y) < 140, "{contour:?}@{scale}: corner");
                // Far away: nothing.
                assert_eq!(alpha(&c, w, 5, 5), 0);
            }
        }
    }

    #[test]
    fn the_lit_edge_is_brighter_than_the_far_edge() {
        for contour in Contour::ALL {
            let look = Look::new(contour, 1.0);
            let (w, h) = (400, 300);
            let mut c = canvas(w, h);
            let s = shape(100.0, 80.0, 200.0, 120.0, &look, 0.0);
            draw_all(&mut c, w, h, Rect { left: 0, top: 0, right: w as i32, bottom: h as i32 }, &[s], &look);
            let lip = (look.lip / 2.0) as i32;
            let top = c[((79 - lip) as usize * w + 200) * 4 + 1];
            let bottom = c[((200 + lip) as usize * w + 200) * 4 + 1];
            assert!(top > bottom, "{contour:?}: top {top} bottom {bottom}");
        }
    }

    #[test]
    fn a_preview_in_front_hides_the_rims_behind_it() {
        let look = Look::new(Contour::Lens, 1.0);
        let (w, h) = (500, 400);
        let mut c = canvas(w, h);
        let back = shape(50.0, 50.0, 150.0, 100.0, &look, 0.0);
        let front = shape(120.0, 80.0, 300.0, 250.0, &look, 1.0);
        draw_all(&mut c, w, h, Rect { left: 0, top: 0, right: w as i32, bottom: h as i32 }, &[back, front], &look);
        // The back rim's right edge (x = 200..205) lies inside the front preview.
        for x in 196..210 {
            assert_eq!(alpha(&c, w, x, 120), 0, "x {x}");
        }
        // Where it's not covered, it still shows.
        assert!(alpha(&c, w, 47, 100) > 20);
    }

    #[test]
    fn a_lifted_preview_casts_a_deeper_shadow() {
        let look = Look::new(Contour::Slim, 1.0);
        let (w, h) = (400, 400);
        let below = |depth: f32| {
            let mut c = canvas(w, h);
            let s = shape(100.0, 100.0, 200.0, 150.0, &look, depth);
            draw_all(&mut c, w, h, Rect { left: 0, top: 0, right: w as i32, bottom: h as i32 }, &[s], &look);
            alpha(&c, w, 200, 262)
        };
        assert!(below(1.0) > below(0.0) + 10, "{} vs {}", below(1.0), below(0.0));
    }

    #[test]
    fn hits_follow_the_rounded_shape_with_its_lip() {
        // As the launcher hits a card: its rounded shape, lip included.
        let on = |s: &Shape, look: &Look, x: f32, y: f32| sd(x, y, s.content, s.radius) <= look.lip;
        let look = Look::new(Contour::Lens, 1.0);
        let s = shape(100.0, 100.0, 200.0, 100.0, &look, 0.0);
        assert!(on(&s, &look, 150.0, 150.0));
        assert!(on(&s, &look, 98.0, 150.0), "on the lip");
        assert!(!on(&s, &look, 99.0, 99.0), "past the rounded corner");
        assert!(!on(&s, &look, 90.0, 150.0), "past the lip");
    }

    #[test]
    fn drawing_is_clipped_to_the_dirty_rectangle() {
        let look = Look::new(Contour::Slim, 1.0);
        let (w, h) = (300, 300);
        let mut c = canvas(w, h);
        // Something drawn earlier, outside the dirty part, is left alone.
        c[(10 * w + 10) * 4 + 3] = 77;
        let s = shape(50.0, 50.0, 200.0, 200.0, &look, 0.0);
        draw_all(&mut c, w, h, Rect { left: 40, top: 40, right: 150, bottom: 150 }, &[s], &look);
        assert_eq!(alpha(&c, w, 10, 10), 77);
        assert!(alpha(&c, w, 100, 49) > 0 && alpha(&c, w, 200, 49) == 0);
    }

    /// Every pixel shaded on its own, the slow way.
    fn draw_reference(canvas: &mut [u8], cw: usize, shape: &Shape, look: &Look) {
        let b = shape.bounds(look);
        for y in b.top.max(0)..b.bottom {
            for x in b.left.max(0)..b.right.min(cw as i32) {
                let o = (y as usize * cw + x as usize) * 4;
                apply(&mut canvas[o..o + 4], effect(shape, look, x as f32 + 0.5, y as f32 + 0.5));
            }
        }
    }

    #[test]
    fn straight_edges_shaded_once_match_every_pixel_shaded() {
        for contour in Contour::ALL {
            for (depth, scale) in [(0.0, 1.0), (0.6, 1.5), (1.0, 2.0)] {
                let look = Look::new(contour, scale);
                let (w, h) = (700, 600);
                let s = shape(120.3, 90.7, 401.4, 287.2, &look, depth);
                let back = shape(60.0, 300.0, 200.0, 150.0, &look, 0.0);
                let (mut fast, mut slow) = (canvas(w, h), canvas(w, h));
                let all = Rect { left: 0, top: 0, right: w as i32, bottom: h as i32 };
                draw_all(&mut fast, w, h, all, &[back, s], &look);
                draw_reference(&mut slow, w, &back, &look);
                draw_reference(&mut slow, w, &s, &look);
                let worst = fast.iter().zip(&slow).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap();
                assert!(worst <= 2, "{contour:?} depth {depth} @{scale}: off by {worst}");
            }
        }
    }

    #[test]
    fn only_what_moved_is_dirty() {
        let look = Look::new(Contour::Slim, 1.0);
        let a = shape(0.0, 0.0, 100.0, 100.0, &look, 0.0);
        let b = shape(300.0, 0.0, 100.0, 100.0, &look, 0.0);
        assert_eq!(dirty(&[a, b], &[a, b], &look), None);
        let b2 = Shape { content: RectF { x: 310.0, ..b.content }, ..b };
        let d = dirty(&[a, b], &[a, b2], &look).unwrap();
        assert!(d.left > 200 && d.right >= b2.bounds(&look).right);
        assert!(dirty(&[a], &[a, b], &look).is_some());
        // One shape moving to the front leaves the others clean.
        let c = shape(600.0, 0.0, 100.0, 100.0, &look, 0.0);
        let b3 = Shape { depth: 0.5, ..b };
        let d = dirty(&[a, b, c], &[a, c, b3], &look).unwrap();
        assert!(d.left > 200 && d.right < 580, "{d:?}");
    }
}
