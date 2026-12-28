//! Tiling by dragging windows, on the real desktop.
//!
//! Drag any window by its title bar as usual. Pause with the pointer on the
//! edge of another window: the other window makes way at once and a blue
//! highlight shows the slot the dragged window would take. Release to take
//! it; move on (or press Esc) and everything goes back. Pause on the middle
//! of a window a little longer to make the two a tab group. Drag a docked
//! window more than a few pixels to take it out; drop it on nothing and it
//! floats again at its own size. Drag the gap between docked windows (or a
//! docked window's border) to resize its neighbours with it.
//!
//! Windows are only ever moved and resized. They are never reparented,
//! hidden, minimized or closed, so quitting StackFan leaves every window
//! where it is, usable.
//!
//! Everything arrives as an `Ev` on the UI thread and is handled in order,
//! never re-entrantly: moving another app's window waits on that app, and
//! while it waits Windows may deliver more events.

// Test access below serves the fixtures, which need the `tiling` feature.
#![cfg_attr(all(test, not(feature = "tiling")), allow(dead_code))]

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MonitorFromWindow};
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, EVENT_OBJECT_DESTROY, EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_FOREGROUND,
    EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART, GA_ROOT, GW_OWNER, GWL_EXSTYLE,
    GWL_STYLE, GetAncestor, GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowThreadProcessId, HTBOTTOMRIGHT,
    HTLEFT, HWND_MESSAGE, HWND_TOP, IsIconic, IsWindow, IsWindowVisible, IsZoomed, KillTimer, MB_ICONINFORMATION, MB_OK,
    MessageBoxW, OBJID_WINDOW, PostMessageW, SMTO_ABORTIFHUNG, SW_RESTORE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER,
    SWP_NOSIZE, SendMessageTimeoutW, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WM_APP, WM_NCHITTEST, WM_TIMER, WS_CAPTION, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_THICKFRAME,
};

use crate::geom::Rect;
use crate::stack::{self, Place};
use crate::tiling_drag::{Change, Dwell, Edge, FreshEntry, Kind, Watchdog, float_origin, grow_to_fit, pull_out_threshold, resized_edge};
use crate::tiling_model::{Layout, ModelError, Placed, Side, Target};
use crate::tiling_overlay::{self as overlay, StripAction};
use crate::tiling_view::{self as view, Panel, TilingView, ViewKey};
use crate::win::{self, wide};
use crate::{log, settings};

/// Posted to the tiling host to handle queued events.
const WM_TILING_WAKE: u32 = WM_APP + 0x50;
/// Posted by the input-hook thread: wparam is a `Cmd`, lparam the point (or key).
pub const WM_TILING_CMD: u32 = WM_APP + 0x51;
const DRAG_TIMER: usize = 1;
/// While a drag tiling stopped following is still under way (see `Settle`).
const SETTLE_TIMER: usize = 2;
const SETTLE_TICK_MS: u32 = 100;
const DRAG_TICK_MS: u32 = 15;
/// No window is made smaller than this by tiling.
const FLOOR: (i32, i32) = (220, 140);
/// How far (px) outside the highlighted slot the pointer may stray and keep the drop armed.
const ZONE_SLOP: i32 = 16;
/// Our own windows, never a drop target.
const OWN_CLASSES: &[&str] = &[overlay::HIGHLIGHT_CLASS, overlay::STRIP_CLASS, "StackFanTilingView", "StackFanTilingHost"];
const SHELL_CLASSES: &[&str] = &["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"];

/// Commands from the input hooks (see hooks.rs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Cmd {
    /// Alt+wheel up over an arranged window: frame the part under the pointer.
    StepIn = 1,
    /// Alt+wheel down: show more; past everything, the overview.
    StepOut = 2,
    /// Ctrl+Alt+Space: the overview of this monitor, or close it.
    Overview = 3,
    /// Ctrl+Alt+Enter: the focused window's group alone, and back.
    Focus = 4,
    /// Ctrl+Alt+Backspace: the framing before the last change.
    Back = 5,
    /// Ctrl+Alt+F: every arranged window on this monitor floats again.
    FloatAll = 6,
    /// A key for the open overview (lparam = virtual key).
    ViewKey = 7,
    /// A press on the desktop between two docked windows (a seam).
    SeamDown = 8,
    SeamMove = 9,
    SeamUp = 10,
    /// Ctrl+Alt+Up / Down: step out / in around the focused window.
    KeyStepOut = 11,
    KeyStepIn = 12,
    /// Ctrl+Alt+R (or the tray menu): cancel whatever tiling has pending and
    /// forget stale drag state, keeping every committed arrangement.
    Refresh = 13,
    /// Left and right pressed together, then a swipe up: the overview of
    /// this monitor, if it isn't open already (never closes it).
    OpenOverview = 14,
}

impl Cmd {
    fn from(v: usize) -> Option<Cmd> {
        use Cmd::*;
        [StepIn, StepOut, Overview, Focus, Back, FloatAll, ViewKey, SeamDown, SeamMove, SeamUp, KeyStepOut, KeyStepIn, Refresh, OpenOverview]
            .into_iter()
            .find(|c| *c as usize == v)
    }
}

// ---------------------------------------------------------------- shared with the hook thread

static HOST: AtomicUsize = AtomicUsize::new(0);
static DRAGGING: AtomicBool = AtomicBool::new(false);
static DRAG_ESCAPED: AtomicBool = AtomicBool::new(false);
static VIEW_OPEN: AtomicBool = AtomicBool::new(false);
static SEAM_DRAG: AtomicBool = AtomicBool::new(false);
/// Arranged windows and their slots, for the hook's quick checks.
static ARRANGED: Mutex<Vec<(isize, Rect)>> = Mutex::new(Vec::new());
/// Seam strips over the desktop, for presses in the gaps.
static SEAMS: Mutex<Vec<Rect>> = Mutex::new(Vec::new());
static LAST_FG: AtomicIsize = AtomicIsize::new(0);

/// Whether this build has tiling at all (the `tiling` cargo feature, on by
/// default). Without it nothing here runs: no
/// host window, WinEvent hooks, timers, shortcuts or tray entries, and
/// `tiling.enabled = true` in settings.txt is kept but ignored.
pub const BUILT: bool = cfg!(feature = "tiling");

pub fn enabled() -> bool {
    BUILT && settings::get().tiling
}

/// True while a window is being moved or resized by its frame.
pub fn dragging() -> bool {
    DRAGGING.load(Ordering::SeqCst)
}

/// Esc during a drag: Windows puts the window back, and so does tiling.
pub fn note_escape() {
    if dragging() {
        DRAG_ESCAPED.store(true, Ordering::SeqCst);
    }
}

pub fn view_open() -> bool {
    VIEW_OPEN.load(Ordering::SeqCst)
}


/// An arranged window covers screen point (x, y).
pub fn arranged_at(x: i32, y: i32) -> bool {
    ARRANGED.lock().map(|a| a.iter().any(|(_, r)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)).unwrap_or(false)
}

/// The focused window is arranged.
pub fn foreground_arranged() -> bool {
    let fg = unsafe { GetForegroundWindow() } as isize;
    ARRANGED.lock().map(|a| a.iter().any(|(h, _)| *h == fg)).unwrap_or(false)
}

pub fn anything_arranged() -> bool {
    ARRANGED.lock().map(|a| !a.is_empty()).unwrap_or(false)
}

/// Ctrl+Alt+R means something to tiling: an arrangement, or a drag, seam
/// drag or overview it thinks is going on (maybe stale). Otherwise the key
/// is left to the focused app.
pub fn refresh_applies() -> bool {
    anything_arranged() || dragging() || SEAM_DRAG.load(Ordering::SeqCst) || view_open()
}

/// A gap between docked windows, over the desktop, at (x, y).
pub fn seam_at(x: i32, y: i32) -> bool {
    SEAMS.lock().map(|s| s.iter().any(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom)).unwrap_or(false)
}

/// Closes the overview if it's open (focus left, or a prompt needs answering).
pub fn dismiss_view() {
    let host = HOST_HWND.get();
    if view_open() && !host.is_null() {
        unsafe { PostMessageW(host, view::WM_TILING_VIEW_DISMISS, 0, 0) };
    }
}

/// Repaints the overview if it's open (its status line changed).
pub fn redraw_view() {
    view::redraw_open();
}

/// From the hook thread.
pub fn post_cmd(cmd: Cmd, lparam: isize) {
    let host = HOST.load(Ordering::SeqCst) as HWND;
    if !host.is_null() {
        unsafe { PostMessageW(host, WM_TILING_CMD, cmd as usize, lparam) };
    }
}

pub fn pack(x: i32, y: i32) -> isize {
    ((x as i16 as u16 as u32) | ((y as i16 as u16 as u32) << 16)) as i32 as isize
}

// ---------------------------------------------------------------- events

#[derive(Clone, Copy, Debug)]
pub enum Ev {
    MoveStart(isize),
    MoveEnd(isize),
    Tick,
    Destroy(isize),
    Minimize(isize),
    Foreground(isize),
    Location(isize),
    Cmd(Cmd, (i32, i32), u32),
    ViewPick(isize),
    ViewDismiss,
}

#[derive(Clone, Debug)]
struct Member {
    pid: u32,
    class: String,
}

#[derive(Clone, Debug)]
struct Arr {
    id: u64,
    layout: Layout,
    members: HashMap<isize, Member>,
    /// Where each member was last put (its frame), and its tab group.
    slots: HashMap<isize, (Rect, u32)>,
    /// Members the user maximized (double-click on the title bar): left alone
    /// until restored, then put back in their slot.
    zoomed: HashSet<isize>,
    /// Framings to go back to (Ctrl+Alt+Backspace).
    back: Vec<Option<Vec<isize>>>,
}

/// Where a release would put the dragged window.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Drop {
    /// Into an existing arrangement.
    InArr(u64, Target),
    /// With a floating window, which becomes an arrangement over its own frame.
    Pair(isize, Target),
}

struct Drag {
    hwnd: isize,
    start_pt: (i32, i32),
    start_frame: Rect,
    /// None until the drag shows whether it's a move or a resize.
    resize: Option<bool>,
    /// The arrangement the window was docked in.
    from: Option<u64>,
    /// Windows' drag threshold (px): the pointer moves this far before the
    /// drag counts, for targets and for leaving an arrangement.
    threshold: i32,
    /// The pointer has moved past the threshold.
    under_way: bool,
    /// It left its arrangement.
    pulled: bool,
    /// The window under the pointer when targeting started is no target
    /// until the pointer has left it.
    entry: FreshEntry<isize>,
    /// Drops the drag if its end event never comes.
    watchdog: Watchdog,
    /// The arrangement as it was, for Esc.
    snapshot: Option<Arr>,
    dwell: Dwell<Drop>,
    /// The armed drop's prediction, if it fits.
    preview: Option<Vec<Placed>>,
    /// Windows moved to make way for the armed drop, and where they were.
    moved: HashMap<isize, Rect>,
    /// The slot the armed drop gives the dragged window. While the pointer
    /// stays in it the drop stays armed: the windows that made way are no
    /// longer under the pointer, but the opening they left is.
    zone: Option<Rect>,
    /// The layout the armed drop makes, exactly as previewed; the release commits it.
    planned: Option<Layout>,
    /// The drop under the pointer can't fit (shown in red), and what would.
    refused: Option<(Drop, Hint)>,
    /// The area a pair grows to, when the target's own frame is too small.
    grown: Option<Rect>,
}

/// A minimum size learned from a window that stayed bigger than asked, per
/// axis (0: nothing learned on that axis), at the DPI it was seen at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Learned {
    w: i32,
    h: i32,
    dpi: u32,
}

/// What would fit instead, when a drop can't.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hint {
    /// Docking on a side of the other axis: true for left/right, false for top/bottom.
    OtherAxis(bool),
    /// Pausing on the middle for tabs.
    Tabs,
    Nothing,
}

/// A docked window whose drag tiling stopped following (Ctrl+Alt+R, or a
/// new drag) while Windows was still moving or sizing it. Nothing touches it
/// while it moves; once Windows lets go of it (its end event, or its move
/// loop over for a while without one) it is settled once: back in its slot
/// if it barely moved, floating at its own size if it was dragged away, its
/// committed slot if it was being resized.
struct Settle {
    hwnd: isize,
    from: Option<u64>,
    pulled: bool,
    resize: bool,
    /// Its committed slot, while it's still a member.
    slot: Option<Rect>,
    watchdog: Watchdog,
}

struct SeamDrag {
    arr: u64,
    seam: u32,
    snapshot: Arr,
}

#[derive(Default)]
struct Engine {
    arrs: Vec<Arr>,
    next_id: u64,
    drag: Option<Drag>,
    seam: Option<SeamDrag>,
    /// Learned minimum frame sizes (a window that refused to get smaller).
    mins: HashMap<isize, Learned>,
    /// Minimum frame sizes windows reported themselves (WM_GETMINMAXINFO),
    /// at the DPI they were asked at. None: the window didn't answer.
    measured: HashMap<isize, (Option<(i32, i32)>, u32)>,
    /// Windows that made way while maximized: they go back maximized.
    was_zoomed: HashSet<isize>,
    /// Windows whose own place was noted when they made way; forgotten
    /// again if the drop doesn't happen.
    noted: Vec<isize>,
    /// Windows that can't be moved (elevated ones while StackFan isn't).
    unmovable: HashSet<isize>,
    view: Option<TilingView>,
    /// The panels the overview shows, for its group ids.
    view_panels: Vec<Panel>,
    /// The last message shown for a refused or failed drop (tests).
    last_feedback: Option<&'static str>,
    /// The window whose move/size end is being handled: its move loop is over
    /// even if Windows hasn't said so yet.
    ending: isize,
    settle: Option<Settle>,
}

thread_local! {
    static ENGINE: RefCell<Engine> = RefCell::new(Engine::default());
    static QUEUE: RefCell<VecDeque<Ev>> = const { RefCell::new(VecDeque::new()) };
    static HINST: Cell<HINSTANCE> = const { Cell::new(null_mut()) };
    static HOST_HWND: Cell<HWND> = const { Cell::new(null_mut()) };
    /// Test fixtures: own windows count, and the pointer, clock and Shift are simulated.
    static TEST: Cell<bool> = const { Cell::new(false) };
    static SIM_PT: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
    static SIM_NOW: Cell<u32> = const { Cell::new(0) };
    static SIM_SHIFT: Cell<bool> = const { Cell::new(false) };
    static SIM_FG: Cell<isize> = const { Cell::new(0) };
    /// The window in a (simulated) move loop.
    static SIM_MOVE_LOOP: Cell<isize> = const { Cell::new(0) };
}

/// Creates the tiling host and listens for window events. UI thread.
pub fn init(hinst: HINSTANCE) {
    if !BUILT {
        return;
    }
    HINST.set(hinst);
    overlay::init(hinst);
    unsafe {
        let class = win::register_class(hinst, "StackFanTilingHost", Some(host_proc), null_mut());
        let host = CreateWindowExW(0, class.as_ptr(), null(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), hinst, null());
        HOST_HWND.set(host);
        if !TEST.get() {
            HOST.store(host as usize, Ordering::SeqCst);
            let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
            SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZESTART, null_mut(), Some(win_event), 0, 0, flags);
            SetWinEventHook(EVENT_OBJECT_DESTROY, EVENT_OBJECT_DESTROY, null_mut(), Some(win_event), 0, 0, flags);
            SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, null_mut(), Some(win_event), 0, 0, flags);
        }
    }
}

#[cfg(test)]
/// Test fixtures call this before `init`: their own windows take part, and
/// the pointer, clock and Shift key come from `sim_*`.
pub fn set_test_mode() {
    TEST.set(true);
}

#[cfg(test)]
pub fn sim_pointer(pt: (i32, i32), now: u32) {
    SIM_PT.set(pt);
    SIM_NOW.set(now);
}

#[cfg(test)]
pub fn sim_foreground(h: isize) {
    SIM_FG.set(h);
}

/// The focused window (simulated in fixtures: a hidden desktop has no focus to give).
fn foreground() -> isize {
    if TEST.get() { SIM_FG.get() } else { (unsafe { GetForegroundWindow() }) as isize }
}

#[cfg(test)]
/// Test fixtures: the window whose move loop is running (0: none).
pub fn sim_move_loop(h: isize) {
    SIM_MOVE_LOOP.set(h);
}

/// Windows is moving or sizing `h` in its move loop right now (its thread
/// says so). A window in that loop belongs to the user's drag.
fn in_move_loop(h: isize) -> bool {
    if TEST.get() {
        return SIM_MOVE_LOOP.get() == h;
    }
    use windows_sys::Win32::UI::WindowsAndMessaging::{GUI_INMOVESIZE, GUITHREADINFO, GetGUIThreadInfo};
    let thread = unsafe { GetWindowThreadProcessId(h as HWND, null_mut()) };
    if thread == 0 {
        return false;
    }
    let mut gi: GUITHREADINFO = unsafe { zeroed() };
    gi.cbSize = size_of::<GUITHREADINFO>() as u32;
    let ok = unsafe { GetGUIThreadInfo(thread, &mut gi) } != 0;
    ok && gi.flags & GUI_INMOVESIZE != 0
}

/// Windows' drag threshold in px.
fn drag_threshold() -> i32 {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXDRAG, SM_CYDRAG};
    if TEST.get() {
        return pull_out_threshold(4, 4);
    }
    pull_out_threshold(unsafe { GetSystemMetrics(SM_CXDRAG) }, unsafe { GetSystemMetrics(SM_CYDRAG) })
}

/// "Show window contents while dragging" is off: Windows drags an outline
/// and moves the window itself only on release.
fn outline_drag() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETDRAGFULLWINDOWS, SystemParametersInfoW};
    if TEST.get() {
        return false;
    }
    let mut full: i32 = 1;
    unsafe { SystemParametersInfoW(SPI_GETDRAGFULLWINDOWS, 0, &mut full as *mut i32 as *mut _, 0) };
    full == 0
}

#[cfg(test)]
pub fn sim_shift(down: bool) {
    SIM_SHIFT.set(down);
}

fn now() -> u32 {
    if TEST.get() { SIM_NOW.get() } else { unsafe { GetTickCount() } }
}

fn cursor() -> (i32, i32) {
    if TEST.get() {
        return SIM_PT.get();
    }
    let mut p = POINT { x: 0, y: 0 };
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) };
    (p.x, p.y)
}

fn shift_down() -> bool {
    if TEST.get() { SIM_SHIFT.get() } else { (unsafe { GetAsyncKeyState(VK_SHIFT as i32) } as u16 & 0x8000) != 0 }
}

unsafe extern "system" fn win_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != OBJID_WINDOW || id_child != 0 || hwnd.is_null() {
        return;
    }
    on_win_event(event, hwnd as isize);
}

/// A window event, as the WinEvent hook delivers it (tests call this too).
pub fn on_win_event(event: u32, hwnd: isize) {
    if !BUILT {
        return;
    }
    let ev = match event {
        EVENT_SYSTEM_MOVESIZESTART if enabled() => Ev::MoveStart(hwnd),
        EVENT_SYSTEM_MOVESIZEEND => Ev::MoveEnd(hwnd),
        EVENT_OBJECT_DESTROY => Ev::Destroy(hwnd),
        EVENT_SYSTEM_MINIMIZESTART => Ev::Minimize(hwnd),
        EVENT_SYSTEM_FOREGROUND => {
            LAST_FG.store(hwnd, Ordering::SeqCst);
            Ev::Foreground(hwnd)
        }
        EVENT_OBJECT_LOCATIONCHANGE => {
            // Very frequent: only arranged windows matter.
            if !ARRANGED.lock().map(|a| a.iter().any(|(h, _)| *h == hwnd)).unwrap_or(false) {
                return;
            }
            Ev::Location(hwnd)
        }
        _ => return,
    };
    push(ev);
}

/// Queues an event and handles everything queued, unless already handling.
pub fn push(ev: Ev) {
    if !BUILT {
        return;
    }
    QUEUE.with_borrow_mut(|q| q.push_back(ev));
    pump();
}

/// Asks for a pump from the message loop (the tab strips use this).
pub fn wake() {
    let host = HOST_HWND.get();
    if !host.is_null() {
        unsafe { PostMessageW(host, WM_TILING_WAKE, 0, 0) };
    }
}

pub fn pump() {
    if !BUILT {
        return;
    }
    ENGINE.with(|cell| {
        loop {
            let Ok(mut e) = cell.try_borrow_mut() else { return };
            for a in overlay::take_actions() {
                e.on_strip(a);
            }
            let Some(ev) = QUEUE.with_borrow_mut(|q| q.pop_front()) else { return };
            e.handle(ev);
        }
    })
}

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wparam == DRAG_TIMER || wparam == SETTLE_TIMER => push(Ev::Tick),
        WM_TILING_WAKE => pump(),
        WM_TILING_CMD => {
            if let Some(cmd) = Cmd::from(wparam) {
                let pt = win::point_from_lparam(lparam);
                push(Ev::Cmd(cmd, if cmd == Cmd::ViewKey { cursor() } else { pt }, lparam as u32));
            }
        }
        view::WM_TILING_VIEW_PICK => push(Ev::ViewPick(wparam as isize)),
        view::WM_TILING_VIEW_DISMISS => push(Ev::ViewDismiss),
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    0
}

// ---------------------------------------------------------------- windows

fn pid_of(h: isize) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h as HWND, &mut pid) };
    pid
}

fn frame(h: isize) -> Option<Rect> {
    win::frame_bounds(h as HWND)
}

fn is_own_class(h: isize) -> bool {
    OWN_CLASSES.contains(&win::class_name(h as HWND).as_str())
}

/// A window tiling may move: a normal, resizable app window that is shown on
/// this desktop.
fn eligible(h: isize) -> bool {
    let hwnd = h as HWND;
    unsafe {
        if IsWindow(hwnd) == 0 || IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 || win::is_cloaked(hwnd) {
            return false;
        }
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        if style & WS_THICKFRAME == 0 || style & WS_CAPTION != WS_CAPTION {
            return false;
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if ex & WS_EX_NOACTIVATE != 0 {
            return false;
        }
        if ex & WS_EX_APPWINDOW == 0 && (ex & WS_EX_TOOLWINDOW != 0 || !GetWindow(hwnd, GW_OWNER).is_null()) {
            return false;
        }
    }
    if !TEST.get() && pid_of(h) == unsafe { GetCurrentProcessId() } {
        return false;
    }
    let class = win::class_name(hwnd);
    if SHELL_CLASSES.contains(&class.as_str()) || OWN_CLASSES.contains(&class.as_str()) || win::title(hwnd).is_empty() {
        return false;
    }
    frame(h).is_some_and(|r| !r.is_empty())
}

/// The top-level window shown at `pt`, not counting `skip` and StackFan's
/// own overlays. None when that window can't take part (the desktop, the
/// taskbar, a dialog...), since it covers whatever is beneath it.
fn window_beneath(pt: (i32, i32), skip: isize) -> Option<isize> {
    for h in stack::windows_in_z_order() {
        let h = h as isize;
        if h == skip || is_own_class(h) {
            continue;
        }
        let hwnd = h as HWND;
        if unsafe { IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 } || win::is_cloaked(hwnd) {
            continue;
        }
        let Some(r) = frame(h) else { continue };
        if pt.0 >= r.left && pt.0 < r.right && pt.1 >= r.top && pt.1 < r.bottom {
            return eligible(h).then_some(h);
        }
    }
    None
}

fn monitor_of_point(pt: (i32, i32)) -> (Rect, Rect) {
    unsafe {
        let m = MonitorFromPoint(POINT { x: pt.0, y: pt.1 }, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(m, &mut mi);
        (Rect::from(mi.rcMonitor), Rect::from(mi.rcWork))
    }
}

fn work_area_of(h: isize) -> Rect {
    unsafe {
        let m = MonitorFromWindow(h as HWND, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(m, &mut mi);
        Rect::from(mi.rcWork)
    }
}

/// The pointer is on a monitor's outer edge, where Windows' own Snap acts.
fn at_screen_edge(pt: (i32, i32)) -> bool {
    let (mon, _) = monitor_of_point(pt);
    pt.0 <= mon.left || pt.0 >= mon.right - 1 || pt.1 <= mon.top || pt.1 >= mon.bottom - 1
}

/// Within the outer band along the work area's edge (where an arrangement's
/// outer edge docks), but not on the very screen edge (Windows Snap's).
fn in_edge_band(pt: (i32, i32)) -> bool {
    let (_, work) = monitor_of_point(pt);
    let band = crate::tiling_model::OUTER_BAND;
    contains(&work, pt)
        && (pt.0 < work.left + band || pt.0 >= work.right - band || pt.1 < work.top + band || pt.1 >= work.bottom - band)
}

/// `h` covers its monitor's whole work area (maximized, or sized to it):
/// there is nowhere beside it to move to.
fn fills_work_area(h: isize) -> bool {
    let Some(f) = frame(h) else { return false };
    let work = work_area_of(h);
    let slop = 2;
    f.left <= work.left + slop && f.top <= work.top + slop && f.right >= work.right - slop && f.bottom >= work.bottom - slop
}

/// Where the cursor is on a window: a resize border or not.
fn on_resize_border(h: isize, pt: (i32, i32)) -> Option<bool> {
    let mut hit: usize = 0;
    let ok = unsafe {
        SendMessageTimeoutW(h as HWND, WM_NCHITTEST, 0, pack(pt.0, pt.1), SMTO_ABORTIFHUNG, 60, &mut hit)
    };
    if ok == 0 {
        return None;
    }
    let hit = hit as u32;
    Some((HTLEFT..=HTBOTTOMRIGHT).contains(&hit))
}

fn put(h: isize, r: Rect) -> bool {
    stack::put(h as HWND, Place { frame: r, maximized: false })
}

/// Gives a window the focus. StackFan isn't the foreground app when a hook
/// fires, so it first sends a harmless key, which Windows counts as input
/// from StackFan and lets it pass the focus on.
fn focus_window(h: isize) {
    let hwnd = h as HWND;
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        SetWindowPos(hwnd, HWND_TOP, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
        if !TEST.get() {
            crate::corner::send_keys(&[crate::corner::key(0xE8, false), crate::corner::key(0xE8, true)]);
        }
        if SetForegroundWindow(hwnd) == 0 {
            log!("tiling: Windows kept the focus from \"{}\"", win::title(hwnd));
        }
    }
}

fn gap() -> i32 {
    settings::get().tiling_gap
}

// ---------------------------------------------------------------- engine

impl Engine {
    fn arr_index(&self, id: u64) -> Option<usize> {
        self.arrs.iter().position(|a| a.id == id)
    }

    fn arr_of(&self, h: isize) -> Option<usize> {
        self.arrs.iter().position(|a| a.members.contains_key(&h))
    }

    /// A window's minimum frame size as far as tiling knows: what it says
    /// itself, what it was seen refusing, and tiling's own floor.
    fn min_of(&self, h: isize) -> (i32, i32) {
        let dpi = dpi_of(h);
        let (mut w, mut hh) = FLOOR;
        if let Some((Some((mw, mh)), at)) = self.measured.get(&h)
            && *at == dpi
        {
            (w, hh) = (w.max(*mw), hh.max(*mh));
        }
        if let Some(l) = self.mins.get(&h).filter(|l| l.dpi == dpi) {
            (w, hh) = (w.max(l.w), hh.max(l.h));
        }
        (w, hh)
    }

    /// Asks `h` for its minimum size unless it already answered at its
    /// current DPI. Called once per window per drag stage, never per tick.
    fn measure(&mut self, h: isize) {
        let dpi = dpi_of(h);
        if self.measured.get(&h).is_some_and(|(_, at)| *at == dpi) {
            return;
        }
        let m = ask_min(h);
        log!("tiling: \"{}\" says its minimum is {m:?} at {dpi} dpi", win::title(h as HWND));
        self.measured.insert(h, (m, dpi));
    }

    /// Minimum sizes as the model wants them: a tab group's windows also
    /// need room for the strip. Owns its data, so the layout can be changed
    /// while it's in use.
    fn min_fn(&self, strip_groups: &HashSet<isize>) -> impl Fn(isize) -> (i32, i32) + 'static {
        let s = strip_groups.clone();
        let mut ids: Vec<isize> = self.mins.keys().chain(self.measured.keys()).copied().collect();
        ids.extend(self.drag.as_ref().map(|d| d.hwnd));
        let mins: HashMap<isize, (i32, i32)> = ids.into_iter().map(|h| (h, self.min_of(h))).collect();
        move |h| {
            let (w, hh) = mins.get(&h).copied().unwrap_or(FLOOR);
            (w, if s.contains(&h) { hh + strip_for(h) } else { hh })
        }
    }

    /// Members of tab groups with more than one window (they lose a strip's height).
    fn tabbed(layout: &Layout) -> HashSet<isize> {
        layout
            .ids()
            .into_iter()
            .filter(|&h| layout.leaf_of(h).is_some_and(|g| layout.group_members(g).len() > 1))
            .collect()
    }

    fn handle(&mut self, ev: Ev) {
        match ev {
            Ev::MoveStart(h) => self.drag_start(h),
            Ev::Tick => {
                self.drag_update();
                self.settle_tick();
            }
            Ev::MoveEnd(h) => self.drag_end(h),
            Ev::Destroy(h) => self.forget(h, "closed"),
            Ev::Minimize(h) => self.forget(h, "minimized"),
            Ev::Foreground(h) => self.on_foreground(h),
            Ev::Location(h) => self.on_location(h),
            Ev::Cmd(c, pt, extra) => self.on_cmd(c, pt, extra),
            Ev::ViewPick(h) => {
                self.close_view();
                // The window may have closed or left this desktop since.
                if eligible(h) || unsafe { IsIconic(h as HWND) } != 0 && unsafe { IsWindow(h as HWND) } != 0 {
                    if let Some(i) = self.arr_of(h) {
                        self.arrs[i].layout.activate(h);
                        self.relayout(i, None, Vec::new());
                    }
                    focus_window(h);
                } else {
                    log!("tiling: picked window is gone");
                }
            }
            Ev::ViewDismiss => self.close_view(),
        }
    }

    // ------------------------------------------------------------ dragging

    fn drag_start(&mut self, h: isize) {
        let h = unsafe { GetAncestor(h as HWND, GA_ROOT) } as isize;
        if self.view.is_some() {
            return;
        }
        // A new native drag always wins: one still tracked is stale (its end
        // never came), and is dropped without committing anything.
        if self.drag.is_some() {
            self.abandon_drag("a new drag started");
        }
        if let Some(s) = self.settle.take() {
            unsafe { KillTimer(HOST_HWND.get(), SETTLE_TIMER) };
            if s.hwnd == h {
                // Grabbed again before its end came: this drag takes over,
                // and nothing moves it now.
                if s.pulled {
                    stack::forget_place(h as HWND);
                }
            } else {
                // Only one move loop runs at a time: the other one is over.
                self.settle_now(s, None);
            }
        }
        let member = self.arr_of(h);
        if member.is_none() && !eligible(h) {
            return;
        }
        let Some(start_frame) = frame(h) else { return };
        let pt = cursor();
        // A resize border starts a resize; the title bar (or an app's own
        // drag area) a move. A maximized window being dragged off is a move.
        let resize = if unsafe { IsZoomed(h as HWND) } != 0 { Some(false) } else { on_resize_border(h, pt).map(|r| r) };
        let resize = match resize {
            Some(true) => Some(true),
            _ => None,
        };
        let from = member.map(|i| self.arrs[i].id);
        let snapshot = member.map(|i| self.arrs[i].clone());
        if resize != Some(true) {
            self.measure(h);
        }
        if outline_drag() {
            log!("tiling: Windows drags an outline here; the window follows on release");
        }
        self.drag = Some(Drag {
            hwnd: h,
            start_pt: pt,
            start_frame,
            resize,
            from,
            threshold: drag_threshold(),
            under_way: false,
            pulled: false,
            entry: FreshEntry::default(),
            watchdog: Watchdog::default(),
            snapshot,
            dwell: Dwell::new(),
            preview: None,
            moved: HashMap::new(),
            zone: None,
            planned: None,
            refused: None,
            grown: None,
        });
        DRAGGING.store(true, Ordering::SeqCst);
        DRAG_ESCAPED.store(false, Ordering::SeqCst);
        unsafe { SetTimer(HOST_HWND.get(), DRAG_TIMER, DRAG_TICK_MS, None) };
    }

    fn drag_update(&mut self) {
        self.drag_step(true);
    }

    /// One look at the drag. Everything here follows the pointer, never the
    /// window: with outline dragging the window doesn't move until release.
    /// `live` false is the last look at the release: it can still disarm,
    /// but never arm what wasn't already shown.
    fn drag_step(&mut self, live: bool) {
        let Some(d) = self.drag.as_mut() else { return };
        let h = d.hwnd;
        if live && d.watchdog.update(in_move_loop(h), now()) {
            return self.abandon_drag("its move loop ended without an end event");
        }
        let Some(now_frame) = frame(h) else { return };
        let pt = cursor();
        if d.resize.is_none() {
            let size_changed = (now_frame.width() - d.start_frame.width()).abs() > 2
                || (now_frame.height() - d.start_frame.height()).abs() > 2;
            let moved = (pt.0 - d.start_pt.0).abs() > 2 || (pt.1 - d.start_pt.1).abs() > 2;
            // Moving a window keeps its size; Windows only changes it when
            // dragging a maximized or snapped window off, and the pointer moves then.
            if size_changed && !moved {
                d.resize = Some(true);
            } else if moved {
                d.resize = Some(false);
            }
        }
        match d.resize {
            Some(true) => return self.resize_update(now_frame),
            None => return,
            Some(false) => {}
        }
        if !d.under_way {
            if (pt.0 - d.start_pt.0).abs().max((pt.1 - d.start_pt.1).abs()) < d.threshold {
                return;
            }
            d.under_way = true;
        }
        if d.from.is_some() && !d.pulled {
            self.pull_out();
        }
        // What lies under the grab point once the drag is under way (after a
        // docked window left, the neighbour that filled its slot) is the
        // window that needs a fresh entry.
        let d = self.drag.as_mut().unwrap();
        if !d.entry.is_seeded() {
            let start = d.start_pt;
            let first = window_beneath(start, h);
            let fills = first.is_some_and(fills_work_area);
            self.drag.as_mut().unwrap().entry.seed(first.as_ref(), in_edge_band(start), fills);
        }
        let escaped = DRAG_ESCAPED.load(Ordering::SeqCst);
        // The window under the pointer, by where it is: Shift or the screen
        // edge hold targets back, but leaving a window still counts.
        let under = window_beneath(pt, h);
        let d = self.drag.as_mut().unwrap();
        let fresh = d.entry.allows(under.as_ref(), in_edge_band(pt));
        let d = self.drag.as_ref().unwrap();
        let in_zone = d.zone.is_some_and(|z| contains(&z.inflate(ZONE_SLOP), pt));
        let target = if escaped || shift_down() || at_screen_edge(pt) || !fresh {
            None
        } else if in_zone {
            d.dwell.armed().map(|t| (*t, if matches!(t, Drop::InArr(_, Target::Group { .. }) | Drop::Pair(_, Target::Group { .. })) { Kind::Center } else { Kind::Edge }))
        } else {
            under.and_then(|w| self.drop_at(pt, w))
        };
        let d = self.drag.as_mut().unwrap();
        let change = d.dwell.update(target, pt, now());
        // A refused target's red mark goes once the pointer leaves it.
        if d.refused.is_some_and(|(r, _)| target.is_none_or(|(t, _)| t != r)) {
            d.refused = None;
            overlay::hide_highlight();
        }
        match change {
            Change::Arm if live => self.arm(),
            Change::Disarm => self.disarm(),
            Change::Arm | Change::None => {}
        }
    }

    /// The drop target at `pt` on window `under` (the one beneath the dragged window).
    fn drop_at(&self, pt: (i32, i32), under: isize) -> Option<(Drop, Kind)> {
        let kind = |t: &Target| if matches!(t, Target::Group { .. }) { Kind::Center } else { Kind::Edge };
        if let Some(i) = self.arr_of(under) {
            let a = &self.arrs[i];
            let tabbed = Self::tabbed(&a.layout);
            let min = self.min_fn(&tabbed);
            let t = a.layout.hit(pt.0, pt.1, &min, gap())?;
            return Some((Drop::InArr(a.id, t), kind(&t)));
        }
        let pair = Layout::new(pair_area(under), under);
        let t = match pair.hit(pt.0, pt.1, &|h| self.min_of(h), gap())? {
            Target::Outer { side } => Target::Dock { target: under, side },
            t => t,
        };
        Some((Drop::Pair(under, t), kind(&t)))
    }

    /// The layout a drop would make (not yet applied).
    fn layout_for(&self, drop: Drop, incoming: isize) -> Result<Layout, ModelError> {
        match drop {
            Drop::InArr(id, t) => {
                let a = &self.arrs[self.arr_index(id).ok_or(ModelError::NotFound)?];
                let mut l = a.layout.clone();
                l.apply(incoming, t)?;
                Ok(l)
            }
            Drop::Pair(target, t) => {
                let area = self.pair_area_for(target, incoming, t).ok_or(ModelError::TooSmall)?;
                let mut l = Layout::new(area, target);
                l.apply(incoming, t)?;
                Ok(l)
            }
        }
    }

    /// The target's area before it made way for anything in this drag
    /// (it may already have moved for an earlier try).
    fn pair_base(&self, target: isize) -> Rect {
        let moved = self.drag.as_ref().and_then(|d| d.moved.get(&target).copied());
        match moved {
            Some(_) if self.was_zoomed.contains(&target) => work_area_of(target),
            Some(r) => pair_area_from(target, r),
            None => pair_area(target),
        }
    }

    /// The area a pair shares: the target's own frame when both windows fit
    /// in it, else the smallest growth of it within the work area that fits
    /// them, toward the side the dragged window docks. None if even the work
    /// area can't hold them.
    fn pair_area_for(&self, target: isize, incoming: isize, t: Target) -> Option<Rect> {
        let base = self.pair_base(target);
        let work = work_area_of(target);
        let g = gap();
        let (tw, th) = self.min_of(target);
        let (iw, ih) = self.min_of(incoming);
        let (need, toward) = match t {
            Target::Dock { side, .. } | Target::Outer { side } => match side {
                Side::Left => ((tw + g + iw, th.max(ih)), (-1, 0)),
                Side::Right => ((tw + g + iw, th.max(ih)), (1, 0)),
                Side::Top => ((tw.max(iw), th + g + ih), (0, -1)),
                Side::Bottom => ((tw.max(iw), th + g + ih), (0, 1)),
            },
            Target::Group { .. } => ((tw.max(iw), th.max(ih) + strip_for(target)), (0, 0)),
        };
        let tuple = |r: Rect| (r.left, r.top, r.right, r.bottom);
        let (l, t2, r, b) = grow_to_fit(tuple(base), tuple(work), need, toward)?;
        Some(Rect { left: l, top: t2, right: r, bottom: b })
    }

    /// The pointer rested on a target: the windows there make way now, and
    /// the slot the dragged window would get lights up.
    fn arm(&mut self) {
        let Some(d) = self.drag.as_ref() else { return };
        let (h, Some(drop)) = (d.hwnd, d.dwell.armed().copied()) else { return };
        // Both sides' minimums, from the windows themselves, before any promise.
        self.measure(h);
        match drop {
            Drop::Pair(target, _) => self.measure(target),
            Drop::InArr(id, _) => {
                let ids: Vec<isize> = self.arr_index(id).map(|i| self.arrs[i].layout.ids()).unwrap_or_default();
                for w in ids {
                    self.measure(w);
                }
            }
        }
        // Twice at most: a window that refuses to make way as far as asked
        // teaches its minimum size, and the prediction is made again with it.
        for _ in 0..2 {
            match self.try_arm() {
                Some(true) => return,
                Some(false) => continue,
                None => break,
            }
        }
        // It can't fit: say so, in red; releasing here is an ordinary drop.
        self.disarm();
        self.refuse(drop, h);
    }

    /// Shows that `drop` can't fit (once per target: arming happens once
    /// per pause) and what would.
    fn refuse(&mut self, drop: Drop, h: isize) {
        let hint = self.hint(drop, h);
        let t = match drop {
            Drop::Pair(_, t) | Drop::InArr(_, t) => t,
        };
        let mark = match (drop, t) {
            (Drop::InArr(id, _), Target::Outer { .. }) => self.arr_index(id).map(|i| self.arrs[i].layout.area()),
            (Drop::InArr(id, _), Target::Dock { target, .. } | Target::Group { target }) => {
                self.arr_index(id).and_then(|i| self.arrs[i].slots.get(&target).map(|s| s.0))
            }
            (Drop::Pair(w, _), _) => frame(w),
        };
        if let Some(r) = mark {
            overlay::show_refused(r);
        }
        let side_by_side = matches!(t, Target::Dock { side: Side::Left | Side::Right, .. } | Target::Outer { side: Side::Left | Side::Right });
        let text = match (t, hint) {
            (Target::Group { .. }, Hint::OtherAxis(true)) => "Too big for tabs here: try a left or right edge",
            (Target::Group { .. }, Hint::OtherAxis(false)) => "Too big for tabs here: try a top or bottom edge",
            (Target::Group { .. }, _) => "Too big for tabs here",
            (_, Hint::OtherAxis(true)) => "Too small one above the other: try a left or right edge",
            (_, Hint::OtherAxis(false)) => "Too small side by side: try a top or bottom edge",
            (_, Hint::Tabs) if side_by_side => "Too small side by side: pause in the middle for tabs",
            (_, Hint::Tabs) => "Too small one above the other: pause in the middle for tabs",
            _ => "Too small to dock here",
        };
        self.feedback(text, cursor());
        if let Some(d) = self.drag.as_mut() {
            d.refused = Some((drop, hint));
        }
    }

    /// A short note by the pointer (and the log).
    fn feedback(&mut self, text: &'static str, pt: (i32, i32)) {
        log!("tiling: {text}");
        self.last_feedback = Some(text);
        if !TEST.get() {
            crate::osd::show(text, false, pt.0, pt.1);
        }
    }

    /// What would fit instead of `drop`: the other axis first, then tabs.
    fn hint(&self, drop: Drop, h: isize) -> Hint {
        let fits = |t: Target| -> bool {
            let d = match drop {
                Drop::Pair(w, _) => Drop::Pair(w, t),
                Drop::InArr(id, _) => Drop::InArr(id, t),
            };
            self.layout_for(d, h).is_ok_and(|l| {
                let tabbed = Self::tabbed(&l);
                l.place_view(&self.min_fn(&tabbed), gap()).is_ok()
            })
        };
        let (target, side) = match drop {
            Drop::Pair(w, Target::Dock { side, .. }) | Drop::InArr(_, Target::Dock { target: w, side }) => (Some(w), Some(side)),
            Drop::Pair(w, _) => (Some(w), None),
            Drop::InArr(_, Target::Group { target }) => (Some(target), None),
            Drop::InArr(_, Target::Outer { side }) => (None, Some(side)),
        };
        let other = |horizontal: bool| -> bool {
            let sides = if horizontal { [Side::Left, Side::Right] } else { [Side::Top, Side::Bottom] };
            sides.into_iter().any(|s| match target {
                Some(w) => fits(Target::Dock { target: w, side: s }),
                None => fits(Target::Outer { side: s }),
            })
        };
        match side {
            Some(Side::Left | Side::Right) if other(false) => Hint::OtherAxis(false),
            Some(Side::Top | Side::Bottom) if other(true) => Hint::OtherAxis(true),
            None if other(true) => Hint::OtherAxis(true),
            None if other(false) => Hint::OtherAxis(false),
            _ => match target {
                Some(w) if side.is_some() && fits(Target::Group { target: w }) => Hint::Tabs,
                _ => Hint::Nothing,
            },
        }
    }

    /// Some(true) armed; Some(false) a window refused its slot (try again);
    /// None it doesn't fit.
    fn try_arm(&mut self) -> Option<bool> {
        let d = self.drag.as_ref()?;
        let (h, drop) = (d.hwnd, d.dwell.armed().copied()?);
        let planned = self.layout_for(drop, h);
        let placed = planned.as_ref().map_err(|e| *e).and_then(|l| {
            let tabbed = Self::tabbed(l);
            l.place_view(&self.min_fn(&tabbed), gap()).map(|p| (p, tabbed))
        });
        let (placed, tabbed) = match placed {
            Ok(p) => p,
            Err(e) => {
                log!("tiling: {drop:?} doesn't fit ({e:?})");
                return None;
            }
        };
        let live = settings::get().tiling_live;
        let mut moved = std::mem::take(&mut self.drag.as_mut().unwrap().moved);
        let mut incoming = None;
        let mut refused = false;
        for p in &placed {
            let r = member_rect(p, tabbed.contains(&p.id));
            if p.id == h {
                incoming = Some(r);
                continue;
            }
            if !p.visible || !live {
                continue;
            }
            if !moved.contains_key(&p.id) {
                let Some(f) = frame(p.id) else { continue };
                moved.insert(p.id, f);
                if unsafe { IsZoomed(p.id as HWND) } != 0 {
                    self.was_zoomed.insert(p.id);
                }
                if stack::remembered_place(p.id as HWND).is_none() {
                    stack::remember_place(p.id as HWND);
                    self.noted.push(p.id);
                }
            }
            put(p.id, r);
            refused |= self.learn_min(p.id, r);
        }
        // Windows that made way for an earlier target but not this one go back.
        let keep: HashSet<isize> = placed.iter().filter(|p| p.visible && p.id != h).map(|p| p.id).collect();
        let gone: Vec<(isize, Rect)> = moved.iter().filter(|(w, _)| !keep.contains(w)).map(|(w, r)| (*w, *r)).collect();
        for (w, r) in gone {
            moved.remove(&w);
            self.put_back(w, r);
        }
        self.drag.as_mut().unwrap().moved = moved;
        if refused {
            return Some(false);
        }
        let grown = match (drop, &planned) {
            (Drop::Pair(target, _), Ok(l)) => Some(l.area()).filter(|a| *a != self.pair_base(target)),
            _ => None,
        };
        let d = self.drag.as_mut().unwrap();
        d.preview = Some(placed);
        d.zone = incoming;
        d.refused = None;
        d.grown = grown;
        d.planned = planned.ok();
        if let Some(r) = incoming {
            overlay::show_highlight(r);
        }
        if let Some(a) = grown {
            overlay::show_area(a);
            log!("tiling: the pair grows to {a:?} to fit");
        }
        log!("tiling: armed {drop:?}");
        Some(true)
    }

    /// After putting `w` in `want`: on each axis where it stayed bigger,
    /// note that axis's minimum. The other axis learns nothing.
    fn learn_min(&mut self, w: isize, want: Rect) -> bool {
        let Some(f) = frame(w) else { return false };
        let (wide, tall) = (f.width() > want.width() + 1, f.height() > want.height() + 1);
        if !wide && !tall {
            return false;
        }
        let dpi = dpi_of(w);
        let mut l = self.mins.get(&w).copied().filter(|l| l.dpi == dpi).unwrap_or(Learned { dpi, ..Default::default() });
        if wide {
            l.w = l.w.max(f.width());
        }
        if tall {
            l.h = l.h.max(f.height());
        }
        log!("tiling: \"{}\" won't go below {}x{} (0: not seen)", win::title(w as HWND), l.w, l.h);
        self.mins.insert(w, l);
        true
    }

    /// Puts back what made way and hides the highlight.
    fn disarm(&mut self) {
        overlay::hide_highlight();
        let Some(d) = self.drag.as_mut() else { return };
        d.preview = None;
        d.zone = None;
        d.planned = None;
        d.grown = None;
        for (w, r) in std::mem::take(&mut d.moved) {
            self.put_back(w, r);
        }
        self.forget_noted();
    }

    /// Puts a window back where it was before making way, maximized again if it was.
    fn put_back(&mut self, w: isize, r: Rect) {
        put(w, r);
        if self.was_zoomed.remove(&w) {
            unsafe { ShowWindow(w as HWND, windows_sys::Win32::UI::WindowsAndMessaging::SW_MAXIMIZE) };
        }
    }

    /// Own places noted for a drop that didn't happen are forgotten.
    fn forget_noted(&mut self) {
        for w in std::mem::take(&mut self.noted) {
            if self.arr_of(w).is_none() {
                stack::forget_place(w as HWND);
            }
        }
    }

    /// A docked window was dragged far enough to leave: its neighbours close
    /// the gap at once.
    fn pull_out(&mut self) {
        let Some(d) = self.drag.as_mut() else { return };
        d.pulled = true;
        let (h, from) = (d.hwnd, d.from);
        let Some(i) = from.and_then(|id| self.arr_index(id)) else { return };
        self.leave(i, h);
    }

    /// `h` leaves arrangement `i`; the rest close the gap.
    fn leave(&mut self, i: usize, h: isize) {
        let a = &mut self.arrs[i];
        a.layout.remove(h);
        a.members.remove(&h);
        a.slots.remove(&h);
        a.zoomed.remove(&h);
        log!("tiling: \"{}\" pulled out", win::title(h as HWND));
        if a.members.is_empty() {
            self.arrs.remove(i);
            self.publish();
        } else {
            self.relayout(i, None, Vec::new());
        }
    }

    fn drag_end(&mut self, h: isize) {
        let h = unsafe { GetAncestor(h as HWND, GA_ROOT) } as isize;
        // An end for a drag no longer tracked (refreshed, superseded or
        // stale) commits nothing. If it is the end of a window left to the
        // user mid-drag, that window is settled now that Windows let go.
        if self.drag.as_ref().is_none_or(|d| d.hwnd != h) {
            if self.settle.as_ref().is_some_and(|s| s.hwnd == h) {
                let s = self.settle.take().unwrap();
                unsafe { KillTimer(HOST_HWND.get(), SETTLE_TIMER) };
                self.ending = h;
                self.settle_now(s, Some(cursor()));
                self.ending = 0;
            }
            return;
        }
        self.ending = h;
        self.finish_drag(h);
        self.ending = 0;
    }

    fn finish_drag(&mut self, h: isize) {
        unsafe { KillTimer(HOST_HWND.get(), DRAG_TIMER) };
        DRAGGING.store(false, Ordering::SeqCst);
        let escaped = DRAG_ESCAPED.swap(false, Ordering::SeqCst);
        // The last stretch of the drag, in case it ended between ticks. Only
        // a preview already on screen can be committed.
        if !escaped {
            self.drag_step(false);
        }
        let d = self.drag.take().unwrap();
        overlay::hide_highlight();
        if d.resize == Some(true) {
            return self.resize_end(d, escaped);
        }
        let pt = cursor();
        let armed = d.dwell.armed().copied().filter(|_| d.preview.is_some());
        let mut d = d;
        if escaped || armed.is_none() || shift_down() {
            for (w, r) in std::mem::take(&mut d.moved) {
                self.put_back(w, r);
            }
        }
        if escaped {
            // Windows put the dragged window back; the arrangement it left comes back too.
            if let Some(snap) = d.snapshot.filter(|_| d.pulled) {
                self.restore_snapshot(snap);
            }
            self.forget_noted();
            self.was_zoomed.clear();
            log!("tiling: drag cancelled");
            return;
        }
        if let (Some(drop), Some(planned)) = (armed.filter(|_| !shift_down()), d.planned.take()) {
            // If it can't be done after all, the dragged window stays where it was dropped.
            let dropped = frame(h).unwrap_or(d.start_frame);
            let frames = std::iter::once((h, dropped)).chain(d.moved.iter().map(|(w, r)| (*w, *r))).collect();
            if self.commit(drop, planned, h, d.start_frame, frames) {
                self.noted.clear();
                self.was_zoomed.clear();
                return;
            }
            self.feedback("Couldn't dock: a window wouldn't shrink enough; all put back", pt);
        } else if d.refused.is_some() && !shift_down() {
            // Released on a target that can't fit: an ordinary drop, said once more.
            self.feedback("Not docked: too small there", pt);
        }
        match (d.from, d.pulled) {
            // Released close to where it was: it stays docked.
            (Some(id), false) => {
                if let Some(i) = self.arr_index(id) {
                    self.relayout(i, None, Vec::new());
                }
            }
            (Some(_), true) => self.float_out(h, pt),
            _ => {}
        }
        self.forget_noted();
        self.was_zoomed.clear();
        self.prune();
    }

    /// Stops tracking the drag without committing anything: windows that made
    /// way go back, the highlight goes, and the dragged window is left to
    /// Windows wherever the user takes it. A window already pulled out of its
    /// arrangement stays out (the rest already closed up); a border drag's
    /// live seam goes back to where it was committed.
    fn abandon_drag(&mut self, why: &str) {
        let Some(d) = self.drop_drag() else { return };
        let h = d.hwnd;
        let moving = in_move_loop(h) && unsafe { IsWindow(h as HWND) } != 0;
        if d.resize == Some(true) {
            if let Some(snap) = d.snapshot.clone() {
                let id = snap.id;
                match self.arr_index(id) {
                    Some(i) => self.arrs[i] = snap,
                    None => self.arrs.push(snap),
                }
                let i = self.arr_index(id).unwrap();
                // Never pull a window out from under the user's pointer.
                self.place_live(i, Some(h));
            }
        }
        log!("tiling: stopped following \"{}\": {why}", win::title(h as HWND));
        // A docked window (or one just pulled out) is settled once Windows
        // lets go of it; a floating one needs nothing.
        if d.from.is_some() {
            let slot = d.from.and_then(|id| self.arr_index(id)).and_then(|i| self.arrs[i].slots.get(&h)).map(|s| s.0);
            let s = Settle { hwnd: h, from: d.from, pulled: d.pulled, resize: d.resize == Some(true), slot, watchdog: Watchdog::default() };
            if moving {
                self.settle = Some(s);
                unsafe { SetTimer(HOST_HWND.get(), SETTLE_TIMER, SETTLE_TICK_MS, None) };
                return;
            }
            self.settle_now(s, None);
        }
        self.prune();
    }

    /// Stops following the drag: its timer, the highlight, and windows that
    /// made way for it (back where they were).
    fn drop_drag(&mut self) -> Option<Drag> {
        unsafe { KillTimer(HOST_HWND.get(), DRAG_TIMER) };
        DRAGGING.store(false, Ordering::SeqCst);
        DRAG_ESCAPED.store(false, Ordering::SeqCst);
        overlay::hide_highlight();
        let mut d = self.drag.take()?;
        for (w, r) in std::mem::take(&mut d.moved) {
            self.put_back(w, r);
        }
        self.forget_noted();
        self.was_zoomed.clear();
        Some(d)
    }

    /// Watches a window left to the user mid-drag: closed, or its move loop
    /// over for a while with no end event, it is settled (or forgotten) now.
    fn settle_tick(&mut self) {
        let Some(s) = self.settle.as_mut() else { return };
        let h = s.hwnd;
        let gone = unsafe { IsWindow(h as HWND) } == 0;
        if !gone && !s.watchdog.update(in_move_loop(h), now()) {
            return;
        }
        let s = self.settle.take().unwrap();
        unsafe { KillTimer(HOST_HWND.get(), SETTLE_TIMER) };
        if gone {
            return self.forget(h, "closed");
        }
        log!("tiling: \"{}\" was let go without an end event", win::title(h as HWND));
        self.settle_now(s, None);
    }

    /// Settles a window Windows has let go of (see `Settle`). `pt` is where
    /// the pointer let go, if known; otherwise the window keeps its top-left.
    fn settle_now(&mut self, s: Settle, pt: Option<(i32, i32)>) {
        let h = s.hwnd;
        if unsafe { IsWindow(h as HWND) } == 0 {
            return self.forget(h, "closed");
        }
        let Some(f) = frame(h) else { return };
        let pt = pt.unwrap_or((f.left, f.top + 8));
        let member = s.from.and_then(|id| self.arr_index(id)).filter(|&i| self.arrs[i].members.contains_key(&h));
        match member {
            _ if s.pulled => self.float_out(h, pt),
            Some(i) if s.resize => {
                self.relayout(i, None, Vec::new());
            }
            Some(i) => {
                // Dragged on after the refresh: it leaves, as any drag would.
                let away = s.slot.is_some_and(|r| (f.left - r.left).abs().max((f.top - r.top).abs()) >= drag_threshold());
                if away {
                    self.leave(i, h);
                    self.float_out(h, pt);
                } else {
                    self.relayout(i, None, Vec::new());
                }
            }
            None => {}
        }
        self.prune();
        self.update_strips();
        self.publish();
    }

    /// Ctrl+Alt+R: whatever is pending is cancelled and stale state
    /// forgotten. Committed arrangements (layouts, weights, tabs, framing,
    /// own places) stay exactly as they are; only windows that made way for
    /// a preview go back. Nothing is committed later because of it: an end
    /// event for the cancelled drag is ignored, and the next drag starts fresh.
    fn refresh(&mut self, pt: (i32, i32)) {
        let mut what = Vec::new();
        if self.drag.is_some() {
            self.abandon_drag("refresh");
            what.push("drag");
        } else if self.settle.as_ref().is_some_and(|s| !in_move_loop(s.hwnd)) {
            let s = self.settle.take().unwrap();
            unsafe { KillTimer(HOST_HWND.get(), SETTLE_TIMER) };
            self.settle_now(s, None);
        }
        if let Some(s) = self.seam.take() {
            // Seams are moved by StackFan itself, never by a move loop.
            if let Some(i) = self.arr_index(s.arr) {
                self.arrs[i] = s.snapshot;
                self.relayout(i, None, Vec::new());
            }
            what.push("seam drag");
        }
        if self.view.is_some() {
            self.close_view();
            what.push("overview");
        }
        unsafe { KillTimer(HOST_HWND.get(), DRAG_TIMER) };
        DRAGGING.store(false, Ordering::SeqCst);
        DRAG_ESCAPED.store(false, Ordering::SeqCst);
        SEAM_DRAG.store(false, Ordering::SeqCst);
        VIEW_OPEN.store(false, Ordering::SeqCst);
        overlay::cancel_press();
        overlay::hide_highlight();
        // Events still queued are handled in order after this: a tick or an
        // end for the cancelled drag finds nothing to act on, and a drag that
        // starts after the press is followed from its start.
        self.forget_noted();
        self.was_zoomed.clear();
        self.unmovable.clear();
        self.prune();
        self.update_strips();
        self.publish();
        let text = match what.first() {
            None => "Tiling refreshed: nothing was pending",
            Some(&"drag") => "Tiling refreshed: pending drop cancelled",
            Some(_) => "Tiling refreshed: pending change cancelled",
        };
        log!("tiling: refresh ({})", if what.is_empty() { "nothing pending".to_string() } else { what.join(", ") });
        self.feedback(text, pt);
    }

    /// Applies an armed drop: `planned` is the layout it previewed. On
    /// failure every window goes back to `frames`.
    fn commit(&mut self, drop: Drop, planned: Layout, h: isize, own: Rect, frames: Vec<(isize, Rect)>) -> bool {
        let own = Some(own);
        let i = match drop {
            Drop::InArr(id, _) => {
                let Some(i) = self.arr_index(id) else { return false };
                let before = self.arrs[i].clone();
                self.arrs[i].layout = planned;
                remember(h, own);
                self.arrs[i].members.insert(h, member(h));
                if !self.relayout(i, Some(before), frames) {
                    return false;
                }
                i
            }
            Drop::Pair(target, _) => {
                // Its own place is the frame it had before making way.
                let target_frame = frames.iter().find(|f| f.0 == target).map(|f| f.1).or_else(|| frame(target));
                remember(target, target_frame);
                remember(h, own);
                self.next_id += 1;
                let mut members = HashMap::new();
                members.insert(target, member(target));
                members.insert(h, member(h));
                self.arrs.push(Arr {
                    id: self.next_id,
                    layout: planned,
                    members,
                    slots: HashMap::new(),
                    zoomed: HashSet::new(),
                    back: Vec::new(),
                });
                let i = self.arrs.len() - 1;
                let mut frames = frames;
                if let Some(f) = target_frame.filter(|_| !frames.iter().any(|f| f.0 == target)) {
                    frames.push((target, f));
                }
                if !self.relayout(i, None, frames) {
                    return false;
                }
                i
            }
        };
        log!("tiling: \"{}\" docked ({drop:?}); {} window(s) arranged", win::title(h as HWND), self.arrs[i].members.len());
        true
    }

    /// The window floats again at its own size, under the pointer.
    fn float_out(&mut self, h: isize, pt: (i32, i32)) {
        let Some(f) = frame(h) else { return };
        let own = stack::remembered_place(h as HWND).map(|(p, _)| p.frame);
        stack::forget_place(h as HWND);
        let (w, hh) = own.map(|r| (r.width(), r.height())).unwrap_or((f.width() * 3 / 4, f.height() * 3 / 4));
        let work = work_area_of(h);
        let (w, hh) = (w.min(work.width()), hh.min(work.height()));
        let (x, y) = float_origin((f.left, f.top, f.right, f.bottom), (w, hh), pt);
        let x = x.clamp(work.left, work.right - w);
        let y = y.clamp(work.top, work.bottom - hh);
        put(h, Rect { left: x, top: y, right: x + w, bottom: y + hh });
        log!("tiling: \"{}\" floats again", win::title(h as HWND));
    }

    fn restore_snapshot(&mut self, snap: Arr) {
        let id = snap.id;
        match self.arr_index(id) {
            Some(i) => self.arrs[i] = snap,
            None => self.arrs.push(snap),
        }
        let i = self.arr_index(id).unwrap();
        self.relayout(i, None, Vec::new());
    }

    // ------------------------------------------------------------ resizing

    /// A docked window's border is dragged: the seam moves with it, and the
    /// windows on the other side follow live.
    fn resize_update(&mut self, now_frame: Rect) {
        let Some(d) = self.drag.as_ref() else { return };
        let h = d.hwnd;
        let Some(i) = self.arr_of(h) else { return };
        let Some((slot, _)) = self.arrs[i].slots.get(&h).copied() else { return };
        let Some((edge, pos)) = resized_edge((slot.left, slot.top, slot.right, slot.bottom), (now_frame.left, now_frame.top, now_frame.right, now_frame.bottom)) else {
            return;
        };
        if self.move_edge(i, h, slot, edge, pos) {
            self.place_live(i, Some(h));
        }
    }

    /// Moves the seam (or the arrangement's outer edge) at `slot`'s `edge` to `pos`.
    fn move_edge(&mut self, i: usize, h: isize, slot: Rect, edge: Edge, pos: i32) -> bool {
        let g = gap();
        let tabbed = Self::tabbed(&self.arrs[i].layout);
        let seams = self.arrs[i].layout.seams(g);
        let near = |a: i32, b: i32| (a - b).abs() <= g / 2 + 3;
        let overlaps_v = |r: &Rect| r.top < slot.bottom && r.bottom > slot.top;
        let overlaps_h = |r: &Rect| r.left < slot.right && r.right > slot.left;
        let cx = |r: &Rect| (r.left + r.right) / 2;
        let cy = |r: &Rect| (r.top + r.bottom) / 2;
        let seam = seams.iter().find(|s| match edge {
            Edge::Right => near(cx(&s.rect), slot.right + g / 2) && overlaps_v(&s.rect),
            Edge::Left => near(cx(&s.rect), slot.left - (g + 1) / 2) && overlaps_v(&s.rect),
            Edge::Bottom => near(cy(&s.rect), slot.bottom + g / 2) && overlaps_h(&s.rect),
            Edge::Top => near(cy(&s.rect), slot.top - (g + 1) / 2) && overlaps_h(&s.rect),
        });
        let min = self.min_fn(&tabbed);
        if let Some(s) = seam {
            let centre = match edge {
                Edge::Right | Edge::Bottom => pos + g / 2,
                Edge::Left | Edge::Top => pos - (g + 1) / 2,
            };
            let id = s.id;
            return self.arrs[i].layout.drag_seam(id, centre, &min, g);
        }
        // The outer edge: the arrangement itself grows or shrinks, within the work area.
        let work = work_area_of(h);
        let mut area = self.arrs[i].layout.area();
        match edge {
            Edge::Left if near(slot.left, area.left) => area.left = pos.max(work.left),
            Edge::Right if near(slot.right, area.right) => area.right = pos.min(work.right),
            Edge::Top if near(slot.top, area.top) || tabbed.contains(&h) => area.top = pos.max(work.top),
            Edge::Bottom if near(slot.bottom, area.bottom) => area.bottom = pos.min(work.bottom),
            _ => return false,
        }
        let old = self.arrs[i].layout.area();
        self.arrs[i].layout.set_area(area);
        if self.arrs[i].layout.place(&min, g).is_err() {
            self.arrs[i].layout.set_area(old);
            return false;
        }
        true
    }

    fn resize_end(&mut self, d: Drag, escaped: bool) {
        let Some(i) = self.arr_of(d.hwnd) else { return };
        if escaped {
            if let Some(s) = d.snapshot {
                self.restore_snapshot(s);
            }
            return;
        }
        let before = d.snapshot;
        if !self.relayout(i, before, Vec::new()) {
            log!("tiling: resize didn't fit; put back");
        }
    }

    /// Places an arrangement's windows now, except `skip` (being dragged).
    fn place_live(&mut self, i: usize, skip: Option<isize>) {
        let a = &self.arrs[i];
        let tabbed = Self::tabbed(&a.layout);
        let Ok(placed) = a.layout.place_view(&self.min_fn(&tabbed), gap()) else { return };
        for p in &placed {
            if Some(p.id) == skip || !p.visible || self.moving(p.id) {
                continue;
            }
            let r = member_rect(p, tabbed.contains(&p.id));
            put(p.id, r);
            self.arrs[i].slots.insert(p.id, (r, p.group));
        }
        self.update_strips();
        self.publish();
    }

    // ------------------------------------------------------------ seams over the desktop

    fn seam_down(&mut self, pt: (i32, i32)) {
        let g = gap();
        for a in &self.arrs {
            if let Some(s) = a.layout.seams(g).into_iter().find(|s| contains(&s.rect, pt)) {
                SEAM_DRAG.store(true, Ordering::SeqCst);
                self.seam = Some(SeamDrag { arr: a.id, seam: s.id, snapshot: a.clone() });
                return;
            }
        }
    }

    fn seam_move(&mut self, pt: (i32, i32)) {
        let Some(s) = self.seam.as_ref() else { return };
        let (id, seam) = (s.arr, s.seam);
        let Some(i) = self.arr_index(id) else { return };
        let tabbed = Self::tabbed(&self.arrs[i].layout);
        let Some(axis) = self.arrs[i].layout.seams(gap()).iter().find(|s| s.id == seam).map(|s| s.axis) else { return };
        let pos = match axis {
            crate::tiling_model::Axis::Horizontal => pt.0,
            crate::tiling_model::Axis::Vertical => pt.1,
        };
        let min = self.min_fn(&tabbed);
        if self.arrs[i].layout.drag_seam(seam, pos, &min, gap()) {
            self.place_live(i, None);
        }
    }

    fn seam_up(&mut self, pt: (i32, i32)) {
        self.seam_move(pt);
        SEAM_DRAG.store(false, Ordering::SeqCst);
        let Some(s) = self.seam.take() else { return };
        if let Some(i) = self.arr_index(s.arr) {
            self.relayout(i, Some(s.snapshot), Vec::new());
        }
    }

    // ------------------------------------------------------------ placing

    /// Puts every window of arrangement `i` where its layout (and framing)
    /// says, learning minimum sizes from windows that refuse to shrink. If it
    /// can't fit, the arrangement goes back to `rollback` (or is dropped) and
    /// every window in `frames` goes back to its frame there.
    fn relayout(&mut self, i: usize, rollback: Option<Arr>, frames: Vec<(isize, Rect)>) -> bool {
        self.prune_dead(i);
        // An arrangement on another virtual desktop is left alone; a window
        // moved to another desktop leaves its arrangement.
        let cloaked: Vec<isize> = self.arrs[i].members.keys().copied().filter(|w| win::is_cloaked(*w as HWND)).collect();
        if !cloaked.is_empty() {
            if cloaked.len() == self.arrs[i].members.len() {
                return true;
            }
            let a = &mut self.arrs[i];
            for w in cloaked {
                a.layout.remove(w);
                a.members.remove(&w);
                a.slots.remove(&w);
                stack::forget_place(w as HWND);
            }
        }
        let mut ok = false;
        for _ in 0..3 {
            let a = &self.arrs[i];
            let tabbed = Self::tabbed(&a.layout);
            let Ok(placed) = a.layout.place_view(&self.min_fn(&tabbed), gap()) else { break };
            let mut learned = false;
            let mut failed = false;
            let mut slots = HashMap::new();
            for p in &placed {
                let r = member_rect(p, tabbed.contains(&p.id));
                // Windows outside the framing stay where they are, behind.
                if !p.visible && !tabbed.contains(&p.id) {
                    continue;
                }
                if self.arrs[i].zoomed.contains(&p.id) && unsafe { IsZoomed(p.id as HWND) } != 0 {
                    slots.insert(p.id, (r, p.group));
                    continue;
                }
                // A window the user is dragging (even one tiling lost track
                // of) is never pulled back to its slot under the pointer.
                if self.moving(p.id) {
                    slots.insert(p.id, (r, p.group));
                    continue;
                }
                if !put(p.id, r) {
                    self.unmovable.insert(p.id);
                    failed = true;
                    break;
                }
                slots.insert(p.id, (r, p.group));
                learned |= self.learn_min(p.id, r);
            }
            if failed {
                break;
            }
            self.arrs[i].slots = slots;
            if !learned {
                ok = true;
                break;
            }
        }
        if ok {
            self.restack(i);
        } else {
            log!("tiling: arrangement doesn't fit; putting everything back");
            match rollback {
                Some(r) => {
                    self.arrs[i] = r;
                    for (w, f) in &frames {
                        self.put_back(*w, *f);
                    }
                    // What was already arranged goes back to its slots.
                    let slots: Vec<(isize, Rect)> = self.arrs[i].slots.iter().map(|(w, (r, _))| (*w, *r)).collect();
                    for (w, r) in slots {
                        if !frames.iter().any(|f| f.0 == w) {
                            put(w, r);
                        }
                    }
                }
                None => {
                    for (w, f) in &frames {
                        self.put_back(*w, *f);
                    }
                    let a = self.arrs.remove(i);
                    for w in a.members.keys() {
                        stack::forget_place(*w as HWND);
                    }
                }
            }
        }
        self.update_strips();
        self.publish();
        ok
    }

    /// Keeps tabs of one group stacked: the active one on top, the others
    /// just beneath it.
    fn restack(&mut self, i: usize) {
        let a = &self.arrs[i];
        let mut groups: HashMap<u32, Vec<isize>> = HashMap::new();
        for (w, (_, g)) in &a.slots {
            groups.entry(*g).or_default().push(*w);
        }
        for (g, ws) in groups {
            if ws.len() < 2 {
                continue;
            }
            let Some(active) = a.layout.active_of(g) else { continue };
            for w in ws.into_iter().filter(|w| *w != active) {
                unsafe {
                    SetWindowPos(w as HWND, active as HWND, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER)
                };
            }
        }
    }

    /// Shows a tab strip over every tab group's slot.
    fn update_strips(&self) {
        let mut keep = Vec::new();
        for a in &self.arrs {
            let mut groups: HashMap<u32, Vec<isize>> = HashMap::new();
            for (w, (_, g)) in &a.slots {
                groups.entry(*g).or_default().push(*w);
            }
            for (g, _) in groups {
                let members = a.layout.group_members(g);
                if members.len() < 2 {
                    continue;
                }
                let Some(active) = a.layout.active_of(g) else { continue };
                let Some((r, _)) = a.slots.get(&active) else { continue };
                if a.zoomed.contains(&active) {
                    continue;
                }
                let strip_h = strip_for(active);
                let strip = Rect { top: r.top - strip_h, bottom: r.top, ..*r };
                let key = (a.id as u32) << 20 | g;
                let tabs: Vec<(isize, String)> = members.iter().map(|w| (*w, win::title(*w as HWND))).collect();
                overlay::show_strip(key, strip, &tabs, active);
                keep.push(key);
            }
        }
        overlay::retain_strips(&keep);
    }

    /// Shares the arranged windows with the input hooks.
    fn publish(&self) {
        let mut all = Vec::new();
        let mut seams = Vec::new();
        for a in &self.arrs {
            for (w, (r, _)) in &a.slots {
                all.push((*w, *r));
            }
            seams.extend(a.layout.seams(gap()).into_iter().map(|s| s.rect));
        }
        if let Ok(mut s) = ARRANGED.lock() {
            *s = all;
        }
        if let Ok(mut s) = SEAMS.lock() {
            *s = seams;
        }
    }

    /// `h` is in a native move/size loop, other than the one ending now.
    fn moving(&self, h: isize) -> bool {
        h != self.ending && in_move_loop(h)
    }

    /// Drops members that closed or became another window behind the same handle.
    fn prune_dead(&mut self, i: usize) {
        let a = &mut self.arrs[i];
        let dead: Vec<isize> = a
            .members
            .iter()
            .filter(|(h, m)| unsafe { IsWindow(**h as HWND) } == 0 || pid_of(**h) != m.pid || win::class_name(**h as HWND) != m.class)
            .map(|(h, _)| *h)
            .collect();
        for h in dead {
            a.layout.remove(h);
            a.members.remove(&h);
            a.slots.remove(&h);
        }
    }

    /// Arrangements down to one window are no arrangement.
    fn prune(&mut self) {
        let before = self.arrs.len();
        self.arrs.retain(|a| {
            let keep = a.members.len() > 1;
            if !keep {
                for w in a.members.keys() {
                    stack::forget_place(*w as HWND);
                }
            }
            keep
        });
        if self.arrs.len() != before {
            self.update_strips();
            self.publish();
        }
    }

    // ------------------------------------------------------------ window events

    fn forget(&mut self, h: isize, why: &str) {
        if self.drag.as_ref().is_some_and(|d| d.hwnd == h) {
            // What made way goes back; nothing more is followed for it.
            self.drop_drag();
        }
        if self.settle.as_ref().is_some_and(|s| s.hwnd == h) {
            self.settle = None;
            unsafe { KillTimer(HOST_HWND.get(), SETTLE_TIMER) };
        }
        self.mins.remove(&h);
        self.measured.remove(&h);
        self.unmovable.remove(&h);
        let Some(i) = self.arr_of(h) else { return };
        let a = &mut self.arrs[i];
        a.layout.remove(h);
        a.members.remove(&h);
        a.slots.remove(&h);
        a.zoomed.remove(&h);
        log!("tiling: a window was {why}; the others close the gap");
        if a.members.len() > 1 {
            self.relayout(i, None, Vec::new());
        }
        self.prune();
        self.refresh_view();
    }

    fn on_foreground(&mut self, h: isize) {
        let Some(i) = self.arr_of(h) else { return };
        let a = &mut self.arrs[i];
        let Some(g) = a.layout.leaf_of(h) else { return };
        if a.layout.group_members(g).len() > 1 && a.layout.active_of(g) != Some(h) {
            a.layout.activate(h);
            self.restack(i);
            self.update_strips();
        }
    }

    /// Maximize and restore of a docked window (double-click on its title
    /// bar): maximized it has the whole screen; restored it goes back to its slot.
    fn on_location(&mut self, h: isize) {
        if self.drag.as_ref().is_some_and(|d| d.hwnd == h) || self.moving(h) {
            return;
        }
        let Some(i) = self.arr_of(h) else { return };
        let zoomed = unsafe { IsZoomed(h as HWND) } != 0;
        let a = &mut self.arrs[i];
        if zoomed {
            if a.zoomed.insert(h) {
                log!("tiling: \"{}\" maximized; double-click its title bar again to put it back", win::title(h as HWND));
                self.update_strips();
            }
        } else if a.zoomed.remove(&h) && unsafe { IsIconic(h as HWND) } == 0 {
            if let Some((r, _)) = a.slots.get(&h).copied() {
                put(h, r);
            }
            self.update_strips();
        }
    }

    fn on_strip(&mut self, a: StripAction) {
        match a {
            StripAction::Select(h) => {
                if let Some(i) = self.arr_of(h) {
                    self.arrs[i].layout.activate(h);
                    self.restack(i);
                    self.update_strips();
                    focus_window(h);
                }
            }
            StripAction::TearOff(h, pt) => {
                let Some(i) = self.arr_of(h) else { return };
                let a = &mut self.arrs[i];
                a.layout.remove(h);
                a.members.remove(&h);
                a.slots.remove(&h);
                log!("tiling: tab \"{}\" torn off", win::title(h as HWND));
                if a.members.len() > 1 {
                    self.relayout(i, None, Vec::new());
                }
                self.float_out(h, pt);
                self.prune();
                self.update_strips();
                focus_window(h);
            }
        }
    }

    // ------------------------------------------------------------ framing and the overview

    fn on_cmd(&mut self, cmd: Cmd, pt: (i32, i32), extra: u32) {
        match cmd {
            Cmd::Refresh => return self.refresh(pt),
            Cmd::SeamDown => return self.seam_down(pt),
            Cmd::SeamMove => return self.seam_move(pt),
            Cmd::SeamUp => return self.seam_up(pt),
            Cmd::ViewKey => {
                let Some(v) = self.view.as_mut() else { return };
                match v.on_key(extra as isize) {
                    ViewKey::Pick(h) => self.handle(Ev::ViewPick(h)),
                    ViewKey::Dismiss => self.close_view(),
                    _ => {}
                }
                return;
            }
            Cmd::Overview => {
                if self.view.as_ref().is_some_and(|v| v.is_open()) {
                    self.close_view();
                } else {
                    self.open_view(pt);
                }
                return;
            }
            Cmd::OpenOverview => return self.open_view(pt),
            Cmd::FloatAll => return self.float_all(pt),
            // In the overview, Ctrl+Alt+Down steps into the group under the
            // pointer (its tabs side by side) and Ctrl+Alt+Up back out.
            Cmd::KeyStepIn | Cmd::KeyStepOut if self.view.is_some() => {
                let v = self.view.as_mut().unwrap();
                if cmd == Cmd::KeyStepOut {
                    v.step_out();
                } else if let Some(g) = v.hit_test(pt).and_then(|h| self.view_panels.iter().find(|p| p.hwnd == h)).map(|p| p.group) {
                    v.step_in(g);
                }
                log!("tiling: overview {:?}", v.mode());
                return;
            }
            _ => {}
        }
        let fg = foreground();
        // Pointer commands act on the arrangement under the pointer, keys on the focused window's.
        let target = match cmd {
            Cmd::StepIn | Cmd::StepOut => window_beneath(pt, 0).and_then(|w| self.arr_of(w)),
            _ => self.arr_of(fg),
        };
        let Some(i) = target else {
            if cmd == Cmd::StepOut || cmd == Cmd::KeyStepOut {
                self.open_view(pt);
            }
            return;
        };
        let before = framing_members(&self.arrs[i].layout);
        let g = gap();
        let tabbed = Self::tabbed(&self.arrs[i].layout);
        let min = self.min_fn(&tabbed);
        let mut layout = self.arrs[i].layout.clone();
        let changed = match cmd {
            Cmd::StepIn => layout.step_in_with(pt.0, pt.1, &min, g),
            Cmd::KeyStepIn => {
                // Toward the focused window.
                let c = self.arrs[i].slots.get(&fg).map(|(r, _)| ((r.left + r.right) / 2, (r.top + r.bottom) / 2));
                c.is_some_and(|c| layout.step_in_with(c.0, c.1, &min, g))
            }
            Cmd::StepOut | Cmd::KeyStepOut => layout.step_out(),
            Cmd::Focus => layout.toggle_focus(fg),
            Cmd::Back => match self.arrs[i].back.pop() {
                Some(Some(members)) => {
                    let node = members.iter().find_map(|w| layout.leaf_of(*w));
                    // The smallest node holding them all: step out from one member's group until it does.
                    if let Some(n) = node {
                        layout.frame(n);
                        while !members.iter().all(|w| framing_members(&layout).is_none_or(|m| m.contains(w))) {
                            if !layout.step_out() {
                                break;
                            }
                        }
                    }
                    true
                }
                Some(None) => {
                    layout.unframe();
                    true
                }
                None => false,
            },
            _ => false,
        };
        if !changed {
            if matches!(cmd, Cmd::StepOut | Cmd::KeyStepOut) {
                self.open_view(pt);
            }
            return;
        }
        if cmd != Cmd::Back {
            self.arrs[i].back.push(before);
        }
        let rollback = self.arrs[i].clone();
        self.arrs[i].layout = layout;
        if self.relayout(i, Some(rollback), Vec::new()) {
            self.raise_framed(i, if matches!(cmd, Cmd::StepIn) { window_beneath(pt, 0) } else { Some(fg) });
        }
        log!("tiling: {cmd:?} -> framed {:?}", self.arrs[i].layout.framed());
    }

    /// The framed windows come to the front, the one under the pointer (or
    /// focused) on top with the focus.
    fn raise_framed(&self, i: usize, focus: Option<isize>) {
        let a = &self.arrs[i];
        let tabbed = Self::tabbed(&a.layout);
        let Ok(placed) = a.layout.place_view(&self.min_fn(&tabbed), gap()) else { return };
        for p in placed.iter().filter(|p| p.visible) {
            unsafe {
                SetWindowPos(p.id as HWND, HWND_TOP, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER)
            };
        }
        if let Some(f) = focus.filter(|f| placed.iter().any(|p| p.visible && p.id == *f)) {
            focus_window(f);
        }
        self.restack_all();
    }

    fn restack_all(&self) {
        // restack needs &mut only for symmetry; groups are re-stacked on the next relayout.
    }

    fn float_all(&mut self, pt: (i32, i32)) {
        let (mon, _) = monitor_of_point(pt);
        let mut n = 0;
        self.arrs.retain(|a| {
            let area = a.layout.area();
            let here = contains(&mon, ((area.left + area.right) / 2, (area.top + area.bottom) / 2));
            if here {
                for w in a.members.keys() {
                    if !stack::restore_place(*w as HWND) {
                        stack::forget_place(*w as HWND);
                    }
                    n += 1;
                }
            }
            !here
        });
        log!("tiling: {n} window(s) float again");
        self.update_strips();
        self.publish();
        crate::osd::show(&format!("{n} window(s) floating again"), true, pt.0, pt.1);
    }

    fn panels(&self, mon: Rect) -> Vec<Panel> {
        // Back to front: the overview draws the last panel on top.
        let mut out = Vec::new();
        let mut z = stack::windows_in_z_order();
        z.reverse();
        let mut floating_group = 0x4000_0000u32;
        for hwnd in z {
            let h = hwnd as isize;
            if !eligible(h) {
                continue;
            }
            let (rect, group) = match self.arr_of(h).and_then(|i| self.arrs[i].slots.get(&h).map(|s| (i, *s))) {
                Some((i, (r, g))) => (r, (self.arrs[i].id as u32) << 20 | g),
                None => {
                    floating_group += 1;
                    (frame(h).unwrap_or_default(), floating_group)
                }
            };
            let c = ((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2);
            if contains(&mon, c) {
                out.push(Panel { hwnd: h, rect, group, label: win::title(hwnd) });
            }
        }
        out
    }

    fn open_view(&mut self, pt: (i32, i32)) {
        if self.view.as_ref().is_some_and(|v| v.is_open()) {
            return;
        }
        let (mon, work) = monitor_of_point(pt);
        let panels = self.panels(mon);
        self.view_panels = panels.clone();
        self.view = TilingView::open(HINST.get(), HOST_HWND.get(), panels, work, false);
        if self.view.is_some() && !TEST.get() {
            crate::hooks::surface_opened();
        }
        VIEW_OPEN.store(self.view.is_some(), Ordering::SeqCst);
        log!("tiling: overview {}", if self.view.is_some() { "open" } else { "has nothing to show" });
    }

    fn refresh_view(&mut self) {
        if self.view.is_none() {
            return;
        }
        let (mon, _) = monitor_of_point(cursor());
        let panels = self.panels(mon);
        if panels.is_empty() {
            return self.close_view();
        }
        self.view_panels = panels.clone();
        if let Some(v) = self.view.as_mut() {
            v.set_panels(panels);
        }
    }

    fn close_view(&mut self) {
        if let Some(v) = self.view.take() {
            v.close();
        }
        self.view_panels.clear();
        VIEW_OPEN.store(false, Ordering::SeqCst);
    }
}

/// The windows of what is framed now (None: everything).
fn framing_members(l: &Layout) -> Option<Vec<isize>> {
    l.framed()?;
    let placed = l.place_view(&|_| (1, 1), 0).ok()?;
    Some(placed.into_iter().filter(|p| p.visible).map(|p| p.id).collect())
}

fn member(h: isize) -> Member {
    Member { pid: pid_of(h), class: win::class_name(h as HWND) }
}

/// Notes a window's own place before tiling first moves it.
fn remember(h: isize, own: Option<Rect>) {
    match own {
        Some(r) => stack::remember_place_as(h as HWND, Place { frame: r, maximized: false }),
        None => stack::remember_place(h as HWND),
    }
}

fn contains(r: &Rect, pt: (i32, i32)) -> bool {
    pt.0 >= r.left && pt.0 < r.right && pt.1 >= r.top && pt.1 < r.bottom
}

/// The area two windows share when one docks onto a floating one: its own
/// frame, or the whole work area when it is maximized or nearly fills it.
fn pair_area(target: isize) -> Rect {
    let work = work_area_of(target);
    if unsafe { IsZoomed(target as HWND) } != 0 {
        return work;
    }
    pair_area_from(target, frame(target).unwrap_or(work))
}

/// `pair_area` for a target whose frame is `f`.
fn pair_area_from(target: isize, f: Rect) -> Rect {
    let work = work_area_of(target);
    if f.intersect(&work).area() * 10 >= work.area() * 8 {
        return work;
    }
    f.intersect(&work)
}

/// A member's frame: its cell, less the tab strip for tab groups.
fn member_rect(p: &Placed, tabbed: bool) -> Rect {
    if tabbed { Rect { top: p.rect.top + strip_for(p.id), ..p.rect } } else { p.rect }
}

fn dpi_of(h: isize) -> u32 {
    unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(h as HWND) }.max(96)
}

/// The smallest visible frame `h` allows, as it answers WM_GETMINMAXINFO
/// itself (the message Windows sends it before every resize; Windows
/// carries the structure across to the window's process). The structure
/// starts with the system's defaults at the window's DPI, as Windows fills
/// it, so a window that sets no minimum reports the system's. The answer is
/// for the whole window; the invisible borders come off to give the visible
/// frame. Bounded: a hung window gets 100 ms, then counts as unknown.
fn ask_min(h: isize) -> Option<(i32, i32)> {
    use windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MINMAXINFO, SM_CXMAXTRACK, SM_CXMINTRACK, SM_CYMAXTRACK, SM_CYMINTRACK, SMTO_ERRORONEXIT, WM_GETMINMAXINFO,
    };
    let hwnd = h as HWND;
    let dpi = dpi_of(h);
    let work = work_area_of(h);
    let sys = |m| unsafe { GetSystemMetricsForDpi(m, dpi) };
    let mut mmi = MINMAXINFO {
        ptReserved: POINT { x: 0, y: 0 },
        ptMaxSize: POINT { x: work.width(), y: work.height() },
        ptMaxPosition: POINT { x: 0, y: 0 },
        ptMinTrackSize: POINT { x: sys(SM_CXMINTRACK), y: sys(SM_CYMINTRACK) },
        ptMaxTrackSize: POINT { x: sys(SM_CXMAXTRACK), y: sys(SM_CYMAXTRACK) },
    };
    let mut result = 0usize;
    let ok = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_GETMINMAXINFO,
            0,
            &mut mmi as *mut MINMAXINFO as LPARAM,
            SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
            100,
            &mut result,
        )
    };
    if ok == 0 {
        return None;
    }
    let (wr, wf) = (win::window_rect(hwnd)?, frame(h)?);
    let border_w = (wr.width() - wf.width()).max(0);
    let border_h = (wr.height() - wf.height()).max(0);
    let (w, hh) = (mmi.ptMinTrackSize.x - border_w, mmi.ptMinTrackSize.y - border_h);
    // Nonsense (or nothing) is no answer.
    (w > 0 && hh > 0 && w <= work.width() * 2 && hh <= work.height() * 2).then_some((w, hh))
}

/// The tab strip's height over window `h`, at its monitor's scale.
fn strip_for(h: isize) -> i32 {
    overlay::strip_height(unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(h as HWND) })
}

/// How tiling works, for the tray menu.
pub const HOW_TO: &str = "Window tiling (no menu needed)\n\n\
Drag a window by its title bar and pause on the edge of another window: that window makes way and a blue \
highlight shows where yours will go. Let go to dock it there. Keep moving, or press Esc, and nothing changes.\n\n\
Pause on the middle of a window a little longer to make the two a tab group. Click a tab to switch; drag a \
tab off the strip to take it out.\n\n\
Dock onto a docked window's edge to split it again, or onto the outer edge of an arrangement to dock along \
all of it. Drag the gap between docked windows (or a docked window's border) to resize both sides.\n\n\
Drag a docked window away and drop it on nothing: it floats again at its own size.\n\n\
Double-click a docked window's title bar: it gets the whole screen. Again: back to its place.\n\n\
Alt+wheel over arranged windows: up steps into the part under the pointer, down steps back out, and past \
the top shows the overview.\n\
Ctrl+Alt+Space: overview of every window on this monitor (arrows, Enter, Tab, Esc; click to pick).\n\
Ctrl+Alt+Down / Up: step in / out around the focused window. Ctrl+Alt+Enter: the focused window alone, \
and back. Ctrl+Alt+Backspace: back to the previous view.\n\
Ctrl+Alt+F (or the tray menu): every arranged window on this monitor floats again, at its own place.\n\n\
Ctrl+Alt+R (or the tray menu): refresh tiling. A pending split or tab preview is cancelled, windows that \
made way go back, and the next drag starts fresh; every arrangement already made stays as it is. A window \
you're still dragging is left alone until you let go: then it goes back to its place if it hardly moved, or \
floats at its own size if you dragged it away. Use it if a drag ever feels stuck or a preview won't go away.\n\n\
The window behind the one you grab is no target (no edge, not its middle) until you move off it and back \
on. A window that fills the screen can't be left: there, moving to the strip along the screen's edge is the \
way in.\n\
Shift while dragging leaves the drag to FancyZones; the very edge of the screen is left to Windows Snap.";

pub fn show_how_to(owner: HWND) {
    unsafe { MessageBoxW(owner, wide(HOW_TO).as_ptr(), wide("StackFan tiling").as_ptr(), MB_OK | MB_ICONINFORMATION) };
}

/// Cancels whatever tiling has pending (tray menu).
pub fn refresh_now() {
    push(Ev::Cmd(Cmd::Refresh, cursor(), 0));
}

/// Every arranged window floats again (tray menu).
pub fn float_everything() {
    push(Ev::Cmd(Cmd::FloatAll, cursor(), 0));
}

// ---------------------------------------------------------------- test access

#[cfg(test)]
/// The arrangements as (window, slot) lists, for fixtures.
pub fn arrangement_slots() -> Vec<Vec<(isize, Rect)>> {
    ENGINE.with_borrow(|e| {
        e.arrs
            .iter()
            .map(|a| {
                let mut v: Vec<(isize, Rect)> = a.slots.iter().map(|(w, (r, _))| (*w, *r)).collect();
                v.sort_by_key(|(_, r)| (r.left, r.top));
                v
            })
            .collect()
    })
}

#[cfg(test)]
pub fn last_feedback_here() -> Option<&'static str> {
    ENGINE.with_borrow_mut(|e| e.last_feedback.take())
}

#[cfg(test)]
pub fn ask_min_here(h: isize) -> Option<(i32, i32)> {
    ask_min(h)
}

#[cfg(test)]
pub fn pid_here(h: isize) -> u32 {
    pid_of(h)
}

#[cfg(test)]
pub fn min_of_here(h: isize) -> (i32, i32) {
    ENGINE.with_borrow(|e| e.min_of(h))
}

#[cfg(test)]
pub fn is_dragging_here() -> bool {
    ENGINE.with_borrow(|e| e.drag.is_some())
}

#[cfg(test)]
pub fn view_is_open_here() -> bool {
    ENGINE.with_borrow(|e| e.view.is_some())
}

#[cfg(test)]
pub fn framed_here(h: isize) -> Option<u32> {
    ENGINE.with_borrow(|e| e.arr_of(h).and_then(|i| e.arrs[i].layout.framed()))
}

#[cfg(test)]
/// Forgets every arrangement without moving anything (fixtures between cases).
pub fn reset_here() {
    ENGINE.with_borrow_mut(|e| {
        e.arrs.clear();
        e.drag = None;
        e.seam = None;
        e.view = None;
        e.settle = None;
    });
    overlay::retain_strips(&[]);
    overlay::hide_highlight();
    DRAGGING.store(false, Ordering::SeqCst);
}

#[cfg(test)]
/// The tiling host window on this thread (fixtures send it hook commands).
pub fn host_here() -> HWND {
    HOST_HWND.get()
}
