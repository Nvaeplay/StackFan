//! How big a window preview grows when the cursor rests on it in the launcher.
//!
//! Sizes are relative to the **restored** grow (the launcher as installed
//! from d3bd4d7): about FOCUS_H tall, at least 1.25x its resting size, at
//! most 60% of the area's height. A zoom of 1.5 makes the preview half again
//! as big as that on each side, as far as the launcher's usable area (between
//! the search line and the filter bar) allows, keeping its window's shape.
//!
//! - **Global default:** `launcher.zoom` in settings.txt (tray menu >
//!   Launcher > Preview zoom), DEFAULT_ZOOM unless changed, within ZOOM_RANGE.
//! - **Per window:** while a window's preview is targeted, right-click it for
//!   Larger / Smaller / Default, or press + / - . Each step is STEP times,
//!   within ZOOM_RANGE. It applies to that one window, so two windows of the
//!   same app are set apart, and lasts while that window and StackFan run.
//!   Nothing is saved: no titles, no window handles. A window is known by its
//!   handle together with its process and thread, so a handle Windows reuses
//!   for another window doesn't inherit the zoom; closed windows are dropped
//!   each time the launcher opens.

use std::cell::RefCell;
use std::collections::HashMap;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindow};

use crate::geom::RectF;

pub const DEFAULT_ZOOM: f32 = 1.5;
pub const ZOOM_RANGE: (f32, f32) = (1.0, 2.5);
pub const STEP: f32 = 1.25;

/// A window as it is now: handle, process and thread.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct WindowId {
    hwnd: usize,
    pid: u32,
    tid: u32,
}

impl WindowId {
    pub fn of(hwnd: HWND) -> WindowId {
        let mut pid = 0;
        let tid = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        WindowId { hwnd: hwnd as usize, pid, tid }
    }

    /// A made-up window for tests, apart from any real one.
    #[cfg(test)]
    pub fn fake(n: usize) -> WindowId {
        WindowId { hwnd: 0x7000_0000 + n * 16, pid: u32::MAX, tid: n as u32 }
    }

    fn alive(&self) -> bool {
        let hwnd = self.hwnd as HWND;
        let open = unsafe { IsWindow(hwnd) } != 0;
        open && WindowId::of(hwnd) == *self
    }
}

thread_local! {
    /// Per-window zooms set this session. In memory only.
    static ZOOMS: RefCell<HashMap<WindowId, f32>> = RefCell::new(HashMap::new());
}

pub fn clamp(z: f32) -> f32 {
    z.clamp(ZOOM_RANGE.0, ZOOM_RANGE.1)
}

/// The zoom for `id`: its own, else `default`.
pub fn get(id: WindowId, default: f32) -> f32 {
    ZOOMS.with_borrow(|z| z.get(&id).copied()).unwrap_or(clamp(default))
}

/// Whether `id` has a zoom of its own.
pub fn is_set(id: WindowId) -> bool {
    ZOOMS.with_borrow(|z| z.contains_key(&id))
}

/// Sets `id`'s own zoom (clamped), or back to the default with None.
pub fn set(id: WindowId, zoom: Option<f32>) {
    ZOOMS.with_borrow_mut(|z| match zoom {
        Some(v) => {
            z.insert(id, clamp(v));
        }
        None => {
            z.remove(&id);
        }
    });
}

/// One step bigger (`dir` 1) or smaller (-1) than `current`.
pub fn stepped(current: f32, dir: i32) -> f32 {
    clamp(current * STEP.powi(dir))
}

/// Forgets every window's own zoom.
pub fn reset_all() {
    ZOOMS.with_borrow_mut(|z| z.clear());
}

/// Drops zooms of windows that have closed (or whose handle now belongs to
/// another window).
pub fn prune() {
    ZOOMS.with_borrow_mut(|z| z.retain(|id, _| id.alive()));
}

/// How many windows have their own zoom, for the log.
pub fn count() -> usize {
    ZOOMS.with_borrow(|z| z.len())
}

/// The restored grow: the preview at `spot` as the installed launcher grew
/// it, about `want_h` tall and at least `min_grow` times its size, within
/// `bounds`. Only its size matters here.
pub fn restored_size(spot: RectF, want_h: f32, min_grow: f32, bounds: RectF) -> (f32, f32) {
    let grow = (want_h / spot.h.max(1.0)).max(min_grow);
    let grow = grow.min(bounds.w / spot.w.max(1.0)).min(bounds.h / spot.h.max(1.0)).max(1.0);
    (spot.w * grow, spot.h * grow)
}

/// Where the preview at `spot` shows grown by `zoom` over its restored size
/// `restored` (w, h): its window's shape, no bigger than `bounds`, and placed
/// so the point `anchor` (where the cursor rested, inside `spot`) stays on
/// the same spot of the content as far as `bounds` allows. It always covers
/// `spot`, so the cursor that grew it stays on it.
pub fn grown(spot: RectF, restored: (f32, f32), zoom: f32, anchor: (f32, f32), bounds: RectF) -> RectF {
    let k = (restored.0 / spot.w.max(1.0) * zoom)
        .min(bounds.w / spot.w.max(1.0))
        .min(bounds.h / spot.h.max(1.0))
        .max(1.0);
    let (w, h) = (spot.w * k, spot.h * k);
    let ax = anchor.0.clamp(spot.x, spot.right());
    let ay = anchor.1.clamp(spot.y, spot.bottom());
    let x = ax - (ax - spot.x) * k;
    let y = ay - (ay - spot.y) * k;
    RectF { x: fit(x, spot.x, spot.right(), w, bounds.x, bounds.right()), y: fit(y, spot.y, spot.bottom(), h, bounds.y, bounds.bottom()), w, h }
}

/// `v` (the start of a span `len` long) moved as little as possible to keep
/// covering `lo..hi` and stay inside `min..max`; covering wins if it can't do both.
fn fit(v: f32, lo: f32, hi: f32, len: f32, min: f32, max: f32) -> f32 {
    let (cover_lo, cover_hi) = (hi - len, lo);
    let (a, b) = (cover_lo.max(min), cover_hi.min(max - len));
    if a <= b {
        v.clamp(a, b)
    } else {
        // The span sticks out of the bounds a little: as far in as covering allows.
        v.clamp(min, (max - len).max(min)).clamp(cover_lo.min(cover_hi), cover_hi)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDS: RectF = RectF { x: 40.0, y: 88.0, w: 2480.0, h: 1262.0 };

    fn covers(a: RectF, b: RectF) -> bool {
        a.x <= b.x + 0.01 && a.y <= b.y + 0.01 && a.right() >= b.right() - 0.01 && a.bottom() >= b.bottom() - 0.01
    }

    fn inside(a: RectF, b: RectF) -> bool {
        covers(b, a)
    }

    #[test]
    fn default_is_half_again_the_restored_size_when_it_fits() {
        let spot = RectF { x: 300.0, y: 500.0, w: 240.0, h: 150.0 };
        let restored = restored_size(spot, 420.0, 1.25, BOUNDS);
        let g = grown(spot, restored, DEFAULT_ZOOM, (400.0, 560.0), BOUNDS);
        assert!((g.w / restored.0 - 1.5).abs() < 1e-3 && (g.h / restored.1 - 1.5).abs() < 1e-3, "{g:?} {restored:?}");
        assert!(g.w / spot.w >= 1.5 && (g.w / g.h - spot.w / spot.h).abs() < 1e-3);
        assert!(covers(g, spot) && inside(g, BOUNDS));
    }

    #[test]
    fn the_cursor_stays_on_the_same_content_when_there_is_room() {
        let spot = RectF { x: 900.0, y: 600.0, w: 200.0, h: 120.0 };
        let anchor = (950.0, 630.0);
        let g = grown(spot, (300.0, 180.0), 1.5, anchor, BOUNDS);
        let (u, v) = ((anchor.0 - spot.x) / spot.w, (anchor.1 - spot.y) / spot.h);
        let (gu, gv) = ((anchor.0 - g.x) / g.w, (anchor.1 - g.y) / g.h);
        assert!((u - gu).abs() < 1e-4 && (v - gv).abs() < 1e-4);
    }

    #[test]
    fn capped_by_the_usable_area_keeping_shape_and_cover() {
        for (spot, anchor) in [
            (RectF { x: 40.0, y: 88.0, w: 600.0, h: 400.0 }, (60.0, 100.0)),
            (RectF { x: 1900.0, y: 1000.0, w: 620.0, h: 350.0 }, (2500.0, 1340.0)),
            (RectF { x: 1200.0, y: 300.0, w: 260.0, h: 700.0 }, (1300.0, 900.0)),
        ] {
            for zoom in [ZOOM_RANGE.0, DEFAULT_ZOOM, ZOOM_RANGE.1] {
                let restored = restored_size(spot, 420.0, 1.25, BOUNDS);
                let g = grown(spot, restored, zoom, anchor, BOUNDS);
                assert!(inside(g, BOUNDS.inflate(0.01)), "{spot:?} x{zoom}: {g:?}");
                assert!(covers(g, spot), "{spot:?} x{zoom}: {g:?}");
                assert!((g.w / g.h - spot.w / spot.h).abs() < 1e-3);
            }
        }
    }

    #[test]
    fn a_spot_poking_out_of_the_area_grows_into_it() {
        // Half a pixel above the area, as ring slots can be.
        let spot = RectF { x: 1037.0, y: BOUNDS.y - 0.5, w: 225.0, h: 141.0 };
        let g = grown(spot, (672.0, 420.0), 1.5, (1100.0, 150.0), BOUNDS);
        assert!(covers(g, spot) && g.y >= BOUNDS.y - 0.5 - 0.01, "{g:?}");
    }

    #[test]
    fn steps_stay_within_bounds() {
        let mut z = DEFAULT_ZOOM;
        for _ in 0..10 {
            z = stepped(z, 1);
        }
        assert_eq!(z, ZOOM_RANGE.1);
        for _ in 0..10 {
            z = stepped(z, -1);
        }
        assert_eq!(z, ZOOM_RANGE.0);
        assert!((stepped(DEFAULT_ZOOM, 1) - 1.875).abs() < 1e-4);
    }

    #[test]
    fn two_windows_of_one_app_keep_their_own_zoom() {
        let a = WindowId { hwnd: 0x1000, pid: 42, tid: 7 };
        let b = WindowId { hwnd: 0x2000, pid: 42, tid: 7 };
        set(a, Some(2.0));
        assert_eq!(get(a, 1.5), 2.0);
        assert_eq!(get(b, 1.5), 1.5);
        assert!(is_set(a) && !is_set(b));
        // A reused handle in another process is another window.
        assert_eq!(get(WindowId { pid: 43, ..a }, 1.5), 1.5);
        set(a, None);
        assert_eq!(get(a, 1.5), 1.5);
        set(b, Some(9.0));
        assert_eq!(get(b, 1.5), ZOOM_RANGE.1);
        reset_all();
        assert_eq!(count(), 0);
    }

    #[test]
    fn closed_windows_are_forgotten() {
        set(WindowId { hwnd: 0x7FFF_FFF0, pid: 1, tid: 1 }, Some(2.0));
        prune();
        assert_eq!(count(), 0);
    }
}
