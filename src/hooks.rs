//! Global low-level mouse and keyboard hooks.
//!
//! They run on their own thread so a slow UI frame, or a call that blocks on a
//! hung app, never delays system input. Windows silently removes low-level hooks
//! that respond too slowly.

use std::cell::{Cell, RefCell};
use std::mem::zeroed;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_BACK, VK_CONTROL, VK_ESCAPE, VK_LBUTTON, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_MBUTTON, VK_MENU, VK_RBUTTON, VK_RCONTROL, VK_RETURN, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SPACE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, PostMessageW,
    SetTimer, SetWindowsHookExW, TranslateMessage, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_XBUTTONDOWN, WM_XBUTTONUP, XBUTTON1,
    XBUTTON2,
};

use crate::gesture::{CircleDetector, Config, ShakeConfig, ShakeDetector};
use crate::recognizer::{self, P, SegmentConfig, Segmenter};
use crate::settings::{Mode, Trigger};
use crate::{
    WM_APP_CANCEL, WM_APP_GESTURE, WM_APP_LAUNCHER, WM_APP_LAUNCHER_KEY, WM_APP_RECORD_KEY, WM_APP_RECORD_STROKE,
    WM_APP_GESTURE_ARMED, WM_APP_GESTURE_DONE, WM_APP_TOGGLE_FAN, corner, log,
};

/// The control window that receives gesture and cancel messages.
static CONTROL: AtomicUsize = AtomicUsize::new(0);
/// While the fan is open, Esc or a left-right shake closes it.
static FAN_OPEN: AtomicBool = AtomicBool::new(false);
/// While the taskbar launcher is open, the same Esc and shake close it.
static LAUNCHER_OPEN: AtomicBool = AtomicBool::new(false);
/// Whether a clockwise circle opens the fan. A counter-clockwise circle toggles it.
static FAN_GESTURE_ON: AtomicBool = AtomicBool::new(true);

/// While the gesture recorder is open, it gets Esc and nothing else reacts.
static RECORDER_OPEN: AtomicBool = AtomicBool::new(false);
/// While a gesture is being drawn: the box (screen coordinates) it must be
/// drawn in. Strokes inside it go to the recorder instead of being matched.
static RECORD_BOX: Mutex<Option<RECT>> = Mutex::new(None);
/// While the recorder waits for a key combination.
static RECORD_KEYS: AtomicBool = AtomicBool::new(false);
/// The stroke being drawn in the recorder's box, for its trail.
static TRAIL: Mutex<Vec<(i32, i32)>> = Mutex::new(Vec::new());
/// A stroke finished in the recorder's box, waiting for the UI thread.
static RECORDED: Mutex<Option<Vec<P>>> = Mutex::new(None);

struct Armed {
    since: u32,
    held: bool,
    path: Vec<P>,
    moved: f32,
    last_move: u32,
}

/// Counter-clockwise loops this soon after a toggle are ignored, so circling a
/// second time doesn't flip it straight back.
const TOGGLE_LOCKOUT_MS: u32 = 1000;
/// Movement while holding the trigger that makes its release end the gesture
/// (less, and the press counts as a click).
const HOLD_MIN_MOVE: f32 = 30.0;
/// Give up on a gesture not drawn this soon after a click on the trigger, or
/// still held this long.
const ARMED_TIMEOUT_MS: u32 = 2500;
const ARMED_HOLD_TIMEOUT_MS: u32 = 6000;

/// How often a resting cursor is checked for the end of a stroke.
const STROKE_TICK_MS: u32 = 25;

thread_local! {
    static DETECTOR: RefCell<CircleDetector> = RefCell::new(CircleDetector::new(Config::default()));
    static SHAKE: RefCell<ShakeDetector> = RefCell::new(ShakeDetector::new(ShakeConfig::default()));
    /// Up-and-down shaking opens the taskbar launcher.
    static VSHAKE: RefCell<ShakeDetector> = RefCell::new(ShakeDetector::new(ShakeConfig::vertical()));
    /// Fan state seen on the previous move, to start each mode with fresh detectors.
    static WAS_OPEN: Cell<bool> = const { Cell::new(false) };
    static LAST_REJECT_LOG: Cell<u32> = const { Cell::new(0) };
    static LAST_TOGGLE: Cell<Option<u32>> = const { Cell::new(None) };
    /// Keys whose key-down went to the launcher; their key-ups are swallowed too.
    static SWALLOWED: RefCell<[bool; 256]> = const { RefCell::new([false; 256]) };
    /// Cuts movement into strokes, for recorded gestures and the recorder.
    /// Cuts the recorder's box movement into strokes. Nothing else can get
    /// mixed in there, so slow drawing counts too.
    static STROKES: RefCell<Segmenter> = RefCell::new(Segmenter::new(SegmentConfig {
        start_speed: 0.3,
        end_speed: 0.12,
        pause_ms: 180,
        max_ms: 5000,
        min_length: 100.0,
    }));
    static LAST_FIRE: Cell<u32> = const { Cell::new(0) };
    /// A gesture started with button 4, being drawn.
    static ARMED: RefCell<Option<Armed>> = const { RefCell::new(None) };
}

pub fn start(control: HWND) {
    CONTROL.store(control as usize, Ordering::SeqCst);
    std::thread::Builder::new()
        .name("input-hooks".into())
        .spawn(|| unsafe {
            let hinst = GetModuleHandleW(null());
            let mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), hinst, 0);
            let keys = SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_proc), hinst, 0);
            if mouse.is_null() || keys.is_null() {
                log!("failed to install input hooks (error {})", GetLastError());
            }
            corner::start_raw_input();
            SetTimer(null_mut(), 0, STROKE_TICK_MS, Some(stroke_tick));
            let mut msg: MSG = zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        })
        .expect("spawn input hook thread");
}

pub fn set_fan_open(open: bool) {
    FAN_OPEN.store(open, Ordering::SeqCst);
}

pub fn set_launcher_open(open: bool) {
    LAUNCHER_OPEN.store(open, Ordering::SeqCst);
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

/// Starts (with the box to draw in) or stops capturing strokes for the recorder.
pub fn set_recording(area: Option<RECT>) {
    if let Ok(mut b) = RECORD_BOX.lock() {
        *b = area;
    }
    if let Ok(mut t) = TRAIL.lock() {
        t.clear();
    }
}

pub fn set_record_keys(on: bool) {
    RECORD_KEYS.store(on, Ordering::SeqCst);
}

/// The stroke being drawn in the recorder's box, in screen coordinates.
pub fn record_trail() -> Vec<(i32, i32)> {
    TRAIL.lock().map(|t| t.clone()).unwrap_or_default()
}

/// The last stroke finished in the recorder's box.
pub fn take_recorded() -> Option<Vec<P>> {
    RECORDED.lock().ok()?.take()
}

fn record_box() -> Option<RECT> {
    RECORD_BOX.lock().ok().and_then(|b| *b)
}

/// A stroke drawn in the recorder's box: hand it to the UI thread.
fn on_recorded(path: Vec<P>) {
    if let Ok(mut r) = RECORDED.lock() {
        *r = Some(path);
    }
    if let Ok(mut trail) = TRAIL.lock() {
        trail.clear();
    }
    post(WM_APP_RECORD_STROKE, 0, 0);
}

/// What came of a gesture drawn after pressing the trigger button.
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
    /// Given up: the trigger was pressed but nothing was drawn.
    pub cancelled: bool,
    pub duration_ms: u32,
}

/// The path being drawn while armed (screen coordinates), for the HUD.
static ARMED_PATH: Mutex<Option<Vec<(i32, i32)>>> = Mutex::new(None);
/// The last gesture's result, waiting for the UI thread.
static RESULT: Mutex<Option<GestureResult>> = Mutex::new(None);
/// While the Gesture Studio waits for a key combination.
static CAPTURE_KEYS: AtomicBool = AtomicBool::new(false);

/// The path of the gesture being drawn, if one is.
pub fn armed_path() -> Option<Vec<(i32, i32)>> {
    ARMED_PATH.lock().ok()?.clone()
}

/// The last gesture's result.
pub fn take_result() -> Option<GestureResult> {
    RESULT.lock().ok()?.take()
}

/// While on, the next key combination goes to the Gesture Studio.
pub fn set_capture_keys(on: bool) {
    CAPTURE_KEYS.store(on, Ordering::SeqCst);
}

fn set_armed_path(path: Option<Vec<(i32, i32)>>) {
    if let Ok(mut p) = ARMED_PATH.lock() {
        *p = path;
    }
}

fn finish_gesture(result: GestureResult) {
    set_armed_path(None);
    let &(x, y) = result.path.last().unwrap_or(&(0, 0));
    if let Ok(mut r) = RESULT.lock() {
        *r = Some(result);
    }
    post(WM_APP_GESTURE_DONE, 0, ((y as u16 as u32) << 16 | x as u16 as u32) as LPARAM);
}

/// A gesture drawn after the trigger: rank every gesture against it and run
/// the best one that matches.
fn on_gesture(path: Vec<P>, since: u32, t: u32) {
    let settings = crate::settings::get();
    let gestures = crate::gestures::active();
    let ranking = crate::gestures::rank(&path, &gestures, settings.tolerance);
    let mut fired = ranking.first().filter(|c| c.matched()).map(|c| c.index);
    let cooling_down = fired.is_some() && t.wrapping_sub(LAST_FIRE.get()) < settings.cooldown_ms;
    match (fired, ranking.first()) {
        (Some(i), Some(c)) if !cooling_down => {
            LAST_FIRE.set(t);
            log!("gesture: {} (score {:.0}, needs {:.0})", gestures[i].action.label(), c.score(), c.required());
        }
        (Some(_), _) => {
            fired = None;
            log!("gesture: matched during the cooldown, ignored");
        }
        (None, Some(c)) => log!(
            "gesture not recognized: closest is \"{}\" (score {:.0}, needs {:.0})",
            gestures[c.index].action.label(),
            c.score(),
            c.required()
        ),
        (None, None) => log!("gesture not recognized: no enabled gestures of that size"),
    }
    finish_gesture(GestureResult {
        path: path.iter().map(|&(x, y)| (x as i32, y as i32)).collect(),
        ranking,
        fired,
        cooling_down,
        cancelled: false,
        duration_ms: t.wrapping_sub(since),
    });
}

fn cancel_gesture(path: Vec<P>, since: u32, t: u32, why: &str) {
    log!("gesture: {why}");
    finish_gesture(GestureResult {
        path: path.iter().map(|&(x, y)| (x as i32, y as i32)).collect(),
        ranking: Vec::new(),
        fired: None,
        cooling_down: false,
        cancelled: true,
        duration_ms: t.wrapping_sub(since),
    });
}

/// The trigger went down: start a gesture.
fn arm(x: i32, y: i32, t: u32) {
    // Proof in the log that the trigger reaches StackFan (another program's
    // hook, such as an AutoHotkey script using the same button, can take it first).
    log!("gesture: trigger pressed at ({x}, {y})");
    ARMED.with_borrow_mut(|a| {
        *a = Some(Armed { since: t, held: true, path: vec![(x as f32, y as f32)], moved: 0.0, last_move: t })
    });
    set_armed_path(Some(vec![(x, y)]));
    reset_detectors();
    post(WM_APP_GESTURE_ARMED, 0, ((y as u16 as u32) << 16 | x as u16 as u32) as LPARAM);
}

/// The trigger came up. In hold mode (or either mode, after drawing) that
/// ends the gesture; after a plain click it ends when the cursor rests.
fn release_arm(t: u32) {
    let mode = crate::settings::get().mode;
    enum Then {
        Nothing,
        Done(Vec<P>, u32),
        Cancel(Vec<P>, u32),
    }
    let then = ARMED.with_borrow_mut(|a| {
        let Some(armed) = a.as_mut() else { return Then::Nothing };
        armed.held = false;
        let drew = armed.moved >= HOLD_MIN_MOVE;
        match mode {
            Mode::Click => Then::Nothing,
            Mode::Hold if !drew => a.take().map_or(Then::Nothing, |a| Then::Cancel(a.path, a.since)),
            Mode::Hold | Mode::Both if drew => a.take().map_or(Then::Nothing, |a| Then::Done(a.path, a.since)),
            _ => Then::Nothing,
        }
    });
    match then {
        Then::Done(path, since) => on_gesture(path, since, t),
        Then::Cancel(path, since) => cancel_gesture(path, since, t, "trigger released without drawing"),
        Then::Nothing => {}
    }
}

/// While armed, every move is part of the gesture.
fn track_armed(x: i32, y: i32, t: u32) -> bool {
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
    if tracked && let Ok(mut path) = ARMED_PATH.lock() && let Some(path) = path.as_mut() {
        path.push((x, y));
    }
    tracked
}

/// Ends a clicked (not held) gesture once the cursor rests, and gives up on
/// one that never got drawn.
fn check_armed(now: u32) {
    let settings = crate::settings::get();
    enum Then {
        Nothing,
        Done(Vec<P>, u32),
        GiveUp(Vec<P>, u32),
    }
    let then = ARMED.with_borrow_mut(|a| {
        let Some(armed) = a.as_ref() else { return Then::Nothing };
        let resting = now.wrapping_sub(armed.last_move) >= settings.pause_ms;
        let ends_on_pause = !armed.held && settings.mode != Mode::Hold;
        if ends_on_pause && armed.moved >= recognizer::SegmentConfig::default().min_length && resting {
            return a.take().map_or(Then::Nothing, |a| Then::Done(a.path, a.since));
        }
        let limit = if armed.held { ARMED_HOLD_TIMEOUT_MS } else { ARMED_TIMEOUT_MS };
        if now.wrapping_sub(armed.since) > limit && (armed.moved < HOLD_MIN_MOVE || resting) {
            return a.take().map_or(Then::Nothing, |a| Then::GiveUp(a.path, a.since));
        }
        Then::Nothing
    });
    match then {
        Then::Done(path, since) => on_gesture(path, since, now),
        Then::GiveUp(path, since) => cancel_gesture(path, since, now, "nothing drawn after the trigger"),
        Then::Nothing => {}
    }
}

/// Recorder strokes also end while the cursor rests, when no move events
/// arrive; and so do gestures started with button 4.
unsafe extern "system" fn stroke_tick(_: HWND, _: u32, _: usize, now: u32) {
    check_armed(now);
    if record_box().is_some()
        && let Some(path) = STROKES.with_borrow_mut(|s| s.tick(now))
    {
        on_recorded(path);
    }
}

/// Feeds a cursor position to the recorder's stroke cutter, inside its box.
fn track_recording(x: i32, y: i32, t: u32) {
    let Some(b) = record_box() else { return };
    let inside = x >= b.left && x < b.right && y >= b.top && y < b.bottom;
    // Leaving the box ends the stroke there.
    let done = STROKES.with_borrow_mut(|s| if inside { s.push(x, y, t) } else { s.flush() });
    let trail: Vec<(i32, i32)> = STROKES.with_borrow(|s| s.current().iter().map(|p| (p.0 as i32, p.1 as i32)).collect());
    if let Ok(mut tr) = TRAIL.lock() {
        *tr = trail;
    }
    if let Some(path) = done {
        on_recorded(path);
    }
}

/// Whether a button message is the gesture trigger (from settings).
fn is_trigger(msg: u32, info: &MSLLHOOKSTRUCT) -> bool {
    let x = (info.mouseData >> 16) as u16;
    match crate::settings::get().trigger {
        Trigger::Button4 => matches!(msg, WM_XBUTTONDOWN | WM_XBUTTONUP) && x == XBUTTON1,
        Trigger::Button5 => matches!(msg, WM_XBUTTONDOWN | WM_XBUTTONUP) && x == XBUTTON2,
        Trigger::Middle => matches!(msg, WM_MBUTTONDOWN | WM_MBUTTONUP),
    }
}

/// The trigger is only taken over while there are recorded gestures to draw.
fn gestures_ready() -> bool {
    !RECORDER_OPEN.load(Ordering::SeqCst) && !overlay_open() && !crate::gestures::active().is_empty()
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
    VSHAKE.with_borrow_mut(|d| d.reset());
}

pub(crate) fn any_button_down() -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().any(|&vk| unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000 != 0)
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let info = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        if wparam as u32 == WM_MOUSEMOVE {
            corner::on_move(info.pt.x, info.pt.y);
            // A gesture started with the trigger has the mouse to itself.
            if track_armed(info.pt.x, info.pt.y, info.time) {
                return unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) };
            }
        }
        match wparam as u32 {
            // Ignore movement while dragging. A clockwise circle opens the fan;
            // while it's open, a left-right shake closes it.
            WM_MOUSEMOVE if !any_button_down() => {
                // The recorder has the mouse to itself.
                if RECORDER_OPEN.load(Ordering::SeqCst) {
                    track_recording(info.pt.x, info.pt.y, info.time);
                    return unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) };
                }
                let open = overlay_open();
                if open != WAS_OPEN.replace(open) {
                    reset_detectors();
                }
                if open {
                    if SHAKE.with_borrow_mut(|d| d.push(info.pt.x, info.pt.y, info.time)) {
                        log!("shake at ({}, {}): closing", info.pt.x, info.pt.y);
                        post(WM_APP_CANCEL, 0, 0);
                    }
                    return unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) };
                }
                if VSHAKE.with_borrow_mut(|d| d.push(info.pt.x, info.pt.y, info.time)) {
                    log!("up-down shake at ({}, {}): opening the launcher", info.pt.x, info.pt.y);
                    DETECTOR.with_borrow_mut(|d| d.reset());
                    post(WM_APP_LAUNCHER, info.pt.x as isize as WPARAM, info.pt.y as isize);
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
                        if fan_gesture_on() {
                            post(WM_APP_GESTURE, c.cx as isize as WPARAM, c.cy as isize);
                        }
                    } else if LAST_TOGGLE.get().is_none_or(|t| info.time.wrapping_sub(t) >= TOGGLE_LOCKOUT_MS) {
                        LAST_TOGGLE.set(Some(info.time));
                        post(WM_APP_TOGGLE_FAN, wp, lp);
                    }
                }
            }
            // The trigger button starts a recorded gesture, once there are
            // some. It's swallowed, so it doesn't also go Back in browsers.
            m @ (WM_XBUTTONDOWN | WM_MBUTTONDOWN) if is_trigger(m, info) && gestures_ready() => {
                arm(info.pt.x, info.pt.y, info.time);
                return 1;
            }
            m @ (WM_XBUTTONUP | WM_MBUTTONUP) if is_trigger(m, info) && ARMED.with_borrow(|a| a.is_some()) => {
                release_arm(info.time);
                return 1;
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                reset_detectors();
                STROKES.with_borrow_mut(|s| s.reset());
                if ARMED.with_borrow_mut(|a| a.take()).is_some() {
                    set_armed_path(None);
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
        if !down && SWALLOWED.with_borrow_mut(|s| std::mem::take(&mut s[vk])) {
            return 1;
        }
        // The Gesture Studio waiting for a key combination gets the next one.
        if down && CAPTURE_KEYS.load(Ordering::SeqCst) && (vk as u16 == VK_ESCAPE || !is_modifier(vk as u16)) {
            let mods = if vk as u16 == VK_ESCAPE { 0 } else { modifiers() };
            CAPTURE_KEYS.store(false, Ordering::SeqCst);
            post(WM_APP_RECORD_KEY, vk, mods as LPARAM);
            SWALLOWED.with_borrow_mut(|s| s[vk] = true);
            return 1;
        }
        // The recorder takes Esc, and while it waits for a key combination,
        // the combination's key (the modifiers pass through so they can be read).
        if down && RECORDER_OPEN.load(Ordering::SeqCst) {
            let capture = RECORD_KEYS.load(Ordering::SeqCst) && !is_modifier(vk as u16);
            if vk as u16 == VK_ESCAPE || capture {
                let mods = if vk as u16 == VK_ESCAPE { 0 } else { modifiers() };
                post(WM_APP_RECORD_KEY, vk, mods as LPARAM);
                SWALLOWED.with_borrow_mut(|s| s[vk] = true);
                return 1;
            }
        }
        // While the launcher is open, typing goes to its search line. Shortcuts
        // with Ctrl, Alt or Win still reach Windows.
        if down && LAUNCHER_OPEN.load(Ordering::SeqCst) && launcher_key(vk as u16) && !modifier_down() {
            post(WM_APP_LAUNCHER_KEY, vk, 0);
            SWALLOWED.with_borrow_mut(|s| s[vk] = true);
            return 1;
        }
        if down && info.vkCode == VK_ESCAPE as u32 && FAN_OPEN.load(Ordering::SeqCst) {
            post(WM_APP_CANCEL, 0, 0);
            SWALLOWED.with_borrow_mut(|s| s[vk] = true);
            return 1;
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}

/// Keys the launcher's search uses: letters, digits, space, Backspace, Enter, Esc.
fn launcher_key(vk: u16) -> bool {
    matches!(vk, 0x30..=0x39 | 0x41..=0x5A) || [VK_SPACE, VK_BACK, VK_RETURN, VK_ESCAPE].contains(&vk)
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
