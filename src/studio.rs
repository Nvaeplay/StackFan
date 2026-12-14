//! Gesture Studio (tray menu > Gesture Studio): one window for everything
//! about mouse gestures.
//!
//! - The header says, in one sentence built from the settings, how gestures
//!   are used and recorded right now.
//! - "Recording & matching" holds the gesture settings: which button starts a
//!   drawing in the recorder, click or hold, how strict matching is, the pause
//!   that ends a clicked drawing, the cooldown and the HUD. Changes save at once
//!   (sliders when the mouse is let go).
//! - "Gestures" lists every recorded gesture with a preview of its shape (dot
//!   at the start, arrow at the end), what it does, an on/off switch, its own
//!   sensitivity, and buttons to change the action, draw it again or delete it.
//! - The footer shows where both files live.
//!
//! It is an ordinary top-level window (taskbar button, Alt+Tab, its own close
//! button), custom painted with GDI into a back buffer, sized for the monitor
//! it opens on and rescaled if it moves to one with another DPI. Everything is
//! laid out in "content" coordinates; the mouse wheel scrolls the content when
//! the window is shorter than it.
//!
//! Picking "Key combination…" for an action turns on key capture in the
//! keyboard hook: the next key combination pressed anywhere comes back through
//! `on_key` instead of reaching the focused program.

use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::Arc;

use windows_sys::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, ClientToScreen, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateFontW, CreatePen, CreateSolidBrush, DEFAULT_CHARSET, DT_CENTER, DT_END_ELLIPSIS,
    DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint,
    FF_SWISS, FW_NORMAL, FillRect, GetMonitorInfoW, GetStockObject, HDC, HFONT, InvalidateRect, LineTo,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MoveToEx, NULL_PEN, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
    PS_SOLID, Polygon, Polyline, RoundRect, SRCCOPY, SelectObject, SetBkMode, SetTextColor, SetViewportOrgEx,
    TRANSPARENT, VARIABLE_PITCH,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME,
    VK_NEXT, VK_PRIOR, VK_UP,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconFromResourceEx, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DestroyWindow, GetClientRect, GetCursorPos, GetSystemMetrics, HICON, HTCLIENT, ICON_BIG, ICON_SMALL, IDC_HAND,
    IDYES, IsIconic, LR_DEFAULTCOLOR, LoadCursorW, MB_ICONQUESTION, MB_YESNO, MF_CHECKED, MF_GRAYED, MF_POPUP,
    MF_SEPARATOR, MF_STRING, MINMAXINFO, MessageBoxW, PostMessageW, SM_CXICON, SM_CXSMICON, SW_RESTORE, SW_SHOW,
    SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetCursor, SetForegroundWindow, SetWindowPos,
    ShowWindow, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN, TrackPopupMenu, WA_INACTIVE, WM_ACTIVATE,
    WM_APP, WM_CAPTURECHANGED, WM_DESTROY, WM_DPICHANGED, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_SETCURSOR, WM_SETICON, WM_SIZE, WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW,
};

use crate::corner::{key, send_keys};
use crate::geom::Rect;
use crate::gestures::{self, Action, Gesture, MOD_ALT, MOD_WIN, PRESETS, SENSITIVITY_RANGE};
use crate::settings::{self, COOLDOWN_RANGE, Mode, PAUSE_RANGE, Settings, TOLERANCE_RANGE, Trigger};
use crate::win::{self, rgb, wide};
use crate::{fan, hooks, log};

const CLASS: &str = "StackFanGestureStudio";
const TITLE: &str = "StackFan Gesture Studio";

// Layout at 96 DPI; everything is multiplied by the monitor's scale.
const WIN_W: f32 = 980.0;
const WIN_H: f32 = 700.0;
const MIN_W: f32 = 820.0;
const MIN_H: f32 = 420.0;
/// Window edge to panels.
const PAD: f32 = 20.0;
/// Panel edge to its contents.
const INNER: f32 = 16.0;
/// One setting: label, description, control, note.
const CELL_H: f32 = 84.0;
const ROW_H: f32 = 104.0;
const PREVIEW_W: f32 = 120.0;
const PREVIEW_H: f32 = 80.0;
const WHEEL_STEP: f32 = 60.0;

const BG: COLORREF = rgb(24, 26, 31);
const PANEL: COLORREF = rgb(32, 35, 42);
const ROW: COLORREF = rgb(39, 43, 51);
const ROW_OFF: COLORREF = rgb(34, 37, 44);
/// Wells: shape previews, segmented controls, slider tracks.
const INSET: COLORREF = rgb(22, 24, 29);
const GRID: COLORREF = rgb(36, 39, 47);
const BUTTON: COLORREF = rgb(48, 52, 62);
const BUTTON_HOT: COLORREF = rgb(66, 72, 86);
const TRACK: COLORREF = rgb(58, 62, 74);
const SWITCH_OFF: COLORREF = rgb(70, 75, 88);
const TEXT: COLORREF = rgb(236, 238, 242);
const TEXT_SOFT: COLORREF = rgb(196, 200, 210);
const TEXT_DIM: COLORREF = rgb(140, 146, 158);
const TEXT_FAINT: COLORREF = rgb(96, 101, 112);
const WARN: COLORREF = rgb(240, 180, 80);
const DANGER: COLORREF = rgb(220, 80, 70);

// Not in the windows-sys modules this crate enables (UI/Controls).
const WM_MOUSELEAVE: u32 = 0x02A3;
/// refresh() arrived while the state was borrowed; do it from the queue.
const WM_APP_REFRESH: u32 = WM_APP + 0x51;

/// Menu ids: presets are PRESET_BASE + their index in PRESETS.
const PRESET_BASE: usize = 1;
const ID_KEYS: usize = 1000;

/// Generated by scripts/make-icon.ps1 (the same file the tray icon uses).
static ICO: &[u8] = include_bytes!("../assets/stackfan.ico");

#[derive(Clone, Copy, PartialEq, Debug)]
enum Slider {
    Tolerance,
    Pause,
    Cooldown,
    Sensitivity(usize),
}

/// Everything that can be clicked.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Trigger(usize),
    Mode(usize),
    Hud,
    Slider(Slider),
    Record,
    RecordFirst,
    Enabled(usize),
    Action(usize),
    Rerecord(usize),
    Delete(usize),
    OpenFolder,
}

/// A slider being dragged; `value` is applied when the mouse is let go.
#[derive(Clone, Copy)]
struct Drag {
    slider: Slider,
    value: f32,
}

// The settings cells, in `Layout::cells`.
const CELL_TRIGGER: usize = 0;
const CELL_MODE: usize = 1;
const CELL_STRICT: usize = 2;
const CELL_PAUSE: usize = 3;
const CELL_COOLDOWN: usize = 4;

/// Where things are, in content coordinates (client y + scroll).
#[derive(Default)]
struct Layout {
    height: i32,
    content_h: i32,
    header: Rect,
    settings: Rect,
    cells: [Rect; 5],
    /// The live HUD switch's line under the cells.
    hud: Rect,
    gestures: Rect,
    gestures_head: Rect,
    columns: Rect,
    rows: Vec<Rect>,
    empty: Option<Rect>,
    footer: Rect,
    hits: Vec<(Hit, Rect)>,
}

/// The parts of one gesture row.
struct RowParts {
    preview: Rect,
    info: Rect,
    enabled: Rect,
    switch: Rect,
    sens: Rect,
    slider: Rect,
    action: Rect,
    rerecord: Rect,
    delete: Rect,
}

struct Fonts {
    title: HFONT,
    heading: HFONT,
    label: HFONT,
    body: HFONT,
    small: HFONT,
    mono: HFONT,
}

struct Studio {
    scale: f32,
    fonts: Fonts,
    accent: COLORREF,
    gestures: Arc<Vec<Gesture>>,
    settings: Settings,
    /// The gestures and settings file paths, for the footer.
    files: [String; 2],
    layout: Layout,
    scroll: i32,
    hovered: Option<Hit>,
    /// What the left button went down on; a click needs the up on the same.
    pressed: Option<Hit>,
    drag: Option<Drag>,
    /// Last mouse position in client coordinates, to re-hover after scrolling.
    mouse: Option<(i32, i32)>,
    tracking_leave: bool,
    /// The row waiting for a key combination.
    capturing: Option<usize>,
}

thread_local! {
    static HINST: Cell<HINSTANCE> = const { Cell::new(null_mut()) };
    /// The open window, or null. Kept outside STUDIO so it can be read while
    /// the state is borrowed.
    static WINDOW: Cell<HWND> = const { Cell::new(null_mut()) };
    /// The window's scale, for WM_GETMINMAXINFO (which also arrives during
    /// creation, before STUDIO is filled in).
    static SCALE: Cell<f32> = const { Cell::new(1.0) };
    static STUDIO: RefCell<Option<Studio>> = const { RefCell::new(None) };
    static ICONS: OnceCell<(HICON, HICON)> = const { OnceCell::new() };
}

pub fn init(hinst: HINSTANCE) {
    HINST.set(hinst);
    unsafe { win::register_class(hinst, CLASS, Some(studio_proc), CreateSolidBrush(BG)) };
}

/// Shows the studio on the monitor under the cursor, or brings it forward.
pub fn open() {
    let existing = WINDOW.get();
    if !existing.is_null() {
        unsafe {
            if IsIconic(existing) != 0 {
                ShowWindow(existing, SW_RESTORE);
            }
        }
        bring_forward(existing);
        return;
    }
    let hinst = HINST.get();
    let hwnd = unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(monitor, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let scale = dx as f32 / 96.0;
        SCALE.set(scale);
        let work = Rect::from(mi.rcWork);
        let w = ((WIN_W * scale).round() as i32).min(work.width());
        let h = ((WIN_H * scale).round() as i32).min(work.height());
        CreateWindowExW(
            WS_EX_APPWINDOW,
            wide(CLASS).as_ptr(),
            wide(TITLE).as_ptr(),
            WS_OVERLAPPEDWINDOW,
            work.left + (work.width() - w) / 2,
            work.top + (work.height() - h) / 2,
            w,
            h,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        )
    };
    if hwnd.is_null() {
        log!("gesture studio: could not create the window");
        return;
    }
    unsafe {
        // A dark caption to match the content.
        let dark: i32 = 1;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            &dark as *const i32 as *const c_void,
            size_of::<i32>() as u32,
        );
        let (big, small) = icons();
        if !big.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as WPARAM, big as LPARAM);
        }
        if !small.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as WPARAM, small as LPARAM);
        }
    }
    // The window's own DPI is the one that counts from here on.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let scale = if dpi > 0 { dpi as f32 / 96.0 } else { SCALE.get() };
    SCALE.set(scale);
    let studio = Studio {
        scale,
        fonts: Fonts::new(scale),
        accent: fan::accent_color(),
        gestures: gestures::active(),
        settings: settings::get(),
        files: [gestures::path().display().to_string(), settings::path().display().to_string()],
        layout: Layout::default(),
        scroll: 0,
        hovered: None,
        pressed: None,
        drag: None,
        mouse: None,
        tracking_leave: false,
        capturing: None,
    };
    WINDOW.set(hwnd);
    STUDIO.with_borrow_mut(|s| *s = Some(studio));
    relayout();
    unsafe { ShowWindow(hwnd, SW_SHOW) };
    bring_forward(hwnd);
    log!("gesture studio: opened");
}

/// Gestures or settings changed elsewhere: re-read them and repaint.
pub fn refresh() {
    let hwnd = WINDOW.get();
    if hwnd.is_null() {
        return;
    }
    let result = STUDIO.with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return None };
        let Some(s) = slot.as_mut() else { return Some(false) };
        s.gestures = gestures::active();
        s.settings = settings::get();
        s.accent = fan::accent_color();
        let count = s.gestures.len();
        if let Some(Drag { slider: Slider::Sensitivity(i), .. }) = s.drag
            && i >= count
        {
            s.drag = None;
        }
        // The row waiting for keys is gone.
        let stale = s.capturing.is_some_and(|i| i >= count);
        if stale {
            s.capturing = None;
        }
        Some(stale)
    });
    match result {
        // Called from inside one of this window's own handlers; try again
        // once they have returned.
        None => unsafe {
            PostMessageW(hwnd, WM_APP_REFRESH, 0, 0);
        },
        Some(stale) => {
            if stale {
                hooks::set_capture_keys(false);
            }
            relayout();
        }
    }
}

/// A key combination captured by the keyboard hook. Returns true if a row was
/// waiting for one.
pub fn on_key(vk: u16, mods: u8) -> bool {
    let Some(index) = STUDIO.with_borrow_mut(|s| s.as_mut().and_then(|s| s.capturing.take())) else {
        return false;
    };
    hooks::set_capture_keys(false);
    if vk == VK_ESCAPE && mods == 0 {
        log!("gesture studio: key capture cancelled");
        invalidate();
        return true;
    }
    if mods & (MOD_WIN | MOD_ALT) != 0 {
        // Stop the lone Win or Alt release (the key itself was swallowed) from
        // opening Start or a menu bar.
        send_keys(&[key(0xE8, false), key(0xE8, true)]);
    }
    let action = Action::Keys { vk, mods };
    gestures::update(index, |g| g.action = action);
    log!("gesture studio: gesture {} now sends {}", index + 1, action.label());
    refresh();
    true
}

/// Makes `hwnd` the foreground window. Opened from the tray or a gesture, this
/// process may not have had the last input, so it makes itself its source.
fn bring_forward(hwnd: HWND) {
    send_keys(&[key(0xE8, false), key(0xE8, true)]);
    unsafe { SetForegroundWindow(hwnd) };
}

fn close() {
    let hwnd = WINDOW.get();
    if !hwnd.is_null() {
        unsafe { DestroyWindow(hwnd) };
    }
}

fn invalidate() {
    let hwnd = WINDOW.get();
    if !hwnd.is_null() {
        unsafe { InvalidateRect(hwnd, null(), 0) };
    }
}

/// Lays the window out again for its current size and repaints.
fn relayout() {
    let hwnd = WINDOW.get();
    if hwnd.is_null() {
        return;
    }
    let mut rc: RECT = unsafe { zeroed() };
    unsafe { GetClientRect(hwnd, &mut rc) };
    if rc.right <= 0 || rc.bottom <= 0 {
        return; // Minimized.
    }
    STUDIO.with_borrow_mut(|s| {
        if let Some(s) = s.as_mut() {
            s.layout(rc.right, rc.bottom);
            s.scroll = s.scroll.clamp(0, s.max_scroll());
            s.update_hover();
        }
    });
    invalidate();
}

fn scroll_by(delta: i32) {
    let changed = STUDIO.with_borrow_mut(|s| {
        let s = s.as_mut()?;
        let to = (s.scroll + delta).clamp(0, s.max_scroll());
        (to != s.scroll).then(|| {
            s.scroll = to;
            s.update_hover();
        })
    });
    if changed.is_some() {
        invalidate();
    }
}

fn cancel_capture() {
    let was = STUDIO.with_borrow_mut(|s| s.as_mut().and_then(|s| s.capturing.take()));
    if was.is_some() {
        hooks::set_capture_keys(false);
        invalidate();
    }
}

fn start_capture(index: usize) {
    let ok = STUDIO.with_borrow_mut(|s| {
        let s = s.as_mut()?;
        (index < s.gestures.len()).then(|| s.capturing = Some(index))
    });
    if ok.is_some() {
        hooks::set_capture_keys(true);
        invalidate();
    }
}

/// Changes the settings with `f`, saving only if something changed.
fn change_settings(f: impl FnOnce(&mut Settings)) {
    let mut s = settings::get();
    let before = s;
    f(&mut s);
    if s != before {
        settings::set(s);
        log!("gesture studio: settings changed");
    }
    refresh();
}

/// Applies a slider's value once the drag ends.
fn commit(d: Drag) {
    let changed = |a: f32, b: f32| (a - b).abs() > 1e-4;
    match d.slider {
        Slider::Tolerance => change_settings(|s| {
            if changed(s.tolerance, d.value) {
                s.tolerance = d.value;
            }
        }),
        Slider::Pause => change_settings(|s| s.pause_ms = d.value.round() as u32),
        Slider::Cooldown => change_settings(|s| s.cooldown_ms = d.value.round() as u32),
        Slider::Sensitivity(i) => {
            if gestures::active().get(i).is_some_and(|g| changed(g.sensitivity, d.value)) {
                gestures::update(i, |g| g.sensitivity = d.value);
            }
            refresh();
        }
    }
}

/// A click on `hit` (mouse down and up on the same thing).
fn activate(hit: Hit) {
    match hit {
        Hit::Trigger(i) => {
            if let Some(&t) = Trigger::ALL.get(i) {
                change_settings(|s| s.trigger = t);
            }
        }
        Hit::Mode(i) => {
            if let Some(&m) = Mode::ALL.get(i) {
                change_settings(|s| s.mode = m);
            }
        }
        Hit::Hud => change_settings(|s| s.hud = !s.hud),
        Hit::Slider(_) => {}
        Hit::Record | Hit::RecordFirst => {
            cancel_capture();
            crate::recorder::start();
        }
        Hit::Enabled(i) => {
            gestures::update(i, |g| g.enabled = !g.enabled);
            refresh();
        }
        Hit::Action(i) => {
            let waiting = STUDIO.with_borrow(|s| s.as_ref().is_some_and(|s| s.capturing == Some(i)));
            if waiting {
                cancel_capture();
            } else {
                action_menu(i);
            }
        }
        Hit::Rerecord(i) => {
            cancel_capture();
            crate::recorder::start_replace(i);
        }
        Hit::Delete(i) => delete(i),
        Hit::OpenFolder => unsafe {
            let dir = crate::log::data_dir();
            ShellExecuteW(
                WINDOW.get(),
                wide("open").as_ptr(),
                wide(&dir.display().to_string()).as_ptr(),
                null(),
                null(),
                SW_SHOWNORMAL,
            );
        },
    }
}

/// The preset menu under a row's Action… button.
fn action_menu(index: usize) {
    let hwnd = WINDOW.get();
    let Some(current) = gestures::active().get(index).map(|g| g.action) else { return };
    let anchor = STUDIO.with_borrow(|s| {
        let s = s.as_ref()?;
        let r = s.rect_of(Hit::Action(index))?;
        Some((r.left, r.bottom - s.scroll))
    });
    let Some((x, y)) = anchor else { return };
    let custom = !PRESETS.iter().any(|p| p.action == current);
    let cmd = unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, wide(&format!("Now: {}", current.label())).as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        let mut groups: Vec<&'static str> = Vec::new();
        for p in PRESETS {
            if !groups.contains(&p.group) {
                groups.push(p.group);
            }
        }
        for group in groups {
            let sub = CreatePopupMenu();
            if sub.is_null() {
                continue;
            }
            let mut holds_current = false;
            for (n, p) in PRESETS.iter().enumerate().filter(|(_, p)| p.group == group) {
                let checked = p.action == current;
                holds_current |= checked;
                let flags = MF_STRING | if checked { MF_CHECKED } else { 0 };
                AppendMenuW(sub, flags, PRESET_BASE + n, wide(p.label).as_ptr());
            }
            let flags = MF_POPUP | if holds_current { MF_CHECKED } else { 0 };
            AppendMenuW(menu, flags, sub as usize, wide(group).as_ptr());
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        let flags = MF_STRING | if custom { MF_CHECKED } else { 0 };
        AppendMenuW(menu, flags, ID_KEYS, wide("Key combination…").as_ptr());
        let mut pt = POINT { x, y };
        ClientToScreen(hwnd, &mut pt);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            null(),
        );
        DestroyMenu(menu); // Destroys the submenus too.
        cmd.max(0) as usize
    };
    match cmd {
        0 => {}
        ID_KEYS => start_capture(index),
        n => {
            if let Some(p) = n.checked_sub(PRESET_BASE).and_then(|i| PRESETS.get(i)) {
                let action = p.action;
                gestures::update(index, |g| g.action = action);
                log!("gesture studio: gesture {} now does {}", index + 1, p.label);
                refresh();
            }
        }
    }
}

fn delete(index: usize) {
    let Some(label) = gestures::active().get(index).map(|g| g.action.label()) else { return };
    cancel_capture();
    let question = format!("Remove the \u{201C}{label}\u{201D} gesture?");
    let answer =
        unsafe { MessageBoxW(WINDOW.get(), wide(&question).as_ptr(), wide(TITLE).as_ptr(), MB_YESNO | MB_ICONQUESTION) };
    // The list can change while the box is up (a recording finishing).
    let same = gestures::active().get(index).is_some_and(|g| g.action.label() == label);
    if answer == IDYES && same {
        gestures::remove(index);
        refresh();
    }
}

/// The app icon at the large and small icon sizes, made once.
fn icons() -> (HICON, HICON) {
    ICONS.with(|cell| {
        *cell.get_or_init(|| unsafe { (icon_from_ico(GetSystemMetrics(SM_CXICON)), icon_from_ico(GetSystemMetrics(SM_CXSMICON))) })
    })
}

/// The image in the .ico closest to `size` (the smallest at least that big,
/// else the largest), or null if the file can't be read.
fn icon_from_ico(size: i32) -> HICON {
    let count = ICO.get(4..6).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as usize);
    let best = (0..count)
        .filter_map(|i| {
            let e = ICO.get(6 + 16 * i..6 + 16 * (i + 1))?;
            let dim = if e[0] == 0 { 256 } else { e[0] as i32 };
            let len = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
            let offset = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
            (offset.checked_add(len)? <= ICO.len()).then_some((dim, offset, len))
        })
        .min_by_key(|&(dim, _, _)| if dim >= size { dim - size } else { 1000 + size - dim });
    best.map_or(null_mut(), |(_, offset, len)| unsafe {
        CreateIconFromResourceEx(ICO[offset..].as_ptr(), len as u32, 1, 0x0003_0000, size, size, LR_DEFAULTCOLOR)
    })
}

impl Fonts {
    fn new(scale: f32) -> Fonts {
        Fonts {
            title: win::ui_font(22.0 * scale),
            heading: win::ui_font(15.0 * scale),
            label: win::ui_font(13.0 * scale),
            body: font(13.0 * scale, "Segoe UI"),
            small: font(12.0 * scale, "Segoe UI"),
            mono: font(12.0 * scale, "Consolas"),
        }
    }

    fn delete(&self) {
        for f in [self.title, self.heading, self.label, self.body, self.small, self.mono] {
            unsafe { DeleteObject(f) };
        }
    }
}

/// A regular-weight font at `px` pixels (already DPI-scaled).
fn font(px: f32, face: &str) -> HFONT {
    unsafe {
        CreateFontW(
            -px.round() as i32,
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as _,
            OUT_DEFAULT_PRECIS as _,
            CLIP_DEFAULT_PRECIS as _,
            CLEARTYPE_QUALITY as _,
            (VARIABLE_PITCH | FF_SWISS) as _,
            wide(face).as_ptr(),
        )
    }
}

impl Slider {
    /// Minimum, maximum and step. Left is always the minimum, which for
    /// tolerance and sensitivity is the strict end.
    fn range(self) -> (f32, f32, f32) {
        match self {
            Slider::Tolerance => (TOLERANCE_RANGE.0, TOLERANCE_RANGE.1, 0.05),
            Slider::Pause => (PAUSE_RANGE.0 as f32, PAUSE_RANGE.1 as f32, 10.0),
            Slider::Cooldown => (COOLDOWN_RANGE.0 as f32, COOLDOWN_RANGE.1 as f32, 50.0),
            Slider::Sensitivity(_) => (SENSITIVITY_RANGE.0, SENSITIVITY_RANGE.1, 0.05),
        }
    }

    /// The value at fraction `t` of the track, snapped to the step.
    fn value_at(self, t: f32) -> f32 {
        let (lo, hi, step) = self.range();
        let v = lo + t.clamp(0.0, 1.0) * (hi - lo);
        ((v / step).round() * step).clamp(lo, hi)
    }

    fn fraction(self, v: f32) -> f32 {
        let (lo, hi, _) = self.range();
        ((v - lo) / (hi - lo)).clamp(0.0, 1.0)
    }

    /// Where the default sits, marked under the track.
    fn default_value(self) -> f32 {
        let d = Settings::default();
        match self {
            Slider::Tolerance => d.tolerance,
            Slider::Pause => d.pause_ms as f32,
            Slider::Cooldown => d.cooldown_ms as f32,
            Slider::Sensitivity(_) => 1.0,
        }
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The record button in a sentence ("mouse button 4").
pub fn record_button_phrase(t: Trigger) -> &'static str {
    match t {
        Trigger::Button4 => "mouse button 4",
        Trigger::Button5 => "mouse button 5",
        Trigger::Middle => "the middle button",
    }
}

/// How gestures are used and recorded with the current settings.
fn explanation(trigger: Trigger, mode: Mode, pause_ms: u32) -> String {
    let b = record_button_phrase(trigger);
    let record = match mode {
        Mode::Click => format!("click {b} in the recorder, draw, then pause for {pause_ms} ms"),
        Mode::Hold => format!("hold {b} in the recorder while drawing and let go"),
        Mode::Both => format!("click {b} in the recorder and draw, then pause or let go"),
    };
    format!("Draw a gesture anywhere, no button needed. To record one, {record}.")
}

fn action_detail(a: Action) -> String {
    match a {
        Action::Keys { vk, mods } => format!("Sends {}", gestures::combo_name(vk, mods)),
        Action::StickyNote => "Opens a new Windows Sticky Note".into(),
        Action::QuickNote => "Opens a StackFan quick note".into(),
        Action::Launcher => "Opens the launcher at the cursor".into(),
        Action::ToggleFan => "Turns the circle fan gesture on or off".into(),
        Action::Lock => "Locks the PC".into(),
        Action::SwapWindows => "Swaps the window under the cursor with the last one used in another spot".into(),
    }
}

/// The parts of a gesture row: preview, info, switch, sensitivity, buttons.
fn row_parts(row: Rect, px: impl Fn(f32) -> i32) -> RowParts {
    let r = inset(row, px(12.0), px(12.0));
    let preview = Rect { left: r.left, top: r.top, right: r.left + px(PREVIEW_W), bottom: r.top + px(PREVIEW_H) };
    let (bw, bh, bgap) = (px(104.0), px(24.0), px(4.0));
    let bx = r.right - bw;
    let button = |n: i32| Rect { left: bx, top: r.top + n * (bh + bgap), right: r.right, bottom: r.top + n * (bh + bgap) + bh };
    let sens = Rect { left: bx - px(24.0) - px(220.0), top: r.top, right: bx - px(24.0), bottom: r.bottom };
    let enabled = Rect { left: sens.left - px(20.0) - px(84.0), top: r.top, right: sens.left - px(20.0), bottom: r.bottom };
    RowParts {
        preview,
        info: Rect { left: preview.right + px(16.0), top: r.top, right: enabled.left - px(16.0), bottom: r.bottom },
        enabled,
        switch: Rect { left: enabled.left, top: r.top + px(26.0), right: enabled.right, bottom: r.top + px(54.0) },
        sens,
        slider: Rect { left: sens.left, top: r.top + px(26.0), right: sens.right, bottom: r.top + px(54.0) },
        action: button(0),
        rerecord: button(1),
        delete: button(2),
    }
}

impl Studio {
    fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    fn max_scroll(&self) -> i32 {
        (self.layout.content_h - self.layout.height).max(0)
    }

    fn hit_at(&self, x: i32, y: i32) -> Option<Hit> {
        let y = y + self.scroll;
        self.layout.hits.iter().find(|(_, r)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).map(|(h, _)| *h)
    }

    fn rect_of(&self, hit: Hit) -> Option<Rect> {
        self.layout.hits.iter().find(|(h, _)| *h == hit).map(|(_, r)| *r)
    }

    fn update_hover(&mut self) {
        if self.drag.is_none() {
            self.hovered = self.mouse.and_then(|(x, y)| self.hit_at(x, y));
        }
    }

    /// A slider's value, live while it is dragged.
    fn slider_value(&self, slider: Slider) -> Option<f32> {
        if let Some(d) = self.drag
            && d.slider == slider
        {
            return Some(d.value);
        }
        match slider {
            Slider::Tolerance => Some(self.settings.tolerance),
            Slider::Pause => Some(self.settings.pause_ms as f32),
            Slider::Cooldown => Some(self.settings.cooldown_ms as f32),
            Slider::Sensitivity(i) => self.gestures.get(i).map(|g| g.sensitivity),
        }
    }

    /// The slider value under client x.
    fn slider_value_at(&self, slider: Slider, x: i32) -> Option<f32> {
        let r = self.rect_of(Hit::Slider(slider))?;
        let knob = self.px(8.0);
        let t = (x - r.left - knob) as f32 / (r.width() - knob * 2).max(1) as f32;
        Some(slider.value_at(t))
    }

    fn tolerance(&self) -> f32 {
        self.slider_value(Slider::Tolerance).unwrap_or(self.settings.tolerance)
    }

    fn pause_ms(&self) -> u32 {
        self.slider_value(Slider::Pause).map_or(self.settings.pause_ms, |v| v.round() as u32)
    }

    fn layout(&mut self, w: i32, h: i32) {
        let scale = self.scale;
        let px = move |v: f32| (v * scale).round() as i32;
        let mut l = Layout { height: h, ..Layout::default() };
        let (pad, inner) = (px(PAD), px(INNER));
        let left = pad;
        let right = (w - pad).max(left + px(400.0));
        l.header = Rect { left, top: px(14.0), right, bottom: px(14.0) + px(52.0) };

        // Settings: the two segmented controls side by side (their labels
        // need the room), the three sliders under them, then the HUD switch.
        let top = l.header.bottom + px(10.0);
        let (cl, cr, gap) = (left + inner, right - inner, px(20.0));
        let row1 = top + inner + px(30.0);
        let row2 = row1 + px(CELL_H) + px(10.0);
        let half = (cr - cl - gap) / 2;
        let third = (cr - cl - gap * 2) / 3;
        let widths1 = [half, cr - cl - gap - half];
        let widths2 = [third, third, cr - cl - gap * 2 - third * 2];
        let mut x = cl;
        for (i, cw) in widths1.iter().enumerate() {
            l.cells[i] = Rect { left: x, top: row1, right: x + cw, bottom: row1 + px(CELL_H) };
            x += cw + gap;
        }
        x = cl;
        for (i, cw) in widths2.iter().enumerate() {
            l.cells[2 + i] = Rect { left: x, top: row2, right: x + cw, bottom: row2 + px(CELL_H) };
            x += cw + gap;
        }
        let row3 = row2 + px(CELL_H) + px(12.0);
        l.hud = Rect { left: cl, top: row3, right: cr, bottom: row3 + px(28.0) };
        l.settings = Rect { left, top, right, bottom: l.hud.bottom + inner };
        let control = |c: Rect| Rect { left: c.left, top: c.top + px(40.0), right: c.right, bottom: c.top + px(68.0) };
        let segments = |c: Rect, n: usize| -> Vec<Rect> {
            let r = control(c);
            let sw = r.width() / n as i32;
            (0..n as i32)
                .map(|i| Rect {
                    left: r.left + i * sw,
                    top: r.top,
                    right: if i == n as i32 - 1 { r.right } else { r.left + (i + 1) * sw },
                    bottom: r.bottom,
                })
                .collect()
        };
        for (i, r) in segments(l.cells[CELL_TRIGGER], Trigger::ALL.len()).into_iter().enumerate() {
            l.hits.push((Hit::Trigger(i), r));
        }
        for (i, r) in segments(l.cells[CELL_MODE], Mode::ALL.len()).into_iter().enumerate() {
            l.hits.push((Hit::Mode(i), r));
        }
        l.hits.push((Hit::Hud, Rect { right: (l.hud.left + px(170.0)).min(l.hud.right), ..l.hud }));
        l.hits.push((Hit::Slider(Slider::Tolerance), control(l.cells[CELL_STRICT])));
        l.hits.push((Hit::Slider(Slider::Pause), control(l.cells[CELL_PAUSE])));
        l.hits.push((Hit::Slider(Slider::Cooldown), control(l.cells[CELL_COOLDOWN])));

        // Gestures.
        let top = l.settings.bottom + px(16.0);
        l.gestures_head = Rect { left: left + inner, top: top + inner, right: right - inner, bottom: top + inner + px(38.0) };
        let head = l.gestures_head;
        l.hits.push((
            Hit::Record,
            Rect { left: head.right - px(190.0), top: head.top + px(4.0), right: head.right, bottom: head.top + px(34.0) },
        ));
        l.columns = Rect { left: head.left, top: head.bottom + px(8.0), right: head.right, bottom: head.bottom + px(26.0) };
        let mut y = l.columns.bottom + px(4.0);
        for i in 0..self.gestures.len() {
            let row = Rect { left: head.left, top: y, right: head.right, bottom: y + px(ROW_H) };
            let p = row_parts(row, px);
            l.hits.push((Hit::Enabled(i), p.switch));
            l.hits.push((Hit::Slider(Slider::Sensitivity(i)), p.slider));
            l.hits.push((Hit::Action(i), p.action));
            l.hits.push((Hit::Rerecord(i), p.rerecord));
            l.hits.push((Hit::Delete(i), p.delete));
            l.rows.push(row);
            y = row.bottom + px(8.0);
        }
        if self.gestures.is_empty() {
            let empty = Rect { left: head.left, top: head.bottom + px(12.0), right: head.right, bottom: head.bottom + px(172.0) };
            let cx = (empty.left + empty.right) / 2;
            l.hits.push((
                Hit::RecordFirst,
                Rect { left: cx - px(120.0), top: empty.bottom - px(50.0), right: cx + px(120.0), bottom: empty.bottom - px(18.0) },
            ));
            l.empty = Some(empty);
            y = empty.bottom + px(8.0);
        }
        l.gestures = Rect { left, top, right, bottom: y - px(8.0) + inner };

        // Footer.
        let top = l.gestures.bottom + px(12.0);
        l.footer = Rect { left, top, right, bottom: top + px(40.0) };
        l.hits.push((
            Hit::OpenFolder,
            Rect { left: right - px(120.0), top: top + px(5.0), right, bottom: top + px(35.0) },
        ));
        l.content_h = l.footer.bottom + pad;
        self.layout = l;
    }

    // ---- Painting -------------------------------------------------------

    unsafe fn paint(&self, hdc: HDC, w: i32, h: i32) {
        unsafe {
            SetViewportOrgEx(hdc, 0, -self.scroll, null_mut());
            fill(hdc, Rect { left: 0, top: self.scroll, right: w, bottom: self.scroll + h }, BG);
            self.paint_header(hdc);
            self.paint_settings(hdc);
            self.paint_gestures(hdc);
            self.paint_footer(hdc);
            SetViewportOrgEx(hdc, 0, 0, null_mut());
            // A thin scroll position bar when the content is taller.
            let content = self.layout.content_h;
            if content > h && h > 0 {
                let track = Rect { left: w - self.px(6.0), top: self.px(4.0), right: w - self.px(2.0), bottom: h - self.px(4.0) };
                let thumb_h = (track.height() as i64 * h as i64 / content as i64) as i32;
                let thumb_h = thumb_h.max(self.px(24.0)).min(track.height());
                let top = track.top
                    + ((track.height() - thumb_h) as i64 * self.scroll as i64 / self.max_scroll().max(1) as i64) as i32;
                round_fill(hdc, Rect { top, bottom: top + thumb_h, ..track }, self.px(4.0), SWITCH_OFF);
            }
        }
    }

    unsafe fn paint_header(&self, hdc: HDC) {
        let r = self.layout.header;
        let f = &self.fonts;
        let enabled = self.gestures.iter().filter(|g| g.enabled).count();
        let title = Rect { bottom: r.top + self.px(30.0), ..r };
        let status = format!(
            "{} · {} enabled · record button: {}",
            plural(self.gestures.len(), "gesture", "gestures"),
            enabled,
            self.settings.trigger.label()
        );
        unsafe {
            text(hdc, f.title, TEXT, "Gesture Studio", title, DT_LEFT);
            text(hdc, f.small, TEXT_DIM, &status, title, DT_RIGHT);
            let mut line = explanation(self.settings.trigger, self.settings.mode, self.pause_ms());
            if !self.gestures.is_empty() && enabled == 0 {
                line.push_str(" (Every gesture is switched off right now.)");
            }
            text(hdc, f.body, TEXT_SOFT, &line, Rect { top: r.top + self.px(30.0), ..r }, DT_LEFT);
        }
    }

    unsafe fn paint_settings(&self, hdc: HDC) {
        let l = &self.layout;
        let f = &self.fonts;
        let s = &self.settings;
        let inner = self.px(INNER);
        unsafe {
            round_fill(hdc, l.settings, self.px(10.0), PANEL);
            let head = Rect {
                left: l.settings.left + inner,
                top: l.settings.top + inner - self.px(4.0),
                right: l.settings.right - inner,
                bottom: l.settings.top + inner + self.px(22.0),
            };
            text(hdc, f.heading, TEXT, "Recording & matching", head, DT_LEFT);
            text(hdc, f.small, TEXT_FAINT, "Saved as you change them", head, DT_RIGHT);

            // Trigger.
            let c = l.cells[CELL_TRIGGER];
            self.cell_head(hdc, c, "Record button", None, "Starts a drawing in the recorder, from where the cursor is", false);
            let items: Vec<(Hit, &str, bool)> =
                Trigger::ALL.iter().enumerate().map(|(i, t)| (Hit::Trigger(i), t.label(), *t == s.trigger)).collect();
            self.segments(hdc, &items);
            let note = "Only taken over while the recorder is open. The left button in the box works too.";
            text(hdc, f.small, TEXT_DIM, note, self.note_rect(c), DT_LEFT);

            // Mode.
            let c = l.cells[CELL_MODE];
            self.cell_head(hdc, c, "Record mode", None, "How the record button is used", false);
            let items: Vec<(Hit, &str, bool)> =
                Mode::ALL.iter().enumerate().map(|(i, m)| (Hit::Mode(i), m.label(), *m == s.mode)).collect();
            self.segments(hdc, &items);
            let note = match s.mode {
                Mode::Click => "Rest the cursor to finish.",
                Mode::Hold => "Let go of the button to finish.",
                Mode::Both => "Rest the cursor or let go, whichever comes first.",
            };
            text(hdc, f.small, TEXT_DIM, note, self.note_rect(c), DT_LEFT);

            // Live HUD, on its own line under a faint rule.
            let hud = l.hud;
            let rule = hud.top - self.px(7.0);
            line(hdc, hud.left, rule, hud.right, rule, GRID, 1);
            if let Some(r) = self.rect_of(Hit::Hud) {
                let hot = self.hovered == Some(Hit::Hud);
                self.switch(hdc, r, s.hud, hot, false);
            }
            let label = Rect { left: hud.left + self.px(90.0), ..hud };
            text(hdc, f.label, TEXT, "HUD", label, DT_LEFT);
            let desc = Rect { left: hud.left + self.px(180.0), ..hud };
            text(hdc, f.small, TEXT_DIM, "Show the trail and match scores when a gesture runs or nearly matches", desc, DT_LEFT);

            // Match strictness.
            let c = l.cells[CELL_STRICT];
            let tol = self.tolerance();
            let needs = format!("needs {:.0}% similarity", gestures::required_score(tol, 1.0));
            self.cell_head(hdc, c, "Match strictness", Some(&needs), "How closely a drawing must match its recording", false);
            self.slider(hdc, Slider::Tolerance, false);
            self.end_labels(hdc, c, "Strict", &format!("×{tol:.2}"), "Loose", false);

            // Pause to finish (only clicked gestures end with a pause).
            let c = l.cells[CELL_PAUSE];
            let unused = s.mode == Mode::Hold;
            let desc = if unused { "Not used in Hold mode" } else { "Resting this long ends a clicked recording" };
            self.cell_head(hdc, c, "Pause to finish", Some(&format!("{} ms", self.pause_ms())), desc, unused);
            self.slider(hdc, Slider::Pause, unused);
            self.end_labels(hdc, c, &format!("{} ms", PAUSE_RANGE.0), "", &format!("{} ms", PAUSE_RANGE.1), unused);

            // Cooldown.
            let c = l.cells[CELL_COOLDOWN];
            let cd = self.slider_value(Slider::Cooldown).unwrap_or(0.0).round() as u32;
            let value = if cd == 0 { "Off".to_string() } else { format!("{cd} ms") };
            self.cell_head(hdc, c, "Cooldown", Some(&value), "A gesture can't fire again this soon", false);
            self.slider(hdc, Slider::Cooldown, false);
            self.end_labels(hdc, c, "Off", "", &format!("{} ms", COOLDOWN_RANGE.1), false);
        }
    }

    fn note_rect(&self, cell: Rect) -> Rect {
        Rect { top: cell.top + self.px(68.0), bottom: cell.top + self.px(84.0), ..cell }
    }

    /// A setting's label (with its value on the right) and description.
    unsafe fn cell_head(&self, hdc: HDC, c: Rect, label: &str, value: Option<&str>, desc: &str, dim: bool) {
        let f = &self.fonts;
        let line = Rect { bottom: c.top + self.px(18.0), ..c };
        unsafe {
            text(hdc, f.label, if dim { TEXT_DIM } else { TEXT }, label, line, DT_LEFT);
            if let Some(v) = value {
                text(hdc, f.label, if dim { TEXT_DIM } else { TEXT }, v, line, DT_RIGHT);
            }
            let line = Rect { top: c.top + self.px(18.0), bottom: c.top + self.px(36.0), ..c };
            text(hdc, f.small, if dim { TEXT_FAINT } else { TEXT_DIM }, desc, line, DT_LEFT);
        }
    }

    /// Small labels under a slider: its ends, and something in the middle.
    unsafe fn end_labels(&self, hdc: HDC, cell: Rect, left: &str, middle: &str, right: &str, dim: bool) {
        let r = self.note_rect(cell);
        let color = if dim { TEXT_FAINT } else { TEXT_DIM };
        unsafe {
            text(hdc, self.fonts.small, color, left, r, DT_LEFT);
            text(hdc, self.fonts.small, color, middle, r, DT_CENTER);
            text(hdc, self.fonts.small, color, right, r, DT_RIGHT);
        }
    }

    unsafe fn segments(&self, hdc: HDC, items: &[(Hit, &str, bool)]) {
        let rects: Vec<Rect> = items.iter().filter_map(|(h, _, _)| self.rect_of(*h)).collect();
        let Some(first) = rects.first() else { return };
        let outer = rects.iter().fold(*first, |a, r| a.union(r));
        unsafe {
            round_fill(hdc, outer, self.px(8.0), INSET);
            for (hit, label, selected) in items {
                let Some(r) = self.rect_of(*hit) else { continue };
                let r = inset(r, self.px(3.0), self.px(3.0));
                let hot = self.hovered == Some(*hit);
                let color = if *selected {
                    round_fill(hdc, r, self.px(6.0), if hot { lighten(self.accent, 0.15) } else { self.accent });
                    on_accent(self.accent)
                } else if hot {
                    round_fill(hdc, r, self.px(6.0), BUTTON_HOT);
                    TEXT
                } else {
                    TEXT_DIM
                };
                let font = if *selected { self.fonts.label } else { self.fonts.body };
                text(hdc, font, color, label, inset(r, self.px(4.0), 0), DT_CENTER);
            }
        }
    }

    /// A slider in its hit rectangle: track, filled part, ticks, default
    /// mark and knob.
    unsafe fn slider(&self, hdc: HDC, slider: Slider, dim: bool) {
        let Some(r) = self.rect_of(Hit::Slider(slider)) else { return };
        let Some(value) = self.slider_value(slider) else { return };
        let hot = self.hovered == Some(Hit::Slider(slider));
        let dragging = self.drag.is_some_and(|d| d.slider == slider);
        let knob = self.px(8.0);
        let cy = (r.top + r.bottom) / 2;
        let (x0, x1) = (r.left + knob, r.right - knob);
        let at = |t: f32| x0 + ((x1 - x0) as f32 * t).round() as i32;
        let kx = at(slider.fraction(value));
        let fill_color = if dim { mix(self.accent, PANEL, 0.6) } else { self.accent };
        unsafe {
            for i in 0..=4 {
                let x = at(i as f32 / 4.0);
                line(hdc, x, cy + self.px(6.0), x, cy + self.px(9.0), TRACK, 1);
            }
            let dx = at(slider.fraction(slider.default_value()));
            line(hdc, dx, cy - self.px(10.0), dx, cy - self.px(6.0), TEXT_FAINT, self.px(2.0).max(1));
            let track = Rect { left: x0, top: cy - self.px(2.0), right: x1, bottom: cy + self.px(2.0) };
            round_fill(hdc, track, self.px(4.0), TRACK);
            round_fill(hdc, Rect { right: kx, ..track }, self.px(4.0), fill_color);
            let radius = if hot || dragging { knob } else { knob - self.px(1.0) };
            if !dim && (hot || dragging) {
                ellipse_fill(hdc, kx, cy, radius + self.px(3.0), mix(self.accent, PANEL, 0.55));
            }
            ellipse_fill(hdc, kx, cy, radius, if dim { TEXT_DIM } else { TEXT });
        }
    }

    /// An on/off switch at the left of `r`, with its state beside it.
    unsafe fn switch(&self, hdc: HDC, r: Rect, on: bool, hot: bool, dim: bool) {
        let cy = (r.top + r.bottom) / 2;
        let (w, h) = (self.px(38.0), self.px(20.0));
        let track = Rect { left: r.left, top: cy - h / 2, right: r.left + w, bottom: cy - h / 2 + h };
        let color = match (on, hot) {
            (true, false) => self.accent,
            (true, true) => lighten(self.accent, 0.15),
            (false, false) => SWITCH_OFF,
            (false, true) => lighten(SWITCH_OFF, 0.15),
        };
        let color = if dim { mix(color, PANEL, 0.4) } else { color };
        let knob_r = h / 2 - self.px(3.0);
        let kx = if on { track.right - h / 2 } else { track.left + h / 2 };
        unsafe {
            round_fill(hdc, track, h, color);
            ellipse_fill(hdc, kx, cy, knob_r, if on { on_accent(self.accent) } else { TEXT_SOFT });
            let label = Rect { left: track.right + self.px(10.0), ..r };
            text(hdc, self.fonts.label, if on { TEXT } else { TEXT_DIM }, if on { "On" } else { "Off" }, label, DT_LEFT);
        }
    }

    unsafe fn button(&self, hdc: HDC, hit: Hit, label: &str, kind: Kind) {
        let Some(r) = self.rect_of(hit) else { return };
        let hot = self.hovered == Some(hit);
        let (bg, fg) = match kind {
            Kind::Normal => (if hot { BUTTON_HOT } else { BUTTON }, TEXT),
            Kind::Primary => (if hot { lighten(self.accent, 0.18) } else { self.accent }, on_accent(self.accent)),
            Kind::Danger => (if hot { DANGER } else { BUTTON }, if hot { TEXT } else { DANGER }),
        };
        unsafe {
            round_fill(hdc, r, self.px(6.0), bg);
            text(hdc, self.fonts.label, fg, label, inset(r, self.px(6.0), 0), DT_CENTER);
        }
    }

    unsafe fn paint_gestures(&self, hdc: HDC) {
        let l = &self.layout;
        let f = &self.fonts;
        let head = l.gestures_head;
        unsafe {
            round_fill(hdc, l.gestures, self.px(10.0), PANEL);
            let title = Rect { bottom: head.top + self.px(22.0), ..head };
            text(hdc, f.heading, TEXT, &format!("Gestures ({})", self.gestures.len()), title, DT_LEFT);
            let sub = Rect { top: head.top + self.px(22.0), right: head.right - self.px(200.0), ..head };
            text(
                hdc,
                f.small,
                TEXT_DIM,
                "The best match above its required score runs. Dot = start, arrow = end. Switched-off gestures never match.",
                sub,
                DT_LEFT,
            );
            self.button(hdc, Hit::Record, "+ Record new gesture", Kind::Primary);

            if !self.gestures.is_empty() {
                let probe = Rect { bottom: l.columns.top + self.px(ROW_H), ..l.columns };
                let p = row_parts(probe, |v| self.px(v));
                let cap = |x: i32, s: &str| {
                    let r = Rect { left: x, right: x + self.px(200.0), ..l.columns };
                    text(hdc, f.small, TEXT_FAINT, s, r, DT_LEFT);
                };
                cap(p.preview.left + self.px(12.0), "SHAPE");
                cap(p.info.left + self.px(12.0), "ACTION");
                cap(p.enabled.left + self.px(12.0), "ENABLED");
                cap(p.sens.left + self.px(12.0), "SENSITIVITY");
                cap(p.action.left + self.px(12.0), "MANAGE");
            }
            for (i, (g, row)) in self.gestures.iter().zip(&l.rows).enumerate() {
                self.paint_row(hdc, i, g, *row);
            }
            if let Some(e) = l.empty {
                round_fill(hdc, e, self.px(8.0), ROW);
                let line = |top: f32, h: f32| Rect { top: e.top + self.px(top), bottom: e.top + self.px(top + h), ..e };
                text(hdc, f.heading, TEXT, "No gestures yet", line(18.0, 24.0), DT_CENTER);
                text(
                    hdc,
                    f.body,
                    TEXT_DIM,
                    "Record one: draw the shape three times in the box that opens, then pick what it should do.",
                    line(46.0, 20.0),
                    DT_CENTER,
                );
                let after = format!("Then: {}", explanation(self.settings.trigger, self.settings.mode, self.pause_ms()));
                text(hdc, f.body, TEXT_DIM, &after, line(68.0, 20.0), DT_CENTER);
                self.button(hdc, Hit::RecordFirst, "Record your first gesture", Kind::Primary);
            }
        }
    }

    unsafe fn paint_row(&self, hdc: HDC, i: usize, g: &Gesture, row: Rect) {
        let f = &self.fonts;
        let p = row_parts(row, |v| self.px(v));
        let off = !g.enabled;
        let capturing = self.capturing == Some(i);
        let sens = self.slider_value(Slider::Sensitivity(i)).unwrap_or(g.sensitivity);
        let needs = gestures::required_score(self.tolerance(), sens);
        unsafe {
            if capturing {
                round_fill(hdc, inflate(row, self.px(2.0)), self.px(10.0), self.accent);
            }
            round_fill(hdc, row, self.px(8.0), if off { ROW_OFF } else { ROW });

            round_fill(hdc, p.preview, self.px(6.0), INSET);
            self.paint_shape(hdc, p.preview, g, off);

            // What it does and how it was recorded.
            let info = p.info;
            let line = |top: f32, h: f32| Rect { top: info.top + self.px(top), bottom: info.top + self.px(top + h), ..info };
            let label = format!("{}{}", g.action.label(), if off { "  (off)" } else { "" });
            text(hdc, f.heading, if off { TEXT_DIM } else { TEXT }, &label, line(0.0, 24.0), DT_LEFT);
            let avg = if g.samples.is_empty() {
                0.0
            } else {
                g.samples.iter().map(|s| s.size).sum::<f32>() / g.samples.len() as f32
            };
            let details = format!(
                "{} · avg size {avg:.0} px · needs {needs:.0}%",
                plural(g.samples.len(), "sample", "samples")
            );
            text(hdc, f.small, if off { TEXT_FAINT } else { TEXT_DIM }, &details, line(26.0, 18.0), DT_LEFT);
            if capturing {
                text(hdc, f.label, WARN, "Press the keys… (Esc cancels)", line(46.0, 20.0), DT_LEFT);
            } else {
                text(hdc, f.small, if off { TEXT_FAINT } else { TEXT_SOFT }, &action_detail(g.action), line(46.0, 18.0), DT_LEFT);
            }
            text(hdc, f.mono, TEXT_FAINT, &format!("#{}", i + 1), line(64.0, 16.0), DT_LEFT);

            // Enabled.
            self.switch(hdc, p.switch, g.enabled, self.hovered == Some(Hit::Enabled(i)), false);

            // Sensitivity.
            let top = Rect { bottom: p.sens.top + self.px(22.0), ..p.sens };
            let dim = if off { TEXT_DIM } else { TEXT };
            text(hdc, f.label, dim, &format!("×{sens:.2}"), top, DT_LEFT);
            text(hdc, f.small, TEXT_DIM, &format!("needs {needs:.0}%"), top, DT_RIGHT);
            self.slider(hdc, Slider::Sensitivity(i), off);
            let ends = Rect { top: p.sens.top + self.px(56.0), bottom: p.sens.top + self.px(72.0), ..p.sens };
            text(hdc, f.small, TEXT_FAINT, "Strict", ends, DT_LEFT);
            text(hdc, f.small, TEXT_FAINT, "Loose", ends, DT_RIGHT);

            // Buttons.
            self.button(hdc, Hit::Action(i), if capturing { "Cancel" } else { "Action…" }, Kind::Normal);
            self.button(hdc, Hit::Rerecord(i), "Re-record", Kind::Normal);
            self.button(hdc, Hit::Delete(i), "Delete", Kind::Danger);
        }
    }

    /// The recorded samples fitted into `r`: the first one thicker, with a dot
    /// where it starts and an arrowhead where it ends.
    unsafe fn paint_shape(&self, hdc: HDC, r: Rect, g: &Gesture, off: bool) {
        let points = g.samples.iter().flat_map(|s| s.points.iter());
        let (min_x, min_y, max_x, max_y) = points
            .fold((f32::MAX, f32::MAX, f32::MIN, f32::MIN), |b, &(x, y)| (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y)));
        unsafe {
            if min_x > max_x {
                text(hdc, self.fonts.small, TEXT_FAINT, "no samples", r, DT_CENTER);
                return;
            }
            let (cx, cy) = ((r.left + r.right) as f32 / 2.0, (r.top + r.bottom) as f32 / 2.0);
            // Faint guides through the middle.
            line(hdc, r.left + self.px(6.0), cy as i32, r.right - self.px(6.0), cy as i32, GRID, 1);
            line(hdc, cx as i32, r.top + self.px(6.0), cx as i32, r.bottom - self.px(6.0), GRID, 1);

            let area = inset(r, self.px(14.0), self.px(12.0));
            let k = (area.width() as f32 / (max_x - min_x).max(1e-3)).min(area.height() as f32 / (max_y - min_y).max(1e-3));
            let (mx, my) = ((min_x + max_x) / 2.0, (min_y + max_y) / 2.0);
            let to = |&(x, y): &(f32, f32)| POINT { x: (cx + (x - mx) * k).round() as i32, y: (cy + (y - my) * k).round() as i32 };
            let main = if off { TEXT_DIM } else { self.accent };
            let faint = if off { TEXT_FAINT } else { mix(self.accent, INSET, 0.55) };

            // The other samples underneath, so the first stays readable.
            for s in g.samples.iter().skip(1) {
                let pts: Vec<POINT> = s.points.iter().map(to).collect();
                polyline(hdc, &pts, faint, self.px(1.0).max(1));
            }
            let Some(first) = g.samples.first() else { return };
            let pts: Vec<POINT> = first.points.iter().map(to).collect();
            polyline(hdc, &pts, main, self.px(2.0).max(2));
            if let Some(start) = pts.first() {
                ellipse_fill(hdc, start.x, start.y, self.px(3.5).max(2), if off { TEXT_DIM } else { TEXT });
            }
            // The arrow points along the last few pixels of the path.
            if let Some(end) = pts.last() {
                let back = pts.iter().rev().find(|p| {
                    let (dx, dy) = ((end.x - p.x) as f32, (end.y - p.y) as f32);
                    dx * dx + dy * dy >= (self.px(6.0) as f32).powi(2)
                });
                if let Some(back) = back {
                    let (dx, dy) = ((end.x - back.x) as f32, (end.y - back.y) as f32);
                    let len = (dx * dx + dy * dy).sqrt();
                    let (ux, uy) = (dx / len, dy / len);
                    let a = self.px(9.0) as f32;
                    let (ex, ey) = (end.x as f32, end.y as f32);
                    let tip = POINT { x: (ex + ux * a * 0.45) as i32, y: (ey + uy * a * 0.45) as i32 };
                    let (bx, by) = (ex - ux * a * 0.6, ey - uy * a * 0.6);
                    let side = a * 0.5;
                    let tri = [
                        tip,
                        POINT { x: (bx - uy * side) as i32, y: (by + ux * side) as i32 },
                        POINT { x: (bx + uy * side) as i32, y: (by - ux * side) as i32 },
                    ];
                    polygon_fill(hdc, &tri, main);
                }
            }
        }
    }

    unsafe fn paint_footer(&self, hdc: HDC) {
        let r = self.layout.footer;
        let text_r = Rect { right: r.right - self.px(132.0), ..r };
        let half = r.top + r.height() / 2;
        unsafe {
            text(hdc, self.fonts.mono, TEXT_DIM, &format!("gestures  {}", self.files[0]), Rect { bottom: half, ..text_r }, DT_LEFT);
            text(hdc, self.fonts.mono, TEXT_DIM, &format!("settings  {}", self.files[1]), Rect { top: half, ..text_r }, DT_LEFT);
            self.button(hdc, Hit::OpenFolder, "Open folder", Kind::Normal);
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Normal,
    Primary,
    Danger,
}

// ---- Drawing helpers ------------------------------------------------------

fn inset(r: Rect, dx: i32, dy: i32) -> Rect {
    Rect { left: r.left + dx, top: r.top + dy, right: r.right - dx, bottom: r.bottom - dy }
}

fn inflate(r: Rect, d: i32) -> Rect {
    inset(r, -d, -d)
}

fn channels(c: COLORREF) -> (f32, f32, f32) {
    ((c & 0xFF) as f32, ((c >> 8) & 0xFF) as f32, ((c >> 16) & 0xFF) as f32)
}

/// `a` moved fraction `t` of the way to `b`.
fn mix(a: COLORREF, b: COLORREF, t: f32) -> COLORREF {
    let ((ar, ag, ab), (br, bg, bb)) = (channels(a), channels(b));
    let m = |x: f32, y: f32| (x + (y - x) * t).round().clamp(0.0, 255.0) as u8;
    rgb(m(ar, br), m(ag, bg), m(ab, bb))
}

fn lighten(c: COLORREF, t: f32) -> COLORREF {
    mix(c, rgb(255, 255, 255), t)
}

/// Text color that reads on the accent (some accents are light).
fn on_accent(accent: COLORREF) -> COLORREF {
    let (r, g, b) = channels(accent);
    if 0.299 * r + 0.587 * g + 0.114 * b > 160.0 { rgb(20, 22, 26) } else { rgb(255, 255, 255) }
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
        RoundRect(hdc, r.left, r.top, r.right + 1, r.bottom + 1, radius, radius);
        SelectObject(hdc, old_pen);
        SelectObject(hdc, old_brush);
        DeleteObject(brush);
    }
}

unsafe fn ellipse_fill(hdc: HDC, cx: i32, cy: i32, radius: i32, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        let old_brush = SelectObject(hdc, brush);
        let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
        Ellipse(hdc, cx - radius, cy - radius, cx + radius + 1, cy + radius + 1);
        SelectObject(hdc, old_pen);
        SelectObject(hdc, old_brush);
        DeleteObject(brush);
    }
}

unsafe fn polygon_fill(hdc: HDC, pts: &[POINT], color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        let old_brush = SelectObject(hdc, brush);
        let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
        Polygon(hdc, pts.as_ptr(), pts.len() as i32);
        SelectObject(hdc, old_pen);
        SelectObject(hdc, old_brush);
        DeleteObject(brush);
    }
}

unsafe fn polyline(hdc: HDC, pts: &[POINT], color: COLORREF, width: i32) {
    if pts.len() < 2 {
        return;
    }
    unsafe {
        let pen = CreatePen(PS_SOLID, width, color);
        let old = SelectObject(hdc, pen);
        Polyline(hdc, pts.as_ptr(), pts.len() as i32);
        SelectObject(hdc, old);
        DeleteObject(pen);
    }
}

unsafe fn line(hdc: HDC, x0: i32, y0: i32, x1: i32, y1: i32, color: COLORREF, width: i32) {
    unsafe {
        let pen = CreatePen(PS_SOLID, width, color);
        let old = SelectObject(hdc, pen);
        MoveToEx(hdc, x0, y0, null_mut());
        LineTo(hdc, x1, y1);
        SelectObject(hdc, old);
        DeleteObject(pen);
    }
}

unsafe fn text(hdc: HDC, font: HFONT, color: COLORREF, s: &str, r: Rect, align: u32) {
    if s.is_empty() {
        return;
    }
    unsafe {
        let old = SelectObject(hdc, font);
        SetBkMode(hdc, TRANSPARENT as _);
        SetTextColor(hdc, color);
        let mut rc = r.to_win();
        DrawTextW(hdc, wide(s).as_ptr(), -1, &mut rc, align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
        SelectObject(hdc, old);
    }
}

// ---- Window procedure -----------------------------------------------------

unsafe extern "system" fn studio_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            unsafe {
                let mut ps: PAINTSTRUCT = zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc: RECT = zeroed();
                GetClientRect(hwnd, &mut rc);
                let (w, h) = (rc.right, rc.bottom);
                if w > 0 && h > 0 {
                    let mem = CreateCompatibleDC(hdc);
                    let bmp = CreateCompatibleBitmap(hdc, w, h);
                    let old = SelectObject(mem, bmp);
                    let painted = STUDIO.with(|s| {
                        if let Ok(s) = s.try_borrow()
                            && let Some(s) = s.as_ref()
                        {
                            s.paint(mem, w, h);
                            true
                        } else {
                            false
                        }
                    });
                    if !painted {
                        fill(mem, Rect { left: 0, top: 0, right: w, bottom: h }, BG);
                    }
                    BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
                    SelectObject(mem, old);
                    DeleteObject(bmp);
                    DeleteDC(mem);
                }
                EndPaint(hwnd, &ps);
            }
            0
        }
        WM_SIZE => {
            relayout();
            0
        }
        WM_GETMINMAXINFO => {
            let info = lparam as *mut MINMAXINFO;
            if !info.is_null() {
                let scale = SCALE.get();
                unsafe {
                    (*info).ptMinTrackSize.x = (MIN_W * scale).round() as i32;
                    (*info).ptMinTrackSize.y = (MIN_H * scale).round() as i32;
                }
            }
            0
        }
        WM_DPICHANGED => {
            // Moved to a monitor with another scale: new fonts, the size
            // Windows suggests, and a fresh layout.
            let scale = (wparam & 0xFFFF) as f32 / 96.0;
            SCALE.set(scale);
            STUDIO.with_borrow_mut(|s| {
                if let Some(s) = s.as_mut() {
                    s.fonts.delete();
                    s.fonts = Fonts::new(scale);
                    s.scale = scale;
                }
            });
            let suggested = lparam as *const RECT;
            if !suggested.is_null() {
                let r = unsafe { *suggested };
                unsafe {
                    SetWindowPos(hwnd, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            relayout();
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = win::point_from_lparam(lparam);
            let changed = STUDIO.with_borrow_mut(|s| {
                let s = s.as_mut()?;
                s.mouse = Some((x, y));
                if !s.tracking_leave {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    s.tracking_leave = unsafe { TrackMouseEvent(&mut tme) } != 0;
                }
                if let Some(d) = s.drag {
                    let v = s.slider_value_at(d.slider, x)?;
                    return (v != d.value).then(|| s.drag = Some(Drag { value: v, ..d }));
                }
                let hit = s.hit_at(x, y);
                (hit != s.hovered).then(|| s.hovered = hit)
            });
            if changed.is_some() {
                invalidate();
            }
            0
        }
        WM_MOUSELEAVE => {
            let changed = STUDIO.with_borrow_mut(|s| {
                let s = s.as_mut()?;
                s.tracking_leave = false;
                s.mouse = None;
                (s.drag.is_none() && s.hovered.is_some()).then(|| s.hovered = None)
            });
            if changed.is_some() {
                invalidate();
            }
            0
        }
        WM_LBUTTONDOWN => {
            let (x, y) = win::point_from_lparam(lparam);
            let dragging = STUDIO.with_borrow_mut(|s| {
                let s = s.as_mut()?;
                let hit = s.hit_at(x, y);
                s.pressed = hit;
                let Some(Hit::Slider(slider)) = hit else { return Some(false) };
                let value = s.slider_value_at(slider, x)?;
                s.drag = Some(Drag { slider, value });
                Some(true)
            });
            if dragging == Some(true) {
                unsafe { SetCapture(hwnd) };
                invalidate();
            }
            0
        }
        WM_LBUTTONUP => {
            let (x, y) = win::point_from_lparam(lparam);
            let (drag, click) = STUDIO
                .with_borrow_mut(|s| {
                    let s = s.as_mut()?;
                    let drag = s.drag.take();
                    let pressed = s.pressed.take();
                    let hit = s.hit_at(x, y);
                    s.update_hover();
                    Some((drag, if drag.is_none() && hit == pressed { hit } else { None }))
                })
                .unwrap_or((None, None));
            if let Some(d) = drag {
                // The drag is already taken, so WM_CAPTURECHANGED leaves it be.
                unsafe { ReleaseCapture() };
                commit(d);
            } else if let Some(hit) = click {
                activate(hit);
            }
            0
        }
        WM_CAPTURECHANGED => {
            // Capture lost mid-drag (another window took it): keep the value.
            let drag = STUDIO.with_borrow_mut(|s| s.as_mut().and_then(|s| s.drag.take()));
            if let Some(d) = drag {
                commit(d);
            }
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) & 0xFFFF) as u16 as i16 as i32;
            let step = (WHEEL_STEP * SCALE.get()).round() as i32;
            scroll_by(-delta * step / 120);
            0
        }
        WM_KEYDOWN => {
            let page = STUDIO.with_borrow(|s| s.as_ref().map_or(0, |s| s.layout.height - s.px(60.0))).max(1);
            let step = (WHEEL_STEP * SCALE.get()).round() as i32;
            match wparam as u16 {
                VK_ESCAPE => close(),
                VK_PRIOR => scroll_by(-page),
                VK_NEXT => scroll_by(page),
                VK_UP => scroll_by(-step),
                VK_DOWN => scroll_by(step),
                VK_HOME => scroll_by(i32::MIN / 2),
                VK_END => scroll_by(i32::MAX / 2),
                _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
            }
            0
        }
        WM_SETCURSOR if (lparam & 0xFFFF) as u32 == HTCLIENT => {
            let hand = STUDIO.with_borrow(|s| s.as_ref().is_some_and(|s| s.hovered.is_some() || s.drag.is_some()));
            if hand {
                unsafe { SetCursor(LoadCursorW(null_mut(), IDC_HAND)) };
                return 1;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_ACTIVATE => {
            // Waiting for keys only makes sense while the studio is in front;
            // otherwise the next key typed elsewhere would be swallowed.
            if (wparam & 0xFFFF) as u32 == WA_INACTIVE {
                cancel_capture();
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_APP_REFRESH => {
            refresh();
            0
        }
        WM_DESTROY => {
            let studio = STUDIO.with_borrow_mut(|s| s.take());
            WINDOW.set(null_mut());
            if let Some(s) = studio {
                if s.capturing.is_some() {
                    hooks::set_capture_keys(false);
                }
                s.fonts.delete();
            }
            log!("gesture studio: closed");
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
