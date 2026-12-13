//! Finding the app windows stacked beneath a window, and moving one into its place.


use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GA_ROOT, GW_OWNER, GWL_EXSTYLE, GetAncestor, GetCursorPos, GetWindow, GetWindowLongPtrW,
    GetWindowThreadProcessId, HWND_TOP, IsIconic, IsWindowVisible, IsZoomed, SW_MAXIMIZE, SW_RESTORE,
    SWP_NOACTIVATE, SWP_NOOWNERZORDER, SetWindowPos, ShowWindow, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WindowFromPoint,
};

use crate::geom::{Rect, overlap_ratio};
use crate::log;
use crate::win;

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
