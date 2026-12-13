//! The taskbar launcher: shaking the mouse up and down pops out every app on
//! the taskbar as a grid of big icons around the cursor. Click one to switch to
//! it (or start it if it isn't running); Shift+click or middle-click starts a
//! new instance.
//!
//! Two topmost windows: a dim backdrop that cancels on click, and the panel.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, AlphaBlend, BITMAP, BLENDFUNCTION, BeginPaint, BitBlt, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateSolidBrush, DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GetMonitorInfoW, GetObjectW, GetStockObject, HBITMAP, HDC,
    HFONT, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, NULL_PEN, PAINTSTRUCT, RoundRect,
    SRCCOPY, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, CreateWindowExW, DI_NORMAL, DefWindowProcW, DrawIconEx, GCLP_HICON,
    GetClassLongPtrW, GetForegroundWindow, HICON, HTCLIENT, HWND_TOPMOST, ICON_BIG, IDC_HAND, IsIconic, LWA_ALPHA,
    LoadCursorW, SMTO_ABORTIFHUNG, SW_HIDE, SW_RESTORE, SW_SHOWNOACTIVATE, SW_SHOWNORMAL, SWP_NOACTIVATE,
    SendMessageTimeoutW, SetCursor, SetForegroundWindow, SetLayeredWindowAttributes, SetWindowPos, ShowWindow,
    WM_GETICON, WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR,
    WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::geom::Rect;
use crate::taskbar::{self, App, Launch};
use crate::win::{self, rgb, wide};
use crate::{fan, hooks, log};

// Layout, at 96 DPI.
const TILE_W: f32 = 96.0;
const TILE_H: f32 = 92.0;
const ICON: f32 = 48.0;
const PAD: f32 = 14.0;
// Not in the windows-sys modules this crate enables.
const MK_SHIFT: u32 = 0x0004;
const WM_MOUSELEAVE: u32 = 0x02A3;

/// Backdrop dimming (0-255).
const BACKDROP_ALPHA: u8 = 90;

const PANEL_BG: COLORREF = rgb(32, 32, 32);
const TILE_HOT: COLORREF = rgb(58, 58, 58);
const PLACEHOLDER: COLORREF = rgb(72, 72, 72);
const LABEL: COLORREF = rgb(228, 228, 228);

#[derive(Clone, Copy)]
enum Image {
    /// From the shell, premultiplied; owned by the icon cache.
    Bitmap(HBITMAP),
    /// A window's own icon; owned by that window.
    Icon(HICON),
}

struct Tile {
    app: App,
    rect: Rect,
    image: Option<Image>,
}

struct Launcher {
    tiles: Vec<Tile>,
    hovered: Option<usize>,
    tracking: bool,
    scale: f32,
    font: HFONT,
    accent: COLORREF,
    size: (i32, i32),
    /// The window that had focus before, to hand it back on cancel.
    previous: HWND,
}

thread_local! {
    static LAYERS: Cell<Option<(HWND, HWND)>> = const { Cell::new(None) };
    static LAUNCHER: RefCell<Option<Launcher>> = const { RefCell::new(None) };
    /// Shell icons by (source, size); None remembers a failure.
    static ICONS: RefCell<HashMap<(String, i32), Option<HBITMAP>>> = RefCell::new(HashMap::new());
}

/// Creates the (hidden) windows. Call once on the UI thread.
pub fn init(hinst: HINSTANCE) {
    unsafe {
        let backdrop_class =
            win::register_class(hinst, "StackFanLauncherBackdrop", Some(backdrop_proc), CreateSolidBrush(rgb(0, 0, 0)));
        let panel_class = win::register_class(hinst, "StackFanLauncher", Some(panel_proc), null_mut());
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        let backdrop = CreateWindowExW(
            ex | WS_EX_LAYERED,
            backdrop_class.as_ptr(),
            null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        SetLayeredWindowAttributes(backdrop, 0, BACKDROP_ALPHA, LWA_ALPHA);
        let panel =
            CreateWindowExW(ex, panel_class.as_ptr(), null(), WS_POPUP, 0, 0, 0, 0, backdrop, null_mut(), hinst, null());
        let round = DWMWCP_ROUND;
        DwmSetWindowAttribute(
            panel,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            &round as *const _ as *const c_void,
            size_of::<i32>() as u32,
        );
        LAYERS.set(Some((backdrop, panel)));
    }
}

/// Loads the pinned apps' icons ahead of the first open, which would otherwise
/// pay for them.
pub fn warm() {
    let px = (ICON * primary_scale()).round() as i32;
    let apps = taskbar::pinned();
    for app in &apps {
        if let Some(src) = &app.icon_source {
            shell_icon(src, px);
        }
    }
    log!("launcher: {} pinned app icon(s) loaded", apps.len());
}

/// `--probe-taskbar`: logs what the launcher would show. Running apps that
/// aren't pinned are logged by program name, not window title.
pub fn probe() {
    let px = (ICON * primary_scale()).round() as i32;
    for (i, app) in taskbar::apps().iter().enumerate() {
        let name = if app.pinned {
            app.name.clone()
        } else {
            app.launch.as_ref().map_or("(unknown)".into(), |l| l.parsing_name().rsplit(['\\', '/']).next().unwrap_or("").to_string())
        };
        let icon = app.icon_source.as_deref().is_some_and(|s| shell_icon(s, px).is_some());
        log!(
            "probe: {:2}. {} \"{}\" windows={} icon={} launch={}",
            i + 1,
            if app.pinned { "pinned " } else { "running" },
            name,
            app.windows.len(),
            icon,
            app.launch.is_some()
        );
    }
}

fn primary_scale() -> f32 {
    scale_at(0, 0)
}

fn scale_at(x: i32, y: i32) -> f32 {
    let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) };
    let (mut dx, mut dy) = (96u32, 96u32);
    unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
    dx as f32 / 96.0
}

fn shell_icon(source: &str, px: i32) -> Option<HBITMAP> {
    let key = (source.to_string(), px);
    if let Some(hit) = ICONS.with_borrow(|c| c.get(&key).copied()) {
        return hit;
    }
    let bmp = crate::shell::icon_bitmap(source, px);
    ICONS.with_borrow_mut(|c| c.insert(key, bmp));
    bmp
}

/// A window's own icon, for apps the shell has no icon for.
fn window_icon(hwnd: HWND) -> Option<HICON> {
    let mut icon = 0usize;
    unsafe {
        SendMessageTimeoutW(hwnd, WM_GETICON, ICON_BIG as usize, 0, SMTO_ABORTIFHUNG, 50, &mut icon);
        if icon == 0 {
            icon = GetClassLongPtrW(hwnd, GCLP_HICON);
        }
    }
    (icon != 0).then_some(icon as HICON)
}

pub fn is_open() -> bool {
    LAUNCHER.with_borrow(|l| l.is_some())
}

/// Pops out the launcher around screen point (x, y).
pub fn open_at(x: i32, y: i32) {
    let Some((backdrop, panel)) = LAYERS.get() else { return };
    if is_open() || fan::is_open() {
        return;
    }
    let apps = taskbar::apps();
    if apps.is_empty() {
        log!("launcher: no taskbar apps found");
        return;
    }
    let pinned = apps.iter().filter(|a| a.pinned).count();
    log!("launcher: {} app(s), {} pinned, {} running", apps.len(), pinned, apps.iter().filter(|a| !a.windows.is_empty()).count());

    unsafe {
        let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(monitor, &mut mi);
        let scale = scale_at(x, y);
        let px = |v: f32| (v * scale).round() as i32;
        let (mon, work) = (Rect::from(mi.rcMonitor), Rect::from(mi.rcWork));

        // A grid about twice as wide as tall, as wide as the screen allows.
        let n = apps.len();
        let (tw, th, pad) = (px(TILE_W), px(TILE_H), px(PAD));
        let max_cols = ((work.width() - 2 * pad - px(32.0)) / tw).max(1) as usize;
        let cols = ((n as f32 * 2.0).sqrt().ceil() as usize).clamp(1, max_cols).min(n);
        let rows = n.div_ceil(cols);
        let (w, h) = (cols as i32 * tw + 2 * pad, rows as i32 * th + 2 * pad);
        let left = (x - w / 2).clamp(work.left, (work.right - w).max(work.left));
        let top = (y - h / 2).clamp(work.top, (work.bottom - h).max(work.top));

        let icon_px = px(ICON);
        let tiles = apps
            .into_iter()
            .enumerate()
            .map(|(i, app)| {
                let (c, r) = ((i % cols) as i32, (i / cols) as i32);
                let rect = Rect { left: pad + c * tw, top: pad + r * th, right: pad + (c + 1) * tw, bottom: pad + (r + 1) * th };
                let image = app
                    .icon_source
                    .as_deref()
                    .and_then(|s| shell_icon(s, icon_px))
                    .map(Image::Bitmap)
                    .or_else(|| app.windows.first().and_then(|&w| window_icon(w)).map(Image::Icon));
                Tile { app, rect, image }
            })
            .collect();

        LAUNCHER.with_borrow_mut(|l| {
            *l = Some(Launcher {
                tiles,
                hovered: None,
                tracking: false,
                scale,
                font: win::ui_font(12.0 * scale),
                accent: fan::accent_color(),
                size: (w, h),
                previous: GetForegroundWindow(),
            })
        });
        hooks::set_launcher_open(true);

        SetWindowPos(backdrop, HWND_TOPMOST, mon.left, mon.top, mon.width(), mon.height(), SWP_NOACTIVATE);
        SetWindowPos(panel, HWND_TOPMOST, left, top, w, h, SWP_NOACTIVATE);
        InvalidateRect(panel, null(), 0);
        ShowWindow(backdrop, SW_SHOWNOACTIVATE);
        ShowWindow(panel, SW_SHOWNOACTIVATE);
    }
}

/// Closes without choosing, handing focus back if the launcher took it.
pub fn cancel() {
    let Some(previous) = LAUNCHER.with_borrow(|l| l.as_ref().map(|l| l.previous)) else { return };
    let ours = LAYERS.get().is_some_and(|(b, p)| [b, p].contains(&unsafe { GetForegroundWindow() }));
    hide();
    if ours && !previous.is_null() {
        unsafe { SetForegroundWindow(previous) };
    }
}

fn hide() {
    let Some(l) = LAUNCHER.with_borrow_mut(|l| l.take()) else { return };
    if let Some((backdrop, panel)) = LAYERS.get() {
        unsafe {
            ShowWindow(panel, SW_HIDE);
            ShowWindow(backdrop, SW_HIDE);
        }
    }
    unsafe { DeleteObject(l.font) };
    hooks::set_launcher_open(false);
}

/// Switches to the app's most recent window, or starts it.
fn activate(app: &App, new_instance: bool) {
    unsafe {
        if !new_instance && let Some(&w) = app.windows.first() {
            if IsIconic(w) != 0 {
                ShowWindow(w, SW_RESTORE);
            }
            let focused = SetForegroundWindow(w) != 0;
            log!("launcher: switched to \"{}\" (focused={focused})", app.name);
            return;
        }
        let Some(launch) = &app.launch else {
            log!("launcher: don't know how to start \"{}\"", app.name);
            return;
        };
        AllowSetForegroundWindow(ASFW_ANY);
        let (file, params) = match launch {
            Launch::Path(p) => (p.clone(), None),
            Launch::Aumid(_) => ("explorer.exe".to_string(), Some(launch.parsing_name())),
        };
        let params = params.map(|p| wide(&p));
        let ok = ShellExecuteW(
            null_mut(),
            wide("open").as_ptr(),
            wide(&file).as_ptr(),
            params.as_ref().map_or(null(), |p| p.as_ptr()),
            null(),
            SW_SHOWNORMAL,
        ) as usize
            > 32;
        log!("launcher: started \"{}\" (ok={ok})", app.name);
    }
}

fn on_click(x: i32, y: i32, new_instance: bool) {
    let chosen = LAUNCHER.with_borrow_mut(|l| {
        let l = l.as_mut()?;
        let i = l.hit_test(x, y)?;
        Some(l.tiles.swap_remove(i).app)
    });
    match chosen {
        // Switch first, while this process still holds the foreground from the click.
        Some(app) => {
            activate(&app, new_instance);
            hide();
        }
        None => cancel(),
    }
}

impl Launcher {
    fn hit_test(&self, x: i32, y: i32) -> Option<usize> {
        self.tiles.iter().position(|t| x >= t.rect.left && x < t.rect.right && y >= t.rect.top && y < t.rect.bottom)
    }

    unsafe fn paint(&self, hdc: HDC) {
        let s = self.scale;
        let px = |v: f32| (v * s).round() as i32;
        unsafe {
            fill(hdc, Rect { left: 0, top: 0, right: self.size.0, bottom: self.size.1 }, PANEL_BG);
            let old_font = SelectObject(hdc, self.font);
            SetBkMode(hdc, TRANSPARENT as _);
            SetTextColor(hdc, LABEL);
            let icon = px(ICON);
            for (i, t) in self.tiles.iter().enumerate() {
                let r = t.rect;
                if self.hovered == Some(i) {
                    round_fill(hdc, Rect { left: r.left + px(2.0), top: r.top + px(2.0), right: r.right - px(2.0), bottom: r.bottom - px(2.0) }, px(8.0), TILE_HOT);
                }
                let (ix, iy) = (r.left + (r.width() - icon) / 2, r.top + px(10.0));
                match t.image {
                    Some(Image::Bitmap(bmp)) => draw_bitmap(hdc, bmp, ix, iy, icon),
                    Some(Image::Icon(h)) => {
                        DrawIconEx(hdc, ix, iy, h, icon, icon, 0, null_mut(), DI_NORMAL);
                    }
                    None => round_fill(hdc, Rect { left: ix, top: iy, right: ix + icon, bottom: iy + icon }, px(8.0), PLACEHOLDER),
                }
                // Running apps get a short bar under the icon, like the taskbar.
                if !t.app.windows.is_empty() {
                    let (bw, by) = (px(if t.app.windows.len() > 1 { 16.0 } else { 8.0 }), iy + icon + px(5.0));
                    let bx = r.left + (r.width() - bw) / 2;
                    round_fill(hdc, Rect { left: bx, top: by, right: bx + bw, bottom: by + px(3.0) }, px(3.0), self.accent);
                }
                let mut label = RECT { left: r.left + px(4.0), top: iy + icon + px(10.0), right: r.right - px(4.0), bottom: r.bottom - px(4.0) };
                DrawTextW(hdc, wide(&t.app.name).as_ptr(), -1, &mut label, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
            }
            SelectObject(hdc, old_font);
        }
    }
}

unsafe fn fill(hdc: HDC, r: Rect, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(hdc, &r.to_win(), brush);
        DeleteObject(brush);
    }
}

unsafe fn round_fill(hdc: HDC, r: Rect, radius: i32, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        let old_brush = SelectObject(hdc, brush);
        let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
        // With no pen, RoundRect stops one pixel short on the right and bottom.
        RoundRect(hdc, r.left, r.top, r.right + 1, r.bottom + 1, radius, radius);
        SelectObject(hdc, old_pen);
        SelectObject(hdc, old_brush);
        DeleteObject(brush);
    }
}

unsafe fn draw_bitmap(hdc: HDC, bmp: HBITMAP, x: i32, y: i32, size: i32) {
    unsafe {
        let mut bm: BITMAP = zeroed();
        GetObjectW(bmp, size_of::<BITMAP>() as i32, &mut bm as *mut BITMAP as *mut c_void);
        let src = CreateCompatibleDC(hdc);
        let old = SelectObject(src, bmp);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        AlphaBlend(hdc, x, y, size, size, src, 0, 0, bm.bmWidth, bm.bmHeight.abs(), blend);
        SelectObject(src, old);
        DeleteDC(src);
    }
}

unsafe extern "system" fn backdrop_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
            cancel();
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn panel_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            unsafe {
                let mut ps: PAINTSTRUCT = zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                LAUNCHER.with_borrow(|l| {
                    if let Some(l) = l {
                        let (w, h) = l.size;
                        let mem = CreateCompatibleDC(hdc);
                        let bmp = CreateCompatibleBitmap(hdc, w, h);
                        let old = SelectObject(mem, bmp);
                        l.paint(mem);
                        BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
                        SelectObject(mem, old);
                        DeleteObject(bmp);
                        DeleteDC(mem);
                    }
                });
                EndPaint(hwnd, &ps);
            }
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = win::point_from_lparam(lparam);
            let changed = LAUNCHER.with_borrow_mut(|l| {
                let l = l.as_mut()?;
                if !l.tracking {
                    let mut tme =
                        TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    unsafe { TrackMouseEvent(&mut tme) };
                    l.tracking = true;
                }
                let hit = l.hit_test(x, y);
                (hit != l.hovered).then(|| l.hovered = hit)
            });
            if changed.is_some() {
                unsafe { InvalidateRect(hwnd, null(), 0) };
            }
            0
        }
        WM_MOUSELEAVE => {
            LAUNCHER.with_borrow_mut(|l| {
                if let Some(l) = l.as_mut() {
                    l.tracking = false;
                    l.hovered = None;
                }
            });
            unsafe { InvalidateRect(hwnd, null(), 0) };
            0
        }
        WM_SETCURSOR if (lparam & 0xFFFF) as u32 == HTCLIENT => {
            let on_tile = LAUNCHER.with_borrow(|l| l.as_ref().is_some_and(|l| l.hovered.is_some()));
            if on_tile {
                unsafe { SetCursor(LoadCursorW(null_mut(), IDC_HAND)) };
                return 1;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_LBUTTONUP | WM_MBUTTONUP => {
            let (x, y) = win::point_from_lparam(lparam);
            on_click(x, y, msg == WM_MBUTTONUP || wparam as u32 & MK_SHIFT != 0);
            0
        }
        WM_RBUTTONUP => {
            cancel();
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
