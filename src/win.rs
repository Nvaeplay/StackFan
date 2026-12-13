//! Small Win32 helpers shared by the other modules.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, RECT};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET, FF_SWISS, FW_SEMIBOLD, HBRUSH, HFONT,
    OUT_DEFAULT_PRECIS, VARIABLE_PITCH,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, IDC_ARROW, LoadCursorW, RegisterClassExW,
    WNDCLASSEXW, WNDPROC,
};

use crate::geom::Rect;

/// UTF-16, nul-terminated.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A GDI COLORREF (0x00BBGGRR).
pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

pub fn window_rect(hwnd: HWND) -> Option<Rect> {
    let mut r: RECT = unsafe { zeroed() };
    (unsafe { GetWindowRect(hwnd, &mut r) } != 0).then(|| Rect::from(r))
}

/// The visible frame of a window, without the invisible resize borders that
/// GetWindowRect includes on Windows 10/11.
pub fn frame_bounds(hwnd: HWND) -> Option<Rect> {
    let mut r: RECT = unsafe { zeroed() };
    let hr = unsafe {
        DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS as _, &mut r as *mut RECT as *mut c_void, size_of::<RECT>() as u32)
    };
    if hr == 0 { Some(Rect::from(r)) } else { window_rect(hwnd) }
}

/// Cloaked windows are "visible" but not shown: other virtual desktops,
/// suspended UWP apps, and similar.
pub fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    let hr = unsafe {
        DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as _, &mut cloaked as *mut u32 as *mut c_void, size_of::<u32>() as u32)
    };
    hr == 0 && cloaked != 0
}

pub fn title(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

pub fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Segoe UI Semibold at `px` pixels (already DPI-scaled). The caller deletes it.
pub fn ui_font(px: f32) -> HFONT {
    unsafe {
        CreateFontW(
            -px.round() as i32,
            0,
            0,
            0,
            FW_SEMIBOLD as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as _,
            OUT_DEFAULT_PRECIS as _,
            CLIP_DEFAULT_PRECIS as _,
            CLEARTYPE_QUALITY as _,
            (VARIABLE_PITCH | FF_SWISS) as _,
            wide("Segoe UI").as_ptr(),
        )
    }
}

/// Registers a window class with an arrow cursor and returns its name.
pub fn register_class(hinst: HINSTANCE, name: &str, proc: WNDPROC, background: HBRUSH) -> Vec<u16> {
    let class = wide(name);
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: proc,
            hInstance: hinst,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: background,
            lpszClassName: class.as_ptr(),
            ..zeroed()
        };
        RegisterClassExW(&wc);
    }
    class
}

/// Signed x and y from a mouse message's LPARAM.
pub fn point_from_lparam(lparam: isize) -> (i32, i32) {
    ((lparam & 0xFFFF) as u16 as i16 as i32, ((lparam >> 16) & 0xFFFF) as u16 as i16 as i32)
}
