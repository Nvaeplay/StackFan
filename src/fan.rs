//! The fan overlay.
//!
//! Three borderless topmost windows cover the target's monitor while the fan is
//! open, bottom to top:
//!
//! - backdrop: dims the monitor and takes clicks outside the cards (cancel).
//! - cards: hosts one live DWM thumbnail per window, plus a "lid" thumbnail of
//!   the target window itself. Painted in the color key everywhere except under
//!   the cards, so only the cards take clicks.
//! - chrome: click-through layer above the thumbnails for card outlines and the
//!   hovered card's title. DWM thumbnails always draw above their host window's
//!   own pixels, so outlines can't go on the cards window.
//!
//! DWM thumbnails can be moved, scaled and faded but not rotated, so the fan is
//! an overlapping arc rather than rotated cards.
//!
//! A card can be dragged. Flicking it (or dragging it well away) throws it off
//! and closes that window, as does the X badge on the hovered card. A short
//! drag snaps back.
//!
//! Keys (see vim_input): h/j/k/l or the arrows select a card, `f` shows letter
//! hints, Enter brings the selected card forward, `x` closes its window (`x x`
//! for one running as administrator), `?` shows help and Esc closes.

use std::cell::{Cell, RefCell};
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{COLORREF, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DwmGetColorizationColor, DwmRegisterThumbnail,
    DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CombineRgn, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateRectRgn,
    CreateSolidBrush, DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC,
    DeleteObject, DrawTextW, EndPaint, FillRect, FillRgn, GetMonitorInfoW, HDC, HFONT, InvalidateRect, LineTo,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, MoveToEx, PAINTSTRUCT, PS_SOLID, RGN_DIFF, SRCCOPY,
    SelectObject, SetBkMode, SetTextColor, SetViewportOrgEx, TRANSPARENT,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetCursorPos, GetForegroundWindow, HTTRANSPARENT, HWND_TOPMOST, KillTimer,
    LWA_ALPHA, LWA_COLORKEY, PostMessageW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER,
    SetForegroundWindow, SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow, WM_CAPTURECHANGED, WM_CLOSE,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCHITTEST, WM_PAINT, WM_RBUTTONUP, WM_TIMER, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::geom::{self, Rect, RectF, clamp01, ease_in_out_cubic, ease_out_cubic, lerp};
use crate::stack::{self, WinInfo};
use crate::win::{self, rgb, wide};
use crate::vim_input::{self, Session, Step};
use crate::vim_keys::{Surface, Target};
use crate::{hooks, log};

const MAX_CARDS: usize = 7;
/// The Shift bit in a mouse message's wparam.
const MK_SHIFT: usize = 0x0004;

// Animation timing, in milliseconds.
const OPEN_MS: f32 = 320.0;
const STAGGER_MS: f32 = 40.0;
const CANCEL_MS: f32 = 110.0;
const SELECT_MS: f32 = 220.0;
const FRAME_MS: u32 = 8;
const TIMER_ID: usize = 1;

/// Backdrop dimming when fully open (0-255).
const BACKDROP_ALPHA: f32 = 110.0;
/// Opacity of the target window's own thumbnail once the fan is open (0-255).
const LID_FADED: f32 = 60.0;
/// Hovered card: how far it rises (fraction of its height) and grows.
const LIFT_RISE: f32 = 0.08;
const LIFT_GROW: f32 = 0.05;
/// How quickly cards settle into place (snap-back, re-layout), per second.
const SETTLE_RATE: f32 = 18.0;

// Dragging and flicking. Distances and speeds are at 96 DPI and scale with it.
/// Movement before a press on a card becomes a drag instead of a click.
const DRAG_SLOP: f32 = 6.0;
/// Release speed (px/s) that throws a card away...
const FLICK_SPEED: f32 = 1000.0;
/// ...as long as it moved at least this far.
const FLICK_MIN_DIST: f32 = 24.0;
/// A card dragged this far (fraction of its smaller side) is thrown away even when let go slowly.
const DRAG_OUT: f32 = 0.6;
/// Speed velocities are averaged over when let go.
const VELOCITY_WINDOW: Duration = Duration::from_millis(80);
/// Thrown cards fly at least this fast (px/s) and fade out over FLY_MS.
const FLY_SPEED: f32 = 2400.0;
const FLY_MS: f32 = 180.0;
/// The X badge on the hovered card's top-right corner.
const BADGE_W: f32 = 34.0;
const BADGE_H: f32 = 26.0;

/// Pixels in this exact color are transparent and click-through.
const KEY: COLORREF = rgb(255, 0, 255);
const CARD_BG: COLORREF = rgb(28, 28, 28);
const RING: COLORREF = rgb(120, 120, 120);
const LABEL_BG: COLORREF = rgb(24, 24, 24);
const LABEL_FG: COLORREF = rgb(240, 240, 240);
const CLOSE_BG: COLORREF = rgb(40, 40, 40);
const CLOSE_HOT: COLORREF = rgb(196, 43, 28);

#[derive(Clone, Copy)]
struct Layers {
    backdrop: HWND,
    cards: HWND,
    chrome: HWND,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Item {
    /// Thumbnail of the target window, drawn exactly over the real one.
    Lid,
    Card(usize),
}

/// A thumbnail's properties as DWM gets them.
#[derive(Clone, Copy, PartialEq, Debug)]
struct ThumbProps {
    dest: Rect,
    src: Rect,
    opacity: u8,
    visible: bool,
}

impl ThumbProps {
    fn new(dest: RectF, src: RECT, opacity: f32) -> ThumbProps {
        ThumbProps {
            dest: dest.to_rect(),
            src: Rect::from(src),
            opacity: opacity.round().clamp(0.0, 255.0) as u8,
            visible: opacity >= 1.0,
        }
    }
}

/// A registered thumbnail and what DWM last accepted for it.
struct Thumb {
    item: Item,
    id: isize,
    pushed: Option<ThumbProps>,
}

struct Card {
    info: WinInfo,
    /// Part of the source window to show: its visible frame, without invisible borders.
    src: RECT,
    /// Where the window really is, in overlay coordinates.
    home: RectF,
    /// Its place in the open fan.
    fan: RectF,
    /// Animated position before the hover lift.
    base: RectF,
    /// What is drawn this frame.
    shown: RectF,
    opacity: f32,
    lift: f32,
    /// Thrown away: flies off at `fly` (px/s) and fades, then its window is closed.
    closed: bool,
    fly: (f32, f32),
    close_pending: bool,
}

/// A press on a card, which becomes a drag once it moves past DRAG_SLOP.
struct Drag {
    card: usize,
    press: (f32, f32),
    pos: (f32, f32),
    /// The card's position when pressed.
    origin: (f32, f32),
    on_badge: bool,
    moved: bool,
    samples: Vec<(f32, f32, Instant)>,
}

impl Drag {
    fn track(&mut self, x: f32, y: f32, slop: f32) {
        self.pos = (x, y);
        self.moved |= (x - self.press.0).hypot(y - self.press.1) > slop;
        let now = Instant::now();
        self.samples.retain(|&(_, _, t)| now - t <= VELOCITY_WINDOW);
        self.samples.push((x, y, now));
    }

    /// Pointer velocity in px/s over the last VELOCITY_WINDOW; zero if it had stopped.
    fn velocity(&self) -> (f32, f32) {
        let (Some(&(x0, y0, t0)), Some(&(x1, y1, t1))) = (self.samples.first(), self.samples.last()) else {
            return (0.0, 0.0);
        };
        let dt = (t1 - t0).as_secs_f32();
        if dt < 0.004 { (0.0, 0.0) } else { ((x1 - x0) / dt, (y1 - y0) / dt) }
    }
}

enum Phase {
    Opening,
    Open,
    /// `pick` is how the selected card's window comes forward, fixed when the
    /// closing starts so the animation and `finish` agree on it.
    Closing { from: Vec<RectF>, lid_from: f32, backdrop_from: f32, selected: Option<usize>, pick: stack::Pick },
}

struct Fan {
    target: HWND,
    lid_src: RECT,
    anchor: RectF,
    /// Where the fan may go (the work area, inset), for re-layout.
    bounds: RectF,
    lid_opacity: f32,
    backdrop_alpha: f32,
    /// Top-left of the monitor; overlay coordinates are relative to it.
    origin: (i32, i32),
    /// The whole monitor, in overlay coordinates.
    screen: Rect,
    /// Area that ever needs repainting, in overlay coordinates.
    canvas: Rect,
    cards: Vec<Card>,
    hovered: Option<usize>,
    /// The cursor is on the hovered card's X badge.
    badge_hot: bool,
    drag: Option<Drag>,
    phase: Phase,
    phase_start: Instant,
    last_tick: Instant,
    /// Thumbnail stacking order (bottom to top) and the registered handles.
    order: Vec<Item>,
    thumbs: Vec<Thumb>,
    /// Backdrop alpha last set, so an unchanged one isn't sent again.
    backdrop_shown: Option<u8>,
    /// Frames pushed to DWM and thumbnail updates sent, for the log.
    pushes: u32,
    thumb_updates: u32,
    scale: f32,
    font: HFONT,
    accent: COLORREF,
    /// Keyboard selection, hints and help.
    vim: Session,
    /// Something only the chrome shows changed (selection, hints, status).
    redraw: bool,
}

thread_local! {
    static LAYERS: Cell<Option<Layers>> = const { Cell::new(None) };
    static FAN: RefCell<Option<Fan>> = const { RefCell::new(None) };
    /// How the card being picked comes forward: Shift held on the click makes it
    /// take the circled window's place; otherwise it keeps its own size.
    static PICK: Cell<stack::Pick> = const { Cell::new(stack::Pick::KeepSize) };
}

/// Creates the (hidden) overlay windows. Call once on the UI thread.
pub fn init(hinst: HINSTANCE) {
    unsafe {
        let key_brush = CreateSolidBrush(KEY);
        let backdrop_class = win::register_class(hinst, "StackFanBackdrop", Some(backdrop_proc), CreateSolidBrush(rgb(0, 0, 0)));
        let cards_class = win::register_class(hinst, "StackFanCards", Some(cards_proc), key_brush);
        let chrome_class = win::register_class(hinst, "StackFanChrome", Some(chrome_proc), key_brush);

        let ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        let create = |ex: u32, class: &[u16], owner: HWND| {
            CreateWindowExW(ex, class.as_ptr(), null(), WS_POPUP, 0, 0, 0, 0, owner, null_mut(), hinst, null())
        };
        let backdrop = create(ex, &backdrop_class, null_mut());
        SetLayeredWindowAttributes(backdrop, 0, 0, LWA_ALPHA);
        let cards = create(ex, &cards_class, backdrop);
        SetLayeredWindowAttributes(cards, KEY, 255, LWA_COLORKEY);
        let chrome = create(ex | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE, &chrome_class, cards);
        SetLayeredWindowAttributes(chrome, KEY, 255, LWA_COLORKEY);

        LAYERS.set(Some(Layers { backdrop, cards, chrome }));
    }
}

/// Opens the fan for the window under screen point (x, y).
pub fn open_at(x: i32, y: i32) {
    let Some(layers) = LAYERS.get() else { return };
    // A fan that's still animating closed is finished on the spot, so gestures can
    // be chained without waiting. It must be gone before looking up the window
    // under the cursor, or the overlay itself would be found.
    let closing = FAN.with_borrow(|f| match f.as_ref().map(|fan| &fan.phase) {
        None => Some(None),
        Some(Phase::Closing { selected, .. }) => Some(Some(*selected)),
        Some(_) => None,
    });
    match closing {
        None => return,
        Some(Some(selected)) => finish(layers, selected),
        Some(None) => {}
    }
    let Some(target) = stack::window_at(x, y) else { return };
    if !stack::is_switchable(target) {
        log!("ignored: circle over a non-app window [{}]", win::class_name(target));
        return;
    }
    let beneath = stack::stack_beneath(target, MAX_CARDS);
    log!("circle over \"{}\": {} window(s) beneath", win::title(target), beneath.len());
    for (i, w) in beneath.iter().enumerate() {
        log!("  {}. \"{}\"", i + 1, w.title);
    }
    if beneath.is_empty() {
        return;
    }
    let Some(target_frame) = win::frame_bounds(target) else { return };

    unsafe {
        let monitor = MonitorFromWindow(target, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(monitor, &mut mi) == 0 {
            return;
        }
        let mon = Rect::from(mi.rcMonitor);
        let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let scale = dpi_x as f32 / 96.0;

        let local = |r: Rect| RectF::from(r.offset(-mon.left, -mon.top));
        let anchor = local(target_frame);
        let bounds = local(Rect::from(mi.rcWork)).inflate(-16.0 * scale);
        let aspects: Vec<f32> = beneath.iter().map(|w| w.frame.width() as f32 / w.frame.height().max(1) as f32).collect();
        let fan_rects = geom::fan_layout(&aspects, anchor, bounds, scale);

        // Everything that may ever be drawn: real positions, fan positions with
        // room for the lift and the label above.
        let margin = 80.0 * scale;
        let mut canvas = anchor.to_rect();
        let cards: Vec<Card> = beneath
            .into_iter()
            .zip(fan_rects)
            .map(|(info, fan)| {
                let home = local(info.frame);
                canvas = canvas.union(&home.to_rect()).union(&fan.inflate(margin).to_rect());
                Card {
                    src: source_crop(info.hwnd),
                    home,
                    fan,
                    base: home,
                    shown: home,
                    opacity: 0.0,
                    lift: 0.0,
                    closed: false,
                    fly: (0.0, 0.0),
                    close_pending: false,
                    info,
                }
            })
            .collect();
        let screen = Rect { left: 0, top: 0, right: mon.width(), bottom: mon.height() };
        let canvas = canvas.intersect(&screen);

        let font = win::ui_font(13.0 * scale);

        let now = Instant::now();
        let fan = Fan {
            target,
            lid_src: source_crop(target),
            anchor,
            bounds,
            lid_opacity: 255.0,
            backdrop_alpha: 0.0,
            origin: (mon.left, mon.top),
            screen,
            canvas,
            cards,
            hovered: None,
            badge_hot: false,
            drag: None,
            phase: Phase::Opening,
            phase_start: now,
            last_tick: now,
            order: Vec::new(),
            thumbs: Vec::new(),
            backdrop_shown: None,
            pushes: 0,
            thumb_updates: 0,
            scale,
            font,
            accent: accent_color(),
            vim: Session::new(Surface::Fan, (x - mon.left, y - mon.top)),
            redraw: false,
        };
        FAN.with_borrow_mut(|f| *f = Some(fan));
        hooks::set_fan_open(true);

        SetWindowPos(layers.backdrop, HWND_TOPMOST, mon.left, mon.top, mon.width(), mon.height(), SWP_NOACTIVATE);
        for h in [layers.cards, layers.chrome] {
            SetWindowPos(h, null_mut(), mon.left, mon.top, mon.width(), mon.height(), SWP_NOACTIVATE | SWP_NOZORDER);
        }
        // Lay out the first frame (lid exactly over the target) before showing anything.
        tick();
        for h in [layers.backdrop, layers.cards, layers.chrome] {
            ShowWindow(h, SW_SHOWNOACTIVATE);
        }
        SetTimer(layers.cards, TIMER_ID, FRAME_MS, None);
    }
}

pub fn is_open() -> bool {
    FAN.with_borrow(|f| f.is_some())
}

/// Repaints the chrome (the status line changed).
pub fn redraw() {
    FAN.with_borrow_mut(|f| {
        if let Some(fan) = f.as_mut() {
            fan.redraw = true;
        }
    });
}

/// A key forwarded by the hook (see vim_input).
pub fn on_key(packed: isize) {
    let pick = FAN.with_borrow_mut(|f| {
        let fan = f.as_mut()?;
        if matches!(fan.phase, Phase::Closing { .. }) {
            return None;
        }
        let targets = fan.targets();
        let step = fan.vim.key(packed, &targets, |_| Ok(()));
        fan.redraw = true;
        match step {
            Step::Activate(id) => {
                let i = fan.card_of(id)?;
                PICK.set(stack::Pick::KeepSize);
                fan.start_closing(Some(i));
                return Some(());
            }
            Step::Dismiss => fan.start_closing(None),
            Step::Closing(id) => {
                // window_close already asked it to close; the card just goes.
                if let Some(i) = fan.card_of(id) {
                    fan.close_card(i, (0.0, -FLY_SPEED * fan.scale));
                    fan.cards[i].close_pending = false;
                    let targets = fan.targets();
                    fan.vim.refresh(&targets);
                }
            }
            Step::Nothing | Step::Redraw | Step::Search => {}
        }
        None
    });
    if pick.is_some() {
        // A keyboard pick has no click to grant the foreground, so make this
        // process the source of the latest input first.
        crate::corner::send_keys(&[crate::corner::key(0xE8, false), crate::corner::key(0xE8, true)]);
    }
}

/// Closes the fan without choosing a window.
pub fn cancel() {
    FAN.with_borrow_mut(|f| {
        if let Some(fan) = f.as_mut() {
            fan.start_closing(None);
        }
    });
}

/// Left button down on the cards layer. Returns true if it started a press on a
/// card, which should then capture the mouse.
fn on_press(x: i32, y: i32) -> bool {
    FAN.with_borrow_mut(|f| {
        let Some(fan) = f.as_mut() else { return false };
        if matches!(fan.phase, Phase::Closing { .. }) {
            return false;
        }
        let (x, y) = (x as f32, y as f32);
        let Some(i) = fan.hit_test(x, y) else { return false };
        // Grabbing a card mid-opening ends the opening; the rest settles in place.
        fan.phase = Phase::Open;
        let base = fan.cards[i].base;
        fan.drag = Some(Drag {
            card: i,
            press: (x, y),
            pos: (x, y),
            origin: (base.x, base.y),
            on_badge: fan.badge_rect(i).contains(x, y),
            moved: false,
            samples: vec![(x, y, Instant::now())],
        });
        true
    })
}

fn on_drag(x: i32, y: i32) {
    FAN.with_borrow_mut(|f| {
        if let Some(fan) = f.as_mut() {
            let slop = DRAG_SLOP * fan.scale;
            if let Some(d) = fan.drag.as_mut() {
                d.track(x as f32, y as f32, slop);
            }
        }
    });
}

/// Left button up on the cards layer: pick, throw away, or snap back.
fn on_release(x: i32, y: i32) {
    FAN.with_borrow_mut(|f| {
        let Some(fan) = f.as_mut() else { return };
        let (x, y) = (x as f32, y as f32);
        let Some(mut d) = fan.drag.take() else {
            let hit = fan.hit_test(x, y);
            fan.start_closing(hit);
            return;
        };
        let s = fan.scale;
        d.track(x, y, DRAG_SLOP * s);
        if !d.moved {
            if d.on_badge {
                fan.close_card(d.card, (0.0, -FLY_SPEED * s));
            } else {
                fan.start_closing(Some(d.card));
            }
            return;
        }
        let (vx, vy) = d.velocity();
        let speed = vx.hypot(vy);
        let (dx, dy) = (x - d.press.0, y - d.press.1);
        let dist = dx.hypot(dy);
        let fan_rect = fan.cards[d.card].fan;
        let flicked = speed >= FLICK_SPEED * s && dist >= FLICK_MIN_DIST * s;
        let dragged_out = dist >= fan_rect.w.min(fan_rect.h) * DRAG_OUT;
        if flicked || dragged_out {
            let (ux, uy) = if flicked { (vx / speed, vy / speed) } else { (dx / dist, dy / dist) };
            let v = speed.max(FLY_SPEED * s);
            fan.close_card(d.card, (ux * v, uy * v));
        }
        // Otherwise the card settles back into the fan.
    });
}

/// The drag ended without a button-up reaching us (capture taken away).
fn on_capture_lost() {
    FAN.with_borrow_mut(|f| {
        if let Some(fan) = f.as_mut() {
            fan.drag = None;
        }
    });
}

/// Asks a window to close, as its own X button would.
fn close_window(info: &WinInfo) {
    if unsafe { PostMessageW(info.hwnd, WM_CLOSE, 0, 0) } != 0 {
        log!("closed \"{}\"", info.title);
    } else {
        log!("could not close \"{}\" (error {}; it may be elevated)", info.title, unsafe { GetLastError() });
    }
}

fn tick() {
    let Some(layers) = LAYERS.get() else { return };
    let finished = FAN.with_borrow_mut(|f| f.as_mut().and_then(|fan| fan.step(layers)));
    if let Some(selected) = finished {
        finish(layers, selected);
    }
}

fn finish(layers: Layers, selected: Option<usize>) {
    let Some(fan) = FAN.with_borrow_mut(|f| f.take()) else { return };
    // Cards thrown away just before the fan closed still close their windows.
    for c in fan.cards.iter().filter(|c| c.close_pending) {
        close_window(&c.info);
    }
    unsafe {
        KillTimer(layers.cards, TIMER_ID);
        let ours = [layers.backdrop, layers.cards, layers.chrome].contains(&GetForegroundWindow());
        match selected {
            Some(i) => {
                let card = &fan.cards[i];
                let pick = match fan.phase {
                    Phase::Closing { pick, .. } => pick,
                    _ => PICK.get(),
                };
                stack::bring_forward(card.info.hwnd, fan.target, pick);
                // Allowed because the click on a card made this process the foreground one.
                let focused = SetForegroundWindow(card.info.hwnd) != 0;
                log!("selected \"{}\" ({pick:?}, focused={focused})", card.info.title);
            }
            // Hand focus back to the target if a click on the backdrop took it.
            None if ours => {
                SetForegroundWindow(fan.target);
            }
            None => {}
        }
        log!("fan: {} frame(s) pushed, {} thumbnail update(s)", fan.pushes, fan.thumb_updates);
        for t in &fan.thumbs {
            DwmUnregisterThumbnail(t.id);
        }
        for h in [layers.chrome, layers.cards, layers.backdrop] {
            ShowWindow(h, SW_HIDE);
        }
        DeleteObject(fan.font);
    }
    hooks::set_fan_open(false);
}

impl Fan {
    /// Advances the animation one frame and pushes it to DWM. Returns
    /// `Some(selected)` once the closing animation has finished.
    fn step(&mut self, layers: Layers) -> Option<Option<usize>> {
        let now = Instant::now();
        let dt = (now - self.last_tick).as_secs_f32().min(0.05);
        self.last_tick = now;
        let el = (now - self.phase_start).as_secs_f32() * 1000.0;
        let n = self.cards.len();

        let (hovered_before, badge_before) = (self.hovered, self.badge_hot);
        if matches!(self.phase, Phase::Opening | Phase::Open) {
            let mut pt = POINT { x: 0, y: 0 };
            unsafe { GetCursorPos(&mut pt) };
            let (x, y) = ((pt.x - self.origin.0) as f32, (pt.y - self.origin.1) as f32);
            self.hovered = match &self.drag {
                Some(d) => Some(d.card),
                None => self.hit_test(x, y),
            };
            self.badge_hot = self.drag.is_none() && self.hovered.is_some_and(|i| self.badge_rect(i).contains(x, y));
            let over = self.hovered.filter(|_| self.drag.is_none()).map(|i| self.cards[i].info.hwnd as isize);
            self.redraw |= self.vim.pointer((x as i32, y as i32), over);
        }

        let mut changed = !matches!(self.phase, Phase::Open)
            || self.hovered != hovered_before
            || self.badge_hot != badge_before
            || std::mem::take(&mut self.redraw);
        let mut finished = None;
        let mut now_open = false;
        match &self.phase {
            Phase::Opening => {
                let p = ease_out_cubic(clamp01(el / OPEN_MS));
                self.lid_opacity = lerp(255.0, LID_FADED, p);
                self.backdrop_alpha = BACKDROP_ALPHA * p;
                for (i, c) in self.cards.iter_mut().enumerate() {
                    let t = clamp01((el - i as f32 * STAGGER_MS) / OPEN_MS);
                    c.base = RectF::lerp(c.home, c.fan, ease_out_cubic(t));
                    c.opacity = 255.0 * clamp01(t * 3.0);
                }
                now_open = el >= OPEN_MS + (n - 1) as f32 * STAGGER_MS;
            }
            Phase::Open => {
                // Everything eases toward its resting state, so a card let go
                // snaps back and the rest close ranks after one is thrown away.
                let k = 1.0 - (-dt * SETTLE_RATE).exp();
                changed |= approach(&mut self.lid_opacity, LID_FADED, k, 0.5);
                changed |= approach(&mut self.backdrop_alpha, BACKDROP_ALPHA, k, 0.5);
                let drag = self.drag.as_ref().map(|d| (d.card, d.origin.0 + d.pos.0 - d.press.0, d.origin.1 + d.pos.1 - d.press.1));
                for (i, c) in self.cards.iter_mut().enumerate() {
                    let before = (c.base, c.opacity);
                    if c.closed {
                        fly(c, dt);
                    } else {
                        approach_rect(&mut c.base, c.fan, k);
                        approach(&mut c.opacity, 255.0, k, 0.5);
                        if let Some((_, x, y)) = drag.filter(|d| d.0 == i) {
                            (c.base.x, c.base.y) = (x, y);
                        }
                    }
                    changed |= (c.base, c.opacity) != before;
                }
            }
            Phase::Closing { from, lid_from, backdrop_from, selected, pick } => {
                let dur = if selected.is_some() { SELECT_MS } else { CANCEL_MS };
                let t = clamp01(el / dur);
                let p = ease_in_out_cubic(t);
                let lid_to = if selected.is_some() { 0.0 } else { 255.0 };
                self.lid_opacity = lerp(*lid_from, lid_to, p);
                self.backdrop_alpha = lerp(*backdrop_from, 0.0, p);
                for (i, c) in self.cards.iter_mut().enumerate() {
                    if c.closed {
                        fly(c, dt);
                        continue;
                    }
                    let chosen = *selected == Some(i);
                    c.base = closing_rect(from[i], c.home, self.anchor, chosen, *pick, t);
                    c.opacity = if chosen { 255.0 } else { 255.0 * (1.0 - p) };
                }
                if el >= dur {
                    finished = Some(*selected);
                }
            }
        }
        if now_open {
            self.phase = Phase::Open;
            for c in self.cards.iter_mut().filter(|c| !c.closed) {
                c.base = c.fan;
                c.opacity = 255.0;
            }
        }
        // A thrown card's window is closed once the card has flown off.
        for c in self.cards.iter_mut().filter(|c| c.close_pending && c.opacity <= 0.0) {
            c.close_pending = false;
            close_window(&c.info);
        }
        // A dragged card (with its lift and label) may leave the area painted so far.
        if let Some(d) = &self.drag {
            let reach = self.cards[d.card].base.inflate(80.0 * self.scale);
            self.canvas = self.canvas.union(&reach.to_rect()).intersect(&self.screen);
        }

        // Hover lift eases toward 1 for the hovered card and 0 for the rest.
        let k = 1.0 - (-dt * 18.0).exp();
        let lifted = self.highlighted();
        for (i, c) in self.cards.iter_mut().enumerate() {
            let goal = if lifted == Some(i) { 1.0 } else { 0.0 };
            if (goal - c.lift).abs() > 0.002 {
                c.lift += (goal - c.lift) * k;
                changed = true;
            } else {
                c.lift = goal;
            }
            c.shown = c.base.scale_about_center(1.0 + LIFT_GROW * c.lift);
            c.shown.y -= c.lift * c.base.h * LIFT_RISE;
        }

        if changed {
            self.sync_thumbs(layers.cards);
            self.push_to_dwm(layers);
        }
        finished
    }

    fn start_closing(&mut self, selected: Option<usize>) {
        if matches!(self.phase, Phase::Closing { .. }) {
            return;
        }
        let from = self.cards.iter().map(|c| c.shown).collect();
        for c in &mut self.cards {
            c.lift = 0.0;
        }
        self.hovered = None;
        self.badge_hot = false;
        self.drag = None;
        let pick = PICK.get();
        self.phase =
            Phase::Closing { from, lid_from: self.lid_opacity, backdrop_from: self.backdrop_alpha, selected, pick };
        self.phase_start = Instant::now();
        // Hand the mouse back to circle detection right away instead of after the
        // closing animation, so a new circle can follow immediately.
        hooks::set_fan_open(false);
    }

    /// The cards the keys can reach: still in the fan, as drawn now.
    fn targets(&self) -> Vec<Target> {
        self.cards
            .iter()
            .filter(|c| !c.closed && c.opacity > 128.0)
            .map(|c| Target { id: c.info.hwnd as isize, rect: c.shown.to_rect() })
            .collect()
    }

    fn card_of(&self, id: isize) -> Option<usize> {
        self.cards.iter().position(|c| c.info.hwnd as isize == id && !c.closed)
    }

    /// The card outlined in the accent color and lifted: the keyboard's (or
    /// the moved pointer's) selection, which is what `x` closes. Without one,
    /// the card under a pointer that hasn't moved still lifts, but isn't selected.
    fn highlighted(&self) -> Option<usize> {
        match self.vim.keys.selected() {
            Some(id) => self.card_of(id),
            None => self.hovered,
        }
    }

    fn selected_card(&self) -> Option<usize> {
        self.vim.keys.selected().and_then(|id| self.card_of(id))
    }

    /// Throws card `i` away at velocity `fly`; its window closes once it has flown off.
    fn close_card(&mut self, i: usize, fly: (f32, f32)) {
        let c = &mut self.cards[i];
        c.closed = true;
        c.fly = fly;
        c.close_pending = true;
        log!("threw away \"{}\"", c.info.title);
        if self.cards.iter().all(|c| c.closed) {
            self.start_closing(None);
        } else {
            self.relayout();
        }
    }

    /// Lays the remaining cards out again so they close ranks.
    fn relayout(&mut self) {
        let live: Vec<usize> = (0..self.cards.len()).filter(|&i| !self.cards[i].closed).collect();
        let aspects: Vec<f32> = live.iter().map(|&i| self.cards[i].home.w / self.cards[i].home.h.max(1.0)).collect();
        let rects = geom::fan_layout(&aspects, self.anchor, self.bounds, self.scale);
        let margin = 80.0 * self.scale;
        for (&i, r) in live.iter().zip(rects) {
            self.cards[i].fan = r;
            self.canvas = self.canvas.union(&r.inflate(margin).to_rect());
        }
        self.canvas = self.canvas.intersect(&self.screen);
    }

    /// The X badge in card `i`'s top-right corner, where its window's own X is.
    fn badge_rect(&self, i: usize) -> RectF {
        let c = &self.cards[i].shown;
        let (w, h) = ((BADGE_W * self.scale).round(), (BADGE_H * self.scale).round());
        RectF { x: c.right() - w, y: c.y, w, h }
    }

    /// Bottom-to-top order: the lid covers the cards while they slide out from
    /// under it, then drops to the bottom. The hovered or chosen card is on top,
    /// and cards being thrown away fly over everything.
    fn desired_order(&self) -> Vec<Item> {
        let (top, lid_on_top) = match &self.phase {
            Phase::Opening => (self.hovered, self.lid_opacity > 128.0),
            Phase::Open => (self.hovered, false),
            Phase::Closing { selected: Some(s), .. } => (Some(*s), false),
            Phase::Closing { selected: None, .. } => (None, true),
        };
        let mut order = Vec::with_capacity(self.cards.len() + 1);
        if !lid_on_top {
            order.push(Item::Lid);
        }
        order.extend((0..self.cards.len()).filter(|&i| Some(i) != top && !self.cards[i].closed).map(Item::Card));
        order.extend(top.map(Item::Card));
        order.extend((0..self.cards.len()).filter(|&i| self.cards[i].closed && self.cards[i].opacity >= 1.0).map(Item::Card));
        if lid_on_top {
            order.push(Item::Lid);
        }
        order
    }

    /// DWM draws thumbnails in registration order, so restacking means
    /// registering them again.
    fn sync_thumbs(&mut self, dest: HWND) {
        let order = self.desired_order();
        if order == self.order {
            return;
        }
        unsafe {
            for t in self.thumbs.drain(..) {
                DwmUnregisterThumbnail(t.id);
            }
            for &item in &order {
                let src = match item {
                    Item::Lid => self.target,
                    Item::Card(i) => self.cards[i].info.hwnd,
                };
                let mut id = 0isize;
                if DwmRegisterThumbnail(dest, src, &mut id) == 0 {
                    self.thumbs.push(Thumb { item, id, pushed: None });
                }
            }
        }
        self.order = order;
    }

    /// Sends DWM what changed this frame: only thumbnails whose place,
    /// opacity or visibility differ from what it last accepted, and the
    /// backdrop alpha if it moved. The overlays are repainted as before.
    fn push_to_dwm(&mut self, layers: Layers) {
        let (cards, anchor, lid_src, lid_opacity) = (&self.cards, self.anchor, self.lid_src, self.lid_opacity);
        let props = |item: Item| match item {
            Item::Lid => ThumbProps::new(anchor, lid_src, lid_opacity),
            Item::Card(i) => ThumbProps::new(cards[i].shown, cards[i].src, cards[i].opacity),
        };
        self.thumb_updates += push_changed(&mut self.thumbs, props, |id, p| {
            let props = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION
                    | DWM_TNP_RECTSOURCE
                    | DWM_TNP_OPACITY
                    | DWM_TNP_VISIBLE
                    | DWM_TNP_SOURCECLIENTAREAONLY,
                rcDestination: p.dest.to_win(),
                rcSource: p.src.to_win(),
                opacity: p.opacity,
                fVisible: p.visible as _,
                fSourceClientAreaOnly: 0,
            };
            unsafe { DwmUpdateThumbnailProperties(id, &props) >= 0 }
        }) as u32;
        self.pushes += 1;
        unsafe {
            let alpha = self.backdrop_alpha.round() as u8;
            if self.backdrop_shown != Some(alpha) {
                let ok = SetLayeredWindowAttributes(layers.backdrop, 0, alpha, LWA_ALPHA) != 0;
                self.backdrop_shown = ok.then_some(alpha);
            }
            let canvas = self.canvas.to_win();
            InvalidateRect(layers.cards, &canvas, 0);
            InvalidateRect(layers.chrome, &canvas, 0);
        }
    }

    fn ring_width(&self, hovered: bool) -> f32 {
        (if hovered { 3.0 } else { 1.5 } * self.scale).round().max(1.0)
    }

    /// Topmost card under a point in overlay coordinates.
    fn hit_test(&self, x: f32, y: f32) -> Option<usize> {
        for item in self.order.iter().rev() {
            match *item {
                Item::Card(i) if self.cards[i].opacity > 128.0 && !self.cards[i].closed => {
                    if self.cards[i].shown.inflate(self.ring_width(true)).contains(x, y) {
                        return Some(i);
                    }
                }
                // While the lid still covers the cards, it hides them from the pointer too.
                Item::Lid if self.lid_opacity > 128.0 && self.anchor.contains(x, y) => return None,
                _ => {}
            }
        }
        None
    }

    /// Cards layer: a solid backing under each visible card so it takes clicks.
    unsafe fn paint_cards(&self, hdc: HDC) {
        for item in &self.order {
            if let Item::Card(i) = *item {
                let c = &self.cards[i];
                if c.opacity > 128.0 && !c.closed {
                    unsafe { fill(hdc, c.shown.inflate(self.ring_width(true)).to_rect(), CARD_BG) };
                }
            }
        }
    }

    /// Chrome layer: each card's outline, minus the parts covered by cards above
    /// it, and the hovered card's title.
    unsafe fn paint_chrome(&self, hdc: HDC) {
        let selected = match &self.phase {
            Phase::Closing { selected, .. } => *selected,
            _ => None,
        };
        unsafe {
            for (pos, item) in self.order.iter().enumerate() {
                let Item::Card(i) = *item else { continue };
                let c = &self.cards[i];
                if c.opacity <= 128.0 || c.closed {
                    continue;
                }
                let hot = self.selected_card() == Some(i) || selected == Some(i);
                let lifted = self.highlighted() == Some(i);
                let outer = c.shown.inflate(self.ring_width(hot || lifted)).to_rect();
                let rgn = rect_rgn(outer);
                let inner = rect_rgn(c.shown.to_rect());
                CombineRgn(rgn, rgn, inner, RGN_DIFF);
                DeleteObject(inner);
                for above in &self.order[pos + 1..] {
                    let cover = match *above {
                        Item::Card(j) if self.cards[j].opacity > 128.0 => {
                            self.cards[j].shown.inflate(self.ring_width(self.highlighted() == Some(j))).to_rect()
                        }
                        Item::Lid if self.lid_opacity > 128.0 => self.anchor.to_rect(),
                        _ => continue,
                    };
                    let a = rect_rgn(cover);
                    CombineRgn(rgn, rgn, a, RGN_DIFF);
                    DeleteObject(a);
                }
                let brush = CreateSolidBrush(if hot { self.accent } else { RING });
                FillRgn(hdc, rgn, brush);
                DeleteObject(brush);
                DeleteObject(rgn);
            }

            if let Some(i) = self.hovered {
                if self.drag.as_ref().is_none_or(|d| !d.moved) {
                    self.paint_badge(hdc, i);
                }
            }
            if let Some(i) = self.highlighted() {
                self.paint_label(hdc, &self.cards[i]);
            }
            if matches!(self.phase, Phase::Closing { .. }) {
                return;
            }
            let s = self.scale;
            let cards = &self.cards;
            vim_input::paint_hints(hdc, self.font, s, &self.vim.keys, |id| {
                cards.iter().find(|c| c.info.hwnd as isize == id && !c.closed).map(|c| c.shown.to_rect())
            });
            let status = self.vim.status(|id| win::title(id as HWND));
            let top = (self.anchor.bottom() - 56.0 * s).round() as i32;
            let (cx, _) = self.anchor.center();
            vim_input::paint_status(hdc, self.font, s, &status, cx.round() as i32, top, (self.anchor.w as i32).max((480.0 * s) as i32));
            if self.vim.keys.mode() == crate::vim_keys::Mode::Help {
                vim_input::paint_help(hdc, self.font, s, Surface::Fan, self.anchor.to_rect());
            }
        }
    }

    unsafe fn paint_badge(&self, hdc: HDC, i: usize) {
        let r = self.badge_rect(i).to_rect();
        let s = self.scale;
        unsafe {
            fill(hdc, r, if self.badge_hot { CLOSE_HOT } else { CLOSE_BG });
            let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
            let arm = (5.0 * s).round() as i32;
            let pen = CreatePen(PS_SOLID, (1.5 * s).round().max(1.0) as i32, LABEL_FG);
            let old = SelectObject(hdc, pen);
            MoveToEx(hdc, cx - arm, cy - arm, null_mut());
            LineTo(hdc, cx + arm, cy + arm);
            MoveToEx(hdc, cx + arm, cy - arm, null_mut());
            LineTo(hdc, cx - arm, cy + arm);
            SelectObject(hdc, old);
            DeleteObject(pen);
        }
    }

    unsafe fn paint_label(&self, hdc: HDC, card: &Card) {
        let s = self.scale;
        let text = wide(&card.info.title);
        unsafe {
            let old_font = SelectObject(hdc, self.font);
            SetBkMode(hdc, TRANSPARENT as _);
            SetTextColor(hdc, LABEL_FG);

            let max_w = (card.shown.w * 1.2).max(240.0 * s).round() as i32;
            let mut measure = RECT { left: 0, top: 0, right: max_w, bottom: 0 };
            DrawTextW(hdc, text.as_ptr(), -1, &mut measure, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
            let (pad_x, pad_y) = ((10.0 * s).round() as i32, (5.0 * s).round() as i32);
            let tw = measure.right.min(max_w);
            let th = measure.bottom;
            let (cx, _) = card.shown.center();
            let bottom = (card.shown.y - 8.0 * s).round() as i32;
            let mut pill = Rect {
                left: cx.round() as i32 - tw / 2 - pad_x,
                top: bottom - th - 2 * pad_y,
                right: cx.round() as i32 + (tw + 1) / 2 + pad_x,
                bottom,
            };
            // Keep the label on the canvas.
            let dx = (self.canvas.left - pill.left).max(0) - (pill.right - self.canvas.right).max(0);
            let dy = (self.canvas.top - pill.top).max(0);
            pill = pill.offset(dx, dy);

            fill(hdc, pill, LABEL_BG);
            let mut text_rect =
                RECT { left: pill.left + pad_x, top: pill.top, right: pill.right - pad_x, bottom: pill.bottom };
            DrawTextW(
                hdc,
                text.as_ptr(),
                -1,
                &mut text_rect,
                DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            SelectObject(hdc, old_font);
        }
    }
}

/// Where a card ends its closing animation: the chosen card lands where its
/// window will be once it comes forward, which is its own frame unless Shift
/// made it take the circled window's place; the others go back home.
fn closing_goal(home: RectF, anchor: RectF, chosen: bool, pick: stack::Pick) -> RectF {
    if chosen && pick == stack::Pick::TakePlace { anchor } else { home }
}

/// A card's rect `t` (linear, 0 to 1) of the way through the closing animation,
/// starting from `from` (as drawn when it started).
fn closing_rect(from: RectF, home: RectF, anchor: RectF, chosen: bool, pick: stack::Pick, t: f32) -> RectF {
    RectF::lerp(from, closing_goal(home, anchor, chosen, pick), ease_in_out_cubic(clamp01(t)))
}

/// The source window's visible frame relative to its window rect, which is
/// what DWM thumbnails measure their source rectangle against.
pub(crate) fn source_crop(hwnd: HWND) -> RECT {
    match (win::window_rect(hwnd), win::frame_bounds(hwnd)) {
        (Some(wr), Some(fr)) => fr.offset(-wr.left, -wr.top).to_win(),
        (Some(wr), None) => wr.offset(-wr.left, -wr.top).to_win(),
        _ => RECT { left: 0, top: 0, right: 0, bottom: 0 },
    }
}

/// Eases `v` toward `goal` by fraction `k`, snapping once within `eps`.
/// Returns whether it moved.
/// Sends each thumbnail's properties with `send` where they differ from what
/// it last accepted. A refused update isn't remembered, so it's sent again
/// next time. Returns how many were sent.
fn push_changed(
    thumbs: &mut [Thumb],
    props: impl Fn(Item) -> ThumbProps,
    mut send: impl FnMut(isize, &ThumbProps) -> bool,
) -> usize {
    let mut sent = 0;
    for t in thumbs {
        let p = props(t.item);
        if t.pushed == Some(p) {
            continue;
        }
        sent += 1;
        t.pushed = send(t.id, &p).then_some(p);
    }
    sent
}

fn approach(v: &mut f32, goal: f32, k: f32, eps: f32) -> bool {
    if *v == goal {
        return false;
    }
    if (goal - *v).abs() <= eps { *v = goal } else { *v += (goal - *v) * k }
    true
}

fn approach_rect(r: &mut RectF, goal: RectF, k: f32) {
    approach(&mut r.x, goal.x, k, 0.3);
    approach(&mut r.y, goal.y, k, 0.3);
    approach(&mut r.w, goal.w, k, 0.3);
    approach(&mut r.h, goal.h, k, 0.3);
}

/// Moves a thrown card along its flight and fades it out.
fn fly(c: &mut Card, dt: f32) {
    c.base.x += c.fly.0 * dt;
    c.base.y += c.fly.1 * dt;
    c.opacity = (c.opacity - 255.0 * dt * 1000.0 / FLY_MS).max(0.0);
}

/// The Windows accent color, as a COLORREF.
pub(crate) fn accent_color() -> COLORREF {
    let (mut argb, mut opaque) = (0u32, 0);
    if unsafe { DwmGetColorizationColor(&mut argb, &mut opaque) } != 0 {
        return rgb(0, 120, 215);
    }
    let c = rgb((argb >> 16) as u8, (argb >> 8) as u8, argb as u8);
    if c == KEY { rgb(254, 0, 255) } else { c }
}

unsafe fn rect_rgn(r: Rect) -> windows_sys::Win32::Graphics::Gdi::HRGN {
    unsafe { CreateRectRgn(r.left, r.top, r.right, r.bottom) }
}

unsafe fn fill(hdc: HDC, r: Rect, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(hdc, &r.to_win(), brush);
        DeleteObject(brush);
    }
}

#[derive(Clone, Copy)]
enum Layer {
    Cards,
    Chrome,
}

/// Double-buffered paint of the dirty area: color key first, then the layer's content.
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
            FAN.with(|f| {
                if let Ok(f) = f.try_borrow()
                    && let Some(fan) = f.as_ref()
                {
                    match layer {
                        Layer::Cards => fan.paint_cards(mem),
                        Layer::Chrome => fan.paint_chrome(mem),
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
        WM_LBUTTONUP | WM_RBUTTONUP => {
            cancel();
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
        WM_LBUTTONDOWN => {
            let (x, y) = win::point_from_lparam(lparam);
            if on_press(x, y) {
                unsafe { SetCapture(hwnd) };
            }
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = win::point_from_lparam(lparam);
            on_drag(x, y);
            0
        }
        WM_LBUTTONUP => {
            let (x, y) = win::point_from_lparam(lparam);
            PICK.set(if wparam & MK_SHIFT != 0 { stack::Pick::TakePlace } else { stack::Pick::KeepSize });
            on_release(x, y);
            // After on_release: releasing sends WM_CAPTURECHANGED, which needs the fan state.
            if unsafe { GetCapture() } == hwnd {
                unsafe { ReleaseCapture() };
            }
            0
        }
        WM_CAPTURECHANGED => {
            on_capture_lost();
            0
        }
        WM_RBUTTONUP => {
            cancel();
            0
        }
        WM_PAINT => {
            unsafe { paint(hwnd, Layer::Cards) };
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

#[cfg(test)]
mod tests {
    use super::*;

    fn thumbs(n: usize) -> Vec<Thumb> {
        let mut v = vec![Thumb { item: Item::Lid, id: 100, pushed: None }];
        v.extend((0..n).map(|i| Thumb { item: Item::Card(i), id: i as isize + 1, pushed: None }));
        v
    }

    fn card(i: usize, dx: f32, opacity: f32) -> ThumbProps {
        let r = RectF { x: 10.0 + i as f32 * 200.0 + dx, y: 20.0, w: 180.0, h: 120.0 };
        ThumbProps::new(r, RECT { left: 0, top: 0, right: 800, bottom: 600 }, opacity)
    }

    fn lid() -> ThumbProps {
        let r = RectF { x: 0.0, y: 0.0, w: 800.0, h: 600.0 };
        ThumbProps::new(r, RECT { left: 0, top: 0, right: 800, bottom: 600 }, 60.0)
    }

    fn resting(item: Item) -> ThumbProps {
        match item {
            Item::Card(i) => card(i, 0.0, 255.0),
            Item::Lid => lid(),
        }
    }

    #[test]
    fn only_the_changed_card_is_sent_again() {
        let mut t = thumbs(5);
        assert_eq!(push_changed(&mut t, resting, |_, _| true), 6);
        // Card 2 lifts by a few pixels; nothing else moves.
        let lifted = |item| match item {
            Item::Card(2) => card(2, 3.4, 255.0),
            other => resting(other),
        };
        let mut sent = Vec::new();
        let n = push_changed(&mut t, lifted, |id, _| {
            sent.push(id);
            true
        });
        assert_eq!((n, sent), (1, vec![3]));
        // The same frame again sends nothing.
        assert_eq!(push_changed(&mut t, lifted, |_, _| true), 0);
    }

    #[test]
    fn subpixel_motion_that_rounds_the_same_is_not_sent() {
        let mut t = thumbs(1);
        push_changed(&mut t, resting, |_, _| true);
        let nudged = |item| match item {
            Item::Card(i) => card(i, 0.2, 254.8),
            other => resting(other),
        };
        assert_eq!(push_changed(&mut t, nudged, |_, _| true), 0);
    }

    #[test]
    fn a_refused_update_is_tried_again() {
        let mut t = thumbs(2);
        assert_eq!(push_changed(&mut t, resting, |id, _| id != 2), 3);
        let mut sent = Vec::new();
        let n = push_changed(&mut t, resting, |id, _| {
            sent.push(id);
            true
        });
        assert_eq!((n, sent), (1, vec![2]));
    }

    #[test]
    fn newly_registered_thumbnails_are_all_sent() {
        let mut t = thumbs(3);
        push_changed(&mut t, resting, |_, _| true);
        // Restacking registers every thumbnail again under new handles.
        let mut t = thumbs(3);
        assert_eq!(push_changed(&mut t, resting, |_, _| true), 4);
    }

    /// Every rect DWM gets for a card through a whole closing animation, one
    /// per timer tick, starting from `from` as drawn when it started.
    fn closing_frames(from: RectF, home: RectF, anchor: RectF, chosen: bool, pick: stack::Pick) -> Vec<Rect> {
        let src = RECT { left: 0, top: 0, right: 800, bottom: 600 };
        let ticks = (SELECT_MS / FRAME_MS as f32).ceil() as usize;
        (0..=ticks)
            .map(|k| {
                let t = k as f32 * FRAME_MS as f32 / SELECT_MS;
                ThumbProps::new(closing_rect(from, home, anchor, chosen, pick, t), src, 255.0).dest
            })
            .collect()
    }

    fn rf(x: f32, y: f32, w: f32, h: f32) -> RectF {
        RectF { x, y, w, h }
    }

    /// Picked cards of windows smaller and bigger than the circled one, and at
    /// negative overlay coordinates (a window sticking off the monitor's
    /// top-left): (fan card as drawn, its window's own frame, the circled window).
    fn pick_cases() -> Vec<(RectF, RectF, RectF)> {
        vec![
            (rf(500.0, 320.0, 320.0, 204.0).scale_about_center(1.0 + LIFT_GROW), rf(230.0, 200.0, 550.0, 350.0), rf(100.0, 75.0, 900.0, 600.0)),
            (rf(380.0, 360.0, 260.0, 165.0), rf(60.0, 40.0, 1100.0, 700.0), rf(400.0, 300.0, 420.0, 260.0)),
            (rf(150.0, 120.0, 300.0, 214.0), rf(-260.0, -90.0, 700.0, 500.0), rf(-60.0, -48.0, 1200.0, 800.0)),
        ]
    }

    /// A normal pick's card goes from where it was drawn straight to its own
    /// window's frame: never the circled window's size or place, not even for
    /// one frame, and never bigger than the larger of the two ends.
    #[test]
    fn a_normal_pick_lands_on_its_own_frame_without_borrowing_the_circled_ones() {
        for (from, home, anchor) in pick_cases() {
            let frames = closing_frames(from, home, anchor, true, stack::Pick::KeepSize);
            let (lo_w, hi_w) = (from.w.min(home.w), from.w.max(home.w));
            let (lo_h, hi_h) = (from.h.min(home.h), from.h.max(home.h));
            let hull = from.to_rect().union(&home.to_rect());
            for (k, f) in frames.iter().enumerate() {
                assert!((f.width() as f32) >= lo_w - 1.0 && (f.width() as f32) <= hi_w + 1.0, "frame {k}: {f:?} width outside {lo_w}..{hi_w}");
                assert!((f.height() as f32) >= lo_h - 1.0 && (f.height() as f32) <= hi_h + 1.0, "frame {k}: {f:?} height outside {lo_h}..{hi_h}");
                let h = hull.inflate(1);
                assert!(f.left >= h.left && f.top >= h.top && f.right <= h.right && f.bottom <= h.bottom, "frame {k}: {f:?} leaves {hull:?}");
                if anchor.to_rect() != home.to_rect() {
                    assert_ne!(*f, anchor.to_rect(), "frame {k} shows the circled window's frame");
                }
            }
            // Sizes only ever move one way, from the card toward its own frame.
            for w in frames.windows(2) {
                let toward = |a: i32, b: i32, goal: f32| ((b - a) as f32) * (goal - a as f32) >= -1.0;
                assert!(toward(w[0].width(), w[1].width(), home.w) && toward(w[0].height(), w[1].height(), home.h), "{:?} -> {:?}", w[0], w[1]);
            }
            assert_eq!(frames.last(), Some(&home.to_rect()));
        }
    }

    /// Shift-click is the one pick that takes the circled window's place.
    #[test]
    fn a_shift_pick_lands_on_the_circled_windows_frame() {
        for (from, home, anchor) in pick_cases() {
            let frames = closing_frames(from, home, anchor, true, stack::Pick::TakePlace);
            assert_eq!(frames.first(), Some(&from.to_rect()));
            assert_eq!(frames.last(), Some(&anchor.to_rect()));
        }
    }

    /// Cards not picked go back to their windows whatever the pick, and the
    /// first frame of a closing is the card as it was last drawn.
    #[test]
    fn unpicked_cards_go_home_and_closing_starts_where_the_card_was() {
        for pick in [stack::Pick::KeepSize, stack::Pick::TakePlace] {
            for (from, home, anchor) in pick_cases() {
                let frames = closing_frames(from, home, anchor, false, pick);
                assert_eq!(frames.first(), Some(&from.to_rect()));
                assert_eq!(frames.last(), Some(&home.to_rect()));
                assert_eq!(closing_frames(from, home, anchor, true, pick).first(), Some(&from.to_rect()));
            }
        }
    }

    #[test]
    fn a_faded_out_card_is_hidden() {
        let p = card(0, 0.0, 0.6);
        assert!(!p.visible);
        assert_eq!(p.opacity, 1);
    }
}
