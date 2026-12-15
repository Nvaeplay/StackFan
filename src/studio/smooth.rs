//! Antialiased shapes for the studio, drawn with GDI+ (part of Windows) onto
//! the same device context as the GDI text. Coordinates are floats in the
//! DC's logical space, so strokes keep sub-pixel precision; text stays GDI
//! (ClearType) and is never resampled.
//!
//! Each call makes its own short-lived `Graphics` so GDI and GDI+ drawing never
//! overlap on the DC.

use std::ptr::null_mut;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::COLORREF;
use windows_sys::Win32::Graphics::Gdi::HDC;
use windows_sys::Win32::Graphics::GdiPlus::{
    FillModeAlternate, FillModeWinding, GdipAddPathArc, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath,
    GdipCreatePen1, GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen,
    GdipDrawLines, GdipDrawPath, GdipFillEllipse, GdipFillPath, GdipFillPolygon, GdipSetPenEndCap, GdipSetPenLineJoin,
    GdipSetPenStartCap, GdipSetPixelOffsetMode, GdipSetSmoothingMode, GdiplusStartup,
    GdiplusStartupInput, GpGraphics, GpPath, LineCapRound, LineJoinRound, PixelOffsetModeHalf,
    PointF, SmoothingModeAntiAlias8x8, UnitPixel,
};

/// Starts GDI+ once for the process (it stays up until exit).
fn started() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| unsafe {
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: 0,
            SuppressExternalCodecs: 1,
        };
        let mut token = 0usize;
        GdiplusStartup(&mut token, &input, null_mut()) == 0
    })
}

/// An opaque GDI color as GDI+ ARGB.
fn argb(c: COLORREF, alpha: u8) -> u32 {
    let (r, g, b) = (c & 0xFF, (c >> 8) & 0xFF, (c >> 16) & 0xFF);
    (alpha as u32) << 24 | r << 16 | g << 8 | b
}

/// A GDI+ surface over `hdc` for one shape; antialiased, with pixel edges on
/// whole coordinates (so a fill from 10.0 to 20.0 covers exactly 10 pixels).
struct Gfx(*mut GpGraphics);

impl Gfx {
    unsafe fn new(hdc: HDC) -> Option<Gfx> {
        if !started() {
            return None;
        }
        let mut g = null_mut();
        unsafe {
            if GdipCreateFromHDC(hdc, &mut g) != 0 || g.is_null() {
                return None;
            }
            GdipSetSmoothingMode(g, SmoothingModeAntiAlias8x8);
            // The DC's viewport origin (the studio's scroll) carries over, so
            // GDI and GDI+ share one coordinate space.
            GdipSetPixelOffsetMode(g, PixelOffsetModeHalf);
        }
        Some(Gfx(g))
    }

    unsafe fn fill_path(&self, path: *mut GpPath, color: COLORREF, alpha: u8) {
        unsafe {
            let mut brush = null_mut();
            if GdipCreateSolidFill(argb(color, alpha), &mut brush) == 0 {
                GdipFillPath(self.0, brush.cast(), path);
                GdipDeleteBrush(brush.cast());
            }
        }
    }
}

impl Drop for Gfx {
    fn drop(&mut self) {
        unsafe { GdipDeleteGraphics(self.0) };
    }
}

/// A closed rounded-rectangle path; `r` is the corner radius.
unsafe fn round_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<*mut GpPath> {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    let d = r * 2.0;
    unsafe {
        let mut path = null_mut();
        if GdipCreatePath(FillModeAlternate, &mut path) != 0 {
            return None;
        }
        if d <= 0.0 {
            GdipAddPathArc(path, x, y, 0.0, 0.0, 180.0, 90.0);
            GdipAddPathArc(path, x + w, y, 0.0, 0.0, 270.0, 90.0);
            GdipAddPathArc(path, x + w, y + h, 0.0, 0.0, 0.0, 90.0);
            GdipAddPathArc(path, x, y + h, 0.0, 0.0, 90.0, 90.0);
        } else {
            GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
            GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
            GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
            GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
        }
        GdipClosePathFigure(path);
        Some(path)
    }
}

/// Fills the rectangle (left, top, right, bottom) with corners of radius `r`.
pub unsafe fn fill_round_rect(hdc: HDC, rect: (f32, f32, f32, f32), r: f32, color: COLORREF, alpha: u8) {
    let (l, t, rt, b) = rect;
    if rt <= l || b <= t {
        return;
    }
    unsafe {
        let Some(g) = Gfx::new(hdc) else { return };
        let Some(path) = round_rect_path(l, t, rt - l, b - t, r) else { return };
        g.fill_path(path, color, alpha);
        GdipDeletePath(path);
    }
}

/// A 1-device-pixel-or-wider outline just inside the rectangle's edge.
pub unsafe fn stroke_round_rect(hdc: HDC, rect: (f32, f32, f32, f32), r: f32, width: f32, color: COLORREF, alpha: u8) {
    let (l, t, rt, b) = rect;
    let half = width / 2.0;
    if rt - l <= width || b - t <= width {
        return;
    }
    unsafe {
        let Some(g) = Gfx::new(hdc) else { return };
        let Some(path) = round_rect_path(l + half, t + half, rt - l - width, b - t - width, (r - half).max(0.0)) else {
            return;
        };
        let mut pen = null_mut();
        if GdipCreatePen1(argb(color, alpha), width, UnitPixel, &mut pen) == 0 {
            GdipDrawPath(g.0, pen, path);
            GdipDeletePen(pen);
        }
        GdipDeletePath(path);
    }
}

pub unsafe fn fill_circle(hdc: HDC, cx: f32, cy: f32, radius: f32, color: COLORREF, alpha: u8) {
    if radius <= 0.0 {
        return;
    }
    unsafe {
        let Some(g) = Gfx::new(hdc) else { return };
        let mut brush = null_mut();
        if GdipCreateSolidFill(argb(color, alpha), &mut brush) == 0 {
            GdipFillEllipse(g.0, brush.cast(), cx - radius, cy - radius, radius * 2.0, radius * 2.0);
            GdipDeleteBrush(brush.cast());
        }
    }
}

pub unsafe fn fill_polygon(hdc: HDC, pts: &[(f32, f32)], color: COLORREF) {
    if pts.len() < 3 {
        return;
    }
    let pts: Vec<PointF> = pts.iter().map(|&(x, y)| PointF { X: x, Y: y }).collect();
    unsafe {
        let Some(g) = Gfx::new(hdc) else { return };
        let mut brush = null_mut();
        if GdipCreateSolidFill(argb(color, 255), &mut brush) == 0 {
            GdipFillPolygon(g.0, brush.cast(), pts.as_ptr(), pts.len() as i32, FillModeWinding);
            GdipDeleteBrush(brush.cast());
        }
    }
}

/// An open path with round caps and joins.
pub unsafe fn stroke_polyline(hdc: HDC, pts: &[(f32, f32)], width: f32, color: COLORREF, alpha: u8) {
    if pts.len() < 2 || width <= 0.0 {
        return;
    }
    let pts: Vec<PointF> = pts.iter().map(|&(x, y)| PointF { X: x, Y: y }).collect();
    unsafe {
        let Some(g) = Gfx::new(hdc) else { return };
        let mut pen = null_mut();
        if GdipCreatePen1(argb(color, alpha), width, UnitPixel, &mut pen) == 0 {
            GdipSetPenStartCap(pen, LineCapRound);
            GdipSetPenEndCap(pen, LineCapRound);
            GdipSetPenLineJoin(pen, LineJoinRound);
            GdipDrawLines(g.0, pen, pts.as_ptr(), pts.len() as i32);
            GdipDeletePen(pen);
        }
    }
}
