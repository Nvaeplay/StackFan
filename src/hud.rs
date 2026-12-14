//! The live gesture HUD: while a gesture is drawn after the trigger, its trail
//! shows on screen with a panel of live numbers (points, length, time) and the
//! closest recorded gestures, each with its score, a bar, and a mark at the
//! score it needs. When the gesture ends, the panel says what ran, or why
//! nothing did, then fades.
//!
//! One click-through, color-keyed layer over the monitor where the gesture
//! started. Only the area around the trail and panel is repainted.

use std::cell::{Cell, RefCell};
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::time::Instant;

use windows_sys::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateSolidBrush, DT_END_ELLIPSIS,
    DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint,
    FillRect, GetMonitorInfoW, GetStockObject, HDC, HFONT, InvalidateRect, LineTo, MONITOR_DEFAULTTONEAREST,
    MONITORINFO, MonitorFromPoint, MoveToEx, NULL_PEN, PAINTSTRUCT, PS_SOLID, RoundRect, SRCCOPY, SelectObject,
    SetBkMode, SetTextColor, SetViewportOrgEx, TRANSPARENT,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, HTTRANSPARENT, HWND_TOPMOST, KillTimer, LWA_COLORKEY, SW_HIDE,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow, WM_NCHITTEST,
    WM_PAINT, WM_TIMER, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::geom::Rect;
use crate::gestures::{self, Candidate};
use crate::hooks::{self, GestureResult};
use crate::settings::{self, Mode};
use crate::win::{self, rgb, wide};

const FRAME_MS: u32 = 16;
const TIMER_ID: usize = 1;
/// How long the result stays up.
const RESULT_MS: u128 = 1600;
/// Candidates listed.
const ROWS: usize = 3;
const PANEL_W: f32 = 330.0;

const KEY: COLORREF = rgb(255, 0, 255);
const PANEL: COLORREF = rgb(22, 24, 30);
const BAR_BG: COLORREF = rgb(44, 48, 58);
const TEXT: COLORREF = rgb(236, 238, 242);
const TEXT_DIM: COLORREF = rgb(140, 146, 158);
const GOOD: COLORREF = rgb(90, 200, 120);
const WARN: COLORREF = rgb(240, 180, 80);

enum Phase {
    Drawing,
    Result { result: GestureResult, at: Instant },
}

struct Hud {
    phase: Phase,
    origin: (i32, i32),
    size: (i32, i32),
    scale: f32,
    start: (i32, i32),
    started: Instant,
    /// The trail, in monitor coordinates.
    trail: Vec<(i32, i32)>,
    ranking: Vec<Candidate>,
    painted: Option<Rect>,
    title: HFONT,
    body: HFONT,
    small: HFONT,
    accent: COLORREF,
}

thread_local! {
    static WINDOW: Cell<HWND> = const { Cell::new(null_mut()) };
    static HUD: RefCell<Option<Hud>> = const { RefCell::new(None) };
}

pub fn init(hinst: HINSTANCE) {
    unsafe {
        let class = win::register_class(hinst, "StackFanHud", Some(hud_proc), CreateSolidBrush(KEY));
        let ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE;
        let hwnd = CreateWindowExW(ex, class.as_ptr(), null(), WS_POPUP, 0, 0, 0, 0, null_mut(), null_mut(), hinst, null());
        SetLayeredWindowAttributes(hwnd, KEY, 255, LWA_COLORKEY);
        WINDOW.set(hwnd);
    }
}

/// The trigger was pressed at screen point (x, y): show the HUD there.
pub fn start(x: i32, y: i32) {
    let hwnd = WINDOW.get();
    if hwnd.is_null() {
        return;
    }
    hide();
    unsafe {
        let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(monitor, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let scale = dx as f32 / 96.0;
        let mon = Rect::from(mi.rcMonitor);
        let font = |p: f32| win::ui_font(p * scale);
        HUD.with_borrow_mut(|h| {
            *h = Some(Hud {
                phase: Phase::Drawing,
                origin: (mon.left, mon.top),
                size: (mon.width(), mon.height()),
                scale,
                start: (x - mon.left, y - mon.top),
                started: Instant::now(),
                trail: Vec::new(),
                ranking: Vec::new(),
                painted: None,
                title: font(15.0),
                body: font(12.5),
                small: font(11.0),
                accent: crate::fan::accent_color(),
            })
        });
        SetWindowPos(hwnd, HWND_TOPMOST, mon.left, mon.top, mon.width(), mon.height(), SWP_NOACTIVATE);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(hwnd, TIMER_ID, FRAME_MS, None);
    }
    tick();
}

/// The gesture ended: show what came of it.
pub fn show_result(result: GestureResult) {
    let open = HUD.with_borrow_mut(|h| {
        let Some(h) = h.as_mut() else { return false };
        h.trail = result.path.iter().map(|&(x, y)| (x - h.origin.0, y - h.origin.1)).collect();
        h.ranking = result.ranking.clone();
        h.phase = Phase::Result { result, at: Instant::now() };
        true
    });
    if open {
        invalidate();
    }
}

fn hide() {
    let Some(h) = HUD.with_borrow_mut(|h| h.take()) else { return };
    let hwnd = WINDOW.get();
    unsafe {
        KillTimer(hwnd, TIMER_ID);
        ShowWindow(hwnd, SW_HIDE);
        for f in [h.title, h.body, h.small] {
            DeleteObject(f);
        }
    }
}

fn tick() {
    let expired = HUD.with_borrow_mut(|h| {
        let Some(h) = h.as_mut() else { return false };
        match &h.phase {
            Phase::Result { at, .. } => return at.elapsed().as_millis() > RESULT_MS,
            Phase::Drawing => {
                if let Some(path) = hooks::armed_path() {
                    let trail: Vec<(i32, i32)> = path.iter().map(|&(x, y)| (x - h.origin.0, y - h.origin.1)).collect();
                    if trail != h.trail {
                        let pts: Vec<(f32, f32)> = path.iter().map(|&(x, y)| (x as f32, y as f32)).collect();
                        h.ranking = gestures::rank(&pts, &gestures::active(), settings::get().tolerance);
                        h.trail = trail;
                    }
                }
            }
        }
        false
    });
    if expired {
        hide();
    } else {
        invalidate();
    }
}

/// Repaints the area the HUD covers now and covered last time.
fn invalidate() {
    let hwnd = WINDOW.get();
    let rects = HUD.with_borrow_mut(|h| {
        let h = h.as_mut()?;
        let now = h.extent();
        let before = h.painted.replace(now);
        Some((before, now))
    });
    if let Some((before, now)) = rects {
        for r in before.iter().chain(std::iter::once(&now)) {
            unsafe { InvalidateRect(hwnd, &r.to_win(), 0) };
        }
    }
}

impl Hud {
    fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    fn panel(&self) -> Rect {
        let (w, h) = (self.px(PANEL_W), self.px(64.0) + ROWS as i32 * self.px(34.0) + self.px(28.0));
        let (mut x, mut y) = (self.start.0 + self.px(28.0), self.start.1 + self.px(28.0));
        if x + w > self.size.0 - self.px(8.0) {
            x = self.start.0 - self.px(28.0) - w;
        }
        if y + h > self.size.1 - self.px(8.0) {
            y = self.start.1 - self.px(28.0) - h;
        }
        Rect { left: x.max(self.px(8.0)), top: y.max(self.px(8.0)), right: x.max(self.px(8.0)) + w, bottom: y.max(self.px(8.0)) + h }
    }

    /// Everything drawn: the trail's bounds and the panel.
    fn extent(&self) -> Rect {
        let pad = self.px(12.0);
        let trail = self.trail.iter().fold(None::<Rect>, |acc, &(x, y)| {
            let p = Rect { left: x - pad, top: y - pad, right: x + pad, bottom: y + pad };
            Some(acc.map_or(p, |a| a.union(&p)))
        });
        let panel = self.panel();
        let panel = Rect { left: panel.left - pad, top: panel.top - pad, right: panel.right + pad, bottom: panel.bottom + pad };
        trail.map_or(panel, |t| t.union(&panel))
    }

    unsafe fn paint(&self, hdc: HDC) {
        let (trail_color, header, header_color, detail) = match &self.phase {
            Phase::Drawing => {
                let finish = match settings::get().mode {
                    Mode::Hold => "release to finish",
                    Mode::Click => "pause to finish",
                    Mode::Both => "pause or release to finish",
                };
                (self.accent, "● Recording gesture".to_string(), self.accent, finish.to_string())
            }
            Phase::Result { result, .. } => self.verdict(result),
        };
        unsafe {
            // The trail, with a dot where it started.
            if self.trail.len() > 1 {
                let pen = CreatePen(PS_SOLID, self.px(4.0).max(2), trail_color);
                let old = SelectObject(hdc, pen);
                MoveToEx(hdc, self.trail[0].0, self.trail[0].1, null_mut());
                for &(x, y) in &self.trail[1..] {
                    LineTo(hdc, x, y);
                }
                SelectObject(hdc, old);
                DeleteObject(pen);
            }
            if let Some(&(x, y)) = self.trail.first() {
                let r = self.px(6.0);
                let brush = CreateSolidBrush(trail_color);
                let old_brush = SelectObject(hdc, brush);
                let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
                Ellipse(hdc, x - r, y - r, x + r, y + r);
                SelectObject(hdc, old_pen);
                SelectObject(hdc, old_brush);
                DeleteObject(brush);
            }

            let p = self.panel();
            round_fill(hdc, p, self.px(10.0), PANEL);
            let pad = self.px(14.0);
            let row = |top: i32, h: i32| Rect { left: p.left + pad, top, right: p.right - pad, bottom: top + h };
            text(hdc, self.title, header_color, &header, row(p.top + self.px(8.0), self.px(24.0)), DT_LEFT);

            // Live numbers about the path.
            let length: f32 = self.trail.windows(2).map(|w| ((w[1].0 - w[0].0) as f32).hypot((w[1].1 - w[0].1) as f32)).sum();
            let secs = match &self.phase {
                Phase::Result { result, .. } => result.duration_ms as f32 / 1000.0,
                Phase::Drawing => self.started.elapsed().as_secs_f32(),
            };
            let stats = format!("{} pts · {:.0} px · {:.2} s · {}", self.trail.len(), length, secs, detail);
            text(hdc, self.small, TEXT_DIM, &stats, row(p.top + self.px(32.0), self.px(18.0)), DT_LEFT);

            // The closest gestures: name, score, and a bar with the needed score marked.
            let all = gestures::active();
            let top = p.top + self.px(60.0);
            if self.ranking.is_empty() {
                let msg = if all.iter().any(|g| g.enabled) { "Keep drawing…" } else { "No enabled gestures" };
                text(hdc, self.body, TEXT_DIM, msg, row(top, self.px(24.0)), DT_LEFT);
            }
            for (n, c) in self.ranking.iter().take(ROWS).enumerate() {
                let y = top + n as i32 * self.px(34.0);
                let label = all.get(c.index).map(|g| g.action.label()).unwrap_or_default();
                let color = if c.matched() { TEXT } else { TEXT_DIM };
                text(hdc, self.body, color, &label, row(y, self.px(18.0)), DT_LEFT);
                text(hdc, self.body, color, &format!("{:.0}%", c.score()), row(y, self.px(18.0)), DT_RIGHT);
                let bar = row(y + self.px(21.0), self.px(6.0));
                round_fill(hdc, bar, self.px(3.0), BAR_BG);
                let filled = bar.left + ((bar.width() as f32) * c.score() / 100.0) as i32;
                if filled > bar.left {
                    round_fill(hdc, Rect { right: filled, ..bar }, self.px(3.0), if c.matched() { GOOD } else { WARN });
                }
                // The score this gesture needs.
                let need = bar.left + ((bar.width() as f32) * c.required() / 100.0) as i32;
                fill(hdc, Rect { left: need - 1, top: bar.top - self.px(3.0), right: need + 1, bottom: bar.bottom + self.px(3.0) }, TEXT);
            }
            let foot = format!("Strictness ×{:.2} · tray > Gesture Studio to tune", settings::get().tolerance);
            text(hdc, self.small, TEXT_DIM, &foot, row(p.bottom - self.px(24.0), self.px(18.0)), DT_LEFT);
        }
    }

    /// Trail color, headline, its color and a detail line for a finished gesture.
    fn verdict(&self, result: &GestureResult) -> (COLORREF, String, COLORREF, String) {
        let all = gestures::active();
        let name = |i: usize| all.get(i).map(|g| g.action.label()).unwrap_or_default();
        if result.cancelled {
            return (TEXT_DIM, "Cancelled".into(), TEXT_DIM, "nothing drawn".into());
        }
        if let Some(i) = result.fired {
            let c = result.ranking.first();
            let detail = c.map_or(String::new(), |c| format!("score {:.0}, needs {:.0}", c.score(), c.required()));
            return (GOOD, format!("✓ {}", name(i)), GOOD, detail);
        }
        if result.cooling_down {
            return (WARN, "Too soon after the last gesture".into(), WARN, "cooldown".into());
        }
        match result.ranking.first() {
            Some(c) => (
                WARN,
                "✗ No match".into(),
                WARN,
                format!("closest {} {:.0} < {:.0}", name(c.index), c.score(), c.required()),
            ),
            None => (WARN, "✗ No match".into(), WARN, "no gesture of that size".into()),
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
        DrawTextW(hdc, wide(s).as_ptr(), -1, &mut rc, align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
        SelectObject(hdc, old);
    }
}

unsafe extern "system" fn hud_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_TIMER if wparam == TIMER_ID => {
            tick();
            0
        }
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
                    fill(mem, rc, KEY);
                    HUD.with(|h| {
                        if let Ok(h) = h.try_borrow()
                            && let Some(h) = h.as_ref()
                        {
                            h.paint(mem);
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
