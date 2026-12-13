//! Opens a new Windows Sticky Note.
//!
//! Sticky Notes has no command line or URI for a new note, so this activates
//! the app, which brings its window forward, and presses Ctrl+N once a Sticky
//! Notes window is in front. Runs on the UI thread.

use std::cell::Cell;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_N};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, FindWindowW, GetForegroundWindow, KillTimer, SW_SHOWNORMAL,
    SetForegroundWindow, SetTimer,
};

use crate::corner::{key, send_keys};
use crate::log;
use crate::win::{self, wide};

const APP: &str = "shell:AppsFolder\\Microsoft.MicrosoftStickyNotes_8wekyb3d8bbwe!App";
/// Sticky Notes windows: the notes list and each note.
const FRAME_CLASS: &str = "ApplicationFrameWindow";
const FRAME_TITLE: &str = "Sticky Notes";
const POLL_MS: u32 = 50;
/// Give up if no Sticky Notes window comes to the front within this time.
const TIMEOUT_MS: u32 = 6000;
/// Once a Sticky Notes window is in front, wait this long before Ctrl+N: brief
/// when the app was already running, longer on a cold start while it loads.
const SETTLE_WARM_MS: u32 = 120;
const SETTLE_COLD_MS: u32 = 900;
/// If the app was already running but hasn't come forward by now, bring its
/// window forward directly.
const NUDGE_MS: u32 = 800;
/// An unassigned virtual-key code, pressed so this process counts as the
/// source of the last input and may hand the foreground on.
const VK_UNASSIGNED: u16 = 0xE8;

#[derive(Clone, Copy)]
struct Pending {
    started: u32,
    cold: bool,
    front_since: Option<u32>,
    timer: usize,
}

thread_local! {
    static PENDING: Cell<Option<Pending>> = const { Cell::new(None) };
}

/// Starts opening a new note. A repeat while one is still on its way is ignored.
pub fn new_note() {
    if PENDING.get().is_some() {
        return;
    }
    let cold = sticky_frame().is_none();
    unsafe {
        send_keys(&[key(VK_UNASSIGNED, false), key(VK_UNASSIGNED, true)]);
        AllowSetForegroundWindow(ASFW_ANY);
        let ok = ShellExecuteW(
            null_mut(),
            wide("open").as_ptr(),
            wide("explorer.exe").as_ptr(),
            wide(APP).as_ptr(),
            null(),
            SW_SHOWNORMAL,
        ) as usize
            > 32;
        if !ok {
            log!("sticky note: could not start Sticky Notes");
            return;
        }
        let timer = SetTimer(null_mut(), 0, POLL_MS, Some(poll));
        PENDING.set(Some(Pending { started: GetTickCount(), cold, front_since: None, timer }));
    }
}

/// An existing Sticky Notes window, if the app is running.
fn sticky_frame() -> Option<HWND> {
    let hwnd = unsafe { FindWindowW(wide(FRAME_CLASS).as_ptr(), wide(FRAME_TITLE).as_ptr()) };
    (!hwnd.is_null()).then_some(hwnd)
}

fn is_sticky_frame(hwnd: HWND) -> bool {
    !hwnd.is_null() && win::class_name(hwnd) == FRAME_CLASS && win::title(hwnd) == FRAME_TITLE
}

fn stop(p: Pending) {
    unsafe { KillTimer(null_mut(), p.timer) };
    PENDING.set(None);
}

unsafe extern "system" fn poll(_: HWND, _: u32, _: usize, _: u32) {
    let Some(mut p) = PENDING.get() else { return };
    let now = unsafe { GetTickCount() };
    let waited = now.wrapping_sub(p.started);
    if waited > TIMEOUT_MS {
        log!("sticky note: Sticky Notes didn't come to the front, so no note was created");
        return stop(p);
    }
    let front = unsafe { GetForegroundWindow() };
    if is_sticky_frame(front) {
        let since = *p.front_since.get_or_insert(now);
        let settle = if p.cold { SETTLE_COLD_MS } else { SETTLE_WARM_MS };
        if now.wrapping_sub(since) >= settle {
            if send_keys(&[key(VK_CONTROL, false), key(VK_N, false), key(VK_N, true), key(VK_CONTROL, true)]) {
                log!("sticky note: new note opened");
            } else {
                log!("sticky note: Ctrl+N was blocked");
            }
            return stop(p);
        }
    } else {
        p.front_since = None;
        if !p.cold
            && waited >= NUDGE_MS
            && let Some(frame) = sticky_frame()
        {
            unsafe { SetForegroundWindow(frame) };
        }
    }
    PENDING.set(Some(p));
}
