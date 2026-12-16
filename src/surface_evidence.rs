//! Offscreen evidence for the launcher's window surfaces. Everything here is
//! synthetic: made-up window pictures (a portrait chat, landscape code, a
//! photo, a numbered grid), drawn through the launcher's own layout, hover,
//! peel and tile code, and test-owned windows for the DWM costs. No real
//! window is captured or looked at.
//!
//! - `surface_sheet`: rest / mid-peel / flat / return pictures for both
//!   curvatures, as DWM tiles and as the exact bend, with measurements.
//!   `SURFACE_SHEET=<dir> cargo test --release surface_sheet -- --ignored --nocapture`
//! - `surface_grid_choice`: how closely each thumbnail grid follows the bend.
//! - `surface_cpu_cost`: the per-frame CPU cost of the geometry, against
//!   drawing live windows as a software mesh.
//! - `surface_dwm_cost`: registering, updating and unregistering DWM
//!   thumbnails of test-owned windows, at representative counts.

use super::tests::{live_surfaces, patch_middle};
use super::*;
use crate::surface_raster::{bmp, draw_mesh, draw_tiles};

/// A 3x5 digit font, one row of three bits per line.
const DIGITS: [[u8; 5]; 10] = [
    [7, 5, 5, 5, 7],
    [2, 6, 2, 2, 7],
    [7, 1, 7, 4, 7],
    [7, 1, 3, 1, 7],
    [5, 5, 7, 1, 1],
    [7, 4, 7, 1, 7],
    [7, 4, 7, 5, 7],
    [7, 1, 2, 2, 2],
    [7, 5, 7, 5, 7],
    [7, 5, 7, 1, 7],
];

struct Pic {
    w: usize,
    h: usize,
    data: Vec<u8>,
}

impl Pic {
    fn new(w: usize, h: usize, rgb: [u8; 3]) -> Pic {
        let px = [rgb[2], rgb[1], rgb[0], 255];
        Pic { w, h, data: px.iter().copied().cycle().take(w * h * 4).collect() }
    }

    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, rgb: [u8; 3]) {
        for yy in y.max(0)..(y + h).min(self.h as i32) {
            for xx in x.max(0)..(x + w).min(self.w as i32) {
                let o = (yy as usize * self.w + xx as usize) * 4;
                self.data[o..o + 4].copy_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
            }
        }
    }

    fn number(&mut self, n: u32, x: i32, y: i32, s: i32, rgb: [u8; 3]) {
        for (k, ch) in n.to_string().bytes().enumerate() {
            let glyph = DIGITS[(ch - b'0') as usize];
            for (row, bits) in glyph.iter().enumerate() {
                for col in 0..3 {
                    if bits >> (2 - col) & 1 == 1 {
                        self.rect(x + (k as i32 * 4 + col) * s, y + row as i32 * s, s, s, rgb);
                    }
                }
            }
        }
    }

    fn into_pixels(self) -> Pixels {
        Pixels { w: self.w, h: self.h, data: self.data }
    }
}

/// A cheap repeatable pseudo-random number in 0..1.
fn noise(k: u32) -> f32 {
    let mut x = k.wrapping_mul(0x9E37_79B9) ^ 0x85EB_CA6B;
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    (x & 0xFFFF) as f32 / 65535.0
}

/// A portrait chat: bubbles left and right, lines of "text", numbered.
fn chat() -> Pixels {
    let mut p = Pic::new(480, 860, [238, 240, 243]);
    p.rect(0, 0, 480, 64, [40, 44, 52]);
    p.rect(20, 22, 180, 20, [220, 224, 230]);
    for k in 0..9 {
        let y = 84 + k * 86;
        let mine = k % 2 == 1;
        let (x, bg, fg) = if mine { (170, [42, 120, 230], [235, 242, 255]) } else { (18, [255, 255, 255], [60, 64, 72]) };
        p.rect(x, y, 292, 72, bg);
        for line in 0..3 {
            let len = 120 + (noise((k * 3 + line) as u32) * 140.0) as i32;
            p.rect(x + 46, y + 12 + line * 18, len.min(232), 9, fg);
        }
        p.number(k as u32 + 1, x + 10, y + 14, 4, fg);
    }
    p.rect(0, 800, 480, 60, [225, 228, 233]);
    p.rect(16, 814, 380, 32, [255, 255, 255]);
    p.into_pixels()
}

/// Landscape code: a numbered gutter and colored tokens, indented.
fn code() -> Pixels {
    let mut p = Pic::new(1280, 800, [30, 32, 38]);
    p.rect(0, 0, 1280, 34, [44, 47, 56]);
    p.rect(0, 34, 70, 766, [24, 26, 30]);
    let colors = [[198, 120, 221], [97, 175, 239], [229, 192, 123], [152, 195, 121], [171, 178, 191], [224, 108, 117]];
    for line in 0..38u32 {
        let y = 44 + line as i32 * 20;
        p.number(line + 1, 14, y + 2, 2, [110, 116, 130]);
        let indent = [0, 1, 2, 2, 3, 2, 1, 2, 2, 1][(line % 10) as usize] * 32;
        let mut x = 84 + indent;
        for tok in 0..(2 + (noise(line) * 6.0) as u32) {
            let w = 24 + (noise(line * 31 + tok) * 110.0) as i32;
            p.rect(x, y + 4, w, 11, colors[((line + tok) % 6) as usize]);
            x += w + 10;
        }
    }
    p.into_pixels()
}

/// A photo: a sunset over mountains and a lake, all smooth gradients.
fn media() -> Pixels {
    let (w, h) = (1280usize, 720usize);
    let mut p = Pic::new(w, h, [0, 0, 0]);
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
            let mut c = if fy < 0.62 {
                let t = fy / 0.62;
                [255.0 - 120.0 * t, 140.0 - 80.0 * t + 40.0 * (1.0 - t), 90.0 + 80.0 * t]
            } else {
                let t = (fy - 0.62) / 0.38;
                [90.0 - 50.0 * t, 70.0 - 30.0 * t, 120.0 - 40.0 * t]
            };
            let sun = ((fx - 0.68) * w as f32).hypot((fy - 0.38) * h as f32);
            if sun < 80.0 {
                c = [255.0, 235.0, 170.0];
            } else if sun < 160.0 {
                let k = 1.0 - (sun - 80.0) / 80.0;
                c = [c[0] + (255.0 - c[0]) * k * 0.5, c[1] + (220.0 - c[1]) * k * 0.5, c[2] + (150.0 - c[2]) * k * 0.4];
            }
            let ridge = 0.62 - 0.22 * (1.0 - ((fx - 0.3) * 3.2).abs()).max(0.0) - 0.14 * (1.0 - ((fx - 0.82) * 4.0).abs()).max(0.0);
            if fy > ridge && fy < 0.62 {
                c = [40.0 + 30.0 * fx, 36.0, 60.0];
            }
            let o = (y * w + x) * 4;
            p.data[o..o + 4].copy_from_slice(&[c[2] as u8, c[1] as u8, c[0] as u8, 255]);
        }
    }
    p.into_pixels()
}

/// A numbered grid: columns by hue, rows by brightness, each cell numbered,
/// so a swapped, mirrored or doubled column shows at once.
fn grid() -> Pixels {
    let mut p = Pic::new(1000, 1000, [0, 0, 0]);
    for r in 0..10 {
        for c in 0..10 {
            let hue = c as f32 / 9.0;
            let v = 0.45 + 0.55 * (1.0 - r as f32 / 9.0);
            let rgb = [(255.0 * (1.0 - hue) * v) as u8, (255.0 * (0.5 - (hue - 0.5).abs()) * 1.6 * v) as u8, (255.0 * hue * v) as u8];
            p.rect(c * 100 + 2, r * 100 + 2, 96, 96, rgb);
            p.number((r * 10 + c) as u32, c * 100 + 10, r * 100 + 10, 6, [255, 255, 255]);
            // A notch in each cell's top-right corner: points the way round.
            p.rect(c * 100 + 78, r * 100 + 4, 18, 8, [0, 0, 0]);
        }
    }
    p.into_pixels()
}

const NAMES: [&str; 4] = ["chat", "code", "media", "grid"];

fn fixtures() -> Vec<Pixels> {
    vec![chat(), code(), media(), grid()]
}

/// Glossy synthetic pinned icons, as in `sphere_sheet`.
fn give_icons(l: &mut Launcher) {
    let px = tile_px(l.icon_px(l.full_radius));
    for (n, ic) in l.icons.iter_mut().enumerate() {
        let hue = n as f32 * 0.61;
        let c = [(hue.sin() * 0.5 + 0.5) * 255.0, ((hue + 2.1).sin() * 0.5 + 0.5) * 255.0, ((hue + 4.2).sin() * 0.5 + 0.5) * 255.0];
        let mut data = vec![0u8; 128 * 128 * 4];
        for y in 0..128 {
            for x in 0..128 {
                let a = (50.0 - (x as f32 - 63.5).hypot(y as f32 - 63.5)).clamp(0.0, 1.0);
                data[(y * 128 + x) * 4..][..4].copy_from_slice(&[(c[2] * a) as u8, (c[1] * a) as u8, (c[0] * a) as u8, (255.0 * a) as u8]);
            }
        }
        let style = glass::Style { scale: px as f32 / 128.0, accent: [0.0, 0.47, 0.84], under: None, running: 0, hot: false, dim: false };
        ic.mips = Rc::new(Mips::new(glass::tile(px, px, Some(&Pixels { w: 128, h: 128, data }), &style)));
    }
}

/// A launcher on a 1600x1000 monitor with six windows showing the fixtures
/// (two of them twice), 12 pinned icons, bent by `wrap`.
fn scene_launcher(wrap: f32, pics: &[Pixels]) -> Launcher {
    let order = [0usize, 1, 2, 3, 1, 0];
    let aspects: Vec<f32> = order.iter().map(|&k| pics[k].w as f32 / pics[k].h as f32).collect();
    let mut l = live_surfaces((1600, 1000), 1.0, 12, order.len(), &aspects);
    l.wrap = wrap;
    for (c, &k) in l.windows.iter_mut().zip(&order) {
        c.src = RECT { left: 0, top: 0, right: pics[k].w as i32, bottom: pics[k].h as i32 };
    }
    give_icons(&mut l);
    l.shape_surfaces();
    l
}

/// Which fixture window `i` of `scene_launcher` shows.
fn shows(i: usize) -> usize {
    [0usize, 1, 2, 3, 1, 0][i]
}

/// Turns the sphere so window `i` faces the viewer `yaw` radians to the right.
fn face(l: &mut Launcher, i: usize, yaw: f32) {
    let p = sphere::apply(&l.rot, l.windows[i].patch.home);
    l.rot = sphere::mul(&sphere::rotation([0.0, 1.0, 0.0], yaw), &sphere::mul(&sphere::toward_front(p, 1.0), &l.rot));
    l.place_icons();
    l.shape_surfaces();
}

/// What the screen shows: backdrop, the sphere layer, then the live patches
/// in their hosts' stacking (resting ones, then raised, last on top). Live
/// patches are drawn as DWM draws their tiles, or as the exact bend
/// (`exact`); a flat one as its sharp thumbnail unless `force_tiles`.
fn scene(l: &Launcher, pics: &[Pyramid], exact: bool, force_tiles: bool) -> (usize, usize, Vec<u8>) {
    let (w, h) = (l.size.0 as usize, l.size.1 as usize);
    let mut canvas: Vec<u8> = [20u8, 16, 14, 255].iter().copied().cycle().take(w * h * 4).collect();
    let b = l.sphere_box;
    let (bw, bh) = (b.width() as usize, b.height() as usize);
    let mut layer = vec![0u8; bw * bh * 4];
    l.paint_sphere(&mut layer, bw, bh);
    for y in 0..bh {
        for x in 0..bw {
            let (cx, cy) = (x as i32 + b.left, y as i32 + b.top);
            if cx < 0 || cy < 0 || cx >= w as i32 || cy >= h as i32 {
                continue;
            }
            let s = &layer[(y * bw + x) * 4..][..4];
            let a = s[3] as f32 / 255.0;
            let o = (cy as usize * w + cx as usize) * 4;
            for k in 0..3 {
                canvas[o + k] = (s[k] as f32 + canvas[o + k] as f32 * (1.0 - a)).min(255.0) as u8;
            }
        }
    }
    let mut order: Vec<usize> = (0..l.windows.len()).filter(|i| !l.raised.contains(i)).collect();
    order.extend(l.raised.iter().copied());
    for i in order {
        let c = &l.windows[i];
        if !c.visible || !c.live() {
            continue;
        }
        let pic = &pics[shows(i)];
        if c.focus.pos >= FLAT_HANDOFF && !force_tiles {
            let (pw, ph) = pic.size();
            let sharp = Tile { src: Rect { left: 0, top: 0, right: pw as i32, bottom: ph as i32 }, dest: l.flat(i).to_rect(), shown: true };
            draw_tiles(&mut canvas, w, h, pic, &[sharp], 1.0);
        } else if exact {
            draw_mesh(&mut canvas, w, h, pic, &fine(l, i), surface::MIN_FACING, 1.0, 1.0);
        } else {
            draw_tiles(&mut canvas, w, h, pic, &c.cells, 1.0);
        }
    }
    (w, h, canvas)
}

/// Window `i`'s patch as drawn, six times finer each way than its tiles:
/// the exact bend, to compare them with.
fn fine(l: &Launcher, i: usize) -> Grid {
    let c = &l.windows[i];
    let (cols, rows) = (surface::COLS * 6, surface::ROWS * 6);
    let rest = surface::grid(&c.patch, &l.rot, l.wrap, l.center, l.sphere_radius() * (0.6 + 0.4 * l.fade), cols, rows);
    surface::peel(&rest, l.flat(i), c.focus.pos.clamp(0.0, 1.0))
}

fn crop(src: &(usize, usize, Vec<u8>), r: Rect) -> (usize, usize, Vec<u8>) {
    let (w, h, px) = src;
    let (cw, ch) = (r.width().max(1) as usize, r.height().max(1) as usize);
    let mut out = vec![0u8; cw * ch * 4];
    for y in 0..ch {
        for x in 0..cw {
            let (sx, sy) = (x as i32 + r.left, y as i32 + r.top);
            if sx >= 0 && sy >= 0 && (sx as usize) < *w && (sy as usize) < *h {
                let o = (sy as usize * w + sx as usize) * 4;
                out[(y * cw + x) * 4..][..4].copy_from_slice(&px[o..o + 4]);
            }
        }
    }
    (cw, ch, out)
}

fn half(src: &(usize, usize, Vec<u8>)) -> (usize, usize, Vec<u8>) {
    let (w, h, px) = src;
    let p = Pixels { w: *w, h: *h, data: px.clone() };
    let (hw, hh) = (w / 2, h / 2);
    (hw, hh, glass::resize_area(&p, hw, hh).iter().map(|&v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect())
}

/// Panels in a grid, `cols` across, on a dark gray.
fn sheet(panels: &[(usize, usize, Vec<u8>)], cols: usize) -> (usize, usize, Vec<u8>) {
    let gap = 12;
    let (pw, ph) = (panels.iter().map(|p| p.0).max().unwrap(), panels.iter().map(|p| p.1).max().unwrap());
    let rows = panels.len().div_ceil(cols);
    let (w, h) = (cols * (pw + gap) + gap, rows * (ph + gap) + gap);
    let mut out: Vec<u8> = [48u8, 48, 48, 255].iter().copied().cycle().take(w * h * 4).collect();
    for (n, (cw, ch, px)) in panels.iter().enumerate() {
        let (x0, y0) = (gap + (n % cols) * (pw + gap), gap + (n / cols) * (ph + gap));
        for y in 0..*ch {
            out[((y0 + y) * w + x0) * 4..((y0 + y) * w + x0 + cw) * 4].copy_from_slice(&px[y * cw * 4..(y + 1) * cw * 4]);
        }
    }
    (w, h, out)
}

/// Mean absolute difference per channel (0-255) inside `r`.
fn mae(a: &(usize, usize, Vec<u8>), b: &(usize, usize, Vec<u8>), r: Rect) -> f32 {
    let w = a.0;
    let (mut sum, mut n) = (0f64, 0usize);
    for y in r.top.max(0)..r.bottom.min(a.1 as i32) {
        for x in r.left.max(0)..r.right.min(w as i32) {
            let o = (y as usize * w + x as usize) * 4;
            for k in 0..3 {
                sum += (a.2[o + k] as f64 - b.2[o + k] as f64).abs();
            }
            n += 3;
        }
    }
    (sum / n.max(1) as f64) as f32
}

/// Steps `l` for `secs` at 120 frames a second with the cursor at `at`;
/// stops early (returning true) once `until` holds.
fn step(l: &mut Launcher, t: &mut Instant, at: (i32, i32), secs: f32, until: impl Fn(&Launcher) -> bool) -> bool {
    let dt = 1.0 / 120.0;
    for _ in 0..(secs / dt).round() as usize {
        *t += std::time::Duration::from_secs_f32(dt);
        l.advance(dt, at, *t);
        if until(l) {
            return true;
        }
    }
    false
}

/// The rest / mid-peel / flat / return states of window `i`, starting
/// `yaw` to the right of the middle: each a launcher at that moment.
fn states(wrap: f32, pics: &[Pixels], i: usize, yaw: f32) -> (Vec<Launcher>, f32) {
    let mut l = scene_launcher(wrap, pics);
    face(&mut l, i, yaw);
    let mut t = Instant::now();
    let at = patch_middle(&l, i);
    let rest = snapshot(&l, wrap, pics);
    // Stays put through the focus delay, then peels.
    step(&mut l, &mut t, at, 1.0, |l| l.windows[i].focus.pos >= 0.5);
    let mid = snapshot(&l, wrap, pics);
    let started = t;
    step(&mut l, &mut t, at, 2.0, |l| l.windows[i].focus.pos >= FLAT_HANDOFF);
    let to_flat = (t - started).as_secs_f32();
    step(&mut l, &mut t, at, 0.3, |_| false);
    let flat = snapshot(&l, wrap, pics);
    step(&mut l, &mut t, (2, 2), 2.0, |l| l.windows[i].focus.pos <= 0.4);
    let back = snapshot(&l, wrap, pics);
    (vec![rest, mid, flat, back], to_flat)
}

/// A copy of the parts of `l` that `scene` reads.
fn snapshot(l: &Launcher, wrap: f32, pics: &[Pixels]) -> Launcher {
    let mut s = scene_launcher(wrap, pics);
    s.rot = l.rot;
    s.radius = l.radius;
    s.recede = l.recede;
    s.raised = l.raised.clone();
    s.hovered = l.hovered;
    for (a, b) in s.windows.iter_mut().zip(&l.windows) {
        (a.focus, a.patch, a.focus_thumb) = (b.focus, b.patch, 1);
    }
    s.place_icons();
    s.shape_surfaces();
    s
}

#[test]
#[ignore]
fn surface_sheet() {
    let dir = std::env::var("SURFACE_SHEET").ok();
    let pics = fixtures();
    let pyramids: Vec<Pyramid> = pics.iter().map(|p| Pyramid::new(p.clone())).collect();
    println!("fixture  wrap        state   tile err mean/max px  stair px  tiles vs exact (MAE)  handoff MAE  to flat");
    for (k, name) in NAMES.iter().enumerate() {
        let i = (0..6).find(|&i| shows(i) == k).unwrap();
        let mut panels = Vec::new();
        let mut details = Vec::new();
        for (wrap, wname) in [(surface::PRONOUNCED, "pronounced"), (surface::GENTLE, "gentle")] {
            let (st, to_flat) = states(wrap, &pics, i, 0.6);
            let mut tiles_row = Vec::new();
            let mut exact_row = Vec::new();
            for (s, sname) in st.iter().zip(["rest", "mid", "flat", "return"]) {
                let a = scene(s, &pyramids, false, false);
                let b = scene(s, &pyramids, true, false);
                let c = &s.windows[i];
                let area = surface::tiles_bounds(&c.cells).unwrap_or_default();
                let (mean, worst) = surface::tile_error(&fine(s, i), &c.cells, surface::COLS, surface::ROWS);
                let handoff = if sname == "flat" {
                    let tiled = scene(s, &pyramids, false, true);
                    format!("{:>11.2}", mae(&a, &tiled, s.flat(i).to_rect()))
                } else {
                    format!("{:>11}", "-")
                };
                println!(
                    "{name:7}  {wname:10}  {sname:6}  {mean:>10.2} / {worst:<8.2}  {:>8}  {:>20.2}  {handoff}  {}",
                    surface::stair(&c.cells, surface::COLS),
                    mae(&a, &b, area),
                    if sname == "flat" { format!("{:.0} ms", to_flat * 1000.0) } else { String::new() }
                );
                let view = Rect { left: 150, top: 70, right: 1450, bottom: 930 };
                tiles_row.push(half(&crop(&a, view)));
                exact_row.push(half(&crop(&b, view)));
                if sname == "rest" {
                    let r = inflate(area, 16, 16);
                    details.push(crop(&a, r));
                    details.push(crop(&b, r));
                }
            }
            panels.extend(tiles_row);
            panels.extend(exact_row);
        }
        if let Some(dir) = &dir {
            let (w, h, px) = sheet(&panels, 4);
            std::fs::write(format!("{dir}/surface-{name}.bmp"), bmp(w, h, &px)).unwrap();
            let (w, h, px) = sheet(&details, 4);
            std::fs::write(format!("{dir}/surface-{name}-detail.bmp"), bmp(w, h, &px)).unwrap();
        }
    }
    // Round the rim: mirrored or swapped columns, and what's left showing.
    for (wrap, wname) in [(surface::PRONOUNCED, "pronounced"), (surface::GENTLE, "gentle")] {
        let mut l = scene_launcher(wrap, &pics);
        let (mut bad, mut frames, mut partial) = (0, 0, 0);
        for step in -60..=60 {
            face(&mut l, 3, step as f32 * 0.025);
            let row: Vec<&Tile> = l.windows[3].cells.iter().take(surface::COLS).filter(|t| t.shown).collect();
            frames += 1;
            if row.len() < surface::COLS && !row.is_empty() {
                partial += 1;
            }
            if row.windows(2).any(|w| w[1].dest.left < w[0].dest.right || w[1].src.left <= w[0].src.left) {
                bad += 1;
            }
        }
        println!("rim sweep {wname}: {frames} turns from -86 to +86 degrees, {bad} with mirrored or swapped columns, {partial} clipped at the rim");
    }
}

#[test]
#[ignore]
fn surface_grid_choice() {
    println!("wrap  grid    thumbs  front: mean/max px   35 deg: mean/max px   60 deg: mean/max px");
    let p = Patch { home: [0.0, 0.0, 1.0], half: (0.37, 0.37 / 1.6) };
    let src = Rect { left: 0, top: 0, right: 1280, bottom: 800 };
    for wrap in [surface::GENTLE, surface::PRONOUNCED] {
        for (c, r) in [(1, 1), (4, 1), (8, 1), (4, 2), (6, 3), (8, 4), (12, 6)] {
            let mut cells = Vec::new();
            for deg in [0.0f32, 35.0, 60.0] {
                let rot = sphere::rotation([0.0, 1.0, 0.0], deg.to_radians());
                let g = surface::grid(&p, &rot, wrap, (800.0, 500.0), 470.0, c, r);
                // Exact positions from a fine grid over the same patch.
                let fine = surface::grid(&p, &rot, wrap, (800.0, 500.0), 470.0, c * 8, r * 8);
                let t = surface::tiles(&g, src, surface::MIN_FACING);
                let (mut sum, mut worst, mut n) = (0f32, 0f32, 0);
                for sj in 0..=r * 8 {
                    for si in 0..=c * 8 {
                        let (u, v) = (si as f32 / (c * 8) as f32, sj as f32 / (r * 8) as f32);
                        let (i, j) = (((u * c as f32) as usize).min(c - 1), ((v * r as f32) as usize).min(r - 1));
                        let tt = &t[j * c + i];
                        if !tt.shown {
                            continue;
                        }
                        let (lu, lv) = (u * c as f32 - i as f32, v * r as f32 - j as f32);
                        let (tx, ty) = (tt.dest.left as f32 + tt.dest.width() as f32 * lu, tt.dest.top as f32 + tt.dest.height() as f32 * lv);
                        let e = fine.at(si, sj);
                        let d = (e[0] - tx).hypot(e[1] - ty);
                        (sum, worst, n) = (sum + d, worst.max(d), n + 1);
                    }
                }
                cells.push(format!("{:>7.2} / {:<8.2}", sum / n.max(1) as f32, worst));
            }
            println!("{wrap:.1}   {c:>2}x{r:<2}  {:>6}  {}", c * r, cells.join("    "));
        }
    }
}

#[test]
#[ignore]
fn surface_cpu_cost() {
    let pics = fixtures();
    let pyramids: Vec<Pyramid> = pics.iter().map(|p| Pyramid::new(p.clone())).collect();
    for n in [6usize, 12, 24] {
        let aspects: Vec<f32> = (0..n).map(|k| pics[k % 4].w as f32 / pics[k % 4].h as f32).collect();
        let mut l = live_surfaces((2560, 1440), 1.0, 24, n, &aspects);
        let frames = 600;
        let start = Instant::now();
        let mut shown = 0usize;
        for f in 0..frames {
            l.rot = sphere::drag(&l.rot, 0.6, 0.0, l.radius.pos);
            l.shape_surfaces();
            if f == 0 {
                shown = l.windows.iter().map(|c| c.cells.iter().filter(|t| t.shown).count()).sum();
            }
        }
        let geometry = start.elapsed().as_secs_f64() * 1e6 / frames as f64;
        // The other way: if the launcher had every window's pixels, drawing
        // the shown patches as a mesh in software, every frame of a spin.
        let (w, h) = (l.size.0 as usize, l.size.1 as usize);
        let mut canvas = vec![0u8; w * h * 4];
        let start = Instant::now();
        let mesh_frames = 20;
        for _ in 0..mesh_frames {
            canvas.fill(0);
            for (i, c) in l.windows.iter().enumerate() {
                if c.cells.iter().any(|t| t.shown) {
                    draw_mesh(&mut canvas, w, h, &pyramids[i % 4], &c.grid, surface::MIN_FACING, 1.0, 1.0);
                }
            }
        }
        let mesh = start.elapsed().as_secs_f64() * 1e3 / mesh_frames as f64;
        println!(
            "{n:>2} windows: {} thumbnails registered, {shown} showing; geometry {geometry:.0} us/frame; \
             software mesh of the shown patches {mesh:.1} ms/frame (pixels not included)",
            n * surface::COLS * surface::ROWS
        );
    }
}

/// DWM costs with test-owned windows only: `n` small source windows painted
/// a flat color by Windows, parked off every monitor, each shown through a
/// grid of thumbnails in an off-monitor host. Measures registering, a spin's
/// worth of per-frame updates (every shown tile changes) with the host moves,
/// and unregistering. Says nothing about the GPU's compositing cost.
#[test]
#[ignore]
fn surface_dwm_cost() {
    use windows_sys::Win32::Graphics::Gdi::GetStockObject;
    use windows_sys::Win32::Graphics::Gdi::WHITE_BRUSH;
    use windows_sys::Win32::UI::WindowsAndMessaging::{WS_EX_TOOLWINDOW as TOOL, WS_EX_NOACTIVATE as NOACT};
    let hinst = unsafe { GetModuleHandleW(null()) };
    let class = win::register_class(hinst, "StackFanSurfaceBenchSource", Some(preview_proc), unsafe {
        GetStockObject(WHITE_BRUSH) as _
    });
    unsafe {
        let owner = CreateWindowExW(TOOL | NOACT, class.as_ptr(), null(), WS_POPUP, -30000, -30000, 10, 10, null_mut(), null_mut(), hinst, null());
        let _ = wide(PREVIEW_CLASS);
        win::register_class(hinst, PREVIEW_CLASS, Some(preview_proc), null_mut());
        for (n, (cols, rows)) in [(6usize, (6usize, 3usize)), (12, (6, 3)), (24, (6, 3)), (12, (8, 4)), (12, (8, 1)), (12, (1, 1))] {
            let sources: Vec<HWND> = (0..n)
                .map(|k| {
                    let h = CreateWindowExW(TOOL | NOACT, class.as_ptr(), null(), WS_POPUP, -30000 + k as i32 * 10, -29000, 1280, 800, owner, null_mut(), hinst, null());
                    ShowWindow(h, SW_SHOWNOACTIVATE);
                    h
                })
                .collect();
            let started = Instant::now();
            let mut cards: Vec<(HWND, Vec<isize>)> = Vec::new();
            let mut refused = 0;
            for &s in &sources {
                let host = preview_host(owner);
                let mut tiles = Vec::new();
                for _ in 0..cols * rows {
                    let mut t = 0isize;
                    if DwmRegisterThumbnail(host, s, &mut t) == 0 {
                        tiles.push(t);
                    } else {
                        refused += 1;
                    }
                }
                cards.push((host, tiles));
            }
            let register = started.elapsed().as_secs_f64() * 1e3;
            let registered: usize = cards.iter().map(|c| c.1.len()).sum();
            // A spin: every tile and host moves every frame.
            let frames = 120;
            let started = Instant::now();
            for f in 0..frames {
                let mut moves = Vec::new();
                for (k, (host, tiles)) in cards.iter().enumerate() {
                    let x = -20000 + k as i32 * 400 + f;
                    let (tw, th) = (300 / cols as i32, 200 / rows as i32);
                    for (m, &t) in tiles.iter().enumerate() {
                        let (i, j) = ((m % cols) as i32, (m / cols) as i32);
                        let dest = Rect { left: i * tw + (f % 3), top: j * th, right: (i + 1) * tw + (f % 3) + 1, bottom: (j + 1) * th };
                        let src = RECT { left: i * 1280 / cols as i32, top: j * 800 / rows as i32, right: (i + 1) * 1280 / cols as i32, bottom: (j + 1) * 800 / rows as i32 };
                        set_thumb(t, dest, src, 255, true);
                    }
                    moves.push((*host, Rect { left: x, top: -20000, right: x + 310, bottom: -19800 }, true));
                }
                move_hosts((0, 0), &moves);
            }
            let update = started.elapsed().as_secs_f64() * 1e3 / frames as f64;
            let started = Instant::now();
            for (host, tiles) in &cards {
                for &t in tiles {
                    DwmUnregisterThumbnail(t);
                }
                DestroyWindow(*host);
            }
            let unregister = started.elapsed().as_secs_f64() * 1e3;
            for s in sources {
                DestroyWindow(s);
            }
            println!(
                "{n:>2} windows x {cols}x{rows}: {registered} thumbnails ({refused} refused); register {register:.1} ms, \
                 every one updated + hosts moved {update:.2} ms/frame, unregister {unregister:.1} ms"
            );
        }
        DestroyWindow(owner);
    }
}

/// The grid in use follows the exact bend of a front-facing patch to about
/// a pixel, and of a patch well round the side to a few.
#[test]
fn the_chosen_grid_follows_the_bend_closely() {
    let pics = fixtures();
    let mut l = scene_launcher(surface::WRAP, &pics);
    for (yaw, limit) in [(0.0f32, 1.5f32), (0.6, 3.0)] {
        face(&mut l, 1, yaw);
        let c = &l.windows[1];
        let (mean, _) = surface::tile_error(&fine(&l, 1), &c.cells, surface::COLS, surface::ROWS);
        assert!(mean < limit, "{yaw}: {mean}");
    }
}
