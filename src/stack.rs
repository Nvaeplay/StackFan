//! Finding the app windows stacked beneath a window, and moving one into its place.


use std::mem::{size_of, zeroed};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GA_ROOT, GW_OWNER, GWL_EXSTYLE, GetAncestor, GetCursorPos, GetPropW, GetWindow, GetWindowLongPtrW,
    GetWindowThreadProcessId, HWND_TOP, IsIconic, IsWindowVisible, IsZoomed, RemovePropW, SW_MAXIMIZE, SW_RESTORE,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, GetWindowPlacement,
    SetPropW, SetWindowPlacement, SetWindowPos, ShowWindow, WINDOWPLACEMENT, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WindowFromPoint,
};

use crate::geom::{Rect, overlap_ratio};
use crate::log;
use crate::win::{self, wide};

/// Windows count as "beneath" the target when they cover at least this much of
/// the smaller of the two. FancyZones windows in the same zone overlap fully.
pub const MIN_OVERLAP: f32 = 0.5;

/// Desktop and taskbar windows, which never take part in the fan.
const SHELL_CLASSES: &[&str] = &["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"];

pub struct WinInfo {
    pub hwnd: HWND,
    pub frame: Rect,
    pub title: String,
}

/// The top-level window at a screen point.
pub fn window_at(x: i32, y: i32) -> Option<HWND> {
    unsafe {
        let hwnd = WindowFromPoint(POINT { x, y });
        if hwnd.is_null() {
            return None;
        }
        let root = GetAncestor(hwnd, GA_ROOT);
        Some(if root.is_null() { hwnd } else { root })
    }
}

/// Roughly the windows Alt+Tab would show: visible, on this desktop, not
/// minimized, not a tool window or owned popup, and not part of the shell.
pub fn is_switchable(hwnd: HWND) -> bool {
    unsafe { IsIconic(hwnd) == 0 && is_app_window(hwnd) }
}

/// The windows the taskbar shows buttons for: like `is_switchable`, but
/// minimized windows count too.
pub fn is_app_window(hwnd: HWND) -> bool {
    unsafe {
        if IsWindowVisible(hwnd) == 0 || win::is_cloaked(hwnd) {
            return false;
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if ex & WS_EX_NOACTIVATE != 0 {
            return false;
        }
        if ex & WS_EX_APPWINDOW == 0 && (ex & WS_EX_TOOLWINDOW != 0 || !GetWindow(hwnd, GW_OWNER).is_null()) {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == GetCurrentProcessId() {
            return false;
        }
    }
    if win::title(hwnd).is_empty() || SHELL_CLASSES.contains(&win::class_name(hwnd).as_str()) {
        return false;
    }
    win::frame_bounds(hwnd).is_some_and(|r| !r.is_empty())
}

/// All top-level windows, topmost first.
pub fn windows_in_z_order() -> Vec<HWND> {
    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> windows_sys::Win32::Foundation::BOOL {
        unsafe { (*(lparam as *mut Vec<HWND>)).push(hwnd) };
        1
    }
    let mut all: Vec<HWND> = Vec::new();
    unsafe { EnumWindows(Some(collect), &mut all as *mut Vec<HWND> as LPARAM) };
    all
}

/// App windows below `target` in z-order that overlap it, nearest first.
pub fn stack_beneath(target: HWND, max: usize) -> Vec<WinInfo> {
    let Some(target_frame) = win::frame_bounds(target) else { return Vec::new() };
    windows_in_z_order()
        .into_iter()
        .skip_while(|&h| h != target)
        .skip(1)
        .filter(|&h| is_switchable(h))
        .filter_map(|hwnd| {
            let frame = win::frame_bounds(hwnd)?;
            (overlap_ratio(&target_frame, &frame) >= MIN_OVERLAP).then(|| WinInfo { hwnd, frame, title: win::title(hwnd) })
        })
        .take(max)
        .collect()
}

/// How a window picked from the fan comes forward.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    /// It takes the circled window's place and size (for FancyZones, where
    /// the windows in one zone share it).
    TakePlace,
    /// It comes to the front at its own size, place and maximized state.
    KeepSize,
}

/// Brings `hwnd`, picked from the fan opened over `target`, to the front of
/// the z-order the way `pick` says. Doesn't activate it; the caller does.
pub fn bring_forward(hwnd: HWND, target: HWND, pick: Pick) {
    match pick {
        Pick::TakePlace => {
            remember_place(hwnd);
            place_like(hwnd, target);
        }
        Pick::KeepSize => unsafe {
            // The fan lists only windows that aren't minimized, but one may
            // have been minimized since it opened. SW_SHOWNOACTIVATE puts it
            // back as it was, maximized or not.
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            // Raised here too, so it comes to the front even if Windows
            // refuses the caller's SetForegroundWindow.
            SetWindowPos(hwnd, HWND_TOP, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
        },
    }
}

/// A window's visible frame and maximized state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub frame: Rect,
    pub maximized: bool,
}

pub fn place_of(hwnd: HWND) -> Option<Place> {
    Some(Place { frame: win::frame_bounds(hwnd)?, maximized: unsafe { IsZoomed(hwnd) } != 0 })
}

/// Moves `hwnd` so its visible frame is `place`'s, keeping its z-order.
/// Accounts for the window's own invisible borders. False if it can't be moved.
pub fn put(hwnd: HWND, place: Place) -> bool {
    unsafe {
        if IsZoomed(hwnd) != 0 || IsIconic(hwnd) != 0 {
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
                log!("could not move \"{}\" (an elevated window needs StackFan to run as admin)", win::title(hwnd));
                return false;
            }
        }
        if place.maximized {
            ShowWindow(hwnd, SW_MAXIMIZE);
        }
    }
    true
}

/// Window properties holding a window's own place from before StackFan first
/// moved it. Kept on the window itself, like FancyZones' RestoreSize: they go
/// away with it, can't be mistaken for a later window given the same handle,
/// and outlive a StackFan restart. `SAVED` is 1, or 3 if it was maximized; the
/// others pack two coordinates each. A maximized window's frame is the whole
/// monitor, so its size when not maximized is kept too (`GetWindowPlacement`'s
/// normal position, in its own coordinates).
const SAVED: &str = "StackFan_OwnPlace";
const SAVED_TOP_LEFT: &str = "StackFan_OwnPlace_TL";
const SAVED_BOTTOM_RIGHT: &str = "StackFan_OwnPlace_BR";
const SAVED_NORMAL_TOP_LEFT: &str = "StackFan_OwnPlace_NormalTL";
const SAVED_NORMAL_BOTTOM_RIGHT: &str = "StackFan_OwnPlace_NormalBR";
const SAVED_PROPS: [&str; 5] =
    [SAVED, SAVED_TOP_LEFT, SAVED_BOTTOM_RIGHT, SAVED_NORMAL_TOP_LEFT, SAVED_NORMAL_BOTTOM_RIGHT];

fn pack(a: i32, b: i32) -> isize {
    ((a as u32 as u64) << 32 | b as u32 as u64) as isize
}

fn unpack(v: isize) -> (i32, i32) {
    (((v as u64) >> 32) as u32 as i32, v as u64 as u32 as i32)
}

/// Notes `hwnd`'s own place, unless StackFan already did before moving it.
pub fn remember_place(hwnd: HWND) {
    if remembered_place(hwnd).is_some() {
        return;
    }
    let Some(p) = place_of(hwnd) else { return };
    let set = |name: &str, (a, b): (i32, i32)| unsafe { SetPropW(hwnd, wide(name).as_ptr(), pack(a, b) as _) };
    set(SAVED_TOP_LEFT, (p.frame.left, p.frame.top));
    set(SAVED_BOTTOM_RIGHT, (p.frame.right, p.frame.bottom));
    if p.maximized
        && let Some(n) = normal_position(hwnd)
    {
        set(SAVED_NORMAL_TOP_LEFT, (n.left, n.top));
        set(SAVED_NORMAL_BOTTOM_RIGHT, (n.right, n.bottom));
    }
    unsafe { SetPropW(hwnd, wide(SAVED).as_ptr(), (1 | (p.maximized as isize) << 1) as _) };
}

/// Notes `place` as `hwnd`'s own place (tiling: the frame it had when a drag
/// started), unless StackFan already noted one.
pub fn remember_place_as(hwnd: HWND, p: Place) {
    if remembered_place(hwnd).is_some() {
        return;
    }
    let set = |name: &str, (a, b): (i32, i32)| unsafe { SetPropW(hwnd, wide(name).as_ptr(), pack(a, b) as _) };
    set(SAVED_TOP_LEFT, (p.frame.left, p.frame.top));
    set(SAVED_BOTTOM_RIGHT, (p.frame.right, p.frame.bottom));
    unsafe { SetPropW(hwnd, wide(SAVED).as_ptr(), 1 as _) };
}

/// Forgets the place `remember_place` noted, without moving the window.
pub fn forget_place(hwnd: HWND) {
    for name in SAVED_PROPS {
        unsafe { RemovePropW(hwnd, wide(name).as_ptr()) };
    }
}

/// The place `remember_place` noted for `hwnd`, if any, and for a maximized
/// window its normal position.
pub fn remembered_place(hwnd: HWND) -> Option<(Place, Option<Rect>)> {
    let get = |name: &str| unsafe { GetPropW(hwnd, wide(name).as_ptr()) as isize };
    let flags = get(SAVED);
    if flags & 1 == 0 {
        return None;
    }
    let rect = |tl: &str, br: &str| {
        let ((left, top), (right, bottom)) = (unpack(get(tl)), unpack(get(br)));
        Rect { left, top, right, bottom }
    };
    let place = Place { frame: rect(SAVED_TOP_LEFT, SAVED_BOTTOM_RIGHT), maximized: flags & 2 != 0 };
    let normal = rect(SAVED_NORMAL_TOP_LEFT, SAVED_NORMAL_BOTTOM_RIGHT);
    Some((place, (place.maximized && !normal.is_empty()).then_some(normal)))
}

/// Puts `hwnd` back in the place `remember_place` noted and forgets it. False
/// if there was none or it can't be moved.
pub fn restore_place(hwnd: HWND) -> bool {
    let Some((place, normal)) = remembered_place(hwnd) else { return false };
    let ok = match normal {
        // Back to its own size first, then maximized on the monitor that size
        // is on, which is the one it was maximized on.
        Some(n) => unsafe {
            let mut wp: WINDOWPLACEMENT = zeroed();
            wp.length = size_of::<WINDOWPLACEMENT>() as u32;
            GetWindowPlacement(hwnd, &mut wp) != 0 && {
                wp.rcNormalPosition = RECT { left: n.left, top: n.top, right: n.right, bottom: n.bottom };
                wp.showCmd = SW_SHOWNOACTIVATE as u32;
                wp.flags = 0;
                let ok = SetWindowPlacement(hwnd, &wp) != 0;
                ShowWindow(hwnd, SW_MAXIMIZE);
                ok
            }
        },
        None => put(hwnd, place),
    };
    for name in SAVED_PROPS {
        unsafe { RemovePropW(hwnd, wide(name).as_ptr()) };
    }
    ok
}

/// `hwnd`'s position when not maximized or minimized, in workspace coordinates.
fn normal_position(hwnd: HWND) -> Option<Rect> {
    unsafe {
        let mut wp: WINDOWPLACEMENT = zeroed();
        wp.length = size_of::<WINDOWPLACEMENT>() as u32;
        (GetWindowPlacement(hwnd, &mut wp) != 0).then(|| Rect::from(wp.rcNormalPosition))
    }
}

/// Moves `hwnd` so its visible frame matches `target`'s, and maximizes it if
/// `target` is maximized. Accounts for each window's own invisible borders.
pub fn place_like(hwnd: HWND, target: HWND) {
    unsafe {
        let target_maximized = IsZoomed(target) != 0;
        if IsZoomed(hwnd) != 0 || IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        let (Some(tf), Some(wr), Some(wf)) = (win::frame_bounds(target), win::window_rect(hwnd), win::frame_bounds(hwnd)) else {
            return;
        };
        let (dl, dt) = (wf.left - wr.left, wf.top - wr.top);
        let (dr, db) = (wr.right - wf.right, wr.bottom - wf.bottom);
        let ok = SetWindowPos(
            hwnd,
            HWND_TOP,
            tf.left - dl,
            tf.top - dt,
            tf.width() + dl + dr,
            tf.height() + dt + db,
            SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
        if ok == 0 {
            log!("could not move \"{}\" (an elevated window needs StackFan to run as admin)", win::title(hwnd));
        }
        if target_maximized {
            ShowWindow(hwnd, SW_MAXIMIZE);
        }
    }
}

/// `--probe`: logs the window under the cursor and the stack beneath it.
pub fn probe() {
    let mut pt = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut pt) };
    let Some(target) = window_at(pt.x, pt.y) else {
        log!("probe: no window at ({}, {})", pt.x, pt.y);
        return;
    };
    log!(
        "probe: cursor ({}, {}) over \"{}\" [{}] switchable={} frame={:?}",
        pt.x,
        pt.y,
        win::title(target),
        win::class_name(target),
        is_switchable(target),
        win::frame_bounds(target)
    );
    for (i, w) in stack_beneath(target, usize::MAX).iter().enumerate() {
        log!("probe:   {}. \"{}\" [{}] frame={:?}", i + 1, w.title, win::class_name(w.hwnd), w.frame);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_coordinates_read_back_including_negative_ones() {
        for (a, b) in [(0, 0), (-1440, -352), (3840, 1600), (i32::MIN, i32::MAX), (-1, 1)] {
            assert_eq!(unpack(pack(a, b)), (a, b));
        }
    }

    fn r(left: i32, top: i32, w: i32, h: i32) -> Rect {
        Rect { left, top, right: left + w, bottom: top + h }
    }

    /// Windows kept at their own sizes still count as beneath the circled one
    /// when at least half of the smaller of the two is under the other.
    #[test]
    fn nested_windows_of_any_size_count_as_beneath() {
        let front = r(100, 75, 900, 600);
        // Small, fully inside.
        assert!(overlap_ratio(&front, &r(230, 200, 550, 350)) >= MIN_OVERLAP);
        // Tall and narrow, sticking out below.
        assert!(overlap_ratio(&front, &r(450, 130, 250, 500)) >= MIN_OVERLAP);
        // Bigger than the front one (maximized behind it).
        assert!(overlap_ratio(&front, &r(0, 0, 3840, 1600)) >= MIN_OVERLAP);
        // Only 40% of it under the front window: left out.
        assert!(overlap_ratio(&front, &r(840, 350, 400, 300)) < MIN_OVERLAP);
    }
}
