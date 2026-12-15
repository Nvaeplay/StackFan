//! Pictures of app windows taken while they're on screen, so the launcher can
//! show a minimized window as it last looked. DWM's live thumbnail of a
//! minimized window is only its title bar.
//!
//! A worker thread takes them with `PrintWindow`: the foreground window once it
//! has been in front for a moment and again every few seconds, and a window
//! the moment its minimize button is pressed (the hook sees the press before
//! the window does, and the window minimizes on release). Pictures are scaled
//! down to card size and dropped when their window closes.

use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GdiFlush, GetDC, GetMonitorInfoW, HALFTONE, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromWindow, ReleaseDC, SRCCOPY, SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchBlt,
};
use windows_sys::Win32::Storage::Xps::PrintWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_STYLE, GetForegroundWindow, GetWindowLongPtrW, HTMINBUTTON, IsHungAppWindow, IsIconic, IsWindow,
    PW_RENDERFULLCONTENT, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_NCHITTEST, WS_CAPTION,
};

use crate::geom::Rect;
use crate::{fan, log, stack, win};

/// Longest side of a stored picture, in pixels: about a large card.
const MAX_SIDE: i32 = 640;
/// How often the foreground window's picture is refreshed.
const REFRESH: Duration = Duration::from_secs(4);
/// How often the worker looks at the foreground window.
const TICK: Duration = Duration::from_secs(1);
/// Pictures of windows that have closed are dropped this often.
const PRUNE: Duration = Duration::from_secs(30);

/// A window's visible frame, scaled down: 32-bit BGRX rows, top-down.
pub struct Snapshot {
    pub w: i32,
    pub h: i32,
    pub data: Vec<u8>,
}

static CACHE: Mutex<Vec<(isize, Instant, Arc<Snapshot>)>> = Mutex::new(Vec::new());
static PRESSES: OnceLock<Mutex<Sender<(i32, i32)>>> = OnceLock::new();

pub fn start() {
    let (tx, rx) = channel();
    if PRESSES.set(Mutex::new(tx)).is_ok() {
        std::thread::spawn(move || worker(rx));
    }
}

/// The last picture of a window, if one was taken.
pub fn get(hwnd: HWND) -> Option<Arc<Snapshot>> {
    let cache = CACHE.lock().ok()?;
    cache.iter().find(|e| e.0 == hwnd as isize).map(|e| e.2.clone())
}

/// A left button press, from the mouse hook. Cheap: the worker does the rest.
pub fn on_left_down(x: i32, y: i32) {
    if let Some(tx) = PRESSES.get().and_then(|t| t.lock().ok()) {
        let _ = tx.send((x, y));
    }
}

fn worker(rx: Receiver<(i32, i32)>) {
    let mut pruned = Instant::now();
    loop {
        match rx.recv_timeout(TICK) {
            Ok((x, y)) => {
                if let Some(h) = stack::window_at(x, y).filter(|&h| on_minimize_button(h, x, y)) {
                    take(h, Duration::ZERO);
                }
            }
            Err(RecvTimeoutError::Timeout) => take(unsafe { GetForegroundWindow() }, REFRESH),
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if pruned.elapsed() >= PRUNE {
            pruned = Instant::now();
            if let Ok(mut cache) = CACHE.lock() {
                cache.retain(|e| unsafe { IsWindow(e.0 as HWND) } != 0);
            }
        }
    }
}

fn on_minimize_button(hwnd: HWND, x: i32, y: i32) -> bool {
    let lparam = ((y as u16 as u32) << 16 | x as u16 as u32) as isize;
    let mut hit = 0usize;
    let ok = unsafe { SendMessageTimeoutW(hwnd, WM_NCHITTEST, 0, lparam, SMTO_ABORTIFHUNG, 100, &mut hit) };
    ok != 0 && hit == HTMINBUTTON as usize
}

/// Takes a picture of `hwnd` unless it has one younger than `max_age`.
fn take(hwnd: HWND, max_age: Duration) {
    if hwnd.is_null() || !worth_taking(hwnd) {
        return;
    }
    let fresh = CACHE
        .lock()
        .ok()
        .is_some_and(|c| c.iter().any(|e| e.0 == hwnd as isize && e.1.elapsed() < max_age));
    if fresh {
        return;
    }
    let Some(snap) = capture(hwnd) else { return };
    if let Ok(mut cache) = CACHE.lock() {
        cache.retain(|e| e.0 != hwnd as isize);
        cache.push((hwnd as isize, Instant::now(), Arc::new(snap)));
    }
}

/// App windows that are showing, answering, and not covering their monitor
/// without a title bar (games and full-screen video, which are left alone).
fn worth_taking(hwnd: HWND) -> bool {
    unsafe {
        if IsIconic(hwnd) != 0 || IsHungAppWindow(hwnd) != 0 || !stack::is_app_window(hwnd) {
            return false;
        }
        let Some(frame) = win::frame_bounds(hwnd) else { return false };
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi);
        let mon = Rect::from(mi.rcMonitor);
        let full_screen = frame.intersect(&mon) == mon;
        !(full_screen && GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_CAPTION != WS_CAPTION)
    }
}

fn capture(hwnd: HWND) -> Option<Snapshot> {
    let wr = win::window_rect(hwnd)?;
    let crop = fan::source_crop(hwnd);
    let (cw, ch) = (crop.right - crop.left, crop.bottom - crop.top);
    if wr.is_empty() || cw <= 0 || ch <= 0 {
        return None;
    }
    let s = (MAX_SIDE as f32 / cw.max(ch) as f32).min(1.0);
    let (w, h) = (((cw as f32 * s).round() as i32).max(1), ((ch as f32 * s).round() as i32).max(1));
    let mut data = vec![0u8; (w * h * 4) as usize];
    let printed = unsafe {
        let screen = GetDC(null_mut());
        let full_dc = CreateCompatibleDC(screen);
        let full = CreateCompatibleBitmap(screen, wr.width(), wr.height());
        let old_full = SelectObject(full_dc, full);
        let printed = PrintWindow(hwnd, full_dc, PW_RENDERFULLCONTENT) != 0;

        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..zeroed()
        };
        let mut bits = null_mut();
        let small = CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if printed && !small.is_null() && !bits.is_null() {
            let small_dc = CreateCompatibleDC(screen);
            let old_small = SelectObject(small_dc, small);
            SetStretchBltMode(small_dc, HALFTONE);
            SetBrushOrgEx(small_dc, 0, 0, null_mut());
            StretchBlt(small_dc, 0, 0, w, h, full_dc, crop.left, crop.top, cw, ch, SRCCOPY);
            GdiFlush();
            std::ptr::copy_nonoverlapping(bits as *const u8, data.as_mut_ptr(), data.len());
            SelectObject(small_dc, old_small);
            DeleteDC(small_dc);
        }
        if !small.is_null() {
            DeleteObject(small);
        }
        SelectObject(full_dc, old_full);
        DeleteObject(full);
        DeleteDC(full_dc);
        ReleaseDC(null_mut(), screen);
        printed
    };
    if !printed {
        return None;
    }
    // A window that drew nothing (protected content, a failed print) comes
    // back one flat color; the icon tile is better than that.
    let first = &data[..3];
    if data.chunks_exact(4).all(|p| &p[..3] == first) {
        log!("snapshots: \"{}\" printed blank", win::title(hwnd));
        return None;
    }
    // The launcher's card layer keys out pure magenta; keep it out of the
    // picture, so scaling can't make any either.
    for p in data.chunks_exact_mut(4) {
        if p[0] == 255 && p[1] == 0 && p[2] == 255 {
            p[0] = 254;
        }
    }
    Some(Snapshot { w, h, data })
}
