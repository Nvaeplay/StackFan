//! Window surfaces drawn in software, onto premultiplied BGRA canvases:
//!
//! - `draw_mesh`: a picture the launcher owns (a minimized window's glass
//!   tile) as a textured mesh over a surface grid, two triangles per cell,
//!   so it really bends and foreshortens.
//! - `draw_tiles`: what DWM shows for a live window's tiles, each one its own
//!   axis-aligned scaled piece of the source, for the offscreen comparison
//!   with the exact bend (`cargo test surface_sheet`). The launcher itself
//!   never has a live window's pixels: DWM draws those.

use crate::glass::{self, Pixels};
use crate::surface::Grid;
#[cfg(test)]
use crate::surface::Tile;

/// A picture and successively halved copies, for drawing it smaller without
/// shimmer.
pub struct Pyramid(Vec<Pixels>);

impl Pyramid {
    pub fn new(base: Pixels) -> Pyramid {
        let mut levels = vec![base];
        while let Some(last) = levels.last().filter(|p| p.w >= 2 && p.h >= 2 && p.w.max(p.h) > 16) {
            let (w, h) = (last.w / 2, last.h / 2);
            let data = glass::resize_area(last, w, h).iter().map(|&v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect();
            levels.push(Pixels { w, h, data });
        }
        Pyramid(levels)
    }

    pub fn size(&self) -> (usize, usize) {
        (self.0[0].w, self.0[0].h)
    }

    /// The level to sample when `shrink` source pixels land on one canvas
    /// pixel, and its size relative to the full picture.
    fn level(&self, shrink: f32) -> (&Pixels, f32) {
        let mut k = 0;
        while k + 1 < self.0.len() && shrink >= (2u32 << k) as f32 {
            k += 1;
        }
        (&self.0[k], 1.0 / (1u32 << k) as f32)
    }
}

/// Bilinear sample of `p` at (x, y) in its pixels, clamped to the box
/// [x0, x1) x [y0, y1) (pixel centers at +0.5): premultiplied, 0-255.
#[inline]
fn sample(p: &Pixels, x: f32, y: f32, (x0, y0, x1, y1): (f32, f32, f32, f32)) -> [f32; 4] {
    let x = (x - 0.5).clamp(x0, (x1 - 1.0).max(x0));
    let y = (y - 0.5).clamp(y0, (y1 - 1.0).max(y0));
    let (ix, iy) = (x as usize, y as usize);
    let (fx, fy) = (x - ix as f32, y - iy as f32);
    let ix1 = (ix + 1).min((x1 as usize).saturating_sub(1).max(ix)).min(p.w - 1);
    let iy1 = (iy + 1).min((y1 as usize).saturating_sub(1).max(iy)).min(p.h - 1);
    let (ix, iy) = (ix.min(p.w - 1), iy.min(p.h - 1));
    let at = |x: usize, y: usize| &p.data[(y * p.w + x) * 4..][..4];
    let (a, b, c, d) = (at(ix, iy), at(ix1, iy), at(ix, iy1), at(ix1, iy1));
    let mut out = [0f32; 4];
    for k in 0..4 {
        let top = a[k] as f32 + (b[k] as f32 - a[k] as f32) * fx;
        let bottom = c[k] as f32 + (d[k] as f32 - c[k] as f32) * fx;
        out[k] = top + (bottom - top) * fy;
    }
    out
}

#[inline]
fn over(out: &mut [u8], p: [f32; 4], opacity: f32, brightness: f32) {
    let a = p[3] * opacity / 255.0;
    if a <= 0.0 {
        return;
    }
    for k in 0..3 {
        out[k] = (p[k] * opacity * brightness + out[k] as f32 * (1.0 - a) + 0.5).min(255.0) as u8;
    }
    out[3] = (p[3] * opacity + out[3] as f32 * (1.0 - a) + 0.5).min(255.0) as u8;
}

/// Draws `pic` over grid `g` (canvas pixels), skipping cells that face away
/// more than `min_facing`, at `opacity` with color scaled by `brightness`.
#[allow(clippy::too_many_arguments)]
pub fn draw_mesh(canvas: &mut [u8], cw: usize, ch: usize, pic: &Pyramid, g: &Grid, min_facing: f32, opacity: f32, brightness: f32) {
    let (pw, ph) = pic.size();
    for j in 0..g.rows {
        for i in 0..g.cols {
            let corners = [(i, j), (i + 1, j), (i + 1, j + 1), (i, j + 1)];
            if corners.iter().any(|&(a, b)| g.facing[b * (g.cols + 1) + a] < min_facing) {
                continue;
            }
            let v = corners.map(|(a, b)| g.at(a, b));
            let uv = corners.map(|(a, b)| [pw as f32 * a as f32 / g.cols as f32, ph as f32 * b as f32 / g.rows as f32]);
            // How many source pixels land on a canvas pixel here.
            let quad = |p: &[[f32; 2]; 4]| {
                ((p[0][0] - p[2][0]) * (p[1][1] - p[3][1]) - (p[1][0] - p[3][0]) * (p[0][1] - p[2][1])).abs() / 2.0
            };
            let shrink = (quad(&uv) / quad(&v).max(1e-3)).sqrt();
            let (tex, k) = pic.level(shrink);
            let uv = uv.map(|p| [p[0] * k, p[1] * k]);
            let clamp = (0.0, 0.0, tex.w as f32, tex.h as f32);
            for (a, b, c) in [(0, 1, 2), (0, 2, 3)] {
                triangle(canvas, cw, ch, [v[a], v[b], v[c]], [uv[a], uv[b], uv[c]], tex, clamp, opacity, brightness);
            }
        }
    }
}

/// One textured triangle. A pixel on an edge shared by two triangles is drawn
/// by exactly one of them, so a translucent mesh shows no seams.
#[allow(clippy::too_many_arguments)]
fn triangle(
    canvas: &mut [u8],
    cw: usize,
    ch: usize,
    mut v: [[f32; 2]; 3],
    mut uv: [[f32; 2]; 3],
    tex: &Pixels,
    clamp: (f32, f32, f32, f32),
    opacity: f32,
    brightness: f32,
) {
    let edge = |a: [f32; 2], b: [f32; 2], p: [f32; 2]| (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
    let mut area = edge(v[0], v[1], v[2]);
    if area.abs() < 1e-4 {
        return;
    }
    if area < 0.0 {
        v.swap(1, 2);
        uv.swap(1, 2);
        area = -area;
    }
    // Which edges own the pixels exactly on them.
    let owns = |a: [f32; 2], b: [f32; 2]| {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        dy < 0.0 || (dy == 0.0 && dx > 0.0)
    };
    let edges = [(v[1], v[2]), (v[2], v[0]), (v[0], v[1])];
    let own = edges.map(|(a, b)| owns(a, b));
    let x0 = v.iter().map(|p| p[0]).fold(f32::MAX, f32::min).floor().max(0.0) as usize;
    let y0 = v.iter().map(|p| p[1]).fold(f32::MAX, f32::min).floor().max(0.0) as usize;
    let x1 = (v.iter().map(|p| p[0]).fold(f32::MIN, f32::max).ceil().max(0.0) as usize).min(cw);
    let y1 = (v.iter().map(|p| p[1]).fold(f32::MIN, f32::max).ceil().max(0.0) as usize).min(ch);
    for py in y0..y1 {
        for px in x0..x1 {
            let p = [px as f32 + 0.5, py as f32 + 0.5];
            let w = edges.map(|(a, b)| edge(a, b, p));
            if !(0..3).all(|k| w[k] > 0.0 || (w[k] == 0.0 && own[k])) {
                continue;
            }
            let (l0, l1, l2) = (w[0] / area, w[1] / area, w[2] / area);
            let (u, t) = (l0 * uv[0][0] + l1 * uv[1][0] + l2 * uv[2][0], l0 * uv[0][1] + l1 * uv[1][1] + l2 * uv[2][1]);
            let s = sample(tex, u, t, clamp);
            over(&mut canvas[(py * cw + px) * 4..][..4], s, opacity, brightness);
        }
    }
}

/// Draws `tiles` as DWM would: each shown tile scales its own source
/// rectangle (in `pic`'s pixels) into its destination, sampling only inside
/// that rectangle.
#[cfg(test)]
pub fn draw_tiles(canvas: &mut [u8], cw: usize, ch: usize, pic: &Pyramid, tiles: &[Tile], opacity: f32) {
    for t in tiles.iter().filter(|t| t.shown) {
        let (dw, dh) = (t.dest.width() as f32, t.dest.height() as f32);
        let (sw, sh) = (t.src.width() as f32, t.src.height() as f32);
        let shrink = (sw / dw.max(1.0)).min(sh / dh.max(1.0));
        let (tex, k) = pic.level(shrink);
        let clamp = (t.src.left as f32 * k, t.src.top as f32 * k, t.src.right as f32 * k, t.src.bottom as f32 * k);
        let (x0, y0) = (t.dest.left.max(0) as usize, t.dest.top.max(0) as usize);
        let (x1, y1) = ((t.dest.right.max(0) as usize).min(cw), (t.dest.bottom.max(0) as usize).min(ch));
        for py in y0..y1 {
            let v = t.src.top as f32 + (py as f32 + 0.5 - t.dest.top as f32) / dh * sh;
            for px in x0..x1 {
                let u = t.src.left as f32 + (px as f32 + 0.5 - t.dest.left as f32) / dw * sw;
                let s = sample(tex, u * k, v * k, clamp);
                over(&mut canvas[(py * cw + px) * 4..][..4], s, opacity, 1.0);
            }
        }
    }
}

/// A top-down 32-bit BMP of BGRA pixels.
#[cfg(test)]
pub fn bmp(w: usize, h: usize, px: &[u8]) -> Vec<u8> {
    let mut file = Vec::with_capacity(54 + px.len());
    file.extend(b"BM");
    file.extend(((54 + px.len()) as u32).to_le_bytes());
    file.extend([0u8; 4]);
    file.extend(54u32.to_le_bytes());
    file.extend(40u32.to_le_bytes());
    file.extend((w as i32).to_le_bytes());
    file.extend((-(h as i32)).to_le_bytes());
    file.extend(1u16.to_le_bytes());
    file.extend(32u16.to_le_bytes());
    file.extend([0u8; 24]);
    file.extend(px);
    file
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::{Rect, RectF};
    use crate::surface::{self, flat, tiles};

    fn checker(w: usize, h: usize) -> Pixels {
        let mut data = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let on = ((x / 8) + (y / 8)) % 2 == 0;
                let v = if on { 230 } else { 30 };
                data[(y * w + x) * 4..][..4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        Pixels { w, h, data }
    }

    #[test]
    fn a_flat_mesh_and_flat_tiles_draw_the_same_picture() {
        let pic = Pyramid::new(checker(128, 64));
        let r = RectF { x: 10.0, y: 10.0, w: 128.0, h: 64.0 };
        let (cw, ch) = (160, 90);
        let g = flat(r, 4, 2);
        let mut a = vec![0u8; cw * ch * 4];
        draw_mesh(&mut a, cw, ch, &pic, &g, 0.0, 1.0, 1.0);
        let mut b = vec![0u8; cw * ch * 4];
        let t = tiles(&g, Rect { left: 0, top: 0, right: 128, bottom: 64 }, 0.0);
        draw_tiles(&mut b, cw, ch, &pic, &t, 1.0);
        let diff = a.iter().zip(&b).filter(|(x, y)| x.abs_diff(**y) > 2).count();
        assert!(diff < 40, "{diff} bytes differ");
        // Every pixel inside is covered once: opaque, and nothing outside.
        for y in 0..ch {
            for x in 0..cw {
                let inside = r.contains(x as f32 + 0.5, y as f32 + 0.5);
                assert_eq!(a[(y * cw + x) * 4 + 3] == 255, inside, "({x}, {y})");
            }
        }
    }

    #[test]
    fn a_translucent_mesh_has_no_seams() {
        let pic = Pyramid::new(Pixels { w: 32, h: 32, data: vec![255; 32 * 32 * 4] });
        let g = surface::grid(
            &surface::Patch { home: [0.0, 0.0, 1.0], half: (0.4, 0.3) },
            &crate::sphere::rotation([0.0, 1.0, 0.0], 0.4),
            surface::PRONOUNCED,
            (100.0, 100.0),
            120.0,
            8,
            6,
        );
        let (cw, ch) = (200, 200);
        let mut c = vec![0u8; cw * ch * 4];
        draw_mesh(&mut c, cw, ch, &pic, &g, 0.0, 0.5, 1.0);
        // Half opacity everywhere it's drawn: a pixel drawn twice would be 191.
        assert!(c.chunks(4).all(|p| p[3] == 0 || p[3] == 128), "{:?}", c.chunks(4).map(|p| p[3]).max());
    }
}
