//! A brief on-screen note near the cursor, shown when a gesture toggles a
//! setting. Click-through; it fades out on its own.

use std::cell::{Cell, RefCell};
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::time::Instant;

use windows_sys::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateCompatibleDC, CreateSolidBrush, DT_CALCRECT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC,
    DeleteObject, DrawTextW, EndPaint, FillRect, GetMonitorInfoW, HFONT, InvalidateRect, MONITOR_DEFAULTTONEAREST,
    MONITORINFO, MonitorFromPoint, PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetClientRect, HTTRANSPARENT, HWND_TOPMOST, KillTimer, LWA_ALPHA, SW_HIDE,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow, WM_NCHITTEST,
    WM_PAINT, WM_TIMER, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::win::{self, rgb, wide};

/// Fully visible for this long, then fades out over FADE_MS.
const HOLD_MS: f32 = 800.0;
const FADE_MS: f32 = 250.0;
const ALPHA: f32 = 235.0;
const FRAME_MS: u32 = 15;
const TIMER_ID: usize = 1;

const BG: COLORREF = rgb(24, 24, 24);
const FG: COLORREF = rgb(240, 240, 240);
const ON: COLORREF = rgb(76, 194, 112);
const OFF: COLORREF = rgb(120, 120, 120);

struct Note {
    text: Vec<u16>,
    on: bool,
    font: HFONT,
    scale: f32,
    shown: Instant,
}

thread_local! {
    static WINDOW: Cell<HWND> = const { Cell::new(null_mut()) };
    static NOTE: RefCell<Option<Note>> = const { RefCell::new(None) };
}

/// Creates the (hidden) note window. Call once on the UI thread.
pub fn init(hinst: HINSTANCE) {
    unsafe {
        let class = win::register_class(hinst, "StackFanOsd", Some(osd_proc), null_mut());
        let ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE;
        let hwnd = CreateWindowExW(ex, class.as_ptr(), null(), WS_POPUP, 0, 0, 0, 0, null_mut(), null_mut(), hinst, null());
        WINDOW.set(hwnd);
    }
}

/// Shows `text` just above screen point (x, y), with a green (on) or gray (off) marker.
pub fn show(text: &str, on: bool, x: i32, y: i32) {
    let hwnd = WINDOW.get();
    if hwnd.is_null() {
        return;
    }
    unsafe {
        let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(monitor, &mut mi);
        let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let scale = dpi_x as f32 / 96.0;

        let font = win::ui_font(14.0 * scale);
        let text = wide(text);
        let dc = CreateCompatibleDC(null_mut());
        let old = SelectObject(dc, font);
        let mut measure = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        DrawTextW(dc, text.as_ptr(), -1, &mut measure, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
        SelectObject(dc, old);
        DeleteDC(dc);

        let px = |v: f32| (v * scale).round() as i32;
        let w = measure.right + px(14.0) * 2 + px(4.0);
        let h = measure.bottom + px(8.0) * 2;
        let work = mi.rcWork;
        let left = (x - w / 2).clamp(work.left, (work.right - w).max(work.left));
        let mut top = y - h - px(28.0);
        if top < work.top {
            top = y + px(28.0);
        }

        if let Some(prev) = NOTE.with_borrow_mut(|n| n.replace(Note { text, on, font, scale, shown: Instant::now() })) {
            DeleteObject(prev.font);
        }
        SetLayeredWindowAttributes(hwnd, 0, ALPHA as u8, LWA_ALPHA);
        SetWindowPos(hwnd, HWND_TOPMOST, left, top, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        InvalidateRect(hwnd, null(), 0);
        SetTimer(hwnd, TIMER_ID, FRAME_MS, None);
    }
}

unsafe fn paint(hwnd: HWND) {
    unsafe {
        let mut ps: PAINTSTRUCT = zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        NOTE.with_borrow(|n| {
            let Some(n) = n else { return };
            let mut rc: RECT = zeroed();
            GetClientRect(hwnd, &mut rc);
            let fill = |r: RECT, c: COLORREF| {
                let brush = CreateSolidBrush(c);
                FillRect(hdc, &r, brush);
                DeleteObject(brush);
            };
            fill(rc, BG);
            let stripe = (4.0 * n.scale).round() as i32;
            fill(RECT { right: rc.left + stripe, ..rc }, if n.on { ON } else { OFF });
            let old = SelectObject(hdc, n.font);
            SetBkMode(hdc, TRANSPARENT as _);
            SetTextColor(hdc, FG);
            let mut text_rc = RECT { left: rc.left + stripe + (14.0 * n.scale).round() as i32, ..rc };
            DrawTextW(hdc, n.text.as_ptr(), -1, &mut text_rc, DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
            SelectObject(hdc, old);
        });
        EndPaint(hwnd, &ps);
    }
}

unsafe extern "system" fn osd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_PAINT => {
            unsafe { paint(hwnd) };
            0
        }
        WM_TIMER if wparam == TIMER_ID => {
            let el = NOTE.with_borrow(|n| n.as_ref().map(|n| n.shown.elapsed().as_secs_f32() * 1000.0));
            unsafe {
                match el {
                    Some(el) if el < HOLD_MS => {}
                    Some(el) if el < HOLD_MS + FADE_MS => {
                        let a = ALPHA * (1.0 - (el - HOLD_MS) / FADE_MS);
                        SetLayeredWindowAttributes(hwnd, 0, a as u8, LWA_ALPHA);
                    }
                    _ => {
                        KillTimer(hwnd, TIMER_ID);
                        ShowWindow(hwnd, SW_HIDE);
                    }
                }
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
