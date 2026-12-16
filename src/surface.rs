//! Window surfaces on the launcher sphere: each window's own contents
//! wrapped onto a patch of the sphere, peeled off to a flat preview in the
//! middle when hovered, and folded back onto its patch when let go. Pure
//! geometry, no Win32.
//!
//! A patch is a grid of points on the sphere. Live windows show it as a grid
//! of DWM thumbnails, one per cell, each scaling its own piece of the window
//! into the cell's axis-aligned rectangle (`tiles`): DWM thumbnails are 2D
//! rectangles, so the bend is approximated piecewise. Pixels the launcher owns
//! (minimized windows' glass tiles, the offscreen evidence) are drawn as a
//! real textured mesh (`surface_raster`).
//!
//! Patches stay upright on screen however the sphere is turned (their "up"
//! is screen up at their center), like the pinned icons, so the tiles never
//! need to rotate and the window's text never tips over.

use crate::geom::{self, Rect, RectF};
use crate::sphere::{self, Vec3};

/// How far a patch bends onto the sphere: 0 is a flat card tangent to it,
/// 1 lies on it. The two curvatures compared in `surface_sheet`.
pub const GENTLE: f32 = 0.5;
#[cfg_attr(not(test), allow(dead_code))]
pub const PRONOUNCED: f32 = 1.0;
/// The curvature used: gentle, since DWM draws the bend piecewise and a
/// pronounced one needs about twice the thumbnails for the same accuracy
/// (`surface_grid_choice`), each of which costs CPU to move.
pub const WRAP: f32 = GENTLE;
/// Thumbnail grid per live window: columns carry the sideways bend of a
/// patch turned to one side, rows the bow of lines across it. 6 x 3 follows
/// a gentle bend to about a pixel at the front and 1.5 at 35 degrees.
pub const COLS: usize = 6;
pub const ROWS: usize = 3;
/// Cells whose corners face away more than this are hidden, so a patch going
/// round the rim never shows mirrored or squashed columns.
pub const MIN_FACING: f32 = 0.12;
/// Window cells on the sphere: width in radians, the most and fewest a
/// window gets, and their aspect (patches fit their window inside one).
const CELL_MAX: f32 = 0.74;
const CELL_MIN: f32 = 0.26;
const CELL_ASPECT: f32 = 1.3;
/// Gap between patches, as a fraction of a cell's width.
const CELL_GAP: f32 = 0.12;
/// Bands of patches stay within this latitude (radians) so the ones at the
/// top and bottom aren't seen edge on at rest.
const MAX_LAT: f32 = 1.12;
/// How long the cursor must rest on something else, inside the path to a
/// peeled preview, before the hover moves to it (seconds).
pub const RETARGET_DWELL: f32 = 0.16;

/// A window's place on the unit sphere: the direction it faces before the
/// sphere turns, and its half-size in radians across and up.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Patch {
    pub home: Vec3,
    pub half: (f32, f32),
}

fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn norm(v: Vec3) -> Vec3 {
    let l = dot(v, v).sqrt().max(1e-6);
    [v[0] / l, v[1] / l, v[2] / l]
}

/// Normalized blend between two directions, for gliding a home to a new one.
pub fn slerpish(a: Vec3, b: Vec3, k: f32) -> Vec3 {
    let m = [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k, a[2] + (b[2] - a[2]) * k];
    if dot(m, m) < 1e-6 { b } else { norm(m) }
}

/// Unit vectors right and up along the sphere at unit direction `c`, with up
/// as close to screen up as the sphere allows. Straight up or down there's no
/// "up", so it falls back to sphere x for right.
fn frame(c: Vec3) -> (Vec3, Vec3) {
    let e = cross([0.0, 1.0, 0.0], c);
    let e = if dot(e, e) < 1e-6 { [1.0, 0.0, 0.0] } else { norm(e) };
    (e, cross(c, e))
}

/// The point at angles (a, b) (right, up) from a patch's center `c`, bent
/// onto the sphere by `wrap`: the tangent-plane point at the same arc length
/// blended with the sphere point.
fn point(c: Vec3, e: Vec3, n: Vec3, a: f32, b: f32, wrap: f32) -> Vec3 {
    let (sa, ca) = a.sin_cos();
    let (sb, cb) = b.sin_cos();
    let mut p = [0.0; 3];
    for k in 0..3 {
        let on = cb * (ca * c[k] + sa * e[k]) + sb * n[k];
        let flat = c[k] + a * e[k] + b * n[k];
        p[k] = flat + (on - flat) * wrap;
    }
    p
}

/// A patch as seen this frame: (cols + 1) x (rows + 1) screen points, row by
/// row from the top-left, and how much each faces the viewer (1 head on, 0
/// edge on, negative facing away).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Grid {
    pub cols: usize,
    pub rows: usize,
    pub pts: Vec<[f32; 2]>,
    pub facing: Vec<f32>,
}

impl Grid {
    pub fn at(&self, i: usize, j: usize) -> [f32; 2] {
        self.pts[j * (self.cols + 1) + i]
    }

    fn facing_at(&self, i: usize, j: usize) -> f32 {
        self.facing[j * (self.cols + 1) + i]
    }

    /// The bounding box of the points.
    pub fn bounds(&self) -> RectF {
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in &self.pts {
            (x0, y0, x1, y1) = (x0.min(p[0]), y0.min(p[1]), x1.max(p[0]), y1.max(p[1]));
        }
        RectF { x: x0, y: y0, w: (x1 - x0).max(0.0), h: (y1 - y0).max(0.0) }
    }

    /// The outline, clockwise from the top-left, through every edge point.
    pub fn outline(&self) -> Vec<[f32; 2]> {
        let (c, r) = (self.cols, self.rows);
        let mut out = Vec::with_capacity(2 * (c + r));
        out.extend((0..c).map(|i| self.at(i, 0)));
        out.extend((0..r).map(|j| self.at(c, j)));
        out.extend((0..c).map(|i| self.at(c - i, r)));
        out.extend((0..r).map(|j| self.at(0, r - j)));
        out
    }

    /// Whether it all faces the viewer at least `min`.
    #[cfg(test)]
    pub fn front(&self, min: f32) -> bool {
        self.facing.iter().all(|&f| f >= min)
    }
}

/// Patch `p` on a sphere turned by `rot` of `radius` pixels centered at
/// `center`, bent by `wrap`, as a `cols` x `rows` grid.
pub fn grid(p: &Patch, rot: &sphere::Mat3, wrap: f32, center: (f32, f32), radius: f32, cols: usize, rows: usize) -> Grid {
    let c = norm(sphere::apply(rot, p.home));
    let (e, n) = frame(c);
    let mut pts = Vec::with_capacity((cols + 1) * (rows + 1));
    let mut facing = Vec::with_capacity(pts.capacity());
    for j in 0..=rows {
        let b = p.half.1 * (1.0 - 2.0 * j as f32 / rows as f32);
        for i in 0..=cols {
            let a = p.half.0 * (-1.0 + 2.0 * i as f32 / cols as f32);
            let q = point(c, e, n, a, b, wrap);
            let (ox, oy, _) = sphere::project(q, radius);
            pts.push([center.0 + ox, center.1 + oy]);
            // Facing of the sphere's surface under the point; a flatter patch
            // faces as its center does.
            let on = norm(point(c, e, n, a * wrap, b * wrap, 1.0));
            facing.push(on[2]);
        }
    }
    Grid { cols, rows, pts, facing }
}

/// The same grid laid flat over `r`, facing the viewer.
pub fn flat(r: RectF, cols: usize, rows: usize) -> Grid {
    let mut pts = Vec::with_capacity((cols + 1) * (rows + 1));
    for j in 0..=rows {
        for i in 0..=cols {
            pts.push([r.x + r.w * i as f32 / cols as f32, r.y + r.h * j as f32 / rows as f32]);
        }
    }
    Grid { cols, rows, facing: vec![1.0; pts.len()], pts }
}

/// Grid `from` (on the sphere) peeled a fraction `t` of the way to lying
/// flat over `to`: every point goes the same fraction of the way, so the bend
/// unrolls as it travels. Exactly `from` at 0 and exactly flat at 1. (An
/// edge-first peel looked nicer as a mesh but sheared the cells by up to 30
/// px, more than DWM's axis-aligned tiles can follow; see the PR.)
pub fn peel(from: &Grid, to: RectF, t: f32) -> Grid {
    let t = geom::clamp01(t);
    let target = flat(to, from.cols, from.rows);
    if t <= 0.0 {
        return from.clone();
    }
    if t >= 1.0 {
        return target;
    }
    let mut out = from.clone();
    for (k, (p, f)) in out.pts.iter_mut().zip(out.facing.iter_mut()).enumerate() {
        let z = target.pts[k];
        *p = [p[0] + (z[0] - p[0]) * t, p[1] + (z[1] - p[1]) * t];
        *f += (1.0 - *f) * t;
    }
    out
}

/// One DWM thumbnail of a patch: the piece of the window it shows (in the
/// window's own pixels, as DWM measures a thumbnail's source) and where.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tile {
    pub src: Rect,
    pub dest: Rect,
    pub shown: bool,
}

/// The grid as axis-aligned thumbnails over source rectangle `src`. Side by
/// side tiles share their edge exactly, as do tiles above and below each
/// other, so there are no gaps; tiles that face away more than `min_facing`
/// or would come out mirrored or empty are hidden.
pub fn tiles(g: &Grid, src: Rect, min_facing: f32) -> Vec<Tile> {
    let (c, r) = (g.cols, g.rows);
    // Each shared edge is worked out once, from the two points it joins.
    let x_edge = |i: usize, j: usize| ((g.at(i, j)[0] + g.at(i, j + 1)[0]) / 2.0).round() as i32;
    let y_edge = |i: usize, j: usize| ((g.at(i, j)[1] + g.at(i + 1, j)[1]) / 2.0).round() as i32;
    let sx = |i: usize| src.left + (src.width() as i64 * i as i64 / c as i64) as i32;
    let sy = |j: usize| src.top + (src.height() as i64 * j as i64 / r as i64) as i32;
    let mut out = Vec::with_capacity(c * r);
    for j in 0..r {
        for i in 0..c {
            let dest = Rect { left: x_edge(i, j), right: x_edge(i + 1, j), top: y_edge(i, j), bottom: y_edge(i, j + 1) };
            let facing = [(i, j), (i + 1, j), (i, j + 1), (i + 1, j + 1)].iter().all(|&(a, b)| g.facing_at(a, b) >= min_facing);
            let shown = facing && dest.right > dest.left && dest.bottom > dest.top;
            out.push(Tile { src: Rect { left: sx(i), right: sx(i + 1), top: sy(j), bottom: sy(j + 1) }, dest, shown });
        }
    }
    out
}

/// The bounding box of the shown tiles, or None when none shows.
pub fn tiles_bounds(tiles: &[Tile]) -> Option<Rect> {
    tiles.iter().filter(|t| t.shown).map(|t| t.dest).reduce(|a, b| a.union(&b))
}

/// The biggest rectangle of `aspect` about `want_h` tall, centered on
/// `center` and kept inside `bounds`: where a peeled surface lies flat. Its
/// size is the focus zoom's to choose (`want_h`); its place is always the
/// middle, so every window opens to the same spot.
pub fn flat_target(aspect: f32, want_h: f32, center: (f32, f32), bounds: RectF) -> RectF {
    let mut h = want_h.min(bounds.h);
    let mut w = h * aspect;
    if w > bounds.w {
        w = bounds.w;
        h = w / aspect.max(1e-3);
    }
    let x = (center.0 - w / 2.0).clamp(bounds.x, (bounds.right() - w).max(bounds.x));
    let y = (center.1 - h / 2.0).clamp(bounds.y, (bounds.bottom() - h).max(bounds.y));
    RectF { x, y, w, h }
}

/// Where windows and pinned icons go on the sphere.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub windows: Vec<Patch>,
    pub pins: Vec<Vec3>,
}

/// Lays out windows of `aspects` (most recent first) in bands around the
/// sphere's middle, nearest the front first, and `pins` icons on the free
/// sphere around them, each kept `pin_half` radians (its own half-size and a
/// margin) clear of every patch and about 2 * `pin_half` from each other.
/// Cells shrink with more windows, and for crowded pins, down to CELL_MIN.
pub fn layout(aspects: &[f32], pins: usize, pin_half: f32) -> Layout {
    let mut cell = CELL_MAX;
    loop {
        let squeezed = cell * 0.93 < CELL_MIN;
        if let Some(l) = try_layout(aspects, pins, pin_half, cell, squeezed) {
            return l;
        }
        cell *= 0.93;
    }
}

fn try_layout(aspects: &[f32], pins: usize, pin_half: f32, cell: f32, last: bool) -> Option<Layout> {
    let (cw, ch) = (cell, cell / CELL_ASPECT);
    let gap = cell * CELL_GAP;
    let mut slots: Vec<Vec3> = Vec::new();
    if !aspects.is_empty() {
        let mut k = 0i32;
        loop {
            let lat = k as f32 * (ch + gap);
            if lat + ch / 2.0 > MAX_LAT && k > 0 {
                break;
            }
            for lat in if k == 0 { vec![0.0] } else { vec![lat, -lat] } {
                let narrow = (lat.abs() + ch / 2.0).min(1.5).cos();
                let fit = ((2.0 * std::f32::consts::PI * narrow) / (cw + gap)).floor().max(1.0) as usize;
                let offset = if k % 2 == 1 { 0.5 } else { 0.0 };
                for m in 0..fit {
                    let lon = 2.0 * std::f32::consts::PI * (m as f32 + offset) / fit as f32;
                    slots.push([lat.cos() * lon.sin(), lat.sin(), lat.cos() * lon.cos()]);
                }
            }
            k += 1;
        }
        if slots.len() < aspects.len() && !last {
            return None;
        }
        // Nearest the front first; level with the middle before above or
        // below, and left before right, so the order reads like the ring did.
        slots.sort_by(|a, b| {
            let key = |p: &Vec3| (p[2].clamp(-1.0, 1.0).acos() * 1000.0).round() as i32;
            key(a).cmp(&key(b)).then(a[1].abs().total_cmp(&b[1].abs())).then(a[0].total_cmp(&b[0]))
        });
    }
    let windows: Vec<Patch> = aspects
        .iter()
        .enumerate()
        .map(|(n, &aspect)| {
            // Past the last slot (only when squeezed to the minimum) windows
            // double up on the far side rather than vanish.
            let home = slots.get(n).copied().unwrap_or_else(|| slots[n % slots.len().max(1)]);
            let (w, h) = if aspect > CELL_ASPECT { (cw, cw / aspect) } else { (ch * aspect, ch) };
            Patch { home, half: (w / 2.0, h / 2.0) }
        })
        .collect();

    // Pins on a lattice dense enough to have `pins` free points, as long as
    // the free points stay about a pin apart.
    if pins == 0 {
        return Some(Layout { windows, pins: Vec::new() });
    }
    let clear = |q: Vec3| windows.iter().all(|p| !inside(p, q, pin_half));
    let mut m = pins;
    loop {
        let spacing = (4.0 * std::f32::consts::PI / m as f32).sqrt();
        if spacing < 2.0 * pin_half * 0.9 && !last {
            return None;
        }
        let free: Vec<Vec3> = sphere::points(m).into_iter().filter(|&q| clear(q)).collect();
        if free.len() >= pins {
            return Some(Layout { windows, pins: free.into_iter().take(pins).collect() });
        }
        if m > pins * 40 + 400 {
            // Can't clear them all: the leftovers go anywhere.
            let mut all = free;
            all.extend(sphere::points(pins).into_iter().take(pins - all.len()));
            return Some(Layout { windows, pins: all });
        }
        m += (m / 8).max(1);
    }
}

/// Whether unit direction `q` falls on patch `p` (at its home, upright),
/// grown by `margin` radians on every side.
pub fn inside(p: &Patch, q: Vec3, margin: f32) -> bool {
    let c = norm(p.home);
    let (e, n) = frame(c);
    let (qc, qe, qn) = (dot(q, c), dot(q, e), dot(q, n));
    if qc <= 0.0 {
        return false;
    }
    let a = qe.atan2(qc);
    let b = qn.clamp(-1.0, 1.0).asin();
    a.abs() < p.half.0 + margin && b.abs() < p.half.1 + margin
}

/// The convex hull of `pts`, counter-clockwise in screen coordinates (y down).
pub fn hull(pts: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let mut p: Vec<[f32; 2]> = pts.to_vec();
    p.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    p.dedup();
    if p.len() < 3 {
        return p;
    }
    let turn = |o: [f32; 2], a: [f32; 2], b: [f32; 2]| (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0]);
    // Andrew's monotone chain: the lower half left to right, then the upper
    // half back.
    let half = |pts: &mut dyn Iterator<Item = [f32; 2]>| {
        let mut out: Vec<[f32; 2]> = Vec::new();
        for q in pts {
            while out.len() >= 2 && turn(out[out.len() - 2], out[out.len() - 1], q) <= 0.0 {
                out.pop();
            }
            out.push(q);
        }
        out.pop();
        out
    };
    let mut out = half(&mut p.iter().copied());
    out.extend(half(&mut p.iter().rev().copied()));
    out
}

/// Whether (x, y) is inside convex polygon `h` (from `hull`) or within
/// `margin` pixels of it.
pub fn in_hull(h: &[[f32; 2]], x: f32, y: f32, margin: f32) -> bool {
    if h.len() < 3 {
        return false;
    }
    let n = h.len();
    (0..n).all(|k| {
        let (a, b) = (h[k], h[(k + 1) % n]);
        let (ex, ey) = (b[0] - a[0], b[1] - a[1]);
        let len = ex.hypot(ey).max(1e-6);
        // Signed distance to the edge's line, positive outside.
        let d = ((x - a[0]) * ey - (y - a[1]) * ex) / len;
        d <= margin
    })
}

/// Which surface (or pinned icon) the hover is on, with a little patience
/// for the trip from a patch to its peeled preview in the middle: while the
/// cursor stays within that path (`held`), passing over something else
/// doesn't take the hover unless the cursor rests there RETARGET_DWELL.
/// Outside the path it follows the cursor at once, as it always did.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Hover<T> {
    pub active: Option<T>,
    candidate: Option<(T, f32)>,
}

impl<T: Copy + PartialEq> Hover<T> {
    pub fn new() -> Hover<T> {
        Hover { active: None, candidate: None }
    }

    /// `under` is what's under the cursor now (topmost), `held` whether the
    /// cursor is within the active surface's path, `now` in seconds.
    pub fn update(&mut self, under: Option<T>, held: bool, now: f32) -> Option<T> {
        if under == self.active {
            self.candidate = None;
        } else if self.active.is_some() && held {
            match under {
                None => self.candidate = None,
                Some(o) => match self.candidate {
                    Some((c, since)) if c == o => {
                        if now - since >= RETARGET_DWELL {
                            self.active = Some(o);
                            self.candidate = None;
                        }
                    }
                    _ => self.candidate = Some((o, now)),
                },
            }
        } else {
            self.active = under;
            self.candidate = None;
        }
        self.active
    }

    /// Forgets the hover (typing, filtering, dragging the sphere).
    pub fn clear(&mut self) {
        *self = Hover::new();
    }
}

/// How far `tiles` (a `cols` x `rows` grid's) stray from the exact bend, in
/// pixels: `fine` is the same patch as a grid `k` times finer each way, and
/// at each of its points, the distance between where it is and where its
/// tile puts that spot of the window (the mean and the worst). Hidden tiles
/// are skipped. Used to choose the grid and show what the approximation
/// costs.
#[cfg(test)]
pub fn tile_error(fine: &Grid, tiles: &[Tile], cols: usize, rows: usize) -> (f32, f32) {
    let (kc, kr) = (fine.cols / cols, fine.rows / rows);
    let (mut sum, mut worst, mut n) = (0.0f32, 0.0f32, 0usize);
    for sj in 0..=fine.rows {
        for si in 0..=fine.cols {
            let (i, j) = ((si / kc).min(cols - 1), (sj / kr).min(rows - 1));
            let t = &tiles[j * cols + i];
            if !t.shown {
                continue;
            }
            let (lu, lv) = ((si - i * kc) as f32 / kc as f32, (sj - j * kr) as f32 / kr as f32);
            let tx = t.dest.left as f32 + t.dest.width() as f32 * lu;
            let ty = t.dest.top as f32 + t.dest.height() as f32 * lv;
            let e = fine.at(si, sj);
            let d = (e[0] - tx).hypot(e[1] - ty);
            sum += d;
            worst = worst.max(d);
            n += 1;
        }
    }
    (if n > 0 { sum / n as f32 } else { 0.0 }, worst)
}

/// The biggest step between tiles stacked above each other: how far a
/// column's left or right edge jumps from one row to the next, in pixels.
#[cfg(test)]
pub fn stair(tiles: &[Tile], cols: usize) -> i32 {
    let rows = tiles.len() / cols.max(1);
    let mut worst = 0;
    for j in 1..rows {
        for i in 0..cols {
            let (a, b) = (&tiles[(j - 1) * cols + i], &tiles[j * cols + i]);
            if a.shown && b.shown {
                worst = worst.max((a.dest.left - b.dest.left).abs()).max((a.dest.right - b.dest.right).abs());
            }
        }
    }
    worst
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sphere::{IDENTITY, rotation};

    fn patch(aspect: f32) -> Patch {
        let w = 0.36;
        Patch { home: [0.0, 0.0, 1.0], half: (w, w / aspect) }
    }

    fn src() -> Rect {
        Rect { left: 0, top: 0, right: 1200, bottom: 800 }
    }

    #[test]
    fn a_front_patch_bends_but_keeps_its_columns_in_order() {
        let g = grid(&patch(1.5), &IDENTITY, PRONOUNCED, (500.0, 500.0), 300.0, COLS, ROWS);
        // Columns go left to right, rows top to bottom.
        for j in 0..=ROWS {
            for i in 0..COLS {
                assert!(g.at(i + 1, j)[0] > g.at(i, j)[0]);
            }
        }
        for i in 0..=COLS {
            for j in 0..ROWS {
                assert!(g.at(i, j + 1)[1] > g.at(i, j)[1]);
            }
        }
        // Bent: the middle columns are wider than the edge ones.
        let width = |i: usize| g.at(i + 1, ROWS / 2)[0] - g.at(i, ROWS / 2)[0];
        assert!(width(COLS / 2) > width(0) * 1.03, "{} vs {}", width(COLS / 2), width(0));
        // And the top edge bows: its middle is higher than its corners.
        assert!(g.at(COLS / 2, 0)[1] < g.at(0, 0)[1]);
        // Gentler bends less.
        let gentle = grid(&patch(1.5), &IDENTITY, GENTLE, (500.0, 500.0), 300.0, COLS, ROWS);
        let gw = |i: usize| gentle.at(i + 1, ROWS / 2)[0] - gentle.at(i, ROWS / 2)[0];
        assert!(gw(COLS / 2) / gw(0) < width(COLS / 2) / width(0));
    }

    #[test]
    fn patches_stay_upright_however_the_sphere_turns() {
        // Turn the sphere a lot about a tilted axis: the patch's top edge
        // stays above its bottom edge and its left edge left of its right.
        for k in 0..24 {
            let rot = rotation(norm([0.3, 1.0, 0.4]), k as f32 * 0.4);
            let p = Patch { home: norm([0.2, 0.1, 1.0]), half: (0.3, 0.2) };
            let g = grid(&p, &rot, WRAP, (0.0, 0.0), 300.0, 4, 3);
            if !g.front(0.3) {
                continue;
            }
            let (tl, tr, bl) = (g.at(0, 0), g.at(4, 0), g.at(0, 3));
            assert!(tr[0] > tl[0], "{k}: mirrored");
            assert!(bl[1] > tl[1], "{k}: upside down");
            // Upright: the top edge's ends are level within the bow.
            assert!((tr[1] - tl[1]).abs() < (bl[1] - tl[1]) * 0.25, "{k}: tipped {tl:?} {tr:?}");
        }
    }

    #[test]
    fn tiles_abut_and_cover_the_window_once() {
        let g = grid(&patch(1.5), &rotation([0.0, 1.0, 0.0], 0.5), WRAP, (500.0, 500.0), 300.0, COLS, ROWS);
        let t = tiles(&g, src(), MIN_FACING);
        // Side by side: shared edges. Stacked: shared edges.
        for j in 0..ROWS {
            for i in 0..COLS - 1 {
                assert_eq!(t[j * COLS + i].dest.right, t[j * COLS + i + 1].dest.left);
                assert_eq!(t[j * COLS + i].src.right, t[j * COLS + i + 1].src.left);
            }
        }
        for j in 0..ROWS - 1 {
            for i in 0..COLS {
                assert_eq!(t[j * COLS + i].dest.bottom, t[(j + 1) * COLS + i].dest.top);
                assert_eq!(t[j * COLS + i].src.bottom, t[(j + 1) * COLS + i].src.top);
            }
        }
        // The sources tile the window exactly.
        let area: i64 = t.iter().map(|t| t.src.area()).sum();
        assert_eq!(area, src().area());
    }

    #[test]
    fn going_round_the_rim_never_shows_mirrored_columns() {
        for k in 0..72 {
            let rot = rotation([0.0, 1.0, 0.0], k as f32 * 5f32.to_radians());
            let g = grid(&patch(1.5), &rot, WRAP, (500.0, 500.0), 300.0, COLS, ROWS);
            for t in tiles(&g, src(), MIN_FACING).iter().filter(|t| t.shown) {
                assert!(t.dest.right > t.dest.left && t.dest.bottom > t.dest.top, "{k}");
            }
            // Shown columns keep their order left to right.
            let row: Vec<Tile> = tiles(&g, src(), MIN_FACING).into_iter().take(COLS).filter(|t| t.shown).collect();
            for w in row.windows(2) {
                assert!(w[1].dest.left >= w[0].dest.right && w[1].src.left > w[0].src.left, "{k}: swapped");
            }
        }
        // Round the back: nothing shows.
        let back = grid(&patch(1.5), &rotation([0.0, 1.0, 0.0], 3.1), WRAP, (0.0, 0.0), 300.0, COLS, ROWS);
        assert!(tiles(&back, src(), MIN_FACING).iter().all(|t| !t.shown));
    }

    #[test]
    fn peeling_ends_exactly_flat_and_starts_exactly_on_the_sphere() {
        let g = grid(&patch(1.5), &rotation([0.0, 1.0, 0.0], -0.6), WRAP, (500.0, 500.0), 300.0, COLS, ROWS);
        let to = RectF { x: 300.0, y: 340.0, w: 480.0, h: 320.0 };
        assert_eq!(peel(&g, to, 0.0), g);
        assert_eq!(peel(&g, to, 1.0), flat(to, COLS, ROWS));
        // Flat tiles are the flat rectangle, cut evenly: the hand-off to the
        // single sharp thumbnail lands on the same pixels.
        let t = tiles(&peel(&g, to, 1.0), src(), MIN_FACING);
        assert_eq!(tiles_bounds(&t), Some(to.to_rect()));
    }

    #[test]
    fn peeling_never_folds_a_tile_over() {
        for (turn, to) in [
            (-0.9, RectF { x: 300.0, y: 300.0, w: 500.0, h: 330.0 }),
            (0.9, RectF { x: 200.0, y: 330.0, w: 600.0, h: 400.0 }),
            (0.0, RectF { x: 400.0, y: 100.0, w: 200.0, h: 800.0 }),
        ] {
            let g = grid(&patch(1.5), &rotation([0.0, 1.0, 0.0], turn), WRAP, (500.0, 500.0), 300.0, COLS, ROWS);
            for s in 0..=40 {
                let p = peel(&g, to, s as f32 / 40.0);
                for j in 0..=ROWS {
                    for i in 0..COLS {
                        assert!(p.at(i + 1, j)[0] > p.at(i, j)[0], "turn {turn} t {s}: columns crossed");
                    }
                }
                for i in 0..=COLS {
                    for j in 0..ROWS {
                        assert!(p.at(i, j + 1)[1] > p.at(i, j)[1], "turn {turn} t {s}: rows crossed");
                    }
                }
            }
        }
    }

    #[test]
    fn peeling_unrolls_evenly_so_the_tiles_keep_up() {
        // Every point goes the same fraction of the way, so the bend relaxes
        // as the patch travels and the cells stay near-rectangles DWM's
        // tiles can follow (a staggered peel sheared them by up to 30 px).
        let rot = rotation([0.0, 1.0, 0.0], 0.6);
        let to = RectF { x: 260.0, y: 300.0, w: 600.0, h: 400.0 };
        for t in [0.25, 0.5, 0.75] {
            let fine = peel(&grid(&patch(1.5), &rot, WRAP, (500.0, 500.0), 300.0, COLS * 6, ROWS * 6), to, t);
            let g = peel(&grid(&patch(1.5), &rot, WRAP, (500.0, 500.0), 300.0, COLS, ROWS), to, t);
            let (mean, worst) = tile_error(&fine, &tiles(&g, src(), MIN_FACING), COLS, ROWS);
            assert!(mean < 1.0 && worst < 3.0, "{t}: {mean} / {worst}");
        }
    }
    #[test]
    fn flat_target_is_centered_and_inside() {
        let bounds = RectF { x: 40.0, y: 88.0, w: 2480.0, h: 1270.0 };
        let r = flat_target(1.6, 420.0, (1280.0, 723.0), bounds);
        assert!((r.center().0 - 1280.0).abs() < 0.01 && (r.center().1 - 723.0).abs() < 0.01);
        assert!((r.w / r.h - 1.6).abs() < 1e-3 && (r.h - 420.0).abs() < 1e-3);
        // Too wide for the bounds: shrinks, keeps its aspect, stays inside.
        let r = flat_target(4.0, 1000.0, (1280.0, 723.0), bounds);
        assert!(r.x >= bounds.x && r.right() <= bounds.right() + 1e-3 && (r.w / r.h - 4.0).abs() < 1e-3);
    }

    #[test]
    fn layout_puts_recent_windows_front_and_keeps_pins_off_them() {
        for (n, pins) in [(1, 12), (5, 12), (12, 24), (20, 40), (32, 12), (0, 30), (8, 0)] {
            let aspects: Vec<f32> = (0..n).map(|k| [1.6, 0.6, 1.0, 2.2][k % 4]).collect();
            let pin_half = 0.09;
            let l = layout(&aspects, pins, pin_half);
            assert_eq!((l.windows.len(), l.pins.len()), (n, pins));
            if n > 0 {
                // The most recent window faces the viewer.
                assert!(l.windows[0].home[2] > 0.99, "{n}: {:?}", l.windows[0].home);
            }
            for (a, pa) in l.windows.iter().enumerate() {
                assert!(pa.half.0 > 0.05 && pa.half.1 > 0.05);
                for pb in l.windows.iter().skip(a + 1) {
                    // Patches don't overlap: neither's center is on the other.
                    assert!(!inside(pa, pb.home, 0.0) && !inside(pb, pa.home, 0.0), "{n}: overlap");
                }
            }
            for q in &l.pins {
                for p in &l.windows {
                    assert!(!inside(p, *q, pin_half * 0.99), "{n}/{pins}: a pin on a window");
                }
            }
        }
    }

    #[test]
    fn layout_without_windows_is_the_plain_lattice() {
        assert_eq!(layout(&[], 20, 0.1).pins, sphere::points(20));
    }

    #[test]
    fn hover_waits_on_the_way_to_the_preview_and_follows_elsewhere() {
        let mut h: Hover<u8> = Hover::new();
        assert_eq!(h.update(Some(1), false, 0.0), Some(1));
        // On the way to the middle the cursor crosses window 2 and a gap.
        assert_eq!(h.update(None, true, 0.05), Some(1));
        assert_eq!(h.update(Some(2), true, 0.10), Some(1));
        assert_eq!(h.update(Some(2), true, 0.20), Some(1), "not rested long enough");
        assert_eq!(h.update(Some(1), true, 0.25), Some(1), "reached the preview");
        // Resting on window 2 inside the path takes it, after the dwell.
        assert_eq!(h.update(Some(2), true, 0.30), Some(1));
        assert_eq!(h.update(Some(2), true, 0.30 + RETARGET_DWELL), Some(2));
        // Outside any path the hover follows at once, and clears on nothing.
        assert_eq!(h.update(Some(3), false, 0.6), Some(3));
        assert_eq!(h.update(None, false, 0.7), None);
    }

    #[test]
    fn hull_and_inside() {
        let h = hull(&[[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0], [5.0, 5.0], [20.0, 5.0]]);
        assert_eq!(h.len(), 5);
        assert!(in_hull(&h, 5.0, 5.0, 0.0));
        assert!(in_hull(&h, 15.0, 5.0, 0.0), "the hull reaches out to (20, 5)");
        assert!(!in_hull(&h, 15.0, 9.0, 0.0));
        assert!(!in_hull(&h, -3.0, 5.0, 2.0));
        assert!(in_hull(&h, -3.0, 5.0, 4.0));
    }

    #[test]
    fn finer_grids_follow_the_bend_more_closely() {
        let rot = rotation([0.0, 1.0, 0.0], 0.7);
        let errs: Vec<f32> = [(4usize, 1usize), (8, 1), (8, 4), (12, 8)]
            .iter()
            .map(|&(c, r)| {
                let fine = grid(&patch(1.5), &rot, WRAP, (500.0, 500.0), 300.0, c * 4, r * 4);
                let coarse = grid(&patch(1.5), &rot, WRAP, (500.0, 500.0), 300.0, c, r);
                let t = tiles(&coarse, src(), MIN_FACING);
                // Compare against the fine grid's exact positions.
                let mut worst = 0f32;
                for sj in 0..=r * 4 {
                    for si in 0..=c * 4 {
                        let (u, v) = (si as f32 / (c * 4) as f32, sj as f32 / (r * 4) as f32);
                        let (i, j) = (((u * c as f32) as usize).min(c - 1), ((v * r as f32) as usize).min(r - 1));
                        let tt = &t[j * c + i];
                        let (lu, lv) = (u * c as f32 - i as f32, v * r as f32 - j as f32);
                        let (tx, ty) = (tt.dest.left as f32 + tt.dest.width() as f32 * lu, tt.dest.top as f32 + tt.dest.height() as f32 * lv);
                        let e = fine.at(si, sj);
                        worst = worst.max((e[0] - tx).hypot(e[1] - ty));
                    }
                }
                worst
            })
            .collect();
        for w in errs.windows(2) {
            assert!(w[1] <= w[0] + 0.5, "{errs:?}");
        }
        assert!(errs[3] < errs[0] / 2.0, "{errs:?}");
    }
}
