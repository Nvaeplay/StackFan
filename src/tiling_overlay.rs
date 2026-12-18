//! The little UI tiling draws itself: the highlight of the slot a dragged
//! window would take, and the tab strip above a tab group. Real windows are
//! never reparented; a tab strip is StackFan's own window, owned by the
//! group's active window so it stays just above it in the z-order.

// Test access below serves the fixtures, which need the `tiling` feature.
#![cfg_attr(all(test, not(feature = "tiling")), allow(dead_code))]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::mem::zeroed;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW,
    EndPaint, FillRect, HFONT, InvalidateRect, PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetCursorPos, HTTRANSPARENT,
    HWND_TOPMOST, IsWindow, LWA_ALPHA, MA_NOACTIVATE, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetLayeredWindowAttributes,
    SetWindowPos, ShowWindow, WM_CAPTURECHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_NCHITTEST, WM_PAINT, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::geom::Rect;
use crate::win::{self, rgb, wide};

/// Class names: the engine skips these when looking for the window under the pointer.
pub const HIGHLIGHT_CLASS: &str = "StackFanTilingHighlight";
pub const STRIP_CLASS: &str = "StackFanTilingTabs";

const ACCENT: COLORREF = rgb(56, 132, 255);
const ACCENT_EDGE: COLORREF = rgb(160, 200, 255);
/// A drop that can't fit: the window it was meant for, in red.
const REFUSED: COLORREF = rgb(196, 43, 28);
const REFUSED_EDGE: COLORREF = rgb(255, 150, 140);
const STRIP_BG: COLORREF = rgb(32, 32, 36);
const TAB_BG: COLORREF = rgb(52, 52, 58);
const TAB_ACTIVE: COLORREF = rgb(56, 132, 255);
const TAB_FG: COLORREF = rgb(235, 235, 240);
/// The highlight is see-through so the windows making way show beneath it.
const HIGHLIGHT_ALPHA: u8 = 96;
/// A press on a tab dragged this far (px) tears the tab off.
const TEAR_PX: i32 = 12;
/// Tab strip height at 96 DPI.
pub const STRIP_H_96: i32 = 28;

/// What a tab strip reports to the engine (run later, from its pump).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StripAction {
    Select(isize),
    TearOff(isize, (i32, i32)),
}

struct Strip {
    hwnd: HWND,
    tabs: Vec<(isize, Vec<u16>)>,
    active: isize,
    font: HFONT,
}

struct Press {
    strip: HWND,
    tab: isize,
    at: (i32, i32),
}

thread_local! {
    static HINST: Cell<HINSTANCE> = const { Cell::new(null_mut()) };
    static HIGHLIGHT: Cell<HWND> = const { Cell::new(null_mut()) };
    static HIGHLIGHT_KIND: Cell<Mark> = const { Cell::new(Mark::Slot) };
    /// The outline of the area a pair grows to, when it grows.
    static AREA: Cell<HWND> = const { Cell::new(null_mut()) };
    /// Group id -> its strip.
    static STRIPS: RefCell<HashMap<u32, Strip>> = RefCell::new(HashMap::new());
    static PRESS: RefCell<Option<Press>> = const { RefCell::new(None) };
    static ACTIONS: RefCell<Vec<StripAction>> = const { RefCell::new(Vec::new()) };
    static REGISTERED: Cell<bool> = const { Cell::new(false) };
}

pub fn init(hinst: HINSTANCE) {
    HINST.set(hinst);
    if !REGISTERED.replace(true) {
        win::register_class(hinst, HIGHLIGHT_CLASS, Some(highlight_proc), null_mut());
        win::register_class(hinst, STRIP_CLASS, Some(strip_proc), null_mut());
    }
}

/// The highlight window, created on first use on the calling thread's desktop.
fn highlight() -> HWND {
    let h = HIGHLIGHT.get();
    if !h.is_null() && unsafe { IsWindow(h) } != 0 {
        return h;
    }
    let ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE;
    let h = unsafe {
        CreateWindowExW(ex, wide(HIGHLIGHT_CLASS).as_ptr(), null(), WS_POPUP, 0, 0, 0, 0, null_mut(), null_mut(), HINST.get(), null())
    };
    unsafe { SetLayeredWindowAttributes(h, 0, HIGHLIGHT_ALPHA, LWA_ALPHA) };
    HIGHLIGHT.set(h);
    h
}

/// What the highlight marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// The slot a release gives the dragged window (blue).
    Slot,
    /// A window the dragged one can't dock onto there (red).
    Refused,
}

/// Shows the slot a release would give the dragged window.
pub fn show_highlight(r: Rect) {
    show_mark(r, Mark::Slot);
}

/// Shows that a drop there can't fit.
pub fn show_refused(r: Rect) {
    show_mark(r, Mark::Refused);
}

/// What the highlight shows now (tests).
#[cfg(test)]
pub fn mark() -> Option<Mark> {
    highlight_rect().map(|_| HIGHLIGHT_KIND.get())
}

fn show_mark(r: Rect, kind: Mark) {
    HIGHLIGHT_KIND.set(kind);
    let h = highlight();
    unsafe {
        SetWindowPos(h, HWND_TOPMOST, r.left, r.top, r.width(), r.height(), SWP_NOACTIVATE | SWP_SHOWWINDOW);
        InvalidateRect(h, null(), 0);
    }
}

/// Forgets a press on a tab strip (refresh). The capture is released only
/// when one of our strips holds it; anyone else's is left alone.
pub fn cancel_press() {
    let Some(p) = PRESS.take() else { return };
    let held = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetCapture() };
    if !held.is_null() && held == p.strip {
        unsafe { ReleaseCapture() };
    }
    ACTIONS.with_borrow_mut(|a| a.clear());
}

pub fn hide_highlight() {
    hide_area();
    let h = HIGHLIGHT.get();
    if !h.is_null() {
        unsafe { ShowWindow(h, SW_HIDE) };
    }
}

#[cfg(test)]
/// Where the highlight is now (tests).
pub fn highlight_rect() -> Option<Rect> {
    let h = HIGHLIGHT.get();
    if h.is_null() || unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(h) } == 0 {
        return None;
    }
    win::window_rect(h)
}

unsafe extern "system" fn highlight_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_PAINT => unsafe {
            let mut ps: PAINTSTRUCT = zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc: RECT = zeroed();
            GetClientRect(hwnd, &mut rc);
            let (fill_c, edge_c) = match HIGHLIGHT_KIND.get() {
                Mark::Slot => (ACCENT, ACCENT_EDGE),
                Mark::Refused => (REFUSED, REFUSED_EDGE),
            };
            let edge = CreateSolidBrush(edge_c);
            FillRect(hdc, &rc, edge);
            DeleteObject(edge);
            let b = (4 * GetDpiForWindow(hwnd).max(96) as i32) / 96;
            let inner = RECT { left: rc.left + b, top: rc.top + b, right: rc.right - b, bottom: rc.bottom - b };
            let fill = CreateSolidBrush(fill_c);
            FillRect(hdc, &inner, fill);
            DeleteObject(fill);
            EndPaint(hwnd, &ps);
            0
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// The strip height for a window on the monitor at DPI `dpi`.
pub fn strip_height(dpi: u32) -> i32 {
    STRIP_H_96 * dpi.max(96) as i32 / 96
}

/// Shows (or updates) the strip of group `group` over `r`, owned by `active`.
pub fn show_strip(group: u32, r: Rect, tabs: &[(isize, String)], active: isize) {
    let tabs: Vec<(isize, Vec<u16>)> = tabs.iter().map(|(h, t)| (*h, wide(t))).collect();
    STRIPS.with_borrow_mut(|strips| {
        // A strip is owned by the active window; a new active one needs a new strip.
        if let Some(s) = strips.get(&group)
            && (s.active != active || unsafe { IsWindow(s.hwnd) } == 0)
        {
            let s = strips.remove(&group).unwrap();
            unsafe {
                DestroyWindow(s.hwnd);
                DeleteObject(s.font);
            }
        }
        let s = strips.entry(group).or_insert_with(|| unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                wide(STRIP_CLASS).as_ptr(),
                null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                active as HWND,
                null_mut(),
                HINST.get(),
                null(),
            );
            let font = win::ui_font(13.0 * GetDpiForWindow(hwnd).max(96) as f32 / 96.0);
            Strip { hwnd, tabs: Vec::new(), active, font }
        });
        s.tabs = tabs;
        unsafe {
            SetWindowPos(s.hwnd, null_mut(), r.left, r.top, r.width(), r.height(), SWP_NOACTIVATE | SWP_SHOWWINDOW);
            InvalidateRect(s.hwnd, null(), 0);
        }
    });
}

/// Removes the strips of groups not in `keep`.
pub fn retain_strips(keep: &[u32]) {
    STRIPS.with_borrow_mut(|strips| {
        strips.retain(|g, s| {
            let k = keep.contains(g);
            if !k {
                unsafe {
                    DestroyWindow(s.hwnd);
                    DeleteObject(s.font);
                }
            }
            k
        })
    });
}

#[cfg(test)]
/// The strips shown now, as (group, window rect) (tests and the engine's skip list).
pub fn strips() -> Vec<(u32, HWND)> {
    STRIPS.with_borrow(|s| s.iter().map(|(g, s)| (*g, s.hwnd)).collect())
}

/// Clicks and tear-offs since the last call.
pub fn take_actions() -> Vec<StripAction> {
    ACTIONS.with_borrow_mut(std::mem::take)
}

#[cfg(test)]
/// Same as a click on a tab or a drag out of the strip (tests).
pub fn push_action(a: StripAction) {
    ACTIONS.with_borrow_mut(|v| v.push(a));
}

fn tab_at(hwnd: HWND, x: i32) -> Option<isize> {
    STRIPS.with_borrow(|strips| {
        let s = strips.values().find(|s| s.hwnd == hwnd)?;
        let mut rc: RECT = unsafe { zeroed() };
        unsafe { GetClientRect(hwnd, &mut rc) };
        let n = s.tabs.len().max(1) as i32;
        let i = (x.max(0) * n / (rc.right - rc.left).max(1)).min(n - 1);
        s.tabs.get(i as usize).map(|t| t.0)
    })
}

fn cursor() -> (i32, i32) {
    let mut p = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

unsafe extern "system" fn strip_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_LBUTTONDOWN => {
            let (x, _) = win::point_from_lparam(lparam);
            if let Some(tab) = tab_at(hwnd, x) {
                PRESS.set(Some(Press { strip: hwnd, tab, at: cursor() }));
                unsafe { SetCapture(hwnd) };
            }
            0
        }
        WM_MOUSEMOVE => {
            let pt = cursor();
            let tear = PRESS.with_borrow(|p| {
                p.as_ref().filter(|p| p.strip == hwnd && ((pt.0 - p.at.0).abs() > TEAR_PX || (pt.1 - p.at.1).abs() > TEAR_PX)).map(|p| p.tab)
            });
            if let Some(tab) = tear {
                PRESS.set(None);
                unsafe { ReleaseCapture() };
                ACTIONS.with_borrow_mut(|a| a.push(StripAction::TearOff(tab, pt)));
                crate::tiling::wake();
            }
            0
        }
        WM_LBUTTONUP => {
            if let Some(p) = PRESS.take() {
                unsafe { ReleaseCapture() };
                ACTIONS.with_borrow_mut(|a| a.push(StripAction::Select(p.tab)));
                crate::tiling::wake();
            }
            0
        }
        WM_CAPTURECHANGED => {
            PRESS.set(None);
            0
        }
        WM_PAINT => unsafe {
            let mut ps: PAINTSTRUCT = zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc: RECT = zeroed();
            GetClientRect(hwnd, &mut rc);
            let fill = |r: &RECT, c: COLORREF| {
                let b = CreateSolidBrush(c);
                FillRect(hdc, r, b);
                DeleteObject(b);
            };
            fill(&rc, STRIP_BG);
            STRIPS.with_borrow(|strips| {
                let Some(s) = strips.values().find(|s| s.hwnd == hwnd) else { return };
                let n = s.tabs.len().max(1) as i32;
                let w = rc.right - rc.left;
                let old = SelectObject(hdc, s.font);
                SetBkMode(hdc, TRANSPARENT as _);
                SetTextColor(hdc, TAB_FG);
                for (i, (h, title)) in s.tabs.iter().enumerate() {
                    let i = i as i32;
                    let tab = RECT { left: rc.left + w * i / n + 1, top: rc.top + 2, right: rc.left + w * (i + 1) / n - 1, bottom: rc.bottom };
                    fill(&tab, if *h == s.active { TAB_ACTIVE } else { TAB_BG });
                    let mut text = RECT { left: tab.left + 8, right: tab.right - 6, ..tab };
                    DrawTextW(hdc, title.as_ptr(), -1, &mut text, DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
                }
                SelectObject(hdc, old);
            });
            EndPaint(hwnd, &ps);
            0
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Outlines the area a pair of windows grows to (it's bigger than the window
/// it docks onto), so the growth is plain to see before the release.
pub fn show_area(r: Rect) {
    let mut h = AREA.get();
    unsafe {
        if h.is_null() || IsWindow(h) == 0 {
            let ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE;
            h = CreateWindowExW(ex, wide(HIGHLIGHT_CLASS).as_ptr(), null(), WS_POPUP, 0, 0, 0, 0, null_mut(), null_mut(), HINST.get(), null());
            SetLayeredWindowAttributes(h, 0, 200, LWA_ALPHA);
            AREA.set(h);
        }
        // A frame: the window's region is the rect less its inside.
        use windows_sys::Win32::Graphics::Gdi::{CombineRgn, CreateRectRgn, RGN_DIFF, SetWindowRgn};
        let b = (3 * GetDpiForWindow(h).max(96) as i32) / 96;
        let (w, hh) = (r.width(), r.height());
        let outer = CreateRectRgn(0, 0, w, hh);
        let inner = CreateRectRgn(b, b, w - b, hh - b);
        CombineRgn(outer, outer, inner, RGN_DIFF);
        DeleteObject(inner);
        SetWindowRgn(h, outer, 1);
        SetWindowPos(h, HWND_TOPMOST, r.left, r.top, w, hh, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        InvalidateRect(h, null(), 0);
    }
}

pub fn hide_area() {
    let h = AREA.get();
    if !h.is_null() {
        unsafe { ShowWindow(h, SW_HIDE) };
    }
}

/// Where the growth outline is (tests).
#[cfg(test)]
pub fn area_rect() -> Option<Rect> {
    let h = AREA.get();
    if h.is_null() || unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(h) } == 0 {
        return None;
    }
    win::window_rect(h)
}
