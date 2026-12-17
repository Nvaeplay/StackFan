//! The launcher: a recorded gesture (action "Open the launcher") fills the
//! monitor with everything on the taskbar.
//!
//! - Center: the pinned apps as glossy glass icons on a sphere. Drag it to spin
//!   it; it turns slowly on its own and stops under the cursor. It's sized for
//!   the pinned apps and shrinks a little (springily, never past legible
//!   icons) to make room when many windows are shown; search and the filters
//!   resize it as they change what's shown.
//! - Around it: every open window as a live preview with rounded corners, in
//!   a compact ring that hugs the sphere (more rings and smaller cards when there are many). They
//!   spring out from where the windows really are, then hold still. Resting
//!   the cursor on one grows it toward the sphere, in front of it, big enough
//!   to read; it shrinks back to its own spot when the cursor leaves.
//! - Top: a search line. Typing filters everything; Enter picks the first
//!   match, turning the sphere to bring it forward first.
//! - Bottom: Windows / All / Pinned filters.
//!
//! Click a window or icon to switch to it (or start a pinned app);
//! Shift+click or middle-click starts a new instance. Esc clears the search,
//! then closes.
//!
//! Keys (see vim_input): the launcher opens in search, where every key types.
//! Tab switches to commands, shown in the search line: h/j/k/l or the arrows
//! select a window, `f` shows letter hints, Enter switches, `x` closes the
//! selected window (`x x` for one running as administrator), `/` or Tab goes
//! back to search, `?` shows help, Esc closes. Pins are never closed.
//!
//! Seven topmost windows over the monitor, bottom to top:
//! - backdrop: dims the screen and takes all mouse input;
//! - windows: color-keyed, the search line, the bar and minimized windows' tiles;
//! - previews: no surface of its own, hosts the live previews (see `previews`);
//! - sphere: per-pixel alpha (UpdateLayeredWindow), redrawn only when it moves
//!   or resizes, and not while nothing on it shows;
//! - focus: like previews, hosts a second live preview of each grown window
//!   so it shows in front of the sphere;
//! - rims: per-pixel alpha, the glass contour around every live preview (see
//!   `rim`), redrawn only where a preview moved;
//! - chrome: color-keyed, the hover ring and tooltip.
//!
//! A preview the cursor rests on grows to `zoom`'s size, by default half
//! again as big as it used to; right-click it (or press + / -) to make that
//! window's preview bigger or smaller.
//!
//! All but the backdrop are click-through, so hit testing happens in one place
//! no matter what moves or spins where.
//!
//! What runs on the GPU: DWM scales, rounds and composites every live preview
//! and all seven layers. What runs on the CPU: the sphere's icons and the
//! previews' glass rims are blended in software into bitmaps (which DWM then
//! composites), and the search line,
//! bar, tooltip and minimized windows' tiles are GDI. No window's pixels are
//! ever captured or copied.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f32::consts::PI;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::time::Instant;

use windows_sys::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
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
    ReleaseCapture, SetCapture, VK_ADD, VK_OEM_MINUS, VK_OEM_PLUS, VK_RETURN, VK_SUBTRACT,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, AppendMenuW, CreatePopupMenu, CreateWindowExW, DestroyMenu, MF_CHECKED,
    MF_GRAYED, MF_SEPARATOR, MF_STRING, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
    UPDATELAYEREDWINDOWINFO, UpdateLayeredWindowIndirect, DefWindowProcW, GCLP_HICON, GetClassLongPtrW, GetCursorPos,
    GetForegroundWindow, HICON, HTCLIENT, HTTRANSPARENT, HWND_TOPMOST, ICON_BIG, IDC_HAND, IsIconic, KillTimer,
    LWA_ALPHA, LWA_COLORKEY, LoadCursorW, SMTO_ABORTIFHUNG, SW_HIDE, SW_RESTORE, SW_SHOWNOACTIVATE, SW_SHOWNORMAL,
    SWP_NOACTIVATE, SWP_NOZORDER, SendMessageTimeoutW, SetCursor, SetForegroundWindow, SetLayeredWindowAttributes,
    SetTimer, SetWindowPos, ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WM_CAPTURECHANGED, WM_GETICON, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEMOVE, WM_NCHITTEST, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    WS_POPUP,
};

use crate::corner::{key, send_keys};
use crate::geom::{self, Rect, RectF, Spring, SpringRect};
use crate::glass::{self, Mips, Pixels};
use crate::pin_motion::{self, PinMotion};
use crate::previews::{self, Preview};
use crate::rim::{self, Look};
use crate::vim_input::{self, Session, Step};
use crate::vim_keys::{self, Mode};
use crate::zoom::{self, WindowId};
use crate::sphere::{self, Mat3, Vec3};
use crate::taskbar::{self, App, Launch};
use crate::win::{self, rgb, wide};
use crate::{desktop, fan, hooks, log, stack};

// Layout, at 96 DPI.
const MARGIN: f32 = 40.0;
const GAP: f32 = 22.0;
const CARD_MIN_H: f32 = 56.0;
const CARD_MAX_H: f32 = 230.0;
const SEARCH_W: f32 = 440.0;
const SEARCH_H: f32 = 40.0;
const BAR_H: f32 = 44.0;
/// Shell icons are loaded at this size (pixels) and scaled down into the
/// tiles, big enough for the largest front tiles' artwork.
const ICON_SOURCE: i32 = 256;
/// Largest and smallest sphere radius, as a fraction of the content area's
/// smaller side. Between them the radius follows the number of pinned apps.
const SPHERE_RADIUS: f32 = 0.30;
const SPHERE_MIN: f32 = 0.16;
/// Front icon size the sphere's radius aims for, at 96 DPI.
const ICON_WANT: f32 = 76.0;
/// Shown windows shrink the sphere from its full (pinned apps) size to make
/// room for them: by up to WINDOW_SHRINK, half of that at WINDOW_HALF windows.
const WINDOW_SHRINK: f32 = 0.35;
const WINDOW_HALF: f32 = 8.0;
/// But never so far that front icons get smaller than this (96 DPI), unless
/// they're smaller than that at full size.
const ICON_LEGIBLE: f32 = 56.0;
/// The restored grow: a hovered window grew to about this height (96 DPI),
/// at most FOCUS_MAX_SHARE of the area's height, and by at least
/// FOCUS_MIN_GROW. It now grows `zoom` times that (see `zoom`), once the
/// cursor has rested on it for FOCUS_DELAY seconds.
const FOCUS_H: f32 = 420.0;
const FOCUS_MAX_SHARE: f32 = 0.6;
const FOCUS_MIN_GROW: f32 = 1.25;
const FOCUS_DELAY: f32 = 0.09;
/// Hovered icons grow by this factor.
const ICON_HOVER: f32 = 1.12;
/// Pinned icons are drawn this much bigger than the size the sphere's
/// spacing is worked out for (`sphere_geometry`'s icon size), which still
/// sets the radius, its limits and how far windows shrink it.
const ICON_SCALE: f32 = 1.5;

// Motion.
const FADE_MS: f32 = 160.0;
const FRAME_MS: u32 = 8;
const TIMER_ID: usize = 1;
const BACKDROP_ALPHA: f32 = 215.0;
/// Idle spin, in sphere radii per second at the equator.
const AUTO_SPIN: f32 = 0.16;
/// How quickly the spin settles toward its target speed, per second.
const SPIN_EASE: f32 = 2.2;
/// Springs: angular frequency (radians per second) and damping ratio. Cards
/// overshoot their places a touch; focus grows with a little give.
const GLIDE_FREQ: f32 = 13.0;
const GLIDE_DAMP: f32 = 0.78;
const FOCUS_FREQ: f32 = 17.0;
const FOCUS_DAMP: f32 = 0.82;
/// The sphere resizes critically damped, so it never overshoots its full size
/// (the size its bitmap is made for).
const RADIUS_FREQ: f32 = 14.0;
/// A preview's glass rim shows once it's within this far (96 DPI) of its
/// spot, fully when it's there.
const RIM_LANDING: f32 = 48.0;
/// Pins keep this far (96 DPI) clear of a grown preview's glass, besides
/// pin_motion's own margin.
const PIN_GAP: f32 = 4.0;
/// The hovered window keeps the hover this far (96 DPI) past its edge.
const HOVER_KEEP: f32 = 6.0;
/// Movement before a press becomes a drag instead of a click.
const DRAG_SLOP: f32 = 5.0;
/// Pins whose app has a window on the current desktop glow all around; the
/// glow fades in this long after opening, over HERE_MS, then rests.
const HERE_DELAY_MS: f32 = 120.0;
const HERE_MS: f32 = 600.0;
/// While open, how often to check the virtual desktop hasn't been switched.
const DESKTOP_CHECK_MS: u128 = 300;
/// Windows asked about for that check, at most.
const DESKTOP_WITNESSES: usize = 6;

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

/// An open window, in the ring around the sphere.
struct WinCard {
    hwnd: HWND,
    /// Live preview; None for minimized windows, which get a glass icon tile.
    thumb: Option<Preview>,
    src: RECT,
    title: String,
    subtitle: String,
    haystack: String,
    icon: Option<Pixels>,
    aspect: f32,
    /// Where it's heading, and where it is now (before focus).
    slot: RectF,
    motion: SpringRect,
    visible: bool,
    /// 0 at its spot, 1 grown in front of the sphere.
    focus: Spring,
    /// A second preview, on the focus layer, while it's grown at all.
    focus_thumb: Option<Preview>,
    /// What was last sent to DWM for each preview, to skip repeats.
    pushed: Option<(Rect, u8, bool)>,
    focus_pushed: Option<(Rect, u8)>,
    /// The window, for its own zoom.
    id: WindowId,
    /// It has a live preview (it isn't minimized, and DWM previews it).
    live: bool,
    /// Where on its spot (0-1 across, 0-1 down) the cursor rested when it
    /// began to grow: the grown preview keeps that point under the cursor.
    anchor: Option<(f32, f32)>,
    /// Closed with `x`: no longer shown.
    closed: bool,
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
    /// Its app had a window on the current desktop at opening.
    here: bool,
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
    /// What the cursor has been over since when, for the focus delay. Kept
    /// apart from `hovered`, which typing and filtering clear, so a keystroke
    /// doesn't make the grown card shrink and grow again.
    hover_seen: (Option<Pick>, Instant),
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
    /// Sphere size now, springing toward `radius_to`, which follows how many
    /// windows are shown. The full size (no windows) sets the bitmap and tiles.
    radius: Spring,
    radius_to: f32,
    full_radius: f32,
    full_icon: f32,
    sphere_box: Rect,
    rot: Mat3,
    /// Spin in pixels per second at the sphere's surface (x, y).
    spin: (f32, f32),
    /// The card whose focus thumbnail was registered last, so drawn on top.
    focus_top: Option<usize>,
    /// What the sphere layer shows now, to skip redrawing a still sphere.
    sphere_shown: Option<SphereFrame>,
    /// Backdrop and layer opacity last set, to skip repeats once faded in.
    alpha_shown: Option<(u8, u8)>,
    press: Option<Press>,
    surface: Option<Surface>,
    /// Regions painted last frame that move: minimized tiles, and the chrome.
    painted_tiles: Vec<Rect>,
    painted_chrome: Option<Rect>,
    /// Opaque glass tiles for minimized windows, by (card, width, height).
    tiles: RefCell<HashMap<(usize, i32, i32), Pixels>>,
    /// Frames drawn and the time spent drawing them, logged on close, with
    /// how many redrew the sphere and how many thumbnail updates went to DWM.
    frames: u32,
    busy: f32,
    sphere_frames: u32,
    thumb_updates: u32,
    /// Windows' Animation effects are on: the desktop cue grows in, else it
    /// just shows.
    motion: bool,
    /// Windows that were on the current desktop at opening, or weren't, and
    /// when that was last checked. If any changes, the desktop was switched.
    witnesses: Vec<(HWND, bool)>,
    desktop_checked: Instant,
    /// The previews' glass contour, and the zoom for windows with none of their own.
    look: Look,
    zoom_default: f32,
    /// Rims as last drawn (back to front), their bitmap, and the fade they
    /// were last handed to DWM at.
    rims_shown: Vec<rim::Shape>,
    rims: Option<Surface>,
    rims_fade: Option<u8>,
    rim_frames: u32,
    rim_busy: f32,
    /// The window card whose menu is open: it keeps the hover meanwhile.
    held: Option<usize>,
    /// Pins making way for the grown preview in front of the sphere.
    pins: PinMotion,
    /// Search and command mode, keyboard selection, hints and help.
    vim: Session,
}

/// The inputs to one picture of the sphere.
struct SphereFrame {
    rot: Mat3,
    radius: f32,
    hovered: Option<usize>,
    shown: Vec<u8>,
    fade: u8,
    /// How far the desktop cue has grown in, 255 at rest.
    here: u8,
    /// Each pin's offset from its home (pins making way), empty when all are home.
    offsets: Vec<(f32, f32)>,
}

impl SphereFrame {
    /// Nothing on it shows, however it's turned or sized.
    fn blank(&self) -> bool {
        self.shown.iter().all(|&s| s == 0)
    }

    /// The same picture, give or take a turn or resize too small to see (1e-4
    /// radians and a quarter pixel are well under a pixel at any sphere
    /// size). Two blank pictures are always the same.
    fn same(&self, o: &SphereFrame) -> bool {
        if self.blank() && o.blank() {
            return true;
        }
        let still = self.rot.iter().flatten().zip(o.rot.iter().flatten()).all(|(a, b)| (a - b).abs() < 1e-4);
        still
            && (self.radius - o.radius).abs() < 0.25
            && self.hovered == o.hovered
            && self.shown == o.shown
            && self.fade == o.fade
            && self.here == o.here
            && self.offsets.len() == o.offsets.len()
            && self.offsets.iter().zip(&o.offsets).all(|(a, b)| (a.0 - b.0).abs() < 0.1 && (a.1 - b.1).abs() < 0.1)
    }
}

#[derive(Clone, Copy)]
struct Layers {
    backdrop: HWND,
    windows: HWND,
    previews: HWND,
    sphere: HWND,
    focus: HWND,
    rims: HWND,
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
        let host_class = class("StackFanLauncherPreviews", host_proc, null_mut());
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
        // Each layer is owned by the one below it, which keeps them in order.
        // The previews' hosts have no surface: only the previews in them show.
        let host = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE;
        let previews = create(host, &host_class, windows);
        let sphere = create(passive, &sphere_class, previews);
        let focus = create(host, &host_class, sphere);
        let rims = create(passive, &sphere_class, focus);
        let chrome = create(passive, &chrome_class, rims);
        SetLayeredWindowAttributes(chrome, KEY, 0, LWA_COLORKEY | LWA_ALPHA);
        LAYERS.set(Some(Layers { backdrop, windows, previews, sphere, focus, rims, chrome }));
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

/// Sphere radius and the front icon size for `n` icons. The radius grows with
/// the number of icons so they keep about the same size, within limits set by
/// the monitor.
fn sphere_geometry(content: RectF, n: usize, scale: f32) -> (f32, f32) {
    let side = content.w.min(content.h);
    // The icon size formula below, solved for the radius that gives ICON_WANT.
    let want = ICON_WANT * scale * 1.33 / 0.52 * (n.max(8) as f32 / (4.0 * PI)).sqrt();
    let radius = want.clamp(SPHERE_MIN * side, SPHERE_RADIUS * side);
    let spacing = radius * (4.0 * PI / n.max(8) as f32).sqrt();
    let base = (0.52 * spacing / 1.33).clamp(36.0 * scale, 128.0 * scale);
    (radius, base)
}

/// The sphere's size with `windows` windows shown around it, from its full
/// size and front icon size: smaller with more windows, approaching
/// 1 - WINDOW_SHRINK, but never so small that icons drop below ICON_LEGIBLE.
fn crowded_radius(full_radius: f32, full_icon: f32, windows: usize, scale: f32) -> f32 {
    let n = windows as f32;
    let crowd = 1.0 - WINDOW_SHRINK * n / (n + WINDOW_HALF);
    let legible = (ICON_LEGIBLE * scale / full_icon.max(1.0)).min(1.0);
    full_radius * crowd.max(legible)
}

/// Half the side of the square a sphere of `radius` with front icon size
/// `icon` needs: tilted and hovered icons and the hover ring included.
fn sphere_half(radius: f32, icon: f32, scale: f32) -> f32 {
    radius * 1.08 + icon * 1.34 * ICON_HOVER / 2.0 + 14.0 * scale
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
        sphere_tile(app, tile_px(base * ICON_SCALE), scale);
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
            "probe: {:2}. {} \"{}\" windows={} here={} icon={} launch={}",
            i + 1,
            if app.pinned { "pinned " } else { "running" },
            name,
            app.windows.len(),
            desktop::any_here(app.windows.iter().map(|&w| desktop::on_current(w))),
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
    for (_, hwnd, ai) in order {
        let app = &apps[ai];
        let minimized = unsafe { IsIconic(hwnd) } != 0;
        let frame = win::frame_bounds(hwnd).filter(|f| !f.is_empty() && !minimized);
        let thumb = frame.and_then(|_| Preview::new(layers.previews, hwnd));
        let live = thumb.is_some();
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
            icon: if thumb.is_none() { app_icon(app) } else { None },
            thumb,
            src: fan::source_crop(hwnd),
            haystack: format!("{title} {subtitle}").to_lowercase(),
            title,
            subtitle,
            aspect: frame.map_or(1.0, |f| (f.width() as f32 / f.height() as f32).clamp(0.5, 2.6)),
            slot: home,
            motion: SpringRect::new(home),
            visible: true,
            focus: Spring::new(0.0),
            focus_thumb: None,
            pushed: None,
            focus_pushed: None,
            id: WindowId::of(hwnd),
            live,
            anchor: None,
            closed: false,
        });
    }
    zoom::prune();
    if let Some(p) = windows.iter().find_map(|c| c.thumb.as_ref()) {
        if !p.rounded() {
            log!("launcher: previews have square corners");
        }
    }

    // Which windows are on this desktop, asked once per opening. The taskbar
    // list already leaves out cloaked windows, those on other desktops.
    let asked = Instant::now();
    let membership: HashMap<HWND, Option<bool>> =
        apps.iter().flat_map(|a| a.windows.iter()).map(|&h| (h, desktop::on_current(h))).collect();
    let here = |a: &App| desktop::any_here(a.windows.iter().map(|h| membership[h]));
    let mut witnesses: Vec<(HWND, bool)> = membership.iter().filter_map(|(&h, &m)| Some((h, m?))).collect();
    witnesses.sort_by_key(|&(_, m)| !m);
    witnesses.truncate(DESKTOP_WITNESSES);

    let pinned: Vec<usize> = (0..apps.len()).filter(|&i| apps[i].pinned).collect();
    let (radius, icon_base) = sphere_geometry(content, pinned.len(), scale);
    let px = tile_px(icon_base * ICON_SCALE);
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
                here: here(a),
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
    log!(
        "launcher: {} window(s), {} pinned app(s), {} with a window on this desktop ({} of {} window(s) unknown, {} us)",
        windows.len(),
        icons.len(),
        icons.iter().filter(|ic| ic.here).count(),
        membership.values().filter(|m| m.is_none()).count(),
        membership.len(),
        asked.elapsed().as_micros()
    );

    let center = (content.x + content.w / 2.0, content.y + content.h / 2.0);
    // Made for the full size; a crowded sphere only ever draws smaller.
    let half = sphere_half(radius, icon_base * ICON_SCALE, scale).ceil() as i32;
    let sphere_box = Rect {
        left: center.0 as i32 - half,
        top: center.1 as i32 - half,
        right: center.0 as i32 + half,
        bottom: center.1 as i32 + half,
    };
    let surface = unsafe { Surface::new(sphere_box.width(), sphere_box.height()) };
    let rims = unsafe { Surface::new(mon.width(), mon.height()) };
    let settings = crate::settings::get();

    let ui = |px: f32| win::ui_font(px * scale);
    let now = Instant::now();
    let mut launcher = Launcher {
        windows,
        icons,
        apps,
        hovered: None,
        hover_seen: (None, now),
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
        radius: Spring::new(radius),
        radius_to: radius,
        full_radius: radius,
        full_icon: icon_base,
        sphere_box,
        rot: sphere::IDENTITY,
        spin: (0.0, 0.0),
        focus_top: None,
        sphere_shown: None,
        alpha_shown: None,
        press: None,
        surface,
        painted_tiles: Vec::new(),
        painted_chrome: None,
        tiles: RefCell::new(HashMap::new()),
        frames: 0,
        busy: 0.0,
        sphere_frames: 0,
        thumb_updates: 0,
        motion: crate::studio::motion_enabled(),
        witnesses,
        desktop_checked: now,
        look: Look::new(settings.contour, scale),
        zoom_default: zoom::clamp(settings.zoom),
        rims_shown: Vec::new(),
        rims,
        rims_fade: None,
        rim_frames: 0,
        rim_busy: 0.0,
        held: None,
        pins: PinMotion::new(),
        vim: Session::new(vim_keys::Surface::Launcher, (x - mon.left, y - mon.top)),
    };
    launcher.relayout();
    // Opens at the size for what's shown; only later changes spring.
    launcher.radius = Spring::new(launcher.radius_to);
    launcher.spin = (AUTO_SPIN * launcher.radius_to, 0.0);
    launcher.step(layers);
    LAUNCHER.with_borrow_mut(|l| *l = Some(launcher));
    hooks::set_launcher_open(true);

    unsafe {
        SetWindowPos(layers.backdrop, HWND_TOPMOST, mon.left, mon.top, mon.width(), mon.height(), SWP_NOACTIVATE);
        for h in [layers.windows, layers.previews, layers.focus, layers.chrome] {
            SetWindowPos(h, null_mut(), mon.left, mon.top, mon.width(), mon.height(), SWP_NOACTIVATE | SWP_NOZORDER);
            InvalidateRect(h, null(), 0);
        }
        for h in [layers.backdrop, layers.windows, layers.previews, layers.sphere, layers.focus, layers.rims, layers.chrome] {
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
    let Some(mut l) = LAUNCHER.with_borrow_mut(|l| l.take()) else { return };
    if l.frames > 0 {
        log!(
            "launcher: {} frame(s), {:.1} ms each on average; sphere drawn {} time(s); {} preview update(s), {} made",
            l.frames,
            l.busy * 1000.0 / l.frames as f32,
            l.sphere_frames,
            l.thumb_updates,
            previews::take_made()
        );
        log!(
            "launcher: rims ({}) redrawn {} time(s), {:.2} ms each on average; {} window(s) with their own zoom",
            l.look.contour.id(),
            l.rim_frames,
            l.rim_busy * 1000.0 / l.rim_frames.max(1) as f32,
            zoom::count()
        );
    }
    unsafe {
        for c in &mut l.windows {
            (c.thumb, c.focus_thumb) = (None, None);
        }
        previews::commit();
        if let Some(layers) = LAYERS.get() {
            KillTimer(layers.backdrop, TIMER_ID);
            for h in [layers.chrome, layers.rims, layers.focus, layers.sphere, layers.previews, layers.windows, layers.backdrop] {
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

/// A key typed while the launcher is open (forwarded by the keyboard hook;
/// see vim_input for the packing).
pub fn on_key(packed: isize) {
    enum Then {
        Nothing,
        Cancel,
        Pick(Pick),
    }
    let (vk, _) = vim_input::unpack(packed);
    let then = LAUNCHER.with_borrow_mut(|l| {
        let Some(l) = l.as_mut() else { return Then::Nothing };
        if matches!(vk, VK_OEM_PLUS | VK_ADD | VK_OEM_MINUS | VK_SUBTRACT) {
            // Zoom the targeted preview; the hover stays.
            l.zoom_step(if matches!(vk, VK_OEM_PLUS | VK_ADD) { 1 } else { -1 });
            return Then::Nothing;
        }
        // In search, Enter picks as it always has: the hovered thing (pins
        // included), else the first match.
        if vk == VK_RETURN && l.vim.keys.mode() == Mode::Search && l.vim.keys.selected().is_none() {
            return l.selected().map_or(Then::Nothing, Then::Pick);
        }
        let targets = l.targets();
        let step = l.vim.key(packed, &targets, |_| Ok(()));
        match step {
            Step::Nothing | Step::Redraw => {}
            Step::Search => {
                l.query = l.vim.keys.query().to_lowercase();
                l.hovered = None;
                l.relayout();
                let targets = l.targets();
                l.vim.refresh(&targets);
            }
            Step::Activate(id) => {
                return l.windows.iter().position(|c| c.hwnd as isize == id && !c.closed).map_or(Then::Nothing, |i| Then::Pick(Pick::Window(i)));
            }
            Step::Dismiss => return Then::Cancel,
            Step::Closing(id) => {
                if let Some(c) = l.windows.iter_mut().find(|c| c.hwnd as isize == id) {
                    c.closed = true;
                    (c.thumb, c.focus_thumb) = (None, None);
                }
                l.hovered = None;
                l.relayout();
                let targets = l.targets();
                l.vim.refresh(&targets);
            }
        }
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

/// Repaints the search line and chrome (the status line changed).
pub fn redraw() {
    if is_open() {
        invalidate_all();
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
    let switched = LAUNCHER.with_borrow_mut(|l| {
        let Some(l) = l.as_mut() else { return false };
        l.step(layers);
        l.desktop_switched(layers)
    });
    if switched {
        // What it shows belongs to the desktop left behind, so close; the
        // next opening shows this one. Focus isn't handed back: that would
        // switch back to the window's desktop.
        log!("launcher: closed, the virtual desktop was switched");
        hide();
    }
}

/// Which of `cards` (index, shape as drawn with its glass lip, corner radius,
/// focus) is on top at (x, y). Grown cards are drawn in front, so they're
/// tried first: the hovered one, then any still shrinking, biggest first,
/// then the rest. Each is hit by its rounded shape, so a click just past a
/// rounded corner isn't a click on it. The hovered card also keeps the hover
/// `keep` pixels past its edge, so a card moving under a still cursor
/// (springing into place, or shrinking back) doesn't flicker in and out.
fn top_card(cards: &[(usize, Rect, f32, f32)], hovered: Option<usize>, keep: i32, x: i32, y: i32) -> Option<usize> {
    let rank = |&(i, _, _, focus): &(usize, Rect, f32, f32)| focus + if hovered == Some(i) { 10.0 } else { 0.0 };
    let mut order: Vec<&(usize, Rect, f32, f32)> = cards.iter().collect();
    order.sort_by(|a, b| rank(b).total_cmp(&rank(a)));
    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
    order
        .into_iter()
        .find(|&&(i, r, radius, _)| {
            let k = if hovered == Some(i) { keep as f32 } else { 0.0 };
            rim::sd(px, py, RectF::from(r), radius) <= k
        })
        .map(|&(i, _, _, _)| i)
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
        let on_sphere = l.grabs_sphere(x, y);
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
        let radius = l.radius.pos;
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

/// Where (x, y) is on `spot`, 0-1 across and down.
fn anchor_on(spot: RectF, x: i32, y: i32) -> (f32, f32) {
    let u = ((x as f32 + 0.5 - spot.x) / spot.w.max(1.0)).clamp(0.0, 1.0);
    let v = ((y as f32 + 0.5 - spot.y) / spot.h.max(1.0)).clamp(0.0, 1.0);
    (u, v)
}

const MENU_LARGER: usize = 1;
const MENU_SMALLER: usize = 2;
const MENU_DEFAULT: usize = 3;
const MENU_RESET_ALL: usize = 4;
const MENU_CLOSE: usize = 5;

/// A right-click: on a live preview, its zoom menu; anywhere else, closes as
/// before. While the menu is open the preview keeps the hover (and its grown
/// size), and keys go to the menu, so Esc closes only the menu. The click
/// that dismisses the menu never reaches the launcher: its press went to the
/// menu, and a release without a press does nothing.
fn on_right_click(hwnd: HWND, x: i32, y: i32) {
    let target = LAUNCHER.with_borrow_mut(|l| {
        let l = l.as_mut()?;
        let Some(Pick::Window(i)) = l.hit(x, y) else { return None };
        if !l.windows[i].live {
            return None;
        }
        l.held = Some(i);
        let c = &l.windows[i];
        Some((zoom::is_set(c.id), l.zoom_of(i), l.zoom_default, l.origin))
    });
    let Some((own, z, default, origin)) = target else {
        cancel();
        return;
    };
    let cmd = unsafe {
        let menu = CreatePopupMenu();
        let item = |id: usize, flags: u32, label: &str| AppendMenuW(menu, MF_STRING | flags, id, wide(label).as_ptr());
        let what = if own { format!("Zoom for this window: {z:.2}x") } else { format!("Zoom for this window: {z:.2}x (default)") };
        item(0, MF_GRAYED, &what);
        let at_max = z >= zoom::ZOOM_RANGE.1 - 1e-3;
        let at_min = z <= zoom::ZOOM_RANGE.0 + 1e-3;
        item(MENU_LARGER, if at_max { MF_GRAYED } else { 0 }, &format!("Larger\t+  ({:.2}x)", zoom::stepped(z, 1)));
        item(MENU_SMALLER, if at_min { MF_GRAYED } else { 0 }, &format!("Smaller\t-  ({:.2}x)", zoom::stepped(z, -1)));
        item(MENU_DEFAULT, if own { 0 } else { MF_CHECKED }, &format!("Default ({default:.2}x, tray menu > Launcher)"));
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        let others = if zoom::count() == 0 { MF_GRAYED } else { 0 };
        item(MENU_RESET_ALL, others, "Reset every window to the default");
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        item(MENU_CLOSE, 0, "Close the launcher\tEsc");
        hooks::set_launcher_open(false);
        // Without this the menu won't close when the user clicks elsewhere.
        SetForegroundWindow(hwnd);
        let cmd =
            TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY, origin.0 + x, origin.1 + y, 0, hwnd, null());
        DestroyMenu(menu);
        cmd as usize
    };
    // The launcher may have closed meanwhile (a virtual desktop switch).
    if !is_open() {
        return;
    }
    hooks::set_launcher_open(true);
    LAUNCHER.with_borrow_mut(|l| {
        let Some(l) = l.as_mut() else { return };
        if let Some(i) = l.held.take() {
            l.apply_menu(i, cmd);
        }
    });
    if cmd == MENU_CLOSE {
        cancel();
    } else {
        invalidate_all();
    }
}

impl Launcher {
    /// Carries out the zoom menu's choice for window card `i`.
    fn apply_menu(&mut self, i: usize, cmd: usize) {
        let id = self.windows[i].id;
        match cmd {
            MENU_LARGER => zoom::set(id, Some(zoom::stepped(self.zoom_of(i), 1))),
            MENU_SMALLER => zoom::set(id, Some(zoom::stepped(self.zoom_of(i), -1))),
            MENU_DEFAULT => zoom::set(id, None),
            MENU_RESET_ALL => zoom::reset_all(),
            _ => return,
        }
        log!("launcher: a window's zoom is now {:.2}x ({} with their own)", self.zoom_of(i), zoom::count());
    }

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
        let r = self.radius.pos;
        let reach = (r * 1.15).max(r * 1.04 + self.icon_px(r) * 0.5);
        self.sphere_visible() && (x as f32 - self.center.0).hypot(y as f32 - self.center.1) < reach
    }

    /// Front icon size the sphere's spacing is worked out for, on a sphere of
    /// `radius`: icons scale with the sphere, from tiles made for its full size.
    fn icon_base(&self, radius: f32) -> f32 {
        self.full_icon * radius / self.full_radius.max(1.0)
    }

    /// Front icon size as drawn on a sphere of `radius`.
    fn icon_px(&self, radius: f32) -> f32 {
        self.icon_base(radius) * ICON_SCALE
    }

    /// How far the desktop cue has grown in, 0 to 1.
    fn here_t(&self) -> f32 {
        if !self.motion {
            return 1.0;
        }
        crate::geom::clamp01((self.opened.elapsed().as_secs_f32() * 1000.0 - HERE_DELAY_MS) / HERE_MS)
    }

    /// Whether the virtual desktop was switched since opening, checked every
    /// DESKTOP_CHECK_MS: the launcher's own windows got cloaked, or a window
    /// that was on the desktop no longer is (or the other way round).
    fn desktop_switched(&mut self, layers: Layers) -> bool {
        if self.desktop_checked.elapsed().as_millis() < DESKTOP_CHECK_MS {
            return false;
        }
        self.desktop_checked = Instant::now();
        win::is_cloaked(layers.backdrop)
            || self.witnesses.iter().any(|&(h, was)| desktop::on_current(h).is_some_and(|now| now != was))
    }

    /// Whether a press at (x, y) can start spinning the sphere: on it, and on
    /// no window card, neither where the card is now nor where its live
    /// preview was last shown (a card still springing moves between frames).
    fn grabs_sphere(&self, x: i32, y: i32) -> bool {
        if !self.in_sphere(x, y) {
            return false;
        }
        let keep = self.px(HOVER_KEEP);
        let on_card = (0..self.windows.len()).filter(|&i| self.windows[i].visible).any(|i| {
            let c = &self.windows[i];
            let shown = [c.pushed.filter(|p| p.2).map(|p| p.0), c.focus_pushed.map(|p| p.0)];
            std::iter::once(self.drawn(i))
                .chain(shown.into_iter().flatten())
                .any(|r| contains(&inflate(r, keep, keep), x, y))
        });
        !on_card
    }

    /// The window cards the keys can reach, where they are drawn now.
    /// Pins are never targets.
    fn targets(&self) -> Vec<vim_keys::Target> {
        (0..self.windows.len())
            .filter(|&i| self.windows[i].visible)
            .map(|i| vim_keys::Target { id: self.windows[i].hwnd as isize, rect: self.drawn(i) })
            .collect()
    }

    /// What is outlined, and what Enter would pick. In commands, only the
    /// keyboard's (or the moved pointer's) selection, which `x` closes: the
    /// first match is never outlined there. In search, as always: the hovered
    /// thing, or the first match.
    fn selected(&self) -> Option<Pick> {
        if let Some(id) = self.vim.keys.selected() {
            if let Some(i) = self.windows.iter().position(|c| c.hwnd as isize == id && c.visible) {
                return Some(Pick::Window(i));
            }
        }
        if self.vim.keys.mode() != Mode::Search {
            return None;
        }
        self.hovered.or_else(|| {
            if self.query.is_empty() {
                return None;
            }
            let window = self.windows.iter().position(|c| c.visible).map(Pick::Window);
            window.or_else(|| self.icons.iter().position(|i| i.matched && self.sphere_visible()).map(Pick::App))
        })
    }

    /// A window card's own spot this frame: where its spring has it. Once the
    /// spring settles on its slot, the card holds still there.
    fn spot(&self, i: usize) -> RectF {
        self.windows[i].motion.rect()
    }

    /// A window card as drawn this frame: its spot, grown toward the sphere as
    /// far as it's focused. A grown card always covers its spot, so the cursor
    /// that grew it stays on it.
    fn drawn(&self, i: usize) -> Rect {
        let spot = self.spot(i);
        let f = self.windows[i].focus.pos.clamp(0.0, 1.05);
        if f <= 0.0 {
            return spot.to_rect();
        }
        let grown = self.grown(i, spot);
        let r = RectF::lerp(spot, grown, f);
        if f <= 1.0 {
            return r.to_rect();
        }
        // Its little overshoot never takes it past the usable area.
        let content = content_area(self.size.0, self.size.1, self.scale);
        let (w, h) = (r.w.min(content.w.max(grown.w)), r.h.min(content.h.max(grown.h)));
        let x = r.x.clamp(content.x.min(grown.x), (content.right() - w).max(grown.x));
        let y = r.y.clamp(content.y.min(grown.y), (content.bottom() - h).max(grown.y));
        RectF { x, y, w, h }.to_rect()
    }

    /// The preview at `spot` grown all the way: its window's zoom (see
    /// `zoom`) over the restored grow, keeping the point where the cursor
    /// rested under it.
    fn grown(&self, i: usize, spot: RectF) -> RectF {
        let content = content_area(self.size.0, self.size.1, self.scale);
        let want = (FOCUS_H * self.scale).min(content.h * FOCUS_MAX_SHARE);
        let restored = zoom::restored_size(spot, want, FOCUS_MIN_GROW, content);
        let (u, v) = self.windows[i].anchor.unwrap_or((0.5, 0.5));
        let anchor = (spot.x + u * spot.w, spot.y + v * spot.h);
        zoom::grown(spot, restored, self.zoom_of(i), anchor, content)
    }

    /// The zoom of window card `i`: its window's own, else the default.
    fn zoom_of(&self, i: usize) -> f32 {
        zoom::get(self.windows[i].id, self.zoom_default)
    }

    /// The targeted window's zoom one step bigger (`dir` 1) or smaller (-1).
    /// Only a live preview the cursor is on can be zoomed.
    fn zoom_step(&mut self, dir: i32) -> bool {
        let Some(Pick::Window(i)) = self.held.map(Pick::Window).or(self.hovered) else { return false };
        if !self.windows[i].live {
            return false;
        }
        let z = zoom::stepped(self.zoom_of(i), dir);
        zoom::set(self.windows[i].id, Some(z));
        true
    }

    /// The rounded shape a window card shows as this frame, lip included,
    /// and its corner radius: what the cursor hits.
    fn hit_shape(&self, i: usize) -> (Rect, f32) {
        let r = self.drawn(i);
        let lip = self.look.lip.ceil() as i32;
        (inflate(r, lip, lip), self.corner(r) + lip as f32)
    }

    fn icon_rect(&self, i: usize) -> RectF {
        let ic = &self.icons[i];
        let size = ic.size * if self.hovered == Some(Pick::App(i)) { ICON_HOVER } else { 1.0 };
        RectF { x: ic.x - size / 2.0, y: ic.y - size / 2.0, w: size, h: size }
    }

    /// The topmost window card (see `top_card`) or front-facing icon at (x, y).
    fn hit(&self, x: i32, y: i32) -> Option<Pick> {
        let hovered = match self.hovered {
            Some(Pick::Window(i)) => Some(i),
            _ => None,
        };
        let cards: Vec<(usize, Rect, f32, f32)> = (0..self.windows.len())
            .filter(|&i| self.windows[i].visible)
            .map(|i| {
                let (r, radius) = self.hit_shape(i);
                (i, r, radius, self.windows[i].focus.pos)
            })
            .collect();
        if let Some(i) = top_card(&cards, hovered, self.px(HOVER_KEEP), x, y) {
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
            self.windows[i].visible =
                !self.windows[i].closed && self.filter != Filter::Pinned && self.matches(&self.windows[i].haystack.clone());
        }
        for i in 0..self.icons.len() {
            self.icons[i].matched = self.matches(&self.icons[i].haystack.clone());
        }
        if !self.sphere_visible() {
            // Its pins go home at once, unseen.
            self.pins.reset();
        }
        // The sphere makes room for the windows shown; `step` springs it there.
        let shown = self.windows.iter().filter(|c| c.visible).count();
        self.radius_to = crowded_radius(self.full_radius, self.full_icon, shown, s);

        // Windows go in a compact ring around the sphere, most recent first,
        // starting on the left; or in rows when there's no sphere or too many
        // for a ring.
        let content = content_area(w, h, s);
        let visible: Vec<usize> = (0..self.windows.len()).filter(|&i| self.windows[i].visible).collect();
        let aspects: Vec<f32> = visible.iter().map(|&i| self.windows[i].aspect).collect();
        let ring = self.sphere_visible().then(|| {
            // Clears the icons at the sphere's rim, front-tilted and hovered ones included.
            let hole = self.radius_to * 1.04 + self.icon_px(self.radius_to) * 0.5;
            geom::ring_layout(&aspects, self.center, hole, content, GAP * s, CARD_MIN_H * s, CARD_MAX_H * s)
        });
        match ring.flatten() {
            Some(rects) => {
                for (&i, r) in visible.iter().zip(rects) {
                    self.windows[i].slot = r;
                }
            }
            None => self.place_in_rows(&visible, content),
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

    /// Rows of windows in the space beside the sphere (above and below it on
    /// a tall monitor), alternating sides so the most recent are spread out;
    /// or across the whole area when the sphere is hidden.
    fn place_in_rows(&mut self, visible: &[usize], content: RectF) {
        let s = self.scale;
        let regions: Vec<RectF> = if !self.sphere_visible() {
            vec![content]
        } else {
            let half = sphere_half(self.radius_to, self.icon_px(self.radius_to), s);
            let (cx, cy) = self.center;
            let b = RectF { x: cx - half, y: cy - half, w: 2.0 * half, h: 2.0 * half }.inflate(GAP * s);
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
    }

    /// One frame: spin, glide, hover, and push it all to the screen.
    fn step(&mut self, layers: Layers) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32().min(0.05);
        self.last_tick = now;
        self.fade =
            crate::geom::ease_out_cubic(crate::geom::clamp01(self.opened.elapsed().as_secs_f32() * 1000.0 / FADE_MS));
        let mut pt = POINT { x: 0, y: 0 };
        unsafe { GetCursorPos(&mut pt) };
        self.advance(dt, now, pt.x - self.origin.0, pt.y - self.origin.1);

        self.sync_focus_thumbs(layers);
        self.push_thumbs();
        self.render_rims(layers.rims);
        self.render_sphere(layers.sphere);
        self.invalidate_moving(layers);
        self.frames += 1;
        self.busy += now.elapsed().as_secs_f32();
        let alpha = ((BACKDROP_ALPHA * self.fade).round() as u8, (255.0 * self.fade).round() as u8);
        if self.alpha_shown != Some(alpha) {
            self.alpha_shown = Some(alpha);
            unsafe {
                SetLayeredWindowAttributes(layers.backdrop, 0, alpha.0, LWA_ALPHA);
                for h in [layers.windows, layers.chrome] {
                    SetLayeredWindowAttributes(h, KEY, alpha.1, LWA_COLORKEY | LWA_ALPHA);
                }
            }
        }
    }

    /// The motion of one frame `dt` seconds long, ending at `now`, with the
    /// cursor at (mx, my): no Win32, so tests can run it.
    fn advance(&mut self, dt: f32, now: Instant, mx: i32, my: i32) {
        // The sphere: drift toward the idle spin, or stop under the cursor, or
        // turn the search match to the front.
        let dragging = self.press.as_ref().is_some_and(|p| p.dragging);
        self.radius.step(self.radius_to, dt, RADIUS_FREQ, 1.0);
        self.radius.settle(self.radius_to, 0.05);
        self.radius.pos = self.radius.pos.min(self.full_radius);
        let show_sphere = self.sphere_visible();
        if !dragging {
            // A hidden sphere stops too, so it isn't redrawn turning out of sight.
            // It also holds still while a preview grows, is held by its menu or
            // shrinks back, so pins making way for it settle; then it eases
            // back into its idle spin.
            let grown = self.held.is_some() || self.windows.iter().any(|c| c.live && c.focus.pos > 0.0);
            let still = matches!(self.hovered, Some(Pick::App(_))) || !self.query.is_empty() || !show_sphere || grown;
            let target = if still { (0.0, 0.0) } else { (AUTO_SPIN * self.radius.pos, 0.0) };
            let k = 1.0 - (-dt * SPIN_EASE).exp();
            self.spin = (self.spin.0 + (target.0 - self.spin.0) * k, self.spin.1 + (target.1 - self.spin.1) * k);
            if target == (0.0, 0.0) && self.spin.0.hypot(self.spin.1) < 0.5 {
                // Stopped for good, so a still sphere needn't be redrawn.
                self.spin = (0.0, 0.0);
            }
            self.rot = sphere::drag(&self.rot, self.spin.0 * dt, self.spin.1 * dt, self.radius.pos);
            if let Some(Pick::App(i)) = self.selected().filter(|_| !self.query.is_empty()) {
                let p = sphere::apply(&self.rot, self.icons[i].home);
                self.rot = sphere::mul(&sphere::toward_front(p, 1.0 - (-dt * 5.0).exp()), &self.rot);
            }
        }
        let k = 1.0 - (-dt * 8.0).exp();
        for ic in &mut self.icons {
            let goal = if show_sphere && (ic.matched || self.query.is_empty()) {
                1.0
            } else if show_sphere {
                0.12
            } else {
                0.0
            };
            ic.shown += (goal - ic.shown) * k;
        }
        self.place_icons();
        // Where the pins are drawn now, for hover: last frame's offsets.
        self.offset_icons();

        // Windows spring toward their slots.
        for c in &mut self.windows {
            c.motion.step(c.slot, dt, GLIDE_FREQ, GLIDE_DAMP);
        }

        // Hover follows whatever is under the cursor now, since things move.
        if !dragging {
            // While a card's menu is open, it keeps the hover wherever the cursor goes.
            self.hovered = match self.held {
                Some(i) => Some(Pick::Window(i)),
                None => self.hit(mx, my),
            };
            if self.hovered != self.hover_seen.0 {
                self.hover_seen = (self.hovered, now);
            }
            let over = match self.hovered {
                Some(Pick::Window(i)) => Some(self.windows[i].hwnd as isize),
                _ => None,
            };
            if self.vim.pointer((mx, my), over) {
                invalidate_all();
            }
        }

        // The hovered live preview grows once the cursor rests on it; the rest
        // shrink back to their own spots, which never moved.
        let rested = now.duration_since(self.hover_seen.1).as_secs_f32() >= FOCUS_DELAY;
        for (i, c) in self.windows.iter_mut().enumerate() {
            let grow = rested && c.visible && c.live && self.hovered == Some(Pick::Window(i));
            // Where the cursor rests on it, kept while it's grown at all, so
            // the grown preview holds still under a still cursor.
            if grow && c.anchor.is_none() {
                c.anchor = Some(anchor_on(c.motion.rect(), mx, my));
            } else if !grow && c.focus.pos <= 0.0 {
                c.anchor = None;
            }
            let to = if grow { 1.0 } else { 0.0 };
            if !c.visible {
                c.focus = Spring::new(0.0);
            } else if !self.motion {
                // Without Windows' Animation effects it shows grown, or not, at once.
                c.focus = Spring::new(to);
            } else {
                c.focus.step(to, dt, FOCUS_FREQ, FOCUS_DAMP);
                c.focus.settle(to, 0.002);
            }
        }

        // Pins make way for the preview grown in front of them, and come back.
        self.place_icons();
        let input_pins: Vec<pin_motion::Pin> = self
            .icons
            .iter()
            .enumerate()
            .map(|(i, ic)| pin_motion::Pin {
                id: i,
                x: ic.x,
                y: ic.y,
                size: ic.size * ICON_HOVER,
                shown: show_sphere && ic.shown > 0.05,
            })
            .collect();
        let obstacle = self.obstacle();
        let held = match self.hovered {
            Some(Pick::App(i)) => Some(i),
            _ => None,
        };
        let input = pin_motion::Input {
            pins: &input_pins,
            obstacle,
            bounds: self.pin_bounds(),
            held,
            motion: self.motion,
            scale: self.scale,
            dt,
        };
        self.pins.step(&input);
        if !self.pins.is_still() {
            for (ic, pin) in self.icons.iter_mut().zip(&input_pins) {
                (ic.x, ic.y) = self.pins.center(pin);
            }
        }
    }

    /// Moves each pin from its home by its offset, where it's drawn and hit.
    fn offset_icons(&mut self) {
        if self.pins.is_still() {
            return;
        }
        for (i, ic) in self.icons.iter_mut().enumerate() {
            let (dx, dy) = self.pins.offset(i);
            (ic.x, ic.y) = (ic.x + dx, ic.y + dy);
        }
    }

    /// The preview pins make way for: the frontmost grown one, if it shows in
    /// front of the sphere, as drawn this frame with its glass and a gap.
    fn obstacle(&self) -> Option<pin_motion::Obstacle> {
        if !self.sphere_visible() {
            return None;
        }
        let front = (0..self.windows.len())
            .filter(|&i| {
                let c = &self.windows[i];
                // On the focus layer, in front of the sphere (tests have no previews at all).
                c.visible && c.live && c.focus.pos > 0.0 && (c.focus_thumb.is_some() || c.thumb.is_none())
            })
            .max_by(|&a, &b| {
                let rank = |i: usize| self.windows[i].focus.pos + if self.hovered == Some(Pick::Window(i)) { 10.0 } else { 0.0 };
                rank(a).total_cmp(&rank(b))
            })?;
        let r = self.drawn(front);
        let pad = self.look.lip + PIN_GAP * self.scale;
        Some(pin_motion::Obstacle {
            key: front,
            rect: RectF::from(r).inflate(pad),
            radius: self.corner(r) + pad,
            progress: self.windows[front].focus.pos,
        })
    }

    /// Where pins may go: the sphere's bitmap, less room for the hover ring
    /// and desktop cue around them.
    fn pin_bounds(&self) -> RectF {
        let icon = self.icon_px(self.full_radius) * ICON_HOVER;
        let pad = glass::halo_reach(icon).max(8.0 * self.scale) + 2.0;
        RectF::from(self.sphere_box).inflate(-pad)
    }

    /// Where each icon is this frame: turned with the sphere, in perspective,
    /// and drawn ICON_SCALE times the size the spacing is worked out for.
    fn place_icons(&mut self) {
        let radius = self.radius.pos * (0.6 + 0.4 * self.fade);
        let icon_px = self.icon_px(self.radius.pos);
        for ic in &mut self.icons {
            let p = sphere::apply(&self.rot, ic.home);
            let (ox, oy, f) = sphere::project(p, radius);
            (ic.x, ic.y, ic.size, ic.z) = (self.center.0 + ox, self.center.1 + oy, icon_px * f / 1.34, p[2]);
        }
    }

    /// Gives each grown card a preview on the focus layer, in front of the
    /// sphere, and takes it away once the card is back at its spot. The card
    /// growing now is made last, so it's drawn over any still shrinking. If
    /// DWM refuses, the card grows on the previews layer instead.
    fn sync_focus_thumbs(&mut self, layers: Layers) {
        for (i, c) in self.windows.iter_mut().enumerate() {
            let wanted = c.visible && c.thumb.is_some() && c.focus.pos > 0.0;
            if !wanted && c.focus_thumb.is_some() {
                c.focus_thumb = None;
                (c.pushed, c.focus_pushed) = (None, None);
                if self.focus_top == Some(i) {
                    self.focus_top = None;
                }
            }
        }
        let growing = match self.hovered {
            Some(Pick::Window(i)) if self.windows[i].focus.pos > 0.0 && self.windows[i].thumb.is_some() => i,
            _ => return,
        };
        if self.focus_top == Some(growing) {
            return;
        }
        let c = &mut self.windows[growing];
        // The old one goes first, so the new one is on top of the others.
        c.focus_thumb = None;
        c.focus_thumb = Preview::new(layers.focus, c.hwnd);
        if c.focus_thumb.is_none() {
            log!("launcher: no focus preview for \"{}\"; it grows behind the sphere", c.title);
        }
        (c.pushed, c.focus_pushed) = (None, None);
        // Also set when registering failed, so it isn't retried every frame.
        self.focus_top = Some(growing);
    }

    /// Sends DWM the previews' places, only where something changed. A card
    /// with a focus preview hides its previews-layer one.
    fn push_thumbs(&mut self) {
        let opacity = (255.0 * self.fade).round() as u8;
        for i in 0..self.windows.len() {
            if self.windows[i].thumb.is_none() {
                continue;
            }
            let dest = self.drawn(i);
            let radius = self.corner(dest);
            let c = &mut self.windows[i];
            let shown = c.visible && c.focus_thumb.is_none();
            let base = (if shown { dest } else { Rect::default() }, opacity, shown);
            if c.pushed != Some(base)
                && let Some(p) = c.thumb.as_mut()
            {
                p.place(base.0, c.src, radius, opacity, shown);
                c.pushed = Some(base);
                self.thumb_updates += 1;
            }
            if c.focus_pushed != Some((dest, opacity))
                && let Some(p) = c.focus_thumb.as_mut()
            {
                p.place(dest, c.src, radius, opacity, true);
                c.focus_pushed = Some((dest, opacity));
                self.thumb_updates += 1;
            }
        }
        previews::commit();
    }

    /// The corner radius of a window preview or tile drawn at `r`.
    fn corner(&self, r: Rect) -> f32 {
        self.look.radius(r.width() as f32, r.height() as f32)
    }

    /// Every shown live preview's rim, back to front as DWM stacks them:
    /// those on the previews layer, then those on the focus layer, the one
    /// made last (the growing one) in front. A preview's glass condenses as
    /// it lands at its spot after opening (or a relayout): none while it's
    /// further than RIM_LANDING away, so the opening flight, previews the
    /// size of their windows, costs nothing here.
    fn rim_shapes(&self) -> Vec<rim::Shape> {
        let mut order: Vec<usize> =
            (0..self.windows.len()).filter(|&i| self.windows[i].visible && self.windows[i].live).collect();
        let key = |i: usize| {
            let c = &self.windows[i];
            (c.focus_thumb.is_some() as u8, (self.focus_top == Some(i)) as u8)
        };
        order.sort_by(|&a, &b| {
            key(a).cmp(&key(b)).then(self.windows[a].focus.pos.total_cmp(&self.windows[b].focus.pos)).then(a.cmp(&b))
        });
        order
            .into_iter()
            .filter_map(|i| {
                let c = &self.windows[i];
                let (at, to) = (c.motion.rect(), c.slot);
                let away = (at.x - to.x).abs().max((at.y - to.y).abs()).max((at.w - to.w).abs()).max((at.h - to.h).abs());
                let landed = geom::clamp01(1.0 - away / (RIM_LANDING * self.scale));
                // Quantized, so a card creeping the last fraction of a pixel isn't redrawn.
                let opacity = (landed * 32.0).round() / 32.0;
                if opacity <= 0.0 {
                    return None;
                }
                let r = self.drawn(i);
                Some(rim::Shape {
                    content: RectF::from(r),
                    radius: self.corner(r).clamp(0.0, r.width().min(r.height()) as f32 / 2.0),
                    depth: c.focus.pos.clamp(0.0, 1.0),
                    opacity,
                })
            })
            .collect()
    }

    /// Redraws the rims where a preview moved, and hands DWM only that part.
    /// Nothing at all when nothing moved and the fade is done.
    fn render_rims(&mut self, hwnd: HWND) {
        let shapes = self.rim_shapes();
        let fade = (255.0 * self.fade).round() as u8;
        let dirty = rim::dirty(&self.rims_shown, &shapes, &self.look);
        let first = self.rims_fade.is_none();
        if dirty.is_none() && self.rims_fade == Some(fade) {
            return;
        }
        let started = Instant::now();
        let look = self.look;
        let Some(surface) = self.rims.as_mut() else { return };
        let (w, h) = (surface.w, surface.h);
        let full = Rect { left: 0, top: 0, right: w as i32, bottom: h as i32 };
        let clip = if first { Some(full) } else { dirty.map(|d| d.intersect(&full)).filter(|d| !d.is_empty()) };
        if let Some(c) = clip {
            rim::draw_all(surface.pixels(), w, h, c, &shapes, &look);
        }
        self.rims_shown = shapes;
        let refade = self.rims_fade != Some(fade);
        self.rims_fade = Some(fade);
        if clip.is_none() && !refade {
            return;
        }
        // The whole bitmap the first time and while fading; then only what changed.
        let rc = clip.filter(|_| !first && !refade).map(|c| c.to_win());
        unsafe {
            let dst = POINT { x: self.origin.0, y: self.origin.1 };
            let size = SIZE { cx: w as i32, cy: h as i32 };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: fade,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let info = UPDATELAYEREDWINDOWINFO {
                cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
                hdcDst: null_mut(),
                pptDst: &dst,
                psize: &size,
                hdcSrc: surface.dc,
                pptSrc: &src,
                crKey: 0,
                pblend: &blend,
                dwFlags: ULW_ALPHA,
                prcDirty: rc.as_ref().map_or(null(), |r| r as *const RECT),
            };
            UpdateLayeredWindowIndirect(hwnd, &info);
        }
        self.rim_frames += 1;
        self.rim_busy += started.elapsed().as_secs_f32();
    }

    /// What the sphere layer would show this frame.
    fn sphere_frame(&self) -> SphereFrame {
        SphereFrame {
        rot: self.rot,
        radius: self.radius.pos,
        hovered: match self.hovered {
            Some(Pick::App(i)) => Some(i),
            _ => None,
        },
        shown: self.icons.iter().map(|ic| (ic.shown * 255.0).round() as u8).collect(),
        fade: (255.0 * self.fade).round() as u8,
        here: if self.icons.iter().any(|ic| ic.here) { (255.0 * self.here_t()).round() as u8 } else { 255 },
        offsets: if self.pins.is_still() {
            Vec::new()
        } else {
            (0..self.icons.len()).map(|i| self.pins.offset(i)).collect()
        },
    }
    }

    /// Draws the sphere's icons back to front and hands the pixels to DWM,
    /// unless the picture would be the same as the one already showing.
    fn render_sphere(&mut self, hwnd: HWND) {
        let frame = self.sphere_frame();
        if self.sphere_shown.as_ref().is_some_and(|f| f.same(&frame)) {
            return;
        }
        self.sphere_shown = Some(frame);
        self.sphere_frames += 1;
        let (bx, by) = (self.sphere_box.left as f32, self.sphere_box.top as f32);
        let mut order: Vec<usize> = (0..self.icons.len()).filter(|&i| self.icons[i].shown > 0.01).collect();
        order.sort_by(|&a, &b| self.icons[a].z.total_cmp(&self.icons[b].z));
        let rects: Vec<RectF> = order.iter().map(|&i| self.icon_rect(i)).collect();
        let hovered = match self.hovered {
            Some(Pick::App(i)) => Some(i),
            _ => None,
        };
        let accent = accent_rgb(self.accent);
        let (scale, fade, here_t) = (self.scale, self.fade, self.here_t());
        let Some(surface) = self.surface.as_mut() else { return };
        let (w, h) = (surface.w, surface.h);
        let canvas = surface.pixels();
        canvas.fill(0);
        for (&i, r) in order.iter().zip(&rects) {
            let ic = &self.icons[i];
            let depth = (ic.z + 1.0) / 2.0;
            let opacity = (0.30 + 0.70 * depth) * ic.shown;
            let brightness = 0.55 + 0.45 * depth;
            if ic.here {
                glass::draw_here(canvas, w, h, r.x - bx, r.y - by, r.w, accent, here_t, opacity, brightness);
            }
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
            .filter(|&i| self.windows[i].thumb.is_none() && self.windows[i].visible)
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

    /// A window's tooltip line: its app, and once its live preview is grown,
    /// its zoom and how to change it.
    fn window_subtitle(&self, i: usize) -> String {
        let c = &self.windows[i];
        if !c.live || c.focus.pos < 0.5 {
            return c.subtitle.clone();
        }
        let own = if zoom::is_set(c.id) { "" } else { " (default)" };
        format!("{}  ·  zoom {:.2}x{own}  ·  + / − or right-click", c.subtitle, self.zoom_of(i))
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
                if c.visible && c.thumb.is_none() {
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

    /// An opaque glass tile for a minimized window, rendered once per size,
    /// with the corners of a live preview of its size.
    unsafe fn paint_tile(&self, hdc: HDC, i: usize, r: Rect) {
        let (w, h) = (r.width().max(1), r.height().max(1));
        let radius = self.corner(r);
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
            let mut px = glass::tile_rounded(w as usize, h as usize, self.windows[i].icon.as_ref(), &style, radius);
            // The color key leaves out what's past the corners.
            glass::cut_corners(&mut px, radius, [0xFF, 0x00, 0xFF]);
            px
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
            let commands = self.vim.keys.mode() != Mode::Search;
            if let Some(status) = vim_input::status() {
                text(hdc, self.fonts.search, self.accent, &status, field, DT_LEFT);
            } else if commands {
                // Commands: say so, and what x would close.
                let windows = &self.windows;
                let line = self.vim.status(|id| windows.iter().find(|c| c.hwnd as isize == id).map_or_else(String::new, |c| c.title.clone()));
                let line = if self.query.is_empty() { line } else { format!("“{}” · {line}", self.query) };
                text(hdc, self.fonts.search, self.accent, &line, field, DT_LEFT);
            } else if self.query.is_empty() {
                text(hdc, self.fonts.search, TEXT_DIM, "Type to search  ·  Tab for commands", field, DT_LEFT);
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
        unsafe {
            let windows = &self.windows;
            let rect_of = |id: isize| windows.iter().position(|c| c.hwnd as isize == id && c.visible).map(|i| self.drawn(i));
            vim_input::paint_hints(hdc, self.fonts.title, self.scale, &self.vim.keys, rect_of);
            if self.vim.keys.mode() == Mode::Help {
                let (w, h) = self.size;
                vim_input::paint_help(hdc, self.fonts.title, self.scale, vim_keys::Surface::Launcher, Rect { left: 0, top: 0, right: w, bottom: h });
                return;
            }
            self.paint_selection(hdc);
        }
    }

    unsafe fn paint_selection(&self, hdc: HDC) {
        let Some(pick) = self.selected() else { return };
        let r = self.anchor(pick);
        let (title, subtitle) = match pick {
            Pick::Window(i) => (&self.windows[i].title, self.window_subtitle(i)),
            Pick::App(i) => (&self.icons[i].title, self.icons[i].subtitle.clone()),
        };
        let subtitle = &subtitle;
        unsafe {
            if let Pick::Window(_) = pick {
                // A ring, and a softer second ring outside it as a glow, both
                // following the preview's corners.
                let ring = self.px(2.0).max(2);
                let lip = self.look.lip.ceil() as i32;
                let radius = self.corner(r).round() as i32 + lip;
                let r = inflate(r, lip, lip);
                let glow = self.px(3.0) + ring;
                round_frame(hdc, inflate(r, glow + ring, glow + ring), ring, radius + glow + ring, dim(self.accent));
                round_frame(hdc, inflate(r, ring, ring), ring, radius + ring, self.accent);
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

/// A rounded rectangle outline `width` pixels thick, inside `r`, whose
/// outer corners have `radius`.
unsafe fn round_frame(hdc: HDC, r: Rect, width: i32, radius: i32, color: COLORREF) {
    unsafe {
        let pen = CreatePen(PS_SOLID, width, color);
        let old_pen = SelectObject(hdc, pen);
        let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
        // The pen is centered on the outline RoundRect traces.
        let half = width / 2;
        let d = 2 * (radius - half).max(0);
        RoundRect(hdc, r.left + half, r.top + half, r.right - half + 1, r.bottom - half + 1, d, d);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        DeleteObject(pen);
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
            let (x, y) = win::point_from_lparam(lparam);
            on_right_click(hwnd, x, y);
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
        // The sphere and rims layers are drawn with UpdateLayeredWindow and never paint.
        WM_PAINT if LAYERS.get().is_some_and(|l| hwnd != l.sphere && hwnd != l.rims) => {
            let layer = match LAYERS.get() {
                Some(l) if hwnd == l.chrome => Layer::Chrome,
                _ => Layer::Windows,
            };
            unsafe { paint(hwnd, layer) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// The previews and focus layers: click-through, and with no surface to paint.
unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
#[path = "launcher_sheet.rs"]
mod sheet;

#[cfg(test)]
mod tests {
    use super::*;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect { left, top, right, bottom }
    }

    #[test]
    fn previews_keep_their_windows_shape_and_never_overlap() {
        let aspects = [0.73, 0.85, 1.7, 1.68, 2.4, 0.5, 1.33];
        for ((w, h), scale, n) in
            [((2560, 1440), 1.0, 9), ((1440, 2560), 1.5, 14), ((3440, 1440), 1.0, 24), ((1920, 1080), 1.25, 5), ((2560, 1440), 1.5, 30)]
        {
            let mut l = launcher_on((w, h), scale, 40, n);
            for (i, c) in l.windows.iter_mut().enumerate() {
                c.aspect = aspects[i % aspects.len()];
            }
            l.relayout();
            for c in &mut l.windows {
                c.motion = SpringRect::new(c.slot);
            }
            let content = content_area(w, h, scale);
            let spots: Vec<Rect> = (0..n).map(|i| l.drawn(i)).collect();
            let heights: Vec<i32> = spots.iter().map(|r| r.height()).collect();
            println!("{w}x{h}@{scale}, {n} windows: heights {heights:?}");
            for (i, r) in spots.iter().enumerate() {
                let what = format!("{w}x{h}@{scale} preview {i}");
                // The whole window, unstretched (give or take rounding to pixels).
                let aspect = r.width() as f32 / r.height() as f32;
                assert!((aspect - l.windows[i].aspect).abs() < 1.5 / r.height() as f32 * aspect.max(1.0) + 0.02, "{what}: {r:?}");
                assert!(
                    r.left as f32 >= content.x - 1.0 && r.right as f32 <= content.right() + 1.0,
                    "{what}: inside the content area"
                );
                for (j, o) in spots.iter().enumerate().skip(i + 1) {
                    let overlap = r.left.max(o.left) < r.right.min(o.right) && r.top.max(o.top) < r.bottom.min(o.bottom);
                    assert!(!overlap, "{what} overlaps {j}: {r:?} {o:?}");
                }
                // Corners: rounded, never past half the shorter side, the same for its tile.
                let radius = l.corner(*r);
                assert!(radius >= l.look.corner_min && radius <= r.width().min(r.height()) as f32 / 2.0, "{what}: radius {radius}");
                // It grows from there, still whole.
                l.windows[i].focus = Spring::new(1.0);
                let grown = l.drawn(i);
                l.windows[i].focus = Spring::new(0.0);
                let ga = grown.width() as f32 / grown.height() as f32;
                assert!((ga - l.windows[i].aspect).abs() < 0.02, "{what}: grown {grown:?}");
                assert!(grown.height() >= r.height(), "{what}: grows");
            }
            // Same-sized previews: everything shown at once is one height (rows)
            // or close to it (a ring tapering a little).
            let (lo, hi) = (*heights.iter().min().unwrap(), *heights.iter().max().unwrap());
            assert!(hi as f32 <= lo as f32 * 1.6, "{w}x{h}@{scale}: heights {lo}..{hi}");
        }
    }

    #[test]
    fn grown_card_owns_the_neighbor_it_covers() {
        // Card 1 grew over part of card 0.
        let cards = [(0, r(0, 0, 100, 100), 0.0, 0.0), (1, r(50, 0, 400, 300), 0.0, 1.0)];
        assert_eq!(top_card(&cards, Some(1), 6, 75, 50), Some(1));
        // Left of the grown card, the neighbor is still reachable.
        assert_eq!(top_card(&cards, Some(1), 6, 20, 50), Some(0));
    }

    #[test]
    fn shrinking_card_stays_in_front_until_it_is_back() {
        let cards = [(0, r(0, 0, 100, 100), 0.0, 0.0), (1, r(50, 0, 300, 200), 0.0, 0.4)];
        assert_eq!(top_card(&cards, None, 6, 75, 50), Some(1));
    }

    #[test]
    fn hovered_card_wins_over_a_shrinking_one() {
        let cards = [(0, r(0, 0, 300, 300), 0.0, 0.6), (1, r(100, 100, 400, 400), 0.0, 0.2)];
        assert_eq!(top_card(&cards, Some(1), 6, 150, 150), Some(1));
        assert_eq!(top_card(&cards, None, 6, 150, 150), Some(0));
    }

    #[test]
    fn hover_is_kept_a_little_past_the_edge() {
        let cards = [(0, r(0, 0, 100, 100), 0.0, 0.0), (1, r(200, 0, 300, 100), 0.0, 0.0)];
        assert_eq!(top_card(&cards, Some(0), 6, 104, 50), Some(0));
        assert_eq!(top_card(&cards, None, 6, 104, 50), None);
        assert_eq!(top_card(&cards, Some(0), 6, 196, 50), None, "the margin is only for the hovered card");
    }

    #[test]
    fn sphere_grows_with_pinned_apps_within_limits() {
        let content = RectF { x: 40.0, y: 88.0, w: 3360.0, h: 1270.0 };
        let side = content.h;
        let (few, _) = sphere_geometry(content, 4, 1.0);
        let (some, _) = sphere_geometry(content, 24, 1.0);
        let (many, many_icon) = sphere_geometry(content, 400, 1.0);
        assert_eq!(few, SPHERE_MIN * side);
        assert!(some > few && some < many, "{few} {some} {many}");
        assert_eq!(many, SPHERE_RADIUS * side);
        assert!(many_icon >= 36.0, "icons have a floor: {many_icon}");
    }

    #[test]
    fn sphere_icons_stay_near_the_wanted_size_in_the_middle_range() {
        let content = RectF { x: 0.0, y: 0.0, w: 2400.0, h: 1300.0 };
        for n in [20, 30, 40] {
            let (_, icon) = sphere_geometry(content, n, 1.0);
            assert!((icon - ICON_WANT).abs() < 1.0, "{n}: {icon}");
        }
    }

    #[test]
    fn a_still_sphere_is_not_redrawn() {
        let frame =
            |rot: Mat3, fade: u8| SphereFrame { rot, radius: 300.0, hovered: None, shown: vec![255, 31], fade, here: 255, offsets: Vec::new() };
        let a = frame(sphere::IDENTITY, 255);
        let tiny = sphere::drag(&sphere::IDENTITY, 0.01, 0.0, 400.0);
        let turned = sphere::drag(&sphere::IDENTITY, 2.0, 0.0, 400.0);
        assert!(a.same(&frame(tiny, 255)));
        assert!(!a.same(&frame(turned, 255)));
        assert!(!a.same(&frame(sphere::IDENTITY, 254)));
    }

    #[test]
    fn a_resizing_sphere_is_redrawn() {
        let frame =
            |radius: f32| SphereFrame {
                rot: sphere::IDENTITY,
                radius,
                hovered: None,
                shown: vec![255],
                fade: 255,
                here: 255,
                offsets: Vec::new(),
            };
        assert!(frame(300.0).same(&frame(300.1)));
        assert!(!frame(300.0).same(&frame(299.0)));
    }

    #[test]
    fn a_hidden_sphere_is_not_redrawn() {
        let turned = sphere::drag(&sphere::IDENTITY, 40.0, 10.0, 300.0);
        let blank =
            |rot: Mat3, radius: f32, fade: u8| SphereFrame { rot, radius, hovered: None, shown: vec![0; 2], fade, here: 255, offsets: Vec::new() };
        assert!(blank(sphere::IDENTITY, 300.0, 255).same(&blank(turned, 240.0, 200)));
        let showing =
            SphereFrame { rot: sphere::IDENTITY, radius: 300.0, hovered: None, shown: vec![0, 1], fade: 255, here: 255, offsets: Vec::new() };
        assert!(!blank(sphere::IDENTITY, 300.0, 255).same(&showing), "fading out is still drawn");
    }

    #[test]
    fn windows_shrink_the_sphere_within_bounds() {
        let (full, icon) = (380.0, 76.0);
        let floor = full * (1.0 - WINDOW_SHRINK).max(ICON_LEGIBLE / icon);
        assert_eq!(crowded_radius(full, icon, 0, 1.0), full, "no windows: full pinned size");
        let mut last = full;
        for n in 1..=200 {
            let r = crowded_radius(full, icon, n, 1.0);
            assert!(r <= last && r >= floor - 1e-3, "{n}: {r}");
            assert!(icon * r / full >= ICON_LEGIBLE - 1e-3, "{n}: icons stay legible");
            last = r;
        }
        assert!(crowded_radius(full, icon, 12, 1.0) < full * 0.9, "a dozen windows make clear room");
        // Icons already smaller than legible at full size: the sphere keeps its size.
        assert_eq!(crowded_radius(200.0, 40.0, 30, 1.0), 200.0);
        // On a high-DPI monitor the floor scales too.
        assert!(150.0 * crowded_radius(full, 150.0, 200, 2.0) / full >= ICON_LEGIBLE * 2.0 - 1e-3);
    }

    /// A launcher on a 2560x1440 monitor with `pins` pinned apps and
    /// `windows` minimized windows (no DWM thumbnails), titled "win 0" and on.
    fn launcher(pins: usize, windows: usize) -> Launcher {
        launcher_on((2560, 1440), 1.0, pins, windows)
    }

    /// The same on a `w` x `h` monitor at DPI `scale`; every third pin has a
    /// window on this desktop.
    fn launcher_on((w, h): (i32, i32), scale: f32, pins: usize, windows: usize) -> Launcher {
        let content = content_area(w, h, scale);
        let (radius, icon_base) = sphere_geometry(content, pins, scale);
        let mips = Rc::new(Mips::new(Pixels { w: 8, h: 8, data: vec![0; 256] }));
        let now = Instant::now();
        let cards = (0..windows)
            .map(|n| {
                let home = RectF { x: 100.0, y: 100.0, w: 10.0, h: 10.0 };
                WinCard {
                    hwnd: null_mut(),
                    thumb: None,
                    src: RECT { left: 0, top: 0, right: 0, bottom: 0 },
                    title: format!("win {n}"),
                    subtitle: String::new(),
                    haystack: format!("win {n}"),
                    icon: None,
                    aspect: 1.6,
                    slot: home,
                    motion: SpringRect::new(home),
                    visible: true,
                    focus: Spring::new(0.0),
                    focus_thumb: None,
                    pushed: None,
                    focus_pushed: None,
                    id: WindowId::fake(n),
                    live: false,
                    anchor: None,
                    closed: false,
                }
            })
            .collect();
        let icons = (0..pins)
            .zip(sphere::points(pins))
            .map(|(n, home)| AppIcon {
                app: n,
                title: format!("app {n}"),
                subtitle: String::new(),
                haystack: format!("app {n}"),
                mips: mips.clone(),
                home,
                matched: true,
                here: n % 3 == 0,
                shown: 1.0,
                x: 0.0,
                y: 0.0,
                size: 0.0,
                z: 0.0,
            })
            .collect();
        let fonts =
            Fonts { title: null_mut(), small: null_mut(), bar: null_mut(), bar_active: null_mut(), search: null_mut() };
        let center = (content.x + content.w / 2.0, content.y + content.h / 2.0);
        let half = sphere_half(radius, icon_base * ICON_SCALE, scale).ceil() as i32;
        let mut l = Launcher {
            windows: cards,
            icons,
            apps: Vec::new(),
            hovered: None,
            hover_seen: (None, now),
            filter: Filter::All,
            query: String::new(),
            bar: Vec::new(),
            search: Rect::default(),
            origin: (0, 0),
            size: (w, h),
            scale,
            fonts,
            accent: 0,
            previous: null_mut(),
            opened: now,
            last_tick: now,
            fade: 1.0,
            center,
            radius: Spring::new(radius),
            radius_to: radius,
            full_radius: radius,
            full_icon: icon_base,
            sphere_box: Rect {
                left: center.0 as i32 - half,
                top: center.1 as i32 - half,
                right: center.0 as i32 + half,
                bottom: center.1 as i32 + half,
            },
            rot: sphere::IDENTITY,
            spin: (0.0, 0.0),
            focus_top: None,
            sphere_shown: None,
            alpha_shown: None,
            press: None,
            surface: None,
            painted_tiles: Vec::new(),
            painted_chrome: None,
            tiles: RefCell::new(HashMap::new()),
            frames: 0,
            busy: 0.0,
            sphere_frames: 0,
            thumb_updates: 0,
            motion: true,
            witnesses: Vec::new(),
            desktop_checked: now,
            look: Look::new(rim::Contour::Slim, scale),
            zoom_default: zoom::DEFAULT_ZOOM,
            rims_shown: Vec::new(),
            rims: None,
            rims_fade: None,
            rim_frames: 0,
            rim_busy: 0.0,
            held: None,
            pins: PinMotion::new(),
            vim: Session::new(vim_keys::Surface::Launcher, (0, 0)),
        };
        l.relayout();
        l.radius = Spring::new(l.radius_to);
        l.place_icons();
        l
    }

    /// Cards clear the sphere they were laid out around: no card comes inside
    /// its icons' reach.
    fn cards_clear_the_sphere(l: &Launcher) {
        let reach = l.radius_to * 1.04 + l.icon_px(l.radius_to) * 0.5;
        for c in l.windows.iter().filter(|c| c.visible) {
            let s = c.slot;
            let nx = l.center.0.clamp(s.x, s.right());
            let ny = l.center.1.clamp(s.y, s.bottom());
            let d = (nx - l.center.0).hypot(ny - l.center.1);
            assert!(d >= reach - 1.0, "{} card at {d} inside {reach}", c.title);
        }
    }

    #[test]
    fn fixed_pins_with_more_windows_make_a_smaller_sphere() {
        let mut last = f32::MAX;
        for n in [0, 1, 3, 6, 12, 20, 32] {
            let l = launcher(12, n);
            assert!(l.radius_to <= last, "{n}: {} after {last}", l.radius_to);
            assert!(l.radius_to <= l.full_radius && l.icon_base(l.radius_to) >= ICON_LEGIBLE.min(l.full_icon) - 1e-3);
            cards_clear_the_sphere(&l);
            last = l.radius_to;
        }
        assert_eq!(launcher(12, 0).radius_to, launcher(12, 0).full_radius);
        assert!(launcher(12, 20).radius_to < launcher(12, 2).radius_to);
    }

    #[test]
    fn search_and_filters_resize_the_sphere() {
        let mut l = launcher(12, 20);
        let crowded = l.radius_to;
        assert!(crowded < l.full_radius);

        // A search no window matches gives the sphere its full size back.
        l.query = "app".into();
        l.relayout();
        assert_eq!(l.radius_to, l.full_radius);

        // One match: nearly full.
        l.query = "win 19".into();
        l.relayout();
        assert_eq!(l.windows.iter().filter(|c| c.visible).count(), 1);
        assert!(l.radius_to > crowded && l.radius_to < l.full_radius);
        cards_clear_the_sphere(&l);

        l.query.clear();
        l.relayout();
        assert_eq!(l.radius_to, crowded);

        // Pinned only: no windows, full size.
        l.filter = Filter::Pinned;
        l.relayout();
        assert_eq!(l.radius_to, l.full_radius);
        assert!(l.sphere_visible());

        l.filter = Filter::Windows;
        l.relayout();
        assert!(!l.sphere_visible());
        l.filter = Filter::All;
        l.relayout();
        assert_eq!(l.radius_to, crowded);
        cards_clear_the_sphere(&l);
    }

    #[test]
    fn pins_only_get_the_full_sphere() {
        let l = launcher(12, 0);
        assert!(l.sphere_visible());
        assert_eq!(l.radius_to, l.full_radius);
        assert_eq!(l.icon_base(l.radius_to), l.full_icon);
    }

    #[test]
    fn resizing_springs_without_overshooting_the_bitmap() {
        let mut l = launcher(12, 20);
        l.query = "app".into();
        l.relayout();
        let mut last = l.radius.pos;
        for _ in 0..120 {
            l.radius.step(l.radius_to, 1.0 / 120.0, RADIUS_FREQ, 1.0);
            l.radius.settle(l.radius_to, 0.05);
            assert!(l.radius.pos >= last - 1e-3 && l.radius.pos <= l.full_radius + 1e-3);
            last = l.radius.pos;
        }
        assert_eq!(l.radius.pos, l.full_radius, "settles within a second");
        let half = sphere_half(l.full_radius, l.icon_px(l.full_radius), l.scale);
        assert!(half <= l.sphere_box.width() as f32 / 2.0 + 1.0, "bitmap fits the full sphere");
    }

    #[test]
    fn pressing_a_window_over_the_sphere_never_drags_it() {
        let mut l = launcher(12, 3);
        let (cx, cy) = (l.center.0 as i32, l.center.1 as i32);
        assert!(l.grabs_sphere(cx, cy), "the bare sphere grabs");
        // A card drawn (or last shown) right over the sphere's middle.
        let over = RectF { x: l.center.0 - 150.0, y: l.center.1 - 100.0, w: 300.0, h: 200.0 };
        l.windows[0].motion = SpringRect::new(over);
        assert!(!l.grabs_sphere(cx, cy));
        // Its live preview was last shown there although the card has moved on.
        l.windows[0].motion = SpringRect::new(RectF { x: 0.0, y: 0.0, w: 10.0, h: 10.0 });
        l.windows[0].pushed = Some((over.to_rect(), 255, true));
        assert!(!l.grabs_sphere(cx, cy));
        l.windows[0].pushed = None;
        l.windows[0].focus_pushed = Some((over.to_rect(), 255));
        assert!(!l.grabs_sphere(cx, cy));
        // A hidden card doesn't block.
        l.windows[0].visible = false;
        assert!(l.grabs_sphere(cx, cy));
        // Off the sphere never grabs.
        assert!(!l.grabs_sphere(2, 2));
    }

    #[test]
    fn a_growing_desktop_cue_is_redrawn_until_it_rests() {
        let frame =
            |here: u8| SphereFrame { rot: sphere::IDENTITY, radius: 300.0, hovered: None, shown: vec![255], fade: 255, here, offsets: Vec::new() };
        assert!(!frame(120).same(&frame(121)));
        assert!(frame(255).same(&frame(255)), "a resting cue doesn't redraw");
        let mut l = launcher(12, 0);
        l.motion = false;
        assert_eq!(l.here_t(), 1.0, "without Animation effects it shows at rest at once");
        l.motion = true;
        l.opened = Instant::now() - std::time::Duration::from_millis((HERE_DELAY_MS + HERE_MS) as u64 + 50);
        assert_eq!(l.here_t(), 1.0, "and it ends");
    }

    /// The sphere's pinned icons as drawn, against what the same sphere drew
    /// before ICON_SCALE: front and back, with and without windows around it,
    /// on wide and portrait monitors at three DPIs, sphere turned several ways.
    /// `cargo test pinned_icons_are -- --nocapture` prints the table.
    #[test]
    fn pinned_icons_are_half_again_as_big_and_fit() {
        let monitors = [(2560, 1440), (3440, 1440), (1440, 2560), (1080, 1920)];
        for &(w, h) in &monitors {
            for scale in [1.0, 1.5, 2.0] {
                for (pins, windows) in [(12, 0), (12, 20), (40, 0), (40, 12), (40, 40)] {
                    let mut l = launcher_on((w, h), scale, pins, windows);
                    // The sphere's size doesn't change with the bigger icons.
                    let (full, base) = sphere_geometry(content_area(w, h, scale), pins, scale);
                    let shown = l.windows.iter().filter(|c| c.visible).count();
                    assert_eq!((l.full_radius, l.full_icon), (full, base));
                    assert_eq!(l.radius_to, crowded_radius(full, base, shown, scale));
                    let tile = tile_px(l.icon_px(l.full_radius)) as f32;
                    let mut sizes = (f32::MAX, 0f32);
                    let mut nearest = f32::MAX;
                    for turn in 0..6 {
                        l.rot = sphere::drag(&sphere::IDENTITY, turn as f32 * 97.0, turn as f32 * 41.0, l.radius.pos);
                        l.place_icons();
                        let radius = l.radius.pos;
                        for (i, ic) in l.icons.iter().enumerate() {
                            let (_, _, f) = sphere::project(sphere::apply(&l.rot, ic.home), radius);
                            let old = l.icon_base(l.radius.pos) * f / 1.34;
                            let what = format!("{w}x{h}@{scale} {pins}/{windows}: icon {i}");
                            let grown = ic.size / old;
                            assert!((grown - ICON_SCALE).abs() < 1e-4 && ICON_SCALE >= 1.5, "{what}: {grown}x");
                            sizes = (sizes.0.min(ic.size), sizes.1.max(ic.size));
                            // Crisp: the tile is never drawn bigger than made, hovered included.
                            assert!(ic.size * ICON_HOVER <= tile + 0.5, "tile {tile} for {}", ic.size);
                            // Hovered, with its ring and the desktop cue, it stays on the sphere's bitmap.
                            let side = ic.size * ICON_HOVER;
                            let r = RectF { x: ic.x - side / 2.0, y: ic.y - side / 2.0, w: side, h: side };
                            let pad = 8.0 * scale;
                            let (cx0, cy0, cx1, cy1) = glass::here_bounds(r.x, r.y, r.w);
                            let b = l.sphere_box;
                            let (left, top) = ((r.x - pad).min(cx0), (r.y - pad).min(cy0));
                            let (right, bottom) = ((r.right() + pad).max(cx1), (r.bottom() + pad).max(cy1));
                            assert!(
                                left >= b.left as f32
                                    && top >= b.top as f32
                                    && right <= b.right as f32
                                    && bottom <= b.bottom as f32,
                                "{what} clipped"
                            );
                            if ic.z > 0.3 {
                                for (j, o) in l.icons.iter().enumerate() {
                                    if j != i && o.z > 0.3 {
                                        nearest = nearest.min((ic.x - o.x).hypot(ic.y - o.y) / ic.size.max(o.size));
                                    }
                                }
                            }
                        }
                    }
                    // The bitmap stays on the monitor.
                    let b = l.sphere_box;
                    assert!(b.left >= 0 && b.top >= 0 && b.right <= w && b.bottom <= h, "{w}x{h}@{scale} {pins}: {b:?}");
                    let reach = l.radius_to * 1.04 + l.icon_px(l.radius_to) * 0.5;
                    let inside = l.windows.iter().filter(|c| c.visible).filter(|c| {
                        let s = c.slot;
                        let (nx, ny) = (l.center.0.clamp(s.x, s.right()), l.center.1.clamp(s.y, s.bottom()));
                        (nx - l.center.0).hypot(ny - l.center.1) < reach - 1.0
                    });
                    // A 1080x1920 monitor at 200% (540x960 at 96 DPI) has too little room
                    // around the sphere for many cards, at any icon size: they overflow
                    // their rows onto it.
                    let inside = inside.count();
                    let tiny = (w, h, scale) == (1080, 1920, 2.0);
                    assert!(inside == 0 || tiny, "{w}x{h}@{scale} {pins}/{windows}: {inside} card(s) on the sphere");
                    // Hover reaches the bigger icon's corner: the frontmost icon.
                    let front = (0..l.icons.len()).max_by(|&a, &b| l.icons[a].z.total_cmp(&l.icons[b].z)).unwrap();
                    l.hovered = Some(Pick::App(front));
                    let r = l.icon_rect(front);
                    assert_eq!(l.hit((r.x + 2.0) as i32, (r.y + 2.0) as i32), Some(Pick::App(front)));
                    println!(
                        "{w}x{h} @{scale}: {pins} pins, {windows} windows: radius {:.0}, icons {:.0}-{:.0} px \
                         (were {:.0}-{:.0}), tile {tile}, nearest front neighbor {nearest:.2} icon widths, \
                         {inside} card(s) over icons",
                        l.radius.pos,
                        sizes.0,
                        sizes.1,
                        sizes.0 / 1.5,
                        sizes.1 / 1.5
                    );
                }
            }
        }
    }

    /// Draws a 40-pin sphere offscreen as it was and as it is now (pinned
    /// icons ICON_SCALE bigger, every third with the desktop cue at rest),
    /// from synthetic icons, to judge crowding and sharpness:
    /// `SPHERE_SHEET=out.bmp cargo test sphere_sheet -- --ignored`
    #[test]
    #[ignore]
    fn sphere_sheet() {
        let Ok(path) = std::env::var("SPHERE_SHEET") else { return };
        let accent = [0.0, 0.47, 0.84];
        let icon = |n: usize| {
            let hue = n as f32 * 0.61;
            let c = [(hue.sin() * 0.5 + 0.5) * 255.0, ((hue + 2.1).sin() * 0.5 + 0.5) * 255.0, ((hue + 4.2).sin() * 0.5 + 0.5) * 255.0];
            let mut data = vec![0u8; 256 * 256 * 4];
            for y in 0..256 {
                for x in 0..256 {
                    let d = (x as f32 - 127.5).hypot(y as f32 - 127.5);
                    let a = (100.0 - d).clamp(0.0, 1.0);
                    // A ring with a notch, so blur and scaling show.
                    let ring = if (60.0..80.0).contains(&d) && x > 120 { 0.2 } else { 1.0 };
                    let o = (y * 256 + x) * 4;
                    data[o..o + 4].copy_from_slice(&[(c[2] * a * ring) as u8, (c[1] * a * ring) as u8, (c[0] * a * ring) as u8, (255.0 * a) as u8]);
                }
            }
            Pixels { w: 256, h: 256, data }
        };
        let monitors = [((2560, 1440), 1.0), ((1440, 2560), 1.5)];
        let mut panels = Vec::new();
        for &((w, h), scale) in &monitors {
            for grown in [false, true] {
                let mut l = launcher_on((w, h), scale, 40, 12);
                let k = if grown { 1.0 } else { 1.0 / ICON_SCALE };
                let px = tile_px(l.icon_px(l.full_radius) * k);
                let tiles: Vec<Mips> = (0..40)
                    .map(|n| {
                        let running = (n % 3 == 0) as usize + (n % 6 == 0) as usize;
                        let style = glass::Style {
                            scale: px as f32 / 128.0,
                            accent,
                            under: None,
                            running,
                            hot: false,
                            dim: running == 0,
                        };
                        Mips::new(glass::tile(px, px, Some(&icon(n)), &style))
                    })
                    .collect();
                l.rot = sphere::drag(&sphere::IDENTITY, 60.0, 25.0, l.radius.pos);
                l.place_icons();
                let b = l.sphere_box;
                let (bw, bh) = (b.width() as usize, b.height() as usize);
                let mut canvas: Vec<u8> = [17u8, 14, 12, 255].iter().copied().cycle().take(bw * bh * 4).collect();
                let mut order: Vec<usize> = (0..40).collect();
                order.sort_by(|&a, &c| l.icons[a].z.total_cmp(&l.icons[c].z));
                for i in order {
                    let ic = &l.icons[i];
                    let size = ic.size * k;
                    let (x, y) = (ic.x - size / 2.0 - b.left as f32, ic.y - size / 2.0 - b.top as f32);
                    let depth = (ic.z + 1.0) / 2.0;
                    let (opacity, brightness) = (0.30 + 0.70 * depth, 0.55 + 0.45 * depth);
                    if grown && i % 3 == 0 {
                        glass::draw_here(&mut canvas, bw, bh, x, y, size, accent, 1.0, opacity, brightness);
                    }
                    glass::draw(&mut canvas, bw, bh, &tiles[i], x, y, size, opacity, brightness);
                }
                panels.push((bw, bh, canvas));
            }
        }
        // Side by side, top-aligned.
        let (w, h) = (panels.iter().map(|p| p.0 + 20).sum::<usize>(), panels.iter().map(|p| p.1).max().unwrap());
        let mut out = vec![0u8; w * h * 4];
        let mut left = 0;
        for (pw, ph, px) in &panels {
            for y in 0..*ph {
                out[(y * w + left) * 4..(y * w + left + pw) * 4].copy_from_slice(&px[y * pw * 4..(y + 1) * pw * 4]);
            }
            left += pw + 20;
        }
        let mut file = Vec::new();
        file.extend(b"BM");
        file.extend(((54 + out.len()) as u32).to_le_bytes());
        file.extend([0u8; 4]);
        file.extend(54u32.to_le_bytes());
        file.extend(40u32.to_le_bytes());
        file.extend((w as i32).to_le_bytes());
        file.extend((-(h as i32)).to_le_bytes());
        file.extend(1u16.to_le_bytes());
        file.extend(32u16.to_le_bytes());
        file.extend([0u8; 24]);
        file.extend(&out);
        std::fs::write(&path, file).unwrap();
    }

    // Glass, zoom and pins making way.

    /// A launcher whose windows all have live previews (no DWM: `live` only),
    /// resting at their slots.
    pub(super) fn live_on((w, h): (i32, i32), scale: f32, pins: usize, windows: usize) -> Launcher {
        let mut l = launcher_on((w, h), scale, pins, windows);
        let aspects = [1.6, 0.75, 1.33, 2.2, 0.56, 1.78];
        for (i, c) in l.windows.iter_mut().enumerate() {
            c.live = true;
            c.aspect = aspects[i % aspects.len()];
        }
        l.relayout();
        for c in &mut l.windows {
            c.motion = SpringRect::new(c.slot);
        }
        l
    }

    /// Runs `secs` of frames at `hz` with the cursor at `at` (a function of
    /// the time), from `t0`; calls `each` after every frame.
    fn run(l: &mut Launcher, t0: Instant, secs: f32, hz: f32, at: impl Fn(f32) -> (i32, i32), mut each: impl FnMut(&Launcher, f32)) -> Instant {
        let dt = 1.0 / hz;
        let n = (secs * hz).round() as usize;
        let mut now = t0;
        for k in 1..=n {
            now = t0 + std::time::Duration::from_secs_f32(k as f32 * dt);
            let (x, y) = at(k as f32 * dt);
            l.advance(dt, now, x, y);
            each(l, k as f32 * dt);
        }
        now
    }

    /// `secs` at 60 Hz with the cursor held at `at`.
    pub(super) fn run_for(l: &mut Launcher, t0: Instant, secs: f32, at: (i32, i32)) -> Instant {
        run(l, t0, secs, 60.0, |_| at, |_, _| {})
    }

    fn center_of(r: Rect) -> (i32, i32) {
        ((r.left + r.right) / 2, (r.top + r.bottom) / 2)
    }

    /// The zoom at its default against the restored grow (geom::focus_rect,
    /// as d3bd4d7 grew), for every window on several monitors: linear size,
    /// shape, staying in the usable area, covering its own spot.
    /// `cargo test --release zoom_is_half_again -- --nocapture` prints the table.
    #[test]
    fn zoom_is_half_again_the_restored_grow_where_it_fits() {
        let monitors = [
            ((2560, 1440), 1.0),
            ((3440, 1440), 1.0),
            ((1920, 1080), 1.25),
            ((3840, 2160), 2.0),
            ((1440, 2560), 1.5),
            ((1080, 1920), 1.0),
        ];
        println!("monitor        win  vs-restored(min/median)  vs-resting(min)  capped  restored-h -> grown-h (first)");
        for &((w, h), scale) in &monitors {
            for windows in [4, 12, 24] {
                let mut l = live_on((w, h), scale, 24, windows);
                let content = content_area(w, h, scale);
                let mut ratios = Vec::new();
                let mut resting = f32::MAX;
                let mut capped = 0;
                let mut first = None;
                for i in 0..windows {
                    let spot = l.spot(i);
                    let want = (FOCUS_H * scale).min(content.h * FOCUS_MAX_SHARE);
                    let restored = geom::focus_rect(spot, want, FOCUS_MIN_GROW, l.center, content);
                    l.windows[i].anchor = Some((0.3, 0.6));
                    l.windows[i].focus = Spring::new(1.0);
                    let g = RectF::from(l.drawn(i));
                    l.windows[i].focus = Spring::new(0.0);
                    let what = format!("{w}x{h}@{scale} {windows}w card {i}");
                    let what = format!("{what} spot {spot:?} content {content:?}");
                    let ratio = g.w / restored.w;
                    let at_cap = g.w >= content.w - 2.0 || g.h >= content.h - 2.0;
                    assert!(ratio >= 1.5 - 0.01 || at_cap, "{what}: {ratio:.3}x restored {restored:?} -> {g:?}");
                    assert!(g.w / spot.w >= 1.5 - 0.01 || at_cap, "{what}: {:.2}x resting", g.w / spot.w);
                    assert!((g.w / g.h - spot.w / spot.h).abs() < 0.02 * (spot.w / spot.h).max(1.0), "{what}: shape");
                    // In the usable area (or no further out than its own spot, which
                    // a crowded ring can place a few pixels past it).
                    let (top, bottom) = (content.y.min(spot.y), content.bottom().max(spot.bottom()));
                    let (left, right) = (content.x.min(spot.x), content.right().max(spot.right()));
                    assert!(g.x >= left - 1.0 && g.right() <= right + 1.0, "{what}: x {g:?}");
                    assert!(g.y >= top - 1.0 && g.bottom() <= bottom + 1.0, "{what}: y {g:?}");
                    assert!(g.x <= spot.x + 1.0 && g.right() >= spot.right() - 1.0, "{what}: covers its spot");
                    assert!(g.y <= spot.y + 1.0 && g.bottom() >= spot.bottom() - 1.0, "{what}: covers its spot");
                    ratios.push(ratio);
                    resting = resting.min(g.w / spot.w);
                    capped += at_cap as usize;
                    first.get_or_insert((restored.h, g.h));
                }
                ratios.sort_by(f32::total_cmp);
                let (rh, gh) = first.unwrap();
                println!(
                    "{w}x{h}@{scale:<4} {windows:>3}  {:.2}x / {:.2}x             {resting:.2}x            {capped:>2}      {rh:.0} -> {gh:.0} px",
                    ratios[0],
                    ratios[ratios.len() / 2]
                );
            }
        }
    }

    #[test]
    fn per_window_zoom_from_the_menu_and_keys_changes_only_that_window() {
        let mut l = live_on((2560, 1440), 1.0, 12, 4);
        let grown = |l: &mut Launcher, i: usize| {
            l.windows[i].focus = Spring::new(1.0);
            let r = l.drawn(i);
            l.windows[i].focus = Spring::new(0.0);
            r
        };
        let (a0, b0) = (grown(&mut l, 0), grown(&mut l, 1));
        l.apply_menu(0, MENU_LARGER);
        assert!((l.zoom_of(0) - zoom::DEFAULT_ZOOM * zoom::STEP).abs() < 1e-4);
        assert_eq!(l.zoom_of(1), zoom::DEFAULT_ZOOM, "another window (maybe the same app) keeps its own");
        let (a1, b1) = (grown(&mut l, 0), grown(&mut l, 1));
        assert!(a1.width() > a0.width() && b1 == b0, "{a0:?} -> {a1:?}");
        // + and - act on the hovered (or held) window only.
        l.hovered = Some(Pick::Window(1));
        assert!(l.zoom_step(-1));
        assert!(l.zoom_of(1) < zoom::DEFAULT_ZOOM && l.zoom_of(0) > zoom::DEFAULT_ZOOM);
        l.hovered = Some(Pick::App(0));
        assert!(!l.zoom_step(1), "a pin has no zoom");
        // Default puts one back; reset puts all back.
        l.apply_menu(0, MENU_DEFAULT);
        assert_eq!(l.zoom_of(0), zoom::DEFAULT_ZOOM);
        assert_eq!(grown(&mut l, 0), a0);
        l.apply_menu(0, MENU_RESET_ALL);
        assert_eq!(l.zoom_of(1), zoom::DEFAULT_ZOOM);
        // A minimized window (no live preview) can't be zoomed.
        l.windows[2].live = false;
        l.hovered = Some(Pick::Window(2));
        assert!(!l.zoom_step(1));
        zoom::reset_all();
    }

    #[test]
    fn a_held_card_keeps_the_hover_and_its_size_while_its_menu_is_open() {
        let mut l = live_on((2560, 1440), 1.0, 12, 4);
        let t0 = Instant::now();
        let (x, y) = center_of(l.drawn(0));
        let now = run(&mut l, t0, 1.5, 60.0, |_| (x, y), |_, _| {});
        assert_eq!(l.hovered, Some(Pick::Window(0)));
        let grown = l.drawn(0);
        l.held = Some(0);
        // The cursor goes off to the menu, far away.
        run(&mut l, now, 0.5, 60.0, |_| (5, 5), |l, _| assert_eq!(l.hovered, Some(Pick::Window(0))));
        assert_eq!(l.drawn(0), grown, "held still");
    }

    #[test]
    fn hits_follow_the_rounded_glass() {
        let l = live_on((2560, 1440), 1.0, 12, 4);
        let r = l.drawn(0);
        let lip = l.look.lip.ceil() as i32;
        assert_eq!(l.hit(r.left - lip + 1, (r.top + r.bottom) / 2), Some(Pick::Window(0)), "on the lip");
        assert_eq!(l.hit(r.left - lip - 2, (r.top + r.bottom) / 2), None, "past the lip");
        // The very corner of the bounding box, past the rounded corner.
        assert_eq!(l.hit(r.left - lip, r.top - lip), None);
        assert_eq!(l.hit(r.left + 2, r.top + 2), None, "past the curve, inside the box");
        let c = l.corner(r) as i32;
        assert_eq!(l.hit(r.left + c / 2, r.top + c / 2), Some(Pick::Window(0)));
    }

    /// Hover, interrupt half-grown for a neighbor, then leave: every frame
    /// moves a little (no jumps), the first preview shrinks back to exactly
    /// its spot, and a cursor resting on a grown preview never sets anything
    /// moving again. At 30, 60 and 120 Hz.
    #[test]
    fn interrupted_zoom_returns_calmly_and_a_still_cursor_stays_still() {
        for hz in [30.0, 60.0, 120.0] {
            let mut l = live_on((2560, 1440), 1.0, 24, 6);
            let (a, b) = (0, 1);
            let spot_a = l.drawn(a);
            let pa = center_of(spot_a);
            let pb = center_of(l.drawn(b));
            let t0 = Instant::now();
            // On A for 0.16 s (half grown), then on B's spot... unless A covers it.
            let mut last: Option<Rect> = None;
            let mut biggest_jump = 0i32;
            let now = run(&mut l, t0, 0.16, hz, |_| pa, |l, _| {
                let r = l.drawn(a);
                if let Some(o) = last {
                    biggest_jump = biggest_jump.max((r.left - o.left).abs().max((r.right - o.right).abs()));
                }
                last = Some(r);
            });
            let half = l.windows[a].focus.pos;
            assert!(half > 0.1 && half < 1.0, "{hz} Hz: interrupted part way ({half})");
            let pb_visible = if l.hit(pb.0, pb.1) == Some(Pick::Window(b)) { pb } else { center_of(l.spot(b).to_rect()) };
            let now = run(&mut l, now, 1.5, hz, |_| pb_visible, |l, _| {
                let r = l.drawn(a);
                if let Some(o) = last {
                    biggest_jump = biggest_jump.max((r.left - o.left).abs().max((r.right - o.right).abs()));
                }
                last = Some(r);
            });
            assert_eq!(l.drawn(a), spot_a, "{hz} Hz: back exactly at its spot");
            assert_eq!(l.windows[a].anchor, None);
            let jump_limit = (2600.0 / hz) as i32 + 8;
            assert!(biggest_jump <= jump_limit, "{hz} Hz: a frame moved {biggest_jump} px");
            // Rest the cursor on the grown preview: after settling, nothing moves.
            let on_b = l.drawn(b);
            let rest = center_of(on_b);
            let now = run(&mut l, now, 1.0, hz, |_| rest, |_, _| {});
            let (settled, offsets): (Rect, Vec<(f32, f32)>) =
                (l.drawn(b), (0..l.icons.len()).map(|i| l.pins.offset(i)).collect());
            run(&mut l, now, 2.0, hz, |_| rest, |l, t| {
                assert_eq!(l.hovered, Some(Pick::Window(b)), "{hz} Hz at {t}: kept");
                assert_eq!(l.drawn(b), settled, "{hz} Hz at {t}: still");
                for (i, o) in offsets.iter().enumerate() {
                    let n = l.pins.offset(i);
                    assert!((n.0 - o.0).abs() < 0.1 && (n.1 - o.1).abs() < 0.1, "{hz} Hz at {t}: pin {i} drifts");
                }
            });
            // Leave to empty space: everything goes home and stops.
            let away = (5, (l.size.1 / 2) as i32);
            run(&mut l, now, 2.5, hz, |_| away, |_, _| {});
            assert!(l.pins.is_still(), "{hz} Hz: pins home");
            assert!(l.windows.iter().all(|c| c.focus.pos == 0.0));
        }
    }

    /// 40 pins and a preview grown over the sphere: pins it covered make way
    /// to past its glass (or stay home, hidden, when there's no room), pins
    /// clear of it don't move, and a moved pin is picked where it's drawn.
    /// Then it shrinks and every pin is home. Also logs the cost per frame.
    #[test]
    fn forty_pins_make_way_for_a_grown_preview_and_come_back() {
        for &((w, h), scale) in &[((2560, 1440), 1.0), ((1440, 2560), 1.5), ((3840, 2160), 2.0)] {
            let mut l = live_on((w, h), scale, 40, 8);
            l.zoom_default = 2.0;
            // The card nearest the sphere's center grows toward it.
            let i = (0..l.windows.len())
                .min_by(|&a, &b| {
                    let d = |k: usize| {
                        let (x, y) = l.spot(k).center();
                        (x - l.center.0).hypot(y - l.center.1)
                    };
                    d(a).total_cmp(&d(b))
                })
                .unwrap();
            let spot = l.spot(i);
            // Rest the cursor at the card's edge nearest the sphere, so it grows over it.
            // (clear of its rounded corners).
            let m = l.corner(spot.to_rect()) + 2.0;
            let ax = l.center.0.clamp(spot.x + m, spot.right() - m) as i32;
            let ay = l.center.1.clamp(spot.y + m, spot.bottom() - m) as i32;
            l.motion = true;
            let t0 = Instant::now();
            let mut steps = Vec::new();
            let now = run(&mut l, t0, 1.2, 60.0, |_| (ax, ay), |_, _| {});
            assert!(l.windows[i].focus.pos > 0.99, "{w}x{h}: grown, hovered {:?} card {i} at ({ax},{ay}) spot {spot:?}", l.hovered);
            // Cost of pin motion alone, a few more frames.
            for _ in 0..60 {
                let pins: Vec<pin_motion::Pin> = l
                    .icons
                    .iter()
                    .enumerate()
                    .map(|(k, ic)| {
                        let (dx, dy) = l.pins.offset(k);
                        pin_motion::Pin { id: k, x: ic.x - dx, y: ic.y - dy, size: ic.size * ICON_HOVER, shown: true }
                    })
                    .collect();
                let input = pin_motion::Input {
                    pins: &pins,
                    obstacle: l.obstacle(),
                    bounds: l.pin_bounds(),
                    held: None,
                    motion: true,
                    scale,
                    dt: 1.0 / 60.0,
                };
                let t = Instant::now();
                l.pins.step(&input);
                steps.push(t.elapsed().as_secs_f64() * 1e6);
            }
            let ob = l.obstacle().expect("in front of the sphere");
            let (mut moved, mut hidden, mut clear) = (0, 0, 0);
            for (k, ic) in l.icons.iter().enumerate() {
                let (dx, dy) = l.pins.offset(k);
                let inside = rim::sd(ic.x, ic.y, ob.rect, ob.radius) < 0.0;
                if dx != 0.0 || dy != 0.0 {
                    moved += 1;
                    assert!(!inside, "{w}x{h}: pin {k} moved but still under the preview");
                    let b = l.pin_bounds();
                    assert!(ic.x >= b.x - 1.0 && ic.x <= b.right() + 1.0 && ic.y >= b.y - 1.0 && ic.y <= b.bottom() + 1.0);
                    // Picked where it's drawn: unless a window or a nearer pin is over that spot.
                    let (px, py) = (ic.x as i32, ic.y as i32);
                    let nearer = l.icons.iter().enumerate().any(|(j, o)| j != k && o.z > ic.z && l.icon_rect(j).contains(px as f32, py as f32));
                    if ic.z >= -0.1 && !nearer && !matches!(l.hit(px, py), Some(Pick::Window(_))) {
                        assert_eq!(l.hit(px, py), Some(Pick::App(k)), "{w}x{h}: pin {k} picked where drawn");
                    }
                } else if inside {
                    hidden += 1;
                } else {
                    clear += 1;
                }
            }
            steps.sort_by(f64::total_cmp);
            println!(
                "{w}x{h}@{scale}: 40 pins, preview {:?}: {moved} made way, {hidden} hidden (no room), {clear} untouched; \
                 pin motion {:.1} us median, {:.1} us max a frame",
                ob.rect, steps[30], steps[59]
            );
            assert!(moved > 0, "{w}x{h}: something made way");
            // Leave: back home, and then no work at all.
            run(&mut l, now, 2.5, 60.0, |_| (2, 2), |_, _| {});
            assert!(l.pins.is_still());
            assert!((0..l.icons.len()).all(|k| l.pins.offset(k) == (0.0, 0.0)));
        }
    }

    /// Cost of the glass rims: a full redraw of 40 previews, and the redraw
    /// when one grows. `cargo test --release rims_cost -- --nocapture`.
    #[test]
    fn rims_cost_little_and_only_where_something_moved() {
        for (contour, (mw, mh), scale, n) in rim::Contour::ALL
            .into_iter()
            .flat_map(|c| [(c, (2560, 1440), 1.0, 12), (c, (2560, 1440), 1.0, 40), (c, (3840, 2160), 2.0, 40)])
        {
            let mut l = live_on((mw, mh), scale, 40, n);
            l.look = Look::new(contour, scale);
            let (w, h) = (mw as usize, mh as usize);
            let mut canvas = vec![0u8; w * h * 4];
            let full = Rect { left: 0, top: 0, right: w as i32, bottom: h as i32 };
            let shapes = l.rim_shapes();
            let t = Instant::now();
            rim::draw_all(&mut canvas, w, h, full, &shapes, &l.look);
            let full_ms = t.elapsed().as_secs_f64() * 1000.0;
            // One card half grown.
            l.windows[3].focus = Spring::new(0.5);
            let grown = l.rim_shapes();
            let dirty = rim::dirty(&shapes, &grown, &l.look).expect("something moved");
            let t = Instant::now();
            rim::draw_all(&mut canvas, w, h, dirty, &grown, &l.look);
            let dirty_ms = t.elapsed().as_secs_f64() * 1000.0;
            let share = dirty.area() as f64 / full.area() as f64;
            println!(
                "{contour:?} {mw}x{mh}@{scale}: {n} rims full redraw {full_ms:.2} ms; one growing: {dirty_ms:.2} ms over {:.0}% of the monitor",
                share * 100.0
            );
            assert_eq!(rim::dirty(&grown, &grown, &l.look), None, "still: nothing to redraw");
            assert!(full_ms < 60.0 && dirty_ms < 30.0);
        }
    }

    /// The sphere's idle spin stops while a preview is grown (growing, held
    /// by its menu, or shrinking back) and eases back afterwards, without a
    /// jump; a drag still turns it. Pins that moved are redrawn; once all
    /// settles under a still cursor, the sphere isn't redrawn at all.
    #[test]
    fn spin_pauses_for_a_grown_preview_and_idle_frames_settle() {
        let mut l = live_on((2560, 1440), 1.0, 40, 8);
        l.zoom_default = 2.0;
        let t0 = Instant::now();
        let away = (5, 700);
        let now = run(&mut l, t0, 2.0, 60.0, |_| away, |_, _| {});
        let idle = AUTO_SPIN * l.radius.pos;
        assert!((l.spin.0 - idle).abs() < 1.0, "spinning idly: {:?}", l.spin);
        // The card nearest the sphere grows over it.
        let i = (0..l.windows.len())
            .min_by(|&a, &b| {
                let d = |k: usize| {
                    let (x, y) = l.spot(k).center();
                    (x - l.center.0).hypot(y - l.center.1)
                };
                d(a).total_cmp(&d(b))
            })
            .unwrap();
        let spot = l.spot(i);
        let m = l.corner(spot.to_rect()) + 2.0;
        let at = (l.center.0.clamp(spot.x + m, spot.right() - m) as i32, l.center.1.clamp(spot.y + m, spot.bottom() - m) as i32);
        let mut moved_frames = 0;
        let mut last = l.sphere_frame();
        let now = run(&mut l, now, 2.5, 60.0, |_| at, |l, _| {
            let f = l.sphere_frame();
            moved_frames += !f.same(&last) as usize;
            last = f;
        });
        assert_eq!(l.spin, (0.0, 0.0), "stopped under the grown preview");
        assert!(moved_frames > 0);
        // Settled: frame after frame, the same picture.
        let mut redraws = 0;
        let now = run(&mut l, now, 1.0, 60.0, |_| at, |l, _| {
            let f = l.sphere_frame();
            redraws += !f.same(&last) as usize;
            last = f;
        });
        assert_eq!(redraws, 0, "a still sphere under a still cursor isn't redrawn");
        // Offsets count: the same turn with pins moved is another picture.
        let mut shifted = l.sphere_frame();
        shifted.offsets = (0..l.icons.len()).map(|k| (k as f32, 0.0)).collect();
        assert!(!shifted.same(&l.sphere_frame()));
        // Held by its menu, the cursor elsewhere: still paused.
        l.held = Some(i);
        let now = run(&mut l, now, 0.5, 60.0, |_| away, |l, _| assert_eq!(l.spin, (0.0, 0.0)));
        l.held = None;
        // Leaving: the preview shrinks, the pins come home, then the spin
        // eases back up, never jumping.
        let mut prev = l.spin.0;
        let mut jump = 0f32;
        run(&mut l, now, 4.0, 60.0, |_| away, |l, _| {
            jump = jump.max((l.spin.0 - prev).abs());
            assert!(l.spin.0 >= prev - 1e-3, "eases up, never back");
            prev = l.spin.0;
        });
        assert!(l.pins.is_still() && l.windows.iter().all(|c| c.focus.pos == 0.0));
        assert!((l.spin.0 - idle).abs() < 2.0, "idle spin again: {:?}", l.spin);
        assert!(jump < idle * 0.06, "smooth: largest step {jump} of {idle}");
    }
}
