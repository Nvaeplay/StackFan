//! The launcher: shaking the mouse up and down fills the monitor with a wall
//! of everything on the taskbar, in the style of FL Studio's plugin picker.
//!
//! - Left: every open window as a live preview, most recent first.
//! - Right: the pinned apps as icon cards; a bar marks the running ones.
//! - Top: a search line. Typing filters both sides; Enter picks the first match.
//! - Bottom: Windows / All / Pinned filters.
//!
//! Click a card to switch to it (or start a pinned app); Shift+click or
//! middle-click starts a new instance. Esc clears the search, then closes.
//!
//! Three topmost windows, as for the fan: a dim backdrop that cancels on
//! click, a color-keyed card layer hosting the DWM thumbnails, and a
//! click-through chrome layer above them for the hover ring and tooltip (DWM
//! thumbnails always cover their host window's own pixels). Text is only ever
//! drawn on opaque fills, so the color key leaves no fringes.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::time::Instant;

use windows_sys::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DwmRegisterThumbnail, DwmUnregisterThumbnail,
    DwmUpdateThumbnailProperties,
};
use windows_sys::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, AlphaBlend, BITMAP, BLENDFUNCTION, BeginPaint, BitBlt, CreateCompatibleBitmap,
    CreateCompatibleDC, CreatePen, CreateSolidBrush, DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect, GetMonitorInfoW,
    GetObjectW, GetStockObject, HBITMAP, HDC, HFONT, InvalidateRect, LineTo, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, MoveToEx, NULL_BRUSH, NULL_PEN, PAINTSTRUCT, PS_SOLID, RoundRect, SRCCOPY, SelectObject,
    SetBkMode, SetTextColor, SetViewportOrgEx, TRANSPARENT,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_ESCAPE, VK_RETURN, VK_SPACE};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, CreateWindowExW, DI_NORMAL, DefWindowProcW, DrawIconEx, GCLP_HICON,
    GetClassLongPtrW, GetForegroundWindow, HICON, HTCLIENT, HTTRANSPARENT, HWND_TOPMOST, ICON_BIG, IDC_HAND, IsIconic,
    KillTimer, LWA_ALPHA, LWA_COLORKEY, LoadCursorW, SMTO_ABORTIFHUNG, SW_HIDE, SW_RESTORE, SW_SHOWNOACTIVATE,
    SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageTimeoutW, SetCursor, SetForegroundWindow,
    SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow, WM_GETICON, WM_LBUTTONUP, WM_MBUTTONUP,
    WM_MOUSEMOVE, WM_NCHITTEST, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::corner::{key, send_keys};
use crate::geom::{self, Rect, RectF, clamp01, ease_out_cubic};
use crate::stack;
use crate::taskbar::{self, App, Launch};
use crate::win::{self, rgb, wide};
use crate::{fan, hooks, log};

// Layout, at 96 DPI.
const MARGIN: f32 = 40.0;
const GUTTER: f32 = 64.0;
const GAP: f32 = 10.0;
const CARD_MIN_H: f32 = 40.0;
const CARD_MAX_H: f32 = 190.0;
const ICON: f32 = 48.0;
const SEARCH_W: f32 = 440.0;
const SEARCH_H: f32 = 40.0;
const BAR_H: f32 = 44.0;
/// How far the hovered card grows on each side. Kept under half the gap so it
/// never overlaps a neighbor's preview.
const HOVER_GROW: f32 = 4.0;

const FADE_MS: f32 = 140.0;
const FRAME_MS: u32 = 8;
const TIMER_ID: usize = 1;
const BACKDROP_ALPHA: f32 = 215.0;

// Not in the windows-sys modules this crate enables.
const MK_SHIFT: u32 = 0x0004;

/// Pixels in this exact color are transparent and click-through.
const KEY: COLORREF = rgb(255, 0, 255);
const BACKDROP: COLORREF = rgb(14, 16, 20);
const CARD_BG: COLORREF = rgb(40, 44, 51);
const CARD_DIM: COLORREF = rgb(31, 34, 40);
const BAR_BG: COLORREF = rgb(20, 22, 27);
const SEARCH_BG: COLORREF = rgb(30, 33, 39);
const TEXT: COLORREF = rgb(236, 238, 242);
const TEXT_DIM: COLORREF = rgb(132, 138, 150);
const TIP_BG: COLORREF = rgb(16, 18, 22);

#[derive(Clone, Copy)]
enum Image {
    /// From the shell, premultiplied; owned by the icon cache.
    Bitmap(HBITMAP),
    /// A window's own icon; owned by that window.
    Icon(HICON),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Windows,
    Pinned,
}

enum Kind {
    /// An open window. `thumb` is 0 for minimized windows, which DWM can't preview.
    Window { hwnd: HWND, thumb: isize, src: RECT },
    /// A pinned app, by index into `Launcher::apps`.
    Pinned { app: usize },
}

struct Card {
    kind: Kind,
    title: String,
    subtitle: String,
    /// Lowercase text the search matches against.
    haystack: String,
    image: Option<Image>,
    aspect: f32,
    running: usize,
    rect: Rect,
    visible: bool,
}

impl Card {
    fn is_window(&self) -> bool {
        matches!(self.kind, Kind::Window { .. })
    }
}

struct Fonts {
    title: HFONT,
    small: HFONT,
    bar: HFONT,
    bar_active: HFONT,
    search: HFONT,
}

struct Launcher {
    cards: Vec<Card>,
    apps: Vec<App>,
    hovered: Option<usize>,
    filter: Filter,
    query: String,
    bar: Vec<(Filter, Rect)>,
    search: Rect,
    size: (i32, i32),
    scale: f32,
    fonts: Fonts,
    accent: COLORREF,
    previous: HWND,
    opened: Instant,
    fade: f32,
}

#[derive(Clone, Copy)]
struct Layers {
    backdrop: HWND,
    cards: HWND,
    chrome: HWND,
}

thread_local! {
    static LAYERS: Cell<Option<Layers>> = const { Cell::new(None) };
    static LAUNCHER: RefCell<Option<Launcher>> = const { RefCell::new(None) };
    /// Shell icons by (source, size); None remembers a failure.
    static ICONS: RefCell<HashMap<(String, i32), Option<HBITMAP>>> = RefCell::new(HashMap::new());
}

/// Creates the (hidden) windows. Call once on the UI thread.
pub fn init(hinst: HINSTANCE) {
    unsafe {
        let key_brush = CreateSolidBrush(KEY);
        let backdrop_class =
            win::register_class(hinst, "StackFanLauncherBackdrop", Some(backdrop_proc), CreateSolidBrush(BACKDROP));
        let cards_class = win::register_class(hinst, "StackFanLauncherCards", Some(cards_proc), key_brush);
        let chrome_class = win::register_class(hinst, "StackFanLauncherChrome", Some(chrome_proc), key_brush);
        let ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        let create = |ex: u32, class: &[u16], owner: HWND| {
            CreateWindowExW(ex, class.as_ptr(), null(), WS_POPUP, 0, 0, 0, 0, owner, null_mut(), hinst, null())
        };
        let backdrop = create(ex, &backdrop_class, null_mut());
        SetLayeredWindowAttributes(backdrop, 0, 0, LWA_ALPHA);
        let cards = create(ex, &cards_class, backdrop);
        SetLayeredWindowAttributes(cards, KEY, 0, LWA_COLORKEY | LWA_ALPHA);
        let chrome = create(ex | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE, &chrome_class, cards);
        SetLayeredWindowAttributes(chrome, KEY, 0, LWA_COLORKEY | LWA_ALPHA);
        LAYERS.set(Some(Layers { backdrop, cards, chrome }));
    }
}

/// Loads the pinned apps' icons ahead of the first open, which would otherwise
/// pay for them.
pub fn warm() {
    let px = (ICON * scale_at(0, 0)).round() as i32;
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
    let px = (ICON * scale_at(0, 0)).round() as i32;
    for (i, app) in taskbar::apps().iter().enumerate() {
        let name = if app.pinned { app.name.clone() } else { app.program().unwrap_or_else(|| "(unknown)".into()) };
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

fn app_image(app: &App, px: i32) -> Option<Image> {
    app.icon_source
        .as_deref()
        .and_then(|s| shell_icon(s, px))
        .map(Image::Bitmap)
        .or_else(|| app.windows.first().and_then(|&w| window_icon(w)).map(Image::Icon))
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
    let scale = scale_at(x, y);
    let icon_px = (ICON * scale).round() as i32;

    // Window cards, most recently used first.
    let z: HashMap<HWND, usize> = stack::windows_in_z_order().into_iter().enumerate().map(|(i, h)| (h, i)).collect();
    let mut windows: Vec<(usize, HWND, usize)> = apps
        .iter()
        .enumerate()
        .flat_map(|(ai, a)| a.windows.iter().map(move |&h| (ai, h)))
        .map(|(ai, h)| (z.get(&h).copied().unwrap_or(usize::MAX), h, ai))
        .collect();
    windows.sort_by_key(|w| w.0);
    let mut cards: Vec<Card> = Vec::new();
    for (_, hwnd, ai) in windows {
        let app = &apps[ai];
        let minimized = unsafe { IsIconic(hwnd) } != 0;
        let frame = win::frame_bounds(hwnd).filter(|f| !f.is_empty() && !minimized);
        // Minimized windows get an icon card a bit wider than square.
        let aspect = frame.map_or(1.3, |f| (f.width() as f32 / f.height() as f32).clamp(0.5, 2.6));
        let title = win::title(hwnd);
        let subtitle = if app.pinned { app.name.clone() } else { app.program().unwrap_or_default() };
        let subtitle = if minimized { format!("{subtitle} · minimized") } else { subtitle };
        // A live preview, for windows DWM can preview.
        let mut thumb = 0isize;
        if frame.is_some() && unsafe { DwmRegisterThumbnail(layers.cards, hwnd, &mut thumb) } != 0 {
            thumb = 0;
        }
        cards.push(Card {
            haystack: format!("{} {}", title, subtitle).to_lowercase(),
            kind: Kind::Window { hwnd, thumb, src: fan::source_crop(hwnd) },
            image: app_image(app, icon_px),
            title,
            subtitle,
            aspect,
            running: 1,
            rect: Rect::default(),
            visible: true,
        });
    }
    let window_count = cards.len();
    for (ai, app) in apps.iter().enumerate().filter(|(_, a)| a.pinned) {
        let subtitle = match app.windows.len() {
            0 => "Pinned".to_string(),
            1 => "Pinned · running".to_string(),
            n => format!("Pinned · {n} windows"),
        };
        cards.push(Card {
            haystack: app.name.to_lowercase(),
            kind: Kind::Pinned { app: ai },
            image: app_image(app, icon_px),
            title: app.name.clone(),
            subtitle,
            aspect: 1.0,
            running: app.windows.len(),
            rect: Rect::default(),
            visible: true,
        });
    }
    if cards.is_empty() {
        log!("launcher: nothing on the taskbar");
        return;
    }
    // (Window cards hold DWM thumbnails from here on; `hide` releases them.)
    log!("launcher: {} window(s), {} pinned app(s)", window_count, cards.len() - window_count);

    unsafe {
        let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(monitor, &mut mi);
        let mon = Rect::from(mi.rcMonitor);

        let ui = |px: f32| win::ui_font(px * scale);
        let mut launcher = Launcher {
            cards,
            apps,
            hovered: None,
            filter: Filter::All,
            query: String::new(),
            bar: Vec::new(),
            search: Rect::default(),
            size: (mon.width(), mon.height()),
            scale,
            fonts: Fonts { title: ui(14.0), small: ui(12.0), bar: ui(13.0), bar_active: ui(17.0), search: ui(15.0) },
            accent: fan::accent_color(),
            previous: GetForegroundWindow(),
            opened: Instant::now(),
            fade: 0.0,
        };
        launcher.relayout();
        launcher.push_thumbs();
        LAUNCHER.with_borrow_mut(|l| *l = Some(launcher));
        hooks::set_launcher_open(true);

        SetWindowPos(layers.backdrop, HWND_TOPMOST, mon.left, mon.top, mon.width(), mon.height(), SWP_NOACTIVATE);
        for h in [layers.cards, layers.chrome] {
            SetWindowPos(h, null_mut(), mon.left, mon.top, mon.width(), mon.height(), SWP_NOACTIVATE | SWP_NOZORDER);
            InvalidateRect(h, null(), 0);
        }
        for h in [layers.backdrop, layers.cards, layers.chrome] {
            ShowWindow(h, SW_SHOWNOACTIVATE);
        }
        SetTimer(layers.cards, TIMER_ID, FRAME_MS, None);
    }
}

/// Closes without choosing, handing focus back if the launcher took it.
pub fn cancel() {
    let Some(previous) = LAUNCHER.with_borrow(|l| l.as_ref().map(|l| l.previous)) else { return };
    let ours =
        LAYERS.get().is_some_and(|l| [l.backdrop, l.cards, l.chrome].contains(&unsafe { GetForegroundWindow() }));
    hide();
    if ours && !previous.is_null() {
        unsafe { SetForegroundWindow(previous) };
    }
}

fn hide() {
    let Some(l) = LAUNCHER.with_borrow_mut(|l| l.take()) else { return };
    unsafe {
        for c in &l.cards {
            if let Kind::Window { thumb, .. } = c.kind
                && thumb != 0
            {
                DwmUnregisterThumbnail(thumb);
            }
        }
        if let Some(layers) = LAYERS.get() {
            KillTimer(layers.cards, TIMER_ID);
            for h in [layers.chrome, layers.cards, layers.backdrop] {
                ShowWindow(h, SW_HIDE);
            }
            SetLayeredWindowAttributes(layers.backdrop, 0, 0, LWA_ALPHA);
            for h in [layers.cards, layers.chrome] {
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
        Pick(usize),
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
        l.push_thumbs();
        Then::Nothing
    });
    match then {
        Then::Nothing => invalidate_all(),
        Then::Cancel => cancel(),
        Then::Pick(i) => {
            // A keyboard pick has no click to grant the foreground, so make this
            // process the source of the latest input first.
            send_keys(&[key(0xE8, false), key(0xE8, true)]);
            choose(i, false);
        }
    }
}

/// Switches to (or starts) card `i`, then closes.
fn choose(i: usize, new_instance: bool) {
    let target = LAUNCHER.with_borrow(|l| {
        let l = l.as_ref()?;
        let c = &l.cards[i];
        Some(match c.kind {
            Kind::Window { hwnd, .. } => Target::Window(hwnd, c.title.clone()),
            Kind::Pinned { app } => {
                let a = &l.apps[app];
                Target::App {
                    name: a.name.clone(),
                    window: a.windows.first().copied(),
                    launch: a.launch.as_ref().map(|l| match l {
                        Launch::Path(p) => Launch::Path(p.clone()),
                        Launch::Aumid(id) => Launch::Aumid(id.clone()),
                    }),
                }
            }
        })
    });
    // Switch first, while this process still holds the foreground.
    match target {
        Some(Target::Window(hwnd, title)) if !new_instance => switch_to(hwnd, &title),
        Some(Target::Window(hwnd, title)) => {
            let launch =
                LAUNCHER.with_borrow(|l| l.as_ref()?.apps.iter().find(|a| a.windows.contains(&hwnd))?.program_path());
            match launch {
                Some(path) => start(&Launch::Path(path), &title),
                None => switch_to(hwnd, &title),
            }
        }
        Some(Target::App { name, window: Some(w), .. }) if !new_instance => switch_to(w, &name),
        Some(Target::App { name, launch: Some(launch), .. }) => start(&launch, &name),
        Some(Target::App { name, .. }) => log!("launcher: don't know how to start \"{name}\""),
        None => {}
    }
    hide();
}

enum Target {
    Window(HWND, String),
    App { name: String, window: Option<HWND>, launch: Option<Launch> },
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
            InvalidateRect(layers.cards, null(), 0);
            InvalidateRect(layers.chrome, null(), 0);
        }
    }
}

fn tick() {
    let Some(layers) = LAYERS.get() else { return };
    let done = LAUNCHER.with_borrow_mut(|l| {
        let Some(l) = l.as_mut() else { return true };
        let p = ease_out_cubic(clamp01(l.opened.elapsed().as_secs_f32() * 1000.0 / FADE_MS));
        l.fade = p;
        l.push_thumbs();
        unsafe {
            SetLayeredWindowAttributes(layers.backdrop, 0, (BACKDROP_ALPHA * p).round() as u8, LWA_ALPHA);
            for h in [layers.cards, layers.chrome] {
                SetLayeredWindowAttributes(h, KEY, (255.0 * p).round() as u8, LWA_COLORKEY | LWA_ALPHA);
            }
        }
        p >= 1.0
    });
    if done {
        unsafe { KillTimer(layers.cards, TIMER_ID) };
    }
}

fn on_hover(x: i32, y: i32) {
    // Only the cards that changed, with room for the ring and tooltip, repaint.
    let dirty = LAUNCHER.with_borrow_mut(|l| {
        let l = l.as_mut()?;
        let hit = l.hit_card(x, y);
        if hit == l.hovered {
            return None;
        }
        let before = l.selected().map(|i| l.drawn(i));
        l.hovered = hit;
        l.push_thumbs();
        let after = l.selected().map(|i| l.drawn(i));
        let (dx, dy) = (l.px(470.0), l.px(100.0));
        Some(
            [before, after]
                .into_iter()
                .flatten()
                .map(|r| {
                    (
                        inflate(r, l.px(12.0)),
                        Rect { left: r.left - dx, top: r.top - dy, right: r.right + dx, bottom: r.bottom + dy },
                    )
                })
                .collect::<Vec<_>>(),
        )
    });
    let (Some(dirty), Some(layers)) = (dirty, LAYERS.get()) else { return };
    for (card, chrome) in dirty {
        unsafe {
            InvalidateRect(layers.cards, &card.to_win(), 0);
            InvalidateRect(layers.chrome, &chrome.to_win(), 0);
        }
    }
}

fn on_click(x: i32, y: i32, new_instance: bool) {
    enum Hit {
        Card(usize),
        Filter,
        Nothing,
        Outside,
    }
    let hit = LAUNCHER.with_borrow_mut(|l| {
        let Some(l) = l.as_mut() else { return Hit::Nothing };
        if let Some(i) = l.hit_card(x, y) {
            return Hit::Card(i);
        }
        if let Some(&(f, _)) = l.bar.iter().find(|(_, r)| contains(r, x, y)) {
            l.filter = f;
            l.hovered = None;
            l.relayout();
            l.push_thumbs();
            return Hit::Filter;
        }
        if contains(&l.search, x, y) { Hit::Nothing } else { Hit::Outside }
    });
    match hit {
        Hit::Card(i) => choose(i, new_instance),
        Hit::Filter => invalidate_all(),
        Hit::Nothing => {}
        Hit::Outside => cancel(),
    }
}

fn contains(r: &Rect, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

impl App {
    /// The program to start for a new instance of an unpinned app.
    fn program_path(&self) -> Option<String> {
        match &self.launch {
            Some(Launch::Path(p)) => Some(p.clone()),
            _ => None,
        }
    }
}

impl Launcher {
    fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    fn shows(&self, c: &Card) -> bool {
        let section = match self.filter {
            Filter::All => true,
            Filter::Windows => c.is_window(),
            Filter::Pinned => !c.is_window(),
        };
        section && self.query.split_whitespace().all(|w| c.haystack.contains(w))
    }

    /// The card Enter would pick: the hovered one, or the first match while searching.
    fn selected(&self) -> Option<usize> {
        self.hovered.or_else(|| (!self.query.is_empty()).then(|| self.cards.iter().position(|c| c.visible)).flatten())
    }

    fn hit_card(&self, x: i32, y: i32) -> Option<usize> {
        self.cards.iter().position(|c| c.visible && contains(&c.rect, x, y))
    }

    /// Places the search line, the filter bar and the visible cards.
    fn relayout(&mut self) {
        let (w, h) = self.size;
        let s = self.scale;
        let (sw, sh) = (self.px(SEARCH_W), self.px(SEARCH_H));
        self.search = Rect { left: (w - sw) / 2, top: self.px(22.0), right: (w + sw) / 2, bottom: self.px(22.0) + sh };

        for i in 0..self.cards.len() {
            self.cards[i].visible = self.shows(&self.cards[i]);
        }
        let wins: Vec<usize> =
            (0..self.cards.len()).filter(|&i| self.cards[i].visible && self.cards[i].is_window()).collect();
        let pins: Vec<usize> =
            (0..self.cards.len()).filter(|&i| self.cards[i].visible && !self.cards[i].is_window()).collect();

        let content = RectF {
            x: MARGIN * s,
            y: (self.search.bottom + self.px(28.0)) as f32,
            w: w as f32 - 2.0 * MARGIN * s,
            h: (h - self.px(BAR_H) - self.px(24.0) - self.search.bottom - self.px(28.0)) as f32,
        };
        let half = (content.w - GUTTER * s) / 2.0;
        let (left, right) = match (wins.is_empty(), pins.is_empty()) {
            (false, false) => {
                (RectF { w: half, ..content }, RectF { x: content.x + half + GUTTER * s, w: half, ..content })
            }
            _ => (content, content),
        };
        let aspect_of = |ids: &[usize]| ids.iter().map(|&i| self.cards[i].aspect).collect::<Vec<_>>();
        let (win_aspects, pin_aspects) = (aspect_of(&wins), aspect_of(&pins));
        let (gap, min_h, max_h) = (GAP * s, CARD_MIN_H * s, CARD_MAX_H * s);
        // Both sides share one card height, the smaller of what each could use.
        let height =
            |aspects: &[f32], area: RectF| geom::flow_layout(aspects, area, gap, min_h, max_h).first().map(|r| r.h);
        let card_h =
            [height(&win_aspects, left), height(&pin_aspects, right)].into_iter().flatten().fold(max_h, f32::min);
        for (ids, aspects, area) in [(&wins, &win_aspects, left), (&pins, &pin_aspects, right)] {
            let rects = geom::flow_layout(aspects, area, gap, card_h, card_h);
            for (&i, r) in ids.iter().zip(rects) {
                self.cards[i].rect = r.to_rect();
            }
        }

        // Filter bar: Windows under the left half, All in the middle, Pinned under the right.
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
            item(content.x + half / 2.0, Filter::Windows),
            item(w as f32 / 2.0, Filter::All),
            item(content.right() - half / 2.0, Filter::Pinned),
        ];
    }

    /// The rectangle a card is drawn at this frame: grown when it's selected.
    fn drawn(&self, i: usize) -> Rect {
        let r = self.cards[i].rect;
        if self.selected() == Some(i) {
            let g = self.px(HOVER_GROW);
            Rect { left: r.left - g, top: r.top - g, right: r.right + g, bottom: r.bottom + g }
        } else {
            r
        }
    }

    fn push_thumbs(&self) {
        for (i, c) in self.cards.iter().enumerate() {
            let Kind::Window { thumb, src, .. } = c.kind else { continue };
            if thumb == 0 {
                continue;
            }
            let props = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION
                    | DWM_TNP_RECTSOURCE
                    | DWM_TNP_OPACITY
                    | DWM_TNP_VISIBLE
                    | DWM_TNP_SOURCECLIENTAREAONLY,
                rcDestination: self.drawn(i).to_win(),
                rcSource: src,
                opacity: (255.0 * self.fade).round() as u8,
                fVisible: c.visible as _,
                fSourceClientAreaOnly: 0,
            };
            unsafe { DwmUpdateThumbnailProperties(thumb, &props) };
        }
    }

    unsafe fn paint_cards(&self, hdc: HDC) {
        let icon_max = self.px(ICON);
        unsafe {
            self.paint_search(hdc);
            for (i, c) in self.cards.iter().enumerate().filter(|(_, c)| c.visible) {
                let r = self.drawn(i);
                let live = matches!(c.kind, Kind::Window { thumb, .. } if thumb != 0);
                round_fill(hdc, r, self.px(6.0), if live || c.running > 0 { CARD_BG } else { CARD_DIM });
                if !live {
                    let size = icon_max.min((r.height() as f32 * 0.55) as i32);
                    let (x, y) = (r.left + (r.width() - size) / 2, r.top + (r.height() - size) / 2);
                    match c.image {
                        Some(Image::Bitmap(b)) => draw_bitmap(hdc, b, x, y, size),
                        Some(Image::Icon(h)) => {
                            DrawIconEx(hdc, x, y, h, size, size, 0, null_mut(), DI_NORMAL);
                        }
                        None => {}
                    }
                }
                // Pinned apps that are running get a bar along the bottom, like the taskbar.
                if !c.is_window() && c.running > 0 {
                    let bw = self.px(if c.running > 1 { 18.0 } else { 9.0 });
                    let bx = r.left + (r.width() - bw) / 2;
                    let by = r.bottom - self.px(7.0);
                    round_fill(
                        hdc,
                        Rect { left: bx, top: by, right: bx + bw, bottom: by + self.px(3.0) },
                        self.px(3.0),
                        self.accent,
                    );
                }
            }
            if !self.cards.iter().any(|c| c.visible) {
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
        let count = |windows: bool| self.cards.iter().filter(|c| c.visible && c.is_window() == windows).count();
        unsafe {
            fill(hdc, strip, BAR_BG);
            for &(f, r) in &self.bar {
                let label = match f {
                    Filter::All => "All".to_string(),
                    Filter::Windows => format!("Windows  {}", count(true)),
                    Filter::Pinned => format!("Pinned  {}", count(false)),
                };
                let active = f == self.filter;
                let font = if active { self.fonts.bar_active } else { self.fonts.bar };
                text(hdc, font, if active { TEXT } else { TEXT_DIM }, &label, r, DT_CENTER);
            }
        }
    }

    /// Chrome layer: the selected card's ring and tooltip.
    unsafe fn paint_chrome(&self, hdc: HDC) {
        let Some(i) = self.selected() else { return };
        let r = self.drawn(i);
        let c = &self.cards[i];
        unsafe {
            // A ring, and a softer second ring outside it as a glow.
            let ring = self.px(2.0).max(2);
            frame(hdc, inflate(r, self.px(3.0) + ring), ring, dim(self.accent));
            frame(hdc, inflate(r, ring), ring, self.accent);

            // Tooltip below the card (above it near the bottom), like FL's.
            let pad = self.px(9.0);
            let measure = |font: HFONT, s: &str| {
                let old = SelectObject(hdc, font);
                let mut m = RECT { left: 0, top: 0, right: self.px(420.0), bottom: 0 };
                DrawTextW(hdc, wide(s).as_ptr(), -1, &mut m, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
                SelectObject(hdc, old);
                (m.right.min(self.px(420.0)), m.bottom)
            };
            let (tw, th) = measure(self.fonts.title, &c.title);
            let (sw, sh) = measure(self.fonts.small, &c.subtitle);
            let (bw, bh) = (tw.max(sw) + 2 * pad, th + sh + 2 * pad);
            let below = r.bottom + self.px(8.0);
            let top = if below + bh > self.bar.first().map_or(self.size.1, |b| b.1.top) {
                r.top - self.px(8.0) - bh
            } else {
                below
            };
            let left = (r.left).clamp(self.px(8.0), self.size.0 - bw - self.px(8.0));
            let tip = Rect { left, top, right: left + bw, bottom: top + bh };
            round_fill(hdc, tip, self.px(6.0), TIP_BG);
            let line = |y: i32, h: i32| Rect { left: tip.left + pad, top: y, right: tip.right - pad, bottom: y + h };
            text(hdc, self.fonts.title, TEXT, &c.title, line(tip.top + pad, th), DT_LEFT);
            text(hdc, self.fonts.small, TEXT_DIM, &c.subtitle, line(tip.top + pad + th, sh), DT_LEFT);
        }
    }
}

fn inflate(r: Rect, d: i32) -> Rect {
    Rect { left: r.left - d, top: r.top - d, right: r.right + d, bottom: r.bottom + d }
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

#[derive(Clone, Copy)]
enum Layer {
    Cards,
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
                        Layer::Cards => l.paint_cards(mem),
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
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
            cancel();
            0
        }
        // Off every card: nothing is hovered.
        WM_MOUSEMOVE => {
            on_hover(-1, -1);
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn cards_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wparam == TIMER_ID => {
            tick();
            0
        }
        WM_PAINT => {
            unsafe { paint(hwnd, Layer::Cards) };
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = win::point_from_lparam(lparam);
            on_hover(x, y);
            0
        }
        WM_SETCURSOR if (lparam & 0xFFFF) as u32 == HTCLIENT => {
            let on_card = LAUNCHER.with_borrow(|l| l.as_ref().is_some_and(|l| l.hovered.is_some()));
            if on_card {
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

unsafe extern "system" fn chrome_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_PAINT => {
            unsafe { paint(hwnd, Layer::Chrome) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
