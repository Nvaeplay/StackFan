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
    WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_XBUTTONDOWN,
};

use crate::gesture::{CircleDetector, Config, ShakeConfig, ShakeDetector};
use crate::recognizer::{self, P, Sample, SegmentConfig, Segmenter};
use crate::{
    WM_APP_CANCEL, WM_APP_GESTURE, WM_APP_LAUNCHER, WM_APP_LAUNCHER_KEY, WM_APP_RECORD_KEY, WM_APP_RECORD_STROKE,
    WM_APP_RUN_GESTURE, WM_APP_TOGGLE_FAN, corner, log,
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

/// Counter-clockwise loops this soon after a toggle are ignored, so circling a
/// second time doesn't flip it straight back.
const TOGGLE_LOCKOUT_MS: u32 = 1000;
/// A recorded gesture can't fire again this soon.
const GESTURE_COOLDOWN_MS: u32 = 400;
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
    static STROKES: RefCell<Segmenter> = RefCell::new(Segmenter::new(SegmentConfig::default()));
    static LAST_FIRE: Cell<u32> = const { Cell::new(0) };
    static LAST_MISS_LOG: Cell<u32> = const { Cell::new(0) };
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

/// A stroke ended: hand it to the recorder, or run the recorded gesture it matches.
fn on_stroke(path: Vec<P>, recording: bool, t: u32) {
    if !recording && RECORDER_OPEN.load(Ordering::SeqCst) {
        return;
    }
    if recording {
        if let Ok(mut r) = RECORDED.lock() {
            *r = Some(path);
        }
        if let Ok(mut trail) = TRAIL.lock() {
            trail.clear();
        }
        post(WM_APP_RECORD_STROKE, 0, 0);
        return;
    }
    let gestures = crate::gestures::active();
    let Some(sample) = Sample::from_path(&path) else { return };
    let Some((i, d)) = recognizer::nearest(&sample, gestures.iter().map(|g| g.samples.as_slice())) else { return };
    if d > recognizer::MATCH_DISTANCE {
        // Near misses help tune the threshold; log them at most once a second.
        if d < recognizer::MATCH_DISTANCE * 1.6 && t.wrapping_sub(LAST_MISS_LOG.get()) > 1000 {
            LAST_MISS_LOG.set(t);
            log!("stroke close to \"{}\" but not close enough ({d:.3})", gestures[i].action.label());
        }
        return;
    }
    if t.wrapping_sub(LAST_FIRE.get()) < GESTURE_COOLDOWN_MS {
        return;
    }
    LAST_FIRE.set(t);
    let &(x, y) = path.last().unwrap_or(&(0.0, 0.0));
    log!("gesture: {} ({d:.3})", gestures[i].action.label());
    let point = ((y as i32 as u16 as u32) << 16 | x as i32 as u16 as u32) as LPARAM;
    post(WM_APP_RUN_GESTURE, i, point);
}

/// Strokes also end while the cursor rests, when no move events arrive.
unsafe extern "system" fn stroke_tick(_: HWND, _: u32, _: usize, now: u32) {
    let recording = record_box().is_some();
    if let Some(path) = STROKES.with_borrow_mut(|s| s.tick(now)) {
        on_stroke(path, recording, now);
    }
}

/// Feeds a cursor position to the stroke cutter, for recorded gestures or the recorder.
fn track_stroke(x: i32, y: i32, t: u32) {
    match record_box() {
        Some(b) => {
            let inside = x >= b.left && x < b.right && y >= b.top && y < b.bottom;
            // Leaving the box ends the stroke there.
            let done = STROKES.with_borrow_mut(|s| if inside { s.push(x, y, t) } else { s.flush() });
            let trail: Vec<(i32, i32)> = STROKES.with_borrow(|s| s.current().iter().map(|p| (p.0 as i32, p.1 as i32)).collect());
            if let Ok(mut tr) = TRAIL.lock() {
                *tr = trail;
            }
            if let Some(path) = done {
                on_stroke(path, true, t);
            }
        }
        None if RECORDER_OPEN.load(Ordering::SeqCst) => {}
        None => {
            if crate::gestures::active().is_empty() {
                return;
            }
            if let Some(path) = STROKES.with_borrow_mut(|s| s.push(x, y, t)) {
                on_stroke(path, false, t);
            }
        }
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
        }
        match wparam as u32 {
            // Ignore movement while dragging. A clockwise circle opens the fan;
            // while it's open, a left-right shake closes it.
            WM_MOUSEMOVE if !any_button_down() => {
                // The recorder has the mouse to itself.
                if RECORDER_OPEN.load(Ordering::SeqCst) {
                    track_stroke(info.pt.x, info.pt.y, info.time);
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
                track_stroke(info.pt.x, info.pt.y, info.time);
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
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                reset_detectors();
                STROKES.with_borrow_mut(|s| s.reset());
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
