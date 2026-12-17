//! Vimium-style keys on StackFan's window-picking surfaces (the fan, the
//! launcher and the tiling overview), on the UI thread.
//!
//! The input hook only forwards keys while a surface is open, and only keys
//! the user meant for it (see key_gate). Here each key becomes a vim_keys
//! action, and `x` goes on to window_close, which decides between a single
//! close and the elevated double-x. Everything else that happens (another
//! key, the selection moving, the surface closing, focus leaving) cancels a
//! pending double-x, so a second `x` can never land on a different window.
//!
//! What counts as selected, for `x`:
//! - a window picked with h/j/k/l, the arrows, or a hint; or
//! - the window under the pointer, once the pointer has moved since the
//!   surface opened (a pointer that happened to rest there selects nothing).
//!
//! The selected window is outlined and named in the status line ("x closes
//! …"), so the target is never a guess. Nothing is selected by default.

use std::cell::{Cell, RefCell};
use std::time::Instant;

use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateRoundRectRgn, CreateSolidBrush, DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW, FillRgn, HDC, HFONT, SelectObject, SetBkMode, SetTextColor,
    TRANSPARENT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GW_OWNER, GetForegroundWindow, GetWindow, GetWindowThreadProcessId, IsWindow, KillTimer, SetTimer,
};

use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;

use crate::geom::Rect;
use crate::vim_keys::{Action, Id, Key, KeyEvent, Mode, Mods, Surface, Target, VimKeys};
use crate::win::{rgb, wide};
use crate::window_close::{Closer, Outcome, Platform};
use crate::{fan, launcher, log, tiling};

/// Pointer movement (px) after a surface opens before hovering selects.
pub const POINTER_SLOP: i32 = 4;
/// How long after asking a window to close a prompt from it (save changes?)
/// makes the surface step aside so the prompt can be answered.
const PROMPT_WATCH_MS: u128 = 4000;
/// Timer on the control window that drives window_close and the prompt watch.
const TIMER_ID: usize = 0x5649;
const TIMER_MS: u32 = 50;
/// How long a status message without a deadline stays up.
const STATUS_MS: u128 = 2500;

/// Flags packed with a forwarded key's virtual-key code.
const FLAG_REPEAT: isize = 1 << 16;
const FLAG_SHIFT: isize = 1 << 17;

const VK_BACK: u16 = 0x08;
const VK_TAB: u16 = 0x09;
const VK_RETURN: u16 = 0x0D;
const VK_ESCAPE: u16 = 0x1B;
const VK_SPACE: u16 = 0x20;
const VK_LEFT: u16 = 0x25;
const VK_UP: u16 = 0x26;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;
const VK_OEM_2: u16 = 0xBF;

/// A key as the hook forwards it (one LPARAM/WPARAM-sized value).
pub fn pack(vk: u16, repeat: bool, shift: bool) -> isize {
    vk as isize | if repeat { FLAG_REPEAT } else { 0 } | if shift { FLAG_SHIFT } else { 0 }
}

/// The virtual-key code and the key event in a packed key.
pub fn unpack(packed: isize) -> (u16, KeyEvent) {
    let vk = (packed & 0xFFFF) as u16;
    let ev = KeyEvent { key: translate(vk, packed & FLAG_SHIFT != 0), mods: Mods::default(), repeat: packed & FLAG_REPEAT != 0 };
    (vk, ev)
}

/// The surface in a forwarded key's WPARAM (`surface as usize`).
pub fn surface_from(w: usize) -> Option<Surface> {
    [Surface::Fan, Surface::Launcher, Surface::Overview].into_iter().find(|&s| s as usize == w)
}

/// The keys a surface takes from the hook (only plain ones, no Ctrl/Alt/Win).
pub fn claims(surface: Surface, vk: u16) -> bool {
    let common = matches!(vk, 0x30..=0x39 | 0x41..=0x5A)
        || [VK_BACK, VK_TAB, VK_RETURN, VK_ESCAPE, VK_LEFT, VK_UP, VK_RIGHT, VK_DOWN, VK_OEM_2].contains(&vk);
    match surface {
        // Space for search, + and - to zoom a preview.
        Surface::Launcher => common || [VK_SPACE, 0xBB, 0xBD, 0x6B, 0x6D].contains(&vk),
        Surface::Fan | Surface::Overview => common,
    }
}

/// What a key types, on any layout that puts letters, digits and / ? where
/// US keyboards do. (ToUnicode isn't called from the hook: it disturbs dead keys.)
pub fn translate(vk: u16, shift: bool) -> Key {
    match vk {
        0x41..=0x5A => {
            let c = (vk as u8 as char).to_ascii_lowercase();
            Key::Char(if shift { c.to_ascii_uppercase() } else { c })
        }
        0x30..=0x39 => Key::Char(vk as u8 as char),
        VK_SPACE => Key::Char(' '),
        VK_OEM_2 => Key::Char(if shift { '?' } else { '/' }),
        VK_RETURN => Key::Enter,
        VK_ESCAPE => Key::Esc,
        VK_BACK => Key::Backspace,
        VK_TAB => Key::Tab,
        VK_LEFT => Key::Left,
        VK_RIGHT => Key::Right,
        VK_UP => Key::Up,
        VK_DOWN => Key::Down,
        _ => Key::Other,
    }
}

/// One open surface's keyboard state.
pub struct Session {
    pub keys: VimKeys,
    opened_at: (i32, i32),
    pointer_live: bool,
    hovered: Option<Id>,
}

/// What the surface should do after a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Nothing changed.
    Nothing,
    /// Repaint (mode, labels, selection, status or help changed).
    Redraw,
    /// The search text changed: refilter from `keys.query()`.
    Search,
    /// Bring this window forward.
    Activate(Id),
    /// Close the surface.
    Dismiss,
    /// Asked this window to close: let its card go.
    Closing(Id),
}

impl Session {
    pub fn new(surface: Surface, cursor: (i32, i32)) -> Session {
        let mut keys = VimKeys::new(surface);
        keys.set_anchor(Some(cursor));
        cancel_close();
        Session { keys, opened_at: cursor, pointer_live: false, hovered: None }
    }

    /// The pointer is at `cursor`, over `hovered` (None: over no window
    /// card; pins and groups count as none). True when the selection changed.
    pub fn pointer(&mut self, cursor: (i32, i32), hovered: Option<Id>) -> bool {
        if !self.pointer_live {
            let (dx, dy) = (cursor.0 - self.opened_at.0, cursor.1 - self.opened_at.1);
            if dx.abs() < POINTER_SLOP && dy.abs() < POINTER_SLOP {
                return false;
            }
            self.pointer_live = true;
        }
        self.keys.set_anchor(Some(cursor));
        if hovered == self.hovered {
            return false;
        }
        self.hovered = hovered;
        // Hints, help and search keep the keyboard's selection.
        if self.keys.mode() != Mode::Normal && self.keys.mode() != Mode::Search {
            return false;
        }
        let changed = self.keys.selected() != hovered;
        if changed {
            self.keys.set_selected(hovered);
            cancel_close();
        }
        changed
    }

    /// The window set changed (one closed, the search refiltered).
    pub fn refresh(&mut self, targets: &[Target]) -> bool {
        let before = self.keys.selected();
        let a = self.keys.refresh(targets);
        if self.keys.selected() != before {
            cancel_close();
        }
        a != Action::Consumed
    }

    /// A key forwarded by the hook. `can_close(id)`: the target is a single
    /// live window (not a group, pin or hidden panel); the surface says why
    /// not otherwise.
    pub fn key(&mut self, packed: isize, targets: &[Target], can_close: impl Fn(Id) -> Result<(), String>) -> Step {
        let (_, ev) = unpack(packed);
        if ev.key == Key::Tab {
            // The launcher switches between search and commands; elsewhere Tab
            // is the surface's own (the overview steps into a group).
            cancel_close();
            if self.keys.surface() == Surface::Launcher && !ev.repeat {
                let to = if self.keys.mode() == Mode::Search { Mode::Normal } else { Mode::Search };
                self.keys.set_mode(to);
                return Step::Redraw;
            }
            return Step::Nothing;
        }
        let before = self.keys.selected();
        let action = self.keys.key(ev, targets);
        if !matches!(action, Action::CloseKey(_)) {
            cancel_close();
        }
        let step = match action {
            Action::Unhandled | Action::Consumed => {
                // An x that found nothing selected says how to select one.
                if self.keys.mode() == Mode::Normal && ev.key == Key::Char('x') && !ev.repeat && self.keys.selected().is_none() {
                    set_status("Select a window first: h j k l, f, or point at it".into(), None);
                    return Step::Redraw;
                }
                Step::Nothing
            }
            Action::Redraw | Action::Select(_) | Action::Stale => Step::Redraw,
            Action::SearchChanged => Step::Search,
            Action::Activate(id) => Step::Activate(id),
            Action::Dismiss => Step::Dismiss,
            Action::CloseKey(id) => match can_close(id) {
                Err(why) => {
                    cancel_close();
                    set_status(why, None);
                    Step::Redraw
                }
                Ok(()) => {
                    let outcome = close_key(id);
                    match outcome {
                        Outcome::Closing { .. } | Outcome::Closed { .. } => Step::Closing(id),
                        _ => Step::Redraw,
                    }
                }
            },
        };
        if self.keys.selected() != before && step == Step::Nothing {
            return Step::Redraw;
        }
        step
    }

    /// What the status line says: a close in progress, or what x would close.
    pub fn status(&self, title_of: impl Fn(Id) -> String) -> String {
        if let Some(s) = status() {
            return s;
        }
        match self.keys.mode() {
            Mode::Search => "Type to search · Tab for commands · ? help in commands".into(),
            Mode::Hints => format!("Type a hint to pick a window{}", if self.keys.typed().is_empty() { String::new() } else { format!(" · {}", self.keys.typed()) }),
            Mode::Help => "Esc or ? to close help".into(),
            Mode::Normal => {
                let tail = if self.keys.surface() == Surface::Launcher { " · / search · ? help" } else { " · ? help" };
                match self.keys.selected() {
                    Some(id) => format!("x closes “{}” · Enter switches{tail}", title_of(id)),
                    None => format!("h j k l or f to select{tail}"),
                }
            }
        }
    }
}

/// Short help for a surface, one line per key.
pub fn help_lines(surface: Surface) -> Vec<(&'static str, &'static str)> {
    let mut lines = vec![
        ("h j k l / arrows", "select the window that way"),
        ("f", "show letter hints; type one to switch"),
        ("Enter", "switch to the selected window"),
        ("x", "close the selected window"),
        ("x x", "close it as administrator (when it needs that)"),
    ];
    match surface {
        Surface::Launcher => {
            lines.push(("/  or  Tab", "search (every key types)"));
            lines.push(("Tab", "back to commands"));
        }
        Surface::Overview => lines.push(("Tab", "step into the selected group")),
        Surface::Fan => {}
    }
    lines.push(("?", "this help"));
    lines.push(("Esc", "back one step, then close"));
    lines
}

// ---------------------------------------------------------------- closing

/// window_close's state machine, whatever platform it runs on (tests give it
/// their own windows' platform).
pub trait Backend {
    fn close_key(&mut self, hwnd: isize, now: u32) -> Outcome;
    fn cancel(&mut self, now: u32);
    fn helper_done(&mut self, wparam: WPARAM, lparam: LPARAM, now: u32) -> Outcome;
    fn tick(&mut self, now: u32) -> Option<Outcome>;
    fn busy(&self) -> bool;
}

impl<P: Platform> Backend for Closer<P> {
    fn close_key(&mut self, hwnd: isize, now: u32) -> Outcome {
        Closer::close_key(self, hwnd, now)
    }
    fn cancel(&mut self, now: u32) {
        Closer::cancel(self, now)
    }
    fn helper_done(&mut self, wparam: WPARAM, lparam: LPARAM, now: u32) -> Outcome {
        Closer::helper_done(self, wparam, lparam, now)
    }
    fn tick(&mut self, now: u32) -> Option<Outcome> {
        Closer::tick(self, now)
    }
    fn busy(&self) -> bool {
        Closer::busy(self)
    }
}

thread_local! {
    static CLOSER: RefCell<Option<Box<dyn Backend>>> = const { RefCell::new(None) };
    /// Tests set the clock.
    static TEST_NOW: Cell<Option<u32>> = const { Cell::new(None) };
    static CONTROL: Cell<usize> = const { Cell::new(0) };
    static STATUS: RefCell<Option<(String, Option<u32>, Instant)>> = const { RefCell::new(None) };
    /// A window asked to close, watched for a prompt the surface might cover.
    static WATCH: Cell<Option<(isize, u32, Instant)>> = const { Cell::new(None) };
    static EPOCH: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// The posted message window_close's UAC worker answers with.
pub const WM_APP_CLOSE_DONE: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 13;

/// Call once on the UI thread with the control window.
pub fn init(control: HWND) {
    CONTROL.set(control as usize);
    CLOSER.with_borrow_mut(|c| *c = Some(Box::new(Closer::new(control, WM_APP_CLOSE_DONE))));
}

#[cfg(test)]
pub fn init_for_tests(backend: Box<dyn Backend>) {
    CLOSER.with_borrow_mut(|c| *c = Some(backend));
    STATUS.with_borrow_mut(|s| *s = None);
    WATCH.set(None);
}

#[cfg(test)]
pub fn set_test_now(ms: u32) {
    TEST_NOW.set(Some(ms));
}

fn now_ms() -> u32 {
    if let Some(t) = TEST_NOW.get() {
        return t;
    }
    let epoch = EPOCH.get().unwrap_or_else(|| {
        let e = Instant::now();
        EPOCH.set(Some(e));
        e
    });
    epoch.elapsed().as_millis() as u32
}

fn close_key(id: Id) -> Outcome {
    let outcome = CLOSER.with_borrow_mut(|c| c.as_mut().map_or(Outcome::Nothing, |c| c.close_key(id, now_ms())));
    log!("x on \"{}\": {outcome:?}", crate::win::title(id as HWND));
    show(&outcome);
    if let Outcome::Closing { .. } | Outcome::Closed { .. } = outcome {
        watch(id);
    }
    keep_ticking();
    outcome
}

/// Forget a pending double-x.
pub fn cancel_close() {
    let busy = CLOSER.with_borrow_mut(|c| {
        let Some(c) = c.as_mut() else { return false };
        let busy = c.busy();
        c.cancel(now_ms());
        busy
    });
    if busy {
        clear_status();
    }
}

/// window_close's UAC worker finished (WM_APP_CLOSE_DONE on the control window).
pub fn helper_done(wparam: WPARAM, lparam: LPARAM) {
    let outcome = CLOSER.with_borrow_mut(|c| c.as_mut().map(|c| c.helper_done(wparam, lparam, now_ms())));
    if let Some(o) = outcome {
        log!("elevated close: {o:?}");
        if let Outcome::Closing { hwnd, .. } | Outcome::Closed { hwnd, .. } = o {
            watch(hwnd);
        }
        show(&o);
        redraw_active();
    }
}

/// The control window's timer: window_close's deadlines and the prompt watch.
pub fn on_timer(wparam: WPARAM) -> bool {
    if wparam != TIMER_ID {
        return false;
    }
    let t = now_ms();
    let outcome = CLOSER.with_borrow_mut(|c| c.as_mut().and_then(|c| c.tick(t)));
    if let Some(o) = outcome {
        show(&o);
        if o.status().is_none() {
            clear_status();
        }
        redraw_active();
    }
    if STATUS.with_borrow(|s| s.as_ref().is_some_and(|(_, until, at)| until.map_or(at.elapsed().as_millis() > STATUS_MS, |u| t > u))) {
        clear_status();
        redraw_active();
    }
    if prompt_showing() {
        log!("a closing window is asking something: stepping aside");
        dismiss_active();
    }
    let busy = CLOSER.with_borrow(|c| c.as_ref().is_some_and(|c| c.busy()));
    if !busy && WATCH.get().is_none() && STATUS.with_borrow(|s| s.is_none()) {
        unsafe { KillTimer(CONTROL.get() as HWND, TIMER_ID) };
    }
    true
}

fn keep_ticking() {
    unsafe { SetTimer(CONTROL.get() as HWND, TIMER_ID, TIMER_MS, None) };
}

fn show(outcome: &Outcome) {
    if let Some(s) = outcome.status() {
        let until = match outcome {
            Outcome::Armed { until_ms, .. } => Some(*until_ms),
            _ => None,
        };
        set_status(s, until);
    }
}

fn set_status(s: String, until: Option<u32>) {
    STATUS.with_borrow_mut(|st| *st = Some((s, until, Instant::now())));
    keep_ticking();
}

fn clear_status() {
    STATUS.with_borrow_mut(|s| *s = None);
}

pub fn status() -> Option<String> {
    STATUS.with_borrow(|s| s.as_ref().map(|(t, _, _)| t.clone()))
}

fn pid_of(h: isize) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h as HWND, &mut pid) };
    pid
}

fn watch(h: isize) {
    WATCH.set(Some((h, pid_of(h), Instant::now())));
    keep_ticking();
}

/// A window asked to close is still there and asking something: its owner
/// is disabled under a modal prompt, or another window of its process took
/// the focus.
fn prompt_showing() -> bool {
    let Some((h, pid, since)) = WATCH.get() else { return false };
    if since.elapsed().as_millis() > PROMPT_WATCH_MS || unsafe { IsWindow(h as HWND) } == 0 || pid_of(h) != pid {
        WATCH.set(None);
        return false;
    }
    let fg = unsafe { GetForegroundWindow() } as isize;
    let asking = asking(h, fg);
    if asking {
        WATCH.set(None);
    }
    asking && any_open()
}

/// Window `h`, asked to close, is asking something back: it's disabled under
/// its own modal prompt, or the focused window `fg` is one it owns (a dialog
/// or popup of its own). Another window of the same app that happens to have
/// the focus is not a prompt.
fn asking(h: isize, fg: isize) -> bool {
    if unsafe { IsWindowEnabled(h as HWND) } == 0 {
        return true;
    }
    let mut w = fg as HWND;
    for _ in 0..8 {
        if w.is_null() {
            break;
        }
        w = unsafe { GetWindow(w, GW_OWNER) };
        if w as isize == h {
            return true;
        }
    }
    false
}

/// What's being watched for a prompt (tests).
#[cfg(test)]
fn watched() -> Option<isize> {
    WATCH.get().map(|(h, _, _)| h)
}

fn any_open() -> bool {
    fan::is_open() || launcher::is_open() || tiling::view_open()
}

/// Closes whichever surface is open (focus left, or a prompt needs answering).
pub fn dismiss_active() {
    cancel_close();
    fan::cancel();
    launcher::cancel();
    tiling::dismiss_view();
}

/// Repaints whichever surface is open (its status line changed).
pub fn redraw_active() {
    fan::redraw();
    launcher::redraw();
    tiling::redraw_view();
}

// ---------------------------------------------------------------- painting

const HINT_BG: COLORREF = rgb(255, 214, 92);
const HINT_FG: COLORREF = rgb(32, 26, 8);
const HINT_TYPED: COLORREF = rgb(150, 120, 40);
const PANEL_BG: COLORREF = rgb(24, 26, 30);
const PANEL_FG: COLORREF = rgb(236, 238, 242);
const PANEL_DIM: COLORREF = rgb(150, 156, 166);

unsafe fn round_fill(hdc: HDC, r: Rect, radius: i32, color: COLORREF) {
    unsafe {
        let rgn = CreateRoundRectRgn(r.left, r.top, r.right + 1, r.bottom + 1, radius, radius);
        let brush = CreateSolidBrush(color);
        FillRgn(hdc, rgn, brush);
        DeleteObject(brush);
        DeleteObject(rgn);
    }
}

unsafe fn measure(hdc: HDC, s: &str) -> (i32, i32) {
    let w = wide(s);
    let mut r = RECT { left: 0, top: 0, right: 4000, bottom: 0 };
    unsafe { DrawTextW(hdc, w.as_ptr(), -1, &mut r, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX) };
    (r.right, r.bottom)
}

unsafe fn draw(hdc: HDC, s: &str, r: Rect, color: COLORREF, align: u32) {
    let w = wide(s);
    let mut rc = r.to_win();
    unsafe {
        SetTextColor(hdc, color);
        DrawTextW(hdc, w.as_ptr(), -1, &mut rc, align | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
    }
}

/// Hint badges at the top-left of each target rect: the typed part dimmed,
/// labels that no longer match hidden.
pub unsafe fn paint_hints(hdc: HDC, font: HFONT, scale: f32, keys: &VimKeys, rect_of: impl Fn(Id) -> Option<Rect>) {
    if !keys.hints_visible() {
        return;
    }
    let typed = keys.typed();
    unsafe {
        let old = SelectObject(hdc, font);
        SetBkMode(hdc, TRANSPARENT as _);
        for (id, label) in keys.hints() {
            if !label.starts_with(typed) {
                continue;
            }
            let Some(r) = rect_of(id) else { continue };
            let up = label.to_uppercase();
            let (tw, th) = measure(hdc, &up);
            let pad = (6.0 * scale) as i32;
            let (x, y) = (r.left + pad, r.top + pad);
            let badge = Rect { left: x, top: y, right: x + tw + 2 * pad, bottom: y + th + pad };
            round_fill(hdc, badge, (6.0 * scale) as i32, HINT_BG);
            let split = typed.len().min(up.len());
            let (done, rest) = up.split_at(split);
            let (dw, _) = if done.is_empty() { (0, 0) } else { measure(hdc, done) };
            let inner = Rect { left: badge.left + pad, top: badge.top, right: badge.right, bottom: badge.bottom };
            if !done.is_empty() {
                draw(hdc, done, inner, HINT_TYPED, DT_LEFT);
            }
            draw(hdc, rest, Rect { left: inner.left + dw, ..inner }, HINT_FG, DT_LEFT);
        }
        SelectObject(hdc, old);
    }
}

/// The status line: a dark pill centered at `center_x`, top at `top`.
/// Returns the rect painted.
pub unsafe fn paint_status(hdc: HDC, font: HFONT, scale: f32, text: &str, center_x: i32, top: i32, max_w: i32) -> Rect {
    unsafe {
        let old = SelectObject(hdc, font);
        SetBkMode(hdc, TRANSPARENT as _);
        let (tw, th) = measure(hdc, text);
        let pad = (12.0 * scale) as i32;
        let w = (tw + 2 * pad).min(max_w);
        let r = Rect { left: center_x - w / 2, top, right: center_x + w / 2, bottom: top + th + pad };
        round_fill(hdc, r, (10.0 * scale) as i32, PANEL_BG);
        draw(hdc, text, Rect { left: r.left + pad, right: r.right - pad, ..r }, PANEL_FG, DT_CENTER);
        SelectObject(hdc, old);
        r
    }
}

/// The help card, centered in `area`. Returns the rect painted.
pub unsafe fn paint_help(hdc: HDC, font: HFONT, scale: f32, surface: Surface, area: Rect) -> Rect {
    let lines = help_lines(surface);
    unsafe {
        let old = SelectObject(hdc, font);
        SetBkMode(hdc, TRANSPARENT as _);
        let key_w = lines.iter().map(|(k, _)| measure(hdc, k).0).max().unwrap_or(0);
        let text_w = lines.iter().map(|(_, t)| measure(hdc, t).0).max().unwrap_or(0);
        let (_, lh) = measure(hdc, "Hg");
        let line = lh + (6.0 * scale) as i32;
        let pad = (18.0 * scale) as i32;
        let gap = (20.0 * scale) as i32;
        let w = key_w + gap + text_w + 2 * pad;
        let h = line * (lines.len() as i32 + 1) + 2 * pad;
        let (cx, cy) = ((area.left + area.right) / 2, (area.top + area.bottom) / 2);
        let r = Rect { left: cx - w / 2, top: cy - h / 2, right: cx + w / 2, bottom: cy + h / 2 };
        round_fill(hdc, r, (14.0 * scale) as i32, PANEL_BG);
        let mut y = r.top + pad;
        draw(hdc, "Keys", Rect { left: r.left + pad, top: y, right: r.right - pad, bottom: y + line }, PANEL_DIM, DT_LEFT);
        y += line;
        for (k, t) in lines {
            let kr = Rect { left: r.left + pad, top: y, right: r.left + pad + key_w, bottom: y + line };
            draw(hdc, k, kr, HINT_BG, DT_LEFT);
            draw(hdc, t, Rect { left: kr.right + gap, right: r.right - pad, ..kr }, PANEL_FG, DT_LEFT);
            y += line;
        }
        SelectObject(hdc, old);
        r
    }
}

#[cfg(test)]
mod tests {
    //! The keys' whole way on the UI side, with real windows: the gate's
    //! decision (what the hook does), the packed key, the surface session,
    //! vim_keys, window_close and the WM_CLOSE it posts. The windows are the
    //! test's own, on a hidden desktop that's never shown; elevation is
    //! simulated (a window is reported as elevated and the UAC helper is
    //! recorded, never started). Only the low-level hook itself isn't driven:
    //! that would take synthetic input on the real desktop.
    use super::*;
    use crate::key_gate::{Decision, Opening, Router};
    use crate::window_close::{HelperRequest, Privilege, Target as CloseTarget, Why, Win32};
    use std::cell::RefCell as StdRefCell;
    use std::mem::zeroed;
    use std::ptr::{null, null_mut};
    use std::rc::Rc;
    use std::sync::Mutex;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::StationsAndDesktops::{CloseDesktop, CreateDesktopW, SetThreadDesktop};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
        TranslateMessage, WM_CLOSE, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };

    static SERIAL: Mutex<()> = Mutex::new(());
    /// Every WM_CLOSE a test window got, by window.
    static CLOSES: Mutex<Vec<isize>> = Mutex::new(Vec::new());

    /// Counts its WM_CLOSEs and stays open (an app whose user said Cancel).
    unsafe extern "system" fn count_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
        if msg == WM_CLOSE {
            CLOSES.lock().unwrap().push(hwnd as isize);
            return 0;
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// Asks "save changes?" on WM_CLOSE: disabled under its prompt, like a modal dialog's owner.
    unsafe extern "system" fn prompt_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
        if msg == WM_CLOSE {
            CLOSES.lock().unwrap().push(hwnd as isize);
            unsafe { EnableWindow(hwnd, 0) };
            return 0;
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn on_hidden_desktop(name: &str, f: impl FnOnce() + Send + 'static) {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        CLOSES.lock().unwrap().clear();
        let name = format!("StackFanVimTest-{}-{name}", std::process::id());
        let result = std::thread::spawn(move || unsafe {
            let desk = CreateDesktopW(wide(&name).as_ptr(), null(), null(), 0, 0x10000000, null());
            assert!(!desk.is_null(), "couldn't make a hidden desktop");
            assert!(SetThreadDesktop(desk) != 0);
            let hinst = GetModuleHandleW(null());
            crate::win::register_class(hinst, "StackFanVimTestCount", Some(count_proc), null_mut());
            crate::win::register_class(hinst, "StackFanVimTestPrompt", Some(prompt_proc), null_mut());
            crate::win::register_class(hinst, "StackFanVimTestPlain", Some(DefWindowProcW), null_mut());
            f();
            pump();
            CloseDesktop(desk);
        })
        .join();
        if let Err(e) = result {
            std::panic::resume_unwind(e);
        }
    }

    fn window(class: &str, title: &str) -> isize {
        unsafe {
            let h = CreateWindowExW(
                0,
                wide(class).as_ptr(),
                wide(title).as_ptr(),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                100,
                100,
                400,
                300,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            assert!(!h.is_null());
            h as isize
        }
    }

    fn pump() {
        unsafe {
            let mut msg: MSG = zeroed();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    fn closes(h: isize) -> usize {
        pump();
        CLOSES.lock().unwrap().iter().filter(|&&c| c == h).count()
    }

    /// The real platform for the test's own windows, reporting some of them as
    /// elevated, and recording the UAC helper instead of starting it.
    struct Elevating {
        inner: Win32,
        elevated: Vec<isize>,
        launched: Rc<StdRefCell<Vec<isize>>>,
    }

    impl Platform for Elevating {
        fn inspect(&self, hwnd: isize) -> Result<CloseTarget, Why> {
            let mut t = self.inner.inspect(hwnd)?;
            if self.elevated.contains(&hwnd) {
                t.privilege = Privilege::Elevated;
            }
            Ok(t)
        }
        fn self_elevated(&self) -> bool {
            false
        }
        fn post_close(&self, hwnd: isize) -> bool {
            self.inner.post_close(hwnd)
        }
        fn launch_helper(&mut self, _ticket: u32, req: HelperRequest) -> bool {
            self.launched.borrow_mut().push(req.id.hwnd);
            true
        }
        fn now_filetime(&self) -> u64 {
            self.inner.now_filetime()
        }
        fn begin_press(&self) {
            self.inner.begin_press()
        }
        fn end_press(&self) {
            self.inner.end_press()
        }
    }

    /// Installs window_close for the test's windows; returns the UAC helper log.
    fn closer(elevated: &[isize]) -> Rc<StdRefCell<Vec<isize>>> {
        let launched = Rc::new(StdRefCell::new(Vec::new()));
        let platform =
            Elevating { inner: Win32::for_tests(null_mut(), 0), elevated: elevated.to_vec(), launched: launched.clone() };
        init_for_tests(Box::new(Closer::with_platform(platform)));
        launched
    }

    const X: u16 = 0x58;
    const TAB: u16 = 0x09;
    const ESC: u16 = 0x1B;
    const A_RECT: Rect = Rect { left: 0, top: 0, right: 400, bottom: 300 };
    const B_RECT: Rect = Rect { left: 500, top: 0, right: 900, bottom: 300 };
    /// Where the pointer was when the surface opened: on neither card.
    const OPENED_AT: (i32, i32) = (450, 600);

    /// A surface as the hook (the production `Router`) and the UI thread see it.
    struct Surf {
        router: Router,
        opening: Option<Opening>,
        s: Session,
        targets: Vec<Target>,
        steps: Vec<Step>,
        focus: bool,
    }

    impl Surf {
        fn new(surface: Surface, targets: Vec<Target>) -> Surf {
            Surf { router: Router::new(), opening: None, s: Session::new(surface, OPENED_AT), targets, steps: Vec::new(), focus: true }
        }

        fn open(&mut self, t: u32) {
            self.opening = Some(Opening { epoch: 1, at: t });
        }

        /// The surface is gone (it closed after losing the focus).
        fn gone(&mut self) {
            self.opening = None;
        }

        /// A key going down at `t`, routed as the hook routes it.
        fn down(&mut self, vk: u16, t: u32) -> Decision {
            let claimed = self.opening.is_some() && claims(self.s.keys.surface(), vk);
            let d = self.router.down(vk as usize, t, self.opening, claimed, false, self.focus);
            match d {
                Decision::Forward { repeat } => {
                    set_test_now(t);
                    let step = self.s.key(pack(vk, repeat, false), &self.targets, |_| Ok(()));
                    if let Step::Closing(id) = step {
                        self.targets.retain(|tg| tg.id != id);
                        self.s.refresh(&self.targets);
                    }
                    self.steps.push(step);
                }
                Decision::Lost { .. } => dismiss_active(),
                Decision::Pass | Decision::Swallow => {}
            }
            d
        }

        fn up(&mut self, vk: u16) {
            self.router.up(vk as usize);
        }

        fn tap(&mut self, vk: u16, t: u32) -> Decision {
            let d = self.down(vk, t);
            self.up(vk);
            d
        }

        fn type_text(&mut self, text: &str, mut t: u32, gap: u32) -> (Vec<Decision>, u32) {
            let mut out = Vec::new();
            for c in text.chars() {
                out.push(self.tap(c.to_ascii_uppercase() as u16, t));
                t += gap;
            }
            (out, t)
        }

        fn point(&mut self, p: (i32, i32), over: Option<isize>) {
            self.s.pointer(p, over);
        }
    }

    fn two(a: isize, b: isize) -> Vec<Target> {
        vec![Target { id: a, rect: A_RECT }, Target { id: b, rect: B_RECT }]
    }

    fn says_again() -> bool {
        status().is_some_and(|s| s.contains("X again"))
    }

    #[test]
    fn typing_explorer_as_the_fan_opens_types_it_and_closes_nothing() {
        on_hidden_desktop("explorer-fan", || {
            let (a, b) = (window("StackFanVimTestCount", "A"), window("StackFanVimTestCount", "B"));
            closer(&[]);
            let mut f = Surf::new(Surface::Fan, two(a, b));
            // "e" goes to the app, the gesture opens the fan, and the rest follows.
            let (r, t) = f.type_text("e", 10_000, 110);
            assert_eq!(r, vec![Decision::Pass]);
            f.open(t);
            // Even with a window pointed at, typing isn't a command.
            f.point((100, 100), Some(a));
            let (r, _) = f.type_text("xplorer", t, 110);
            assert!(r.iter().all(|r| *r == Decision::Pass), "every key reached the app: {r:?}");
            assert!(f.steps.is_empty());
            assert_eq!((closes(a), closes(b)), (0, 0));
        });
    }

    #[test]
    fn typing_explorer_in_the_launcher_searches_for_it() {
        on_hidden_desktop("explorer-launcher", || {
            let (a, b) = (window("StackFanVimTestCount", "A"), window("StackFanVimTestCount", "B"));
            closer(&[]);
            let mut l = Surf::new(Surface::Launcher, two(a, b));
            l.open(0);
            l.point((100, 100), Some(a));
            let (r, _) = l.type_text("explorer", 5_000, 120);
            assert!(r.iter().all(|r| matches!(r, Decision::Forward { .. })), "the launcher's search took them");
            assert_eq!(l.s.keys.mode(), Mode::Search);
            assert_eq!(l.s.keys.query(), "explorer");
            assert!(l.steps.iter().all(|s| *s == Step::Search));
            // Names starting with f, x, h, j, k or l search too.
            l.tap(ESC, 7_000);
            l.type_text("fxhjkl", 7_100, 120);
            assert_eq!(l.s.keys.query(), "fxhjkl");
            assert_eq!((closes(a), closes(b)), (0, 0));
        });
    }

    #[test]
    fn x_held_over_two_windows_closes_only_the_first() {
        on_hidden_desktop("held-x", || {
            let (a, b) = (window("StackFanVimTestCount", "A"), window("StackFanVimTestCount", "B"));
            closer(&[]);
            let mut f = Surf::new(Surface::Fan, two(a, b));
            f.open(0);
            f.point((100, 100), Some(a));
            assert_eq!(f.down(X, 2_000), Decision::Forward { repeat: false });
            assert_eq!(f.steps.last(), Some(&Step::Closing(a)));
            // Autorepeat while the pointer crosses onto B: nothing more.
            for (k, t) in (2_500..4_000).step_by(33).enumerate() {
                if k == 10 {
                    f.point((700, 100), Some(b));
                }
                assert_eq!(f.down(X, t), Decision::Forward { repeat: true });
            }
            f.up(X);
            assert_eq!((closes(a), closes(b)), (1, 0), "one WM_CLOSE, to A only");
        });
    }

    #[test]
    fn a_quick_second_x_never_closes_the_next_window() {
        on_hidden_desktop("rapid-x", || {
            let (a, b) = (window("StackFanVimTestCount", "A"), window("StackFanVimTestCount", "B"));
            closer(&[]);
            let mut f = Surf::new(Surface::Fan, two(a, b));
            f.open(0);
            f.point((100, 100), Some(a));
            f.tap(X, 2_000);
            // A's card goes; the pointer is already over B when x comes again.
            f.point((700, 100), Some(b));
            f.tap(X, 2_200);
            assert_eq!((closes(a), closes(b)), (1, 0), "the second x was inside the guard");
            // Later, a deliberate x on B closes it.
            f.tap(X, 3_000);
            assert_eq!(closes(b), 1);
        });
    }

    #[test]
    fn double_x_needs_the_same_window_both_times() {
        on_hidden_desktop("xx-selection", || {
            let (a, b) = (window("StackFanVimTestCount", "A"), window("StackFanVimTestCount", "B"));
            let launched = closer(&[a, b]);
            let mut f = Surf::new(Surface::Fan, two(a, b));
            f.open(0);
            f.point((100, 100), Some(a));
            f.tap(X, 2_000);
            assert!(says_again(), "{:?}", status());
            // The pointer moves the selection to B: the arm is gone.
            f.point((700, 100), Some(b));
            f.tap(X, 2_200);
            assert!(launched.borrow().is_empty(), "no UAC for a different window");
            // A keyboard move between the two x's cancels too.
            f.tap(0x48 /* h */, 4_000);
            assert_eq!(f.s.keys.selected(), Some(a));
            f.tap(X, 4_100);
            f.tap(0x4C /* l */, 4_200);
            f.tap(X, 4_300);
            assert!(launched.borrow().is_empty());
            // Two x's on the same window ask Windows once.
            f.tap(X, 6_000);
            f.tap(X, 6_200);
            assert_eq!(*launched.borrow(), vec![b]);
            assert_eq!((closes(a), closes(b)), (0, 0), "StackFan itself posts nothing to an elevated window");
        });
    }

    #[test]
    fn focus_leaving_hands_keys_back_and_forgets_the_first_x() {
        on_hidden_desktop("focus", || {
            let a = window("StackFanVimTestCount", "A");
            let launched = closer(&[a]);
            let mut f = Surf::new(Surface::Fan, vec![Target { id: a, rect: A_RECT }]);
            f.open(0);
            f.point((100, 100), Some(a));
            f.tap(X, 2_000);
            assert!(says_again());
            // Another program takes the focus before the second x.
            f.focus = false;
            assert_eq!(f.tap(X, 2_200), Decision::Lost { swallow: true }, "the second x goes nowhere");
            assert!(!says_again(), "the first x is forgotten");
            assert_eq!(f.tap(X, 2_250), Decision::Swallow, "nor does a third, while the fan is still closing");
            f.gone();
            assert_eq!(f.tap(X, 2_300), Decision::Pass, "once it's gone, x types into that program");
            assert!(launched.borrow().is_empty());
            assert_eq!(closes(a), 0);
        });
    }

    #[test]
    fn search_then_tab_then_x_closes_nothing_until_something_is_selected() {
        on_hidden_desktop("search-tab-x", || {
            let (a, b) = (window("StackFanVimTestCount", "A"), window("StackFanVimTestCount", "B"));
            closer(&[]);
            let mut l = Surf::new(Surface::Launcher, two(a, b));
            l.open(0);
            l.type_text("ex", 1_000, 120);
            l.tap(TAB, 2_000);
            assert_eq!(l.s.keys.mode(), Mode::Normal);
            assert_eq!(l.s.keys.selected(), None, "entering commands selects nothing");
            l.tap(X, 2_100);
            assert!(status().is_some_and(|s| s.starts_with("Select a window first")));
            assert_eq!((closes(a), closes(b)), (0, 0));
            // An explicit selection, named in the status line, then x.
            l.tap(0x27 /* Right */, 3_000);
            let sel = l.s.keys.selected().expect("selected");
            clear_status();
            assert!(l.s.status(|_| "Doc".into()).starts_with("x closes \u{201c}Doc\u{201d}"));
            l.tap(X, 3_100);
            assert_eq!(closes(sel), 1);
        });
    }

    #[test]
    fn the_first_elevated_x_is_forgotten_on_going_back_to_search() {
        on_hidden_desktop("xx-search", || {
            let a = window("StackFanVimTestCount", "A");
            let launched = closer(&[a]);
            let mut l = Surf::new(Surface::Launcher, vec![Target { id: a, rect: A_RECT }]);
            l.open(0);
            l.tap(TAB, 1_000);
            l.tap(0x48 /* h */, 1_100);
            assert_eq!(l.s.keys.selected(), Some(a));
            l.tap(X, 1_200);
            assert!(says_again());
            // Back to search: x is a letter there, and the arm is gone.
            l.tap(TAB, 1_300);
            assert_eq!(l.s.keys.mode(), Mode::Search);
            assert!(status().is_none(), "the prompt to press x again is gone");
            l.tap(X, 1_400);
            assert_eq!(l.s.keys.query(), "x");
            l.tap(TAB, 1_500);
            l.tap(X, 1_600);
            assert!(launched.borrow().is_empty(), "never taken as the second x");
            assert!(!says_again(), "too soon after the cancel: swallowed");
            l.tap(X, 2_500);
            assert!(launched.borrow().is_empty());
            assert!(says_again(), "a new first x");
        });
    }

    #[test]
    fn hints_pick_without_closing_and_x_is_inert_while_they_show() {
        on_hidden_desktop("hints", || {
            let (a, b) = (window("StackFanVimTestCount", "A"), window("StackFanVimTestCount", "B"));
            closer(&[]);
            let mut f = Surf::new(Surface::Fan, two(a, b));
            f.open(0);
            f.tap(0x46 /* f */, 1_000);
            assert_eq!(f.s.keys.mode(), Mode::Hints);
            f.tap(X, 1_100);
            assert_eq!(f.s.keys.mode(), Mode::Hints);
            let label = f.s.keys.hints().find(|(i, _)| *i == b).map(|(_, l)| l.to_string()).unwrap();
            for c in label.chars() {
                f.tap(c.to_ascii_uppercase() as u16, 1_200);
            }
            assert_eq!(f.steps.last(), Some(&Step::Activate(b)));
            assert_eq!((closes(a), closes(b)), (0, 0));
        });
    }

    #[test]
    fn a_resting_pointer_selects_nothing() {
        on_hidden_desktop("resting", || {
            let a = window("StackFanVimTestCount", "A");
            closer(&[]);
            let mut f = Surf::new(Surface::Fan, vec![Target { id: a, rect: A_RECT }]);
            // The pointer was over A when the fan opened and stays within the slop.
            f.s = Session::new(Surface::Fan, (100, 100));
            f.open(0);
            f.point((102, 101), Some(a));
            assert_eq!(f.s.keys.selected(), None);
            f.tap(X, 1_000);
            assert_eq!(closes(a), 0);
            f.point((140, 120), Some(a));
            assert_eq!(f.s.keys.selected(), Some(a), "a moved pointer selects");
            f.tap(ESC, 1_200);
            assert_eq!(f.steps.last(), Some(&Step::Dismiss));
        });
    }

    #[test]
    fn a_save_prompt_makes_the_surface_step_aside() {
        on_hidden_desktop("prompt", || {
            let a = window("StackFanVimTestPrompt", "Unsaved");
            closer(&[]);
            let mut f = Surf::new(Surface::Fan, vec![Target { id: a, rect: A_RECT }]);
            f.open(0);
            f.point((100, 100), Some(a));
            f.tap(X, 1_000);
            assert_eq!(watched(), Some(a));
            assert!(!asking(a, 0), "not yet: the app hasn't handled WM_CLOSE");
            assert_eq!(closes(a), 1);
            assert!(asking(a, 0), "its prompt is up: the surface steps aside");
            unsafe { DestroyWindow(a as HWND) };
        });
    }

    #[test]
    fn closing_the_focused_window_leaves_the_next_command_to_the_surface() {
        on_hidden_desktop("refocus", || {
            // A had the focus when the fan opened; C is behind it.
            let (a, c) = (window("StackFanVimTestPlain", "A"), window("StackFanVimTestCount", "C"));
            closer(&[]);
            let mut f = Surf::new(Surface::Fan, two(a, c));
            f.open(0);
            f.point((100, 100), Some(a));
            f.tap(X, 1_000);
            pump();
            assert!(unsafe { IsWindow(a as HWND) } == 0, "A accepted the close");
            // Windows focuses C: the hook classifies that as A going away, not a switch.
            let alive = unsafe { IsWindow(a as HWND) } != 0;
            f.focus = !matches!(crate::key_gate::focus(c, a, false, alive), crate::key_gate::Focus::Other);
            assert!(f.focus);
            // So l and Enter are the fan's: nothing reaches C.
            assert_eq!(f.tap(0x4C, 1_400), Decision::Forward { repeat: false });
            assert_eq!(f.s.keys.selected(), Some(c));
            assert_eq!(f.tap(0x0D, 1_500), Decision::Forward { repeat: false });
            assert_eq!(f.steps.last(), Some(&Step::Activate(c)));
            assert_eq!(closes(c), 0);
            unsafe { DestroyWindow(c as HWND) };
        });
    }

    #[test]
    fn a_focused_sibling_window_is_not_a_prompt_but_an_owned_dialog_is() {
        on_hidden_desktop("prompt-vs-sibling", || {
            let a = window("StackFanVimTestCount", "Background doc");
            // Another window of the same app, already focused: not a prompt.
            let sibling = window("StackFanVimTestCount", "Other doc");
            assert!(!asking(a, sibling), "same process, not owned by the closing window");
            assert!(!asking(a, 0));
            // A dialog the closing window owns ("Save changes?") is.
            let dialog = unsafe {
                CreateWindowExW(
                    0,
                    wide("StackFanVimTestCount").as_ptr(),
                    wide("Save changes?").as_ptr(),
                    WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                    150,
                    150,
                    200,
                    100,
                    a as HWND,
                    null_mut(),
                    GetModuleHandleW(null()),
                    null(),
                )
            } as isize;
            assert!(dialog != 0);
            assert!(asking(a, dialog));
            // As is the closing window disabled under its prompt, whatever has the focus.
            unsafe { EnableWindow(a as HWND, 0) };
            assert!(asking(a, sibling));
            for h in [dialog, sibling, a] {
                unsafe { DestroyWindow(h as HWND) };
            }
        });
    }

    #[test]
    fn keys_pack_and_translate() {
        let (vk, ev) = unpack(pack(0xBF, true, true));
        assert_eq!((vk, ev.key, ev.repeat), (0xBF, Key::Char('?'), true));
        assert_eq!(translate(0x58, false), Key::Char('x'));
        assert_eq!(translate(0x58, true), Key::Char('X'), "Shift+X isn't x");
        assert!(!claims(Surface::Fan, 0x20), "space stays the app's behind the fan");
        assert!(claims(Surface::Launcher, 0x20));
        assert_eq!(surface_from(Surface::Overview as usize), Some(Surface::Overview));
    }
}
