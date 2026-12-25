//! Global low-level mouse and keyboard hooks.
//!
//! They run on their own thread so a slow UI frame, or a call that blocks on a
//! hung app, never delays system input. Windows silently removes low-level hooks
//! that respond too slowly.

use std::cell::{Cell, RefCell};
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_OBJECT_0, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, GetCurrentThreadId, INFINITE, SetWaitableTimer,
    TIMER_ALL_ACCESS,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
    SendInput, VK_BACK, VK_CONTROL, VK_ESCAPE, VK_LBUTTON, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MBUTTON,
    VK_MENU, VK_RBUTTON, VK_RCONTROL, VK_RETURN, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SPACE, VK_UP, VK_DOWN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetSystemMetrics, HC_ACTION, KBDLLHOOKSTRUCT, KillTimer, LLMHF_INJECTED, MSG,
    MSLLHOOKSTRUCT, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, PostMessageW,
    PostThreadMessageW, QS_ALLINPUT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SetTimer, SetWindowsHookExW, TranslateMessage, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WHEEL_DELTA, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_XBUTTONDOWN, WM_XBUTTONUP, XBUTTON1, XBUTTON2,
};

use crate::chord::{self, Button, Dispatch, Gate, Hook, Kind};
use crate::gesture::{CircleDetector, Config, LoopCounter, ShakeConfig, ShakeDetector};
use crate::recognizer::{P, SegmentConfig, Segmenter};
use crate::settings::{Builtin, Mode, Trigger};
use crate::key_gate::{Decision, Focus, Opening, Router};
use crate::vim_keys::Surface;
use crate::{
    WM_APP_CANCEL, WM_APP_GESTURE, WM_APP_GESTURE_DONE, WM_APP_RECORD_KEY, WM_APP_RECORD_STROKE,
    WM_APP_CHORD_CLOSE, WM_APP_SWITCH_DESKTOP, WM_APP_TOGGLE_FAN, WM_APP_VIM_KEY, WM_APP_VIM_LOST, corner, log, vim_input,
};

/// The control window that receives gesture and cancel messages.
static CONTROL: AtomicUsize = AtomicUsize::new(0);
/// While the fan is open, Esc or a left-right shake closes it.
static FAN_OPEN: AtomicBool = AtomicBool::new(false);
/// While the taskbar launcher is open, the same Esc and shake close it.
static LAUNCHER_OPEN: AtomicBool = AtomicBool::new(false);
/// Whether a clockwise circle opens the fan. A counter-clockwise circle toggles it.
static FAN_GESTURE_ON: AtomicBool = AtomicBool::new(true);
/// Bumped each time a surface (fan, launcher, overview) opens, with when and
/// what had the focus then, so the key gate starts afresh for it.
static SURFACE_EPOCH: AtomicUsize = AtomicUsize::new(0);
static SURFACE_OPENED_AT: AtomicUsize = AtomicUsize::new(0);
static SURFACE_FOREGROUND: AtomicUsize = AtomicUsize::new(0);

/// While the gesture recorder is open, it gets Esc and nothing else reacts.
static RECORDER_OPEN: AtomicBool = AtomicBool::new(false);
/// While the recorder wants drawings: its box (screen coordinates). A left
/// press inside it starts one.
static RECORD_BOX: Mutex<Option<RECT>> = Mutex::new(None);
/// While the recorder waits for a key combination.
static RECORD_KEYS: AtomicBool = AtomicBool::new(false);
/// The drawing in progress in the recorder, for its trail.
static TRAIL: Mutex<Vec<(i32, i32)>> = Mutex::new(Vec::new());
/// A finished drawing, waiting for the recorder on the UI thread.
static RECORDED: Mutex<Option<Vec<P>>> = Mutex::new(None);

/// What started a drawing in the recorder.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pen {
    /// The record button (mouse button 4 by default), pressed anywhere.
    Button,
    /// The left button, pressed inside the box.
    Left,
}

/// A drawing in progress in the recorder. Nothing is recorded until the
/// record button (or the left button in the box) goes down, so moving the
/// cursor into place first never ends up in the gesture.
struct Armed {
    since: u32,
    pen: Pen,
    held: bool,
    path: Vec<P>,
    moved: f32,
    last_move: u32,
}

/// Clockwise loops in a row that open the fan, so a single loop (such as a
/// recorded gesture's) doesn't. They follow the same gap rule as the toggle.
const OPEN_LOOP_COUNT: u32 = 2;
/// Counter-clockwise loops in a row that toggle the fan gesture, so a stray
/// loop while pointing doesn't.
const TOGGLE_LOOP_COUNT: u32 = 3;
/// Longest wait between two of those loops before the count starts over.
const TOGGLE_LOOP_GAP_MS: u32 = 1200;
/// After a toggle, loops are ignored until the cursor has stopped circling
/// this long, so circling on doesn't flip it straight back. Short enough that
/// the natural pause before trying again (about 0.75 s) ends it.
const TOGGLE_COOLDOWN_MS: u32 = 600;
/// Movement while holding the button that makes its release end the drawing
/// (less, and the press counts as a click).
const HOLD_MIN_MOVE: f32 = 30.0;
/// Shorter drawings (px) are dropped.
const RECORD_MIN_LENGTH: f32 = 100.0;
/// Give up on a drawing not started this soon after a click, or still held this long.
const ARMED_TIMEOUT_MS: u32 = 4000;
const ARMED_HOLD_TIMEOUT_MS: u32 = 8000;
/// A stroke this close to a gesture's threshold (as a multiple of it) that
/// still misses is shown in the HUD, so you can see why it didn't run.
const NEAR_MISS: f32 = 1.25;

/// How often a resting cursor is checked for the end of a stroke.
const STROKE_TICK_MS: u32 = 25;

thread_local! {
    static DETECTOR: RefCell<CircleDetector> = RefCell::new(CircleDetector::new(Config::default()));
    static SHAKE: RefCell<ShakeDetector> = RefCell::new(ShakeDetector::new(ShakeConfig::default()));
    /// Fan state seen on the previous move, to start each mode with fresh detectors.
    static WAS_OPEN: Cell<bool> = const { Cell::new(false) };
    static LAST_REJECT_LOG: Cell<u32> = const { Cell::new(0) };
    static OPEN_LOOPS: RefCell<LoopCounter> =
        RefCell::new(LoopCounter::new(OPEN_LOOP_COUNT, TOGGLE_LOOP_GAP_MS, 0));
    static TOGGLE_LOOPS: RefCell<LoopCounter> =
        RefCell::new(LoopCounter::new(TOGGLE_LOOP_COUNT, TOGGLE_LOOP_GAP_MS, TOGGLE_COOLDOWN_MS));
    /// Cuts ordinary movement into strokes, matched against recorded gestures.
    /// No button is involved: a quick stroke that stops is a candidate.
    static STROKES: RefCell<Segmenter> = RefCell::new(Segmenter::new(SegmentConfig::default()));
    static LAST_FIRE: Cell<u32> = const { Cell::new(0) };
    static LAST_MISS_LOG: Cell<u32> = const { Cell::new(0) };
    /// A drawing in progress in the recorder.
    static ARMED: RefCell<Option<Armed>> = const { RefCell::new(None) };
    /// The left press that started a drawing was swallowed, so its release is too.
    static LEFT_TAKEN: Cell<bool> = const { Cell::new(false) };
    /// Alt+wheel steps taken while Alt is held: a masking key was sent so
    /// letting Alt go doesn't open the app's menu bar.
    static ALT_MASKED: Cell<bool> = const { Cell::new(false) };
    /// Wheel movement toward the next tiling step (high-resolution wheels send less than a notch).
    static WHEEL_SUM: Cell<i32> = const { Cell::new(0) };
    /// A press on a seam between docked windows, over the desktop, and
    /// where the pointer last was during it.
    static SEAM_PRESS: Cell<bool> = const { Cell::new(false) };
    static SEAM_LAST: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
    /// Left Ctrl is really held (not the one AltGr sends along).
    static REAL_LCTRL: Cell<bool> = const { Cell::new(false) };
    /// Which keys are the open surface's, and which StackFan owns until
    /// they're released (see key_gate).
    static ROUTER: RefCell<Router> = const { RefCell::new(Router::new()) };
    /// Left and right pressed together, then a swipe, and the held events on
    /// their way back out (see chord.rs).
    static GATE: RefCell<Gate> = RefCell::new(Gate::new());
    static CLOCK: std::time::Instant = std::time::Instant::now();
    /// The high-resolution timer for held presses (null if Windows has none).
    static HOLD_TIMER: Cell<HANDLE> = const { Cell::new(null_mut()) };
}

/// Posted to the hook thread by the replay thread: the batch it was handed is sent.
const WM_CHORD_SENT: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 0x40;
/// A batch still not sent after this long (ms) is given up on, so a lost
/// message can't leave the mouse swallowed.
const IN_FLIGHT_LIMIT_MS: u32 = 500;
/// Batches of held events for the replay thread.
static REPLAYER: Mutex<Option<std::sync::mpsc::Sender<Vec<chord::Event>>>> = Mutex::new(None);

/// `dwExtraInfo` on the presses and moves StackFan sends again after holding
/// them for a chord, so the hook lets them through ("SFCH").
const REPLAYED: usize = 0x5346_4348;

pub fn start(control: HWND) {
    CONTROL.store(control as usize, Ordering::SeqCst);
    std::thread::Builder::new()
        .name("input-hooks".into())
        .spawn(|| unsafe {
            start_replayer(GetCurrentThreadId());
            let hinst = GetModuleHandleW(null());
            let mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), hinst, 0);
            let keys = SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_proc), hinst, 0);
            if mouse.is_null() || keys.is_null() {
                log!("failed to install input hooks (error {})", GetLastError());
            }
            corner::start_raw_input();
            SetTimer(null_mut(), 0, STROKE_TICK_MS, Some(stroke_tick));
            // A held press goes out on a high-resolution timer: a plain one
            // fires on the 15.6 ms system tick, adding up to that to every click.
            let hold = CreateWaitableTimerExW(null(), null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS);
            HOLD_TIMER.set(hold);
            let handles = [hold];
            let count = if hold.is_null() { 0 } else { 1 };
            let mut msg: MSG = zeroed();
            loop {
                let woke = MsgWaitForMultipleObjectsEx(count, handles.as_ptr(), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                if count == 1 && woke == WAIT_OBJECT_0 {
                    chord_due();
                }
                while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    if msg.message == WM_QUIT {
                        return;
                    }
                    if msg.hwnd.is_null() && msg.message == WM_CHORD_SENT {
                        GATE.with_borrow_mut(|g| g.sent());
                        flush_replay();
                        continue;
                    }
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        })
        .expect("spawn input hook thread");
}

pub fn set_fan_open(open: bool) {
    if open && !FAN_OPEN.load(Ordering::SeqCst) {
        surface_opened();
    }
    FAN_OPEN.store(open, Ordering::SeqCst);
}

pub fn set_launcher_open(open: bool) {
    if open && !LAUNCHER_OPEN.load(Ordering::SeqCst) {
        surface_opened();
    }
    LAUNCHER_OPEN.store(open, Ordering::SeqCst);
}

/// A surface that takes keys just opened (the tiling overview calls this;
/// the fan and launcher do through `set_*_open`).
pub fn surface_opened() {
    let now = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount() };
    let fg = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
    SURFACE_OPENED_AT.store(now as usize, Ordering::SeqCst);
    SURFACE_FOREGROUND.store(fg as usize, Ordering::SeqCst);
    SURFACE_EPOCH.fetch_add(1, Ordering::SeqCst);
}

/// The surface that takes keys now, if any. The launcher and the fan never
/// show together; the overview comes last.
fn active_surface() -> Option<Surface> {
    if LAUNCHER_OPEN.load(Ordering::SeqCst) {
        Some(Surface::Launcher)
    } else if FAN_OPEN.load(Ordering::SeqCst) {
        Some(Surface::Fan)
    } else if crate::tiling::enabled() && crate::tiling::view_open() {
        Some(Surface::Overview)
    } else {
        None
    }
}

/// The focus is still where the surface opened, or StackFan's own; or that
/// window went away (closed with `x`) and Windows focused the next one,
/// which is then where the focus counts as being.
fn focus_ours() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId, IsWindow};
    let fg = unsafe { GetForegroundWindow() };
    let recorded = SURFACE_FOREGROUND.load(Ordering::SeqCst) as HWND;
    let mut pid = 0;
    if !fg.is_null() {
        unsafe { GetWindowThreadProcessId(fg, &mut pid) };
    }
    let alive = !recorded.is_null() && unsafe { IsWindow(recorded) } != 0;
    match crate::key_gate::focus(fg as isize, recorded as isize, pid == std::process::id(), alive) {
        Focus::Ours => true,
        Focus::Reanchor => {
            SURFACE_FOREGROUND.store(fg as usize, Ordering::SeqCst);
            true
        }
        Focus::Other => false,
    }
}

/// The fan or the launcher is showing.
fn overlay_open() -> bool {
    FAN_OPEN.load(Ordering::SeqCst) || LAUNCHER_OPEN.load(Ordering::SeqCst)
}

pub fn set_recorder_open(open: bool) {
    RECORDER_OPEN.store(open, Ordering::SeqCst);
    if !open {
        set_recording(None);
        set_record_keys(false);
    }
}

/// Starts (with the box to draw in) or stops taking drawings for the recorder.
pub fn set_recording(area: Option<RECT>) {
    if let Ok(mut b) = RECORD_BOX.lock() {
        *b = area;
    }
    set_trail(Vec::new());
}

pub fn set_record_keys(on: bool) {
    RECORD_KEYS.store(on, Ordering::SeqCst);
}

/// The drawing in progress in the recorder, in screen coordinates.
pub fn record_trail() -> Vec<(i32, i32)> {
    TRAIL.lock().map(|t| t.clone()).unwrap_or_default()
}

/// The last drawing finished in the recorder.
pub fn take_recorded() -> Option<Vec<P>> {
    RECORDED.lock().ok()?.take()
}

fn record_box() -> Option<RECT> {
    RECORD_BOX.lock().ok().and_then(|b| *b)
}

fn in_record_box(x: i32, y: i32) -> bool {
    record_box().is_some_and(|b| x >= b.left && x < b.right && y >= b.top && y < b.bottom)
}

fn set_trail(trail: Vec<(i32, i32)>) {
    if let Ok(mut t) = TRAIL.lock() {
        *t = trail;
    }
}

/// What came of a stroke that matched, or nearly matched, a recorded gesture.
#[derive(Clone, Debug)]
pub struct GestureResult {
    /// The path as drawn, in screen coordinates.
    pub path: Vec<(i32, i32)>,
    /// Every enabled gesture compared with it, best first.
    pub ranking: Vec<crate::gestures::Candidate>,
    /// The gesture that ran, if any.
    pub fired: Option<usize>,
    /// It matched, but too soon after the last one.
    pub cooling_down: bool,
    pub duration_ms: u32,
}

/// The last gesture's result, waiting for the UI thread.
static RESULT: Mutex<Option<GestureResult>> = Mutex::new(None);
/// While the Gesture Studio waits for a key combination.
static CAPTURE_KEYS: AtomicBool = AtomicBool::new(false);

/// The last gesture's result.
pub fn take_result() -> Option<GestureResult> {
    RESULT.lock().ok()?.take()
}

/// While on, the next key combination goes to the Gesture Studio.
pub fn set_capture_keys(on: bool) {
    CAPTURE_KEYS.store(on, Ordering::SeqCst);
}

/// Recorded gestures are matched while there are some and nothing else has the mouse.
fn gestures_ready() -> bool {
    !RECORDER_OPEN.load(Ordering::SeqCst) && !overlay_open() && !crate::gestures::active().is_empty()
}

/// A stroke ended: run the recorded gesture it matches. Near misses go to the
/// HUD too; anything further off was ordinary mouse use and is ignored.
fn on_stroke(path: Vec<P>, duration_ms: u32, t: u32) {
    let settings = crate::settings::get();
    let gestures = crate::gestures::active();
    let ranking = crate::gestures::rank(&path, &gestures, settings.tolerance);
    let Some(&best) = ranking.first() else { return };
    let label = gestures[best.index].action.label();
    let mut fired = None;
    let mut cooling_down = false;
    if best.matched() {
        if t.wrapping_sub(LAST_FIRE.get()) < settings.cooldown_ms {
            cooling_down = true;
            log!("gesture: \"{label}\" matched during the cooldown, ignored");
        } else {
            LAST_FIRE.set(t);
            fired = Some(best.index);
            log!("gesture: {label} (score {:.0}, needs {:.0})", best.score(), best.required());
        }
    } else {
        // Near misses help tuning; log them at most once a second.
        if best.distance <= best.threshold * 1.6 && t.wrapping_sub(LAST_MISS_LOG.get()) > 1000 {
            LAST_MISS_LOG.set(t);
            log!("stroke close to \"{label}\" (score {:.0}, needs {:.0})", best.score(), best.required());
        }
        if best.distance > best.threshold * NEAR_MISS {
            return;
        }
    }
    let result = GestureResult {
        path: path.iter().map(|&(x, y)| (x as i32, y as i32)).collect(),
        ranking,
        fired,
        cooling_down,
        duration_ms,
    };
    let &(x, y) = result.path.last().unwrap_or(&(0, 0));
    if let Ok(mut r) = RESULT.lock() {
        *r = Some(result);
    }
    post(WM_APP_GESTURE_DONE, 0, ((y as u16 as u32) << 16 | x as u16 as u32) as LPARAM);
}

/// Feeds ordinary movement to the stroke cutter.
fn track_stroke(x: i32, y: i32, t: u32) {
    if !gestures_ready() {
        STROKES.with_borrow_mut(|s| s.reset());
        return;
    }
    let done = STROKES.with_borrow_mut(|s| s.push(x, y, t).map(|p| (p, s.last_duration())));
    if let Some((path, ms)) = done {
        on_stroke(path, ms, t);
    }
}

/// The record button (or the left button in the box) went down: start a drawing.
fn start_drawing(x: i32, y: i32, t: u32, pen: Pen) {
    log!("recorder: drawing started at ({x}, {y})");
    ARMED.with_borrow_mut(|a| {
        *a = Some(Armed { since: t, pen, held: true, path: vec![(x as f32, y as f32)], moved: 0.0, last_move: t })
    });
    set_trail(vec![(x, y)]);
}

/// Hands a finished drawing to the recorder, or drops one too short to use.
fn end_drawing(armed: Armed) {
    set_trail(Vec::new());
    if armed.moved < RECORD_MIN_LENGTH || armed.path.len() < 6 {
        log!("recorder: drawing too short, dropped");
        return;
    }
    if let Ok(mut r) = RECORDED.lock() {
        *r = Some(armed.path);
    }
    post(WM_APP_RECORD_STROKE, 0, 0);
}

/// The button that started the drawing came up. In hold mode (or either
/// mode, after drawing) that ends it; after a plain click it ends when the
/// cursor rests, or at the next click.
fn release_drawing() {
    let mode = crate::settings::get().mode;
    let done = ARMED.with_borrow_mut(|a| {
        let armed = a.as_mut()?;
        armed.held = false;
        let drew = armed.moved >= HOLD_MIN_MOVE;
        if mode == Mode::Hold || (mode == Mode::Both && drew) { a.take() } else { None }
    });
    if let Some(armed) = done {
        end_drawing(armed);
    }
}

/// While drawing, every move is part of it.
fn track_drawing(x: i32, y: i32, t: u32) -> bool {
    let tracked = ARMED.with_borrow_mut(|a| {
        let Some(armed) = a.as_mut() else { return false };
        let p = (x as f32, y as f32);
        if let Some(&last) = armed.path.last() {
            armed.moved += (p.0 - last.0).hypot(p.1 - last.1);
        }
        armed.path.push(p);
        armed.last_move = t;
        true
    });
    if tracked && let Ok(mut trail) = TRAIL.lock() {
        trail.push((x, y));
    }
    tracked
}

/// Ends a clicked (not held) drawing once the cursor rests, and gives up on
/// one that never got drawn.
fn check_drawing(now: u32) {
    let settings = crate::settings::get();
    let done = ARMED.with_borrow_mut(|a| {
        let armed = a.as_ref()?;
        let resting = now.wrapping_sub(armed.last_move) >= settings.pause_ms;
        let ends_on_pause = !armed.held && settings.mode != Mode::Hold;
        if ends_on_pause && armed.moved >= RECORD_MIN_LENGTH && resting {
            return a.take();
        }
        let limit = if armed.held { ARMED_HOLD_TIMEOUT_MS } else { ARMED_TIMEOUT_MS };
        if now.wrapping_sub(armed.since) > limit && (armed.moved < HOLD_MIN_MOVE || resting) {
            return a.take();
        }
        None
    });
    if let Some(armed) = done {
        end_drawing(armed);
    }
}

/// Strokes end while the cursor rests, when no move events arrive; so do
/// clicked drawings in the recorder.
unsafe extern "system" fn stroke_tick(_: HWND, _: u32, _: usize, now: u32) {
    // A backstop, should the replay thread's answer get lost.
    if GATE.with_borrow(|g| g.in_flight_since()).is_some_and(|t| clock_ms().wrapping_sub(t) > IN_FLIGHT_LIMIT_MS) {
        log!("desktop swipe: a replay went unanswered");
        GATE.with_borrow_mut(|g| g.sent());
    }
    flush_replay();
    check_drawing(now);
    let done = STROKES.with_borrow_mut(|s| s.tick(now).map(|p| (p, s.last_duration())));
    if let Some((path, ms)) = done
        && gestures_ready()
    {
        on_stroke(path, ms, now);
    }
}

/// A press that starts a drawing, or ends one started with a click.
fn press_to_draw(x: i32, y: i32, t: u32, pen: Pen) {
    let clicked = ARMED.with_borrow_mut(|a| if a.as_ref().is_some_and(|a| !a.held) { a.take() } else { None });
    match clicked {
        Some(armed) => end_drawing(armed),
        None => start_drawing(x, y, t, pen),
    }
}

/// Whether a button message is the record button (from settings).
fn is_record_button(msg: u32, info: &MSLLHOOKSTRUCT) -> bool {
    let x = (info.mouseData >> 16) as u16;
    match crate::settings::get().trigger {
        Trigger::Button4 => matches!(msg, WM_XBUTTONDOWN | WM_XBUTTONUP) && x == XBUTTON1,
        Trigger::Button5 => matches!(msg, WM_XBUTTONDOWN | WM_XBUTTONUP) && x == XBUTTON2,
        Trigger::Middle => matches!(msg, WM_MBUTTONDOWN | WM_MBUTTONUP),
    }
}

pub fn fan_gesture_on() -> bool {
    FAN_GESTURE_ON.load(Ordering::SeqCst)
}

pub fn set_fan_gesture_on(on: bool) {
    FAN_GESTURE_ON.store(on, Ordering::SeqCst);
}

pub(crate) fn post(msg: u32, wparam: WPARAM, lparam: LPARAM) {
    unsafe { PostMessageW(CONTROL.load(Ordering::SeqCst) as HWND, msg, wparam, lparam) };
}

fn reset_detectors() {
    DETECTOR.with_borrow_mut(|d| d.reset());
    SHAKE.with_borrow_mut(|d| d.reset());
    OPEN_LOOPS.with_borrow_mut(|l| l.reset());
    TOGGLE_LOOPS.with_borrow_mut(|l| l.reset());
}

pub(crate) fn any_button_down() -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().any(|&vk| unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000 != 0)
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let info = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        let (x, y, t) = (info.pt.x, info.pt.y, info.time);
        // First, so a held press reaches everything below only once it's
        // known not to be a chord, as the replayed event.
        if let Some(r) = chord_mouse(wparam as u32, info) {
            return r;
        }
        if let Some(r) = tiling_mouse(wparam as u32, info) {
            return r;
        }
        if wparam as u32 == WM_MOUSEMOVE {
            corner::on_move(x, y);
            // A drawing in the recorder has the mouse to itself.
            if track_drawing(x, y, t) {
                return unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) };
            }
        }
        match wparam as u32 {
            // Ignore movement while dragging. The built-in gestures, each one
            // switched on or off in Gesture Studio: two clockwise loops open
            // the fan; while it (or the launcher) is open, a left-right shake closes
            // it; three counter-clockwise loops turn the fan gesture on or off.
            WM_MOUSEMOVE if !any_button_down() => {
                // The recorder has the mouse to itself.
                if RECORDER_OPEN.load(Ordering::SeqCst) {
                    return unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) };
                }
                let open = overlay_open();
                if open != WAS_OPEN.replace(open) {
                    reset_detectors();
                }
                let builtin = crate::settings::get().builtin;
                if open {
                    if builtin[Builtin::CloseShake.index()]
                        && SHAKE.with_borrow_mut(|d| d.push(info.pt.x, info.pt.y, info.time))
                    {
                        log!("shake at ({}, {}): closing", info.pt.x, info.pt.y);
                        post(WM_APP_CANCEL, 0, 0);
                    }
                    return unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) };
                }
                track_stroke(x, y, t);
                let (open_on, toggle_on) = (builtin[Builtin::OpenLoop.index()], builtin[Builtin::ToggleLoops.index()]);
                if !open_on && !toggle_on {
                    return unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) };
                }
                let (hit, rejected) = DETECTOR.with_borrow_mut(|d| (d.push(info.pt.x, info.pt.y, info.time), d.take_rejection()));
                // A rejected loop is re-checked on every move, so log it at most once a second.
                if let Some(r) = rejected
                    && info.time.wrapping_sub(LAST_REJECT_LOG.get()) > 1000
                {
                    LAST_REJECT_LOG.set(info.time);
                    log!("loop not accepted: {r}");
                }
                if let Some(c) = hit {
                    log!("circle at ({}, {}) r={} clockwise={}", c.cx, c.cy, c.radius, c.clockwise);
                    let (wp, lp) = (info.pt.x as isize as WPARAM, info.pt.y as isize);
                    if c.clockwise {
                        TOGGLE_LOOPS.with_borrow_mut(|l| l.reset());
                        if open_on && fan_gesture_on() {
                            let (fire, count) = OPEN_LOOPS.with_borrow_mut(|l| (l.push(info.time), l.count()));
                            if fire {
                                post(WM_APP_GESTURE, c.cx as isize as WPARAM, c.cy as isize);
                            } else if count > 0 {
                                log!("open loop {count} of {OPEN_LOOP_COUNT}");
                            }
                        }
                    } else if toggle_on {
                        OPEN_LOOPS.with_borrow_mut(|l| l.reset());
                        let (fire, count) = TOGGLE_LOOPS.with_borrow_mut(|l| (l.push(info.time), l.count()));
                        if fire {
                            post(WM_APP_TOGGLE_FAN, wp, lp);
                        } else if count > 0 {
                            log!("toggle loop {count} of {TOGGLE_LOOP_COUNT}");
                        }
                    }
                }
            }
            // While the recorder is open, the record button belongs to it
            // (and never goes Back in a browser behind it): a press starts a
            // drawing, or ends a clicked one. Outside the recorder it's left alone.
            m @ (WM_XBUTTONDOWN | WM_MBUTTONDOWN) if RECORDER_OPEN.load(Ordering::SeqCst) && is_record_button(m, info) => {
                if record_box().is_some() {
                    press_to_draw(x, y, t, Pen::Button);
                }
                return 1;
            }
            m @ (WM_XBUTTONUP | WM_MBUTTONUP) if RECORDER_OPEN.load(Ordering::SeqCst) && is_record_button(m, info) => {
                if ARMED.with_borrow(|a| a.as_ref().is_some_and(|a| a.pen == Pen::Button)) {
                    release_drawing();
                }
                return 1;
            }
            // So does a left press inside the box.
            WM_LBUTTONDOWN if in_record_box(x, y) => {
                press_to_draw(x, y, t, Pen::Left);
                LEFT_TAKEN.set(true);
                return 1;
            }
            WM_LBUTTONUP if LEFT_TAKEN.replace(false) => {
                if ARMED.with_borrow(|a| a.as_ref().is_some_and(|a| a.pen == Pen::Left)) {
                    release_drawing();
                }
                return 1;
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                reset_detectors();
                STROKES.with_borrow_mut(|s| s.reset());
                if ARMED.with_borrow_mut(|a| a.take()).is_some() {
                    set_trail(Vec::new());
                }
                corner::on_button_down();
            }
            _ => {}
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}

unsafe extern "system" fn key_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let info = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        let vk = info.vkCode as usize & 0xFF;
        let down = matches!(wparam as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        if !down && ROUTER.with_borrow_mut(|r| r.up(vk)) {
            return 1;
        }
        if !down && matches!(vk as u16, VK_MENU | VK_LMENU | VK_RMENU) {
            ALT_MASKED.set(false);
        }
        // AltGr sends a left Ctrl along with scan code 0x21D; that one isn't pressed.
        if vk as u16 == VK_LCONTROL && info.scanCode != 0x21D {
            REAL_LCTRL.set(down);
        }
        // The Gesture Studio waiting for a key combination gets the next one.
        if down && CAPTURE_KEYS.load(Ordering::SeqCst) && (vk as u16 == VK_ESCAPE || !is_modifier(vk as u16)) {
            let mods = if vk as u16 == VK_ESCAPE { 0 } else { modifiers() };
            CAPTURE_KEYS.store(false, Ordering::SeqCst);
            post(WM_APP_RECORD_KEY, vk, mods as LPARAM);
            take(vk);
            return 1;
        }
        // The recorder takes Esc, and while it waits for a key combination,
        // the combination's key (the modifiers pass through so they can be read).
        if down && RECORDER_OPEN.load(Ordering::SeqCst) {
            let capture = RECORD_KEYS.load(Ordering::SeqCst) && !is_modifier(vk as u16);
            if vk as u16 == VK_ESCAPE || capture {
                let mods = if vk as u16 == VK_ESCAPE { 0 } else { modifiers() };
                post(WM_APP_RECORD_KEY, vk, mods as LPARAM);
                take(vk);
                return 1;
            }
        }
        // Tiling's shortcuts, after the recorder (which may be waiting for one
        // of these combinations).
        if down && tiling_key(vk as u16) {
            take(vk);
            return 1;
        }
        // An open surface (launcher, fan, overview) takes its plain keys, the
        // ones the gate says the user meant for it. Shortcuts with Ctrl, Alt
        // or Win still reach Windows.
        if down && surface_key(vk, info.time) {
            return 1;
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}

/// Pressing left and right together, then swiping (see chord.rs). Some(result)
/// when the event was taken. Events from other programs (and StackFan's own
/// replays) pass straight on, so automation and remote input are never held.
fn chord_mouse(msg: u32, info: &MSLLHOOKSTRUCT) -> Option<LRESULT> {
    let kind = match msg {
        WM_LBUTTONDOWN => Kind::Down(Button::Left),
        WM_RBUTTONDOWN => Kind::Down(Button::Right),
        WM_LBUTTONUP => Kind::Up(Button::Left),
        WM_RBUTTONUP => Kind::Up(Button::Right),
        WM_MOUSEMOVE => Kind::Move,
        m => Kind::Other(m),
    };
    let absolute = kind == Kind::Move && corner::absolute_mouse();
    let (x, y, data, stamp) = (info.pt.x, info.pt.y, info.mouseData, info.time);
    let event = chord::Event { kind, x, y, t: clock_ms(), stamp, data, absolute };
    // StackFan's own replays and other programs' input pass, but the gate
    // still sees where they leave the cursor.
    let replayed = info.dwExtraInfo == REPLAYED || (info.flags & LLMHF_INJECTED != 0 && !simulated(info));
    let out = GATE.with_borrow_mut(|g| {
        g.on_event(event, replayed, || match kind {
            Kind::Down(b) => (chord_may_start(b), dpi_scale(x, y)),
            _ => (false, 1.0),
        })
    });
    if let Some(ms) = out.arm {
        // A press is held: hand it back if the other button doesn't follow.
        arm_hold_timer(ms);
    }
    if out.chord_started {
        // Like any click, a chord starts the loop counts over.
        reset_detectors();
        STROKES.with_borrow_mut(|s| s.reset());
        corner::on_button_down();
    }
    flush_replay();
    match out.hook {
        Hook::Pass => None,
        Hook::Take => Some(1),
        Hook::Switch(side) => {
            // Only posts: the action runs on the UI thread, never in here.
            match chord::dispatch(side, crate::tiling::enabled()) {
                Dispatch::Desktop(side) => {
                    log!("desktop swipe: to the {side:?}");
                    post(WM_APP_SWITCH_DESKTOP, side as usize, 0);
                }
                Dispatch::Overview => {
                    log!("desktop swipe: up, the overview");
                    crate::tiling::post_cmd(crate::tiling::Cmd::OpenOverview, crate::tiling::pack(x, y));
                }
                Dispatch::CloseFocused => {
                    // Focus as it is now, while the chord holds every click
                    // back; the UI thread closes it only if it still has focus.
                    let fg = unsafe { GetForegroundWindow() } as isize;
                    log!("desktop swipe: down, close the focused window");
                    post(WM_APP_CHORD_CLOSE, crate::tiling::pack(x, y) as WPARAM, fg);
                }
                Dispatch::Nothing => log!("desktop swipe: up, but tiling is off"),
            }
            Some(1)
        }
    }
}

/// Whether a press of `b` may wait for the other button: the gesture is on,
/// `b` is the button that goes first (only right, by default), nothing else
/// has the mouse, and Windows doesn't already have the other
/// button down (a drag in progress, say).
fn chord_may_start(b: Button) -> bool {
    let other = if b == Button::Left { VK_RBUTTON } else { VK_LBUTTON };
    let s = crate::settings::get();
    s.builtin_on(Builtin::DesktopSwipe)
        && s.swipe_order.holds(b == Button::Left)
        && !RECORDER_OPEN.load(Ordering::SeqCst)
        && !overlay_open()
        && !crate::tiling::view_open()
        && unsafe { GetAsyncKeyState(other as i32) } as u16 & 0x8000 == 0
}

/// Milliseconds on a finer clock than the hook's own times, which step in
/// 15.6 ms ticks: too coarse to time the chord.
fn clock_ms() -> u32 {
    CLOCK.with(|c| c.elapsed().as_millis() as u32)
}

/// Calls chord_due in `ms`.
fn arm_hold_timer(ms: u32) {
    let hold = HOLD_TIMER.get();
    if hold.is_null() {
        unsafe { SetTimer(null_mut(), 0, ms, Some(chord_tick)) };
    } else {
        // Negative: relative, in 100 ns units.
        let due = -(ms as i64) * 10_000;
        unsafe { SetWaitableTimer(hold, &due, 0, None, null(), 0) };
    }
}

/// The plain timer, when there's no high-resolution one.
unsafe extern "system" fn chord_tick(_: HWND, _: u32, id: usize, _: u32) {
    unsafe { KillTimer(null_mut(), id) };
    chord_due();
}

/// A held press's time may be up. If the timer fired a little early, it
/// looks again shortly.
fn chord_due() {
    let again = GATE.with_borrow_mut(|g| g.tick(clock_ms()));
    if let Some(ms) = again {
        arm_hold_timer(ms);
    }
    flush_replay();
}

/// Hands the waiting held events to the replay thread, unless it's still
/// sending the last batch (then they follow when it's done).
fn flush_replay() {
    let Some(events) = GATE.with_borrow_mut(|g| g.take_batch(clock_ms())) else { return };
    let sender = REPLAYER.lock().ok().and_then(|r| r.clone());
    if sender.is_none_or(|s| s.send(events).is_err()) {
        GATE.with_borrow_mut(|g| g.sent());
        log!("desktop swipe: no replay thread; held events dropped");
    }
}

/// Starts the thread that sends held events again. Not the hook thread:
/// SendInput there waits for the hook to answer for the events it sends,
/// which it can't until SendInput returns, so Windows gives up on the hook
/// (after 300 ms in tests) and lets later events through first.
fn start_replayer(hook_thread: u32) {
    let (sender, batches) = std::sync::mpsc::channel::<Vec<chord::Event>>();
    if let Ok(mut r) = REPLAYER.lock() {
        *r = Some(sender);
    }
    std::thread::Builder::new()
        .name("chord-replay".into())
        .spawn(move || {
            for events in batches {
                send_events(&events);
                unsafe { PostThreadMessageW(hook_thread, WM_CHORD_SENT, 0, 0) };
            }
        })
        .expect("spawn chord replay thread");
}

/// Sends held events again, in order and with their own times, marked so the
/// hook lets them through. Moves go to where the cursor was headed; presses
/// and releases happen wherever those moves left it.
fn send_events(events: &[chord::Event]) {
    let (vx, vy) = unsafe { (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN)) };
    let (vw, vh) = unsafe { (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN)) };
    let inputs: Vec<INPUT> = events
        .iter()
        .map(|e| {
            let wheel = (e.data >> 16) as u16 as i16 as i32;
            let (flags, data) = match e.kind {
                Kind::Down(Button::Left) => (MOUSEEVENTF_LEFTDOWN, 0),
                Kind::Up(Button::Left) => (MOUSEEVENTF_LEFTUP, 0),
                Kind::Down(Button::Right) => (MOUSEEVENTF_RIGHTDOWN, 0),
                Kind::Up(Button::Right) => (MOUSEEVENTF_RIGHTUP, 0),
                Kind::Move => (MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, 0),
                Kind::Other(WM_MBUTTONDOWN) => (MOUSEEVENTF_MIDDLEDOWN, 0),
                Kind::Other(WM_MBUTTONUP) => (MOUSEEVENTF_MIDDLEUP, 0),
                Kind::Other(WM_XBUTTONDOWN) => (MOUSEEVENTF_XDOWN, wheel),
                Kind::Other(WM_XBUTTONUP) => (MOUSEEVENTF_XUP, wheel),
                Kind::Other(WM_MOUSEWHEEL) => (MOUSEEVENTF_WHEEL, wheel),
                Kind::Other(WM_MOUSEHWHEEL) => (MOUSEEVENTF_HWHEEL, wheel),
                Kind::Other(_) => (0, 0),
            };
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: normalized(e.x - vx, vw),
                        dy: normalized(e.y - vy, vh),
                        mouseData: data as u32,
                        dwFlags: flags,
                        time: e.stamp,
                        dwExtraInfo: REPLAYED,
                    },
                },
            }
        })
        .collect();
    let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        log!("desktop swipe: a held click was blocked (an elevated window may have focus)");
    }
}

/// SendInput's 0-65535 absolute coordinate for pixel `p` of `size`. Windows
/// maps a coordinate n to pixel n * size / 65536, rounded down; this is the
/// smallest n that lands on `p`.
pub(crate) fn normalized(p: i32, size: i32) -> i32 {
    if size <= 0 {
        return 0;
    }
    ((p as i64 * 65536 + size as i64 - 1) / size as i64) as i32
}

/// The DPI scale of the monitor at screen point (x, y).
fn dpi_scale(x: i32, y: i32) -> f32 {
    let (mut dx, mut dy) = (96u32, 96u32);
    unsafe { GetDpiForMonitor(MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST), MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
    dx.max(96) as f32 / 96.0
}

/// Test input that stands in for a real mouse (see chord_fixture.rs).
#[cfg(test)]
fn simulated(info: &MSLLHOOKSTRUCT) -> bool {
    info.dwExtraInfo == crate::chord_fixture::SIMULATED
}

#[cfg(not(test))]
fn simulated(_: &MSLLHOOKSTRUCT) -> bool {
    false
}

/// Tiling's mouse input: Alt+wheel over arranged windows steps in and out,
/// and a press on the desktop between two docked windows drags their seam.
/// Some(result) when the event was taken.
fn tiling_mouse(msg: u32, info: &MSLLHOOKSTRUCT) -> Option<LRESULT> {
    use crate::tiling::{self, Cmd};
    if !tiling::BUILT {
        return None;
    }
    let (x, y) = (info.pt.x, info.pt.y);
    use crate::tiling_drag::{Button, seam_step};
    let button = match msg {
        WM_LBUTTONDOWN => Some(Button::Down),
        WM_MOUSEMOVE => Some(Button::Move),
        WM_LBUTTONUP => Some(Button::Up),
        _ => None,
    };
    if let Some(b) = button {
        let on_seam = b == Button::Down
            && tiling::enabled()
            && !RECORDER_OPEN.load(Ordering::SeqCst)
            && tiling::seam_at(x, y)
            && desktop_at(x, y);
        let step = seam_step(SEAM_PRESS.get(), b, on_seam);
        SEAM_PRESS.set(step.pressed);
        if step.finish_stale {
            // Its release never came: the seam stays where it was last dragged.
            let (lx, ly) = SEAM_LAST.get();
            tiling::post_cmd(Cmd::SeamUp, tiling::pack(lx, ly));
        }
        if step.send.is_some() {
            SEAM_LAST.set((x, y));
        }
        match step.send {
            Some(Button::Down) => tiling::post_cmd(Cmd::SeamDown, tiling::pack(x, y)),
            Some(Button::Move) => tiling::post_cmd(Cmd::SeamMove, tiling::pack(x, y)),
            Some(Button::Up) => tiling::post_cmd(Cmd::SeamUp, tiling::pack(x, y)),
            None => {}
        }
        return step.take.then_some(1);
    }
    match msg {
        WM_MOUSEWHEEL if tiling::enabled() && !tiling::view_open() && alt_only() && tiling::arranged_at(x, y) => {
            let delta = (info.mouseData >> 16) as u16 as i16 as i32;
            let sum = WHEEL_SUM.get() + delta;
            if sum.abs() >= WHEEL_DELTA as i32 {
                WHEEL_SUM.set(0);
                if !ALT_MASKED.replace(true) {
                    // Alt pressed and released alone opens the menu bar; this
                    // makes it a combination instead.
                    corner::send_keys(&[corner::key(0xE8, false), corner::key(0xE8, true)]);
                }
                tiling::post_cmd(if sum > 0 { Cmd::StepIn } else { Cmd::StepOut }, tiling::pack(x, y));
            } else {
                WHEEL_SUM.set(sum);
            }
            Some(1)
        }
        _ => None,
    }
}

/// Ctrl+Alt is really AltGr: right Alt without a Ctrl that was pressed.
fn altgr() -> bool {
    let held = |vk: u16| unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000 != 0;
    crate::tiling_drag::altgr_alone(held(VK_RMENU), REAL_LCTRL.get(), held(VK_RCONTROL))
}

/// Alt held, without Ctrl, Shift or Win.
fn alt_only() -> bool {
    let held = |vk: u16| unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000 != 0;
    held(VK_MENU) && !held(VK_CONTROL) && !held(VK_SHIFT) && !held(VK_LWIN) && !held(VK_RWIN)
}

/// The desktop (not a window) is under screen point (x, y).
fn desktop_at(x: i32, y: i32) -> bool {
    crate::stack::window_at(x, y).is_some_and(|h| matches!(crate::win::class_name(h).as_str(), "Progman" | "WorkerW"))
}

/// Tiling's keys. True when the key was taken.
fn tiling_key(vk: u16) -> bool {
    use crate::tiling::{self, Cmd};
    if !tiling::BUILT {
        return false;
    }
    if vk == VK_ESCAPE {
        tiling::note_escape();
    }
    if !tiling::enabled() {
        return false;
    }
    let held = |vk: u16| unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000 != 0;
    let (ctrl, alt, shift, win) = (held(VK_CONTROL), held(VK_MENU), held(VK_SHIFT), held(VK_LWIN) || held(VK_RWIN));
    if !(ctrl && alt) || shift || win {
        return false;
    }
    let mut pt = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt) };
    let at = tiling::pack(pt.x, pt.y);
    let cmd = match vk {
        VK_SPACE => Cmd::Overview,
        0x46 /* F */ if tiling::anything_arranged() => Cmd::FloatAll,
        VK_UP if tiling::foreground_arranged() || tiling::view_open() => Cmd::KeyStepOut,
        VK_DOWN if tiling::foreground_arranged() || tiling::view_open() => Cmd::KeyStepIn,
        VK_RETURN if tiling::foreground_arranged() => Cmd::Focus,
        VK_BACK if tiling::foreground_arranged() => Cmd::Back,
        // Works whatever tiling thinks is going on (a stale drag included);
        // AltGr+R types a character on some layouts and is left alone.
        0x52 /* R */ if tiling::refresh_applies() && !altgr() => Cmd::Refresh,
        _ => return false,
    };
    tiling::post_cmd(cmd, at);
    true
}

/// A key StackFan took for itself: its autorepeat and key-up are swallowed
/// too, and it doesn't count as typing into an app.
fn take(vk: usize) {
    ROUTER.with_borrow_mut(|r| r.taken(vk));
}

/// Hands a key to the open surface if it's the surface's, and keeps keys
/// StackFan took until they're released (see key_gate). True when swallowed.
fn surface_key(vk: usize, time: u32) -> bool {
    let surface = active_surface();
    let opening = surface.map(|_| Opening {
        epoch: SURFACE_EPOCH.load(Ordering::SeqCst),
        at: SURFACE_OPENED_AT.load(Ordering::SeqCst) as u32,
    });
    let claimed = surface.is_some_and(|s| vim_input::claims(s, vk as u16)) && !modifier_down();
    let focus = surface.is_none() || focus_ours();
    let decision = ROUTER.with_borrow_mut(|r| r.down(vk, time, opening, claimed, is_modifier(vk as u16), focus));
    match (decision, surface) {
        (Decision::Forward { repeat }, Some(s)) => {
            let shift = unsafe { GetAsyncKeyState(VK_SHIFT as i32) } as u16 & 0x8000 != 0;
            let packed = vim_input::pack(vk as u16, repeat, shift);
            match s {
                Surface::Overview => crate::tiling::post_cmd(crate::tiling::Cmd::ViewKey, packed),
                _ => post(WM_APP_VIM_KEY, s as usize, packed),
            }
            true
        }
        (Decision::Lost { swallow }, _) => {
            log!("focus left the open surface: closing it");
            post(WM_APP_VIM_LOST, 0, 0);
            swallow
        }
        (Decision::Swallow | Decision::Forward { .. }, _) => true,
        (Decision::Pass, _) => false,
    }
}

fn is_modifier(vk: u16) -> bool {
    [VK_SHIFT, VK_LSHIFT, VK_RSHIFT, VK_CONTROL, VK_LCONTROL, VK_RCONTROL, VK_MENU, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN]
        .contains(&vk)
}

/// The modifiers held now, as gestures::MOD_* bits.
fn modifiers() -> u8 {
    use crate::gestures::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_WIN};
    let held = |vk: u16| unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000 != 0;
    let mut m = 0;
    if held(VK_CONTROL) {
        m |= MOD_CTRL;
    }
    if held(VK_MENU) {
        m |= MOD_ALT;
    }
    if held(VK_SHIFT) {
        m |= MOD_SHIFT;
    }
    if held(VK_LWIN) || held(VK_RWIN) {
        m |= MOD_WIN;
    }
    m
}

fn modifier_down() -> bool {
    [VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN].iter().any(|&vk| unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000 != 0)
}

/// A build without the `tiling` feature leaves the input hooks' tiling paths,
/// and the tiling engine behind them, inert. Hidden test-owned windows only.
#[cfg(all(test, not(feature = "tiling")))]
mod shelved_tiling {
    use super::*;
    use crate::tiling;
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MOVESIZEEND,
        EVENT_SYSTEM_MOVESIZESTART, GetWindowRect, IsWindowVisible, WS_OVERLAPPEDWINDOW,
    };

    fn hidden_window() -> HWND {
        let class = crate::win::wide("STATIC");
        let h = unsafe {
            CreateWindowExW(0, class.as_ptr(), null(), WS_OVERLAPPEDWINDOW, 100, 100, 400, 300, null_mut(), null_mut(), GetModuleHandleW(null()), null())
        };
        assert!(!h.is_null());
        h
    }

    fn rect(h: HWND) -> (i32, i32, i32, i32) {
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        unsafe { GetWindowRect(h, &mut r) };
        (r.left, r.top, r.right, r.bottom)
    }

    #[test]
    fn tiling_is_off_even_when_settings_turn_it_on() {
        assert!(!tiling::BUILT);
        // An existing install's settings.txt keeps its choice, but it's ignored.
        let on = crate::settings::Settings { tiling: true, ..crate::settings::Settings::default() };
        assert!(on.tiling);
        assert!(!tiling::enabled());
    }

    #[test]
    fn startup_creates_no_tiling_host_and_titlebar_drags_pass_through() {
        unsafe { tiling::init(GetModuleHandleW(null())) };
        assert!(tiling::host_here().is_null(), "no host window, so no WinEvent hooks or timers");
        let h = hidden_window();
        let before = rect(h);
        for ev in [EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MOVESIZESTART, EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_MOVESIZEEND] {
            tiling::on_win_event(ev, h as isize);
        }
        tiling::float_everything();
        assert!(!tiling::dragging() && !tiling::is_dragging_here());
        assert!(!tiling::view_open() && !tiling::view_is_open_here());
        assert!(tiling::arrangement_slots().is_empty());
        assert_eq!(rect(h), before, "the window was neither moved nor resized");
        assert_eq!(unsafe { IsWindowVisible(h) }, 0);
        unsafe { DestroyWindow(h) };
    }

    #[test]
    fn tiling_shortcuts_reach_windows() {
        // Ctrl+Alt+Space / F / Enter / Backspace / Up / Down, Esc: none taken.
        for vk in [VK_SPACE, 0x46, VK_RETURN, VK_BACK, VK_UP, VK_DOWN, VK_ESCAPE, 0x52] {
            assert!(!tiling_key(vk), "vk {vk:#x} was taken");
        }
    }

    #[test]
    fn tiling_mouse_input_passes_through() {
        let mut info: MSLLHOOKSTRUCT = unsafe { zeroed() };
        info.pt = POINT { x: 200, y: 200 };
        info.mouseData = (WHEEL_DELTA as u32) << 16; // Alt+wheel
        // Even a seam press left over from somewhere goes through.
        SEAM_PRESS.set(true);
        for msg in [WM_MOUSEWHEEL, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_LBUTTONUP] {
            assert!(tiling_mouse(msg, &info).is_none(), "msg {msg:#x} was taken");
        }
        SEAM_PRESS.set(false);
        assert_eq!(WHEEL_SUM.get(), 0);
    }
}
