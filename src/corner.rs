//! Hot corners on the primary monitor:
//!
//! - top-right: toggles Task View (the Win+Tab screen);
//! - bottom-right: opens a quick note on the current desktop.
//!
//! A corner fires when the mouse is pushed into it. The push is measured with
//! raw mouse input, which keeps reporting motion after the cursor has stopped at
//! the screen edge. Motion only counts once the cursor has been in the corner
//! briefly, so flinging up to a maximized window's close button doesn't trigger
//! it, and a click in the corner disarms it until the cursor leaves. Everything
//! here except the actions runs on the input-hook thread.

use std::cell::Cell;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VK_LWIN, VK_TAB,
};
use windows_sys::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT, RIDEV_INPUTSINK, RIM_TYPEMOUSE,
    RegisterRawInputDevices,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DefWindowProcW, HWND_MESSAGE, WM_INPUT};

use crate::{log, win};

/// Raw mouse counts of push toward the corner needed to trigger. Roughly
/// 0.2-0.4 inch of hand movement on an 800-1600 DPI mouse.
const PRESSURE: i32 = 300;
/// Motion this soon after arriving is fling momentum, not a deliberate push.
const ARRIVAL_IGNORE_MS: u32 = 120;
/// A pause this long while in the corner starts the push count over.
const PUSH_RESET_MS: u32 = 500;
/// How close to the corner pixel, in pixels, counts as being in the corner.
const ZONE_PX: i32 = 2;
/// After a trigger or a click, the cursor must move this far away to re-arm.
const REARM_PX: i32 = 12;
/// How often to re-read the primary monitor's position, in milliseconds.
const MONITOR_REFRESH_MS: u32 = 2000;
/// `RAWMOUSE::usFlags` bit for absolute positions (tablets, remote desktop),
/// which carry no push information.
const MOUSE_MOVE_ABSOLUTE: u16 = 0x01;

/// The hot corners, each with the message it posts to the control window.
#[derive(Clone, Copy)]
enum Corner {
    TopRight,
    BottomRight,
}

const CORNERS: [Corner; 2] = [Corner::TopRight, Corner::BottomRight];

impl Corner {
    fn name(self) -> &'static str {
        match self {
            Corner::TopRight => "top-right (Task View)",
            Corner::BottomRight => "bottom-right (quick note)",
        }
    }

    fn message(self) -> u32 {
        match self {
            Corner::TopRight => crate::WM_APP_TASK_VIEW,
            Corner::BottomRight => crate::WM_APP_STICKY_NOTE,
        }
    }

    /// Direction from the screen toward this corner: +1 right/down, -1 left/up.
    fn outward(self) -> (i32, i32) {
        match self {
            Corner::TopRight => (1, -1),
            Corner::BottomRight => (1, 1),
        }
    }
}

#[derive(Clone, Copy)]
struct Spot {
    in_zone: bool,
    armed: bool,
    entered: u32,
    push: i32,
    last_push: u32,
}

#[derive(Clone, Copy)]
struct State {
    spots: [Spot; 2],
    /// The primary monitor's last pixel column, top row and bottom row.
    right: i32,
    top: i32,
    bottom: i32,
    monitor_checked: Option<u32>,
}

impl State {
    /// The corner pixel of `corner`.
    fn pixel(&self, corner: Corner) -> (i32, i32) {
        match corner {
            Corner::TopRight => (self.right, self.top),
            Corner::BottomRight => (self.right, self.bottom),
        }
    }
}

const IDLE: Spot = Spot { in_zone: false, armed: true, entered: 0, push: 0, last_push: 0 };

thread_local! {
    static STATE: Cell<State> = const {
        Cell::new(State { spots: [IDLE; 2], right: 0, top: 0, bottom: 0, monitor_checked: None })
    };
    /// The mouse reports positions rather than steps (a pen, a remote session).
    static ABSOLUTE: Cell<bool> = const { Cell::new(false) };
}

/// Whether the last device to move the mouse reports positions rather than
/// steps (a pen, a touchscreen, a remote session). Programs' injected input,
/// StackFan's own included, doesn't count. Hook thread only.
pub fn absolute_mouse() -> bool {
    ABSOLUTE.get()
}

/// Starts receiving raw mouse motion on this thread. Call from the hook thread
/// before its message loop.
pub fn start_raw_input() {
    unsafe {
        let hinst = GetModuleHandleW(null());
        let class = win::register_class(hinst, "StackFanRawInput", Some(raw_input_proc), null_mut());
        let hwnd =
            CreateWindowExW(0, class.as_ptr(), null(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), hinst, null());
        let device = RAWINPUTDEVICE {
            usUsagePage: 0x01, // generic desktop controls
            usUsage: 0x02,     // mouse
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        };
        if hwnd.is_null() || RegisterRawInputDevices(&device, 1, size_of::<RAWINPUTDEVICE>() as u32) == 0 {
            log!("hot corners unavailable: could not register for raw mouse input");
        }
    }
}

fn refresh_monitor(s: &mut State, now: u32) {
    if s.monitor_checked.is_some_and(|t| now.wrapping_sub(t) < MONITOR_REFRESH_MS) {
        return;
    }
    s.monitor_checked = Some(now);
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(monitor, &mut mi) != 0 {
            (s.right, s.top, s.bottom) = (mi.rcMonitor.right - 1, mi.rcMonitor.top, mi.rcMonitor.bottom - 1);
        }
    }
}

/// Cursor moved (from the low-level mouse hook).
pub fn on_move(x: i32, y: i32) {
    let mut s = STATE.get();
    let now = unsafe { GetTickCount() };
    refresh_monitor(&mut s, now);
    for (i, corner) in CORNERS.into_iter().enumerate() {
        // Distance inward from the corner pixel along each axis. Hook
        // coordinates can run slightly past the screen edge, which counts as
        // in the corner.
        let (cx, cy) = s.pixel(corner);
        let (ox, oy) = corner.outward();
        let (inward_x, inward_y) = ((cx - x) * ox, (cy - y) * oy);
        let in_zone = inward_x <= ZONE_PX && inward_y <= ZONE_PX && inward_x > -64 && inward_y > -64;
        let spot = &mut s.spots[i];
        if in_zone && !spot.in_zone {
            spot.entered = now;
            spot.push = 0;
        }
        if !in_zone && (inward_x > REARM_PX || inward_y > REARM_PX) {
            spot.armed = true;
        }
        spot.in_zone = in_zone;
    }
    STATE.set(s);
}

/// A mouse button went down: a click in a corner (a close button, Show
/// desktop) disarms it.
pub fn on_button_down() {
    let mut s = STATE.get();
    for spot in s.spots.iter_mut().filter(|spot| spot.in_zone) {
        spot.armed = false;
        spot.push = 0;
    }
    STATE.set(s);
}

fn on_raw_motion(dx: i32, dy: i32) {
    let mut s = STATE.get();
    let Some(i) = s.spots.iter().position(|spot| spot.in_zone) else { return };
    let corner = CORNERS[i];
    let spot = &mut s.spots[i];
    if !spot.armed || crate::hooks::any_button_down() {
        return;
    }
    let now = unsafe { GetTickCount() };
    if now.wrapping_sub(spot.entered) < ARRIVAL_IGNORE_MS {
        return;
    }
    if now.wrapping_sub(spot.last_push) > PUSH_RESET_MS {
        spot.push = 0;
    }
    // Only motion into the corner counts as pressure.
    let (ox, oy) = corner.outward();
    let toward = (dx * ox).max(0) + (dy * oy).max(0);
    if toward > 0 {
        spot.push += toward;
        spot.last_push = now;
        if spot.push >= PRESSURE {
            log!("hot corner {}: push {} reached", corner.name(), spot.push);
            spot.armed = false;
            spot.push = 0;
            crate::hooks::post(corner.message(), 0, 0);
        }
    }
    STATE.set(s);
}

unsafe extern "system" fn raw_input_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_INPUT {
        let mut raw: RAWINPUT = unsafe { zeroed() };
        let mut size = size_of::<RAWINPUT>() as u32;
        let read = unsafe {
            GetRawInputData(
                lparam as HRAWINPUT,
                RID_INPUT,
                &mut raw as *mut RAWINPUT as *mut c_void,
                &mut size,
                size_of::<RAWINPUTHEADER>() as u32,
            )
        };
        if read != u32::MAX && raw.header.dwType == RIM_TYPEMOUSE {
            let mouse = unsafe { raw.data.mouse };
            if !raw.header.hDevice.is_null() && (mouse.lLastX != 0 || mouse.lLastY != 0) {
                ABSOLUTE.set(mouse.usFlags & MOUSE_MOVE_ABSOLUTE != 0);
            }
            if mouse.usFlags & MOUSE_MOVE_ABSOLUTE == 0 {
                on_raw_motion(mouse.lLastX, mouse.lLastY);
            }
        }
    }
    // WM_INPUT needs DefWindowProc too, to release the input data.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// A keyboard event for SendInput.
pub(crate) fn key(vk: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { 0 }, time: 0, dwExtraInfo: 0 },
        },
    }
}

/// Sends keys; returns false if Windows blocked them (an elevated window has focus).
pub(crate) fn send_keys(inputs: &[INPUT]) -> bool {
    let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
    sent as usize == inputs.len()
}

/// Opens or closes Task View by sending Win+Tab. Called on the UI thread.
pub fn toggle_task_view() {
    if !send_keys(&[key(VK_LWIN, false), key(VK_TAB, false), key(VK_TAB, true), key(VK_LWIN, true)]) {
        log!("hot corner: Win+Tab was blocked (an elevated window may have focus)");
    }
}
