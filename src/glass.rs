//! Glossy "liquid glass" tiles for app icons, rendered in software.
//!
//! A tile is a rounded square of glass tinted by its icon's own color: a
//! vertical gradient, a glow rising from the bottom edge, the icon over a soft
//! shadow, a curved gloss across the top half, and a bright rim that fades from
//! top to bottom. Tiles are premultiplied BGRA, top-down. The glass body is
//! slightly see-through unless the tile is composited over a solid color.

/// Premultiplied BGRA pixels, top-down.
#[derive(Clone)]
pub struct Pixels {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
}

pub struct Style {
    pub scale: f32,
    /// Accent color for the running indicator, 0-1 RGB.
    pub accent: [f32; 3],
    /// Composite over this solid color (opaque output), or None to keep the
    /// glass translucent.
    pub under: Option<[f32; 3]>,
    /// Open windows: 0 none, 1 one, 2+ several (a longer bar).
    pub running: usize,
    /// Hovered or selected: a little brighter.
    pub hot: bool,
    /// Pinned and not running, or minimized: a little darker.
    pub dim: bool,
}

const GLASS_TOP: [f32; 3] = [0.25, 0.27, 0.32];
const GLASS_BOTTOM: [f32; 3] = [0.08, 0.09, 0.12];
/// Opacity of the glass body when it isn't composited over a solid color.
const BODY_ALPHA: f32 = 0.80;
const WHITE: [f32; 3] = [1.0, 1.0, 1.0];

/// Premultiplied color and alpha, 0-1.
#[derive(Clone, Copy)]
struct Rgba([f32; 3], f32);

impl Rgba {
    /// Paints `color` at opacity `a` over this.
    fn over(self, color: [f32; 3], a: f32) -> Rgba {
        Rgba(add(scale3(self.0, 1.0 - a), scale3(color, a)), self.1 + a * (1.0 - self.1))
    }
}

/// Renders a `w` x `h` tile.
pub fn tile(w: usize, h: usize, icon: Option<&Pixels>, style: &Style) -> Pixels {
    tile_rounded(w, h, icon, style, 0.24 * w.min(h) as f32)
}

/// Renders a `w` x `h` tile with corners of `radius` pixels.
pub fn tile_rounded(w: usize, h: usize, icon: Option<&Pixels>, style: &Style, radius: f32) -> Pixels {
    let s = style.scale;
    let (wf, hf) = (w as f32, h as f32);
    let (cx, cy) = (wf / 2.0, hf / 2.0);
    let trimmed = icon.map(trim);
    let icon = trimmed.as_ref();
    let tint = icon.map_or([0.45, 0.5, 0.6], tint_of);
    let body_alpha = if style.under.is_some() { 1.0 } else { BODY_ALPHA };

    // The icon, scaled and placed on a tile-sized layer, and its blurred shadow.
    let size = (wf.min(hf) * 0.52).round().max(1.0) as usize;
    let (ix, iy) = ((w.saturating_sub(size)) / 2, ((hf * 0.46 - size as f32 / 2.0).max(0.0)) as usize);
    let mut layer = vec![0f32; w * h * 4];
    if let Some(icon) = icon {
        let scaled = resize_area(icon, size, size);
        for y in 0..size.min(h.saturating_sub(iy)) {
            for x in 0..size.min(w.saturating_sub(ix)) {
                let (si, di) = ((y * size + x) * 4, ((iy + y) * w + ix + x) * 4);
                layer[di..di + 4].copy_from_slice(&scaled[si..si + 4]);
            }
        }
    }
    let shift = (size as f32 * 0.04).round() as usize;
    let mut shadow = vec![0f32; w * h];
    for y in shift..h {
        for x in 0..w {
            shadow[y * w + x] = layer[((y - shift) * w + x) * 4 + 3];
        }
    }
    let blur_r = ((size as f32 * 0.06).round() as usize).max(1);
    for _ in 0..2 {
        box_blur(&mut shadow, w, h, blur_r);
    }

    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let sd = sd_round_rect(px - cx, py - cy, cx - 0.5, cy - 0.5, radius);
            let cover = (0.5 - sd).clamp(0.0, 1.0);
            if cover <= 0.0 && style.under.is_none() {
                continue;
            }
            let i = y * w + x;
            let t = py / hf;

            // Tinted glass body.
            let top = mix(GLASS_TOP, tint, 0.30);
            let bottom = mix(GLASS_BOTTOM, tint, 0.16);
            let mut body = mix(top, bottom, t);
            // Light pooling at the bottom edge, in the icon's color.
            let (nx, ny) = ((px - cx) / (0.6 * wf), (py - 1.08 * hf) / (0.5 * hf));
            body = add(body, scale3(tint, 0.30 * (-(nx * nx + ny * ny) * 1.6).exp()));
            if style.dim {
                body = scale3(body, 0.72);
            }
            if style.hot {
                body = add(scale3(body, 1.12), [0.03; 3]);
            }
            let mut c = Rgba(scale3(body, body_alpha), body_alpha);

            // Icon shadow, then the icon (already premultiplied).
            c = c.over([0.0; 3], 0.45 * shadow[i]);
            let ia = layer[i * 4 + 3];
            let icon_rgb = [layer[i * 4 + 2], layer[i * 4 + 1], layer[i * 4]];
            c = Rgba(add(icon_rgb, scale3(c.0, 1.0 - ia)), ia + c.1 * (1.0 - ia));

            // Gloss: a highlight over the top half whose lower edge curves up
            // toward the sides.
            let edge_x = (px - cx) / cx;
            let gloss_bottom = hf * (0.50 - 0.12 * edge_x * edge_x);
            if py < gloss_bottom {
                let fade = ((gloss_bottom - py) / (1.5 * s)).clamp(0.0, 1.0);
                let mut a = lerp(0.24, 0.05, py / gloss_bottom) * fade;
                if style.hot {
                    a *= 1.35;
                }
                c = c.over(WHITE, a);
            }
            // A small specular streak near the top-left.
            let (sx, sy) = ((px - 0.30 * wf) / (0.17 * wf), (py - 0.15 * hf) / (0.05 * hf));
            c = c.over(WHITE, 0.22 * (-(sx * sx + sy * sy)).exp());

            // Rim light: bright along the top, fading down the sides.
            let inside = -sd;
            if inside >= 0.0 {
                let rim = (1.0 - inside / (1.3 * s)).clamp(0.0, 1.0);
                c = c.over(WHITE, rim * lerp(0.55, 0.10, t));
            }

            // Running indicator: an accent pill near the bottom, with a glow.
            if style.running > 0 {
                let half = s * if style.running > 1 { 9.0 } else { 4.5 };
                let (dx, dy) = ((px - cx).abs() - half, py - (hf - 6.0 * s));
                let pill = (dx.max(0.0).hypot(dy) - 1.5 * s).max(-1.0);
                let glow = (-(pill.max(0.0) / (3.5 * s)).powi(2)).exp() * 0.55;
                c = c.over(add(style.accent, [0.15; 3]), glow * 0.5);
                c = c.over(style.accent, (0.5 - pill).clamp(0.0, 1.0));
            }

            // Clip to the rounded shape, then optionally onto the solid color.
            let mut c = Rgba(scale3(c.0, cover), c.1 * cover);
            if let Some(under) = style.under {
                c = Rgba(add(c.0, scale3(under, 1.0 - c.1)), 1.0);
            }
            let o = i * 4;
            out[o] = to_u8(c.0[2]);
            out[o + 1] = to_u8(c.0[1]);
            out[o + 2] = to_u8(c.0[0]);
            out[o + 3] = to_u8(c.1);
        }
    }
    Pixels { w, h, data: out }
}

fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// The icon cropped to a square around its visible pixels, so icons the shell
/// delivers with wide transparent margins fill their tile like the rest.
fn trim(icon: &Pixels) -> Pixels {
    let (mut x0, mut y0, mut x1, mut y1) = (icon.w, icon.h, 0, 0);
    for y in 0..icon.h {
        for x in 0..icon.w {
            if icon.data[(y * icon.w + x) * 4 + 3] > 8 {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
            }
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return icon.clone();
    }
    // A square around the content with a small margin, kept inside the icon.
    let side = ((x1 - x0).max(y1 - y0) as f32 * 1.04).ceil() as usize;
    let side = side.min(icon.w.max(icon.h));
    let (cx, cy) = ((x0 + x1) / 2, (y0 + y1) / 2);
    let left = cx.saturating_sub(side / 2).min(icon.w.saturating_sub(side));
    let top = cy.saturating_sub(side / 2).min(icon.h.saturating_sub(side));
    let mut data = vec![0u8; side * side * 4];
    for y in 0..side.min(icon.h - top) {
        for x in 0..side.min(icon.w - left) {
            let (s, d) = (((top + y) * icon.w + left + x) * 4, (y * side + x) * 4);
            data[d..d + 4].copy_from_slice(&icon.data[s..s + 4]);
        }
    }
    Pixels { w: side, h: side, data }
}

/// A tile and successively halved copies, for drawing it at any size.
pub struct Mips(Vec<Pixels>);

impl Mips {
    pub fn new(base: Pixels) -> Mips {
        let mut levels = vec![base];
        while let Some(last) = levels.last().filter(|p| p.w >= 32 && p.h >= 32) {
            let (w, h) = (last.w / 2, last.h / 2);
            let half = resize_area(last, w, h);
            levels.push(Pixels { w, h, data: half.iter().map(|&v| to_u8(v)).collect() });
        }
        Mips(levels)
    }

    /// The smallest level at least `size` wide.
    fn level(&self, size: f32) -> &Pixels {
        self.0.iter().rev().find(|p| p.w as f32 >= size).unwrap_or(&self.0[0])
    }
}

/// Draws `mips` as a `size` x `size` square at (x, y) onto a premultiplied
/// BGRA canvas, with bilinear filtering, at `opacity` and with its color
/// scaled by `brightness`.
pub fn draw(
    canvas: &mut [u8],
    cw: usize,
    ch: usize,
    mips: &Mips,
    x: f32,
    y: f32,
    size: f32,
    opacity: f32,
    brightness: f32,
) {
    let src = mips.level(size);
    let k = src.w as f32 / size;
    let (x0, y0) = (x.floor().max(0.0) as usize, y.floor().max(0.0) as usize);
    let (x1, y1) = (((x + size).ceil() as usize).min(cw), ((y + size).ceil() as usize).min(ch));
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    // Every row samples the same columns: their source offsets and weights.
    let cols: Vec<(usize, usize, f32)> = (x0..x1)
        .map(|dx| {
            let sx = ((dx as f32 + 0.5 - x) * k - 0.5).clamp(0.0, (src.w - 1) as f32);
            let (sx0, fx) = (sx.floor() as usize, sx.fract());
            (sx0 * 4, (sx0 + 1).min(src.w - 1) * 4, fx)
        })
        .collect();
    let stride = src.w * 4;
    for dy in y0..y1 {
        let sy = ((dy as f32 + 0.5 - y) * k - 0.5).clamp(0.0, (src.h - 1) as f32);
        let (sy0, fy) = (sy.floor() as usize, sy.fract());
        let sy1 = (sy0 + 1).min(src.h - 1);
        let (row0, row1) = (&src.data[sy0 * stride..][..stride], &src.data[sy1 * stride..][..stride]);
        let line = &mut canvas[(dy * cw + x0) * 4..(dy * cw + x1) * 4];
        for (&(i0, i1, fx), out) in cols.iter().zip(line.chunks_exact_mut(4)) {
            let (a, b, c, d) = (&row0[i0..i0 + 4], &row0[i1..i1 + 4], &row1[i0..i0 + 4], &row1[i1..i1 + 4]);
            // Clear source all around: nothing to blend.
            if a[3] | b[3] | c[3] | d[3] == 0 {
                continue;
            }
            let mut p = [0f32; 4];
            for (ch, v) in p.iter_mut().enumerate() {
                let top = a[ch] as f32 * (1.0 - fx) + b[ch] as f32 * fx;
                let bottom = c[ch] as f32 * (1.0 - fx) + d[ch] as f32 * fx;
                *v = (top * (1.0 - fy) + bottom * fy) * opacity;
            }
            let alpha = p[3] / 255.0;
            if alpha <= 0.0 {
                continue;
            }
            for ch in 0..3 {
                out[ch] = round_u8(p[ch] * brightness + out[ch] as f32 * (1.0 - alpha));
            }
            out[3] = round_u8(p[3] + out[3] as f32 * (1.0 - alpha));
        }
    }
}

/// `v.round().min(255.0) as u8` for v >= 0, without the library call that
/// `round` costs on CPUs the default target doesn't assume SSE4.1 for.
#[inline]
fn round_u8(v: f32) -> u8 {
    ((v + 0.5) as u32).min(255) as u8
}

/// Draws a glowing accent ring around a rounded square at (x, y) of `size`.
pub fn draw_ring(canvas: &mut [u8], cw: usize, ch: usize, x: f32, y: f32, size: f32, scale: f32, color: [f32; 3]) {
    let pad = 8.0 * scale;
    let (x0, y0) = ((x - pad).floor().max(0.0) as usize, (y - pad).floor().max(0.0) as usize);
    let (x1, y1) = (((x + size + pad).ceil() as usize).min(cw), ((y + size + pad).ceil() as usize).min(ch));
    let (cx, cy, half) = (x + size / 2.0, y + size / 2.0, size / 2.0);
    for py in y0..y1 {
        for px in x0..x1 {
            let sd = sd_round_rect(px as f32 + 0.5 - cx, py as f32 + 0.5 - cy, half, half, 0.24 * size);
            let line = (1.0 - (sd - 1.5 * scale).abs() / (1.2 * scale)).clamp(0.0, 1.0);
            let glow = if sd > 0.0 { (-(sd / (5.0 * scale)).powi(2)).exp() * 0.45 } else { 0.0 };
            let a = line.max(glow);
            if a <= 0.0 {
                continue;
            }
            let o = (py * cw + px) * 4;
            let rgb = [color[2], color[1], color[0]];
            for c in 0..3 {
                canvas[o + c] = (rgb[c] * 255.0 * a + canvas[o + c] as f32 * (1.0 - a)).round() as u8;
            }
            canvas[o + 3] = (255.0 * a + canvas[o + 3] as f32 * (1.0 - a)).round() as u8;
        }
    }
}

/// The canvas area `draw_here` can touch for a tile at (x, y) of `size`.
/// The tests check the cue against it and the sphere's bitmap.
#[cfg(test)]
pub fn here_bounds(x: f32, y: f32, size: f32) -> (f32, f32, f32, f32) {
    // The mask's own padding, plus rounding of its size and place.
    let r = halo_reach(size.round()).ceil() + 2.5;
    (x - r, y - r, x + size + r, y + size + r)
}

/// How far the halo reaches past the tile's edge.
pub fn halo_reach(size: f32) -> f32 {
    (0.20 * size).max(5.0)
}

/// A halo's alpha (0-255) around a tile of integer `side`, `pad` pixels of
/// reach on each side: strongest at the tile's edge, easing out to nothing,
/// and starting a little inside the edge so the tile hides the seam.
struct HaloMask {
    side: usize,
    pad: usize,
    alpha: Vec<u8>,
}

fn halo_mask(side: usize) -> std::rc::Rc<HaloMask> {
    thread_local! {
        static MASKS: std::cell::RefCell<std::collections::HashMap<usize, std::rc::Rc<HaloMask>>> = Default::default();
    }
    MASKS.with_borrow_mut(|masks| {
        if masks.len() > 96 {
            masks.clear();
        }
        masks
            .entry(side)
            .or_insert_with(|| {
                let reach = halo_reach(side as f32);
                let pad = reach.ceil() as usize + 1;
                let n = side + 2 * pad;
                let (c, half, radius) = (n as f32 / 2.0, side as f32 / 2.0, 0.24 * side as f32);
                let mut alpha = vec![0u8; n * n];
                for y in 0..n {
                    for x in 0..n {
                        let sd = sd_round_rect(x as f32 + 0.5 - c, y as f32 + 0.5 - c, half, half, radius);
                        if sd <= -2.0 {
                            continue;
                        }
                        let q = (1.0 - sd.max(0.0) / reach).max(0.0);
                        alpha[y * n + x] = round_u8(255.0 * q * q * q);
                    }
                }
                std::rc::Rc::new(HaloMask { side, pad, alpha })
            })
            .clone()
    })
}

/// Draws the cue that a pin's app has a window on the current desktop: a
/// soft accent glow all around its tile at (x, y) of `size`. Draw it just
/// before the tile, so it lights the space around the tile and leaves the
/// icon alone. `t` runs from 0 to 1 while it fades in and rests at 1;
/// `opacity` and `brightness` follow the tile's depth, as in `draw`.
#[allow(clippy::too_many_arguments)]
pub fn draw_here(
    canvas: &mut [u8],
    cw: usize,
    ch: usize,
    x: f32,
    y: f32,
    size: f32,
    accent: [f32; 3],
    t: f32,
    opacity: f32,
    brightness: f32,
) {
    let t = t.clamp(0.0, 1.0);
    let grown = t * t * (3.0 - 2.0 * t);
    // Back tiles fade to 30%; the halo fades less, so it still finds them.
    let a = 0.70 * grown * opacity.sqrt();
    let m = halo_mask(size.round().max(1.0) as usize);
    let n = m.side + 2 * m.pad;
    let (ox, oy) = ((x + size / 2.0 - n as f32 / 2.0).round() as isize, (y + size / 2.0 - n as f32 / 2.0).round() as isize);
    let k = (a.clamp(0.0, 1.0) * 256.0) as u32;
    if k == 0 {
        return;
    }
    let col = [accent[2] * brightness, accent[1] * brightness, accent[0] * brightness].map(|v| (v.clamp(0.0, 1.0) * 255.0) as u32);
    let (sx0, sy0) = ((-ox).max(0) as usize, (-oy).max(0) as usize);
    let (sx1, sy1) = (((cw as isize - ox).max(0) as usize).min(n), ((ch as isize - oy).max(0) as usize).min(n));
    for sy in sy0..sy1 {
        let row = &m.alpha[sy * n..sy * n + n];
        let dy = (oy + sy as isize) as usize;
        for sx in sx0..sx1 {
            let ma = row[sx] as u32;
            if ma == 0 {
                continue;
            }
            // Alpha 0-255, then a source-over blend in integers.
            let a = (ma * k) >> 8;
            if a == 0 {
                continue;
            }
            let o = (dy * cw + (ox + sx as isize) as usize) * 4;
            let inv = 255 - a;
            for c in 0..3 {
                canvas[o + c] = ((col[c] * a + canvas[o + c] as u32 * inv + 127) / 255) as u8;
            }
            canvas[o + 3] = ((255 * a + canvas[o + 3] as u32 * inv + 127) / 255) as u8;
        }
    }
}

/// Paints `bgr` over the pixels of a tile drawn with corners of `radius`
/// that lie wholly outside it, for a color-keyed layer to leave out.
pub fn cut_corners(p: &mut Pixels, radius: f32, bgr: [u8; 3]) {
    let (cx, cy) = (p.w as f32 / 2.0, p.h as f32 / 2.0);
    for y in 0..p.h {
        for x in 0..p.w {
            if sd_round_rect(x as f32 + 0.5 - cx, y as f32 + 0.5 - cy, cx - 0.5, cy - 0.5, radius) >= 0.5 {
                let o = (y * p.w + x) * 4;
                p.data[o..o + 3].copy_from_slice(&bgr);
            }
        }
    }
}

/// Signed distance from a point (relative to the center) to a rounded
/// rectangle with half-size (hx, hy) and corner radius r. Negative inside.
fn sd_round_rect(x: f32, y: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let (qx, qy) = (x.abs() - hx + r, y.abs() - hy + r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

/// The icon's dominant color, brightened so dark icons still tint the glass.
/// Saturated pixels count more than gray ones.
fn tint_of(icon: &Pixels) -> [f32; 3] {
    let (mut sum, mut weight) = ([0f32; 3], 0f32);
    for p in icon.data.chunks_exact(4) {
        let a = p[3] as f32 / 255.0;
        if a < 0.05 {
            continue;
        }
        let rgb = [p[2] as f32 / 255.0 / a, p[1] as f32 / 255.0 / a, p[0] as f32 / 255.0 / a];
        let sat = rgb.iter().cloned().fold(0.0, f32::max) - rgb.iter().cloned().fold(1.0, f32::min);
        let wgt = a * (0.15 + sat * sat * 4.0);
        sum = add(sum, scale3(rgb, wgt));
        weight += wgt;
    }
    if weight <= 0.0 {
        return [0.45, 0.5, 0.6];
    }
    let avg = scale3(sum, 1.0 / weight);
    let peak = avg.iter().cloned().fold(0.0, f32::max).max(0.01);
    scale3(avg, 0.85 / peak)
}

/// Box-filter resize of premultiplied BGRA to 0-1 floats: each output pixel
/// averages the source area it covers, which keeps downscaled icons crisp.
pub fn resize_area(src: &Pixels, dw: usize, dh: usize) -> Vec<f32> {
    let mut out = vec![0f32; dw * dh * 4];
    let (fx, fy) = (src.w as f32 / dw as f32, src.h as f32 / dh as f32);
    for y in 0..dh {
        let (y0, y1) = (y as f32 * fy, (y + 1) as f32 * fy);
        for x in 0..dw {
            let (x0, x1) = (x as f32 * fx, (x + 1) as f32 * fx);
            let mut acc = [0f32; 4];
            let mut total = 0f32;
            let mut sy = y0.floor() as usize;
            while (sy as f32) < y1 && sy < src.h {
                let wy = (y1.min(sy as f32 + 1.0) - y0.max(sy as f32)).max(0.0);
                let mut sx = x0.floor() as usize;
                while (sx as f32) < x1 && sx < src.w {
                    let wx = (x1.min(sx as f32 + 1.0) - x0.max(sx as f32)).max(0.0);
                    let wgt = wx * wy;
                    let o = (sy * src.w + sx) * 4;
                    for k in 0..4 {
                        acc[k] += src.data[o + k] as f32 / 255.0 * wgt;
                    }
                    total += wgt;
                    sx += 1;
                }
                sy += 1;
            }
            let o = (y * dw + x) * 4;
            for k in 0..4 {
                out[o + k] = if total > 0.0 { acc[k] / total } else { 0.0 };
            }
        }
    }
    out
}

/// One horizontal and one vertical box-blur pass of radius `r`.
fn box_blur(buf: &mut [f32], w: usize, h: usize, r: usize) {
    let mut tmp = vec![0f32; buf.len()];
    let n = (2 * r + 1) as f32;
    for y in 0..h {
        for x in 0..w {
            let (a, b) = (x.saturating_sub(r), (x + r).min(w - 1));
            tmp[y * w + x] = buf[y * w + a..=y * w + b].iter().sum::<f32>() / n;
        }
    }
    for y in 0..h {
        for x in 0..w {
            let (a, b) = (y.saturating_sub(r), (y + r).min(h - 1));
            buf[y * w + x] = (a..=b).map(|yy| tmp[yy * w + x]).sum::<f32>() / n;
        }
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [lerp(a[0], b[0], t), lerp(a[1], b[1], t), lerp(a[2], b[2], t)]
}

fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scale3(a: [f32; 3], k: f32) -> [f32; 3] {
    [a[0] * k, a[1] * k, a[2] * k]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(under: Option<[f32; 3]>) -> Style {
        Style { scale: 1.0, accent: [0.0, 0.47, 0.84], under, running: 1, hot: false, dim: false }
    }

    fn solid_icon(rgb: [u8; 3]) -> Pixels {
        let mut data = Vec::new();
        for _ in 0..32 * 32 {
            data.extend([rgb[2], rgb[1], rgb[0], 255]);
        }
        Pixels { w: 32, h: 32, data }
    }

    #[test]
    fn opaque_tile_shows_the_backdrop_in_corners_and_the_icon_in_the_middle() {
        let px = tile(100, 100, Some(&solid_icon([200, 30, 30])), &style(Some([0.05, 0.05, 0.05])));
        assert_eq!(&px.data[0..4], &[13, 13, 13, 255]);
        let mid = (50 * 100 + 50) * 4;
        assert!(px.data[mid + 2] > 150 && px.data[mid + 1] < 80, "middle should be red: {:?}", &px.data[mid..mid + 4]);
    }

    #[test]
    fn translucent_tile_has_clear_corners_and_see_through_glass() {
        let px = tile(100, 100, Some(&solid_icon([200, 30, 30])), &style(None));
        assert_eq!(px.data[3], 0, "corner should be clear");
        let body = (80 * 100 + 12) * 4; // low on the left edge: glass, no icon
        assert!(px.data[body + 3] > 150 && px.data[body + 3] < 255, "glass alpha {}", px.data[body + 3]);
    }

    #[test]
    fn trim_crops_wide_margins() {
        let mut data = vec![0u8; 64 * 64 * 4];
        for y in 24..40 {
            for x in 24..40 {
                data[(y * 64 + x) * 4 + 3] = 255;
            }
        }
        let t = trim(&Pixels { w: 64, h: 64, data });
        assert!(t.w >= 16 && t.w <= 18, "{}", t.w);
    }

    #[test]
    fn tint_follows_the_icon() {
        let t = tint_of(&solid_icon([20, 40, 200]));
        assert!(t[2] > t[0] && t[2] > t[1]);
    }

    /// The original `draw`, kept to check the faster one paints the same pixels.
    #[allow(clippy::too_many_arguments)]
    fn draw_reference(
        canvas: &mut [u8],
        cw: usize,
        ch: usize,
        mips: &Mips,
        x: f32,
        y: f32,
        size: f32,
        opacity: f32,
        brightness: f32,
    ) {
        let src = mips.level(size);
        let k = src.w as f32 / size;
        let (x0, y0) = (x.floor().max(0.0) as usize, y.floor().max(0.0) as usize);
        let (x1, y1) = (((x + size).ceil() as usize).min(cw), ((y + size).ceil() as usize).min(ch));
        for dy in y0..y1 {
            let sy = ((dy as f32 + 0.5 - y) * k - 0.5).clamp(0.0, (src.h - 1) as f32);
            let (sy0, fy) = (sy.floor() as usize, sy.fract());
            let sy1 = (sy0 + 1).min(src.h - 1);
            for dx in x0..x1 {
                let sx = ((dx as f32 + 0.5 - x) * k - 0.5).clamp(0.0, (src.w - 1) as f32);
                let (sx0, fx) = (sx.floor() as usize, sx.fract());
                let sx1 = (sx0 + 1).min(src.w - 1);
                let at = |sx: usize, sy: usize, c: usize| src.data[(sy * src.w + sx) * 4 + c] as f32;
                let mut p = [0f32; 4];
                for (c, v) in p.iter_mut().enumerate() {
                    let top = at(sx0, sy0, c) * (1.0 - fx) + at(sx1, sy0, c) * fx;
                    let bottom = at(sx0, sy1, c) * (1.0 - fx) + at(sx1, sy1, c) * fx;
                    *v = (top * (1.0 - fy) + bottom * fy) * opacity;
                }
                let a = p[3] / 255.0;
                if a <= 0.0 {
                    continue;
                }
                let o = (dy * cw + dx) * 4;
                for c in 0..3 {
                    canvas[o + c] = (p[c] * brightness + canvas[o + c] as f32 * (1.0 - a)).round().min(255.0) as u8;
                }
                canvas[o + 3] = (p[3] + canvas[o + 3] as f32 * (1.0 - a)).round().min(255.0) as u8;
            }
        }
    }

    /// A few icon kinds: solid, a soft disc with clear margins, a gradient, none.
    fn bench_mips() -> Vec<Mips> {
        let disc = {
            let mut data = vec![0u8; 64 * 64 * 4];
            for y in 0..64 {
                for x in 0..64 {
                    let d = ((x as f32 - 31.5).hypot(y as f32 - 31.5) / 20.0).min(1.0);
                    let a = ((1.0 - d) * 4.0).min(1.0);
                    let o = (y * 64 + x) * 4;
                    data[o..o + 4].copy_from_slice(&[(40.0 * a) as u8, (160.0 * a) as u8, (230.0 * a) as u8, (255.0 * a) as u8]);
                }
            }
            Pixels { w: 64, h: 64, data }
        };
        let gradient = {
            let mut data = vec![0u8; 48 * 48 * 4];
            for (i, p) in data.chunks_exact_mut(4).enumerate() {
                let (x, y) = ((i % 48) as u8, (i / 48) as u8);
                p.copy_from_slice(&[x * 5, y * 5, 200, 255]);
            }
            Pixels { w: 48, h: 48, data }
        };
        let icons = [Some(solid_icon([200, 30, 30])), Some(disc), Some(gradient), None];
        icons.iter().map(|i| Mips::new(tile(176, 176, i.as_ref(), &style(None)))).collect()
    }

    /// One sphere frame: 40 icons spread over a sphere turned by `turn`,
    /// back to front, with depth-dependent size, opacity and brightness and
    /// fractional placement, like the launcher's.
    fn bench_scene(turn: f32, side: usize) -> Vec<(usize, f32, f32, f32, f32, f32)> {
        let n = 40;
        let (c, radius) = (side as f32 / 2.0, side as f32 * 0.36);
        let mut items: Vec<_> = (0..n)
            .map(|i| {
                let yy = 1.0 - 2.0 * (i as f32 + 0.5) / n as f32;
                let r = (1.0 - yy * yy).sqrt();
                let th = i as f32 * 2.399_963 + turn;
                let (xx, zz) = (r * th.cos(), r * th.sin());
                let f = 1.0 / (1.0 - 0.25 * zz);
                let size = 76.0 * f / 1.34 * if i == 7 { 1.12 } else { 1.0 };
                let depth = (zz + 1.0) / 2.0;
                (i % 4, c + xx * radius * f - size / 2.0, c + yy * radius * f - size / 2.0, size, zz, depth)
            })
            .collect();
        items.sort_by(|a, b| a.4.total_cmp(&b.4));
        items.into_iter().map(|(m, x, y, s, _, d)| (m, x, y, s, (0.30 + 0.70 * d), 0.55 + 0.45 * d)).collect()
    }

    fn render_scene(
        draw_fn: fn(&mut [u8], usize, usize, &Mips, f32, f32, f32, f32, f32),
        canvas: &mut [u8],
        side: usize,
        mips: &[Mips],
        scene: &[(usize, f32, f32, f32, f32, f32)],
    ) {
        canvas.fill(0);
        for &(m, x, y, s, op, br) in scene {
            draw_fn(canvas, side, side, &mips[m], x, y, s, op, br);
        }
    }

    #[test]
    fn draw_matches_the_reference_pixel_for_pixel() {
        let mips = bench_mips();
        let side = 400;
        let (mut a, mut b) = (vec![0u8; side * side * 4], vec![0u8; side * side * 4]);
        for f in 0..24 {
            let scene = bench_scene(f as f32 * 0.137, side);
            render_scene(draw, &mut a, side, &mips, &scene);
            render_scene(draw_reference, &mut b, side, &mips, &scene);
            assert!(a == b, "frame {f} differs");
        }
        // Clipped at every edge, tiny and huge, odd opacity.
        for &(x, y, s) in &[(-30.3, -12.7, 90.0), (350.6, 371.2, 120.5), (10.25, 200.75, 3.4), (-50.0, -50.0, 500.0)] {
            a.fill(7);
            b.fill(7);
            draw(&mut a, side, side, &mips[1], x, y, s, 0.63, 0.81);
            draw_reference(&mut b, side, side, &mips[1], x, y, s, 0.63, 0.81);
            assert!(a == b, "edge case {x},{y},{s} differs");
        }
    }

    /// Release-mode timing of a synthetic sphere frame, old against new draw:
    /// `cargo test --release bench_sphere_draw -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_sphere_draw() {
        let mips = bench_mips();
        let side = 760;
        let mut canvas = vec![0u8; side * side * 4];
        let scenes: Vec<_> = (0..60).map(|f| bench_scene(f as f32 * 0.0731, side)).collect();
        let time = |draw_fn: fn(&mut [u8], usize, usize, &Mips, f32, f32, f32, f32, f32), canvas: &mut [u8]| {
            let t = std::time::Instant::now();
            for scene in &scenes {
                render_scene(draw_fn, canvas, side, &mips, scene);
            }
            t.elapsed().as_secs_f64() * 1000.0 / scenes.len() as f64
        };
        for _ in 0..3 {
            time(draw_reference, &mut canvas);
            time(draw, &mut canvas);
        }
        let (mut old, mut new) = (Vec::new(), Vec::new());
        for _ in 0..25 {
            old.push(time(draw_reference, &mut canvas));
            new.push(time(draw, &mut canvas));
        }
        let stats = |v: &mut Vec<f64>| {
            v.sort_by(f64::total_cmp);
            (v[v.len() / 2], v[(v.len() * 95).div_ceil(100) - 1])
        };
        let ((om, op), (nm, np)) = (stats(&mut old), stats(&mut new));
        println!("sphere frame {side}x{side}, 40 icons: reference median {om:.3} ms p95 {op:.3} ms; draw median {nm:.3} ms p95 {np:.3} ms; {:.2}x", om / nm);
    }

    /// A sphere tile as the launcher makes it: detail sizes at 1/128 of the side.
    fn sphere_tile(px: usize, icon: &Pixels, running: usize) -> Mips {
        let style = Style {
            scale: px as f32 / 128.0,
            accent: [0.0, 0.47, 0.84],
            under: None,
            running,
            hot: false,
            dim: running == 0,
        };
        Mips::new(tile(px, px, Some(icon), &style))
    }

    #[test]
    fn here_cue_stays_in_its_bounds_and_rests() {
        let (side, size, (x, y)) = (220usize, 114.0f32, (40.3f32, 30.7f32));
        let base: Vec<u8> = [17u8, 14, 12, 255].iter().copied().cycle().take(side * side * 4).collect();
        let (bx0, by0, bx1, by1) = here_bounds(x, y, size);
        let mut rests = Vec::new();
        for t in [0.0, 0.1, 0.3, 0.5, 0.8, 1.0, 1.7] {
            let mut c = base.clone();
            draw_here(&mut c, side, side, x, y, size, [0.0, 0.47, 0.84], t, 1.0, 1.0);
            for (i, (a, b)) in c.chunks_exact(4).zip(base.chunks_exact(4)).enumerate() {
                if a != b {
                    let (px, py) = ((i % side) as f32 + 0.5, (i / side) as f32 + 0.5);
                    assert!(px >= bx0 && px <= bx1 && py >= by0 && py <= by1, "{t}: ({px}, {py})");
                }
            }
            if t == 0.0 {
                assert!(c == base, "nothing before it starts");
            }
            if t >= 1.0 {
                rests.push(c);
            }
        }
        assert!(rests[0] == rests[1], "it rests on one picture");
        assert!(rests[0] != base, "the resting cue shows");
        // Clipped at every canvas edge without panicking.
        for (x, y) in [(-60.0, 150.0), (180.0, -50.0), (200.0, 200.0)] {
            let mut c = base.clone();
            draw_here(&mut c, side, side, x, y, size, [0.0, 0.47, 0.84], 0.5, 1.0, 1.0);
        }
    }

    #[test]
    fn here_cue_leaves_the_tile_alone() {
        let mips = sphere_tile(152, &solid_icon([30, 160, 90]), 1);
        let (side, size, (x, y)) = (220usize, 114.0f32, (40.3f32, 30.7f32));
        let bg: Vec<u8> = [17u8, 14, 12, 255].iter().copied().cycle().take(side * side * 4).collect();
        let (mut plain, mut lit) = (bg.clone(), bg);
        draw(&mut plain, side, side, &mips, x, y, size, 1.0, 1.0);
        draw_here(&mut lit, side, side, x, y, size, [0.0, 0.47, 0.84], 1.0, 1.0, 1.0);
        draw(&mut lit, side, side, &mips, x, y, size, 1.0, 1.0);
        let (cx, cy, half) = (x + size / 2.0, y + size / 2.0, size / 2.0);
        let (mut around, mut n) = (0u32, 0u32);
        for py in 0..side {
            for px in 0..side {
                let sd = sd_round_rect(px as f32 + 0.5 - cx, py as f32 + 0.5 - cy, half, half, 0.24 * size);
                let o = (py * side + px) * 4;
                if sd < -3.0 {
                    assert_eq!(lit[o..o + 4], plain[o..o + 4], "inside the tile at ({px}, {py})");
                } else if sd > 1.0 && sd < 6.0 {
                    around += (lit[o] != plain[o]) as u32;
                    n += 1;
                }
            }
        }
        assert!(around * 10 > n * 9, "it glows all the way around: {around} of {n}");
    }

    /// Renders tiles plain, with the cue, hovered, and both, at the front,
    /// middle and back of a 40-pin sphere and at 200%, and prints what the cue
    /// adds around the tile, how much it changes the tile, how it shows under
    /// the hover ring, and its cost for 40 tiles:
    /// `HERE_SHEET=out.bmp cargo test --release here_cue_sheet -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn here_cue_sheet() {
        let accent = [0.0, 0.47, 0.84];
        let icons = [solid_icon([200, 30, 30]), solid_icon([30, 160, 90]), solid_icon([240, 240, 240])];
        // (label, size, opacity, brightness, ring scale), as the launcher draws them.
        let places = [
            ("front", 114.0f32, 1.0f32, 1.0f32, 1.0f32),
            ("middle", 90.0, 0.65, 0.78, 1.0),
            ("back", 68.0, 0.30, 0.55, 1.0),
            ("front 200%", 228.0, 1.0, 1.0, 2.0),
        ];
        let cell = 340usize;
        let (w, h) = (places.len() * 4 * cell, cell);
        let bg = [17u8, 14, 12, 255];
        let mut canvas: Vec<u8> = bg.iter().copied().cycle().take(w * h * 4).collect();
        let luma = |c: &[u8], o: usize| 0.0722 * c[o] as f32 + 0.7152 * c[o + 1] as f32 + 0.2126 * c[o + 2] as f32;
        for (pi, &(label, size, op, br, ring)) in places.iter().enumerate() {
            let px = ((size * 1.12 / 8.0).ceil() * 8.0) as usize;
            let mips = sphere_tile(px, &icons[pi % icons.len()], 1 + pi % 2);
            let draw_cell = |canvas: &mut Vec<u8>, col: usize, here: bool, hover: bool| -> (f32, f32, f32) {
                let s = if hover { size * 1.12 } else { size };
                let x = ((pi * 4 + col) * cell) as f32 + (cell as f32 - s) / 2.0;
                let y = (cell as f32 - s) / 2.0;
                if here {
                    draw_here(canvas, w, h, x, y, s, accent, 1.0, op, br);
                }
                draw(canvas, w, h, &mips, x, y, s, op, br);
                if hover {
                    draw_ring(canvas, w, h, x, y, s, ring, accent);
                }
                (x, y, s)
            };
            let mut plain = canvas.clone();
            for (col, here, hover) in [(0, false, false), (1, true, false), (2, false, true), (3, true, true)] {
                draw_cell(&mut canvas, col, here, hover);
            }
            let diff = |canvas: &[u8], plain: &[u8], (x, y, s): (f32, f32, f32)| {
                let (x0, y0, x1, y1) = here_bounds(x, y, s);
                let (mut around, mut over, mut all) = ((0.0, 0), (0.0, 0), (0.0, 0));
                for py in y0.max(0.0) as usize..(y1 as usize).min(h) {
                    for px in x0.max(0.0) as usize..(x1 as usize).min(w) {
                        let o = (py * w + px) * 4;
                        let d = luma(canvas, o) - luma(plain, o);
                        let sd = sd_round_rect(px as f32 + 0.5 - x - s / 2.0, py as f32 + 0.5 - y - s / 2.0, s / 2.0, s / 2.0, 0.24 * s);
                        if sd > 1.0 {
                            around = (around.0 + d, around.1 + 1);
                        } else if sd < -1.0 {
                            over = (over.0 + d.abs(), over.1 + 1);
                        }
                        all = (all.0 + d.abs(), all.1 + 1);
                    }
                }
                let avg = |(v, n): (f32, u32)| v / n.max(1) as f32;
                (avg(around), avg(over), avg(all))
            };
            let at = draw_cell(&mut plain, 1, false, false);
            let (around, over, _) = diff(&canvas, &plain, at);
            let at = draw_cell(&mut plain, 3, false, true);
            let (_, _, hovered) = diff(&canvas, &plain, at);
            println!("{label}: luma around +{around:.1}, over the tile {over:.1}, under the hover ring {hovered:.1}");
        }
        let mut c = vec![0u8; 760 * 760 * 4];
        let mut times = Vec::new();
        for _ in 0..15 {
            let start = std::time::Instant::now();
            for i in 0..40 {
                let (x, y) = ((i % 6) as f32 * 120.0, (i / 6) as f32 * 105.0);
                draw_here(&mut c, 760, 760, x, y, 114.0, accent, 1.0, 1.0, 1.0);
            }
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(f64::total_cmp);
        println!("40 cues: median {:.3} ms a frame", times[times.len() / 2]);
        if let Ok(path) = std::env::var("HERE_SHEET") {
            let mut file = Vec::new();
            file.extend(b"BM");
            file.extend(((54 + canvas.len()) as u32).to_le_bytes());
            file.extend([0u8; 4]);
            file.extend(54u32.to_le_bytes());
            file.extend(40u32.to_le_bytes());
            file.extend((w as i32).to_le_bytes());
            file.extend((-(h as i32)).to_le_bytes());
            file.extend(1u16.to_le_bytes());
            file.extend(32u16.to_le_bytes());
            file.extend([0u8; 24]);
            file.extend(&canvas);
            std::fs::write(&path, file).unwrap();
        }
    }

    /// Window cards beside a pinned icon, at a few corner radii, with stand-in
    /// window pictures (Windows draws the real live previews, rounded 8 px):
    /// `CARD_SHEET=out.bmp cargo test card_sheet -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn card_sheet() {
        let Ok(path) = std::env::var("CARD_SHEET") else { return };
        let (icon_px, card_h, card_aspect, pr) = (114usize, 150usize, 1.2f32, 8.0f32);
        let card_w = (card_h as f32 * card_aspect).round() as usize;
        let radii = [0.10f32, 0.14, 0.20, 0.24];
        let cell = 230usize;
        let (w, h) = (cell * 5, cell * radii.len());
        let bg = [17u8, 14, 12, 255];
        let mut canvas: Vec<u8> = bg.iter().copied().cycle().take(w * h * 4).collect();
        let style = Style { scale: 1.0, accent: [0.0, 0.47, 0.84], under: Some([0.047, 0.055, 0.067]), running: 0, hot: false, dim: true };
        let icon = solid_icon([30, 160, 90]);
        let put = |canvas: &mut Vec<u8>, p: &Pixels, x: usize, y: usize| {
            for row in 0..p.h {
                for col in 0..p.w {
                    let (s, d) = ((row * p.w + col) * 4, ((y + row) * w + x + col) * 4);
                    if p.data[s..s + 3] != [0xFF, 0x00, 0xFF] {
                        canvas[d..d + 4].copy_from_slice(&p.data[s..s + 4]);
                    }
                }
            }
        };
        // A stand-in window: title bar, sidebar and lines, with rounded corners.
        let window = |canvas: &mut Vec<u8>, x: f32, y: f32, ww: f32, wh: f32| {
            for py in y as usize..(y + wh) as usize {
                for px in x as usize..(x + ww) as usize {
                    let (lx, ly) = (px as f32 + 0.5 - x, py as f32 + 0.5 - y);
                    let cover = (0.5 - sd_round_rect(lx - ww / 2.0, ly - wh / 2.0, ww / 2.0, wh / 2.0, pr)).clamp(0.0, 1.0);
                    let c: [u8; 3] = if ly < 0.09 * wh {
                        [48, 44, 40]
                    } else if lx < 0.25 * ww {
                        [36, 33, 30]
                    } else if ((ly / wh * 14.0) as i32) % 2 == 0 && lx < 0.85 * ww {
                        [120, 120, 120]
                    } else {
                        [28, 26, 24]
                    };
                    let o = (py * w + px) * 4;
                    for k in 0..3 {
                        canvas[o + k] = (c[k] as f32 * cover + canvas[o + k] as f32 * (1.0 - cover)).round() as u8;
                    }
                }
            }
        };
        for (ri, &rf) in radii.iter().enumerate() {
            let y0 = ri * cell + (cell - card_h) / 2;
            // A pinned icon for reference.
            let tile_ = tile(icon_px, icon_px, Some(&icon), &Style { dim: false, ..style });
            put(&mut canvas, &tile_, (cell - icon_px) / 2, ri * cell + (cell - icon_px) / 2);
            let radius = rf * card_h as f32;
            for (k, aspect) in [Some(0.8f32), Some(1.7), Some(1.2), None].into_iter().enumerate() {
                let mut plate = tile_rounded(card_w, card_h, if aspect.is_none() { Some(&icon) } else { None }, &style, radius);
                cut_corners(&mut plate, radius, [0xFF, 0x00, 0xFF]);
                let x0 = (k + 1) * cell + (cell - card_w) / 2;
                put(&mut canvas, &plate, x0, y0);
                if let Some(a) = aspect {
                    let inset = (radius - pr).max(4.0);
                    let (rw, rh) = (card_w as f32 - 2.0 * inset, card_h as f32 - 2.0 * inset);
                    let (fw, fh) = if a > rw / rh { (rw, rw / a) } else { (rh * a, rh) };
                    window(&mut canvas, x0 as f32 + (card_w as f32 - fw) / 2.0, y0 as f32 + (card_h as f32 - fh) / 2.0, fw, fh);
                }
            }
            println!("row {ri}: card corner radius {rf} of the height ({radius:.0} px), preview inset {:.0} px", (radius - pr).max(4.0));
        }
        let mut file = Vec::new();
        file.extend(b"BM");
        file.extend(((54 + canvas.len()) as u32).to_le_bytes());
        file.extend([0u8; 4]);
        file.extend(54u32.to_le_bytes());
        file.extend(40u32.to_le_bytes());
        file.extend((w as i32).to_le_bytes());
        file.extend((-(h as i32)).to_le_bytes());
        file.extend(1u16.to_le_bytes());
        file.extend(32u16.to_le_bytes());
        file.extend([0u8; 24]);
        file.extend(&canvas);
        std::fs::write(&path, file).unwrap();
    }

    #[test]
    fn round_u8_matches_round() {
        // Every quarter step up past 255 (ties included), plus values just off them.
        for i in 0..1100 {
            let v = i as f32 / 4.0;
            for v in [v, f32::from_bits(v.to_bits().saturating_sub(1)), f32::from_bits(v.to_bits() + 1)] {
                assert_eq!(round_u8(v), v.round().min(255.0) as u8, "{v}");
            }
        }
    }

    #[test]
    fn mips_halve_down_to_small_sizes() {
        let m = Mips::new(tile(128, 128, None, &style(None)));
        assert_eq!(m.level(30.0).w, 32);
        assert_eq!(m.level(100.0).w, 128);
    }
}
