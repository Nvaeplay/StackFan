//! Offscreen pictures of the launcher, to judge the glass contours, the zoom
//! and pins making way without opening it (or looking at the screen).
//!
//! `GLASS_SHEET=<folder> cargo test --release glass_sheet -- --ignored --nocapture`
//!
//! Each picture stacks the launcher's layers as DWM would: the dimmed
//! backdrop, previews at their spots, the sphere's pins (with their offsets),
//! grown previews, then the rims, drawn by the same `rim` code the launcher
//! uses, from the launcher's own state stepped through rest, focus and return.
//! Live previews are stood in for by synthetic windows (text, chat, files, a
//! photo) drawn with GDI into memory at their window's size and scaled down
//! by area, as DWM scales a thumbnail; each is clipped with the soft rounded
//! edge DirectComposition gives it.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use std::time::Instant;

use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, CreateSolidBrush, DIB_RGB_COLORS,
    DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, FillRect, GdiFlush, HDC,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};

use super::tests::live_on;
use super::*;

/// A synthetic window's content, `w` x `h`, opaque premultiplied BGRA.
fn fixture(kind: usize, w: usize, h: usize, scale: f32) -> Pixels {
    unsafe {
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..zeroed()
        };
        let mut bits: *mut c_void = null_mut();
        let bmp = CreateDIBSection(null_mut(), &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let dc = CreateCompatibleDC(null_mut());
        let old = SelectObject(dc, bmp);
        let s = scale;
        let fill = |dc: HDC, l: f32, t: f32, r: f32, b: f32, c: COLORREF| {
            let br = CreateSolidBrush(c);
            let rc = RECT { left: l as i32, top: t as i32, right: r as i32, bottom: b as i32 };
            FillRect(dc, &rc, br);
            DeleteObject(br);
        };
        let say = |dc: HDC, font: HFONT, color: COLORREF, text: &str, l: f32, t: f32, r: f32, b: f32| {
            let o = SelectObject(dc, font);
            SetBkMode(dc, TRANSPARENT as _);
            SetTextColor(dc, color);
            let mut rc = RECT { left: l as i32, top: t as i32, right: r as i32, bottom: b as i32 };
            DrawTextW(dc, wide(text).as_ptr(), -1, &mut rc, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            SelectObject(dc, o);
        };
        let (wf, hf) = (w as f32, h as f32);
        let body = win::ui_font(15.0 * s);
        let head = win::ui_font(20.0 * s);
        let small = win::ui_font(12.0 * s);
        // Title bar.
        let dark = kind != 0;
        let bg = if dark { rgb(28, 30, 36) } else { rgb(250, 250, 252) };
        let fg = if dark { rgb(225, 228, 235) } else { rgb(28, 30, 36) };
        let dim = if dark { rgb(140, 146, 160) } else { rgb(110, 115, 125) };
        fill(dc, 0.0, 0.0, wf, hf, bg);
        fill(dc, 0.0, 0.0, wf, 36.0 * s, if dark { rgb(20, 22, 27) } else { rgb(235, 236, 240) });
        let titles = ["Design notes.txt - Notepad", "Messages", "Files - Projects", "Photos - sunset.jpg"];
        say(dc, small, dim, titles[kind % 4], 14.0 * s, 0.0, wf, 36.0 * s);
        let top = 48.0 * s;
        match kind % 4 {
            0 => {
                say(dc, head, fg, "3D launcher: design notes", 24.0 * s, top, wf, top + 34.0 * s);
                let lines = [
                    "Window previews keep their own shape and live content.",
                    "The glass rim stays outside the clip, so text stays sharp.",
                    "Hover a preview: it grows half again over the old size.",
                    "Right-click it for Larger, Smaller or Default.",
                    "Pins slide round the grown preview and come back.",
                    "The quick brown fox jumps over the lazy dog 0123456789.",
                    "Small print: legibility is the point of the whole exercise.",
                ];
                for (n, line) in lines.iter().cycle().take(((hf - top) / (26.0 * s)) as usize).enumerate() {
                    let y = top + 46.0 * s + n as f32 * 26.0 * s;
                    say(dc, body, fg, line, 24.0 * s, y, wf - 10.0, y + 24.0 * s);
                }
            }
            1 => {
                let people = ["Product", "Design", "Eng", "Launch", "Ops", "Team"];
                let side = (wf * 0.3).min(260.0 * s);
                fill(dc, 0.0, 36.0 * s, side, hf, rgb(22, 24, 30));
                for (n, p) in people.iter().enumerate() {
                    let y = top + n as f32 * 44.0 * s;
                    fill(dc, 14.0 * s, y + 8.0 * s, 42.0 * s, y + 36.0 * s, rgb(90 + n as u8 * 20, 110, 200 - n as u8 * 15));
                    say(dc, body, fg, p, 52.0 * s, y, side, y + 44.0 * s);
                }
                let msgs = [
                    (false, "Can we keep the window ring as it was?"),
                    (true, "Yes, only the glass and the zoom change."),
                    (false, "And the pins?"),
                    (true, "They slide out of the way, then come home."),
                    (false, "Ship it to the review build."),
                ];
                for (n, (me, m)) in msgs.iter().enumerate() {
                    let y = top + 10.0 * s + n as f32 * 56.0 * s;
                    let (l, r) = if *me { (wf * 0.45, wf - 18.0 * s) } else { (side + 18.0 * s, wf * 0.82) };
                    fill(dc, l, y, r, y + 42.0 * s, if *me { rgb(40, 92, 200) } else { rgb(48, 52, 62) });
                    say(dc, body, rgb(240, 242, 246), m, l + 12.0 * s, y, r - 8.0, y + 42.0 * s);
                }
            }
            2 => {
                let cols = [("Name", 0.06), ("Size", 0.55), ("Modified", 0.72)];
                for (c, x) in cols {
                    say(dc, small, dim, c, wf * x, top, wf, top + 26.0 * s);
                }
                let files = [
                    ("launcher/", "38.4 MB", "Today, 9:02 PM"),
                    ("ui/", "12.7 MB", "Today, 8:47 PM"),
                    ("sphere/", "4.9 MB", "Today, 8:41 PM"),
                    ("materials/", "3.2 MB", "Today, 8:38 PM"),
                    ("examples/", "18.6 MB", "Yesterday"),
                    ("docs/", "2.1 MB", "Yesterday"),
                    ("README.md", "6 KB", "Dec 14"),
                    ("Cargo.toml", "1 KB", "Dec 12"),
                ];
                for (n, (a, b, c)) in files.iter().cycle().take(((hf - top) / (30.0 * s)) as usize).enumerate() {
                    let y = top + 30.0 * s + n as f32 * 30.0 * s;
                    if n % 2 == 0 {
                        fill(dc, 0.0, y, wf, y + 30.0 * s, rgb(33, 35, 42));
                    }
                    fill(dc, wf * 0.03, y + 9.0 * s, wf * 0.03 + 14.0 * s, y + 21.0 * s, rgb(236, 180, 60));
                    say(dc, body, fg, a, wf * 0.06, y, wf * 0.5, y + 30.0 * s);
                    say(dc, body, dim, b, wf * 0.55, y, wf * 0.7, y + 30.0 * s);
                    say(dc, body, dim, c, wf * 0.72, y, wf, y + 30.0 * s);
                }
            }
            _ => {}
        }
        GdiFlush();
        let mut data = std::slice::from_raw_parts(bits as *const u8, w * h * 4).to_vec();
        if kind % 4 == 3 {
            // A photo: sky, sun, sea, a horizon, fine stripes to show blur.
            for y in 0..h {
                for x in 0..w {
                    let (u, v) = (x as f32 / wf, y as f32 / hf);
                    let sun = (-(((u - 0.62) * 4.0).powi(2) + ((v - 0.45) * 6.0).powi(2))).exp();
                    let sea = v > 0.55;
                    let mut c = if sea {
                        [0.10 + 0.3 * sun, 0.18 + 0.2 * sun, 0.35 + 0.1 * (v * 40.0).sin().abs() * 0.3]
                    } else {
                        [0.95 * (1.0 - v) + sun, 0.45 * (1.0 - v) + 0.6 * sun, 0.55 * v + 0.2]
                    };
                    if !sea && ((x / 3) % 2 == 0) && u < 0.1 {
                        c = [c[0] * 0.6, c[1] * 0.6, c[2] * 0.6];
                    }
                    let o = (y * w + x) * 4;
                    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0) as u8;
                    data[o..o + 4].copy_from_slice(&[q(c[2]), q(c[1]), q(c[0]), 255]);
                }
            }
        }
        for p in data.chunks_exact_mut(4) {
            p[3] = 255;
        }
        SelectObject(dc, old);
        DeleteObject(bmp);
        DeleteDC(dc);
        for f in [body, head, small] {
            DeleteObject(f);
        }
        Pixels { w, h, data }
    }
}

/// Draws `src` scaled into `r`, clipped by a rounded rectangle of `radius`
/// with DirectComposition's soft edge, over `canvas` (opaque BGRA).
fn paint_preview(canvas: &mut [u8], cw: usize, ch: usize, src: &Pixels, r: Rect, radius: f32) {
    let (w, h) = (r.width().max(1) as usize, r.height().max(1) as usize);
    let scaled = glass::resize_area(src, w, h);
    let rf = RectF::from(r);
    for y in 0..h {
        let py = r.top + y as i32;
        if py < 0 || py >= ch as i32 {
            continue;
        }
        for x in 0..w {
            let px = r.left + x as i32;
            if px < 0 || px >= cw as i32 {
                continue;
            }
            let cover = (0.5 - rim::sd(px as f32 + 0.5, py as f32 + 0.5, rf, radius)).clamp(0.0, 1.0);
            if cover <= 0.0 {
                continue;
            }
            let o = (py as usize * cw + px as usize) * 4;
            let i = (y * w + x) * 4;
            for k in 0..3 {
                let v = scaled[i + k] * 255.0;
                canvas[o + k] = (v * cover + canvas[o + k] as f32 * (1.0 - cover)).round() as u8;
            }
        }
    }
}

/// Premultiplied `top` over opaque `canvas`.
fn over(canvas: &mut [u8], top: &[u8]) {
    for (c, t) in canvas.chunks_exact_mut(4).zip(top.chunks_exact(4)) {
        let a = t[3] as u32;
        if a == 0 {
            continue;
        }
        for k in 0..3 {
            c[k] = (t[k] as u32 + c[k] as u32 * (255 - a) / 255).min(255) as u8;
        }
    }
}

fn write_bmp(path: &std::path::Path, w: usize, h: usize, px: &[u8]) {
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
    std::fs::write(path, file).unwrap();
}

/// The launcher `l` as DWM would show it, with `contents` standing in for
/// its windows' previews and `tiles` for its pins.
fn picture(l: &Launcher, contents: &[Pixels], tiles: &[Mips]) -> Vec<u8> {
    let (w, h) = (l.size.0 as usize, l.size.1 as usize);
    let bg = [(UNDER_GLASS[2] * 255.0) as u8, (UNDER_GLASS[1] * 255.0) as u8, (UNDER_GLASS[0] * 255.0) as u8, 255];
    let mut canvas: Vec<u8> = bg.iter().copied().cycle().take(w * h * 4).collect();
    let on_focus = |i: usize| l.windows[i].focus.pos > 0.0;
    // Previews layer.
    for i in (0..l.windows.len()).filter(|&i| l.windows[i].visible && !on_focus(i)) {
        let r = l.drawn(i);
        paint_preview(&mut canvas, w, h, &contents[i], r, l.corner(r));
    }
    // Sphere: pins back to front at their drawn (offset) places.
    let mut sphere = vec![0u8; w * h * 4];
    let mut order: Vec<usize> = (0..l.icons.len()).collect();
    order.sort_by(|&a, &b| l.icons[a].z.total_cmp(&l.icons[b].z));
    for k in order {
        let r = l.icon_rect(k);
        let depth = (l.icons[k].z + 1.0) / 2.0;
        glass::draw(&mut sphere, w, h, &tiles[k % tiles.len()], r.x, r.y, r.w, 0.30 + 0.70 * depth, 0.55 + 0.45 * depth);
    }
    over(&mut canvas, &sphere);
    // Focus layer, then the rims over everything.
    let mut grown: Vec<usize> = (0..l.windows.len()).filter(|&i| l.windows[i].visible && on_focus(i)).collect();
    grown.sort_by(|&a, &b| l.windows[a].focus.pos.total_cmp(&l.windows[b].focus.pos));
    for i in grown {
        let r = l.drawn(i);
        paint_preview(&mut canvas, w, h, &contents[i], r, l.corner(r));
    }
    let mut rims = vec![0u8; w * h * 4];
    rim::draw_all(&mut rims, w, h, Rect { left: 0, top: 0, right: w as i32, bottom: h as i32 }, &l.rim_shapes(), &l.look);
    over(&mut canvas, &rims);
    canvas
}

fn crop(px: &[u8], w: usize, r: Rect, zoom: usize) -> (usize, usize, Vec<u8>) {
    let (cw, ch) = (r.width() as usize * zoom, r.height() as usize * zoom);
    let mut out = vec![0u8; cw * ch * 4];
    for y in 0..ch {
        for x in 0..cw {
            let (sx, sy) = (r.left as usize + x / zoom, r.top as usize + y / zoom);
            let o = (sy * w + sx) * 4;
            out[(y * cw + x) * 4..(y * cw + x) * 4 + 4].copy_from_slice(&px[o..o + 4]);
        }
    }
    (cw, ch, out)
}

#[test]
#[ignore]
fn glass_sheet() {
    let Ok(dir) = std::env::var("GLASS_SHEET") else { return };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut report = String::from("frame, card, restored grow (w x h), rest (w x h), shown (w x h), x restored, x rest\n");
    let accent = [0.0, 0.47, 0.84];
    for &((mw, mh), scale, tag) in &[((2560, 1440), 1.0, "landscape-100"), ((1440, 2560), 1.5, "portrait-150"), ((3840, 2160), 2.0, "4k-200")] {
        for contour in rim::Contour::ALL {
            let mut l = live_on((mw, mh), scale, 40, 8);
            l.look = Look::new(contour, scale);
            l.relayout();
            for c in &mut l.windows {
                c.motion = SpringRect::new(c.slot);
            }
            let kinds = [0usize, 1, 2, 3, 0, 2, 1, 3];
            let contents: Vec<Pixels> = (0..l.windows.len())
                .map(|i| {
                    let aspect = l.windows[i].aspect;
                    let ww = (1500.0 * scale) as usize;
                    fixture(kinds[i % kinds.len()], ww, (ww as f32 / aspect) as usize, scale)
                })
                .collect();
            let px = tile_px(l.icon_px(l.full_radius));
            let tiles: Vec<Mips> = (0..40)
                .map(|n| {
                    let hue = n as f32 * 0.61;
                    let col = [(hue.sin() * 0.5 + 0.5), ((hue + 2.1).sin() * 0.5 + 0.5), ((hue + 4.2).sin() * 0.5 + 0.5)];
                    let mut data = vec![0u8; 128 * 128 * 4];
                    for y in 0..128 {
                        for x in 0..128 {
                            let d = (x as f32 - 63.5).hypot(y as f32 - 63.5);
                            let a = (50.0 - d).clamp(0.0, 1.0);
                            let o = (y * 128 + x) * 4;
                            let q = |v: f32| (v * 255.0 * a) as u8;
                            data[o..o + 4].copy_from_slice(&[q(col[2]), q(col[1]), q(col[0]), (255.0 * a) as u8]);
                        }
                    }
                    let style = glass::Style { scale: px as f32 / 128.0, accent, under: None, running: n % 3, hot: false, dim: n % 3 == 0 };
                    Mips::new(glass::tile(px, px, Some(&Pixels { w: 128, h: 128, data }), &style))
                })
                .collect();
            // The card nearest the sphere is the one hovered.
            let i = (0..l.windows.len())
                .min_by(|&a, &b| {
                    let d = |k: usize| {
                        let (x, y) = l.spot(k).center();
                        (x - l.center.0).hypot(y - l.center.1)
                    };
                    d(a).total_cmp(&d(b))
                })
                .unwrap();
            let spot = l.spot(i);
            let m = l.corner(spot.to_rect()) + 2.0;
            let at = (l.center.0.clamp(spot.x + m, spot.right() - m) as i32, l.center.1.clamp(spot.y + m, spot.bottom() - m) as i32);
            let away = (4, mh / 2);
            let content = content_area(mw, mh, scale);
            let want = (FOCUS_H * scale).min(content.h * FOCUS_MAX_SHARE);
            let restored = geom::focus_rect(spot, want, FOCUS_MIN_GROW, l.center, content);
            let t0 = Instant::now();
            let mut frames: Vec<(&str, Vec<u8>, Rect)> = Vec::new();
            let mut now = super::tests::run_for(&mut l, t0, 1.0, away);
            frames.push(("1-rest", picture(&l, &contents, &tiles), l.drawn(i)));
            now = super::tests::run_for(&mut l, now, 1.6, at);
            frames.push(("2-focus", picture(&l, &contents, &tiles), l.drawn(i)));
            now = super::tests::run_for(&mut l, now, 0.10, away);
            frames.push(("3-returning", picture(&l, &contents, &tiles), l.drawn(i)));
            super::tests::run_for(&mut l, now, 2.5, away);
            frames.push(("4-returned", picture(&l, &contents, &tiles), l.drawn(i)));
            for (name, px, shown) in &frames {
                let file = dir.join(format!("{tag}-{}-{name}.bmp", contour.id()));
                write_bmp(&file, mw as usize, mh as usize, px);
                report.push_str(&format!(
                    "{tag}-{}-{name}, {i}, {:.0} x {:.0}, {:.0} x {:.0}, {} x {}, {:.2}, {:.2}\n",
                    contour.id(),
                    restored.w,
                    restored.h,
                    spot.w,
                    spot.h,
                    shown.width(),
                    shown.height(),
                    shown.width() as f32 / restored.w,
                    shown.width() as f32 / spot.w
                ));
            }
            // Close-ups of the grown preview's top-left corner, 4x, and a
            // 1:1 crop of the grown preview with its rim.
            let (_, focus, r) = &frames[1];
            let pad = (24.0 * scale) as i32;
            let c = l.corner(*r) as i32;
            let corner = Rect { left: r.left - pad, top: r.top - pad, right: r.left + c + pad, bottom: r.top + c + pad }
                .intersect(&Rect { left: 0, top: 0, right: mw, bottom: mh });
            let (cw, ch, px) = crop(focus, mw as usize, corner, 4);
            write_bmp(&dir.join(format!("{tag}-{}-corner-4x.bmp", contour.id())), cw, ch, &px);
            let grown = inflate(*r, pad, pad).intersect(&Rect { left: 0, top: 0, right: mw, bottom: mh });
            let (cw, ch, px) = crop(focus, mw as usize, grown, 1);
            write_bmp(&dir.join(format!("{tag}-{}-grown-1x.bmp", contour.id())), cw, ch, &px);
        }
    }
    std::fs::write(dir.join("sizes.csv"), &report).unwrap();
    println!("{report}");
}
