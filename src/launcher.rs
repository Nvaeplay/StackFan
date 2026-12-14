//! The launcher: shaking the mouse up and down fills the monitor with
//! everything on the taskbar.
//!
//! - Center: the pinned apps as glossy glass icons on a sphere. Drag it to spin
//!   it; it turns slowly on its own and stops under the cursor.
//! - Around it: every open window as a live preview, floating gently. They fly
//!   out from where the windows really are.
//! - Top: a search line. Typing filters everything; Enter picks the first
//!   match, turning the sphere to bring it forward first.
//! - Bottom: Windows / All / Pinned filters.
//!
//! Click a window or icon to switch to it (or start a pinned app);
//! Shift+click or middle-click starts a new instance. Esc clears the search,
//! then closes.
//!
//! Four topmost windows over the monitor, bottom to top:
//! - backdrop: dims the screen and takes all mouse input;
//! - windows: color-keyed, hosts the DWM thumbnails, the search line and bar;
//! - sphere: per-pixel alpha (UpdateLayeredWindow), redrawn every frame;
//! - chrome: color-keyed, the hover ring and tooltip.
//!
//! All but the backdrop are click-through, so hit testing happens in one place
//! no matter what floats or spins where.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f32::consts::PI;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::time::Instant;

use windows_sys::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DwmRegisterThumbnail, DwmUnregisterThumbnail,
    DwmUpdateThumbnailProperties,
};
use windows_sys::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, BeginPaint, BitBlt,
    CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, CreatePen, CreateSolidBrush, DIB_RGB_COLORS,
    DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject,
    DrawTextW, Ellipse, EndPaint, FillRect, GetMonitorInfoW, GetStockObject, HBITMAP, HDC, HFONT, HGDIOBJ,
    InvalidateRect, LineTo, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
    MoveToEx, NULL_BRUSH, NULL_PEN, PAINTSTRUCT, PS_SOLID, RoundRect, SRCCOPY, SelectObject, SetBkMode,
    SetDIBitsToDevice, SetTextColor, SetViewportOrgEx, TRANSPARENT,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, VK_BACK, VK_ESCAPE, VK_RETURN, VK_SPACE,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, GCLP_HICON, GetClassLongPtrW, GetCursorPos,
    GetForegroundWindow, HICON, HTCLIENT, HTTRANSPARENT, HWND_TOPMOST, ICON_BIG, IDC_HAND, IsIconic, KillTimer,
    LWA_ALPHA, LWA_COLORKEY, LoadCursorW, SMTO_ABORTIFHUNG, SW_HIDE, SW_RESTORE, SW_SHOWNOACTIVATE, SW_SHOWNORMAL,
    SWP_NOACTIVATE, SWP_NOZORDER, SendMessageTimeoutW, SetCursor, SetForegroundWindow, SetLayeredWindowAttributes,
    SetTimer, SetWindowPos, ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WM_CAPTURECHANGED, WM_GETICON, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEMOVE, WM_NCHITTEST, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::corner::{key, send_keys};
use crate::geom::{self, Rect, RectF};
use crate::glass::{self, Mips, Pixels};
use crate::sphere::{self, Mat3, Vec3};
use crate::taskbar::{self, App, Launch};
use crate::win::{self, rgb, wide};
use crate::{fan, hooks, log, stack};

// Layout, at 96 DPI.
const MARGIN: f32 = 40.0;
const GAP: f32 = 22.0;
const CARD_MIN_H: f32 = 56.0;
const CARD_MAX_H: f32 = 230.0;
const SEARCH_W: f32 = 440.0;
const SEARCH_H: f32 = 40.0;
const BAR_H: f32 = 44.0;
/// Shell icons are loaded at this size (pixels) and scaled down into the tiles.
const ICON_SOURCE: i32 = 128;
/// Sphere radius as a fraction of the content area's smaller side.
const SPHERE_RADIUS: f32 = 0.30;
/// Hovered icons grow by this factor.
const ICON_HOVER: f32 = 1.12;

// Motion.
const FADE_MS: f32 = 160.0;
const FRAME_MS: u32 = 8;
const TIMER_ID: usize = 1;
const BACKDROP_ALPHA: f32 = 215.0;
/// Idle spin, in sphere radii per second at the equator.
const AUTO_SPIN: f32 = 0.16;
/// How quickly the spin settles toward its target speed, per second.
const SPIN_EASE: f32 = 2.2;
/// How quickly windows glide to their places, per second.
const GLIDE: f32 = 9.0;
/// Floating: amplitude in pixels at 96 DPI.
const FLOAT_X: f32 = 4.0;
const FLOAT_Y: f32 = 7.0;
/// Movement before a press becomes a drag instead of a click.
const DRAG_SLOP: f32 = 5.0;

// Not in the windows-sys modules this crate enables.
const MK_SHIFT: u32 = 0x0004;

/// Pixels in this exact color are transparent and click-through.
const KEY: COLORREF = rgb(255, 0, 255);
const BACKDROP: COLORREF = rgb(14, 16, 20);
const BAR_BG: COLORREF = rgb(20, 22, 27);
const SEARCH_BG: COLORREF = rgb(30, 33, 39);
const TEXT: COLORREF = rgb(236, 238, 242);
const TEXT_DIM: COLORREF = rgb(132, 138, 150);
const TIP_BG: COLORREF = rgb(16, 18, 22);
/// About what the dimmed backdrop looks like, for opaque glass tiles' edges.
const UNDER_GLASS: [f32; 3] = [0.047, 0.055, 0.067];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Windows,
    Pinned,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pick {
    Window(usize),
    App(usize),
}

/// An open window, floating around the sphere.
struct WinCard {
    hwnd: HWND,
    /// DWM thumbnail; 0 for minimized windows, which get a glass icon tile.
    thumb: isize,
    src: RECT,
    title: String,
    subtitle: String,
    haystack: String,
    icon: Option<Pixels>,
    aspect: f32,
    /// Where it's heading, and where it is now (before floating).
    slot: RectF,
    pos: RectF,
    visible: bool,
    /// Floating phase, so the cards don't bob in step.
    phase: f32,
}

/// A pinned app on the sphere.
struct AppIcon {
    app: usize,
    title: String,
    subtitle: String,
    haystack: String,
    mips: Rc<Mips>,
    /// Position on the unit sphere before rotation.
    home: Vec3,
    matched: bool,
    /// Current opacity, easing toward 1 (matched) or faint.
    shown: f32,
    /// This frame: center, size and depth (-1 back to 1 front).
    x: f32,
    y: f32,
    size: f32,
    z: f32,
}

struct Press {
    start: (i32, i32),
    last: (i32, i32),
    on_sphere: bool,
    dragging: bool,
    samples: Vec<(f32, f32, Instant)>,
}

/// The sphere layer's pixels: a DIB section selected into a memory DC.
struct Surface {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    w: usize,
    h: usize,
}

struct Fonts {
    title: HFONT,
    small: HFONT,
    bar: HFONT,
    bar_active: HFONT,
    search: HFONT,
}

struct Launcher {
    windows: Vec<WinCard>,
    icons: Vec<AppIcon>,
    apps: Vec<App>,
    hovered: Option<Pick>,
    filter: Filter,
    query: String,
    bar: Vec<(Filter, Rect)>,
    search: Rect,
    /// Monitor top-left in screen coordinates; everything else is relative to it.
    origin: (i32, i32),
    size: (i32, i32),
    scale: f32,
    fonts: Fonts,
    accent: COLORREF,
    previous: HWND,
    opened: Instant,
    last_tick: Instant,
    fade: f32,
    center: (f32, f32),
    radius: f32,
    icon_base: f32,
    sphere_box: Rect,
    rot: Mat3,
    /// Spin in pixels per second at the sphere's surface (x, y).
    spin: (f32, f32),
    press: Option<Press>,
    surface: Option<Surface>,
    /// Regions painted last frame that move: minimized tiles, and the chrome.
    painted_tiles: Vec<Rect>,
    painted_chrome: Option<Rect>,
    /// Opaque glass tiles for minimized windows, by (card, width, height).
    tiles: RefCell<HashMap<(usize, i32, i32), Pixels>>,
    /// Frames drawn and the time spent drawing them, logged on close.
    frames: u32,
    busy: f32,
}

#[derive(Clone, Copy)]
struct Layers {
    backdrop: HWND,
    windows: HWND,
    sphere: HWND,
    chrome: HWND,
}

thread_local! {
    static LAYERS: Cell<Option<Layers>> = const { Cell::new(None) };
    static LAUNCHER: RefCell<Option<Launcher>> = const { RefCell::new(None) };
    /// Shell icons by (source, size); None remembers a failure.
    static ICONS: RefCell<HashMap<(String, i32), Option<HBITMAP>>> = RefCell::new(HashMap::new());
    /// Sphere tiles by (icon source, tile size, running bucket).
    static MIPS: RefCell<HashMap<(String, usize, usize), Rc<Mips>>> = RefCell::new(HashMap::new());
}

/// Creates the (hidden) windows. Call once on the UI thread.
pub fn init(hinst: HINSTANCE) {
    unsafe {
        let key_brush = CreateSolidBrush(KEY);
        let class = |name: &str, proc, brush| win::register_class(hinst, name, Some(proc), brush);
        let backdrop_class = class("StackFanLauncherBackdrop", backdrop_proc, CreateSolidBrush(BACKDROP));
        let windows_class = class("StackFanLauncherWindows", layer_proc, key_brush);
        let sphere_class = class("StackFanLauncherSphere", layer_proc, null_mut());
        let chrome_class = class("StackFanLauncherChrome", layer_proc, key_brush);
        let ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        let passive = ex | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE;
        let create = |ex: u32, class: &[u16], owner: HWND| {
            CreateWindowExW(ex, class.as_ptr(), null(), WS_POPUP, 0, 0, 0, 0, owner, null_mut(), hinst, null())
        };
        let backdrop = create(ex, &backdrop_class, null_mut());
        SetLayeredWindowAttributes(backdrop, 0, 0, LWA_ALPHA);
        let windows = create(passive, &windows_class, backdrop);
        SetLayeredWindowAttributes(windows, KEY, 0, LWA_COLORKEY | LWA_ALPHA);
        let sphere = create(passive, &sphere_class, windows);
        let chrome = create(passive, &chrome_class, sphere);
        SetLayeredWindowAttributes(chrome, KEY, 0, LWA_COLORKEY | LWA_ALPHA);
        LAYERS.set(Some(Layers { backdrop, windows, sphere, chrome }));
    }
}

fn monitor_info(x: i32, y: i32, flag: u32) -> (MONITORINFO, f32) {
    unsafe {
        let monitor = MonitorFromPoint(POINT { x, y }, flag);
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(monitor, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        (mi, dx as f32 / 96.0)
    }
}

/// The area between the search line and the filter bar, in monitor coordinates.
fn content_area(w: i32, h: i32, scale: f32) -> RectF {
    let top = (22.0 + SEARCH_H + 26.0) * scale;
    let bottom = h as f32 - (BAR_H + 10.0 + 20.0) * scale;
    RectF { x: MARGIN * scale, y: top, w: w as f32 - 2.0 * MARGIN * scale, h: bottom - top }
}

/// Sphere radius and the front icon size for `n` icons.
fn sphere_geometry(content: RectF, n: usize, scale: f32) -> (f32, f32) {
    let radius = SPHERE_RADIUS * content.w.min(content.h);
    let spacing = radius * (4.0 * PI / n.max(8) as f32).sqrt();
    let base = (0.52 * spacing / 1.33).clamp(36.0 * scale, 128.0 * scale);
    (radius, base)
}

/// Tile size the sphere needs: the front icon, perspective and hover included.
fn tile_px(base: f32) -> usize {
    (((base * 1.34 * ICON_HOVER) / 8.0).ceil() * 8.0) as usize
}

/// Loads the pinned apps' icons and sphere tiles ahead of the first open,
/// which would otherwise pay for them.
pub fn warm() {
    let started = Instant::now();
    let apps = taskbar::pinned();
    let (mi, scale) = monitor_info(0, 0, MONITOR_DEFAULTTOPRIMARY);
    let m = Rect::from(mi.rcMonitor);
    let (_, base) = sphere_geometry(content_area(m.width(), m.height(), scale), apps.len(), scale);
    for app in &apps {
        sphere_tile(app, tile_px(base), scale);
    }
    log!("launcher: {} pinned app tile(s) ready in {} ms", apps.len(), started.elapsed().as_millis());
}

/// `--probe-taskbar`: logs what the launcher would show. Running apps that
/// aren't pinned are logged by program name, not window title.
pub fn probe() {
    for (i, app) in taskbar::apps().iter().enumerate() {
        let name = if app.pinned { app.name.clone() } else { app.program().unwrap_or_else(|| "(unknown)".into()) };
        let icon = app.icon_source.as_deref().is_some_and(|s| shell_icon(s, ICON_SOURCE).is_some());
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

/// The app's icon pixels: the shell's icon, else its window's own icon.
fn app_icon(app: &App) -> Option<Pixels> {
    app.icon_source
        .as_deref()
        .and_then(|s| shell_icon(s, ICON_SOURCE))
        .and_then(crate::shell::bitmap_pixels)
        .or_else(|| app.windows.first().and_then(|&w| window_icon(w)).and_then(|h| crate::shell::icon_pixels(h, 64)))
}

fn accent_rgb(accent: COLORREF) -> [f32; 3] {
    [(accent & 0xFF) as f32 / 255.0, ((accent >> 8) & 0xFF) as f32 / 255.0, ((accent >> 16) & 0xFF) as f32 / 255.0]
}

/// A translucent glass tile for the sphere, cached across opens.
fn sphere_tile(app: &App, px: usize, scale: f32) -> Rc<Mips> {
    let running = app.windows.len().min(2);
    let key = (app.icon_source.clone().unwrap_or_else(|| app.name.clone()), px, running);
    if let Some(hit) = MIPS.with_borrow(|m| m.get(&key).cloned()) {
        return hit;
    }
    let style = glass::Style {
        // Detail sizes follow the tile, which is drawn at about this scale.
        scale: scale * px as f32 / (128.0 * scale).max(1.0),
        accent: accent_rgb(fan::accent_color()),
        under: None,
        running,
        hot: false,
        dim: running == 0,
    };
    let mips = Rc::new(Mips::new(glass::tile(px, px, app_icon(app).as_ref(), &style)));
    MIPS.with_borrow_mut(|m| m.insert(key, mips.clone()));
    mips
}

pub fn is_open() -> bool {
    LAUNCHER.with_borrow(|l| l.is_some())
}

/// Opens the launcher on the monitor at screen point (x, y).
pub fn open_at(x: i32, y: i32) {
    let Some(layers) = LAYERS.get() else { return };
    if is_open() || fan::is_open() {
        return;
    }
    let apps = taskbar::apps();
    let (mi, scale) = monitor_info(x, y, MONITOR_DEFAULTTONEAREST);
    let mon = Rect::from(mi.rcMonitor);
    let content = content_area(mon.width(), mon.height(), scale);

    // Windows, most recently used first.
    let z: HashMap<HWND, usize> = stack::windows_in_z_order().into_iter().enumerate().map(|(i, h)| (h, i)).collect();
    let mut order: Vec<(usize, HWND, usize)> = apps
        .iter()
        .enumerate()
        .flat_map(|(ai, a)| a.windows.iter().map(move |&h| (ai, h)))
        .map(|(ai, h)| (z.get(&h).copied().unwrap_or(usize::MAX), h, ai))
        .collect();
    order.sort_by_key(|w| w.0);
    let mut windows = Vec::new();
    for (n, (_, hwnd, ai)) in order.into_iter().enumerate() {
        let app = &apps[ai];
        let minimized = unsafe { IsIconic(hwnd) } != 0;
        let frame = win::frame_bounds(hwnd).filter(|f| !f.is_empty() && !minimized);
        let mut thumb = 0isize;
        if frame.is_some() && unsafe { DwmRegisterThumbnail(layers.windows, hwnd, &mut thumb) } != 0 {
            thumb = 0;
        }
        let title = win::title(hwnd);
        let subtitle = if app.pinned { app.name.clone() } else { app.program().unwrap_or_default() };
        let subtitle = if minimized { format!("{subtitle} · minimized") } else { subtitle };
        // Live windows fly out from where they really are; minimized ones from the center.
        let home = frame
            .map_or(RectF { x: content.x + content.w / 2.0, y: content.y + content.h / 2.0, w: 1.0, h: 1.0 }, |f| {
                RectF::from(f.offset(-mon.left, -mon.top))
            });
        windows.push(WinCard {
            hwnd,
            thumb,
            src: fan::source_crop(hwnd),
            haystack: format!("{title} {subtitle}").to_lowercase(),
            icon: if thumb == 0 { app_icon(app) } else { None },
            title,
            subtitle,
            aspect: frame.map_or(1.0, |f| (f.width() as f32 / f.height() as f32).clamp(0.5, 2.6)),
            slot: home,
            pos: home,
            visible: true,
            phase: n as f32 * 2.399,
        });
    }

    let pinned: Vec<usize> = (0..apps.len()).filter(|&i| apps[i].pinned).collect();
    let (radius, icon_base) = sphere_geometry(content, pinned.len(), scale);
    let px = tile_px(icon_base);
    let icons: Vec<AppIcon> = pinned
        .iter()
        .zip(sphere::points(pinned.len()))
        .map(|(&ai, home)| {
            let a = &apps[ai];
            AppIcon {
                app: ai,
                title: a.name.clone(),
                subtitle: match a.windows.len() {
                    0 => "Pinned".to_string(),
                    1 => "Pinned · running".to_string(),
                    n => format!("Pinned · {n} windows"),
                },
                haystack: a.name.to_lowercase(),
                mips: sphere_tile(a, px, scale),
                home,
                matched: true,
                shown: 1.0,
                x: 0.0,
                y: 0.0,
                size: 0.0,
                z: 0.0,
            }
        })
        .collect();
    if windows.is_empty() && icons.is_empty() {
        log!("launcher: nothing on the taskbar");
        return;
    }
    log!("launcher: {} window(s), {} pinned app(s)", windows.len(), icons.len());

    let center = (content.x + content.w / 2.0, content.y + content.h / 2.0);
    let half = (radius * 1.08 + icon_base * 1.34 * ICON_HOVER / 2.0 + 14.0 * scale).ceil() as i32;
    let sphere_box = Rect {
        left: center.0 as i32 - half,
        top: center.1 as i32 - half,
        right: center.0 as i32 + half,
        bottom: center.1 as i32 + half,
    };
    let surface = unsafe { Surface::new(sphere_box.width(), sphere_box.height()) };

    let ui = |px: f32| win::ui_font(px * scale);
    let now = Instant::now();
    let mut launcher = Launcher {
        windows,
        icons,
        apps,
        hovered: None,
        filter: Filter::All,
        query: String::new(),
        bar: Vec::new(),
        search: Rect::default(),
        origin: (mon.left, mon.top),
        size: (mon.width(), mon.height()),
        scale,
        fonts: Fonts { title: ui(14.0), small: ui(12.0), bar: ui(13.0), bar_active: ui(17.0), search: ui(15.0) },
        accent: fan::accent_color(),
        previous: unsafe { GetForegroundWindow() },
        opened: now,
        last_tick: now,
        fade: 0.0,
        center,
        radius,
        icon_base,
        sphere_box,
        rot: sphere::IDENTITY,
        spin: (AUTO_SPIN * radius, 0.0),
        press: None,
        surface,
        painted_tiles: Vec::new(),
        painted_chrome: None,
        tiles: RefCell::new(HashMap::new()),
        frames: 0,
        busy: 0.0,
    };
    launcher.relayout();
    launcher.step(layers);
    LAUNCHER.with_borrow_mut(|l| *l = Some(launcher));
    hooks::set_launcher_open(true);

    unsafe {
        SetWindowPos(layers.backdrop, HWND_TOPMOST, mon.left, mon.top, mon.width(), mon.height(), SWP_NOACTIVATE);
        for h in [layers.windows, layers.chrome] {
            SetWindowPos(h, null_mut(), mon.left, mon.top, mon.width(), mon.height(), SWP_NOACTIVATE | SWP_NOZORDER);
            InvalidateRect(h, null(), 0);
        }
        for h in [layers.backdrop, layers.windows, layers.sphere, layers.chrome] {
            ShowWindow(h, SW_SHOWNOACTIVATE);
        }
        SetTimer(layers.backdrop, TIMER_ID, FRAME_MS, None);
    }
}

impl Surface {
    unsafe fn new(w: i32, h: i32) -> Option<Surface> {
        unsafe {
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
            let mut bits: *mut c_void = null_mut();
            let bmp = CreateDIBSection(null_mut(), &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bmp.is_null() || bits.is_null() {
                return None;
            }
            let dc = CreateCompatibleDC(null_mut());
            let old = SelectObject(dc, bmp);
            Some(Surface { dc, bmp, old, bits: bits as *mut u8, w: w as usize, h: h as usize })
        }
    }

    fn pixels(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.w * self.h * 4) }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bmp);
            DeleteDC(self.dc);
        }
    }
}

/// Closes without choosing, handing focus back if the launcher took it.
pub fn cancel() {
    let Some(previous) = LAUNCHER.with_borrow(|l| l.as_ref().map(|l| l.previous)) else { return };
    let ours = LAYERS.get().is_some_and(|l| l.backdrop == unsafe { GetForegroundWindow() });
    hide();
    if ours && !previous.is_null() {
        unsafe { SetForegroundWindow(previous) };
    }
}

fn hide() {
    let Some(l) = LAUNCHER.with_borrow_mut(|l| l.take()) else { return };
    if l.frames > 0 {
        log!("launcher: {} frame(s), {:.1} ms each on average", l.frames, l.busy * 1000.0 / l.frames as f32);
    }
    unsafe {
        for c in &l.windows {
            if c.thumb != 0 {
                DwmUnregisterThumbnail(c.thumb);
            }
        }
        if let Some(layers) = LAYERS.get() {
            KillTimer(layers.backdrop, TIMER_ID);
            for h in [layers.chrome, layers.sphere, layers.windows, layers.backdrop] {
                ShowWindow(h, SW_HIDE);
            }
            SetLayeredWindowAttributes(layers.backdrop, 0, 0, LWA_ALPHA);
            for h in [layers.windows, layers.chrome] {
                SetLayeredWindowAttributes(h, KEY, 0, LWA_COLORKEY | LWA_ALPHA);
            }
        }
        let f = &l.fonts;
        for font in [f.title, f.small, f.bar, f.bar_active, f.search] {
            DeleteObject(font);
        }
    }
    hooks::set_launcher_open(false);
}

/// A key typed while the launcher is open (forwarded by the keyboard hook).
pub fn on_key(vk: u32) {
    enum Then {
        Nothing,
        Cancel,
        Pick(Pick),
    }
    let then = LAUNCHER.with_borrow_mut(|l| {
        let Some(l) = l.as_mut() else { return Then::Nothing };
        match vk as u16 {
            VK_ESCAPE if l.query.is_empty() => return Then::Cancel,
            VK_ESCAPE => l.query.clear(),
            VK_BACK => {
                l.query.pop();
            }
            VK_RETURN => return l.selected().map_or(Then::Nothing, Then::Pick),
            VK_SPACE => l.query.push(' '),
            k @ (0x30..=0x39 | 0x41..=0x5A) => l.query.push((k as u8 as char).to_ascii_lowercase()),
            _ => return Then::Nothing,
        }
        l.hovered = None;
        l.relayout();
        Then::Nothing
    });
    match then {
        Then::Nothing => invalidate_all(),
        Then::Cancel => cancel(),
        Then::Pick(p) => {
            // A keyboard pick has no click to grant the foreground, so make this
            // process the source of the latest input first.
            send_keys(&[key(0xE8, false), key(0xE8, true)]);
            choose(p, false);
        }
    }
}

enum Target {
    Window(HWND, String, Option<String>),
    App { name: String, window: Option<HWND>, launch: Option<Launch> },
}

fn clone_launch(l: &Launch) -> Launch {
    match l {
        Launch::Path(p) => Launch::Path(p.clone()),
        Launch::Aumid(id) => Launch::Aumid(id.clone()),
    }
}

/// Switches to (or starts) what was picked, then closes.
fn choose(pick: Pick, new_instance: bool) {
    let target = LAUNCHER.with_borrow(|l| {
        let l = l.as_ref()?;
        Some(match pick {
            Pick::Window(i) => {
                let c = &l.windows[i];
                let program = l.apps.iter().find(|a| a.windows.contains(&c.hwnd)).and_then(|a| match &a.launch {
                    Some(Launch::Path(p)) => Some(p.clone()),
                    _ => None,
                });
                Target::Window(c.hwnd, c.title.clone(), program)
            }
            Pick::App(i) => {
                let a = &l.apps[l.icons[i].app];
                Target::App {
                    name: a.name.clone(),
                    window: a.windows.first().copied(),
                    launch: a.launch.as_ref().map(clone_launch),
                }
            }
        })
    });
    // Switch first, while this process still holds the foreground.
    match target {
        Some(Target::Window(_, title, Some(program))) if new_instance => start(&Launch::Path(program), &title),
        Some(Target::Window(hwnd, title, _)) => switch_to(hwnd, &title),
        Some(Target::App { name, window: Some(w), .. }) if !new_instance => switch_to(w, &name),
        Some(Target::App { name, launch: Some(launch), .. }) => start(&launch, &name),
        Some(Target::App { name, .. }) => log!("launcher: don't know how to start \"{name}\""),
        None => {}
    }
    hide();
}

fn switch_to(hwnd: HWND, name: &str) {
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        let focused = SetForegroundWindow(hwnd) != 0;
        log!("launcher: switched to \"{name}\" (focused={focused})");
    }
}

fn start(launch: &Launch, name: &str) {
    unsafe {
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
        log!("launcher: started \"{name}\" (ok={ok})");
    }
}

fn invalidate_all() {
    if let Some(layers) = LAYERS.get() {
        unsafe {
            InvalidateRect(layers.windows, null(), 0);
            InvalidateRect(layers.chrome, null(), 0);
        }
    }
}

fn tick() {
    let Some(layers) = LAYERS.get() else { return };
    LAUNCHER.with_borrow_mut(|l| {
        if let Some(l) = l.as_mut() {
            l.step(layers);
        }
    });
}

fn contains(r: &Rect, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn inflate(r: Rect, dx: i32, dy: i32) -> Rect {
    Rect { left: r.left - dx, top: r.top - dy, right: r.right + dx, bottom: r.bottom + dy }
}

// Mouse input, all of which arrives at the backdrop.

fn on_press(x: i32, y: i32) -> bool {
    LAUNCHER.with_borrow_mut(|l| {
        let Some(l) = l.as_mut() else { return false };
        let on_sphere =
            l.sphere_visible() && l.hit(x, y).is_none_or(|p| matches!(p, Pick::App(_))) && l.in_sphere(x, y);
        l.press = Some(Press {
            start: (x, y),
            last: (x, y),
            on_sphere,
            dragging: false,
            samples: vec![(x as f32, y as f32, Instant::now())],
        });
        true
    })
}

fn on_move(x: i32, y: i32) {
    LAUNCHER.with_borrow_mut(|l| {
        let Some(l) = l.as_mut() else { return };
        let slop = DRAG_SLOP * l.scale;
        let radius = l.radius;
        let Some(p) = l.press.as_mut() else { return };
        if !p.dragging && p.on_sphere && ((x - p.start.0) as f32).hypot((y - p.start.1) as f32) > slop {
            p.dragging = true;
        }
        if p.dragging {
            let (dx, dy) = ((x - p.last.0) as f32, (y - p.last.1) as f32);
            l.rot = sphere::drag(&l.rot, dx, dy, radius);
            let now = Instant::now();
            p.samples.retain(|&(_, _, t)| now.duration_since(t).as_millis() <= 80);
            p.samples.push((x as f32, y as f32, now));
            l.spin = (0.0, 0.0);
            l.hovered = None;
        }
        p.last = (x, y);
    });
}

fn on_release(x: i32, y: i32, new_instance: bool) {
    enum Then {
        Nothing,
        Pick(Pick),
        Cancel,
    }
    let then = LAUNCHER.with_borrow_mut(|l| {
        let Some(l) = l.as_mut() else { return Then::Nothing };
        let Some(p) = l.press.take() else { return Then::Nothing };
        if p.dragging {
            // Let go: keep spinning at the speed it was dragged.
            if let (Some(a), Some(b)) = (p.samples.first(), p.samples.last()) {
                let dt = b.2.duration_since(a.2).as_secs_f32();
                if dt > 0.004 {
                    l.spin = ((b.0 - a.0) / dt, (b.1 - a.1) / dt);
                }
            }
            return Then::Nothing;
        }
        if let Some(pick) = l.hit(x, y) {
            return Then::Pick(pick);
        }
        if let Some(&(f, _)) = l.bar.iter().find(|(_, r)| contains(r, x, y)) {
            l.filter = f;
            l.hovered = None;
            l.relayout();
            return Then::Nothing;
        }
        if contains(&l.search, x, y) || l.in_sphere(x, y) { Then::Nothing } else { Then::Cancel }
    });
    match then {
        Then::Nothing => invalidate_all(),
        Then::Pick(p) => choose(p, new_instance),
        Then::Cancel => cancel(),
    }
}

impl Launcher {
    fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    fn matches(&self, haystack: &str) -> bool {
        self.query.split_whitespace().all(|w| haystack.contains(w))
    }

    fn sphere_visible(&self) -> bool {
        self.filter != Filter::Windows && !self.icons.is_empty()
    }

    fn in_sphere(&self, x: i32, y: i32) -> bool {
        self.sphere_visible() && (x as f32 - self.center.0).hypot(y as f32 - self.center.1) < self.radius * 1.15
    }

    /// What Enter would pick: the hovered thing, or the first match while searching.
    fn selected(&self) -> Option<Pick> {
        self.hovered.or_else(|| {
            if self.query.is_empty() {
                return None;
            }
            let window = self.windows.iter().position(|c| c.visible).map(Pick::Window);
            window.or_else(|| self.icons.iter().position(|i| i.matched && self.sphere_visible()).map(Pick::App))
        })
    }

    /// A window card as drawn this frame: its position plus a gentle float.
    fn drawn(&self, i: usize) -> Rect {
        let c = &self.windows[i];
        let t = self.opened.elapsed().as_secs_f32();
        let amount = (t / 0.8).min(1.0) * self.scale;
        let dx = (t * 0.55 + c.phase).sin() * FLOAT_X * amount;
        let dy = (t * 0.75 + c.phase * 1.3).sin() * FLOAT_Y * amount;
        RectF { x: c.pos.x + dx, y: c.pos.y + dy, ..c.pos }.to_rect()
    }

    fn icon_rect(&self, i: usize) -> RectF {
        let ic = &self.icons[i];
        let size = ic.size * if self.hovered == Some(Pick::App(i)) { ICON_HOVER } else { 1.0 };
        RectF { x: ic.x - size / 2.0, y: ic.y - size / 2.0, w: size, h: size }
    }

    /// The topmost window card or front-facing icon at (x, y).
    fn hit(&self, x: i32, y: i32) -> Option<Pick> {
        let window = (0..self.windows.len()).find(|&i| self.windows[i].visible && contains(&self.drawn(i), x, y));
        if let Some(i) = window {
            return Some(Pick::Window(i));
        }
        if !self.sphere_visible() {
            return None;
        }
        let mut best: Option<(usize, f32)> = None;
        for (i, ic) in self.icons.iter().enumerate() {
            if !ic.matched || ic.z < -0.1 || ic.shown < 0.5 {
                continue;
            }
            if self.icon_rect(i).contains(x as f32, y as f32) && best.is_none_or(|(_, z)| ic.z > z) {
                best = Some((i, ic.z));
            }
        }
        best.map(|(i, _)| Pick::App(i))
    }

    /// Places the search line, the filter bar and the windows' slots.
    fn relayout(&mut self) {
        let (w, h) = self.size;
        let s = self.scale;
        let (sw, sh) = (self.px(SEARCH_W), self.px(SEARCH_H));
        self.search = Rect { left: (w - sw) / 2, top: self.px(22.0), right: (w + sw) / 2, bottom: self.px(22.0) + sh };

        for i in 0..self.windows.len() {
            self.windows[i].visible = self.filter != Filter::Pinned && self.matches(&self.windows[i].haystack.clone());
        }
        for i in 0..self.icons.len() {
            self.icons[i].matched = self.matches(&self.icons[i].haystack.clone());
        }

        // Windows go in the space beside the sphere (above and below it on a
        // tall monitor), alternating sides so the most recent are spread out.
        let content = content_area(w, h, s);
        let regions: Vec<RectF> = if !self.sphere_visible() {
            vec![content]
        } else {
            let b = RectF::from(self.sphere_box).inflate(GAP * s);
            let (side_w, side_h) = ((content.w - b.w) / 2.0, (content.h - b.h) / 2.0);
            if side_w >= side_h {
                vec![
                    RectF { w: b.x - content.x, ..content },
                    RectF { x: b.right(), w: content.right() - b.right(), ..content },
                ]
            } else {
                vec![
                    RectF { h: b.y - content.y, ..content },
                    RectF { y: b.bottom(), h: content.bottom() - b.bottom(), ..content },
                ]
            }
        };
        let visible: Vec<usize> = (0..self.windows.len()).filter(|&i| self.windows[i].visible).collect();
        let groups: Vec<Vec<usize>> = (0..regions.len())
            .map(|r| visible.iter().enumerate().filter(|(n, _)| n % regions.len() == r).map(|(_, &i)| i).collect())
            .collect();
        let (gap, min_h, max_h) = (GAP * s, CARD_MIN_H * s, CARD_MAX_H * s);
        let aspects: Vec<Vec<f32>> =
            groups.iter().map(|g| g.iter().map(|&i| self.windows[i].aspect).collect()).collect();
        let card_h = aspects
            .iter()
            .zip(&regions)
            .filter(|(a, _)| !a.is_empty())
            .filter_map(|(a, r)| geom::flow_layout(a, *r, gap, min_h, max_h).first().map(|c| c.h))
            .fold(max_h, f32::min);
        for ((g, region), a) in groups.iter().zip(&regions).zip(&aspects) {
            let rects = geom::flow_layout(a, *region, gap, card_h, card_h);
            // Center the block of rows in its region, and center each row.
            let bottom = rects.iter().map(|r| r.bottom()).fold(region.y, f32::max);
            let dy = (region.h - (bottom - region.y)) / 2.0;
            let mut row_start = 0;
            while row_start < rects.len() {
                let y = rects[row_start].y;
                let row_end = (row_start..rects.len()).find(|&k| rects[k].y != y).unwrap_or(rects.len());
                let right = rects[row_end - 1].right();
                let dx = (region.right() - right) / 2.0;
                for k in row_start..row_end {
                    // A little stagger so the rows look scattered rather than gridded.
                    let jitter = ((g[k] as f32 * 1.7).sin()) * gap * 0.35;
                    self.windows[g[k]].slot =
                        RectF { x: rects[k].x + dx, y: rects[k].y + dy.max(0.0) + jitter, ..rects[k] };
                }
                row_start = row_end;
            }
        }

        // Filter bar: Windows on the left, All in the middle, Pinned on the right.
        let bar_top = h - self.px(BAR_H) - self.px(10.0);
        let item = |cx: f32, f: Filter| {
            let half_w = self.px(110.0);
            (
                f,
                Rect {
                    left: cx as i32 - half_w,
                    top: bar_top,
                    right: cx as i32 + half_w,
                    bottom: bar_top + self.px(BAR_H),
                },
            )
        };
        self.bar = vec![
            item(content.x + content.w / 4.0, Filter::Windows),
            item(w as f32 / 2.0, Filter::All),
            item(content.right() - content.w / 4.0, Filter::Pinned),
        ];
    }

    /// One frame: spin, glide, float, hover, and push it all to the screen.
    fn step(&mut self, layers: Layers) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32().min(0.05);
        self.last_tick = now;
        self.fade =
            crate::geom::ease_out_cubic(crate::geom::clamp01(self.opened.elapsed().as_secs_f32() * 1000.0 / FADE_MS));

        // The sphere: drift toward the idle spin, or stop under the cursor, or
        // turn the search match to the front.
        let dragging = self.press.as_ref().is_some_and(|p| p.dragging);
        if !dragging {
            let hovering_icon = matches!(self.hovered, Some(Pick::App(_)));
            let target =
                if hovering_icon || !self.query.is_empty() { (0.0, 0.0) } else { (AUTO_SPIN * self.radius, 0.0) };
            let k = 1.0 - (-dt * SPIN_EASE).exp();
            self.spin = (self.spin.0 + (target.0 - self.spin.0) * k, self.spin.1 + (target.1 - self.spin.1) * k);
            self.rot = sphere::drag(&self.rot, self.spin.0 * dt, self.spin.1 * dt, self.radius);
            if let Some(Pick::App(i)) = self.selected().filter(|_| !self.query.is_empty()) {
                let p = sphere::apply(&self.rot, self.icons[i].home);
                self.rot = sphere::mul(&sphere::toward_front(p, 1.0 - (-dt * 5.0).exp()), &self.rot);
            }
        }
        let show_sphere = self.sphere_visible();
        let k = 1.0 - (-dt * 8.0).exp();
        let radius = self.radius * (0.6 + 0.4 * self.fade);
        for ic in &mut self.icons {
            let goal = if show_sphere && (ic.matched || self.query.is_empty()) {
                1.0
            } else if show_sphere {
                0.12
            } else {
                0.0
            };
            ic.shown += (goal - ic.shown) * k;
            let p = sphere::apply(&self.rot, ic.home);
            let (ox, oy, f) = sphere::project(p, radius);
            (ic.x, ic.y, ic.size, ic.z) = (self.center.0 + ox, self.center.1 + oy, self.icon_base * f / 1.34, p[2]);
        }

        // Windows glide toward their slots.
        let k = 1.0 - (-dt * GLIDE).exp();
        for c in &mut self.windows {
            let s = c.slot;
            c.pos = RectF {
                x: c.pos.x + (s.x - c.pos.x) * k,
                y: c.pos.y + (s.y - c.pos.y) * k,
                w: c.pos.w + (s.w - c.pos.w) * k,
                h: c.pos.h + (s.h - c.pos.h) * k,
            };
        }

        // Hover follows whatever is under the cursor now, since things move.
        if !dragging {
            let mut pt = POINT { x: 0, y: 0 };
            unsafe { GetCursorPos(&mut pt) };
            self.hovered = self.hit(pt.x - self.origin.0, pt.y - self.origin.1);
        }

        self.push_thumbs();
        self.render_sphere(layers.sphere);
        self.invalidate_moving(layers);
        self.frames += 1;
        self.busy += now.elapsed().as_secs_f32();
        unsafe {
            SetLayeredWindowAttributes(layers.backdrop, 0, (BACKDROP_ALPHA * self.fade).round() as u8, LWA_ALPHA);
            let a = (255.0 * self.fade).round() as u8;
            for h in [layers.windows, layers.chrome] {
                SetLayeredWindowAttributes(h, KEY, a, LWA_COLORKEY | LWA_ALPHA);
            }
        }
    }

    fn push_thumbs(&self) {
        for (i, c) in self.windows.iter().enumerate() {
            if c.thumb == 0 {
                continue;
            }
            let props = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION
                    | DWM_TNP_RECTSOURCE
                    | DWM_TNP_OPACITY
                    | DWM_TNP_VISIBLE
                    | DWM_TNP_SOURCECLIENTAREAONLY,
                rcDestination: self.drawn(i).to_win(),
                rcSource: c.src,
                opacity: (255.0 * self.fade).round() as u8,
                fVisible: c.visible as _,
                fSourceClientAreaOnly: 0,
            };
            unsafe { DwmUpdateThumbnailProperties(c.thumb, &props) };
        }
    }

    /// Draws the sphere's icons back to front and hands the pixels to DWM.
    fn render_sphere(&mut self, hwnd: HWND) {
        let (bx, by) = (self.sphere_box.left as f32, self.sphere_box.top as f32);
        let mut order: Vec<usize> = (0..self.icons.len()).filter(|&i| self.icons[i].shown > 0.01).collect();
        order.sort_by(|&a, &b| self.icons[a].z.total_cmp(&self.icons[b].z));
        let rects: Vec<RectF> = order.iter().map(|&i| self.icon_rect(i)).collect();
        let hovered = match self.hovered {
            Some(Pick::App(i)) => Some(i),
            _ => None,
        };
        let accent = accent_rgb(self.accent);
        let (scale, fade) = (self.scale, self.fade);
        let Some(surface) = self.surface.as_mut() else { return };
        let (w, h) = (surface.w, surface.h);
        let canvas = surface.pixels();
        canvas.fill(0);
        for (&i, r) in order.iter().zip(&rects) {
            let ic = &self.icons[i];
            let depth = (ic.z + 1.0) / 2.0;
            let opacity = (0.30 + 0.70 * depth) * ic.shown;
            let brightness = 0.55 + 0.45 * depth;
            glass::draw(canvas, w, h, &ic.mips, r.x - bx, r.y - by, r.w, opacity, brightness);
            if hovered == Some(i) {
                glass::draw_ring(canvas, w, h, r.x - bx, r.y - by, r.w, scale, accent);
            }
        }
        unsafe {
            let dst = POINT { x: self.origin.0 + self.sphere_box.left, y: self.origin.1 + self.sphere_box.top };
            let size = SIZE { cx: w as i32, cy: h as i32 };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: (255.0 * fade).round() as u8,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            UpdateLayeredWindow(hwnd, null_mut(), &dst, &size, surface.dc, &src, 0, &blend, ULW_ALPHA);
        }
    }

    /// Repaints what moved since last frame: minimized windows' tiles on the
    /// windows layer, and the hover ring and tooltip on the chrome layer.
    fn invalidate_moving(&mut self, layers: Layers) {
        let pad = self.px(10.0);
        let tiles: Vec<Rect> = (0..self.windows.len())
            .filter(|&i| self.windows[i].thumb == 0 && self.windows[i].visible)
            .map(|i| inflate(self.drawn(i), pad, pad))
            .collect();
        if tiles != self.painted_tiles {
            for r in self.painted_tiles.iter().chain(&tiles) {
                unsafe { InvalidateRect(layers.windows, &r.to_win(), 0) };
            }
            self.painted_tiles = tiles;
        }
        let chrome = self.selected().map(|p| {
            let anchor = self.anchor(p);
            Rect {
                left: anchor.left - self.px(30.0),
                top: anchor.top - self.px(110.0),
                right: anchor.right.max(anchor.left + self.px(470.0)) + self.px(30.0),
                bottom: anchor.bottom + self.px(110.0),
            }
        });
        if chrome != self.painted_chrome {
            for r in self.painted_chrome.iter().chain(chrome.iter()) {
                unsafe { InvalidateRect(layers.chrome, &r.to_win(), 0) };
            }
            self.painted_chrome = chrome;
        }
    }

    /// The on-screen rectangle of a picked thing.
    fn anchor(&self, pick: Pick) -> Rect {
        match pick {
            Pick::Window(i) => self.drawn(i),
            Pick::App(i) => self.icon_rect(i).to_rect(),
        }
    }

    unsafe fn paint_windows(&self, hdc: HDC) {
        unsafe {
            self.paint_search(hdc);
            for (i, c) in self.windows.iter().enumerate() {
                if c.visible && c.thumb == 0 {
                    self.paint_tile(hdc, i, self.drawn(i));
                }
            }
            let nothing = !self.windows.iter().any(|c| c.visible)
                && !(self.sphere_visible() && self.icons.iter().any(|i| i.matched));
            if nothing {
                let (w, h) = self.size;
                let r = Rect {
                    left: w / 2 - self.px(120.0),
                    top: h / 2 - self.px(20.0),
                    right: w / 2 + self.px(120.0),
                    bottom: h / 2 + self.px(20.0),
                };
                round_fill(hdc, r, self.px(8.0), SEARCH_BG);
                text(hdc, self.fonts.search, TEXT_DIM, "No matches", r, DT_CENTER);
            }
            self.paint_bar(hdc);
        }
    }

    /// An opaque glass tile for a minimized window, rendered once per size.
    unsafe fn paint_tile(&self, hdc: HDC, i: usize, r: Rect) {
        let (w, h) = (r.width().max(1), r.height().max(1));
        let mut tiles = self.tiles.borrow_mut();
        let px = tiles.entry((i, w, h)).or_insert_with(|| {
            let style = glass::Style {
                scale: self.scale,
                accent: accent_rgb(self.accent),
                under: Some(UNDER_GLASS),
                running: 0,
                hot: false,
                dim: true,
            };
            glass::tile(w as usize, h as usize, self.windows[i].icon.as_ref(), &style)
        });
        unsafe { blit(hdc, r.left, r.top, w, h, &px.data) };
    }

    unsafe fn paint_search(&self, hdc: HDC) {
        let r = self.search;
        unsafe {
            round_fill(hdc, r, r.height(), SEARCH_BG);
            // Magnifier: a ring and a handle.
            let d = self.px(14.0);
            let (cx, cy) = (r.left + self.px(22.0), (r.top + r.bottom) / 2 - self.px(1.0));
            let pen = CreatePen(PS_SOLID, self.px(2.0).max(1), TEXT_DIM);
            let old_pen = SelectObject(hdc, pen);
            let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
            Ellipse(hdc, cx - d / 2, cy - d / 2, cx + d / 2, cy + d / 2);
            MoveToEx(hdc, cx + d / 3, cy + d / 3, null_mut());
            LineTo(hdc, cx + d * 2 / 3, cy + d * 2 / 3);
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);
            DeleteObject(pen);
            let field = Rect { left: r.left + self.px(42.0), right: r.right - self.px(18.0), ..r };
            if self.query.is_empty() {
                text(hdc, self.fonts.search, TEXT_DIM, "Type to search", field, DT_LEFT);
            } else {
                text(hdc, self.fonts.search, TEXT, &format!("{}▏", self.query), field, DT_LEFT);
            }
        }
    }

    unsafe fn paint_bar(&self, hdc: HDC) {
        let (w, _) = self.size;
        let Some(first) = self.bar.first() else { return };
        let strip = Rect { left: 0, top: first.1.top, right: w, bottom: first.1.bottom };
        let windows = self.windows.iter().filter(|c| c.visible).count();
        let pinned = self.icons.iter().filter(|i| i.matched).count();
        unsafe {
            fill(hdc, strip, BAR_BG);
            for &(f, r) in &self.bar {
                let label = match f {
                    Filter::All => "All".to_string(),
                    Filter::Windows => format!("Windows  {windows}"),
                    Filter::Pinned => format!("Pinned  {pinned}"),
                };
                let active = f == self.filter;
                let font = if active { self.fonts.bar_active } else { self.fonts.bar };
                text(hdc, font, if active { TEXT } else { TEXT_DIM }, &label, r, DT_CENTER);
            }
        }
    }

    /// Chrome layer: a ring around the selected window, and the tooltip.
    unsafe fn paint_chrome(&self, hdc: HDC) {
        let Some(pick) = self.selected() else { return };
        let r = self.anchor(pick);
        let (title, subtitle) = match pick {
            Pick::Window(i) => (&self.windows[i].title, &self.windows[i].subtitle),
            Pick::App(i) => (&self.icons[i].title, &self.icons[i].subtitle),
        };
        unsafe {
            if let Pick::Window(_) = pick {
                // A ring, and a softer second ring outside it as a glow.
                let ring = self.px(2.0).max(2);
                frame(hdc, inflate(r, self.px(3.0) + ring, self.px(3.0) + ring), ring, dim(self.accent));
                frame(hdc, inflate(r, ring, ring), ring, self.accent);
            }

            // Tooltip below (above near the bottom), like FL's.
            let pad = self.px(9.0);
            let measure = |font: HFONT, s: &str| {
                let old = SelectObject(hdc, font);
                let mut m = RECT { left: 0, top: 0, right: self.px(420.0), bottom: 0 };
                DrawTextW(hdc, wide(s).as_ptr(), -1, &mut m, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
                SelectObject(hdc, old);
                (m.right.min(self.px(420.0)), m.bottom)
            };
            let (tw, th) = measure(self.fonts.title, title);
            let (sw, sh) = measure(self.fonts.small, subtitle);
            let (bw, bh) = (tw.max(sw) + 2 * pad, th + sh + 2 * pad);
            let below = r.bottom + self.px(8.0);
            let limit = self.bar.first().map_or(self.size.1, |b| b.1.top);
            let top = if below + bh > limit { r.top - self.px(8.0) - bh } else { below };
            let left = ((r.left + r.right) / 2 - bw / 2).clamp(self.px(8.0), self.size.0 - bw - self.px(8.0));
            let tip = Rect { left, top, right: left + bw, bottom: top + bh };
            round_fill(hdc, tip, self.px(6.0), TIP_BG);
            let line = |y: i32, h: i32| Rect { left: tip.left + pad, top: y, right: tip.right - pad, bottom: y + h };
            text(hdc, self.fonts.title, TEXT, title, line(tip.top + pad, th), DT_LEFT);
            text(hdc, self.fonts.small, TEXT_DIM, subtitle, line(tip.top + pad + th, sh), DT_LEFT);
        }
    }
}

/// The accent color at half strength over the backdrop, for the glow ring.
fn dim(c: COLORREF) -> COLORREF {
    let ch = |shift: u32| (((c >> shift) & 0xFF) / 2 + 8) as u8;
    let d = rgb(ch(0), ch(8), ch(16));
    if d == KEY { rgb(0x80, 0, 0x80) } else { d }
}

unsafe fn fill(hdc: HDC, r: Rect, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(hdc, &r.to_win(), brush);
        DeleteObject(brush);
    }
}

/// A rectangle outline `width` pixels thick, inside `r`.
unsafe fn frame(hdc: HDC, r: Rect, width: i32, color: COLORREF) {
    unsafe {
        for side in [
            Rect { bottom: r.top + width, ..r },
            Rect { top: r.bottom - width, ..r },
            Rect { right: r.left + width, ..r },
            Rect { left: r.right - width, ..r },
        ] {
            fill(hdc, side, color);
        }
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

unsafe fn text(hdc: HDC, font: HFONT, color: COLORREF, s: &str, r: Rect, align: u32) {
    unsafe {
        let old = SelectObject(hdc, font);
        SetBkMode(hdc, TRANSPARENT as _);
        SetTextColor(hdc, color);
        let mut rc = r.to_win();
        DrawTextW(
            hdc,
            wide(s).as_ptr(),
            -1,
            &mut rc,
            align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        SelectObject(hdc, old);
    }
}

/// Copies opaque top-down BGRA pixels to the DC.
unsafe fn blit(hdc: HDC, x: i32, y: i32, w: i32, h: i32, px: &[u8]) {
    let mut bmi: BITMAPINFO = unsafe { zeroed() };
    bmi.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        ..unsafe { zeroed() }
    };
    unsafe {
        SetDIBitsToDevice(
            hdc,
            x,
            y,
            w as u32,
            h as u32,
            0,
            0,
            0,
            h as u32,
            px.as_ptr() as *const c_void,
            &bmi,
            DIB_RGB_COLORS,
        )
    };
}

/// `--preview-tiles <file.bmp>`: renders pinned apps' glass tiles (idle,
/// running, several windows) on the backdrop color to a bitmap, plus a strip
/// at sphere sizes, to judge the look without opening the launcher.
pub fn preview_tiles(path: &str) {
    let apps = taskbar::pinned();
    let (size, gap, cols) = (140usize, 16usize, 8usize);
    let shown: Vec<&App> = apps.iter().take(cols * 2).collect();
    let variants = [0usize, 1, 2];
    let rows_per = shown.len().div_ceil(cols);
    let (w, h) = (cols * (size + gap) + gap, (rows_per * variants.len() + 1) * (size + gap) + gap);
    let bg = [(UNDER_GLASS[2] * 255.0) as u8, (UNDER_GLASS[1] * 255.0) as u8, (UNDER_GLASS[0] * 255.0) as u8, 255];
    let mut canvas: Vec<u8> = bg.iter().copied().cycle().take(w * h * 4).collect();
    let accent = accent_rgb(fan::accent_color());
    for (vi, &running) in variants.iter().enumerate() {
        for (n, app) in shown.iter().enumerate() {
            let style = glass::Style { scale: 1.0, accent, under: None, running, hot: false, dim: running == 0 };
            let mips = Mips::new(glass::tile(size, size, app_icon(app).as_ref(), &style));
            let (cx, cy) = (gap + (n % cols) * (size + gap), gap + (vi * rows_per + n / cols) * (size + gap));
            glass::draw(&mut canvas, w, h, &mips, cx as f32, cy as f32, size as f32, 1.0, 1.0);
        }
    }
    // Last row: one tile at shrinking sphere sizes and depths.
    if let Some(app) = shown.first() {
        let style = glass::Style { scale: 1.0, accent, under: None, running: 1, hot: false, dim: false };
        let mips = Mips::new(glass::tile(176, 176, app_icon(app).as_ref(), &style));
        let y = (gap + rows_per * variants.len() * (size + gap)) as f32;
        let mut x = gap as f32;
        for (k, s) in [140.0f32, 110.0, 85.0, 64.0, 48.0, 36.0].iter().enumerate() {
            let depth = 1.0 - k as f32 / 6.0;
            glass::draw(&mut canvas, w, h, &mips, x, y, *s, 0.3 + 0.7 * depth, 0.55 + 0.45 * depth);
            if k == 0 {
                glass::draw_ring(&mut canvas, w, h, x, y, *s, 1.0, accent);
            }
            x += s + gap as f32 * 2.0;
        }
    }
    // A top-down 32-bit BMP.
    let mut file = Vec::with_capacity(54 + canvas.len());
    file.extend(b"BM");
    file.extend(((54 + canvas.len()) as u32).to_le_bytes());
    file.extend([0u8; 4]);
    file.extend(54u32.to_le_bytes());
    file.extend(40u32.to_le_bytes());
    file.extend((w as i32).to_le_bytes());
    file.extend((-(h as i32)).to_le_bytes());
    file.extend(1u16.to_le_bytes());
    file.extend(32u16.to_le_bytes());
    file.extend([0u8; 24]);
    file.extend(&canvas);
    match std::fs::write(path, file) {
        Ok(()) => log!("preview: wrote tiles to {path}"),
        Err(e) => log!("preview: could not write {path}: {e}"),
    }
}

#[derive(Clone, Copy)]
enum Layer {
    Windows,
    Chrome,
}

/// Double-buffered paint of the dirty area: color key first, then the layer.
unsafe fn paint(hwnd: HWND, layer: Layer) {
    unsafe {
        let mut ps: PAINTSTRUCT = zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        let rc = Rect::from(ps.rcPaint);
        if !rc.is_empty() {
            let mem = CreateCompatibleDC(hdc);
            let bmp = CreateCompatibleBitmap(hdc, rc.width(), rc.height());
            let old = SelectObject(mem, bmp);
            SetViewportOrgEx(mem, -rc.left, -rc.top, null_mut());
            fill(mem, rc, KEY);
            LAUNCHER.with(|l| {
                if let Ok(l) = l.try_borrow()
                    && let Some(l) = l.as_ref()
                {
                    match layer {
                        Layer::Windows => l.paint_windows(mem),
                        Layer::Chrome => l.paint_chrome(mem),
                    }
                }
            });
            BitBlt(hdc, rc.left, rc.top, rc.width(), rc.height(), mem, rc.left, rc.top, SRCCOPY);
            SelectObject(mem, old);
            DeleteObject(bmp);
            DeleteDC(mem);
        }
        EndPaint(hwnd, &ps);
    }
}

unsafe extern "system" fn backdrop_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wparam == TIMER_ID => {
            tick();
            0
        }
        WM_LBUTTONDOWN => {
            let (x, y) = win::point_from_lparam(lparam);
            if on_press(x, y) {
                unsafe { SetCapture(hwnd) };
            }
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = win::point_from_lparam(lparam);
            on_move(x, y);
            0
        }
        WM_LBUTTONUP | WM_MBUTTONUP => {
            let (x, y) = win::point_from_lparam(lparam);
            let new_instance = msg == WM_MBUTTONUP || wparam as u32 & MK_SHIFT != 0;
            if msg == WM_MBUTTONUP {
                // A middle click never pressed the left button.
                on_press(x, y);
            }
            on_release(x, y, new_instance);
            // After on_release: releasing sends WM_CAPTURECHANGED, which needs the state.
            unsafe { ReleaseCapture() };
            0
        }
        WM_CAPTURECHANGED => {
            LAUNCHER.with_borrow_mut(|l| {
                if let Some(l) = l.as_mut() {
                    l.press = None;
                }
            });
            0
        }
        WM_RBUTTONUP => {
            cancel();
            0
        }
        WM_SETCURSOR if (lparam & 0xFFFF) as u32 == HTCLIENT => {
            let on_something = LAUNCHER.with_borrow(|l| l.as_ref().is_some_and(|l| l.hovered.is_some()));
            if on_something {
                unsafe { SetCursor(LoadCursorW(null_mut(), IDC_HAND)) };
                return 1;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// The windows, sphere and chrome layers: click-through, painted on demand.
unsafe extern "system" fn layer_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        // The sphere layer is drawn with UpdateLayeredWindow and never paints.
        WM_PAINT if LAYERS.get().is_some_and(|l| hwnd != l.sphere) => {
            let chrome = LAYERS.get().is_some_and(|l| hwnd == l.chrome);
            unsafe { paint(hwnd, if chrome { Layer::Chrome } else { Layer::Windows }) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
