//! Swapping two windows' places: each takes the other's exact position and
//! size (and maximized state), wherever they are and however big.
//!
//! Which two: if the gesture started over one window and ended over another,
//! those. Otherwise the window under the cursor (or the active one) and the
//! window most recently used on the same monitor in a different spot, which
//! with FancyZones means the front window of another zone.
//!
//! FancyZones keeps its own note of which zones a snapped window fills, as
//! window properties. Those are swapped too, so its keyboard moves (Win+arrows)
//! and layout re-apply carry on from the new places instead of the old ones.

use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{HANDLE, HWND};
use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetPropW, IsZoomed, RemovePropW, SW_MAXIMIZE, SW_RESTORE, SWP_NOACTIVATE, SWP_NOOWNERZORDER,
    SWP_NOZORDER, SetPropW, SetWindowPos, ShowWindow,
};

use crate::geom::{Rect, overlap_ratio};
use crate::stack::{self, MIN_OVERLAP};
use crate::win::{self, wide};
use crate::{log, osd};

/// The properties FancyZones sets on the windows it snaps that say where they
/// are: the zones filled (a bit mask; the second for layouts of over 64 zones)
/// and the window's place among others in the same zone. Its RestoreSize and
/// RestoreOrigin belong to the window itself (its size before snapping), so
/// they stay.
const ZONE_PROPS: &[&str] = &["FancyZones_zones", "FancyZones_zones_max128", "FancyZones_TabSortKeyWithinZone"];

#[derive(Clone, Copy)]
struct Place {
    frame: Rect,
    maximized: bool,
}

/// Swaps two windows (see the module comment): the gesture went from screen
/// point `from` to `to`. Says what happened near `to`.
pub fn swap(from: (i32, i32), to: (i32, i32)) {
    swap_or_probe(from, to, false);
}

/// Like `swap`, or with `dry_run` only logs which two windows it would swap.
pub fn swap_or_probe(from: (i32, i32), to: (i32, i32), dry_run: bool) {
    let Some((a, b)) = pick(from, to) else {
        log!("swap: no second window to swap with");
        osd::show("No window to swap with", false, to.0, to.1);
        return;
    };
    let (Some(pa), Some(pb)) = (place_of(a), place_of(b)) else { return };
    let (ta, tb) = (win::title(a), win::title(b));
    log!("swap{}: \"{ta}\" {:?} <-> \"{tb}\" {:?}", if dry_run { " (dry run)" } else { "" }, pa.frame, pb.frame);
    if dry_run {
        return;
    }
    let moved = put(a, pb) & put(b, pa);
    swap_zone_props(a, b);
    if moved {
        osd::show("Swapped windows", true, to.0, to.1);
    } else {
        osd::show("Couldn't move an admin window", false, to.0, to.1);
    }
}

/// The two windows to swap.
fn pick(from: (i32, i32), to: (i32, i32)) -> Option<(HWND, HWND)> {
    let a = window_at(to).or_else(|| {
        let f = unsafe { GetForegroundWindow() };
        stack::is_switchable(f).then_some(f)
    })?;
    if let Some(b) = window_at(from)
        && b != a
        && apart(a, b)
    {
        return Some((b, a));
    }
    let monitor = unsafe { MonitorFromWindow(a, MONITOR_DEFAULTTONEAREST) };
    let b = stack::windows_in_z_order().into_iter().find(|&h| {
        h != a
            && stack::is_switchable(h)
            && unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) } == monitor
            && apart(a, h)
    })?;
    Some((a, b))
}

/// The front app window at a screen point. StackFan's own overlays (such as
/// the gesture HUD) don't count.
fn window_at((x, y): (i32, i32)) -> Option<HWND> {
    stack::windows_in_z_order().into_iter().find(|&h| {
        stack::is_switchable(h)
            && win::frame_bounds(h).is_some_and(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
    })
}

/// In different spots, not sharing one zone.
fn apart(a: HWND, b: HWND) -> bool {
    match (win::frame_bounds(a), win::frame_bounds(b)) {
        (Some(fa), Some(fb)) => overlap_ratio(&fa, &fb) < MIN_OVERLAP,
        _ => false,
    }
}

fn place_of(hwnd: HWND) -> Option<Place> {
    Some(Place { frame: win::frame_bounds(hwnd)?, maximized: unsafe { IsZoomed(hwnd) } != 0 })
}

/// Moves `hwnd` so its visible frame is `place`'s, keeping its z-order.
/// Accounts for the window's own invisible borders. False if it can't be moved.
fn put(hwnd: HWND, place: Place) -> bool {
    unsafe {
        if IsZoomed(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        // Twice at most: a window moved to a monitor with another scale
        // resizes itself on arrival, so it's set again once there.
        for _ in 0..2 {
            let (Some(wr), Some(wf)) = (win::window_rect(hwnd), win::frame_bounds(hwnd)) else { return false };
            if wf == place.frame {
                break;
            }
            let (dl, dt) = (wf.left - wr.left, wf.top - wr.top);
            let (dr, db) = (wr.right - wf.right, wr.bottom - wf.bottom);
            let f = place.frame;
            let ok = SetWindowPos(
                hwnd,
                null_mut(),
                f.left - dl,
                f.top - dt,
                f.width() + dl + dr,
                f.height() + dt + db,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
            if ok == 0 {
                log!("swap: could not move \"{}\" (an elevated window needs StackFan to run as admin)", win::title(hwnd));
                return false;
            }
        }
        if place.maximized {
            ShowWindow(hwnd, SW_MAXIMIZE);
        }
    }
    true
}

/// Swaps FancyZones' zone properties between the two windows.
fn swap_zone_props(a: HWND, b: HWND) {
    for name in ZONE_PROPS {
        let n = wide(name);
        unsafe {
            let (va, vb) = (GetPropW(a, n.as_ptr()), GetPropW(b, n.as_ptr()));
            if va.is_null() && vb.is_null() {
                continue;
            }
            log!("swap: {name} {:?} <-> {:?}", va as usize, vb as usize);
            set_prop(a, &n, vb);
            set_prop(b, &n, va);
        }
    }
}

unsafe fn set_prop(hwnd: HWND, name: &[u16], value: HANDLE) {
    unsafe {
        if value.is_null() {
            RemovePropW(hwnd, name.as_ptr());
        } else {
            SetPropW(hwnd, name.as_ptr(), value);
        }
    }
}
