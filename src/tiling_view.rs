//! A zoomed-out overview of the arranged windows, with a camera that steps
//! into one group (a tab group or stack) and back out.
//!
//! The overview is one topmost, never-activated host window covering a
//! monitor's work area. Each window is shown where it really is, projected
//! through a camera: opening starts at the real layout (scale 1) and zooms
//! out until every panel fits; stepping in zooms onto a group and spreads its
//! members side by side, with the other panels still drawn, dimmed, around
//! it. Stepping out reverses the same path, also halfway through.
//!
//! Live content comes from temporary DWM thumbnails, at most MAX_THUMBS at a
//! time. Every thumbnail is clipped to the work area (the host is exactly the
//! work area, and each source rectangle is cut to match), so nothing spills
//! onto another monitor, and panels wholly outside it are culled. A panel too
//! small to read, minimized, cloaked, beyond the budget, or whose thumbnail
//! DWM refused is drawn compact instead: its icon and label. Nothing is
//! captured or saved; thumbnails are unregistered when the view closes,
//! including on drop.
//!
//! The projection, layout, animation, culling and hit testing are pure (see
//! `Scene`), so tests cover them without windows; hit tests use exactly the
//! rectangles that are drawn.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::mem::zeroed;
use std::ptr::{null, null_mut};
use std::time::Instant;

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DwmRegisterThumbnail, DwmUnregisterThumbnail,
    DwmUpdateThumbnailProperties,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateRoundRectRgn, CreateSolidBrush, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint,
    FillRect, FillRgn, HDC, HFONT, InvalidateRect, PAINTSTRUCT, SRCCOPY, SelectObject, SetBkMode, SetTextColor,
    TRANSPARENT,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DI_NORMAL, DefWindowProcW, DestroyWindow, DrawIconEx, GCLP_HICON, GWLP_USERDATA,
    GetClassLongPtrW, GetWindowLongPtrW, HICON, ICON_BIG, ICON_SMALL2, IsIconic, IsWindow, KillTimer, MA_NOACTIVATE,
    PostMessageW, SMTO_ABORTIFHUNG, SPI_GETCLIENTAREAANIMATION, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SendMessageTimeoutW,
    SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW, WM_APP, WM_DISPLAYCHANGE,
    WM_ERASEBKGND, WM_GETICON, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONUP,
    WM_TIMER, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, HWND_TOPMOST,
};

use crate::geom::{Rect, RectF, ease_in_out_cubic, lerp};
use crate::vim_input::{self, Session, Step};
use crate::vim_keys::{self, Surface, Target};
use crate::win::{self, rgb, wide};

/// Posted to `notify`: a panel was left-clicked; wparam = its window.
pub const WM_TILING_VIEW_PICK: u32 = WM_APP + 0x60;
/// Posted to `notify`: a click on empty space, a right click, or a wheel
/// down at the overview root.
pub const WM_TILING_VIEW_DISMISS: u32 = WM_APP + 0x61;

/// Live thumbnails at once; past this the smallest panels go compact.
pub const MAX_THUMBS: usize = 24;
/// Camera move, in ms. Reduced motion cuts instead.
const STEP_MS: f32 = 240.0;
/// Space kept round the fitted layout, at 96 DPI.
const MARGIN: f32 = 48.0;
/// Gap between a group's members when spread, as a fraction of their width.
const SPREAD_GAP: f32 = 0.06;
/// Panels outside the stepped-into group are drawn at this opacity.
const DIMMED: f32 = 0.45;
/// A panel smaller than this on screen (at 96 DPI) is shown compact.
const COMPACT_W: f32 = 132.0;
const COMPACT_H: f32 = 84.0;
const FRAME_MS: u32 = 8;
const POLL_MS: u32 = 400;
const TIMER_ANIM: usize = 1;
const TIMER_POLL: usize = 2;

const BG: u32 = rgb(20, 20, 24);
const CARD: u32 = rgb(48, 48, 56);
const CARD_DIM: u32 = rgb(34, 34, 40);
const STACK: u32 = rgb(64, 64, 72);
const HOVER: u32 = rgb(150, 150, 160);
const TEXT: u32 = rgb(236, 236, 240);
const TEXT_DIM: u32 = rgb(150, 150, 158);

/// One arranged window. `rect` is its frame in virtual-screen pixels (it may
/// be negative, on a monitor left of or above the primary). Panels of one
/// group share a rect; they are passed back to front, last on top.
#[derive(Clone, Debug, PartialEq)]
pub struct Panel {
    pub hwnd: isize,
    pub rect: Rect,
    pub group: u32,
    pub label: String,
}

/// World (virtual-screen) to screen: `(p - c) * scale + center of area`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub cx: f32,
    pub cy: f32,
    pub scale: f32,
}

impl Camera {
    /// Shows the world as it is: every window where it really sits.
    pub fn identity(area: Rect) -> Camera {
        let (cx, cy) = RectF::from(area).center();
        Camera { cx, cy, scale: 1.0 }
    }

    pub fn project(&self, area: Rect, r: RectF) -> RectF {
        let (ax, ay) = RectF::from(area).center();
        RectF { x: (r.x - self.cx) * self.scale + ax, y: (r.y - self.cy) * self.scale + ay, w: r.w * self.scale, h: r.h * self.scale }
    }

    /// Zoom is interpolated geometrically, so each step of the move looks
    /// like the same amount of zoom.
    pub fn lerp(a: Camera, b: Camera, t: f32) -> Camera {
        Camera { cx: lerp(a.cx, b.cx, t), cy: lerp(a.cy, b.cy, t), scale: a.scale * (b.scale / a.scale).powf(t) }
    }
}

/// The camera that fits `bounds` into `area` less `margin`, never enlarging
/// past real size.
pub fn fit_camera(bounds: RectF, area: Rect, margin: f32) -> Camera {
    let (aw, ah) = ((area.width() as f32 - 2.0 * margin).max(1.0), (area.height() as f32 - 2.0 * margin).max(1.0));
    let scale = (aw / bounds.w.max(1.0)).min(ah / bounds.h.max(1.0)).min(1.0);
    let (cx, cy) = bounds.center();
    Camera { cx, cy, scale }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Overview,
    Focused(u32),
}

/// What a key sent with `on_key` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewKey {
    Pick(isize),
    Dismiss,
    Handled,
    Ignored,
}

/// A panel as drawn this frame, in screen pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Drawn {
    pub hwnd: isize,
    pub group: u32,
    /// Projected, before clipping.
    pub rect: RectF,
    /// What is visible: `rect` clipped to the work area. Hit tests use this.
    pub clip: Rect,
    /// The visible part of the window, as fractions of its frame.
    pub src: RectF,
    pub compact: bool,
    pub opacity: f32,
    /// Windows in this panel's stack (1 unless its group is collapsed).
    pub stack: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Item {
    hwnd: isize,
    rect: RectF,
    opacity: f32,
}

/// A camera and where each panel sits in the world. `mode` is None for a
/// snapshot taken partway through a move.
#[derive(Clone, Debug, PartialEq)]
struct Pose {
    cam: Camera,
    items: Vec<Item>,
    mode: Option<Mode>,
    /// Groups drawn spread out rather than as one stack.
    spread: Vec<u32>,
}

/// Panels, camera and the move between two poses. Pure.
#[derive(Clone, Debug)]
pub struct Scene {
    panels: Vec<Panel>,
    area: Rect,
    margin: f32,
    reduced: bool,
    from: Pose,
    to: Pose,
    /// Linear progress of the move, 0..=1.
    t: f32,
}

impl Scene {
    /// Starts at the real layout and moves out to the overview.
    pub fn open(panels: Vec<Panel>, area: Rect, margin: f32, reduced: bool) -> Scene {
        let to = target(&panels, Mode::Overview, area, margin);
        let from = Pose { cam: Camera::identity(area), ..to.clone() };
        let mut s = Scene { panels, area, margin, reduced, from, to, t: 0.0 };
        if reduced {
            s.cut();
        }
        s
    }

    pub fn panels(&self) -> &[Panel] {
        &self.panels
    }

    /// The mode being moved to (or shown).
    pub fn mode(&self) -> Mode {
        self.to.mode.unwrap_or(Mode::Overview)
    }

    pub fn animating(&self) -> bool {
        self.t < 1.0
    }

    pub fn camera(&self) -> Camera {
        Camera::lerp(self.from.cam, self.to.cam, ease_in_out_cubic(self.t))
    }

    fn cut(&mut self) {
        self.from = self.to.clone();
        self.t = 1.0;
    }

    /// Moves toward `mode`. Asking for the mode just left retraces the same
    /// path back from where the camera is now.
    pub fn set_mode(&mut self, mode: Mode) {
        let mode = match mode {
            Mode::Focused(g) if !self.panels.iter().any(|p| p.group == g) => Mode::Overview,
            m => m,
        };
        if self.to.mode == Some(mode) {
            return;
        }
        if self.from.mode == Some(mode) {
            std::mem::swap(&mut self.from, &mut self.to);
            self.t = 1.0 - self.t;
        } else {
            self.from = self.snapshot();
            self.to = target(&self.panels, mode, self.area, self.margin);
            self.t = 0.0;
        }
        if self.reduced {
            self.cut();
        }
    }

    /// Replaces the panels, keeping the camera where it is and moving on to
    /// the current mode's layout of the new panels.
    pub fn set_panels(&mut self, panels: Vec<Panel>) {
        let now = self.snapshot();
        self.panels = panels;
        let mode = match self.mode() {
            Mode::Focused(g) if !self.panels.iter().any(|p| p.group == g) => Mode::Overview,
            m => m,
        };
        self.to = target(&self.panels, mode, self.area, self.margin);
        let items = self.to.items.iter().map(|it| now.items.iter().find(|n| n.hwnd == it.hwnd).copied().unwrap_or(*it)).collect();
        self.from = Pose { cam: now.cam, items, mode: None, spread: now.spread };
        self.t = 0.0;
        if self.reduced || self.from == self.to {
            self.cut();
        }
    }

    /// Advances the move by `dt_ms`. Returns whether it is still moving.
    pub fn advance(&mut self, dt_ms: f32) -> bool {
        if self.t < 1.0 {
            self.t = (self.t + dt_ms / STEP_MS).min(1.0);
            if self.t >= 1.0 {
                self.from = self.to.clone();
            }
        }
        self.animating()
    }

    fn snapshot(&self) -> Pose {
        let e = ease_in_out_cubic(self.t);
        let items = self
            .to
            .items
            .iter()
            .zip(&self.from.items)
            .map(|(b, a)| Item { hwnd: b.hwnd, rect: RectF::lerp(a.rect, b.rect, e), opacity: lerp(a.opacity, b.opacity, e) })
            .collect();
        let mut spread = self.to.spread.clone();
        if self.t < 1.0 {
            spread.extend(self.from.spread.iter().filter(|g| !self.to.spread.contains(g)));
        }
        Pose { cam: self.camera(), items, mode: if self.t >= 1.0 { self.to.mode } else { None }, spread }
    }

    /// The panels as drawn now, back to front. `hidden` windows (minimized,
    /// cloaked, gone) and `no_thumb` ones are compact; `scale` is the DPI
    /// scale for the compact threshold.
    pub fn frame(&self, scale: f32, hidden: &dyn Fn(isize) -> bool, no_thumb: &dyn Fn(isize) -> bool) -> Vec<Drawn> {
        let pose = self.snapshot();
        let mut back = Vec::new();
        let mut front = Vec::new();
        for (i, (p, it)) in self.panels.iter().zip(&pose.items).enumerate() {
            let spread = pose.spread.contains(&p.group);
            let members = self.panels.iter().filter(|q| q.group == p.group).count();
            // A collapsed stack is drawn once, at its topmost member.
            if !spread && self.panels[i + 1..].iter().any(|q| q.group == p.group) {
                continue;
            }
            let rect = pose.cam.project(self.area, it.rect);
            let clip = rect.to_rect().intersect(&self.area);
            if clip.is_empty() || rect.w <= 0.0 || rect.h <= 0.0 {
                continue;
            }
            let src = RectF {
                x: (clip.left as f32 - rect.x) / rect.w,
                y: (clip.top as f32 - rect.y) / rect.h,
                w: clip.width() as f32 / rect.w,
                h: clip.height() as f32 / rect.h,
            };
            let small = rect.w < COMPACT_W * scale || rect.h < COMPACT_H * scale;
            let d = Drawn {
                hwnd: p.hwnd,
                group: p.group,
                rect,
                clip,
                src,
                compact: small || hidden(p.hwnd) || no_thumb(p.hwnd),
                opacity: it.opacity,
                stack: if spread { 1 } else { members },
            };
            // The stepped-into group is drawn above everything else.
            if spread && pose.mode != Some(Mode::Overview) { front.push(d) } else { back.push(d) }
        }
        back.extend(front);
        // Over budget: the smallest visible panels go compact.
        let mut live: Vec<usize> = (0..back.len()).filter(|&i| !back[i].compact).collect();
        if live.len() > MAX_THUMBS {
            live.sort_by_key(|&i| std::cmp::Reverse(back[i].clip.area()));
            for &i in &live[MAX_THUMBS..] {
                back[i].compact = true;
            }
        }
        back
    }

    /// The group of `hwnd`'s panel.
    pub fn group_of(&self, hwnd: isize) -> Option<u32> {
        self.panels.iter().find(|p| p.hwnd == hwnd).map(|p| p.group)
    }
}

/// Where everything sits in `mode`, and the camera that shows it.
fn target(panels: &[Panel], mode: Mode, area: Rect, margin: f32) -> Pose {
    let mut items: Vec<Item> = panels.iter().map(|p| Item { hwnd: p.hwnd, rect: p.rect.into(), opacity: 1.0 }).collect();
    let mut spread = Vec::new();
    let bounds = match mode {
        Mode::Overview => union(items.iter().map(|it| it.rect)),
        Mode::Focused(g) => {
            spread.push(g);
            let members: Vec<usize> = (0..panels.len()).filter(|&i| panels[i].group == g).collect();
            let rects: Vec<RectF> = members.iter().map(|&i| items[i].rect).collect();
            let row = spread_row(&rects);
            for (&i, r) in members.iter().zip(row) {
                items[i].rect = r;
            }
            for (it, p) in items.iter_mut().zip(panels) {
                if p.group != g {
                    it.opacity = DIMMED;
                }
            }
            union(members.iter().map(|&i| items[i].rect))
        }
    };
    let cam = bounds.map(|b| fit_camera(b, area, margin)).unwrap_or(Camera::identity(area));
    Pose { cam, items, mode: Some(mode), spread }
}

/// Lays `rects` (a stack's members) side by side in one row, centered on
/// where the first one is.
fn spread_row(rects: &[RectF]) -> Vec<RectF> {
    let Some(first) = rects.first() else { return Vec::new() };
    let gap = first.w * SPREAD_GAP;
    let total: f32 = rects.iter().map(|r| r.w).sum::<f32>() + gap * (rects.len() as f32 - 1.0);
    let (cx, cy) = first.center();
    let mut x = cx - total / 2.0;
    rects
        .iter()
        .map(|r| {
            let out = RectF { x, y: cy - r.h / 2.0, w: r.w, h: r.h };
            x += r.w + gap;
            out
        })
        .collect()
}

fn union(rects: impl Iterator<Item = RectF>) -> Option<RectF> {
    rects.reduce(|a, b| {
        let (x, y) = (a.x.min(b.x), a.y.min(b.y));
        RectF { x, y, w: a.right().max(b.right()) - x, h: a.bottom().max(b.bottom()) - y }
    })
}

/// The topmost drawn panel at screen point `pt`.
pub fn hit_test(drawn: &[Drawn], pt: (i32, i32)) -> Option<isize> {
    drawn
        .iter()
        .rev()
        .find(|d| pt.0 >= d.clip.left && pt.0 < d.clip.right && pt.1 >= d.clip.top && pt.1 < d.clip.bottom)
        .map(|d| d.hwnd)
}

/// The drawn panel showing `hwnd`: its own, else its collapsed stack's.
fn shown_as(drawn: &[Drawn], hwnd: isize, group: Option<u32>) -> Option<&Drawn> {
    drawn.iter().find(|d| d.hwnd == hwnd).or_else(|| drawn.iter().find(|d| Some(d.group) == group))
}

/// The overview's own window and state, reached from its window procedure.
struct Host {
    hwnd: HWND,
    notify: HWND,
    scene: Scene,
    drawn: Vec<Drawn>,
    thumbs: Vec<Thumb>,
    /// Windows DWM refused a thumbnail for; shown compact from then on.
    refused: HashSet<isize>,
    hidden: HashSet<isize>,
    crops: HashMap<isize, Rect>,
    icons: HashMap<isize, HICON>,
    /// Keyboard selection (what `x` closes and Enter picks), hints and help.
    vim: Session,
    hover: Option<isize>,
    last: Instant,
    scale: f32,
    font: HFONT,
    small_font: HFONT,
}

struct Thumb {
    hwnd: isize,
    id: isize,
    sent: Option<(Rect, Rect, u8)>,
}

/// An open overview. Dropping it (or `close`) unregisters every thumbnail
/// and destroys the host window.
pub struct TilingView {
    host: Box<RefCell<Host>>,
}

thread_local! {
    static CLASS: Cell<bool> = const { Cell::new(false) };
}

/// The open overview's window, for repaints asked from outside the engine.
static OPEN_HOST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Repaints the open overview (its status line changed).
pub fn redraw_open() {
    let h = OPEN_HOST.load(std::sync::atomic::Ordering::SeqCst);
    if h != 0 {
        unsafe { InvalidateRect(h as HWND, null(), 0) };
    }
}

impl TilingView {
    /// Opens over `area` (a monitor's work area) showing `panels`, back to
    /// front. Clicks and wheel go to `notify` as WM_TILING_VIEW_PICK and
    /// WM_TILING_VIEW_DISMISS. None if there's nothing to show or the host
    /// couldn't be made.
    pub fn open(hinst: HINSTANCE, notify: HWND, panels: Vec<Panel>, area: Rect, reduced_motion: bool) -> Option<TilingView> {
        if panels.is_empty() || area.is_empty() {
            return None;
        }
        let reduced = reduced_motion || !system_animations();
        unsafe {
            if !CLASS.get() {
                win::register_class(hinst, "StackFanTilingView", Some(host_proc), null_mut());
                CLASS.set(true);
            }
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                wide("StackFanTilingView").as_ptr(),
                null(),
                WS_POPUP,
                area.left,
                area.top,
                area.width(),
                area.height(),
                null_mut(),
                null_mut(),
                hinst,
                null(),
            );
            if hwnd.is_null() {
                crate::log!("tiling view: couldn't make the host window");
                return None;
            }
            let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            let scene = Scene::open(panels, area, MARGIN * scale, reduced);
            let mut cursor = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
            windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut cursor);
            let host = Host {
                hwnd,
                notify,
                scene,
                drawn: Vec::new(),
                thumbs: Vec::new(),
                refused: HashSet::new(),
                hidden: HashSet::new(),
                crops: HashMap::new(),
                icons: HashMap::new(),
                vim: Session::new(Surface::Overview, (cursor.x, cursor.y)),
                hover: None,
                last: Instant::now(),
                scale,
                font: win::ui_font(14.0 * scale),
                small_font: win::ui_font(12.0 * scale),
            };
            let view = TilingView { host: Box::new(RefCell::new(host)) };
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*view.host as *const RefCell<Host> as isize);
            view.host.borrow_mut().refresh_windows();
            view.host.borrow_mut().render();
            SetWindowPos(hwnd, HWND_TOPMOST, area.left, area.top, area.width(), area.height(), SWP_NOACTIVATE);
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            OPEN_HOST.store(hwnd as usize, std::sync::atomic::Ordering::SeqCst);
            SetTimer(hwnd, TIMER_POLL, POLL_MS, None);
            view.host.borrow_mut().start();
            Some(view)
        }
    }

    pub fn is_open(&self) -> bool {
        unsafe { IsWindow(self.host.borrow().hwnd) != 0 }
    }

    pub fn mode(&self) -> Mode {
        self.host.borrow().scene.mode()
    }

    pub fn step_in(&mut self, group: u32) {
        self.host.get_mut().set_mode(Mode::Focused(group));
    }

    pub fn step_out(&mut self) {
        self.host.get_mut().set_mode(Mode::Overview);
    }

    /// Replaces the panels (say, after a window closed), keeping the camera.
    pub fn set_panels(&mut self, panels: Vec<Panel>) {
        let h = self.host.get_mut();
        h.scene.set_panels(panels);
        h.refresh_windows();
        h.start();
    }

    /// The panel's window at screen point `pt`, as drawn now.
    pub fn hit_test(&self, pt: (i32, i32)) -> Option<isize> {
        hit_test(&self.host.borrow().drawn, pt)
    }

    /// A key as vim_input packs it (a bare virtual-key code is a plain press).
    pub fn on_key(&mut self, packed: isize) -> ViewKey {
        self.host.get_mut().on_key(packed)
    }

    pub fn close(self) {}
}

impl Drop for TilingView {
    fn drop(&mut self) {
        let h = self.host.get_mut();
        let _ = OPEN_HOST.compare_exchange(h.hwnd as usize, 0, std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst);
        unsafe {
            SetWindowLongPtrW(h.hwnd, GWLP_USERDATA, 0);
            KillTimer(h.hwnd, TIMER_ANIM);
            KillTimer(h.hwnd, TIMER_POLL);
            for t in h.thumbs.drain(..) {
                DwmUnregisterThumbnail(t.id);
            }
            DestroyWindow(h.hwnd);
            DeleteObject(h.font);
            DeleteObject(h.small_font);
        }
    }
}

impl Host {
    fn set_mode(&mut self, mode: Mode) {
        self.scene.set_mode(mode);
        // Stepping into a group never selects a window in it by itself.
        if let Mode::Focused(g) = self.scene.mode()
            && self.vim.keys.selected().and_then(|s| self.scene.group_of(s)) != Some(g)
        {
            self.vim.keys.set_selected(None);
            vim_input::cancel_close();
        }
        self.start();
    }

    /// Renders now and keeps the frame timer running while the camera moves.
    fn start(&mut self) {
        self.last = Instant::now();
        self.render();
        if self.scene.animating() {
            unsafe { SetTimer(self.hwnd, TIMER_ANIM, FRAME_MS, None) };
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f32() * 1000.0;
        self.last = now;
        if !self.scene.advance(dt) {
            unsafe { KillTimer(self.hwnd, TIMER_ANIM) };
        }
        self.render();
    }

    /// Which windows are minimized, cloaked or gone, and their crops.
    fn refresh_windows(&mut self) -> bool {
        let mut hidden = HashSet::new();
        for p in self.scene.panels() {
            let h = p.hwnd as HWND;
            if unsafe { IsWindow(h) == 0 || IsIconic(h) != 0 } || win::is_cloaked(h) {
                hidden.insert(p.hwnd);
            } else if !self.crops.contains_key(&p.hwnd) {
                self.crops.insert(p.hwnd, crate::fan::source_crop(h).into());
            }
            if !self.icons.contains_key(&p.hwnd) && unsafe { IsWindow(h) } != 0 {
                if let Some(icon) = window_icon(h) {
                    self.icons.insert(p.hwnd, icon);
                }
            }
        }
        let changed = hidden != self.hidden;
        self.hidden = hidden;
        changed
    }

    fn render(&mut self) {
        let (hidden, refused) = (&self.hidden, &self.refused);
        self.drawn = self.scene.frame(self.scale, &|h| hidden.contains(&h), &|h| refused.contains(&h));
        self.sync_thumbs();
        if self.push_thumbs() {
            // A refusal means compact from now on: draw it that way.
            let (hidden, refused) = (&self.hidden, &self.refused);
            self.drawn = self.scene.frame(self.scale, &|h| hidden.contains(&h), &|h| refused.contains(&h));
            self.sync_thumbs();
            self.push_thumbs();
        }
        unsafe { InvalidateRect(self.hwnd, null(), 0) };
    }

    /// Registers thumbnails for the panels shown live, in drawing order (DWM
    /// stacks them in registration order), and drops the rest.
    fn sync_thumbs(&mut self) {
        let want: Vec<isize> = self.drawn.iter().filter(|d| !d.compact).map(|d| d.hwnd).collect();
        if want.iter().eq(self.thumbs.iter().map(|t| &t.hwnd)) {
            return;
        }
        unsafe {
            for t in self.thumbs.drain(..) {
                DwmUnregisterThumbnail(t.id);
            }
            for hwnd in want {
                let mut id = 0isize;
                if DwmRegisterThumbnail(self.hwnd, hwnd as HWND, &mut id) >= 0 {
                    self.thumbs.push(Thumb { hwnd, id, sent: None });
                } else {
                    self.refused.insert(hwnd);
                }
            }
        }
    }

    /// Sends each thumbnail's place where it changed. Returns whether any was
    /// refused (and so must be shown compact).
    fn push_thumbs(&mut self) -> bool {
        let area = self.scene.area;
        let mut refused = false;
        for t in &mut self.thumbs {
            let Some(d) = self.drawn.iter().find(|d| d.hwnd == t.hwnd) else { continue };
            let crop = self.crops.get(&t.hwnd).copied().unwrap_or_default();
            let dest = d.clip.offset(-area.left, -area.top);
            let src = sub_rect(crop, d.src);
            let opacity = (d.opacity * 255.0).round() as u8;
            if t.sent == Some((dest, src, opacity)) {
                continue;
            }
            let props = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_OPACITY | DWM_TNP_VISIBLE | DWM_TNP_SOURCECLIENTAREAONLY,
                rcDestination: dest.to_win(),
                rcSource: src.to_win(),
                opacity,
                fVisible: 1,
                fSourceClientAreaOnly: 0,
            };
            if unsafe { DwmUpdateThumbnailProperties(t.id, &props) } >= 0 {
                t.sent = Some((dest, src, opacity));
            } else {
                self.refused.insert(t.hwnd);
                refused = true;
            }
        }
        refused
    }

    fn selected_drawn(&self) -> Option<&Drawn> {
        let s = self.vim.keys.selected()?;
        shown_as(&self.drawn, s, self.scene.group_of(s))
    }

    /// The panels the keys can reach, as drawn now.
    fn targets(&self) -> Vec<Target> {
        self.drawn.iter().map(|d| Target { id: d.hwnd, rect: d.clip }).collect()
    }

    fn on_key(&mut self, packed: isize) -> ViewKey {
        const VK_TAB: u16 = 0x09;
        const VK_ESCAPE: u16 = 0x1B;
        let (vk, ev) = vim_input::unpack(packed);
        let normal = self.vim.keys.mode() == vim_keys::Mode::Normal;
        unsafe { InvalidateRect(self.hwnd, null(), 0) };
        // Tab steps into the selected group, then moves through its members.
        if normal && vk == VK_TAB {
            vim_input::cancel_close();
            if ev.repeat {
                return ViewKey::Handled;
            }
            let Some(d) = self.selected_drawn() else { return ViewKey::Handled };
            let (hwnd, g) = (d.hwnd, d.group);
            if self.scene.mode() != Mode::Focused(g) {
                self.set_mode(Mode::Focused(g));
                self.vim.keys.set_selected(Some(hwnd));
            } else {
                let members: Vec<isize> = self.drawn.iter().filter(|d| d.group == g).map(|d| d.hwnd).collect();
                let i = members.iter().position(|&h| h == hwnd).unwrap_or(0);
                self.vim.keys.set_selected(members.get((i + 1) % members.len().max(1)).copied());
            }
            return ViewKey::Handled;
        }
        // Esc in a group steps back out before it closes the overview.
        if normal && vk == VK_ESCAPE && self.scene.mode() != Mode::Overview {
            vim_input::cancel_close();
            if !ev.repeat {
                self.set_mode(Mode::Overview);
            }
            return ViewKey::Handled;
        }
        let targets = self.targets();
        let (drawn, hidden) = (&self.drawn, &self.hidden);
        let step = self.vim.key(packed, &targets, |id| match drawn.iter().find(|d| d.hwnd == id) {
            Some(d) if d.stack > 1 => Err("That's a group: Tab steps in, then select one window".into()),
            Some(_) if hidden.contains(&id) => Err("That window is hidden".into()),
            Some(_) => Ok(()),
            None => Err("That window is gone".into()),
        });
        match step {
            Step::Activate(h) => ViewKey::Pick(h),
            Step::Dismiss => ViewKey::Dismiss,
            Step::Nothing => ViewKey::Ignored,
            Step::Redraw | Step::Search | Step::Closing(_) => ViewKey::Handled,
        }
    }

    unsafe fn paint(&self, hdc: HDC) {
        let area = self.scene.area;
        let local = |r: Rect| r.offset(-area.left, -area.top);
        let s = self.scale;
        unsafe {
            fill(hdc, local(area), BG);
            SetBkMode(hdc, TRANSPARENT as _);
            let selected = self.selected_drawn().map(|d| d.hwnd);
            let ring = (3.0 * s).round() as i32;
            for d in &self.drawn {
                let r = local(d.clip);
                let dim = d.opacity < 0.99;
                // Cards peeking out behind a collapsed stack.
                for k in (1..d.stack.min(3)).rev() {
                    let o = (k as f32 * 5.0 * s).round() as i32;
                    rounded(hdc, r.offset(o, o), (8.0 * s) as i32, STACK);
                }
                if Some(d.hwnd) == selected || Some(d.hwnd) == self.hover {
                    let color = if Some(d.hwnd) == selected { crate::fan::accent_color() } else { HOVER };
                    rounded(hdc, inflate(r, ring), (10.0 * s) as i32, color);
                }
                if d.compact {
                    self.paint_compact(hdc, d, r, dim);
                } else {
                    // The thumbnail covers the panel; its label goes below.
                    fill(hdc, r, CARD_DIM);
                    let lh = (20.0 * s) as i32;
                    let strip = Rect { left: r.left, top: r.bottom + ring + 2, right: r.right, bottom: r.bottom + ring + 2 + lh };
                    if strip.bottom <= local(area).bottom {
                        self.label(hdc, d, strip, self.small_font, dim, DT_CENTER);
                    }
                }
            }
            // The state, readable at a glance.
            let header = match self.scene.mode() {
                Mode::Overview => format!("Overview · {} windows", self.scene.panels().len()),
                Mode::Focused(g) => {
                    let n = self.scene.panels().iter().filter(|p| p.group == g).count();
                    format!("Group · {n} window{}   Esc to step out", if n == 1 { "" } else { "s" })
                }
            };
            let pad = (12.0 * s) as i32;
            let hr = Rect { left: pad, top: pad / 2, right: local(area).right - pad, bottom: pad / 2 + (24.0 * s) as i32 };
            text(hdc, &header, hr, self.small_font, TEXT_DIM, DT_LEFT);
            // What the keys do now, and what x would close.
            let panels = self.scene.panels();
            let status = self.vim.status(|id| panels.iter().find(|p| p.hwnd == id).map_or_else(String::new, |p| p.label.clone()));
            let w = local(area).width();
            vim_input::paint_status(hdc, self.small_font, s, &status, w / 2, pad / 2, w - 2 * pad);
            let drawn = &self.drawn;
            vim_input::paint_hints(hdc, self.font, s, &self.vim.keys, |id| drawn.iter().find(|d| d.hwnd == id).map(|d| local(d.clip)));
            if self.vim.keys.mode() == vim_keys::Mode::Help {
                vim_input::paint_help(hdc, self.font, s, Surface::Overview, local(area));
            }
        }
    }

    /// Icon and label in a card, for a panel shown without live content.
    unsafe fn paint_compact(&self, hdc: HDC, d: &Drawn, r: Rect, dim: bool) {
        let s = self.scale;
        unsafe {
            rounded(hdc, r, (8.0 * s) as i32, if dim { CARD_DIM } else { CARD });
            let icon = ((32.0 * s) as i32).min(r.width() - 4).min(r.height() - 4);
            if icon >= 12
                && let Some(&h) = self.icons.get(&d.hwnd)
            {
                let room_for_label = r.height() >= icon + (22.0 * s) as i32;
                let y = if room_for_label { r.top + (r.height() - icon - (18.0 * s) as i32) / 2 } else { r.top + (r.height() - icon) / 2 };
                DrawIconEx(hdc, r.left + (r.width() - icon) / 2, y, h, icon, icon, 0, null_mut(), DI_NORMAL);
                if room_for_label {
                    let lr = Rect { left: r.left + 4, top: y + icon + 2, right: r.right - 4, bottom: r.bottom - 2 };
                    self.label(hdc, d, lr, self.small_font, dim, DT_CENTER);
                }
            } else if r.height() >= (16.0 * s) as i32 {
                self.label(hdc, d, inflate(r, -4), self.small_font, dim, DT_CENTER);
            }
        }
    }

    unsafe fn label(&self, hdc: HDC, d: &Drawn, r: Rect, font: HFONT, dim: bool, align: u32) {
        let name = self.scene.panels().iter().find(|p| p.hwnd == d.hwnd).map(|p| p.label.as_str()).unwrap_or("");
        let gone = self.hidden.contains(&d.hwnd);
        let mut s = if name.is_empty() { "Window".to_string() } else { name.to_string() };
        if d.stack > 1 {
            s = format!("{s}  +{}", d.stack - 1);
        }
        if gone {
            s = format!("{s} (hidden)");
        }
        unsafe { text(hdc, &s, r, font, if dim || gone { TEXT_DIM } else { TEXT }, align) };
    }
}

/// `frac` (fractions of `crop`) as a rectangle within it.
fn sub_rect(crop: Rect, frac: RectF) -> Rect {
    let (w, h) = (crop.width() as f32, crop.height() as f32);
    Rect {
        left: crop.left + (frac.x * w).round() as i32,
        top: crop.top + (frac.y * h).round() as i32,
        right: crop.left + ((frac.x + frac.w) * w).round() as i32,
        bottom: crop.top + ((frac.y + frac.h) * h).round() as i32,
    }
}

fn inflate(r: Rect, d: i32) -> Rect {
    Rect { left: r.left - d, top: r.top - d, right: r.right + d, bottom: r.bottom + d }
}

fn system_animations() -> bool {
    let mut on: i32 = 1;
    let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, &mut on as *mut i32 as *mut _, 0) } != 0;
    !ok || on != 0
}

fn window_icon(hwnd: HWND) -> Option<HICON> {
    let mut icon = 0usize;
    unsafe {
        SendMessageTimeoutW(hwnd, WM_GETICON, ICON_BIG as usize, 0, SMTO_ABORTIFHUNG, 50, &mut icon);
        if icon == 0 {
            SendMessageTimeoutW(hwnd, WM_GETICON, ICON_SMALL2 as usize, 0, SMTO_ABORTIFHUNG, 50, &mut icon);
        }
        if icon == 0 {
            icon = GetClassLongPtrW(hwnd, GCLP_HICON);
        }
    }
    (icon != 0).then_some(icon as HICON)
}

unsafe fn fill(hdc: HDC, r: Rect, color: u32) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(hdc, &r.to_win(), brush);
        DeleteObject(brush);
    }
}

unsafe fn rounded(hdc: HDC, r: Rect, radius: i32, color: u32) {
    unsafe {
        let rgn = CreateRoundRectRgn(r.left, r.top, r.right + 1, r.bottom + 1, radius, radius);
        let brush = CreateSolidBrush(color);
        FillRgn(hdc, rgn, brush);
        DeleteObject(brush);
        DeleteObject(rgn);
    }
}

unsafe fn text(hdc: HDC, s: &str, r: Rect, font: HFONT, color: u32, align: u32) {
    unsafe {
        let old = SelectObject(hdc, font);
        SetTextColor(hdc, color);
        let mut w: Vec<u16> = s.encode_utf16().collect();
        let mut rc = r.to_win();
        DrawTextW(hdc, w.as_mut_ptr(), w.len() as i32, &mut rc, align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
        SelectObject(hdc, old);
    }
}

/// The host behind a window handle, if it's ours and not busy.
fn with_host<R>(hwnd: HWND, f: impl FnOnce(&mut Host) -> R) -> Option<R> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<Host>;
    if ptr.is_null() {
        return None;
    }
    // The TilingView owning it clears this pointer before it's freed.
    let cell = unsafe { &*ptr };
    let mut h = cell.try_borrow_mut().ok()?;
    Some(f(&mut h))
}

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            unsafe {
                let mut ps: PAINTSTRUCT = zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                let rc = Rect::from(ps.rcPaint);
                if !rc.is_empty() {
                    let mem = CreateCompatibleDC(hdc);
                    let bmp = CreateCompatibleBitmap(hdc, rc.width(), rc.height());
                    let old = SelectObject(mem, bmp);
                    windows_sys::Win32::Graphics::Gdi::SetViewportOrgEx(mem, -rc.left, -rc.top, null_mut());
                    if with_host(hwnd, |h| h.paint(mem)).is_none() {
                        fill(mem, rc, BG);
                    }
                    BitBlt(hdc, rc.left, rc.top, rc.width(), rc.height(), mem, rc.left, rc.top, SRCCOPY);
                    SelectObject(mem, old);
                    DeleteObject(bmp);
                    DeleteDC(mem);
                }
                EndPaint(hwnd, &ps);
            }
            return 0;
        }
        WM_TIMER if wparam == TIMER_ANIM => {
            with_host(hwnd, |h| h.tick());
            return 0;
        }
        WM_TIMER if wparam == TIMER_POLL => {
            with_host(hwnd, |h| {
                if h.refresh_windows() {
                    h.render();
                }
            });
            return 0;
        }
        WM_MOUSEMOVE => {
            with_host(hwnd, |h| {
                let pt = screen_point(h, lparam);
                let hover = hit_test(&h.drawn, pt);
                let moved = h.vim.pointer(pt, hover);
                if hover != h.hover || moved {
                    h.hover = hover;
                    unsafe { InvalidateRect(hwnd, null(), 0) };
                }
            });
            return 0;
        }
        WM_LBUTTONUP => {
            if let Some((notify, hit)) = with_host(hwnd, |h| (h.notify, hit_test(&h.drawn, screen_point(h, lparam)))) {
                unsafe {
                    match hit {
                        Some(w) => PostMessageW(notify, WM_TILING_VIEW_PICK, w as usize, 0),
                        None => PostMessageW(notify, WM_TILING_VIEW_DISMISS, 0, 0),
                    }
                };
            }
            return 0;
        }
        WM_RBUTTONUP => {
            if let Some(notify) = with_host(hwnd, |h| h.notify) {
                unsafe { PostMessageW(notify, WM_TILING_VIEW_DISMISS, 0, 0) };
            }
            return 0;
        }
        WM_MOUSEWHEEL => {
            // Wheel points are in screen coordinates already.
            let pt = win::point_from_lparam(lparam);
            let up = (wparam >> 16) as u16 as i16 > 0;
            let dismiss = with_host(hwnd, |h| {
                if up {
                    if let Some(g) = hit_test(&h.drawn, pt).and_then(|w| h.scene.group_of(w)) {
                        h.set_mode(Mode::Focused(g));
                    }
                    None
                } else if h.scene.mode() != Mode::Overview {
                    h.set_mode(Mode::Overview);
                    None
                } else {
                    Some(h.notify)
                }
            });
            if let Some(Some(notify)) = dismiss {
                unsafe { PostMessageW(notify, WM_TILING_VIEW_DISMISS, 0, 0) };
            }
            return 0;
        }
        // Monitors changed under the view: let the owner close it.
        WM_DISPLAYCHANGE => {
            if let Some(notify) = with_host(hwnd, |h| h.notify) {
                unsafe { PostMessageW(notify, WM_TILING_VIEW_DISMISS, 0, 0) };
            }
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn screen_point(h: &Host, lparam: LPARAM) -> (i32, i32) {
    let (x, y) = win::point_from_lparam(lparam);
    (x + h.scene.area.left, y + h.scene.area.top)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(l: i32, t: i32, w: i32, h: i32) -> Rect {
        Rect { left: l, top: t, right: l + w, bottom: t + h }
    }

    fn panel(hwnd: isize, rect: Rect, group: u32) -> Panel {
        Panel { hwnd, rect, group, label: format!("w{hwnd}") }
    }

    const AREA: Rect = Rect { left: 0, top: 0, right: 1920, bottom: 1040 };
    const NONE: &dyn Fn(isize) -> bool = &|_| false;

    /// Two monitors' worth of windows: one left of the primary (negative x).
    fn layout() -> Vec<Panel> {
        vec![
            panel(1, r(-1920, 0, 960, 1040), 1),
            panel(2, r(-960, 0, 960, 1040), 2),
            panel(3, r(0, 0, 960, 1040), 3),
            panel(4, r(960, 0, 960, 520), 4),
            panel(5, r(960, 520, 960, 520), 5),
            panel(6, r(960, 520, 960, 520), 5),
        ]
    }

    fn settled(mut s: Scene) -> Scene {
        while s.advance(16.0) {}
        s
    }

    fn inside(inner: Rect, outer: Rect) -> bool {
        inner.left >= outer.left && inner.top >= outer.top && inner.right <= outer.right && inner.bottom <= outer.bottom
    }

    #[test]
    fn opening_starts_at_the_real_layout() {
        let s = Scene::open(layout(), AREA, 48.0, false);
        let f = s.frame(1.0, NONE, NONE);
        // Only the primary's windows are on screen, exactly where they are.
        let ids: Vec<isize> = f.iter().map(|d| d.hwnd).collect();
        assert_eq!(ids, vec![3, 4, 6]);
        assert_eq!(f[0].clip, r(0, 0, 960, 1040));
    }

    #[test]
    fn the_overview_fits_every_panel_including_negative_monitors() {
        let s = settled(Scene::open(layout(), AREA, 48.0, false));
        let f = s.frame(1.0, NONE, NONE);
        assert_eq!(f.len(), 5, "group 5 is one stack");
        let fit = r(48, 48, 1920 - 96, 1040 - 96);
        for d in &f {
            assert!(inside(d.rect.to_rect(), inflate(fit, 1)), "{:?} outside {fit:?}", d.rect);
            assert_eq!(d.src, RectF { x: 0.0, y: 0.0, w: 1.0, h: 1.0 });
        }
        // Left-to-right order of the world is kept.
        assert!(f[0].rect.x < f[1].rect.x && f[1].rect.x < f[2].rect.x);
        assert_eq!(f.iter().find(|d| d.hwnd == 6).unwrap().stack, 2);
    }

    #[test]
    fn projection_is_linear_and_identity_is_exact() {
        let area = r(-2560, -200, 2560, 1400);
        let id = Camera::identity(area);
        let w = RectF { x: -2000.0, y: 100.0, w: 640.0, h: 480.0 };
        assert_eq!(id.project(area, w), w);
        let cam = Camera { cx: 0.0, cy: 0.0, scale: 0.5 };
        let p = cam.project(area, w);
        assert_eq!((p.w, p.h), (320.0, 240.0));
        let (ax, ay) = RectF::from(area).center();
        assert_eq!((p.x, p.y), (ax - 1000.0, ay + 50.0));
    }

    #[test]
    fn panels_partly_off_the_area_are_clipped_and_their_source_cut_to_match() {
        let area = r(-1920, 0, 1920, 1080);
        let s = Scene::open(vec![panel(1, r(-2400, 100, 960, 600), 1), panel(2, r(500, 0, 300, 300), 2)], area, 0.0, false);
        let f = s.frame(1.0, NONE, NONE);
        assert_eq!(f.len(), 1, "the panel on the other monitor is culled");
        let d = &f[0];
        assert_eq!(d.clip, r(-1920, 100, 480, 600));
        assert!(inside(d.clip, area));
        assert!((d.src.x - 0.5).abs() < 1e-4 && (d.src.w - 0.5).abs() < 1e-4);
        assert_eq!(sub_rect(r(8, 0, 960, 600), d.src), r(488, 0, 480, 600));
    }

    #[test]
    fn hit_tests_match_what_is_drawn() {
        let s = settled(Scene::open(layout(), AREA, 48.0, false));
        let f = s.frame(1.0, NONE, NONE);
        for d in &f {
            let (cx, cy) = (d.clip.left + d.clip.width() / 2, d.clip.top + d.clip.height() / 2);
            assert_eq!(hit_test(&f, (cx, cy)), Some(d.hwnd));
            assert_eq!(hit_test(&f, (d.clip.right, cy)).filter(|&h| h == d.hwnd), None, "right edge is exclusive");
        }
        assert_eq!(hit_test(&f, (2, 2)), None, "margin is empty space");
        // Overlap: the later (topmost) panel wins.
        let o = vec![
            Drawn { hwnd: 1, group: 1, rect: RectF::default(), clip: r(0, 0, 100, 100), src: RectF::default(), compact: false, opacity: 1.0, stack: 1 },
            Drawn { hwnd: 2, group: 2, rect: RectF::default(), clip: r(50, 50, 100, 100), src: RectF::default(), compact: false, opacity: 1.0, stack: 1 },
        ];
        assert_eq!(hit_test(&o, (60, 60)), Some(2));
        assert_eq!(hit_test(&o, (10, 10)), Some(1));
    }

    #[test]
    fn stepping_in_spreads_the_group_and_dims_its_siblings() {
        let mut s = settled(Scene::open(layout(), AREA, 48.0, false));
        s.set_mode(Mode::Focused(5));
        let s = settled(s);
        let f = s.frame(1.0, NONE, NONE);
        let a = f.iter().find(|d| d.hwnd == 5).unwrap();
        let b = f.iter().find(|d| d.hwnd == 6).unwrap();
        assert!(a.rect.right() <= b.rect.x, "side by side");
        assert_eq!((a.stack, b.stack), (1, 1));
        assert!(inside(a.clip, AREA) && inside(b.clip, AREA));
        assert_eq!(&f[f.len() - 2..].iter().map(|d| d.hwnd).collect::<Vec<_>>(), &[5, 6], "drawn on top");
        for d in f.iter().filter(|d| d.group != 5) {
            assert_eq!(d.opacity, DIMMED);
        }
        assert!(s.camera().scale <= 1.0);
    }

    #[test]
    fn stepping_out_midway_retraces_the_same_path() {
        let mut s = settled(Scene::open(layout(), AREA, 48.0, false));
        let start = s.camera();
        s.set_mode(Mode::Focused(5));
        s.advance(STEP_MS * 0.3);
        let mid = s.camera();
        s.set_mode(Mode::Overview);
        assert_eq!(s.camera(), mid, "no jump on reversing");
        s.advance(STEP_MS * 0.1);
        let back = s.camera();
        assert!((back.scale - start.scale).abs() < (mid.scale - start.scale).abs() + 1e-6);
        let s = settled(s);
        let c = s.camera();
        assert!((c.scale - start.scale).abs() < 1e-5 && (c.cx - start.cx).abs() < 1e-3 && (c.cy - start.cy).abs() < 1e-3);
        assert_eq!(s.mode(), Mode::Overview);
        assert_eq!(s.frame(1.0, NONE, NONE).len(), 5, "the stack collapses again");
    }

    #[test]
    fn retargeting_midway_starts_from_where_the_camera_is() {
        let mut s = settled(Scene::open(layout(), AREA, 48.0, false));
        s.set_mode(Mode::Focused(5));
        s.advance(STEP_MS * 0.5);
        let mid = s.camera();
        s.set_mode(Mode::Focused(1));
        assert_eq!(s.camera(), mid);
        let s = settled(s);
        assert_eq!(s.mode(), Mode::Focused(1));
        assert!(s.frame(1.0, NONE, NONE).iter().filter(|d| d.group == 5).count() <= 1, "group 5 collapses once the move ends");
    }

    #[test]
    fn reduced_motion_cuts() {
        let mut s = Scene::open(layout(), AREA, 48.0, true);
        assert!(!s.animating());
        s.set_mode(Mode::Focused(3));
        assert!(!s.animating());
        assert_eq!(s.mode(), Mode::Focused(3));
    }

    #[test]
    fn small_hidden_refused_and_over_budget_panels_are_compact() {
        let mut panels: Vec<Panel> = (0..40).map(|i| panel(i + 1, r((i as i32 % 8) * 400, (i as i32 / 8) * 300, 380, 280), i as u32)).collect();
        panels.push(panel(100, r(0, 0, 40, 30), 99));
        let s = settled(Scene::open(panels, r(0, 0, 3840, 2160), 0.0, false));
        let f = s.frame(1.0, &|h| h == 2, &|h| h == 3);
        assert!(f.iter().find(|d| d.hwnd == 100).unwrap().compact, "too small");
        assert!(f.iter().find(|d| d.hwnd == 2).unwrap().compact, "minimized or cloaked");
        assert!(f.iter().find(|d| d.hwnd == 3).unwrap().compact, "thumbnail refused");
        assert_eq!(f.iter().filter(|d| !d.compact).count(), MAX_THUMBS);
    }

    #[test]
    fn unknown_groups_fall_back_to_the_overview() {
        let mut s = settled(Scene::open(layout(), AREA, 48.0, false));
        s.set_mode(Mode::Focused(77));
        assert_eq!(s.mode(), Mode::Overview);
        assert!(!s.animating());
    }

    #[test]
    fn set_panels_keeps_the_camera_and_drops_a_vanished_group() {
        let mut s = settled(Scene::open(layout(), AREA, 48.0, false));
        s.set_mode(Mode::Focused(4));
        let s0 = settled(s);
        let mut s = s0.clone();
        let cam = s.camera();
        s.set_panels(layout().into_iter().filter(|p| p.group != 4).collect());
        assert_eq!(s.camera(), cam, "no jump");
        let s = settled(s);
        assert_eq!(s.mode(), Mode::Overview);
        assert!(s.frame(1.0, NONE, NONE).iter().all(|d| d.hwnd != 4));
    }

    #[test]
    fn arrows_move_to_the_nearest_panel_that_way() {
        let s = settled(Scene::open(layout(), AREA, 48.0, false));
        let f = s.frame(1.0, NONE, NONE);
        // h/j/k/l and the arrows go through vim_keys' geometry, as drawn.
        use crate::vim_keys::{Dir, neighbour};
        let t: Vec<Target> = f.iter().map(|d| Target { id: d.hwnd, rect: d.clip }).collect();
        assert_eq!(neighbour(3, Dir::Right, &t), Some(4));
        assert_eq!(neighbour(4, Dir::Down, &t), Some(6));
        assert_eq!(neighbour(3, Dir::Left, &t), Some(2));
        assert_eq!(neighbour(1, Dir::Left, &t), None);
        assert_eq!(shown_as(&f, 5, Some(5)).map(|d| d.hwnd), Some(6), "a hidden stack member is shown by its stack");
    }

    /// The host end to end, offscreen: fake window handles (DWM refuses
    /// them, so every panel goes compact), synthetic clicks and wheel, and
    /// cleanup. No real window is shown or touched.
    #[test]
    fn host_offscreen_round_trip() {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            HWND_MESSAGE, MSG, PM_REMOVE, PeekMessageW, SendMessageW,
        };
        unsafe {
            let hinst = GetModuleHandleW(null());
            let notify = CreateWindowExW(0, wide("STATIC").as_ptr(), null(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), hinst, null());
            assert!(!notify.is_null());
            let area = r(-32000, -32000, 1600, 900);
            let panels = vec![panel(0x10, r(-32000, -32000, 800, 900), 1), panel(0x20, r(-31200, -32000, 800, 900), 2)];
            let mut view = TilingView::open(hinst, notify, panels.clone(), area, true).expect("opens");
            let host = view.host.borrow().hwnd;
            assert!(view.is_open());
            assert!(view.host.borrow().thumbs.is_empty(), "fake handles get no thumbnails");
            assert!(view.host.borrow().drawn.iter().all(|d| d.compact));

            let d = view.host.borrow().drawn[1].clone();
            let (cx, cy) = (d.clip.left + d.clip.width() / 2, d.clip.top + d.clip.height() / 2);
            assert_eq!(view.hit_test((cx, cy)), Some(0x20));
            let client = |x: i32, y: i32| (((y - area.top) as u16 as isize) << 16) | (x - area.left) as u16 as isize;
            let screen = |x: i32, y: i32| ((y as u16 as isize) << 16) | x as u16 as isize;
            SendMessageW(host, WM_LBUTTONUP, 0, client(cx, cy));
            SendMessageW(host, WM_RBUTTONUP, 0, 0);
            SendMessageW(host, WM_MOUSEWHEEL, (120usize) << 16, screen(cx, cy));
            assert_eq!(view.mode(), Mode::Focused(2));
            SendMessageW(host, WM_MOUSEWHEEL, ((-120i16) as u16 as usize) << 16, screen(cx, cy));
            assert_eq!(view.mode(), Mode::Overview);
            SendMessageW(host, WM_MOUSEWHEEL, ((-120i16) as u16 as usize) << 16, screen(cx, cy));

            let mut got = Vec::new();
            let mut msg: MSG = zeroed();
            while PeekMessageW(&mut msg, notify, 0, 0, PM_REMOVE) != 0 {
                got.push((msg.message, msg.wParam));
            }
            assert_eq!(
                got,
                vec![(WM_TILING_VIEW_PICK, 0x20), (WM_TILING_VIEW_DISMISS, 0), (WM_TILING_VIEW_DISMISS, 0)]
            );

            // Keys: Tab steps in, Esc steps out, Esc again dismisses.
            assert_eq!(view.on_key(0x25), ViewKey::Handled);
            assert_eq!(view.on_key(0x09), ViewKey::Handled);
            assert!(matches!(view.mode(), Mode::Focused(_)));
            assert!(matches!(view.on_key(0x0D), ViewKey::Pick(_)));
            assert_eq!(view.on_key(0x1B), ViewKey::Handled);
            assert_eq!(view.on_key(0x1B), ViewKey::Dismiss);
            assert_eq!(view.on_key(0x41), ViewKey::Ignored);
            // x never picks or closes the overview, whatever it does to a window.
            assert_eq!(view.on_key(0x58), ViewKey::Handled);

            view.set_panels(panels[..1].to_vec());
            assert_eq!(view.host.borrow().drawn.len(), 1);

            view.close();
            assert_eq!(IsWindow(host), 0, "host destroyed");
            DestroyWindow(notify);
        }
    }
}
