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
    let s = style.scale;
    let (wf, hf) = (w as f32, h as f32);
    let (cx, cy) = (wf / 2.0, hf / 2.0);
    let radius = 0.24 * wf.min(hf);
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

    #[test]
    fn mips_halve_down_to_small_sizes() {
        let m = Mips::new(tile(128, 128, None, &style(None)));
        assert_eq!(m.level(30.0).w, 32);
        assert_eq!(m.level(100.0).w, 128);
    }
}
