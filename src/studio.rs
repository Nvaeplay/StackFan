//! Gesture Studio (tray menu > Gesture Studio): one window for everything
//! about mouse gestures.
//!
//! - The header says, in one sentence built from the settings, how gestures
//!   are used and recorded right now.
//! - "Recording & matching" holds the gesture settings: which button starts a
//!   drawing in the recorder, click or hold, how strict matching is, the pause
//!   that ends a clicked drawing, the cooldown and the HUD. Changes save at once
//!   (sliders when the mouse is let go).
//! - "Built-in gestures" has an on/off switch for each gesture StackFan always
//!   knows (open the fan, close, fan gesture on/off). Their actions are fixed.
//! - "Gestures" lists every recorded gesture with a preview of its shape (dot
//!   at the start, arrow at the end), what it does, an on/off switch, its own
//!   sensitivity, and buttons to change the action, draw it again or delete it.
//! - The footer shows where both files live.
//!
//! It is an ordinary top-level window (taskbar button, Alt+Tab, its own close
//! button), custom painted into a back buffer (GDI ClearType text, antialiased
//! GDI+ shapes; see smooth.rs), sized for the monitor it opens on and rescaled
//! if it moves to one with another DPI. Everything is laid out in "content"
//! coordinates; the mouse wheel and keys glide the content when the window is
//! shorter than it. A short timer runs only while something moves.
//!
//! Picking "Key combination…" for an action turns on key capture in the
//! keyboard hook: the next key combination pressed anywhere comes back through
//! `on_key` instead of reaching the focused program.

use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::Instant;

use windows_sys::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, ClientToScreen, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateFontW, CreatePen, CreateSolidBrush, DEFAULT_CHARSET, DT_CENTER, DT_END_ELLIPSIS,
    DT_LEFT, DT_NOCLIP, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint,
    FF_SWISS, FW_NORMAL, FillRect, GetMonitorInfoW, HDC, HFONT, InvalidateRect, LineTo, MONITOR_DEFAULTTONEAREST,
    MONITORINFO, MonitorFromPoint, MoveToEx, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, SRCCOPY, SelectObject,
    SetBkMode, SetTextColor, SetViewportOrgEx, TRANSPARENT, VARIABLE_PITCH,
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
    IDYES, IsIconic, KillTimer, LR_DEFAULTCOLOR, LoadCursorW, MB_ICONQUESTION, MB_YESNO, MF_CHECKED, MF_GRAYED, MF_POPUP,
    MF_SEPARATOR, MF_STRING, MINMAXINFO, MessageBoxW, PostMessageW, SM_CXICON, SM_CXSMICON, SPI_GETCLIENTAREAANIMATION,
    SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetCursor, SetForegroundWindow,
    SetTimer, SetWindowPos, ShowWindow, SystemParametersInfoW, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TPM_TOPALIGN, TrackPopupMenu, WA_INACTIVE, WM_ACTIVATE,
    WM_APP, WM_CAPTURECHANGED, WM_DESTROY, WM_DPICHANGED, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_SETCURSOR, WM_SETICON, WM_SIZE, WM_TIMER, WS_EX_APPWINDOW,
    WS_OVERLAPPEDWINDOW,
};

use crate::corner::{key, send_keys};
use crate::geom::Rect;
use crate::gestures::{self, Action, Gesture, MOD_ALT, MOD_WIN, PRESETS, SENSITIVITY_RANGE};
use crate::settings::{self, Builtin, COOLDOWN_RANGE, Mode, PAUSE_RANGE, Settings, TOLERANCE_RANGE, Trigger};
use crate::win::{self, rgb, wide};
use crate::{fan, hooks, log};

mod smooth;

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
/// Smooth scrolling: the time constant of the glide toward the target.
const SCROLL_GLIDE_S: f32 = 0.055;
/// How long a switch takes to slide over.
const SWITCH_MS: f32 = 150.0;
/// The animation timer, running only while something moves.
const ANIM_TIMER: usize = 1;
const ANIM_FRAME_MS: u32 = 15;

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
/// The hairline around each section's card.
const PANEL_EDGE: COLORREF = rgb(44, 48, 57);
const TEXT: COLORREF = rgb(236, 238, 242);
const TEXT_SOFT: COLORREF = rgb(200, 204, 213);
const TEXT_DIM: COLORREF = rgb(150, 156, 168);
const TEXT_FAINT: COLORREF = rgb(110, 116, 128);
const WARN: COLORREF = rgb(240, 180, 80);
const DANGER: COLORREF = rgb(220, 80, 70);

// Not in the windows-sys modules this crate enables (UI/Controls).
const WM_MOUSELEAVE: u32 = 0x02A3;
/// refresh() arrived while the state was borrowed; do it from the queue.
const WM_APP_REFRESH: u32 = WM_APP + 0x51;

const BUILTINS_NOTE: &str =
    "Always there, with fixed actions. Switch off any you don't use. Everything else, the launcher included, is a recorded gesture below.";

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
    Builtin(usize),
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
    /// The built-in gestures panel and its heading; one line per gesture.
    builtins: Rect,
    builtins_head: Rect,
    builtin_lines: Vec<Rect>,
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
    /// The scroll position drawn and hit-tested now (whole pixels, so text
    /// is never resampled), the exact one gliding toward the target, and
    /// the target set by the wheel and keys.
    scroll: i32,
    scroll_pos: f32,
    scroll_to: i32,
    /// Switches clicked a moment ago, sliding to their new side.
    switch_anims: Vec<(Hit, Instant)>,
    /// The animation timer is running; the time of its last step.
    anim_tick: Option<Instant>,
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
        scroll_pos: 0.0,
        scroll_to: 0,
        switch_anims: Vec::new(),
        anim_tick: None,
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
            let max = s.max_scroll();
            s.scroll = s.scroll.clamp(0, max);
            s.scroll_to = s.scroll_to.clamp(0, max);
            s.scroll_pos = s.scroll_pos.clamp(0.0, max as f32);
            s.update_hover();
        }
    });
    invalidate();
}

/// Moves the scroll target; the view glides there (or jumps, when Windows'
/// animations are off). A new scroll mid-glide carries on from the target.
fn scroll_by(delta: i32) {
    let glide = motion_enabled();
    let changed = STUDIO.with_borrow_mut(|s| {
        let s = s.as_mut()?;
        let to = s.scroll_to.saturating_add(delta).clamp(0, s.max_scroll());
        if to == s.scroll_to && to == s.scroll {
            return None;
        }
        s.scroll_to = to;
        if !glide {
            s.scroll = to;
            s.scroll_pos = to as f32;
            s.update_hover();
        }
        Some(())
    });
    if changed.is_some() {
        if glide {
            start_animation();
        } else {
            invalidate();
        }
    }
}

/// Windows' "Animation effects" setting (Settings > Accessibility > Visual
/// effects); off means no glide or slide.
pub(crate) fn motion_enabled() -> bool {
    let mut on: i32 = 1;
    let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&mut on as *mut i32).cast(), 0) };
    ok == 0 || on != 0
}

/// Runs the animation timer until nothing moves (see `Studio::step`).
fn start_animation() {
    let hwnd = WINDOW.get();
    if hwnd.is_null() {
        return;
    }
    let start = STUDIO.with_borrow_mut(|s| {
        let s = s.as_mut()?;
        s.anim_tick.is_none().then(|| s.anim_tick = Some(Instant::now()))
    });
    if start.is_some() {
        unsafe { SetTimer(hwnd, ANIM_TIMER, ANIM_FRAME_MS, None) };
    }
}

/// One animation frame: repaints if something moved, and stops the timer
/// once everything has settled, so an idle window never redraws.
fn animation_frame() {
    let hwnd = WINDOW.get();
    let (moved, more) = STUDIO
        .with_borrow_mut(|s| s.as_mut().map(|s| s.step(Instant::now())))
        .unwrap_or((false, false));
    if moved {
        invalidate();
    }
    if !more && !hwnd.is_null() {
        unsafe { KillTimer(hwnd, ANIM_TIMER) };
    }
}

/// A switch was clicked: slide it over.
fn slide_switch(hit: Hit) {
    if !motion_enabled() {
        return;
    }
    STUDIO.with_borrow_mut(|s| {
        if let Some(s) = s.as_mut() {
            s.switch_anims.retain(|(h, _)| *h != hit);
            s.switch_anims.push((hit, Instant::now()));
        }
    });
    start_animation();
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
        Hit::Hud => {
            slide_switch(hit);
            change_settings(|s| s.hud = !s.hud);
        }
        Hit::Builtin(i) => {
            slide_switch(hit);
            change_settings(|s| {
                if let Some(on) = s.builtin.get_mut(i) {
                    *on = !*on;
                }
            });
        }
        Hit::Slider(_) => {}
        Hit::Record | Hit::RecordFirst => {
            cancel_capture();
            crate::recorder::start();
        }
        Hit::Enabled(i) => {
            slide_switch(hit);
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
            title: win::ui_font(23.0 * scale),
            heading: win::ui_font(16.0 * scale),
            label: win::ui_font(13.5 * scale),
            body: font(13.5 * scale, "Segoe UI"),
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
        Action::OpenFan => "Fans out the windows under the cursor".into(),
        Action::ToggleFan => "Turns the circle fan gesture on or off".into(),
        Action::Lock => "Locks the PC".into(),
        Action::SwapWindows => "Swaps the window under the cursor with the last one used in another spot".into(),
        Action::SplitWithFileManager => "Splits the window where the gesture starts with a file manager".into(),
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

    /// Advances the scroll glide and the switch slides to `now`. Returns
    /// whether anything on screen changed and whether to keep animating.
    fn step(&mut self, now: Instant) -> (bool, bool) {
        let dt = self.anim_tick.map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f32()).min(0.05);
        let target = self.scroll_to as f32;
        let mut pos = self.scroll_pos + (target - self.scroll_pos) * (1.0 - (-dt / SCROLL_GLIDE_S).exp());
        if (target - pos).abs() < 0.5 {
            pos = target;
        }
        self.scroll_pos = pos;
        let scroll = pos.round() as i32;
        let mut moved = scroll != self.scroll;
        if moved {
            self.scroll = scroll;
            self.update_hover();
        }
        moved |= !self.switch_anims.is_empty();
        self.switch_anims.retain(|(_, t)| now.saturating_duration_since(*t).as_secs_f32() * 1000.0 < SWITCH_MS);
        let more = pos != target || !self.switch_anims.is_empty();
        self.anim_tick = more.then_some(now);
        (moved, more)
    }

    /// How far `hit`'s switch has slid since it was clicked (0 to 1, eased),
    /// or None if it isn't moving.
    fn switch_progress(&self, hit: Hit) -> Option<f32> {
        let (_, start) = self.switch_anims.iter().find(|(h, _)| *h == hit)?;
        let t = start.elapsed().as_secs_f32() * 1000.0 / SWITCH_MS;
        (t < 1.0).then(|| crate::geom::ease_out_cubic(t))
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

        // Built-in gestures: a switch line each.
        let top = l.settings.bottom + px(16.0);
        l.builtins_head = Rect { left: left + inner, top: top + inner, right: right - inner, bottom: top + inner + px(38.0) };
        let mut y = l.builtins_head.bottom + px(6.0);
        for i in 0..Builtin::ALL.len() {
            let line = Rect { left: left + inner, top: y, right: right - inner, bottom: y + px(28.0) };
            l.hits.push((Hit::Builtin(i), Rect { right: (line.left + px(170.0)).min(line.right), ..line }));
            l.builtin_lines.push(line);
            y = line.bottom + px(6.0);
        }
        l.builtins = Rect { left, top, right, bottom: y - px(6.0) + inner };

        // Gestures.
        let top = l.builtins.bottom + px(16.0);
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
            self.paint_builtins(hdc);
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
                round_fill(hdc, Rect { top, bottom: top + thumb_h, ..track }, track.width(), SWITCH_OFF);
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
            self.panel(hdc, l.settings);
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
                self.switch(hdc, Hit::Hud, r, s.hud, false);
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
            round_fill(hdc, outer, self.px(12.0), INSET);
            for (hit, label, selected) in items {
                let Some(r) = self.rect_of(*hit) else { continue };
                let r = inset(r, self.px(3.0), self.px(3.0));
                let hot = self.hovered == Some(*hit);
                let color = if *selected {
                    round_fill(hdc, r, self.px(9.0), if hot { lighten(self.accent, 0.15) } else { self.accent });
                    on_accent(self.accent)
                } else if hot {
                    round_fill(hdc, r, self.px(9.0), BUTTON_HOT);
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
        let sc = self.scale;
        unsafe {
            for i in 0..=4 {
                let x = at(i as f32 / 4.0);
                line(hdc, x, cy + self.px(7.0), x, cy + self.px(10.0), TRACK, self.px(1.0).max(1));
            }
            // The default: a small mark above the track.
            let dx = at(slider.fraction(slider.default_value())) as f32 + 0.5;
            let mark = 2.0 * sc;
            smooth::fill_round_rect(
                hdc,
                (dx - mark / 2.0, cy as f32 - 15.0 * sc, dx + mark / 2.0, cy as f32 - 10.0 * sc),
                mark / 2.0,
                TEXT_FAINT,
                255,
            );
            let track = Rect { left: x0, top: cy - self.px(2.0), right: x1, bottom: cy + self.px(2.0) };
            round_fill(hdc, track, track.height(), TRACK);
            round_fill(hdc, Rect { right: kx.max(track.left + track.height()), ..track }, track.height(), fill_color);
            let (kxf, cyf) = (kx as f32 + 0.5, cy as f32 + 0.5);
            let radius = if hot || dragging { 8.0 * sc } else { 7.0 * sc };
            if !dim && (hot || dragging) {
                ellipse_fill(hdc, kxf, cyf, radius + 4.0 * sc, mix(self.accent, PANEL, 0.6));
            }
            // A thin dark rim so the light knob reads on the accent fill.
            ellipse_fill(hdc, kxf, cyf, radius + 1.0 * sc, mix(BG, PANEL, 0.5));
            ellipse_fill(hdc, kxf, cyf, radius, if dim { TEXT_DIM } else { TEXT });
        }
    }

    /// An on/off switch for `hit` at the left of `r`, with its state beside
    /// it. Just after a click the knob slides over and the track blends.
    unsafe fn switch(&self, hdc: HDC, hit: Hit, r: Rect, on: bool, dim: bool) {
        let hot = self.hovered == Some(hit);
        let cy = (r.top + r.bottom) / 2;
        let (w, h) = (self.px(38.0), self.px(20.0));
        let track = Rect { left: r.left, top: cy - h / 2, right: r.left + w, bottom: cy - h / 2 + h };
        let lift = |c: COLORREF| if hot { lighten(c, 0.15) } else { c };
        // 0 = off, 1 = on, in between while it moves.
        let t = self.switch_progress(hit).map_or(if on { 1.0 } else { 0.0 }, |p| if on { p } else { 1.0 - p });
        let color = mix(lift(SWITCH_OFF), lift(self.accent), t);
        let color = if dim { mix(color, PANEL, 0.4) } else { color };
        let (half, sc) = (h as f32 / 2.0, self.scale);
        let knob_r = half - 3.0 * sc;
        let kx = track.left as f32 + half + (w as f32 - 2.0 * half) * t;
        unsafe {
            round_fill(hdc, track, h, color);
            ellipse_fill(hdc, kx, track.top as f32 + half, knob_r, mix(TEXT_SOFT, on_accent(self.accent), t));
            let label = Rect { left: track.right + self.px(10.0), ..r };
            text(hdc, self.fonts.label, if on { TEXT } else { TEXT_DIM }, if on { "On" } else { "Off" }, label, DT_LEFT);
        }
    }

    /// A section's card: the panel color with a faint edge.
    unsafe fn panel(&self, hdc: HDC, r: Rect) {
        let round = self.px(20.0);
        unsafe {
            round_fill(hdc, r, round, PANEL);
            round_frame(hdc, r, round, self.px(1.0).max(1) as f32, PANEL_EDGE);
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
            round_fill(hdc, r, self.px(10.0), bg);
            text(hdc, self.fonts.label, fg, label, inset(r, self.px(6.0), 0), DT_CENTER);
        }
    }

    unsafe fn paint_builtins(&self, hdc: HDC) {
        let l = &self.layout;
        let f = &self.fonts;
        let head = l.builtins_head;
        unsafe {
            self.panel(hdc, l.builtins);
            let title = Rect { bottom: head.top + self.px(22.0), ..head };
            text(hdc, f.heading, TEXT, "Built-in gestures", title, DT_LEFT);
            let sub = Rect { top: head.top + self.px(22.0), ..head };
            text(hdc, f.small, TEXT_DIM, BUILTINS_NOTE, sub, DT_LEFT);
            for (i, (b, line)) in Builtin::ALL.iter().zip(&l.builtin_lines).enumerate() {
                let on = self.settings.builtin_on(*b);
                if let Some(r) = self.rect_of(Hit::Builtin(i)) {
                    self.switch(hdc, Hit::Builtin(i), r, on, false);
                }
                let label = Rect { left: line.left + self.px(90.0), ..*line };
                text(hdc, f.label, if on { TEXT } else { TEXT_DIM }, b.label(), label, DT_LEFT);
                let how = Rect { left: line.left + self.px(260.0), ..*line };
                text(hdc, f.small, if on { TEXT_DIM } else { TEXT_FAINT }, b.how(), how, DT_LEFT);
            }
        }
    }

    unsafe fn paint_gestures(&self, hdc: HDC) {
        let l = &self.layout;
        let f = &self.fonts;
        let head = l.gestures_head;
        unsafe {
            self.panel(hdc, l.gestures);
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
            // Only the rows in view: keeps each frame of a scroll glide cheap.
            let (top, bottom) = (self.scroll, self.scroll + l.height);
            for (i, (g, row)) in self.gestures.iter().zip(&l.rows).enumerate() {
                if row.bottom + self.px(4.0) >= top && row.top - self.px(4.0) <= bottom {
                    self.paint_row(hdc, i, g, *row);
                }
            }
            if let Some(e) = l.empty {
                round_fill(hdc, e, self.px(14.0), ROW);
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
                round_fill(hdc, inflate(row, self.px(2.0)), self.px(18.0), self.accent);
            }
            round_fill(hdc, row, self.px(14.0), if off { ROW_OFF } else { ROW });

            round_fill(hdc, p.preview, self.px(10.0), INSET);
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
            self.switch(hdc, Hit::Enabled(i), p.switch, g.enabled, false);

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

            // Fitted in floating point: every recorded point keeps its
            // sub-pixel position in the antialiased stroke.
            let sc = self.scale;
            let area = inset(r, self.px(14.0), self.px(12.0));
            let k = (area.width() as f32 / (max_x - min_x).max(1e-3)).min(area.height() as f32 / (max_y - min_y).max(1e-3));
            let (mx, my) = ((min_x + max_x) / 2.0, (min_y + max_y) / 2.0);
            let to = |&(x, y): &(f32, f32)| (cx + (x - mx) * k, cy + (y - my) * k);
            let main = if off { TEXT_DIM } else { self.accent };
            let faint = if off { TEXT_FAINT } else { mix(self.accent, INSET, 0.5) };

            // The other samples underneath, so the first stays readable.
            for s in g.samples.iter().skip(1) {
                let pts: Vec<(f32, f32)> = s.points.iter().map(to).collect();
                smooth::stroke_polyline(hdc, &pts, 1.25 * sc, faint, 255);
            }
            let Some(first) = g.samples.first() else { return };
            let pts: Vec<(f32, f32)> = first.points.iter().map(to).collect();
            smooth::stroke_polyline(hdc, &pts, 2.25 * sc, main, 255);
            if let Some(&(sx, sy)) = pts.first() {
                // A ring in the well's color keeps the dot clear of the stroke.
                ellipse_fill(hdc, sx, sy, 4.5 * sc, INSET);
                ellipse_fill(hdc, sx, sy, 3.25 * sc, if off { TEXT_DIM } else { TEXT });
            }
            // The arrow points along the last few pixels of the path.
            if let Some(&(ex, ey)) = pts.last() {
                let reach = 6.0 * sc;
                let back = pts.iter().rev().find(|&&(x, y)| (ex - x).powi(2) + (ey - y).powi(2) >= reach * reach);
                if let Some(&(bx0, by0)) = back {
                    let (dx, dy) = (ex - bx0, ey - by0);
                    let len = (dx * dx + dy * dy).sqrt();
                    let (ux, uy) = (dx / len, dy / len);
                    let a = 9.0 * sc;
                    let tip = (ex + ux * a * 0.45, ey + uy * a * 0.45);
                    let (bx, by) = (ex - ux * a * 0.6, ey - uy * a * 0.6);
                    let side = a * 0.5;
                    let tri = [tip, (bx - uy * side, by + ux * side), (bx + uy * side, by - ux * side)];
                    smooth::fill_polygon(hdc, &tri, main);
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

fn edges(r: Rect) -> (f32, f32, f32, f32) {
    (r.left as f32, r.top as f32, r.right as f32, r.bottom as f32)
}

/// A rounded rectangle; `round` is the corner's diameter, as in GDI's RoundRect.
unsafe fn round_fill(hdc: HDC, r: Rect, round: i32, color: COLORREF) {
    unsafe { smooth::fill_round_rect(hdc, edges(r), round as f32 / 2.0, color, 255) };
}

/// A hairline border just inside a rounded rectangle (`round` as above).
unsafe fn round_frame(hdc: HDC, r: Rect, round: i32, width: f32, color: COLORREF) {
    unsafe { smooth::stroke_round_rect(hdc, edges(r), round as f32 / 2.0, width, color, 255) };
}

unsafe fn ellipse_fill(hdc: HDC, cx: f32, cy: f32, radius: f32, color: COLORREF) {
    unsafe { smooth::fill_circle(hdc, cx, cy, radius, color, 255) };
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
        // No clipping: descenders may hang a pixel below a tight line. The
        // ellipsis still keeps text inside its width.
        let flags = align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX | DT_NOCLIP;
        DrawTextW(hdc, wide(s).as_ptr(), -1, &mut rc, flags);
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
        WM_TIMER if wparam == ANIM_TIMER => {
            animation_frame();
            0
        }
        WM_DESTROY => {
            unsafe { KillTimer(hwnd, ANIM_TIMER) };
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recognizer::Sample;
    use std::time::Duration;
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, GdiFlush,
    };

    const AMBER: COLORREF = rgb(222, 150, 40);

    /// Three wobbly takes of `f(t)` for t in 0..1, as the recorder stores them.
    fn takes(f: impl Fn(f32) -> (f32, f32)) -> Vec<Sample> {
        (0..3)
            .map(|k| {
                let wob = 0.02 * k as f32;
                let points = (0..crate::recognizer::POINTS)
                    .map(|i| {
                        let t = i as f32 / (crate::recognizer::POINTS - 1) as f32;
                        let (x, y) = f(t);
                        (x + wob * (t * 9.0).sin(), y + wob * (t * 7.0).cos())
                    })
                    .collect();
                Sample { points, size: 180.0 + 20.0 * k as f32 }
            })
            .collect()
    }

    /// A studio over made-up gestures (no user files), at `scale`.
    fn studio(scale: f32) -> Studio {
        use std::f32::consts::TAU;
        let circle = takes(|t| ((t * TAU).cos() * 0.5, (t * TAU).sin() * 0.5));
        let zigzag = takes(|t| {
            let u = (t * 4.0).fract();
            (t - 0.5, if (t * 4.0) as i32 % 2 == 0 { u } else { 1.0 - u } * 0.4)
        });
        let spiral = takes(|t| ((t * TAU * 2.0).cos() * t * 0.5, (t * TAU * 2.0).sin() * t * 0.5));
        let ell = takes(|t| if t < 0.5 { (0.0, t * 2.0 - 1.0) } else { ((t - 0.5) * 1.2, 0.0) });
        let next_desktop = Action::Keys { vk: 0x27, mods: gestures::MOD_WIN | gestures::MOD_CTRL };
        let all = vec![
            Gesture::new(Action::Launcher, circle),
            Gesture { sensitivity: 1.35, ..Gesture::new(next_desktop, zigzag) },
            Gesture { enabled: false, ..Gesture::new(Action::QuickNote, spiral) },
            Gesture::new(Action::SwapWindows, ell),
        ];
        let dir = "C:\\Users\\example\\AppData\\Local\\StackFan";
        Studio {
            scale,
            fonts: Fonts::new(scale),
            accent: AMBER,
            gestures: Arc::new(all),
            settings: Settings::default(),
            files: [format!("{dir}\\gestures.txt"), format!("{dir}\\settings.txt")],
            layout: Layout::default(),
            scroll: 0,
            scroll_pos: 0.0,
            scroll_to: 0,
            switch_anims: Vec::new(),
            anim_tick: None,
            hovered: None,
            pressed: None,
            drag: None,
            mouse: None,
            tracking_leave: false,
            capturing: None,
        }
    }

    /// Paints `s` off screen with the window's own painting code; returns
    /// the pixels as 0x00RRGGBB, top row first.
    fn render(s: &Studio, w: i32, h: i32) -> Vec<u32> {
        unsafe {
            let mut bi: BITMAPINFO = zeroed();
            bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = w;
            bi.bmiHeader.biHeight = -h;
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            bi.bmiHeader.biCompression = BI_RGB;
            let dc = CreateCompatibleDC(null_mut());
            let mut bits: *mut c_void = null_mut();
            let bmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            assert!(!bmp.is_null());
            let old = SelectObject(dc, bmp);
            s.paint(dc, w, h);
            GdiFlush();
            let px = std::slice::from_raw_parts(bits as *const u32, (w * h) as usize);
            let px = px.iter().map(|p| p & 0xFF_FFFF).collect();
            SelectObject(dc, old);
            DeleteObject(bmp);
            DeleteDC(dc);
            px
        }
    }

    fn rgb_of(c: COLORREF) -> u32 {
        (c & 0xFF) << 16 | (c & 0xFF00) | (c >> 16) & 0xFF
    }

    /// With STACKFAN_STUDIO_QA set, keeps the frame as a .bmp under
    /// target/studio-qa to look at.
    fn keep(name: &str, px: &[u32], w: i32, h: i32) {
        if std::env::var_os("STACKFAN_STUDIO_QA").is_none() {
            return;
        }
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("studio-qa");
        std::fs::create_dir_all(&dir).unwrap();
        let mut out = Vec::new();
        out.extend_from_slice(b"BM");
        for v in [54 + px.len() as u32 * 4, 0, 54, 40] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&(-h).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&[0u8; 24]);
        for p in px {
            out.extend_from_slice(&(p | 0xFF00_0000).to_le_bytes());
        }
        std::fs::write(dir.join(format!("{name}.bmp")), out).unwrap();
    }

    #[test]
    fn studio_paints_at_every_scale_with_smooth_shapes_in_place() {
        for scale in [1.0f32, 1.25, 1.5, 1.75] {
            let mut s = studio(scale);
            let (w, h) = ((WIN_W * scale) as i32, (WIN_H * scale) as i32);
            s.layout(w, h);
            assert!(s.max_scroll() > 0, "the sample is taller than the window");
            s.hovered = Some(Hit::Slider(Slider::Tolerance));
            // One switch caught partway through its slide.
            s.switch_anims.push((Hit::Enabled(1), Instant::now() - Duration::from_millis(40)));
            for scroll in [0, s.max_scroll() / 2, s.max_scroll()] {
                s.scroll = scroll;
                let px = render(&s, w, h);
                keep(&format!("studio-{:.0}pct-scroll{scroll}", scale * 100.0), &px, w, h);
                let at = |x: i32, y: i32| px[((y - scroll) * w + x) as usize];
                let visible = |r: &Rect| r.top - scroll >= 2 && r.bottom - scroll < h;

                for (i, row) in s.layout.rows.iter().enumerate().filter(|(_, r)| visible(r)) {
                    let p = row_parts(*row, |v| s.px(v));
                    // GDI+ shapes land where GDI puts things when scrolled:
                    // the preview well's inside, and the gap above the row.
                    let inside = at(p.preview.left + s.px(5.0), p.preview.top + s.px(5.0));
                    assert_eq!(inside, rgb_of(INSET), "row {i} preview at {scale} scroll {scroll}");
                    let gap = at(p.preview.right + s.px(8.0), row.top - 2);
                    assert_eq!(gap, rgb_of(PANEL), "gap above row {i} at {scale} scroll {scroll}");
                    // Antialiased strokes: many blended colors in the well.
                    let mut colors: Vec<u32> = (p.preview.top..p.preview.bottom)
                        .flat_map(|y| (p.preview.left..p.preview.right).map(move |x| (x, y)))
                        .map(|(x, y)| at(x, y))
                        .collect();
                    colors.sort_unstable();
                    colors.dedup();
                    assert!(colors.len() > 40, "row {i} preview has only {} colors at {scale}", colors.len());
                }
            }
        }
    }

    #[test]
    fn builtins_note_has_no_stray_gap() {
        assert!(!BUILTINS_NOTE.contains("  "));
    }

    #[test]
    fn scroll_glides_to_its_target_then_stops() {
        let mut s = studio(1.25);
        s.layout((WIN_W * 1.25) as i32, (WIN_H * 1.25) as i32);
        let start = Instant::now();
        s.scroll_to = s.max_scroll();
        s.anim_tick = Some(start);
        let (mx, my) = (s.px(400.0), s.px(300.0));
        s.mouse = Some((mx, my));
        let (mut t, mut last, mut frames) = (start, 0, 0);
        loop {
            t += Duration::from_millis(ANIM_FRAME_MS as u64);
            let (_, more) = s.step(t);
            assert!(s.scroll >= last, "never goes back");
            last = s.scroll;
            // Hover always follows what is drawn now.
            assert_eq!(s.hovered, s.hit_at(mx, my));
            frames += 1;
            if !more {
                break;
            }
            assert!(frames < 200, "settles");
        }
        assert_eq!(s.scroll, s.max_scroll());
        assert!(frames > 3, "glides rather than jumps");
        assert!(s.anim_tick.is_none(), "the timer stops once settled");
        // Idle: nothing moves, nothing to repaint.
        assert_eq!(s.step(t + Duration::from_millis(500)), (false, false));
    }
}
