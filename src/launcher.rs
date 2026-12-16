//! The launcher: a recorded gesture (action "Open the launcher") fills the
//! monitor with everything on the taskbar.
//!
//! - Center: the pinned apps as glossy glass icons on a sphere. Drag it to spin
//!   it; it turns slowly on its own and stops under the cursor. It's sized for
//!   the pinned apps and shrinks a little (springily, never past legible
//!   icons) to make room when many windows are shown; search and the filters
//!   resize it as they change what's shown.
//! - Around it: every open window as a live preview, in a compact ring that
//!   hugs the sphere (more rings and smaller cards when there are many). They
//!   spring out from where the windows really are, then hold still. Resting
//!   the cursor on one grows it toward the sphere, in front of it, big enough
//!   to read (how big: `zoom.rs`), while the sphere recedes a little behind
//!   it; it shrinks back to its own spot when the cursor leaves. Only what
//!   shows takes the cursor: a card under a grown preview is reached where
//!   it peeks out, or once the preview shrinks.
//!
//!   With CURVED_SURFACES (the default) there's no ring: the windows' own
//!   contents wrap onto the sphere among the icons (`surface.rs`), each a
//!   grid of DWM thumbnails in a host window above the sphere layer (the
//!   minimized ones, glass plates bent in software on the sphere's bitmap).
//!   Resting on one peels it off and unrolls it flat in the middle, where
//!   its one sharp thumbnail takes over; leaving folds it back. The sphere
//!   doesn't turn on its own while it carries windows.
//! - Top: a search line. Typing filters everything; Enter picks the first
//!   match, turning the sphere to bring it forward first.
//! - Bottom: Windows / All / Pinned filters.
//!
//! Click a window or icon to switch to it (or start a pinned app);
//! Shift+click or middle-click starts a new instance. Esc clears the search,
//! then closes.
//!
//! Five topmost windows over the monitor, bottom to top:
//! - backdrop: dims the screen and takes all mouse input;
//! - windows: color-keyed, hosts the DWM thumbnails, the search line and bar;
//! - sphere: per-pixel alpha (UpdateLayeredWindow), redrawn only when it moves
//!   or resizes, and not while nothing on it shows;
//! - focus: color-keyed and otherwise empty, hosts a second DWM thumbnail of
//!   each grown window so it shows in front of the sphere;
//! - chrome: color-keyed, the hover ring and tooltip.
//!
//! All but the backdrop are click-through, so hit testing happens in one place
//! no matter what moves or spins where.
//!
//! What runs on the GPU: DWM scales and composites every live preview and all
//! five layers. What runs on the CPU: the sphere's icons are blended in
//! software into one bitmap (which DWM then composites), and the search line,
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
use windows_sys::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND,
    DwmRegisterThumbnail, DwmSetWindowAttribute, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
};
use windows_sys::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, COLORONCOLOR, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, BeginPaint, BitBlt,
    CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, CreatePen, CreateSolidBrush, DIB_RGB_COLORS,
    DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject,
    DrawTextW, Ellipse, EndPaint, FillRect, GetMonitorInfoW, GetStockObject, HBITMAP, HDC, HFONT, HGDIOBJ,
    InvalidateRect, LineTo, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
    MoveToEx, NULL_BRUSH, NULL_PEN, PAINTSTRUCT, PS_SOLID, Polyline, RoundRect, SRCCOPY, SelectObject, SetBkMode,
    SetDIBitsToDevice, SetStretchBltMode, SetTextColor, SetViewportOrgEx, StretchDIBits, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, VK_BACK, VK_ESCAPE, VK_RETURN, VK_SPACE,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, BeginDeferWindowPos, CreateWindowExW, DefWindowProcW, DeferWindowPos,
    DestroyWindow, EndDeferWindowPos, GetWindow, GCLP_HICON, GetClassLongPtrW, GetCursorPos,
    GetForegroundWindow, HICON, HTCLIENT, HTTRANSPARENT, HWND_TOPMOST, ICON_BIG, IDC_HAND, IsIconic, KillTimer,
    LWA_ALPHA, LWA_COLORKEY, LoadCursorW, SMTO_ABORTIFHUNG, SW_HIDE, SW_RESTORE, SW_SHOWNOACTIVATE, SW_SHOWNORMAL,
    GW_HWNDPREV, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SendMessageTimeoutW, SetCursor, SetForegroundWindow, SetLayeredWindowAttributes,
    SetTimer, SetWindowPos, ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WM_CAPTURECHANGED, WM_GETICON, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEMOVE, WM_NCHITTEST, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::corner::{key, send_keys};
use crate::geom::{self, Rect, RectF, Spring, SpringRect};
use crate::glass::{self, Mips, Pixels};
use crate::sphere::{self, Mat3, Vec3};
use crate::surface::{self, Grid, Patch, Tile};
use crate::surface_raster::{self, Pyramid};
use crate::taskbar::{self, App, Launch};
use crate::win::{self, rgb, wide};
use crate::zoom::{self, Content};
use crate::{desktop, fan, hooks, log, settings, stack};

// Layout, at 96 DPI.
const MARGIN: f32 = 40.0;
const GAP: f32 = 22.0;
const CARD_MIN_H: f32 = 56.0;
const CARD_MAX_H: f32 = 230.0;
/// Window cards all share one shape, a little wider and less rounded than
/// the pinned icons: width over height, and corner radius over the shorter
/// side (icons: 1 and 0.24). Each window fits whole inside its card's glass.
const CARD_ASPECT: f32 = 1.2;
const CARD_RADIUS: f32 = 0.14;
/// The live preview's own corners, which Windows rounds (DWMWCP_ROUND): 8 px
/// at 96 DPI. A live thumbnail can't be clipped any other way: DWM ignores
/// window regions for thumbnails.
const PREVIEW_RADIUS: f32 = 8.0;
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
/// Windows' own contents wrap onto the sphere among the pinned icons
/// (`surface.rs`), and a rested-on one peels off to a flat preview in the
/// middle. False brings back the ring of glass window cards.
const CURVED_SURFACES: bool = true;
/// While windows are on it, the sphere's radius as a fraction of the content
/// area's shorter side (it shrinks back to the pinned apps' size without).
const SURFACE_SPHERE: f32 = 0.36;
/// A peeling surface hands over to its one sharp thumbnail this close to flat.
const FLAT_HANDOFF: f32 = 0.995;
/// Windows' patches and pinned icons glide to new places at this rate (1/s).
const HOME_GLIDE: f32 = 7.0;
/// A hovered window grows (by `zoom::Policy`) once the cursor has rested on
/// it for FOCUS_DELAY seconds.
const FOCUS_DELAY: f32 = 0.09;
/// While a window is grown, the sphere behind it is drawn up to this much
/// smaller, following the grown card's focus. The windows' slots don't move.
const SPHERE_RECEDE: f32 = 0.06;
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
    /// DWM thumbnail; 0 for minimized windows, which get a glass icon tile.
    thumb: isize,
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
    /// What it shows, from cheap hints at opening; sets how far it grows.
    content: Content,
    /// A second thumbnail, in front of the sphere, while it's grown at all.
    focus_thumb: isize,
    /// The small windows that show the thumbnails with rounded corners (see
    /// `preview_host`): one in the ring, one in front once it's grown.
    host: HWND,
    focus_host: HWND,
    /// What was last sent to DWM for each thumbnail, to skip repeats.
    pushed: Option<(Rect, u8, bool)>,
    focus_pushed: Option<(Rect, u8)>,
    /// On the sphere (CURVED_SURFACES): where its patch is gliding to and where
    /// it is now; one DWM thumbnail per grid cell, all on `host`, and what was
    /// last sent for each and for `host`; this frame's grid at rest and as
    /// drawn (peeled as far as it's focused), the drawn grid's cells, and how
    /// far its middle faces the viewer.
    patch_to: Patch,
    patch: Patch,
    tiles: Vec<isize>,
    tiles_pushed: Vec<Option<(Rect, u8, bool)>>,
    host_pushed: Option<Rect>,
    rest: Grid,
    grid: Grid,
    cells: Vec<Tile>,
    z: f32,
    /// A minimized window's glass tile, bent onto its patch in software.
    pic: Option<Rc<Pyramid>>,
}

impl WinCard {
    /// Whether DWM shows its live contents: in the ring, or on the sphere.
    fn live(&self) -> bool {
        self.thumb != 0 || !self.tiles.is_empty()
    }
}

/// A pinned app on the sphere.
struct AppIcon {
    app: usize,
    title: String,
    subtitle: String,
    haystack: String,
    mips: Rc<Mips>,
    /// Position on the unit sphere before rotation, and where it glides to
    /// when windows on the sphere come and go (CURVED_SURFACES).
    home: Vec3,
    home_to: Vec3,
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
    /// How far rested-on windows grow, from the settings at opening.
    zoom: zoom::Policy,
    /// The sphere's size this frame as a fraction of `radius`: just under 1
    /// while a window is grown in front of it (SPHERE_RECEDE).
    recede: f32,
    /// Cards with a preview in front of the sphere, back to front: the order
    /// their focus hosts are stacked in (`sync_focus_thumbs` raises the last).
    raised: Vec<usize>,
    /// Windows wrap onto the sphere (CURVED_SURFACES) rather than ring it;
    /// the hover, with its patience for the trip to a peeled preview; and the
    /// biggest the sphere gets (with windows on it).
    surfaces: bool,
    hover: surface::Hover<Pick>,
    max_radius: f32,
    /// Icons or patches are gliding to new places this frame.
    gliding: bool,
    /// How far patches bend onto the sphere (surface::WRAP).
    wrap: f32,
    /// A peeled window that lost the hover, and where the cursor was then.
    lost: Option<(usize, (i32, i32))>,
}

/// The inputs to one picture of the sphere.
#[derive(Default)]
struct SphereFrame {
    rot: Mat3,
    radius: f32,
    hovered: Option<usize>,
    shown: Vec<u8>,
    fade: u8,
    /// How far the desktop cue has grown in, 255 at rest.
    here: u8,
    /// Icons or patches are gliding to new places on the sphere, and where
    /// the minimized windows' patches are (their bounds).
    moving: bool,
    patches: Vec<Rect>,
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
            && !self.moving
            && !o.moving
            && self.patches == o.patches
    }
}

#[derive(Clone, Copy)]
struct Layers {
    backdrop: HWND,
    windows: HWND,
    sphere: HWND,
    focus: HWND,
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
        let focus_class = class("StackFanLauncherFocus", layer_proc, key_brush);
        let chrome_class = class("StackFanLauncherChrome", layer_proc, key_brush);
        class(PREVIEW_CLASS, preview_proc, null_mut());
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
        // Each layer is owned by the one below it, which keeps them in order.
        let focus = create(passive, &focus_class, sphere);
        SetLayeredWindowAttributes(focus, KEY, 0, LWA_COLORKEY | LWA_ALPHA);
        let chrome = create(passive, &chrome_class, focus);
        SetLayeredWindowAttributes(chrome, KEY, 0, LWA_COLORKEY | LWA_ALPHA);
        LAYERS.set(Some(Layers { backdrop, windows, sphere, focus, chrome }));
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

/// The sphere's radius while it carries windows: SURFACE_SPHERE of the
/// content area's shorter side, but never so big that its bitmap (with front
/// icons of `icon`) leaves that area, nor smaller than `pins_radius`, its
/// size for the pinned apps alone.
fn surface_radius(content: RectF, pins_radius: f32, icon: f32, scale: f32) -> f32 {
    let side = content.w.min(content.h);
    let fits = (side / 2.0 - icon * 1.34 * ICON_HOVER / 2.0 - 14.0 * scale) / 1.08;
    (SURFACE_SPHERE * side).min(fits).max(pins_radius)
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
    let registering = Instant::now();
    for (_, hwnd, ai) in order {
        let app = &apps[ai];
        let minimized = unsafe { IsIconic(hwnd) } != 0;
        let frame = win::frame_bounds(hwnd).filter(|f| !f.is_empty() && !minimized);
        let (mut thumb, mut host, mut tiles) = (0isize, null_mut(), Vec::new());
        if frame.is_some() && CURVED_SURFACES {
            // One thumbnail per cell of its patch, all in one host window.
            (host, tiles) = surface_tiles(layers.focus, hwnd);
        } else if frame.is_some() {
            host = preview_host(layers.windows);
            if unsafe { DwmRegisterThumbnail(host, hwnd, &mut thumb) } != 0 {
                thumb = 0;
                unsafe { DestroyWindow(host) };
                host = null_mut();
            }
        }
        let live = thumb != 0 || !tiles.is_empty();
        let title = win::title(hwnd);
        let shows = zoom::classify(app.program().as_deref(), app.app_id(), &title);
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
            icon: if live { None } else { app_icon(app) },
            title,
            subtitle,
            // The visible frame, which is also the thumbnail's source (`src`),
            // so the preview shows the whole window unstretched.
            aspect: frame.map_or(1.0, |f| (f.width() as f32 / f.height().max(1) as f32).clamp(0.05, 20.0)),
            slot: home,
            motion: SpringRect::new(home),
            visible: true,
            focus: Spring::new(0.0),
            content: shows,
            focus_thumb: 0,
            host,
            focus_host: null_mut(),
            pushed: None,
            focus_pushed: None,
            patch_to: Patch::default(),
            patch: Patch::default(),
            tiles_pushed: vec![None; tiles.len()],
            tiles,
            host_pushed: None,
            rest: Grid::default(),
            grid: Grid::default(),
            cells: Vec::new(),
            z: 0.0,
            pic: None,
        });
    }
    let registered: usize = windows.iter().map(|c| c.tiles.len() + (c.thumb != 0) as usize).sum();
    log!("launcher: {registered} thumbnail(s) registered in {} us", registering.elapsed().as_micros());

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
                home_to: home,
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
        "launcher: {} window(s) ({} photo/video), {} pinned app(s), {} with a window on this desktop ({} of {} window(s) unknown, {} us)",
        windows.len(),
        windows.iter().filter(|c| c.content == Content::Media).count(),
        icons.len(),
        icons.iter().filter(|ic| ic.here).count(),
        membership.values().filter(|m| m.is_none()).count(),
        membership.len(),
        asked.elapsed().as_micros()
    );

    let center = (content.x + content.w / 2.0, content.y + content.h / 2.0);
    // Made for the biggest size: a crowded sphere only ever draws smaller,
    // and one carrying windows (CURVED_SURFACES) bigger.
    let max_radius = if CURVED_SURFACES { surface_radius(content, radius, icon_base * ICON_SCALE, scale) } else { radius };
    let half = sphere_half(max_radius, icon_base * ICON_SCALE, scale).ceil() as i32;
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
        zoom: zoom::Policy::from(&settings::get()),
        recede: 1.0,
        raised: Vec::new(),
        surfaces: CURVED_SURFACES,
        hover: surface::Hover::new(),
        max_radius,
        gliding: false,
        wrap: surface::WRAP,
        lost: None,
    };
    launcher.relayout();
    // Opens at the size and places for what's shown; only later changes spring.
    launcher.radius = Spring::new(launcher.radius_to);
    launcher.settle_homes();
    launcher.spin = if launcher.carrying() { (0.0, 0.0) } else { (AUTO_SPIN * launcher.radius_to, 0.0) };
    launcher.step(layers);
    LAUNCHER.with_borrow_mut(|l| *l = Some(launcher));
    hooks::set_launcher_open(true);

    unsafe {
        SetWindowPos(layers.backdrop, HWND_TOPMOST, mon.left, mon.top, mon.width(), mon.height(), SWP_NOACTIVATE);
        for h in [layers.windows, layers.focus, layers.chrome] {
            SetWindowPos(h, null_mut(), mon.left, mon.top, mon.width(), mon.height(), SWP_NOACTIVATE | SWP_NOZORDER);
            InvalidateRect(h, null(), 0);
        }
        for h in [layers.backdrop, layers.windows, layers.sphere, layers.focus, layers.chrome] {
            ShowWindow(h, SW_SHOWNOACTIVATE);
        }
        LAUNCHER.with_borrow(|l| {
            if let Some(l) = l {
                l.order_hosts(layers);
            }
        });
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
        log!(
            "launcher: {} frame(s), {:.1} ms each on average; sphere drawn {} time(s); {} thumbnail update(s)",
            l.frames,
            l.busy * 1000.0 / l.frames as f32,
            l.sphere_frames,
            l.thumb_updates
        );
    }
    unsafe {
        for c in &l.windows {
            for &t in c.tiles.iter().chain([c.thumb, c.focus_thumb].iter()) {
                if t != 0 {
                    DwmUnregisterThumbnail(t);
                }
            }
            for h in [c.host, c.focus_host] {
                if !h.is_null() {
                    DestroyWindow(h);
                }
            }
        }
        if let Some(layers) = LAYERS.get() {
            KillTimer(layers.backdrop, TIMER_ID);
            for h in [layers.chrome, layers.focus, layers.sphere, layers.windows, layers.backdrop] {
                ShowWindow(h, SW_HIDE);
            }
            SetLayeredWindowAttributes(layers.backdrop, 0, 0, LWA_ALPHA);
            for h in [layers.windows, layers.focus, layers.chrome] {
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
    let then = LAUNCHER.with_borrow_mut(|l| l.as_mut().map_or(Then::Nothing, |l| l.key(vk)));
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

/// Which of `cards` (index and rectangle as last shown, front to back) is
/// under (x, y): the first that contains it, so only what shows can take the
/// cursor, and a card under a grown preview is reached only where it peeks
/// out. Where no card is, the hovered card keeps the hover `keep` pixels past
/// its edge, so a card moving under a still cursor (springing into place, or
/// shrinking back) doesn't flicker in and out.
///
/// That can't loop: a card that takes the hover grows over its own picture,
/// where the cursor is, and one that loses it shrinks inside its grown
/// rectangle, away from a cursor that left it.
fn top_card(cards: &[(usize, Rect)], hovered: Option<usize>, keep: i32, x: i32, y: i32) -> Option<usize> {
    let exact = cards.iter().find(|(_, r)| contains(r, x, y));
    let kept = || cards.iter().find(|&&(i, r)| hovered == Some(i) && contains(&inflate(r, keep, keep), x, y));
    exact.or_else(kept).map(|&(i, _)| i)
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
            l.hover = surface::Hover::new();
        }
        p.last = (x, y);
    });
}

fn on_release(x: i32, y: i32, new_instance: bool) {
    let then = LAUNCHER.with_borrow_mut(|l| l.as_mut().map_or(Then::Nothing, |l| l.release(x, y)));
    match then {
        Then::Nothing => invalidate_all(),
        Then::Pick(p) => choose(p, new_instance),
        Then::Cancel => cancel(),
    }
}

/// What a key or a click asks the launcher to do once it's let go of.
#[derive(Debug, PartialEq)]
enum Then {
    Nothing,
    Pick(Pick),
    Cancel,
}

impl Launcher {
    /// A typed key: Esc clears the search, or closes when there's none;
    /// Enter picks; letters, digits and space search.
    fn key(&mut self, vk: u32) -> Then {
        match vk as u16 {
            VK_ESCAPE if self.query.is_empty() => return Then::Cancel,
            VK_ESCAPE => self.query.clear(),
            VK_BACK => {
                self.query.pop();
            }
            VK_RETURN => return self.selected().map_or(Then::Nothing, Then::Pick),
            VK_SPACE => self.query.push(' '),
            k @ (0x30..=0x39 | 0x41..=0x5A) => self.query.push((k as u8 as char).to_ascii_lowercase()),
            _ => return Then::Nothing,
        }
        self.forget_hover();
        self.relayout();
        Then::Nothing
    }

    /// The mouse button let go at (x, y): ends a spin drag, or picks what's
    /// on top there, or switches the filter, or closes on empty space.
    fn release(&mut self, x: i32, y: i32) -> Then {
        let Some(p) = self.press.take() else { return Then::Nothing };
        if p.dragging {
            // Let go: keep spinning at the speed it was dragged.
            if let (Some(a), Some(b)) = (p.samples.first(), p.samples.last()) {
                let dt = b.2.duration_since(a.2).as_secs_f32();
                if dt > 0.004 {
                    self.spin = ((b.0 - a.0) / dt, (b.1 - a.1) / dt);
                }
            }
            return Then::Nothing;
        }
        if let Some(pick) = self.hit(x, y) {
            return Then::Pick(pick);
        }
        if let Some(&(f, _)) = self.bar.iter().find(|(_, r)| contains(r, x, y)) {
            self.filter = f;
            self.forget_hover();
            self.relayout();
            return Then::Nothing;
        }
        if contains(&self.search, x, y) || self.in_sphere(x, y) { Then::Nothing } else { Then::Cancel }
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

    /// The sphere's radius as drawn this frame, receded or not.
    fn sphere_radius(&self) -> f32 {
        self.radius.pos * self.recede
    }

    fn in_sphere(&self, x: i32, y: i32) -> bool {
        let r = self.sphere_radius();
        let reach = (r * 1.15).max(r * 1.04 + self.icon_px(r) * 0.5);
        self.globe_visible() && (x as f32 - self.center.0).hypot(y as f32 - self.center.1) < reach
    }

    /// Whether there's a sphere to turn: pinned icons on it, or (CURVED_SURFACES)
    /// windows.
    fn globe_visible(&self) -> bool {
        self.sphere_visible() || (self.surfaces && self.windows.iter().any(|c| c.visible))
    }

    /// Whether windows ride on the sphere (CURVED_SURFACES). It doesn't turn
    /// on its own then: a patch drifting away while it's read or peeled from
    /// would be no help, and every turn moves all their thumbnails, about 40
    /// us each in DWM. Dragging and search still turn it.
    fn carrying(&self) -> bool {
        self.surfaces && self.windows.iter().any(|c| c.visible)
    }

    /// Forgets what's hovered (typing, filtering, dragging the sphere).
    fn forget_hover(&mut self) {
        self.hovered = None;
        self.hover.clear();
    }

    /// Front icon size the sphere's spacing is worked out for, on a sphere of
    /// `radius`: icons scale with the sphere, from tiles made for its full size.
    fn icon_base(&self, radius: f32) -> f32 {
        let k = radius / self.full_radius.max(1.0);
        // A sphere grown to carry windows keeps its icons at their full size.
        self.full_icon * if self.surfaces { k.min(1.0) } else { k }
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
        if self.surfaces {
            // Patches turn with the sphere, so grabbing one turns it (the way to
            // reach the ones round the back); a peeled preview doesn't.
            return !matches!(self.pick_surface(x, y, None), Some(Pick::Window(i)) if self.windows[i].focus.pos > 0.0);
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
        // Not past 1: the spring's overshoot would carry it out of bounds.
        let f = self.windows[i].focus.pos.clamp(0.0, 1.0);
        if f <= 0.0 {
            return spot.to_rect();
        }
        RectF::lerp(spot, self.grown(i), f).to_rect()
    }

    /// The live preview inside card `i` at its spot: the whole window, fitted
    /// inside the card's glass with its corners inside the card's.
    fn inner(&self, i: usize) -> RectF {
        let spot = self.spot(i);
        let inset = (card_radius(spot) - PREVIEW_RADIUS * self.scale).max(4.0 * self.scale);
        let room = RectF { x: spot.x + inset, y: spot.y + inset, w: spot.w - 2.0 * inset, h: spot.h - 2.0 * inset };
        fit(self.windows[i].aspect, room)
    }

    /// Where card `i`'s preview grows to: in front of the sphere, as big as
    /// the zoom policy asks for what it shows, whole, and between the search
    /// line and the filter bar.
    fn grown(&self, i: usize) -> RectF {
        let content = content_area(self.size.0, self.size.1, self.scale);
        let inner = self.inner(i);
        let grow = self.zoom.scale(self.windows[i].content, inner, content);
        geom::focus_rect(inner, grow, self.center, content)
    }

    /// Where card `i`'s live preview is this frame, growing or not.
    fn preview(&self, i: usize) -> Rect {
        let f = self.windows[i].focus.pos.clamp(0.0, 1.0);
        if f <= 0.0 {
            return self.inner(i).to_rect();
        }
        RectF::lerp(self.inner(i), self.grown(i), f).to_rect()
    }

    /// Puts the preview windows between the windows layer and the sphere, and
    /// grown ones just under the chrome; or, for windows on the sphere
    /// (CURVED_SURFACES), all of them over the sphere, just under the chrome.
    /// Logs if any didn't take.
    fn order_hosts(&self, layers: Layers) {
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
        let under = if self.surfaces { layers.chrome } else { layers.sphere };
        unsafe {
            for c in &self.windows {
                if !c.host.is_null() {
                    SetWindowPos(c.host, under, 0, 0, 0, 0, flags);
                }
            }
        }
        let below = |h: HWND, top: HWND| {
            // Walks up from `h`: it should reach `top` before anything else of ours.
            let mut w = h;
            for _ in 0..64 {
                w = unsafe { GetWindow(w, GW_HWNDPREV) };
                if w.is_null() || w == top {
                    return w == top;
                }
            }
            false
        };
        let hosts: Vec<HWND> = self.windows.iter().map(|c| c.host).filter(|h| !h.is_null()).collect();
        let ok = hosts.iter().filter(|&&h| below(h, under)).count();
        if ok < hosts.len() {
            let layer = if self.surfaces { "chrome" } else { "sphere" };
            log!("launcher: only {ok} of {} preview window(s) sit under the {layer}", hosts.len());
        }
    }

    fn icon_rect(&self, i: usize) -> RectF {
        let ic = &self.icons[i];
        let size = ic.size * if self.hovered == Some(Pick::App(i)) { ICON_HOVER } else { 1.0 };
        RectF { x: ic.x - size / 2.0, y: ic.y - size / 2.0, w: size, h: size }
    }

    /// Window cards front to back as they show: previews in front of the
    /// sphere, last raised first, then the cards in the ring, which don't
    /// overlap one another.
    fn stacking(&self) -> Vec<usize> {
        let mut order: Vec<usize> = self.raised.iter().rev().copied().collect();
        order.extend((0..self.windows.len()).filter(|i| !self.raised.contains(i)));
        order
    }

    /// The topmost window card (see `top_card`) or front-facing icon at (x, y).
    fn hit(&self, x: i32, y: i32) -> Option<Pick> {
        if self.surfaces {
            return self.pick_surface(x, y, None);
        }
        let hovered = match self.hovered {
            Some(Pick::Window(i)) => Some(i),
            _ => None,
        };
        let cards: Vec<(usize, Rect)> =
            self.stacking().into_iter().filter(|&i| self.windows[i].visible).map(|i| (i, self.drawn(i))).collect();
        if let Some(i) = top_card(&cards, hovered, self.px(HOVER_KEEP), x, y) {
            return Some(Pick::Window(i));
        }
        self.hit_icon(x, y)
    }

    /// The frontmost pinned icon facing the viewer at (x, y).
    fn hit_icon(&self, x: i32, y: i32) -> Option<Pick> {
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
        let content = content_area(w, h, s);
        if self.surfaces {
            self.place_on_sphere();
        } else {
            self.place_around_sphere(content);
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

    /// The windows' slots in a ring around the sphere (or rows), and the
    /// sphere's size making room for them.
    fn place_around_sphere(&mut self, content: RectF) {
        let s = self.scale;
        // The sphere makes room for the windows shown; `step` springs it there.
        let shown = self.windows.iter().filter(|c| c.visible).count();
        self.radius_to = crowded_radius(self.full_radius, self.full_icon, shown, s);

        // Windows go in a compact ring around the sphere, most recent first,
        // starting on the left; or in rows when there's no sphere or too many
        // for a ring.
        let visible: Vec<usize> = (0..self.windows.len()).filter(|&i| self.windows[i].visible).collect();
        let aspects = vec![CARD_ASPECT; visible.len()];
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
    }

    /// Windows' patches and pinned icons on the sphere (CURVED_SURFACES):
    /// where they glide to (`glide_homes`), and the sphere's size: big enough
    /// to carry the windows shown, or the pinned apps' own size without any.
    fn place_on_sphere(&mut self) {
        let visible: Vec<usize> = (0..self.windows.len()).filter(|&i| self.windows[i].visible).collect();
        self.radius_to = if visible.is_empty() { self.full_radius } else { self.max_radius };
        let r = self.radius_to.max(1.0);
        // An icon's half-width at the front of this sphere, hovered, with a
        // little room, in radians (a front point is drawn 4/3 its radius out).
        let pin_half = (self.icon_px(r) * ICON_HOVER / 2.0 + 6.0 * self.scale) / (r * 4.0 / 3.0);
        let pins = if self.sphere_visible() { self.icons.len() } else { 0 };
        let aspects: Vec<f32> = visible.iter().map(|&i| self.windows[i].aspect).collect();
        let placed = surface::layout(&aspects, pins, pin_half);
        for (&i, p) in visible.iter().zip(placed.windows) {
            self.windows[i].patch_to = p;
        }
        for (ic, home) in self.icons.iter_mut().zip(placed.pins) {
            ic.home_to = home;
        }
    }

    /// Puts icons and patches where they're gliding to, at once.
    fn settle_homes(&mut self) {
        for ic in &mut self.icons {
            ic.home = ic.home_to;
        }
        for c in &mut self.windows {
            c.patch = c.patch_to;
        }
    }

    /// Moves icons and patches on toward their new places for `dt` seconds
    /// (at once without Animation effects). True while any is still moving.
    fn glide_homes(&mut self, dt: f32) -> bool {
        let k = if self.motion { 1.0 - (-dt * HOME_GLIDE).exp() } else { 1.0 };
        let near = |a: Vec3, b: Vec3| (a[0] - b[0]).abs() + (a[1] - b[1]).abs() + (a[2] - b[2]).abs() < 1e-4;
        let mut moving = false;
        for ic in &mut self.icons {
            if near(ic.home, ic.home_to) || k >= 1.0 {
                ic.home = ic.home_to;
            } else {
                ic.home = surface::slerpish(ic.home, ic.home_to, k);
                moving = true;
            }
        }
        for c in &mut self.windows {
            let (a, b) = (c.patch, c.patch_to);
            if k >= 1.0 || near(a.home, b.home) && (a.half.0 - b.half.0).abs() + (a.half.1 - b.half.1).abs() < 1e-4 {
                c.patch = b;
                continue;
            }
            moving = true;
            let half = (a.half.0 + (b.half.0 - a.half.0) * k, a.half.1 + (b.half.1 - a.half.1) * k);
            c.patch = Patch { home: surface::slerpish(a.home, b.home, k), half };
        }
        moving
    }

    /// Where window `i` lies flat once peeled: in the middle of the sphere,
    /// as big as the zoom policy asks for what it shows, measured from its
    /// patch's size at the front of the sphere (its resting preview).
    fn flat(&self, i: usize) -> RectF {
        let c = &self.windows[i];
        let content = content_area(self.size.0, self.size.1, self.scale);
        let across = 2.0 * self.radius_to * 4.0 / 3.0;
        let rest = RectF { x: 0.0, y: 0.0, w: c.patch.half.0 * across, h: c.patch.half.1 * across };
        let grow = self.zoom.scale(c.content, rest, content);
        surface::flat_target(c.aspect, rest.h * grow, self.center, content)
    }

    /// Each shown window's patch this frame: on the sphere as it's turned and
    /// sized, peeled toward its flat place as far as it's focused, and cut
    /// into the cells its thumbnails show.
    fn shape_surfaces(&mut self) {
        let radius = self.sphere_radius() * (0.6 + 0.4 * self.fade);
        for i in 0..self.windows.len() {
            if !self.windows[i].visible {
                self.windows[i].cells.clear();
                continue;
            }
            let flat = self.flat(i);
            let c = &self.windows[i];
            let (cols, rows) = (surface::COLS, surface::ROWS);
            let rest = surface::grid(&c.patch, &self.rot, self.wrap, self.center, radius, cols, rows);
            let grid = surface::peel(&rest, flat, c.focus.pos.clamp(0.0, 1.0));
            let cells = surface::tiles(&grid, Rect::from(c.src), surface::MIN_FACING);
            let z = sphere::apply(&self.rot, c.patch.home)[2];
            let c = &mut self.windows[i];
            (c.rest, c.grid, c.cells, c.z) = (rest, grid, cells, z);
        }
    }

    /// What shows at (x, y) on the sphere as last drawn (CURVED_SURFACES),
    /// front to back as the layers stack: peeled previews, last raised first
    /// (their hosts are on top); then the live patches resting on the sphere
    /// (their hosts are over the sphere layer, and they don't overlap); then
    /// the sphere layer itself, pinned icons and minimized windows' plates,
    /// in the order it's painted. Exact: no margin, and nothing for a spot a
    /// patch has left. `skip` is left out, as if not there. Clicks and drags
    /// go by this; the hover adds its own patience (`advance`).
    fn pick_surface(&self, x: i32, y: i32, skip: Option<usize>) -> Option<Pick> {
        let shows = |i: usize| self.windows[i].visible && self.windows[i].live() && Some(i) != skip;
        let on = |i: usize| on_cells(&self.windows[i].cells, x, y, 0);
        if let Some(i) = self.raised.iter().rev().copied().find(|&i| shows(i) && on(i)) {
            return Some(Pick::Window(i));
        }
        if let Some(i) = (0..self.windows.len()).find(|&i| shows(i) && !self.raised.contains(&i) && on(i)) {
            return Some(Pick::Window(i));
        }
        self.sphere_items().into_iter().rev().map(|(_, p)| p).find(|&p| match p {
            Pick::Window(i) => Some(i) != skip && on(i),
            Pick::App(i) => {
                let ic = &self.icons[i];
                ic.matched && ic.z >= -0.1 && ic.shown >= 0.5 && self.icon_rect(i).contains(x as f32, y as f32)
            }
        })
    }

    /// What the sphere layer paints, back to front, with its depth: pinned
    /// icons (`Pick::App`) and minimized windows' plates (`Pick::Window`).
    fn sphere_items(&self) -> Vec<(f32, Pick)> {
        let mut items: Vec<(f32, Pick)> = (0..self.icons.len())
            .filter(|&i| self.icons[i].shown > 0.01)
            .map(|i| (self.icons[i].z, Pick::App(i)))
            .chain(self.painted_patches().into_iter().map(|i| (self.windows[i].z, Pick::Window(i))))
            .collect();
        items.sort_by(|a, b| a.0.total_cmp(&b.0));
        items
    }

    /// Whether (x, y) is on the way between the hovered window's patch and
    /// its peeled preview (within their convex hull), once it's peeling.
    fn held(&self, x: i32, y: i32) -> bool {
        let Some(Pick::Window(i)) = self.hover.active else { return false };
        let c = &self.windows[i];
        if !c.visible || c.focus.pos <= 0.0 {
            return false;
        }
        let f = self.flat(i);
        let mut pts = c.rest.outline();
        pts.extend([[f.x, f.y], [f.right(), f.y], [f.right(), f.bottom()], [f.x, f.bottom()]]);
        surface::in_hull(&surface::hull(&pts), x as f32, y as f32, HOVER_KEEP * self.scale)
    }

    /// Sends DWM each live patch's cells (CURVED_SURFACES) and moves their
    /// host windows, only where something changed. Once a peeled surface is
    /// flat, its one sharp thumbnail takes over from the cells, on the same
    /// pixels.
    fn push_surfaces(&mut self) {
        let opacity = (255.0 * self.fade).round() as u8;
        let mut moves: Vec<(HWND, Rect, bool)> = Vec::new();
        for i in 0..self.windows.len() {
            if self.windows[i].tiles.is_empty() {
                continue;
            }
            let flat = self.flat(i).to_rect();
            let c = &mut self.windows[i];
            let sharp = c.visible && c.focus_thumb != 0 && c.focus.pos >= FLAT_HANDOFF;
            let host = if c.visible && !sharp { surface::tiles_bounds(&c.cells) } else { None };
            if host != c.host_pushed {
                moves.push((c.host, host.or(c.host_pushed).unwrap_or_default(), host.is_some()));
                c.host_pushed = host;
            }
            let at = host.unwrap_or_default();
            for (k, t) in c.cells.iter().enumerate() {
                let shown = host.is_some() && t.shown;
                let dest = if shown { t.dest.offset(-at.left, -at.top) } else { Rect::default() };
                let p = (dest, opacity, shown);
                if c.tiles_pushed[k] != Some(p) {
                    set_thumb(c.tiles[k], dest, t.src.to_win(), opacity, shown);
                    c.tiles_pushed[k] = Some(p);
                    self.thumb_updates += 1;
                }
            }
            if c.focus_thumb != 0 {
                let p = (if sharp { flat } else { Rect::default() }, if sharp { opacity } else { 0 });
                if c.focus_pushed != Some(p) {
                    if c.focus_pushed.map(|q| q.0) != Some(p.0) {
                        moves.push((c.focus_host, flat, sharp));
                    }
                    set_thumb(c.focus_thumb, sized(flat), c.src, opacity, sharp);
                    c.focus_pushed = Some(p);
                    self.thumb_updates += 1;
                }
            }
        }
        move_hosts(self.origin, &moves);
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
        let aspects: Vec<Vec<f32>> = groups.iter().map(|g| vec![CARD_ASPECT; g.len()]).collect();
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
        let mut pt = POINT { x: 0, y: 0 };
        unsafe { GetCursorPos(&mut pt) };
        self.advance(dt, (pt.x - self.origin.0, pt.y - self.origin.1), now);

        self.sync_focus_thumbs(layers);
        if self.surfaces {
            self.push_surfaces();
        } else {
            self.push_thumbs();
        }
        self.render_sphere(layers.sphere);
        self.invalidate_moving(layers);
        self.frames += 1;
        self.busy += now.elapsed().as_secs_f32();
        let alpha = ((BACKDROP_ALPHA * self.fade).round() as u8, (255.0 * self.fade).round() as u8);
        if self.alpha_shown != Some(alpha) {
            self.alpha_shown = Some(alpha);
            unsafe {
                SetLayeredWindowAttributes(layers.backdrop, 0, alpha.0, LWA_ALPHA);
                for h in [layers.windows, layers.focus, layers.chrome] {
                    SetLayeredWindowAttributes(h, KEY, alpha.1, LWA_COLORKEY | LWA_ALPHA);
                }
            }
        }
    }

    /// Moves everything on by `dt` seconds with the cursor at (mx, my) in
    /// monitor coordinates, at `now`: no drawing and no calls to Windows.
    fn advance(&mut self, dt: f32, (mx, my): (i32, i32), now: Instant) {
        let opened_ms = now.duration_since(self.opened).as_secs_f32() * 1000.0;
        self.fade = crate::geom::ease_out_cubic(crate::geom::clamp01(opened_ms / FADE_MS));

        // The sphere: drift toward the idle spin, or stop under the cursor, or
        // turn the search match to the front.
        let dragging = self.press.as_ref().is_some_and(|p| p.dragging);
        self.radius.step(self.radius_to, dt, RADIUS_FREQ, 1.0);
        self.radius.settle(self.radius_to, 0.05);
        self.radius.pos = self.radius.pos.min(self.max_radius);
        let show_sphere = self.sphere_visible();
        if !dragging {
            // A hidden sphere stops too, so it isn't redrawn turning out of sight,
            // and one carrying windows (see `carrying`).
            let held = matches!(self.hovered, Some(Pick::App(_)));
            let still = held || self.carrying() || !self.query.is_empty() || !self.globe_visible();
            let target = if still { (0.0, 0.0) } else { (AUTO_SPIN * self.radius.pos, 0.0) };
            let k = 1.0 - (-dt * SPIN_EASE).exp();
            self.spin = (self.spin.0 + (target.0 - self.spin.0) * k, self.spin.1 + (target.1 - self.spin.1) * k);
            if target == (0.0, 0.0) && self.spin.0.hypot(self.spin.1) < 0.5 {
                // Stopped for good, so a still sphere needn't be redrawn.
                self.spin = (0.0, 0.0);
            }
            self.rot = sphere::drag(&self.rot, self.spin.0 * dt, self.spin.1 * dt, self.radius.pos);
            let front = match self.selected().filter(|_| !self.query.is_empty()) {
                Some(Pick::App(i)) => Some(self.icons[i].home),
                Some(Pick::Window(i)) if self.surfaces => Some(self.windows[i].patch.home),
                _ => None,
            };
            if let Some(home) = front {
                let p = sphere::apply(&self.rot, home);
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
        self.gliding = self.glide_homes(dt);
        // The sphere recedes behind a grown window, following its focus, so
        // the two move as one. Set before placing the icons, which both the
        // picture and the hit tests use. Without Animation effects it stays.
        let focus = self.windows.iter().filter(|c| c.visible).map(|c| c.focus.pos.clamp(0.0, 1.0)).fold(0.0, f32::max);
        self.recede = if self.motion { 1.0 - SPHERE_RECEDE * focus } else { 1.0 };
        self.place_icons();

        // Windows spring toward their slots.
        for c in &mut self.windows {
            c.motion.step(c.slot, dt, GLIDE_FREQ, GLIDE_DAMP);
        }

        // Hover follows whatever is under the cursor now, since things move.
        if !dragging && self.surfaces {
            // A preview folding back past a still cursor doesn't take it back,
            // even once it's home: only once the cursor moves. Otherwise
            // anything its leaving uncovered could trade the hover with it
            // for as long as the cursor rests there.
            if self.lost.is_some_and(|(_, at)| (mx - at.0).abs().max((my - at.1).abs()) > self.px(HOVER_KEEP)) {
                self.lost = None;
            }
            // What shows under the cursor; where nothing does, the hovered
            // window keeps the hover HOVER_KEEP past its edge. Passing over
            // something else on the way to a peeled preview takes the hover
            // only after RETARGET_DWELL (`held`).
            let keep = match self.hovered {
                Some(Pick::Window(i)) if self.windows[i].visible && on_cells(&self.windows[i].cells, mx, my, self.px(HOVER_KEEP)) => self.hovered,
                _ => None,
            };
            let under = self.pick_surface(mx, my, self.lost.map(|l| l.0)).or(keep);
            let before = self.hovered;
            self.hovered = self.hover.update(under, self.held(mx, my), opened_ms / 1000.0);
            if let Some(Pick::Window(k)) = before
                && self.hovered != before
                && self.windows[k].focus.pos > 0.0
            {
                self.lost = Some((k, (mx, my)));
            }
        } else if !dragging {
            self.hovered = self.hit(mx, my);
        }
        if !dragging {
            if self.hovered != self.hover_seen.0 {
                self.hover_seen = (self.hovered, now);
            }
        }

        // The hovered live preview grows once the cursor rests on it; the rest
        // shrink back to their own spots, which never moved. An interrupted
        // spring turns around from where it is, at the speed it had. Without
        // Animation effects the preview is just there, full size, after the
        // same rest, and just gone when the cursor leaves.
        let rested = now.duration_since(self.hover_seen.1).as_secs_f32() >= FOCUS_DELAY;
        for (i, c) in self.windows.iter_mut().enumerate() {
            let grow = rested && c.visible && c.live() && self.hovered == Some(Pick::Window(i));
            let to = if grow { 1.0 } else { 0.0 };
            if !c.visible {
                c.focus = Spring::new(0.0);
            } else if !self.motion {
                c.focus = Spring::new(to);
            } else {
                c.focus.step(to, dt, FOCUS_FREQ, FOCUS_DAMP);
                c.focus.settle(to, 0.002);
            }
        }

        // The stacking the hit tests read: a card back at its spot leaves the
        // front, and the hovered card goes on top once it starts growing,
        // as `sync_focus_thumbs` stacks their hosts.
        let windows = &self.windows;
        self.raised.retain(|&i| windows[i].visible && windows[i].live() && windows[i].focus.pos > 0.0);
        if let Some(Pick::Window(i)) = self.hovered {
            let c = &self.windows[i];
            if c.visible && c.live() && c.focus.pos > 0.0 && self.raised.last() != Some(&i) {
                self.raised.retain(|&k| k != i);
                self.raised.push(i);
            }
        }
        if self.surfaces {
            self.shape_surfaces();
        }
    }

    /// Where each icon is this frame: turned with the sphere, in perspective,
    /// and drawn ICON_SCALE times the size the spacing is worked out for.
    fn place_icons(&mut self) {
        let radius = self.sphere_radius() * (0.6 + 0.4 * self.fade);
        let icon_px = self.icon_px(self.radius.pos) * self.recede;
        for ic in &mut self.icons {
            let p = sphere::apply(&self.rot, ic.home);
            let (ox, oy, f) = sphere::project(p, radius);
            (ic.x, ic.y, ic.size, ic.z) = (self.center.0 + ox, self.center.1 + oy, icon_px * f / 1.34, p[2]);
        }
    }

    /// Gives each grown card a thumbnail in a preview window in front of the
    /// sphere, and takes it away once the card is back at its spot. The hosts
    /// are stacked as `raised` says: the last raised on top, so it shows over
    /// any still shrinking, and the hit tests agree. If DWM refuses, the card
    /// grows behind the sphere instead.
    fn sync_focus_thumbs(&mut self, layers: Layers) {
        for (i, c) in self.windows.iter_mut().enumerate() {
            let wanted = c.visible && c.live() && c.focus.pos > 0.0;
            if !wanted && c.focus_thumb != 0 {
                unsafe {
                    DwmUnregisterThumbnail(c.focus_thumb);
                    ShowWindow(c.focus_host, SW_HIDE);
                }
                c.focus_thumb = 0;
                (c.pushed, c.focus_pushed) = (None, None);
                if self.focus_top == Some(i) {
                    self.focus_top = None;
                }
            }
        }
        let Some(&growing) = self.raised.last() else { return };
        if self.focus_top == Some(growing) {
            return;
        }
        if self.focus_top.is_none() && self.windows[growing].focus_thumb != 0 {
            // The top one went back to its spot; the next is already on top.
            self.focus_top = Some(growing);
            return;
        }
        let c = &mut self.windows[growing];
        unsafe {
            if !c.tiles.is_empty() {
                // Its patch's thumbnails peel in front of the others, under the
                // sharp flat thumbnail they hand over to.
                SetWindowPos(c.host, layers.chrome, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
            }
            if c.focus_thumb != 0 {
                DwmUnregisterThumbnail(c.focus_thumb);
            }
            if c.focus_host.is_null() {
                c.focus_host = preview_host(layers.focus);
            }
            SetWindowPos(c.focus_host, layers.chrome, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
            let mut thumb = 0isize;
            if DwmRegisterThumbnail(c.focus_host, c.hwnd, &mut thumb) != 0 {
                log!("launcher: no focus thumbnail for \"{}\"; it grows behind the sphere", c.title);
                thumb = 0;
            }
            c.focus_thumb = thumb;
        }
        (c.pushed, c.focus_pushed) = (None, None);
        // Also set when registering failed, so it isn't retried every frame.
        self.focus_top = Some(growing);
    }

    /// Moves the preview windows and sends DWM the thumbnails' sizes and
    /// opacity, only where something changed. A card with a focus thumbnail
    /// hides its ring one.
    fn push_thumbs(&mut self) {
        let opacity = (255.0 * self.fade).round() as u8;
        let mut moves: Vec<(HWND, Rect, bool)> = Vec::new();
        for i in 0..self.windows.len() {
            if self.windows[i].thumb == 0 {
                continue;
            }
            let dest = self.preview(i);
            let c = &mut self.windows[i];
            let shown = c.visible && c.focus_thumb == 0;
            let base = (if shown { dest } else { Rect::default() }, opacity, shown);
            if c.pushed != Some(base) {
                if c.pushed.map(|p| (p.0, p.2)) != Some((base.0, base.2)) {
                    moves.push((c.host, dest, shown));
                }
                set_thumb(c.thumb, sized(dest), c.src, opacity, shown);
                c.pushed = Some(base);
                self.thumb_updates += 1;
            }
            if c.focus_thumb != 0 && c.focus_pushed != Some((dest, opacity)) {
                if c.focus_pushed.map(|p| p.0) != Some(dest) {
                    moves.push((c.focus_host, dest, true));
                }
                set_thumb(c.focus_thumb, sized(dest), c.src, opacity, true);
                c.focus_pushed = Some((dest, opacity));
                self.thumb_updates += 1;
            }
        }
        move_hosts(self.origin, &moves);
    }

    /// Draws the sphere's icons back to front and hands the pixels to DWM,
    /// unless the picture would be the same as the one already showing.
    fn render_sphere(&mut self, hwnd: HWND) {
        let frame = SphereFrame {
            rot: self.rot,
            radius: self.sphere_radius(),
            hovered: match self.hovered {
                Some(Pick::App(i)) => Some(i),
                _ => None,
            },
            shown: self.icons.iter().map(|ic| (ic.shown * 255.0).round() as u8).collect(),
            fade: (255.0 * self.fade).round() as u8,
            here: if self.icons.iter().any(|ic| ic.here) { (255.0 * self.here_t()).round() as u8 } else { 255 },
            moving: self.gliding,
            patches: self.painted_patches().iter().map(|&i| self.windows[i].grid.bounds().to_rect()).collect(),
        };
        if self.sphere_shown.as_ref().is_some_and(|f| f.same(&frame)) {
            return;
        }
        self.sphere_shown = Some(frame);
        self.sphere_frames += 1;
        for i in self.painted_patches() {
            if self.windows[i].pic.is_none() {
                self.windows[i].pic = Some(Rc::new(self.patch_pic(i)));
            }
        }
        let fade = self.fade;
        let Some(mut surface) = self.surface.take() else { return };
        let (w, h) = (surface.w, surface.h);
        let canvas = surface.pixels();
        canvas.fill(0);
        self.paint_sphere(canvas, w, h);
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
        self.surface = Some(surface);
    }

    /// Minimized windows' patches drawn on the sphere's own bitmap
    /// (CURVED_SURFACES): shown, and at least partly facing the viewer.
    fn painted_patches(&self) -> Vec<usize> {
        if !self.surfaces {
            return Vec::new();
        }
        (0..self.windows.len())
            .filter(|&i| {
                let c = &self.windows[i];
                c.visible && !c.live() && c.cells.iter().any(|t| t.shown)
            })
            .collect()
    }

    /// The glass plate with its app's icon that a minimized window shows on
    /// its patch, made once.
    fn patch_pic(&self, i: usize) -> Pyramid {
        let c = &self.windows[i];
        let side = 192usize;
        let (w, h) = if c.aspect >= 1.0 { (side, (side as f32 / c.aspect) as usize) } else { ((side as f32 * c.aspect) as usize, side) };
        let style = glass::Style {
            scale: side as f32 / 128.0,
            accent: accent_rgb(self.accent),
            under: None,
            running: 0,
            hot: false,
            dim: true,
        };
        let radius = CARD_RADIUS * w.min(h) as f32;
        Pyramid::new(glass::tile_rounded(w.max(8), h.max(8), c.icon.as_ref(), &style, radius))
    }

    /// Draws the sphere's icons, and minimized windows' patches, back to
    /// front onto `canvas` (the sphere layer's bitmap, `sphere_box`).
    fn paint_sphere(&self, canvas: &mut [u8], w: usize, h: usize) {
        let (bx, by) = (self.sphere_box.left as f32, self.sphere_box.top as f32);
        let items = self.sphere_items();
        let hovered = match self.hovered {
            Some(Pick::App(i)) => Some(i),
            _ => None,
        };
        let accent = accent_rgb(self.accent);
        let (scale, here_t) = (self.scale, self.here_t());
        for (z, item) in items {
            let depth = (z + 1.0) / 2.0;
            let brightness = 0.55 + 0.45 * depth;
            match item {
                Pick::App(i) => {
                    let (ic, r) = (&self.icons[i], self.icon_rect(i));
                    let opacity = (0.30 + 0.70 * depth) * ic.shown;
                    if ic.here {
                        glass::draw_here(canvas, w, h, r.x - bx, r.y - by, r.w, accent, here_t, opacity, brightness);
                    }
                    glass::draw(canvas, w, h, &ic.mips, r.x - bx, r.y - by, r.w, opacity, brightness);
                    if hovered == Some(i) {
                        glass::draw_ring(canvas, w, h, r.x - bx, r.y - by, r.w, scale, accent);
                    }
                }
                Pick::Window(i) => {
                    let c = &self.windows[i];
                    let Some(pic) = c.pic.as_ref() else { continue };
                    let mut g = c.grid.clone();
                    for p in &mut g.pts {
                        (p[0], p[1]) = (p[0] - bx, p[1] - by);
                    }
                    let opacity = 0.30 + 0.70 * depth;
                    surface_raster::draw_mesh(canvas, w, h, pic, &g, surface::MIN_FACING, opacity, brightness);
                }
            }
        }
    }

    /// Repaints what moved since last frame: minimized windows' tiles on the
    /// windows layer, and the hover ring and tooltip on the chrome layer.
    fn invalidate_moving(&mut self, layers: Layers) {
        let pad = self.px(10.0);
        // On the sphere, windows have no glass card on the windows layer.
        let tiles: Vec<Rect> = (0..self.windows.len())
            .filter(|&i| self.windows[i].visible && !self.surfaces)
            .map(|i| inflate(self.spot(i).to_rect(), pad, pad))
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
            Pick::Window(i) if self.surfaces => self.windows[i].grid.bounds().to_rect(),
            Pick::Window(i) => self.drawn(i),
            Pick::App(i) => self.icon_rect(i).to_rect(),
        }
    }

    unsafe fn paint_windows(&self, hdc: HDC) {
        unsafe {
            self.paint_search(hdc);
            for (i, c) in self.windows.iter().enumerate() {
                if c.visible && !self.surfaces {
                    self.paint_tile(hdc, i, self.spot(i).to_rect());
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
    /// Card `i`'s glass at `r`: the plate the live preview sits on, or for a
    /// minimized window the plate with its app's icon. Made once at the card's
    /// slot size, and stretched while the card springs there.
    unsafe fn paint_tile(&self, hdc: HDC, i: usize, r: Rect) {
        let c = &self.windows[i];
        let slot = c.slot.to_rect();
        let (w, h) = (slot.width().max(1), slot.height().max(1));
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
            let radius = card_radius(c.slot);
            let icon = if c.thumb == 0 { c.icon.as_ref() } else { None };
            let mut px = glass::tile_rounded(w as usize, h as usize, icon, &style, radius);
            glass::cut_corners(&mut px, radius, [0xFF, 0x00, 0xFF]);
            px
        });
        unsafe {
            if (r.width(), r.height()) == (w, h) {
                blit(hdc, r.left, r.top, w, h, &px.data);
            } else {
                stretch(hdc, r, w, h, &px.data);
            }
        }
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
            if let (Pick::Window(i), true) = (pick, self.surfaces) {
                self.paint_surface_ring(hdc, i);
            } else if let Pick::Window(i) = pick {
                // A ring, and a softer second ring outside it as a glow, with
                // the card's corners, or the grown preview's.
                let ring = self.px(2.0).max(2);
                let f = self.windows[i].focus.pos.clamp(0.0, 1.0);
                let radius = card_radius(self.spot(i)) * (1.0 - f) + PREVIEW_RADIUS * self.scale * f;
                let (outer, inner) = (self.px(3.0) + ring, ring);
                let rad = |grow: i32| (radius + grow as f32).round() as i32;
                round_frame(hdc, inflate(r, outer, outer), ring, rad(outer), dim(self.accent));
                round_frame(hdc, inflate(r, inner, inner), ring, rad(inner), self.accent);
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
            // Inside the bottom of a preview grown too big for either, so it
            // never covers the search line.
            let below = r.bottom + self.px(8.0);
            let limit = self.bar.first().map_or(self.size.1, |b| b.1.top);
            let above = r.top - self.px(8.0) - bh;
            let top = if below + bh <= limit {
                below
            } else if above >= self.search.bottom + self.px(4.0) {
                above
            } else {
                r.bottom - self.px(12.0) - bh
            };
            let left = ((r.left + r.right) / 2 - bw / 2).clamp(self.px(8.0), self.size.0 - bw - self.px(8.0));
            let tip = Rect { left, top, right: left + bw, bottom: top + bh };
            round_fill(hdc, tip, self.px(6.0), TIP_BG);
            let line = |y: i32, h: i32| Rect { left: tip.left + pad, top: y, right: tip.right - pad, bottom: y + h };
            text(hdc, self.fonts.title, TEXT, title, line(tip.top + pad, th), DT_LEFT);
            text(hdc, self.fonts.small, TEXT_DIM, subtitle, line(tip.top + pad + th, sh), DT_LEFT);
        }
    }

    /// The hover ring round window `i` on the sphere: its patch's outline as
    /// drawn, bent and peeling, with a softer line under it as a glow; once
    /// it lies flat, the rounded frame of the sharp preview.
    unsafe fn paint_surface_ring(&self, hdc: HDC, i: usize) {
        let c = &self.windows[i];
        let ring = self.px(2.0).max(2);
        unsafe {
            if c.focus.pos >= FLAT_HANDOFF && c.focus_thumb != 0 {
                let r = self.flat(i).to_rect();
                let (outer, inner) = (self.px(3.0) + ring, ring);
                let rad = |grow: i32| (PREVIEW_RADIUS * self.scale + grow as f32).round() as i32;
                round_frame(hdc, inflate(r, outer, outer), ring, rad(outer), dim(self.accent));
                round_frame(hdc, inflate(r, inner, inner), ring, rad(inner), self.accent);
                return;
            }
            let mut pts: Vec<POINT> =
                c.grid.outline().iter().map(|p| POINT { x: p[0].round() as i32, y: p[1].round() as i32 }).collect();
            if let Some(&first) = pts.first() {
                pts.push(first);
            }
            for (width, color) in [(ring * 3, dim(self.accent)), (ring, self.accent)] {
                let pen = CreatePen(PS_SOLID, width, color);
                let old = SelectObject(hdc, pen);
                Polyline(hdc, pts.as_ptr(), pts.len() as i32);
                SelectObject(hdc, old);
                DeleteObject(pen);
            }
        }
    }
}

/// A host window over the focus layer for a window's patch, with one DWM
/// thumbnail per cell of its grid. No thumbnails (and no host) if DWM
/// refuses any: the window then shows its app's glass tile instead.
fn surface_tiles(owner: HWND, hwnd: HWND) -> (HWND, Vec<isize>) {
    let host = preview_host(owner);
    unsafe {
        // The patch inside is bent: Windows mustn't round its corners.
        let square = DWMWCP_DONOTROUND as u32;
        DwmSetWindowAttribute(host, DWMWA_WINDOW_CORNER_PREFERENCE as u32, &square as *const u32 as *const c_void, 4);
        let mut tiles = Vec::with_capacity(surface::COLS * surface::ROWS);
        for _ in 0..surface::COLS * surface::ROWS {
            let mut t = 0isize;
            if DwmRegisterThumbnail(host, hwnd, &mut t) != 0 {
                for t in tiles {
                    DwmUnregisterThumbnail(t);
                }
                DestroyWindow(host);
                return (null_mut(), Vec::new());
            }
            tiles.push(t);
        }
        (host, tiles)
    }
}

/// Whether (x, y) is on one of `cells` that shows, or within `pad` of one.
fn on_cells(cells: &[Tile], x: i32, y: i32, pad: i32) -> bool {
    cells.iter().any(|t| t.shown && contains(&inflate(t.dest, pad, pad), x, y))
}

/// Moves (and shows or hides) preview host windows to rectangles in monitor
/// coordinates, all in one batch so they move in the same frame.
fn move_hosts((ox, oy): (i32, i32), moves: &[(HWND, Rect, bool)]) {
    if moves.is_empty() {
        return;
    }
    unsafe {
        let mut batch = BeginDeferWindowPos(moves.len() as i32);
        for &(h, r, shown) in moves {
            if batch.is_null() {
                break;
            }
            let show = if shown { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
            let flags = SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER | show;
            batch = DeferWindowPos(batch, h, null_mut(), ox + r.left, oy + r.top, r.width().max(1), r.height().max(1), flags);
        }
        if !batch.is_null() {
            EndDeferWindowPos(batch);
        }
    }
}

fn set_thumb(thumb: isize, dest: Rect, src: RECT, opacity: u8, visible: bool) {
    let props = DWM_THUMBNAIL_PROPERTIES {
        dwFlags: DWM_TNP_RECTDESTINATION
            | DWM_TNP_RECTSOURCE
            | DWM_TNP_OPACITY
            | DWM_TNP_VISIBLE
            | DWM_TNP_SOURCECLIENTAREAONLY,
        rcDestination: dest.to_win(),
        rcSource: src,
        opacity,
        fVisible: visible as _,
        fSourceClientAreaOnly: 0,
    };
    unsafe { DwmUpdateThumbnailProperties(thumb, &props) };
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

const PREVIEW_CLASS: &str = "StackFanLauncherPreview";

/// A card's corner radius for its rectangle.
fn card_radius(r: RectF) -> f32 {
    CARD_RADIUS * r.w.min(r.h)
}

/// The biggest rectangle of `aspect` centered in `r`.
fn fit(aspect: f32, r: RectF) -> RectF {
    let (w, h) = if aspect > r.w / r.h.max(1.0) { (r.w, r.w / aspect) } else { (r.h * aspect, r.h) };
    RectF { x: r.x + (r.w - w) / 2.0, y: r.y + (r.h - h) / 2.0, w, h }
}

/// A rectangle's size at the origin: a thumbnail's place in its own window.
fn sized(r: Rect) -> Rect {
    Rect { left: 0, top: 0, right: r.width().max(1), bottom: r.height().max(1) }
}

/// A small window that only shows a DWM thumbnail, with corners Windows
/// rounds and no border. It has no surface of its own (so moving and resizing
/// it is cheap: about 2 ms a frame for 20, against 7 ms for ordinary or
/// layered windows) and lets the mouse through to the backdrop.
fn preview_host(owner: HWND) -> HWND {
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            wide(PREVIEW_CLASS).as_ptr(),
            null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            owner,
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        let round = DWMWCP_ROUND as u32;
        DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE as u32, &round as *const u32 as *const c_void, 4);
        let none: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
        DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR as u32, &none as *const u32 as *const c_void, 4);
        hwnd
    }
}

unsafe extern "system" fn preview_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCHITTEST {
        return HTTRANSPARENT as LRESULT;
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Draws opaque top-down BGRA pixels of `w` x `h` stretched to `r`, pixel
/// for pixel (no blending, so the color key stays exact).
unsafe fn stretch(hdc: HDC, r: Rect, w: i32, h: i32, px: &[u8]) {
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
        let old = SetStretchBltMode(hdc, COLORONCOLOR);
        StretchDIBits(
            hdc,
            r.left,
            r.top,
            r.width(),
            r.height(),
            0,
            0,
            w,
            h,
            px.as_ptr() as *const c_void,
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
        SetStretchBltMode(hdc, old as _);
    }
}

/// A rounded outline `width` thick just inside `r`.
unsafe fn round_frame(hdc: HDC, r: Rect, width: i32, radius: i32, color: COLORREF) {
    unsafe {
        let pen = CreatePen(PS_SOLID, width, color);
        let old_pen = SelectObject(hdc, pen);
        let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
        let half = width / 2;
        let d = 2 * (radius - half).max(0);
        RoundRect(hdc, r.left + half, r.top + half, r.right - half + 1, r.bottom - half + 1, d, d);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        DeleteObject(pen);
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
    Focus,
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
                        // Only the color key: its thumbnails are drawn by DWM.
                        Layer::Focus => {}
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

/// The windows, sphere, focus and chrome layers: click-through, painted on demand.
unsafe extern "system" fn layer_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        // The sphere layer is drawn with UpdateLayeredWindow and never paints.
        WM_PAINT if LAYERS.get().is_some_and(|l| hwnd != l.sphere) => {
            let layer = match LAYERS.get() {
                Some(l) if hwnd == l.chrome => Layer::Chrome,
                Some(l) if hwnd == l.focus => Layer::Focus,
                _ => Layer::Windows,
            };
            unsafe { paint(hwnd, layer) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Offscreen evidence for the window surfaces: renders, measurements and
/// benchmarks, run by hand (`cargo test --release surface_ -- --ignored`).
#[cfg(test)]
#[path = "surface_evidence.rs"]
mod evidence;

#[cfg(test)]
mod tests {
    use super::*;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect { left, top, right, bottom }
    }

    #[test]
    fn a_covered_neighbor_is_reached_only_where_it_shows() {
        // Card 1 grew over all of card 0 and is in front: front to back.
        let cards = [(1, r(-50, 0, 400, 300)), (0, r(0, 0, 100, 100))];
        assert_eq!(top_card(&cards, Some(1), 6, 75, 50), Some(1), "card 0's spot is covered");
        // Partly covered: the part that peeks out is card 0's.
        let cards = [(1, r(50, 0, 400, 300)), (0, r(0, 0, 100, 100))];
        assert_eq!(top_card(&cards, Some(1), 6, 25, 50), Some(0), "where it shows");
        assert_eq!(top_card(&cards, Some(1), 6, 75, 50), Some(1), "where it's covered");
    }

    #[test]
    fn shrinking_card_stays_in_front_until_it_is_back() {
        let cards = [(1, r(50, 0, 300, 200)), (0, r(0, 0, 100, 100))];
        assert_eq!(top_card(&cards, None, 6, 75, 50), Some(1));
        assert_eq!(top_card(&cards, Some(0), 6, 75, 50), Some(1), "even over the hovered card");
    }

    #[test]
    fn the_last_raised_preview_is_on_top() {
        let cards = [(1, r(100, 100, 400, 400)), (0, r(0, 0, 300, 300))];
        assert_eq!(top_card(&cards, Some(1), 6, 150, 150), Some(1));
        assert_eq!(top_card(&cards, Some(0), 6, 150, 150), Some(1));
        assert_eq!(top_card(&cards, Some(1), 6, 50, 50), Some(0));
    }

    #[test]
    fn hover_is_kept_a_little_past_the_edge() {
        let cards = [(0, r(0, 0, 100, 100)), (1, r(200, 0, 300, 100))];
        assert_eq!(top_card(&cards, Some(0), 6, 104, 50), Some(0));
        assert_eq!(top_card(&cards, None, 6, 104, 50), None);
        assert_eq!(top_card(&cards, Some(0), 6, 196, 50), None, "the margin is only for the hovered card");
        let cards = [(1, r(103, 0, 300, 100)), (0, r(0, 0, 100, 100))];
        assert_eq!(top_card(&cards, Some(0), 6, 104, 50), Some(1), "not over a card that shows there");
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
            |rot: Mat3, fade: u8| SphereFrame { rot, radius: 300.0, hovered: None, shown: vec![255, 31], fade, here: 255, ..Default::default() };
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
                ..Default::default()
            };
        assert!(frame(300.0).same(&frame(300.1)));
        assert!(!frame(300.0).same(&frame(299.0)));
    }

    #[test]
    fn a_hidden_sphere_is_not_redrawn() {
        let turned = sphere::drag(&sphere::IDENTITY, 40.0, 10.0, 300.0);
        let blank =
            |rot: Mat3, radius: f32, fade: u8| SphereFrame { rot, radius, hovered: None, shown: vec![0; 2], fade, here: 255, ..Default::default() };
        assert!(blank(sphere::IDENTITY, 300.0, 255).same(&blank(turned, 240.0, 200)));
        let showing =
            SphereFrame { rot: sphere::IDENTITY, radius: 300.0, hovered: None, shown: vec![0, 1], fade: 255, here: 255, ..Default::default() };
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
    fn launcher_on(monitor: (i32, i32), scale: f32, pins: usize, windows: usize) -> Launcher {
        build(monitor, scale, pins, windows, false)
    }

    /// The same with the windows on the sphere (CURVED_SURFACES).
    pub(super) fn surface_launcher(monitor: (i32, i32), scale: f32, pins: usize, windows: usize) -> Launcher {
        build(monitor, scale, pins, windows, true)
    }

    fn build((w, h): (i32, i32), scale: f32, pins: usize, windows: usize, surfaces: bool) -> Launcher {
        let content = content_area(w, h, scale);
        let (radius, icon_base) = sphere_geometry(content, pins, scale);
        let max_radius = if surfaces { surface_radius(content, radius, icon_base * ICON_SCALE, scale) } else { radius };
        let mips = Rc::new(Mips::new(Pixels { w: 8, h: 8, data: vec![0; 256] }));
        let now = Instant::now();
        let cards = (0..windows)
            .map(|n| {
                let home = RectF { x: 100.0, y: 100.0, w: 10.0, h: 10.0 };
                WinCard {
                    hwnd: null_mut(),
                    thumb: 0,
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
                    content: Content::Unknown,
                    focus_thumb: 0,
                    host: null_mut(),
                    focus_host: null_mut(),
                    pushed: None,
                    focus_pushed: None,
                    patch_to: Patch::default(),
                    patch: Patch::default(),
                    tiles: Vec::new(),
                    tiles_pushed: Vec::new(),
                    host_pushed: None,
                    rest: Grid::default(),
                    grid: Grid::default(),
                    cells: Vec::new(),
                    z: 0.0,
                    pic: None,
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
                home_to: home,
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
        let half = sphere_half(max_radius, icon_base * ICON_SCALE, scale).ceil() as i32;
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
            zoom: zoom::Policy::default(),
            recede: 1.0,
            raised: Vec::new(),
            surfaces,
            hover: surface::Hover::new(),
            max_radius,
            gliding: false,
            wrap: surface::WRAP,
            lost: None,
        };
        l.relayout();
        l.radius = Spring::new(l.radius_to);
        l.settle_homes();
        l.place_icons();
        if surfaces {
            l.shape_surfaces();
        }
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
            |here: u8| SphereFrame { rot: sphere::IDENTITY, radius: 300.0, hovered: None, shown: vec![255], fade: 255, here, ..Default::default() };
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

    #[test]
    fn window_cards_share_one_shape_and_fit_their_window_whole() {
        // Distance from a point to a rounded rect, negative inside.
        let sd = |px: f32, py: f32, r: RectF, rad: f32| {
            let (hx, hy) = (r.w / 2.0 - rad, r.h / 2.0 - rad);
            let (dx, dy) = ((px - r.x - r.w / 2.0).abs() - hx, (py - r.y - r.h / 2.0).abs() - hy);
            dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - rad
        };
        let aspects = [0.73, 0.85, 1.7, 1.68, 2.4, 0.5];
        for ((w, h), scale, n) in [((2560, 1440), 1.0, 9), ((1440, 2560), 1.5, 14), ((3440, 1440), 1.0, 24), ((1920, 1080), 1.25, 5)] {
            let mut l = launcher_on((w, h), scale, 40, n);
            for (i, c) in l.windows.iter_mut().enumerate() {
                c.aspect = aspects[i % aspects.len()];
            }
            l.relayout();
            for c in &mut l.windows {
                c.motion = SpringRect::new(c.slot);
            }
            for i in 0..l.windows.len() {
                let what = format!("{w}x{h}@{scale} card {i}");
                let card = l.spot(i);
                assert!((card.w / card.h - CARD_ASPECT).abs() < 0.02, "{what}: {}x{}", card.w, card.h);
                let inner = l.inner(i);
                assert!((inner.w / inner.h - l.windows[i].aspect).abs() < 0.01, "{what}: the whole window, unstretched");
                // The preview's rounded outline stays inside the card's.
                let (rad, pr) = (card_radius(card), PREVIEW_RADIUS * scale);
                for k in 0..=16 {
                    let a = k as f32 / 16.0 * std::f32::consts::FRAC_PI_2;
                    for (sx, sy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                        let (cx, cy) = (inner.x + inner.w / 2.0 + sx * (inner.w / 2.0 - pr), inner.y + inner.h / 2.0 + sy * (inner.h / 2.0 - pr));
                        let (px, py) = (cx + sx * pr * a.cos(), cy + sy * pr * a.sin());
                        assert!(sd(px, py, card, rad) <= 0.01, "{what}: preview corner pokes out at ({px}, {py})");
                    }
                }
                // It grows from there, still whole.
                let grown = l.grown(i);
                assert!((grown.w / grown.h - l.windows[i].aspect).abs() < 0.01, "{what}: grown");
                assert!(grown.h >= inner.h, "{what}: grows");
            }
        }
    }

    #[test]
    fn fit_centers_the_biggest_rect_of_an_aspect() {
        let r = RectF { x: 10.0, y: 20.0, w: 120.0, h: 100.0 };
        let wide = fit(2.0, r);
        assert_eq!((wide.x, wide.w, wide.h), (10.0, 120.0, 60.0));
        assert_eq!(wide.y, 40.0);
        let tall = fit(0.5, r);
        assert_eq!((tall.y, tall.w, tall.h), (20.0, 50.0, 100.0));
        assert_eq!(tall.x, 45.0);
    }

    // Focus zoom.

    /// A launcher whose `n` windows have live previews (a stand-in thumbnail
    /// id, never sent to DWM) of the given aspects, resting in their slots,
    /// opened long enough ago to be faded in.
    fn zoom_launcher(monitor: (i32, i32), scale: f32, n: usize, aspects: &[f32]) -> Launcher {
        let mut l = launcher_on(monitor, scale, 24, n);
        for (i, c) in l.windows.iter_mut().enumerate() {
            c.aspect = aspects[i % aspects.len()];
            c.thumb = 1;
        }
        l.relayout();
        for c in &mut l.windows {
            c.motion = SpringRect::new(c.slot);
        }
        l.opened = Instant::now() - std::time::Duration::from_secs(2);
        l
    }

    /// Runs `l` for `secs` at 120 frames a second with the cursor at `at`,
    /// calling `each` after every frame.
    fn run(l: &mut Launcher, t: &mut Instant, at: (i32, i32), secs: f32, mut each: impl FnMut(&Launcher)) {
        let dt = 1.0 / 120.0;
        for _ in 0..(secs / dt).round() as usize {
            *t += std::time::Duration::from_secs_f32(dt);
            l.advance(dt, at, *t);
            each(l);
        }
    }

    fn center_of(r: RectF) -> (i32, i32) {
        ((r.x + r.w / 2.0) as i32, (r.y + r.h / 2.0) as i32)
    }

    /// Every window grows as big as the policy asks: 60% of the usable area
    /// or twice its resting preview, whichever is bigger, capped only at the
    /// biggest whole fit between the search line and the filter bar. Wide,
    /// portrait and ultrawide monitors at 100-200% DPI, windows from 1:20 to
    /// 20:1. `cargo test zoom_sizes -- --nocapture` prints the sizes.
    #[test]
    fn zoom_sizes_read_at_sixty_percent_or_twice_within_bounds() {
        let aspects = [1.6, 16.0 / 9.0, 0.5625, 1.0, 0.3, 4.0, 0.05, 20.0];
        let monitors =
            [((2560, 1440), 1.0), ((1920, 1080), 1.25), ((3840, 2160), 1.5), ((3840, 2160), 2.0), ((3440, 1440), 1.0), ((1440, 2560), 1.5), ((1080, 1920), 1.0)];
        println!("{:>13} {:>5} {:>6} {:>13} {:>13} {:>6} {:>6}  limit", "monitor", "dpi", "aspect", "resting", "grown", "scale", "area");
        for &((w, h), scale) in &monitors {
            let l = zoom_launcher((w, h), scale, aspects.len(), &aspects);
            let usable = content_area(w, h, scale);
            for i in 0..l.windows.len() {
                let what = format!("{w}x{h}@{scale} aspect {}", l.windows[i].aspect);
                let (rest, grown) = (l.inner(i), l.grown(i));
                let s = grown.w / rest.w;
                let share = grown.w * grown.h / (usable.w * usable.h);
                let fit = zoom::fit_scale(rest, usable);
                // Whole, unstretched, inside the usable area, over its own spot.
                assert!((grown.h / rest.h - s).abs() < 1e-3 * s, "{what}: uniform");
                assert!(grown.x >= usable.x - 0.5 && grown.right() <= usable.right() + 0.5, "{what}: {grown:?}");
                assert!(grown.y >= usable.y - 0.5 && grown.bottom() <= usable.bottom() + 0.5, "{what}: {grown:?}");
                // Over its own picture; its own spot keeps the hover anyway.
                assert!(grown.x <= rest.x + 0.5 && grown.right() >= rest.right() - 0.5, "{what}: covers its preview");
                assert!(grown.y <= rest.y + 0.5 && grown.bottom() >= rest.bottom() - 0.5, "{what}: covers its preview");
                let search = RectF::from(l.search);
                assert!(grown.y >= search.bottom(), "{what}: search line stays clear");
                let bar_top = l.bar.iter().map(|b| b.1.top).min().unwrap() as f32;
                assert!(grown.bottom() <= bar_top, "{what}: filter bar stays clear");
                // As big as asked, or as big as fits.
                let asked = zoom::READABLE_MIN.max((zoom::READABLE_AREA / (rest.w * rest.h / (usable.w * usable.h))).sqrt());
                let limit = if asked >= fit - 1e-3 {
                    assert!((s - fit).abs() < 1e-3 * fit, "{what}: largest fit, got {s} of {fit}");
                    "fit"
                } else if asked > zoom::READABLE_MIN {
                    assert!((share - zoom::READABLE_AREA).abs() < 2e-3, "{what}: 60% of the area, got {share}");
                    "60%"
                } else {
                    assert!((s - zoom::READABLE_MIN).abs() < 1e-3, "{what}: 2x, got {s}");
                    "2x"
                };
                println!(
                    "{:>13} {:>5} {:>6.2} {:>13} {:>13} {:>6.2} {:>5.1}%  {limit}",
                    format!("{w}x{h}"),
                    format!("{}%", (scale * 100.0) as i32),
                    l.windows[i].aspect,
                    format!("{:.0}x{:.0}", rest.w, rest.h),
                    format!("{:.0}x{:.0}", grown.w, grown.h),
                    s,
                    share * 100.0
                );
            }
        }
    }

    /// The size comes from the live preview inside the card, not the card's
    /// glass around it: a wide window in a squarer card is measured by its
    /// own (smaller) picture.
    #[test]
    fn zoom_measures_the_preview_not_the_card() {
        let mut l = zoom_launcher((2560, 1440), 1.0, 3, &[3.0]);
        let usable = content_area(2560, 1440, 1.0);
        let (card, rest, grown) = (l.spot(0), l.inner(0), l.grown(0));
        assert!(rest.w * rest.h < card.w * card.h * 0.6, "the preview is well inside its card");
        let share = grown.w * grown.h / (usable.w * usable.h);
        assert!((share - zoom::READABLE_AREA).abs() < 2e-3, "60% of the area: {share}");
        let from_card = (zoom::READABLE_AREA * usable.w * usable.h / (card.w * card.h)).sqrt();
        assert!(grown.w / rest.w > from_card * 1.2, "measuring the glass would grow it less");
        // Media: 1.6 times the preview.
        l.windows[0].content = Content::Media;
        assert!((l.grown(0).w / rest.w - zoom::MEDIA_SCALE).abs() < 1e-3);
    }

    /// Detail, media and unknown windows side by side, with the settings
    /// read the way `settings::load` reads them.
    #[test]
    fn zoom_follows_content_and_the_saved_settings() {
        let mut l = zoom_launcher((2560, 1440), 1.0, 3, &[1.6]);
        let kinds = [Content::Detail, Content::Media, Content::Unknown];
        for (c, k) in l.windows.iter_mut().zip(kinds) {
            c.content = k;
        }
        let grow = |l: &Launcher, i: usize| l.grown(i).w / l.inner(i).w;
        let readable = grow(&l, 0);
        assert!(readable > 4.0, "small cards read big: {readable}");
        assert!((grow(&l, 1) - 1.6).abs() < 1e-3, "media glances");
        assert_eq!(grow(&l, 2), readable, "unknown reads");

        l.zoom = zoom::Policy::from(&settings::parse("launcher.zoom = 0.75\nlauncher.media_zoom = readable\n"));
        assert!((grow(&l, 0) - readable * 0.75).abs() < 1e-2, "strength 0.75");
        assert!((grow(&l, 1) - grow(&l, 0)).abs() < 1e-3, "media reads too when asked");
        l.zoom = zoom::Policy::from(&settings::parse("# an older file\ngesture.hud = true\n"));
        assert_eq!(l.zoom, zoom::Policy::default());
        assert_eq!(grow(&l, 0), readable);
    }

    /// A mouse press and release at (x, y), as the backdrop sees them.
    fn click(l: &mut Launcher, (x, y): (i32, i32)) -> Then {
        l.press = Some(Press { start: (x, y), last: (x, y), on_sphere: false, dragging: false, samples: Vec::new() });
        l.release(x, y)
    }

    /// Rest on a card: it grows and the sphere recedes. Move to a card that
    /// shows while the first is still growing: the hover goes there at once,
    /// the first turns around from where it was, the next grows and goes on
    /// top. Leave: everything settles exactly where it started, and a still
    /// sphere isn't redrawn.
    #[test]
    fn hover_retargets_mid_motion_and_the_sphere_returns() {
        let mut l = zoom_launcher((2560, 1440), 1.0, 12, &[1.6]);
        let mut t = Instant::now();
        let base_radius = l.radius.pos;
        // Two cards where B is never covered by A, however far A grows: B's
        // center is outside everything A passes through on the way.
        let reach = |l: &Launcher, a: usize| {
            let (s, g) = (l.spot(a), l.grown(a));
            let (x0, y0) = (s.x.min(g.x), s.y.min(g.y));
            RectF { x: x0, y: y0, w: s.right().max(g.right()) - x0, h: s.bottom().max(g.bottom()) - y0 }.inflate(4.0)
        };
        let n = l.windows.len();
        let (a, b) = (0..n)
            .flat_map(|a| (0..n).map(move |b| (a, b)))
            .find(|&(a, b)| {
                let (x, y) = center_of(l.spot(b));
                a != b && !reach(&l, a).contains(x as f32, y as f32)
            })
            .expect("some card stays clear of another");
        let on_a = center_of(l.spot(a));
        let on_b = center_of(l.spot(b));

        run(&mut l, &mut t, on_a, 0.16, |_| {});
        assert_eq!(l.hovered, Some(Pick::Window(a)));
        assert_eq!(l.raised, vec![a]);
        let mid = l.windows[a].focus;
        assert!(mid.pos > 0.2 && mid.pos < 0.98 && mid.vel > 0.0, "still growing: {mid:?}");
        assert!(l.recede < 1.0 && l.recede > 1.0 - SPHERE_RECEDE - 1e-3);
        let mut last = (mid.pos, l.recede);
        let mut first = true;
        run(&mut l, &mut t, on_b, 1.0, |l| {
            assert_eq!(l.hovered, Some(Pick::Window(b)), "B shows, so it takes the hover at once");
            let pos = l.windows[a].focus.pos;
            if first {
                // Same spring, same speed: one frame moves it a frame's worth.
                assert!((pos - last.0).abs() < mid.vel / 120.0 * 1.5 + 1e-3, "{pos} after {}", last.0);
                first = false;
            }
            assert!((l.recede - last.1).abs() < 0.01, "the sphere eases, never jumps");
            last = (pos, l.recede);
        });
        assert_eq!(l.windows[a].focus.pos, 0.0, "A is back");
        assert_eq!(l.windows[b].focus.pos, 1.0, "B is grown");
        assert_eq!(l.raised, vec![b], "B on top, A out of the front");
        assert!((l.recede - (1.0 - SPHERE_RECEDE)).abs() < 1e-6);
        assert_eq!(click(&mut l, on_b), Then::Pick(Pick::Window(b)));

        // Off B's spot onto its grown preview, over no card: still B.
        let grown = l.grown(b);
        let spots: Vec<Rect> = (0..l.windows.len()).map(|i| l.spot(i).to_rect()).collect();
        let free = (0..40)
            .flat_map(|k| (0..40).map(move |j| (k, j)))
            .map(|(k, j)| ((grown.x + grown.w * (k as f32 + 0.5) / 40.0) as i32, (grown.y + grown.h * (j as f32 + 0.5) / 40.0) as i32))
            .find(|&(x, y)| !spots.iter().any(|s| contains(&inflate(*s, 8, 8), x, y)))
            .expect("some of B's preview is over no card");
        run(&mut l, &mut t, free, 0.3, |l| assert_eq!(l.hovered, Some(Pick::Window(b))));
        assert_eq!(click(&mut l, free), Then::Pick(Pick::Window(b)));

        // Leave for empty space: all the way back.
        let away = (2, 2);
        run(&mut l, &mut t, away, 0.8, |_| {});
        assert_eq!(l.hovered, None);
        assert!(l.windows.iter().all(|c| c.focus == Spring::new(0.0)));
        assert_eq!(l.recede, 1.0);
        assert_eq!(l.sphere_radius(), base_radius);
        // The icons as placed are the unreceded ones (the sphere has turned
        // meanwhile, so compare with a fresh placement at the same turn).
        let sizes: Vec<f32> = l.icons.iter().map(|ic| ic.size).collect();
        let front = l.icons.iter().map(|ic| ic.z).fold(-1.0, f32::max);
        l.recede = 1.0;
        l.place_icons();
        assert_eq!(sizes, l.icons.iter().map(|ic| ic.size).collect::<Vec<_>>(), "icons back to their size");
        assert!(front > 0.8);
        l.render_sphere(null_mut());
        assert_eq!(l.sphere_shown.as_ref().unwrap().radius, base_radius, "drawn at its own size again");
        // With the idle spin held still, a settled focus asks for no redraw.
        let drawn = l.sphere_frames;
        l.advance(0.0, away, t);
        l.render_sphere(null_mut());
        assert_eq!(l.sphere_frames, drawn, "nothing moves, nothing redraws");
    }

    /// A neighbor wholly under a grown preview can't be hovered or clicked
    /// through it: the cursor and a click there belong to the preview. Once
    /// the cursor leaves the preview and it shrinks, the neighbor shows and
    /// takes both.
    #[test]
    fn a_covered_neighbor_neither_hovers_nor_clicks_through_a_preview() {
        let mut l = zoom_launcher((2560, 1440), 1.0, 6, &[1.6]);
        let mut t = Instant::now();
        let a = 0;
        let on = center_of(l.spot(a));
        run(&mut l, &mut t, on, 0.8, |_| {});
        assert_eq!((l.hovered, l.windows[a].focus.pos), (Some(Pick::Window(a)), 1.0));
        let grown = l.drawn(a);
        let covered = (1..l.windows.len())
            .find(|&i| {
                let s = l.spot(i).to_rect();
                s.left >= grown.left && s.right <= grown.right && s.top >= grown.top && s.bottom <= grown.bottom
            })
            .expect("A's preview covers a whole neighbor");
        let on_covered = center_of(l.spot(covered));

        run(&mut l, &mut t, on_covered, 0.5, |l| assert_eq!(l.hovered, Some(Pick::Window(a)), "the preview keeps it"));
        assert_eq!(l.windows[covered].focus.pos, 0.0, "the hidden card never grows");
        assert_eq!(click(&mut l, on_covered), Then::Pick(Pick::Window(a)), "a click there picks the preview");

        // Leave the preview: it shrinks, and the neighbor shows again.
        run(&mut l, &mut t, (2, 2), 0.8, |_| {});
        assert_eq!(l.windows[a].focus.pos, 0.0);
        assert!(l.raised.is_empty());
        run(&mut l, &mut t, on_covered, 0.05, |l| assert_eq!(l.hovered, Some(Pick::Window(covered))));
        assert_eq!(click(&mut l, on_covered), Then::Pick(Pick::Window(covered)));
    }

    /// Where a neighbor peeks out from under a grown preview, that part is
    /// the neighbor's, for the hover and for a click.
    #[test]
    fn a_neighbor_peeking_out_from_a_preview_takes_the_cursor_there() {
        let mut l = zoom_launcher((2560, 1440), 1.0, 12, &[1.6]);
        let n = l.windows.len();
        let found = (0..n).find_map(|a| {
            l.windows.iter_mut().for_each(|c| c.focus = Spring::new(0.0));
            l.windows[a].focus = Spring::new(1.0);
            l.raised = vec![a];
            l.hovered = Some(Pick::Window(a));
            let grown = l.drawn(a);
            (0..n).filter(|&i| i != a).find_map(|i| {
                let s = l.spot(i);
                let r = s.to_rect();
                let overlaps = r.left < grown.right && r.right > grown.left && r.top < grown.bottom && r.bottom > grown.top;
                let pts = (0..9).flat_map(|k| (0..9).map(move |j| (k, j)));
                let mut pts = pts.map(|(k, j)| ((s.x + s.w * (k as f32 + 0.5) / 9.0) as i32, (s.y + s.h * (j as f32 + 0.5) / 9.0) as i32));
                let inside = pts.clone().find(|&(x, y)| contains(&grown, x, y));
                let outside = pts.find(|&(x, y)| !contains(&inflate(grown, 1, 1), x, y));
                overlaps.then_some(()).and(inside.zip(outside)).map(|(i_in, i_out)| (a, i, i_in, i_out))
            })
        });
        let (a, peek, under, out) = found.expect("some neighbor peeks out from under some preview");
        assert_eq!(l.hit(out.0, out.1), Some(Pick::Window(peek)), "where it shows");
        assert_eq!(click(&mut l, out), Then::Pick(Pick::Window(peek)));
        assert_eq!(l.hit(under.0, under.1), Some(Pick::Window(a)), "where it's covered");
        assert_eq!(click(&mut l, under), Then::Pick(Pick::Window(a)));
    }

    /// A card shrinking back stays in front of a neighbor until it has gone:
    /// the neighbor takes the cursor where the shrinking preview no longer is.
    #[test]
    fn a_shrinking_preview_hands_over_as_it_uncovers() {
        let mut l = zoom_launcher((2560, 1440), 1.0, 6, &[1.6]);
        let mut t = Instant::now();
        let a = 0;
        let on = center_of(l.spot(a));
        run(&mut l, &mut t, on, 0.8, |_| {});
        let grown = l.drawn(a);
        let covered = (1..l.windows.len())
            .find(|&i| {
                let s = l.spot(i).to_rect();
                s.left >= grown.left && s.right <= grown.right && s.top >= grown.top && s.bottom <= grown.bottom
            })
            .expect("A's preview covers a whole neighbor");
        let on_covered = center_of(l.spot(covered));
        // Out of the preview, then straight back onto the neighbor while A
        // is still shrinking: whoever shows there has it, frame by frame.
        run(&mut l, &mut t, (2, 2), 0.05, |_| {});
        let mut handed = false;
        // The hover is worked out from what was shown the frame before.
        let mut a_showed = contains(&l.drawn(a), on_covered.0, on_covered.1);
        run(&mut l, &mut t, on_covered, 0.8, |l| {
            if handed {
                assert_eq!(l.hovered, Some(Pick::Window(covered)), "no flicker back");
            }
            handed |= l.hovered == Some(Pick::Window(covered));
            assert_eq!(l.hovered == Some(Pick::Window(a)), a_showed, "A exactly while it covers the cursor");
            a_showed = contains(&l.drawn(a), on_covered.0, on_covered.1);
        });
        assert!(handed, "the neighbor gets it once uncovered");
        assert_eq!(l.raised.last(), Some(&covered));
    }

    /// The receded sphere is the one drawn and the one hit-tested, and its
    /// windows' slots don't move.
    #[test]
    fn a_receded_sphere_draws_and_hits_the_same() {
        let mut l = zoom_launcher((2560, 1440), 1.0, 6, &[1.6]);
        let slots: Vec<RectF> = l.windows.iter().map(|c| c.slot).collect();
        l.windows[0].focus = Spring::new(1.0);
        let mut t = Instant::now();
        run(&mut l, &mut t, (2, 2), 1.0 / 120.0, |_| {});
        assert!((l.recede - (1.0 - SPHERE_RECEDE)).abs() < 1e-6);
        l.render_sphere(null_mut());
        let frame = l.sphere_shown.as_ref().unwrap();
        assert_eq!(frame.radius, l.radius.pos * l.recede, "drawn receded");
        let reach = |r: f32| (r * 1.15).max(r * 1.04 + l.icon_px(r) * 0.5);
        let edge = (l.center.0 + reach(l.radius.pos) * 0.97, l.center.1);
        assert!(!l.in_sphere(edge.0 as i32, edge.1 as i32), "its edge comes in with it");
        let front = (0..l.icons.len()).filter(|&i| l.icons[i].z > 0.3).collect::<Vec<_>>();
        assert!(!front.is_empty());
        for i in front {
            let (x, y) = center_of(l.icon_rect(i));
            if (0..l.windows.len()).any(|k| contains(&l.drawn(k), x, y)) {
                continue;
            }
            assert_eq!(l.hit(x, y), Some(Pick::App(i)), "icon {i} is hit where it's drawn");
        }
        assert_eq!(l.windows.iter().map(|c| c.slot).collect::<Vec<_>>(), slots, "slots stay");
    }

    /// With Windows' Animation effects off, the preview is full size as soon
    /// as the cursor has rested, gone as soon as it leaves, and the sphere
    /// never moves.
    #[test]
    fn reduced_motion_shows_the_full_preview_without_travel() {
        let mut l = zoom_launcher((2560, 1440), 1.0, 6, &[1.6]);
        l.motion = false;
        let mut t = Instant::now();
        let on = center_of(l.spot(0));
        run(&mut l, &mut t, on, FOCUS_DELAY * 0.5, |l| assert_eq!(l.windows[0].focus.pos, 0.0));
        let mut seen = Vec::new();
        run(&mut l, &mut t, on, FOCUS_DELAY, |l| {
            seen.push(l.windows[0].focus.pos);
            assert_eq!(l.recede, 1.0, "no sphere pulse");
        });
        assert!(seen.iter().all(|&f| f == 0.0 || f == 1.0), "no in-between sizes: {seen:?}");
        assert_eq!(l.windows[0].focus.pos, 1.0, "full size after the rest");
        assert_eq!(l.drawn(0), l.grown(0).to_rect());
        run(&mut l, &mut t, (2, 2), 1.0 / 120.0, |_| {});
        assert_eq!(l.windows[0].focus.pos, 0.0, "gone at once");
        assert_eq!(l.recede, 1.0);
    }

    /// Esc clears a search first and closes when there's none, grown preview
    /// or not.
    #[test]
    fn esc_clears_the_search_then_closes_even_over_a_grown_preview() {
        let mut l = zoom_launcher((2560, 1440), 1.0, 6, &[1.6]);
        let mut t = Instant::now();
        let on = center_of(l.spot(0));
        run(&mut l, &mut t, on, 0.5, |_| {});
        assert!(l.windows[0].focus.pos > 0.9);
        assert_eq!(l.key(VK_ESCAPE as u32), Then::Cancel, "closes at once");

        let mut l = zoom_launcher((2560, 1440), 1.0, 6, &[1.6]);
        l.key(0x57); // "w"
        assert_eq!(l.query, "w");
        let on = center_of(l.spot(0));
        run(&mut l, &mut t, on, 0.5, |_| {});
        assert_eq!(l.key(VK_ESCAPE as u32), Then::Nothing);
        assert_eq!(l.query, "", "first the search");
        assert_eq!(l.key(VK_ESCAPE as u32), Then::Cancel, "then closes");
    }

    // Window surfaces on the sphere (CURVED_SURFACES).

    /// A launcher with `n` windows on the sphere, live (stand-in thumbnail
    /// ids, never sent to DWM) and of the given aspects, faded in, the sphere
    /// still.
    pub(super) fn live_surfaces(monitor: (i32, i32), scale: f32, pins: usize, n: usize, aspects: &[f32]) -> Launcher {
        let mut l = surface_launcher(monitor, scale, pins, n);
        for (i, c) in l.windows.iter_mut().enumerate() {
            c.aspect = aspects[i % aspects.len()];
            c.tiles = vec![1; surface::COLS * surface::ROWS];
            c.tiles_pushed = vec![None; c.tiles.len()];
            c.src = RECT { left: 0, top: 0, right: (900.0 * c.aspect) as i32, bottom: 900 };
        }
        l.relayout();
        l.settle_homes();
        l.opened = Instant::now() - std::time::Duration::from_secs(2);
        l.fade = 1.0;
        l.shape_surfaces();
        l
    }

    /// The middle of window `i`'s patch at rest, on screen.
    pub(super) fn patch_middle(l: &Launcher, i: usize) -> (i32, i32) {
        let p = l.windows[i].rest.at(surface::COLS / 2, surface::ROWS / 2);
        (p[0] as i32, p[1] as i32)
    }

    /// The front-facing window nearest the middle other than window 0 (which
    /// sits in the middle, under every peeled preview).
    fn side_window(l: &Launcher) -> usize {
        (1..l.windows.len())
            .filter(|&i| l.windows[i].z > 0.6)
            .max_by(|&a, &b| l.windows[a].z.total_cmp(&l.windows[b].z))
            .expect("a second window faces the viewer")
    }

    #[test]
    fn windows_go_on_the_sphere_around_the_pins() {
        for ((w, h), scale) in [((2560, 1440), 1.0), ((1440, 2560), 1.5), ((3440, 1440), 1.0), ((1920, 1080), 1.25)] {
            for (pins, n) in [(12, 3), (24, 12), (40, 24)] {
                let what = format!("{w}x{h}@{scale} {pins}/{n}");
                let mut l = live_surfaces((w, h), scale, pins, n, &[1.6, 0.6, 1.0, 2.2]);
                assert!(l.radius_to > l.full_radius || l.max_radius == l.full_radius, "{what}: grows to carry windows");
                // The bitmap stays on the monitor, and the icons keep their size.
                let b = l.sphere_box;
                assert!(b.left >= 0 && b.top >= 0 && b.right <= w && b.bottom <= h, "{what}: {b:?}");
                assert_eq!(l.icon_px(l.radius_to), l.full_icon * ICON_SCALE, "{what}");
                // The most recent window faces the viewer; pins keep their apps.
                assert!(l.windows[0].z > 0.99, "{what}");
                assert!(l.icons.iter().enumerate().all(|(i, ic)| ic.app == i));
                // No front icon sits on a front patch.
                for ic in l.icons.iter().filter(|ic| ic.z > 0.3) {
                    let r = RectF { x: ic.x - ic.size / 2.0, y: ic.y - ic.size / 2.0, w: ic.size, h: ic.size };
                    let (cx, cy) = r.center();
                    for c in l.windows.iter().filter(|c| c.z > 0.3) {
                        assert!(!on_cells(&c.cells, cx as i32, cy as i32, 0), "{what}: an icon on a window");
                    }
                }
                // Pinned only: the sphere goes back to the pinned apps' size.
                l.filter = Filter::Pinned;
                l.relayout();
                assert_eq!(l.radius_to, l.full_radius, "{what}");
            }
        }
    }

    /// Rest on a window to one side: it peels toward the middle. Carry the
    /// cursor to the middle at a normal pace, crossing the window in the
    /// middle and the gaps on the way: the hover never leaves it, so the
    /// preview never folds back. It lies flat in the middle at the policy's
    /// size, and clicks there pick it. Leave: it folds back onto its patch.
    #[test]
    fn a_patch_peels_to_the_middle_and_the_cursor_can_follow() {
        let mut l = live_surfaces((2560, 1440), 1.0, 12, 8, &[1.6, 0.6, 1.0]);
        let mut t = Instant::now();
        let b = side_window(&l);
        let from = patch_middle(&l, b);
        let rest = l.windows[b].rest.clone();
        run(&mut l, &mut t, from, 0.15, |_| {});
        let rot = l.rot;
        assert_eq!(l.hovered, Some(Pick::Window(b)));
        assert!(l.windows[b].focus.pos > 0.0, "peeling");
        let to = (l.center.0 as i32, l.center.1 as i32);
        let steps = 36; // 0.3 s
        for k in 1..=steps {
            let f = k as f32 / steps as f32;
            let at = (from.0 + ((to.0 - from.0) as f32 * f) as i32, from.1 + ((to.1 - from.1) as f32 * f) as i32);
            run(&mut l, &mut t, at, 1.0 / 120.0, |l| {
                assert_eq!(l.hovered, Some(Pick::Window(b)), "lost the hover at {at:?}");
            });
        }
        run(&mut l, &mut t, to, 0.6, |l| assert_eq!(l.hovered, Some(Pick::Window(b))));
        let turned = l.rot.iter().flatten().zip(rot.iter().flatten()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(turned < 2e-3, "the sphere held still while a window was under the cursor: {turned}");
        let c = &l.windows[b];
        assert_eq!(c.focus.pos, 1.0);
        let flat = l.flat(b);
        assert_eq!(surface::tiles_bounds(&c.cells), Some(flat.to_rect()), "flat, exactly where the sharp preview goes");
        assert!((flat.center().0 - l.center.0).abs() < 1.0 && (flat.center().1 - l.center.1).abs() < 1.0);
        let content = content_area(l.size.0, l.size.1, l.scale);
        assert!(flat.w * flat.h >= 0.6 * content.w * content.h * 0.99 || flat.h >= content.h - 1.0, "readable size");
        assert_eq!(l.raised, vec![b]);
        assert_eq!(click(&mut l, to), Then::Pick(Pick::Window(b)), "the preview is what's clicked");
        // Window 0's own patch is under the preview: covered, so not picked.
        assert_eq!(l.hit(patch_middle(&l, 0).0, patch_middle(&l, 0).1), Some(Pick::Window(b)));

        // Away: it folds back onto the very patch it came from.
        run(&mut l, &mut t, (2, 2), 0.02, |_| {});
        let mut last = 1.0;
        let mut landed = None;
        run(&mut l, &mut t, (2, 2), 0.8, |l| {
            let c = &l.windows[b];
            assert!(c.focus.pos <= last + 0.02, "folds back without bouncing out again");
            if c.focus.pos == 0.0 && landed.is_none() {
                assert_eq!(c.grid, c.rest, "back on its patch");
                landed = Some(c.rest.at(0, 0));
            }
            last = c.focus.pos;
        });
        assert_eq!(l.windows[b].focus.pos, 0.0);
        assert!(l.raised.is_empty());
        // The sphere doesn't turn on its own with windows on it, so it's back
        // where it came from.
        let moved = (landed.unwrap()[0] - rest.at(0, 0)[0]).abs();
        // (Give or take the turn of the first frame or two, before the hover.)
        assert!(moved < 6.0, "{moved}");
    }

    /// With one window peeled in the middle: a window outside its path takes
    /// the hover at once, and the first folds back without the two trading
    /// places. Inside the path, something else takes it only after a rest.
    #[test]
    fn retargeting_from_a_peeled_preview() {
        let mut l = live_surfaces((2560, 1440), 1.0, 24, 8, &[1.6, 0.6, 1.0]);
        let mut t = Instant::now();
        let b = side_window(&l);
        let from = patch_middle(&l, b);

        // Mid-peel, jump onto the window in the middle, which b's preview is
        // on its way to cover: the hover changes at most once (to window 0
        // after the rest, or never because the preview got there first),
        // never back and forth, and always to what's on top.
        run(&mut l, &mut t, from, 0.13, |_| {});
        let f = l.windows[b].focus.pos;
        assert!(f > 0.05 && f < 0.9, "mid-peel: {f}");
        let on_0 = patch_middle(&l, 0);
        assert!(l.held(on_0.0, on_0.1), "the middle window is on the way");
        let mut seen = Vec::new();
        run(&mut l, &mut t, on_0, 0.5, |l| seen.push(l.hovered));
        let changes = seen.windows(2).filter(|w| w[0] != w[1]).count();
        assert!(changes <= 1, "{seen:?}");
        if let Some(k) = seen.iter().position(|h| *h != Some(Pick::Window(b))) {
            assert!(k as f32 / 120.0 >= surface::RETARGET_DWELL - 0.01, "not before the rest: frame {k}");
        }
        assert_eq!(*seen.last().unwrap(), l.hit(on_0.0, on_0.1), "ends on what shows there");

        run(&mut l, &mut t, from, 0.15, |_| {});
        let mid = (l.center.0 as i32, l.center.1 as i32);
        run(&mut l, &mut t, mid, 0.6, |_| {});
        assert_eq!(l.hovered, Some(Pick::Window(b)));
        assert_eq!(l.windows[b].focus.pos, 1.0);

        // A readable preview covers the sphere, so a neighbor is reached by
        // leaving the preview: it folds back at once, and the neighbor takes
        // the hover as soon as it shows again. b never comes back.
        let flat = l.flat(b).to_rect();
        let outside = (flat.right + 30, l.center.1 as i32);
        let d = (1..l.windows.len())
            .filter(|&i| i != b)
            .max_by(|&p, &q| l.windows[p].z.total_cmp(&l.windows[q].z))
            .unwrap();
        let on_d = patch_middle(&l, d);
        let mut hovers = Vec::new();
        let mut uncovered = None;
        let mut frame = 0;
        run(&mut l, &mut t, outside, 0.6, |l| {
            hovers.push(l.hovered);
            frame += 1;
            if uncovered.is_none() && l.hit(on_d.0, on_d.1) == Some(Pick::Window(d)) {
                uncovered = Some(frame);
            }
        });
        assert!(hovers.iter().all(|h| h.is_none()), "{hovers:?}");
        let uncovered = uncovered.expect("folding back uncovers d");
        println!("b's preview uncovers d {:.0} ms after the cursor leaves it", uncovered as f32 / 0.12);
        assert!(uncovered as f32 / 120.0 < 0.3);
        hovers.clear();
        run(&mut l, &mut t, on_d, 0.8, |l| hovers.push(l.hovered));
        assert!(!hovers.contains(&Some(Pick::Window(b))), "b doesn't come back: {hovers:?}");
        let got = hovers.iter().position(|h| *h == Some(Pick::Window(d))).expect("d takes the hover");
        assert!(hovers[got..].iter().all(|h| *h == Some(Pick::Window(d))), "and keeps it: {d} {hovers:?}");
        println!("from b's flat preview to d: hovered {:.0} ms after arriving", got as f32 / 0.12);
        assert!(got as f32 / 120.0 < 0.35, "{got} frames");
        assert_eq!(l.windows[b].focus.pos, 0.0);
        assert_eq!(l.windows[d].focus.pos, 1.0);
    }

    #[test]
    fn rear_patches_hide_and_turning_the_sphere_brings_them_round() {
        let mut l = live_surfaces((2560, 1440), 1.0, 12, 20, &[1.6]);
        let back = (0..20).find(|&i| l.windows[i].z < -0.5).expect("a window round the back");
        assert!(l.windows[back].cells.iter().all(|t| !t.shown), "nothing of it shows");
        let (x, y) = patch_middle(&l, back);
        assert_ne!(l.hit(x, y), Some(Pick::Window(back)));
        // Drag it round to the front.
        let p = sphere::apply(&l.rot, l.windows[back].patch.home);
        l.rot = sphere::mul(&sphere::toward_front(p, 1.0), &l.rot);
        l.shape_surfaces();
        assert!(l.windows[back].cells.iter().all(|t| t.shown));
        let (x, y) = patch_middle(&l, back);
        assert_eq!(l.hit(x, y), Some(Pick::Window(back)));
        // Grabbing a resting patch turns the sphere (that's how to get round
        // the back); a peeled preview doesn't.
        assert!(l.grabs_sphere(x, y));
    }

    #[test]
    fn search_turns_a_window_to_the_front_and_keys_work_as_before() {
        let mut l = live_surfaces((2560, 1440), 1.0, 12, 20, &[1.6]);
        let mut t = Instant::now();
        let back = (0..20).find(|&i| l.windows[i].z < -0.5).unwrap();
        for ch in format!("win {back}").chars() {
            let vk = if ch == ' ' { VK_SPACE as u32 } else { ch.to_ascii_uppercase() as u32 };
            assert_eq!(l.key(vk), Then::Nothing);
        }
        run(&mut l, &mut t, (2, 2), 1.5, |_| {});
        assert!(l.windows[back].z > 0.95, "turned to the front: {}", l.windows[back].z);
        assert_eq!(l.key(VK_RETURN as u32), Then::Pick(Pick::Window(back)));
        assert_eq!(l.key(VK_ESCAPE as u32), Then::Nothing);
        assert_eq!(l.query, "");
        assert_eq!(l.key(VK_ESCAPE as u32), Then::Cancel);
    }

    #[test]
    fn reduced_motion_peels_and_moves_without_travel() {
        let mut l = live_surfaces((2560, 1440), 1.0, 12, 6, &[1.6]);
        l.motion = false;
        let mut t = Instant::now();
        let b = side_window(&l);
        let at = patch_middle(&l, b);
        let mut seen = Vec::new();
        run(&mut l, &mut t, at, 0.2, |l| seen.push(l.windows[b].focus.pos));
        assert!(seen.iter().all(|&f| f == 0.0 || f == 1.0), "no in-between: {seen:?}");
        assert_eq!(*seen.last().unwrap(), 1.0);
        assert_eq!(surface::tiles_bounds(&l.windows[b].cells), Some(l.flat(b).to_rect()));
        // Filtering moves the pins straight to their new places.
        l.filter = Filter::Pinned;
        l.relayout();
        run(&mut l, &mut t, (2, 2), 1.0 / 120.0, |_| {});
        assert!(l.icons.iter().all(|ic| ic.home == ic.home_to));
    }

    #[test]
    fn minimized_windows_bend_onto_the_sphere_and_never_peel() {
        let mut l = surface_launcher((2560, 1440), 1.0, 12, 3);
        l.opened = Instant::now() - std::time::Duration::from_secs(2);
        let mut t = Instant::now();
        l.shape_surfaces();
        assert_eq!(l.painted_patches(), vec![0, 1, 2].into_iter().filter(|&i| l.windows[i].cells.iter().any(|c| c.shown)).collect::<Vec<_>>());
        assert!(l.painted_patches().contains(&0));
        let at = patch_middle(&l, 0);
        run(&mut l, &mut t, at, 0.4, |_| {});
        assert_eq!(l.hovered, Some(Pick::Window(0)));
        assert_eq!(l.windows[0].focus.pos, 0.0, "nothing live to peel");
        assert_eq!(click(&mut l, at), Then::Pick(Pick::Window(0)));
    }

    #[test]
    fn a_patch_glide_redraws_the_sphere_until_it_rests() {
        let a = SphereFrame { shown: vec![255], fade: 255, here: 255, ..Default::default() };
        let gliding = SphereFrame { moving: true, ..SphereFrame { shown: vec![255], fade: 255, here: 255, ..Default::default() } };
        assert!(!a.same(&gliding));
        let moved = SphereFrame { patches: vec![Rect { left: 1, top: 0, right: 9, bottom: 9 }], ..Default::default() };
        let b = SphereFrame { patches: vec![Rect { left: 0, top: 0, right: 9, bottom: 9 }], ..Default::default() };
        assert!(!SphereFrame { shown: vec![1], ..moved }.same(&SphereFrame { shown: vec![1], ..b }));
    }

    /// A pinned icon hidden right under window `b`'s resting patch, which a
    /// peel uncovers (the layout never puts one there; this makes one).
    fn pin_under(l: &mut Launcher, b: usize) {
        // The smallest preview the settings allow, so the patch's own spot
        // isn't inside where it flattens (a readable one covers the sphere).
        l.zoom = zoom::Policy { strength: 0.5, media_readable: false };
        l.icons[0].home = l.windows[b].patch.home;
        l.icons[0].home_to = l.windows[b].patch.home;
        l.place_icons();
    }

    /// Steps until window `b` has peeled off point `at` but isn't flat yet.
    fn peel_off(l: &mut Launcher, t: &mut Instant, b: usize, at: (i32, i32)) {
        for _ in 0..120 {
            run(l, t, at, 1.0 / 120.0, |_| {});
            let c = &l.windows[b];
            if c.focus.pos > 0.0 && !on_cells(&c.cells, at.0, at.1, 0) {
                assert!(c.focus.pos < 1.0);
                return;
            }
        }
        panic!("never left {at:?}");
    }

    /// Mid-peel, a click where the patch was picks what shows there now: an
    /// uncovered icon, or nothing on empty sphere. Never the window that left.
    #[test]
    fn a_click_mid_peel_picks_what_shows_where_the_patch_left() {
        let mut l = live_surfaces((2560, 1440), 1.0, 12, 8, &[1.6, 0.6, 1.0]);
        let mut t = Instant::now();
        let b = side_window(&l);
        pin_under(&mut l, b);
        let at = patch_middle(&l, b);
        assert_eq!(l.hit(at.0, at.1), Some(Pick::Window(b)), "at rest the patch covers the icon");
        // Hovered, it keeps the hover a little past its edge, but a click
        // there, on bare sphere, picks nothing.
        run(&mut l, &mut t, at, 1.0 / 120.0, |_| {});
        assert_eq!(l.hovered, Some(Pick::Window(b)));
        let edge = surface::tiles_bounds(&l.windows[b].cells).unwrap();
        let past = (edge.right + l.px(HOVER_KEEP) / 2, (edge.top + edge.bottom) / 2);
        assert_eq!(l.hit(past.0, past.1), None);
        run(&mut l, &mut t, past, 1.0 / 120.0, |_| {});
        assert_eq!(l.hovered, Some(Pick::Window(b)), "the hover stays");
        assert_eq!(click(&mut l, past), Then::Nothing, "the click doesn't");
        peel_off(&mut l, &mut t, b, at);
        assert_eq!(l.hit(at.0, at.1), Some(Pick::App(0)));
        assert!(l.grabs_sphere(at.0, at.1), "an icon, not a preview: a drag turns the sphere");
        assert_eq!(click(&mut l, at), Then::Pick(Pick::App(0)));

        // Somewhere else the patch left that's bare sphere.
        let rest = surface::hull(&l.windows[b].rest.outline());
        let r = l.windows[b].rest.bounds().to_rect();
        let empty = (r.top..r.bottom)
            .step_by(4)
            .flat_map(|y| (r.left..r.right).step_by(4).map(move |x| (x, y)))
            .find(|&(x, y)| surface::in_hull(&rest, x as f32, y as f32, -4.0) && l.hit(x, y).is_none())
            .expect("the peel left some bare sphere");
        assert!(l.in_sphere(empty.0, empty.1));
        assert_eq!(click(&mut l, empty), Then::Nothing, "nothing there: no pick, and it doesn't close");
    }

    /// Resting where the patch was, on the icon its peel uncovered: the icon
    /// takes the hover after RETARGET_DWELL, and keeps it while the window
    /// folds back over the still cursor. No trading back and forth.
    #[test]
    fn resting_on_what_a_peel_uncovers_takes_the_hover_and_keeps_it() {
        let mut l = live_surfaces((2560, 1440), 1.0, 12, 8, &[1.6, 0.6, 1.0]);
        // Without Animation effects, so the sphere doesn't recede: receding
        // carries the icon out from under a still cursor within the dwell.
        l.motion = false;
        let mut t = Instant::now();
        let b = side_window(&l);
        pin_under(&mut l, b);
        let at = patch_middle(&l, b);
        let mut seen = Vec::new();
        run(&mut l, &mut t, at, 2.5, |l| seen.push((l.hovered, l.hit(at.0, at.1))));
        assert_eq!(seen[0].0, Some(Pick::Window(b)));
        let shows = seen.iter().position(|s| s.1 == Some(Pick::App(0))).expect("the peel uncovers the icon");
        let took = seen.iter().position(|s| s.0 == Some(Pick::App(0))).expect("the icon takes the hover");
        let waited = (took - shows) as f32 / 120.0;
        assert!(waited >= surface::RETARGET_DWELL - 0.01 && waited < surface::RETARGET_DWELL + 0.05, "{waited}");
        assert!(seen[took..].iter().all(|s| s.0 == Some(Pick::App(0))), "keeps it");
        assert_eq!(l.windows[b].focus.pos, 0.0, "the window went home");
        // Moving the cursor lets what shows take it again.
        let near = (at.0 + l.px(HOVER_KEEP) + 2, at.1);
        run(&mut l, &mut t, near, 0.05, |_| {});
        assert_eq!(l.hovered, l.hit(near.0, near.1));
    }

    /// Picking goes by paint order: a live window's host is over the sphere
    /// layer whatever the depth; on the sphere layer, a minimized window's
    /// plate and an icon go by depth, the one painted last on top.
    #[test]
    fn picking_follows_paint_order_between_hosts_plates_and_icons() {
        let mut l = live_surfaces((2560, 1440), 1.0, 12, 8, &[1.6, 0.6, 1.0]);
        let b = side_window(&l);
        let m = (0..8).filter(|&i| i != b && l.windows[i].z > 0.3 && l.windows[i].z < 0.95).max_by(|&p, &q| l.windows[p].z.total_cmp(&l.windows[q].z)).unwrap();
        l.windows[m].tiles.clear();
        l.windows[m].tiles_pushed.clear();
        l.shape_surfaces();
        assert!(l.painted_patches().contains(&m), "minimized: painted on the sphere layer");
        let (on_b, on_m) = (patch_middle(&l, b), patch_middle(&l, m));
        let front = sphere::apply(&transpose(&l.rot), [0.0, 0.0, 1.0]);
        let toward = |home: Vec3, k: f32| surface::slerpish(home, front, k);
        // An icon just in front of the live patch: still under its host.
        l.icons[1].home = toward(l.windows[b].patch.home, 0.02);
        // One just behind the plate, and one just in front of it.
        l.icons[2].home = toward(l.windows[m].patch.home, -0.02);
        l.place_icons();
        assert!(l.icons[1].z > l.windows[b].z);
        assert_eq!(l.hit(on_b.0, on_b.1), Some(Pick::Window(b)));
        assert_eq!(l.hit(on_m.0, on_m.1), Some(Pick::Window(m)), "the plate is painted over the icon behind it");
        l.icons[2].home = toward(l.windows[m].patch.home, 0.02);
        l.place_icons();
        assert_eq!(l.hit(on_m.0, on_m.1), Some(Pick::App(2)), "the icon in front is painted over the plate");
        let items = l.sphere_items();
        let pos = |p: Pick| items.iter().position(|it| it.1 == p).unwrap();
        assert!(pos(Pick::App(2)) > pos(Pick::Window(m)));
    }

    fn transpose(m: &Mat3) -> Mat3 {
        [[m[0][0], m[1][0], m[2][0]], [m[0][1], m[1][1], m[2][1]], [m[0][2], m[1][2], m[2][2]]]
    }
}
