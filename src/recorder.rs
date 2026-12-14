//! Recording a gesture (tray menu > Record a gesture...).
//!
//! The screen dims and a box opens in the middle. Nothing is recorded until
//! the record button (mouse button 4 by default) is pressed, or the left
//! button inside the box, so moving the cursor into place first never ends up
//! in the gesture. Each drawing ends with a pause, or when a held button is
//! let go. The gesture is drawn three times (each must resemble the first),
//! then an action is picked: one of the presets, or a key combination pressed
//! on the spot. Esc or right-click cancels.
//!
//! Two windows: a dim backdrop that takes the mouse (for picking an action),
//! and a click-through, color-keyed layer above it with the box, the trail and
//! the buttons.

use std::cell::{Cell, RefCell};
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateSolidBrush, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint,
    FillRect, GetMonitorInfoW, GetStockObject, HDC, HFONT, InvalidateRect, LineTo, MONITOR_DEFAULTTONEAREST,
    MONITORINFO, MonitorFromPoint, MoveToEx, NULL_PEN, PAINTSTRUCT, PS_SOLID, RoundRect, SRCCOPY, SelectObject,
    SetBkMode, SetTextColor, SetViewportOrgEx, TRANSPARENT,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetCursorPos, HTCLIENT, HTTRANSPARENT, HWND_TOPMOST, IDC_HAND, KillTimer,
    LWA_ALPHA, LWA_COLORKEY, LoadCursorW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SetCursor,
    SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCHITTEST, WM_PAINT,
    WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::corner::{key, send_keys};
use crate::geom::Rect;
use crate::gestures::{self, Action, Gesture, PRESETS};
use crate::recognizer::{self, P, Sample};
use crate::win::{self, rgb, wide};
use crate::{fan, hooks, log, osd};

const SAMPLES: usize = 3;
/// A new sample further than this from the first is asked for again.
const CONSISTENCY: f32 = recognizer::MATCH_DISTANCE * 2.0;
/// Average straightness above which the gesture gets a warning.
const STRAIGHT: f32 = 0.9;
const FRAME_MS: u32 = 16;
const TIMER_ID: usize = 1;

const KEY: COLORREF = rgb(255, 0, 255);
const BOX_BG: COLORREF = rgb(22, 24, 30);
const SLOT_BG: COLORREF = rgb(32, 35, 43);
const BUTTON: COLORREF = rgb(40, 44, 53);
const BUTTON_HOT: COLORREF = rgb(62, 68, 82);
const TEXT: COLORREF = rgb(236, 238, 242);
const TEXT_DIM: COLORREF = rgb(140, 146, 158);
const WARN: COLORREF = rgb(240, 180, 80);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Drawing,
    Choosing,
    Keys,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Button {
    Preset(usize),
    KeyCombo,
}

struct Recorder {
    stage: Stage,
    /// Re-recording gesture `n`: its action stays, only the samples change.
    replace: Option<usize>,
    samples: Vec<(Vec<P>, Sample)>,
    message: Option<(String, bool)>,
    /// Monitor top-left in screen coordinates; rectangles are relative to it.
    origin: (i32, i32),
    scale: f32,
    area: Rect,
    trail: Vec<(i32, i32)>,
    buttons: Vec<(Button, Rect)>,
    groups: Vec<(&'static str, Rect)>,
    hovered: Option<Button>,
    title: HFONT,
    body: HFONT,
    small: HFONT,
    accent: COLORREF,
}

thread_local! {
    static LAYERS: Cell<Option<(HWND, HWND)>> = const { Cell::new(None) };
    static RECORDER: RefCell<Option<Recorder>> = const { RefCell::new(None) };
}

pub fn init(hinst: HINSTANCE) {
    unsafe {
        let backdrop_class =
            win::register_class(hinst, "StackFanRecorderBackdrop", Some(backdrop_proc), CreateSolidBrush(0));
        let layer_class = win::register_class(hinst, "StackFanRecorder", Some(layer_proc), CreateSolidBrush(KEY));
        let ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        let backdrop = CreateWindowExW(
            ex,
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
        SetLayeredWindowAttributes(backdrop, 0, 170, LWA_ALPHA);
        let layer = CreateWindowExW(
            ex | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE,
            layer_class.as_ptr(),
            null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            backdrop,
            null_mut(),
            hinst,
            null(),
        );
        SetLayeredWindowAttributes(layer, KEY, 255, LWA_COLORKEY);
        LAYERS.set(Some((backdrop, layer)));
    }
}

pub fn is_open() -> bool {
    RECORDER.with_borrow(|r| r.is_some())
}

/// Opens the recorder on the monitor under the cursor, for a new gesture.
pub fn start() {
    open(None);
}

/// Opens the recorder to draw gesture `index` again, keeping its action.
pub fn start_replace(index: usize) {
    open(Some(index));
}

fn open(replace: Option<usize>) {
    let Some((backdrop, layer)) = LAYERS.get() else { return };
    if is_open() {
        return;
    }
    fan::cancel();
    crate::launcher::cancel();
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(monitor, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let scale = dx as f32 / 96.0;
        let mon = Rect::from(mi.rcMonitor);
        let (w, h) = (mon.width(), mon.height());
        let px = |v: f32| (v * scale).round() as i32;
        let (bw, bh) = ((w as f32 * 0.62).min(1500.0 * scale) as i32, (h as f32 * 0.58).min(820.0 * scale) as i32);
        let area = Rect {
            left: (w - bw) / 2,
            top: (h - bh) / 2 + px(30.0),
            right: (w + bw) / 2,
            bottom: (h + bh) / 2 + px(30.0),
        };
        let font = |p: f32| win::ui_font(p * scale);
        let r = Recorder {
            stage: Stage::Drawing,
            replace,
            samples: Vec::new(),
            message: None,
            origin: (mon.left, mon.top),
            scale,
            area,
            trail: Vec::new(),
            buttons: Vec::new(),
            groups: Vec::new(),
            hovered: None,
            title: font(22.0),
            body: font(15.0),
            small: font(12.0),
            accent: fan::accent_color(),
        };
        let screen_box = r.area.offset(mon.left, mon.top).to_win();
        RECORDER.with_borrow_mut(|slot| *slot = Some(r));
        hooks::set_recorder_open(true);
        hooks::set_recording(Some(screen_box));
        SetWindowPos(backdrop, HWND_TOPMOST, mon.left, mon.top, w, h, SWP_NOACTIVATE);
        SetWindowPos(layer, null_mut(), mon.left, mon.top, w, h, SWP_NOACTIVATE | SWP_NOZORDER);
        InvalidateRect(layer, null(), 0);
        ShowWindow(backdrop, SW_SHOWNOACTIVATE);
        ShowWindow(layer, SW_SHOWNOACTIVATE);
        SetTimer(backdrop, TIMER_ID, FRAME_MS, None);
    }
    log!("recorder: opened");
}

fn close() {
    let Some(r) = RECORDER.with_borrow_mut(|r| r.take()) else { return };
    hooks::set_recorder_open(false);
    if let Some((backdrop, layer)) = LAYERS.get() {
        unsafe {
            KillTimer(backdrop, TIMER_ID);
            ShowWindow(layer, SW_HIDE);
            ShowWindow(backdrop, SW_HIDE);
        }
    }
    unsafe {
        for f in [r.title, r.body, r.small] {
            DeleteObject(f);
        }
    }
}

fn redraw() {
    if let Some((_, layer)) = LAYERS.get() {
        unsafe { InvalidateRect(layer, null(), 0) };
    }
}

/// A stroke drawn inside the box (posted by the hook thread).
pub fn on_stroke() {
    let Some(path) = hooks::take_recorded() else { return };
    RECORDER.with_borrow_mut(|r| {
        let Some(r) = r.as_mut() else { return };
        if r.stage != Stage::Drawing {
            return;
        }
        let Some(sample) = Sample::from_path(&path) else { return };
        if let Some((_, first)) = r.samples.first() {
            let d = recognizer::distance(first, &sample);
            if d > CONSISTENCY {
                r.message = Some(("That one looked different from the first. Draw it again.".into(), true));
                return;
            }
        }
        r.samples.push((path, sample));
        r.message = None;
        if r.samples.len() == SAMPLES && r.replace.is_some() {
            r.stage = Stage::Keys; // Done drawing; finished below, outside this borrow.
            return;
        }
        if r.samples.len() == SAMPLES {
            r.stage = Stage::Choosing;
            hooks::set_recording(None);
            r.layout_buttons();
            let straight = r.samples.iter().map(|(p, _)| recognizer::straightness(p)).sum::<f32>() / SAMPLES as f32;
            let samples: Vec<Sample> = r.samples.iter().map(|(_, s)| s.clone()).collect();
            let existing = gestures::active();
            let clash = samples
                .iter()
                .find_map(|s| recognizer::best_match(s, existing.iter().map(|g| g.samples.as_slice())).map(|(i, _)| i));
            r.message = if let Some(i) = clash {
                Some((format!("Heads up: this is close to your \"{}\" gesture.", existing[i].action.label()), true))
            } else if straight > STRAIGHT {
                Some(("Heads up: this is nearly a straight line, so ordinary mouse moves may set it off.".into(), true))
            } else {
                None
            };
        }
    });
    // Re-recording: swap in the new samples and close.
    let replaced = RECORDER.with_borrow(|r| {
        r.as_ref().filter(|r| r.stage == Stage::Keys && r.samples.len() == SAMPLES).and_then(|r| {
            Some((r.replace?, r.samples.iter().map(|(_, s)| s.clone()).collect::<Vec<_>>(), r.origin, r.area))
        })
    });
    if let Some((index, samples, origin, area)) = replaced {
        close();
        gestures::update(index, |g| g.samples = samples);
        let label = gestures::active().get(index).map(|g| g.action.label()).unwrap_or_default();
        log!("gesture re-recorded: {label}");
        osd::show(&format!("Re-recorded \"{label}\""), true, origin.0 + (area.left + area.right) / 2, origin.1 + area.top);
        crate::studio::refresh();
        return;
    }
    redraw();
}

/// A key pressed while recording (forwarded by the keyboard hook).
pub fn on_key(vk: u16, mods: u8) {
    if vk == VK_ESCAPE {
        log!("recorder: cancelled");
        close();
        return;
    }
    let stage = RECORDER.with_borrow(|r| r.as_ref().map(|r| r.stage));
    if stage == Some(Stage::Keys) {
        // Stop a lone Win or Alt release (the key itself was swallowed) from
        // opening Start or a menu bar.
        send_keys(&[key(0xE8, false), key(0xE8, true)]);
        finish(Action::Keys { vk, mods });
    }
}

fn finish(action: Action) {
    let samples =
        RECORDER.with_borrow(|r| r.as_ref().map(|r| r.samples.iter().map(|(_, s)| s.clone()).collect::<Vec<_>>()));
    let Some(samples) = samples else { return };
    let (x, y) = RECORDER.with_borrow(|r| {
        r.as_ref().map_or((0, 0), |r| (r.origin.0 + (r.area.left + r.area.right) / 2, r.origin.1 + r.area.top))
    });
    close();
    gestures::add(Gesture::new(action, samples));
    crate::studio::refresh();
    osd::show(&format!("Saved \"{}\": draw it anywhere to use it", action.label()), true, x, y);
}

fn on_click(x: i32, y: i32) {
    let hit =
        RECORDER.with_borrow(|r| r.as_ref().filter(|r| r.stage == Stage::Choosing).and_then(|r| r.button_at(x, y)));
    match hit {
        Some(Button::Preset(i)) => finish(PRESETS[i].action),
        Some(Button::KeyCombo) => {
            RECORDER.with_borrow_mut(|r| {
                if let Some(r) = r.as_mut() {
                    r.stage = Stage::Keys;
                    r.message = None;
                }
            });
            hooks::set_record_keys(true);
            redraw();
        }
        None => {}
    }
}

fn tick() {
    // Copy the stroke being drawn so it shows as a trail.
    let trail = hooks::record_trail();
    let changed = RECORDER.with_borrow_mut(|r| {
        let r = r.as_mut()?;
        let local: Vec<(i32, i32)> = trail.iter().map(|&(x, y)| (x - r.origin.0, y - r.origin.1)).collect();
        (local != r.trail).then(|| r.trail = local)
    });
    if changed.is_some()
        && let Some((_, layer)) = LAYERS.get()
    {
        let area = RECORDER.with_borrow(|r| r.as_ref().map(|r| r.area));
        if let Some(a) = area {
            unsafe { InvalidateRect(layer, &a.to_win(), 0) };
        }
    }
}

impl Recorder {
    fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    fn button_at(&self, x: i32, y: i32) -> Option<Button> {
        self.buttons.iter().find(|(_, r)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).map(|(b, _)| *b)
    }

    /// Lays the presets out in columns by group, then the key-combination button.
    fn layout_buttons(&mut self) {
        let mut groups: Vec<&'static str> = Vec::new();
        for p in PRESETS {
            if !groups.contains(&p.group) {
                groups.push(p.group);
            }
        }
        let pad = self.px(20.0);
        let (bh, gap) = (self.px(30.0), self.px(6.0));
        let cols = groups.len() as i32 + 1;
        let col_w = (self.area.width() - pad * 2 - gap * (cols - 1)) / cols;
        let top = self.area.top + pad + self.px(8.0);
        self.buttons.clear();
        self.groups.clear();
        for (c, g) in groups.iter().enumerate() {
            let x = self.area.left + pad + c as i32 * (col_w + gap);
            self.groups.push((g, Rect { left: x, top, right: x + col_w, bottom: top + self.px(24.0) }));
            let mut y = top + self.px(30.0);
            for (i, _) in PRESETS.iter().enumerate().filter(|(_, p)| p.group == *g) {
                self.buttons.push((Button::Preset(i), Rect { left: x, top: y, right: x + col_w, bottom: y + bh }));
                y += bh + gap;
            }
        }
        let x = self.area.left + pad + (cols - 1) * (col_w + gap);
        self.groups.push(("Custom", Rect { left: x, top, right: x + col_w, bottom: top + self.px(24.0) }));
        let y = top + self.px(30.0);
        self.buttons.push((Button::KeyCombo, Rect { left: x, top: y, right: x + col_w, bottom: y + bh }));
    }

    unsafe fn paint(&self, hdc: HDC) {
        let a = self.area;
        unsafe {
            // Heading above the box.
            let (heading, sub) = match self.stage {
                Stage::Drawing => (
                    match self.replace.and_then(|i| gestures::active().get(i).map(|g| g.action.label())) {
                        Some(label) => format!("Re-record \"{label}\": {} of {SAMPLES}", (self.samples.len() + 1).min(SAMPLES)),
                        None => format!("Record a gesture: {} of {SAMPLES}", (self.samples.len() + 1).min(SAMPLES)),
                    },
                    format!(
                        "Put the cursor where you'll start, press {} (or the left button in the box) and draw. Pause or let go to finish. Esc cancels.",
                        crate::studio::record_button_phrase(crate::settings::get().trigger)
                    ),
                ),
                Stage::Choosing => ("What should it do?".to_string(), "Click an action. Esc cancels.".to_string()),
                Stage::Keys => (
                    "Press the key combination".to_string(),
                    "Hold the modifiers, press the key. Esc cancels.".to_string(),
                ),
            };
            let head = Rect { left: a.left, top: a.top - self.px(96.0), right: a.right, bottom: a.top - self.px(12.0) };
            round_fill(hdc, head, self.px(10.0), BOX_BG);
            text(
                hdc,
                self.title,
                TEXT,
                &heading,
                Rect { bottom: head.top + self.px(50.0), ..inset(head, self.px(18.0), 0) },
                DT_LEFT,
            );
            let (msg, color) = match &self.message {
                Some((m, warn)) => (m.as_str(), if *warn { WARN } else { TEXT_DIM }),
                None => (sub.as_str(), TEXT_DIM),
            };
            text(
                hdc,
                self.body,
                color,
                msg,
                Rect { top: head.top + self.px(48.0), ..inset(head, self.px(18.0), 0) },
                DT_LEFT,
            );

            // The box, with an accent border.
            round_fill(hdc, inflate(a, self.px(2.0)), self.px(14.0), self.accent);
            round_fill(hdc, a, self.px(12.0), BOX_BG);

            match self.stage {
                Stage::Drawing => {
                    self.paint_slots(hdc);
                    if self.trail.len() > 1 {
                        let pen = CreatePen(PS_SOLID, self.px(4.0).max(2), self.accent);
                        let old = SelectObject(hdc, pen);
                        MoveToEx(hdc, self.trail[0].0, self.trail[0].1, null_mut());
                        for &(x, y) in &self.trail[1..] {
                            LineTo(hdc, x, y);
                        }
                        SelectObject(hdc, old);
                        DeleteObject(pen);
                    }
                }
                Stage::Choosing => {
                    for (g, r) in &self.groups {
                        text(hdc, self.small, TEXT_DIM, &g.to_uppercase(), *r, DT_LEFT);
                    }
                    for (b, r) in &self.buttons {
                        round_fill(hdc, *r, self.px(6.0), if self.hovered == Some(*b) { BUTTON_HOT } else { BUTTON });
                        let label = match b {
                            Button::Preset(i) => PRESETS[*i].label.to_string(),
                            Button::KeyCombo => "Key combination…".to_string(),
                        };
                        text(hdc, self.body, TEXT, &label, inset(*r, self.px(10.0), 0), DT_LEFT);
                    }
                }
                Stage::Keys => {
                    text(hdc, self.title, TEXT, "Waiting for keys…", a, DT_CENTER);
                }
            }
        }
    }

    /// Three slots along the bottom of the box showing the samples so far.
    unsafe fn paint_slots(&self, hdc: HDC) {
        let a = self.area;
        let (sw, sh, gap) = (self.px(150.0), self.px(90.0), self.px(12.0));
        let total = SAMPLES as i32 * sw + (SAMPLES as i32 - 1) * gap;
        let left = (a.left + a.right - total) / 2;
        let top = a.bottom - sh - self.px(16.0);
        unsafe {
            for i in 0..SAMPLES {
                let r = Rect {
                    left: left + i as i32 * (sw + gap),
                    top,
                    right: left + i as i32 * (sw + gap) + sw,
                    bottom: top + sh,
                };
                round_fill(hdc, r, self.px(8.0), SLOT_BG);
                match self.samples.get(i) {
                    Some((path, _)) => {
                        // The path, fitted into the slot.
                        let (min_x, min_y, max_x, max_y) =
                            path.iter().fold((f32::MAX, f32::MAX, f32::MIN, f32::MIN), |b, &(x, y)| {
                                (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y))
                            });
                        let k = ((sw - self.px(24.0)) as f32 / (max_x - min_x).max(1.0))
                            .min((sh - self.px(24.0)) as f32 / (max_y - min_y).max(1.0));
                        let (cx, cy) = ((r.left + r.right) as f32 / 2.0, (r.top + r.bottom) as f32 / 2.0);
                        let (mx, my) = ((min_x + max_x) / 2.0, (min_y + max_y) / 2.0);
                        let to = |(x, y): P| (cx + (x - mx) * k, cy + (y - my) * k);
                        let pen = CreatePen(PS_SOLID, self.px(2.0).max(1), self.accent);
                        let old = SelectObject(hdc, pen);
                        let (x0, y0) = to(path[0]);
                        MoveToEx(hdc, x0 as i32, y0 as i32, null_mut());
                        for &p in &path[1..] {
                            let (x, y) = to(p);
                            LineTo(hdc, x as i32, y as i32);
                        }
                        SelectObject(hdc, old);
                        DeleteObject(pen);
                    }
                    None => text(hdc, self.body, TEXT_DIM, &format!("{}", i + 1), r, DT_CENTER),
                }
            }
        }
    }
}

fn inset(r: Rect, dx: i32, dy: i32) -> Rect {
    Rect { left: r.left + dx, top: r.top + dy, right: r.right - dx, bottom: r.bottom - dy }
}

fn inflate(r: Rect, d: i32) -> Rect {
    inset(r, -d, -d)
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

unsafe extern "system" fn backdrop_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wparam == TIMER_ID => {
            tick();
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = win::point_from_lparam(lparam);
            let changed = RECORDER.with_borrow_mut(|r| {
                let r = r.as_mut()?;
                let hit = if r.stage == Stage::Choosing { r.button_at(x, y) } else { None };
                (hit != r.hovered).then(|| r.hovered = hit)
            });
            if changed.is_some() {
                redraw();
            }
            0
        }
        WM_LBUTTONUP => {
            let (x, y) = win::point_from_lparam(lparam);
            on_click(x, y);
            0
        }
        WM_RBUTTONUP => {
            log!("recorder: cancelled");
            close();
            0
        }
        WM_SETCURSOR if (lparam & 0xFFFF) as u32 == HTCLIENT => {
            if RECORDER.with_borrow(|r| r.as_ref().is_some_and(|r| r.hovered.is_some())) {
                unsafe { SetCursor(LoadCursorW(null_mut(), IDC_HAND)) };
                return 1;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn layer_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_PAINT => {
            unsafe {
                let mut ps: PAINTSTRUCT = zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                let rc = Rect::from(ps.rcPaint);
                if !rc.is_empty() {
                    let mem = CreateCompatibleDC(hdc);
                    let bmp = CreateCompatibleBitmap(hdc, rc.width(), rc.height());
                    let old = SelectObject(mem, bmp);
                    SetViewportOrgEx(mem, -rc.left, -rc.top, null_mut());
                    let brush = CreateSolidBrush(KEY);
                    FillRect(mem, &rc.to_win(), brush);
                    DeleteObject(brush);
                    RECORDER.with(|r| {
                        if let Ok(r) = r.try_borrow()
                            && let Some(r) = r.as_ref()
                        {
                            r.paint(mem);
                        }
                    });
                    BitBlt(hdc, rc.left, rc.top, rc.width(), rc.height(), mem, rc.left, rc.top, SRCCOPY);
                    SelectObject(mem, old);
                    DeleteObject(bmp);
                    DeleteDC(mem);
                }
                EndPaint(hwnd, &ps);
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
