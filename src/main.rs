//! StackFan: mouse-driven desktop tools.
//!
//! - Circle twice over a window to fan out the windows stacked beneath it;
//!   click one to bring it forward at its own size, or Shift-click it to put
//!   it in that window's place. Three counter-clockwise circles turn this
//!   gesture off or back on.
//! - Push into the primary monitor's top-right corner to toggle Task View, or
//!   its bottom-right corner for a quick note on the current desktop.
//! - Record your own mouse gestures (tray menu) and give them an action, such
//!   as switching virtual desktops or swapping two windows; then draw one
//!   anywhere, no button needed.
//! - The launcher pops out every taskbar app as live previews and a sphere of
//!   icons. Record a gesture for it in Gesture Studio.
//! - Window tiling (tiling.rs): the default `tiling` cargo feature; a build
//!   without it leaves tiling inert.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod chord;
#[cfg(test)]
mod chord_fixture;
#[cfg(test)]
mod chord_sim;
mod corner;
mod desktop;
mod fan;
mod geom;
mod gestures;
mod glass;
mod gesture;
mod hooks;
mod hud;
mod key_gate;
mod launcher;
mod log;
mod osd;
mod pin_motion;
#[cfg(test)]
mod pick_fixture;
mod previews;
mod quicknote;
mod recognizer;
mod recorder;
mod rim;
mod settings;
mod shell;
mod sphere;
mod stack;
mod sticky;
mod studio;
mod swap;
mod taskbar;
mod tiling;
mod tiling_drag;
#[cfg(all(test, feature = "tiling"))]
mod tiling_fixture;
mod tiling_model;
mod tiling_overlay;
mod tiling_view;
mod tray;
mod vim_input;
mod vim_keys;
mod win;
mod window_close;
mod zoom;

use std::mem::zeroed;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, MSG, PostMessageW,
    PostQuitMessage, RegisterWindowMessageW, SW_SHOWNORMAL, TranslateMessage, WM_APP, WM_DESTROY, WM_TIMER, WS_OVERLAPPED,
};

use win::wide;

/// Posted by the hook thread: a clockwise circle was drawn centered at (wparam, lparam).
pub const WM_APP_GESTURE: u32 = WM_APP + 1;
/// Posted by the hook thread: Esc or a left-right shake while the fan is open.
pub const WM_APP_CANCEL: u32 = WM_APP + 2;
/// Tray icon callback.
pub const WM_APP_TRAY: u32 = WM_APP + 3;
/// Posted by the hook thread: the hot corner was pushed; toggle Task View.
pub const WM_APP_TASK_VIEW: u32 = WM_APP + 4;
/// Posted by the hook thread: a counter-clockwise circle at cursor (wparam, lparam)
/// turns the fan gesture on or off.
pub const WM_APP_TOGGLE_FAN: u32 = WM_APP + 5;
/// Posted by the hook thread: the bottom-right hot corner was pushed; open a quick note.
pub const WM_APP_STICKY_NOTE: u32 = WM_APP + 6;
/// Posted by the hook thread: a key for the open fan or launcher (wparam: the
/// surface, see vim_input::surface_from; lparam: vim_input::pack).
pub const WM_APP_VIM_KEY: u32 = WM_APP + 9;
/// Posted by the hook thread: focus went to another program while a surface was open.
pub const WM_APP_VIM_LOST: u32 = WM_APP + 7;
/// Posted by the hook thread: a stroke matched (or nearly matched) a recorded
/// gesture (see hooks::take_result); it ended at the point packed in `lparam`.
pub const WM_APP_GESTURE_DONE: u32 = WM_APP + 10;
/// Posted by the hook thread: a drawing was finished in the recorder.
pub const WM_APP_RECORD_STROKE: u32 = WM_APP + 11;
/// Posted by the hook thread: a key (wparam) with modifiers (lparam) for the recorder.
pub const WM_APP_RECORD_KEY: u32 = WM_APP + 12;
/// Posted by the hook thread: left and right pressed together and swiped;
/// switch to the desktop on the side in wparam (a chord::Side).
pub const WM_APP_SWITCH_DESKTOP: u32 = WM_APP + 14;
/// Posted by the hook thread: left and right pressed together and swiped
/// down; close the window in lparam if it still has focus (wparam: the
/// cursor, packed as tiling::pack).
pub const WM_APP_CHORD_CLOSE: u32 = WM_APP + 15;
/// Posted once after startup: load the launcher's icons in advance.
const WM_APP_WARM: u32 = WM_APP + 8;

thread_local! {
    static TASKBAR_CREATED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// The desktop chord's swipe down, apart from x's closer so neither's
    /// cooldown holds up the other.
    static CHORD_CLOSER: std::cell::RefCell<Option<window_close::Closer>> = const { std::cell::RefCell::new(None) };
}

fn main() {
    // The one-shot elevated helper for a double-x close: it handles one window
    // and exits before anything of the normal app (mutex, tray, hooks) starts.
    if let Some(code) = window_close::helper_main() {
        std::process::exit(code);
    }
    log::init();
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };

    if let Some(path) = std::env::args().skip_while(|a| a != "--preview-tiles").nth(1) {
        shell::init();
        launcher::preview_tiles(&path);
        return;
    }
    if std::env::args().any(|a| a == "--probe-taskbar") {
        shell::init();
        launcher::probe();
        return;
    }
    // `--swap [x1 y1 x2 y2] [--dry-run]`: swap two windows, as the gesture
    // would if drawn from (x1, y1) to (x2, y2); without points, the window
    // under the cursor and its partner. Runs alongside the main copy, so a
    // hotkey tool can use it. `--dry-run` only logs the two windows.
    if std::env::args().any(|a| a == "--swap") {
        let n: Vec<i32> = std::env::args().skip_while(|a| a != "--swap").skip(1).map_while(|a| a.parse().ok()).collect();
        let (from, to) = match n[..] {
            [x1, y1, x2, y2, ..] => ((x1, y1), (x2, y2)),
            _ => {
                let mut pt = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
                unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt) };
                ((pt.x, pt.y), (pt.x, pt.y))
            }
        };
        swap::swap_or_probe(from, to, std::env::args().any(|a| a == "--dry-run"));
        return;
    }
    // `--pick TARGET CARD [--keep-size]`: what clicking a card in the fan does,
    // for window handles given in decimal, without the fan. `--restore-place
    // HWND` puts a window back where it was before StackFan first moved it.
    // `--stack HWND` logs the windows the fan would show over it.
    // Used by scripts/keep_size_harness.py.
    let args: Vec<String> = std::env::args().collect();
    let hwnd_after = |flag: &str, n: usize| -> Option<windows_sys::Win32::Foundation::HWND> {
        let i = args.iter().position(|a| a == flag)?;
        Some(args.get(i + 1 + n)?.parse::<isize>().ok()? as _)
    };
    if let (Some(target), Some(card)) = (hwnd_after("--pick", 0), hwnd_after("--pick", 1)) {
        let pick = if args.iter().any(|a| a == "--keep-size") { stack::Pick::KeepSize } else { stack::Pick::TakePlace };
        stack::bring_forward(card, target, pick);
        let focused = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(card) } != 0;
        log!("pick ({pick:?}): \"{}\" (focused={focused})", win::title(card));
        return;
    }
    if let Some(target) = hwnd_after("--stack", 0) {
        for w in stack::stack_beneath(target, usize::MAX) {
            log!("stack: {} \"{}\" frame={:?}", w.hwnd as isize, w.title, w.frame);
        }
        return;
    }
    if let Some(hwnd) = hwnd_after("--restore-place", 0) {
        log!("restore-place: \"{}\" restored={}", win::title(hwnd), stack::restore_place(hwnd));
        return;
    }
    if std::env::args().any(|a| a == "--probe") {
        stack::probe();
        return;
    }

    unsafe {
        // Started by Reload: the old copy is still shutting down, so wait for it
        // (up to 5 s) instead of giving up.
        let reloading = std::env::args().any(|a| a == "--reload");
        let mut attempts = if reloading { 50 } else { 1 };
        loop {
            let mutex = CreateMutexW(null(), 0, wide("Local\\StackFan.SingleInstance").as_ptr());
            if GetLastError() != ERROR_ALREADY_EXISTS {
                break;
            }
            attempts -= 1;
            if attempts == 0 {
                log!("already running, exiting");
                return;
            }
            CloseHandle(mutex);
            std::thread::sleep(std::time::Duration::from_millis(100));
        }

        let hinst = GetModuleHandleW(null());
        let class = win::register_class(hinst, "StackFanControl", Some(control_proc), null_mut());
        // A hidden top-level window (not message-only) so it hears TaskbarCreated.
        let control = CreateWindowExW(
            0,
            class.as_ptr(),
            wide("StackFan").as_ptr(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        TASKBAR_CREATED.set(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()));

        shell::init();
        fan::init(hinst);
        launcher::init(hinst);
        recorder::init(hinst);
        quicknote::init(hinst);
        hud::init(hinst);
        studio::init(hinst);
        settings::load();
        gestures::load();
        osd::init(hinst);
        tiling::init(hinst);
        vim_input::init(control);
        tray::add(control);
        hooks::start(control);
        log!("started");
        PostMessageW(control, WM_APP_WARM, 0, 0);

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        log!("exiting");
    }
}

/// Restarts StackFan, like an AutoHotkey script's Reload: starts a new copy and
/// closes this one. The new copy reloads gestures and settings and installs
/// its input hooks afresh, which also puts them back ahead of other programs'
/// hooks.
pub(crate) fn reload(control: HWND) {
    let Ok(exe) = std::env::current_exe() else {
        log!("reload: can't find my own exe");
        return;
    };
    log!("reloading");
    let ok = unsafe {
        ShellExecuteW(
            null_mut(),
            wide("open").as_ptr(),
            wide(&exe.to_string_lossy()).as_ptr(),
            wide("--reload").as_ptr(),
            null(),
            SW_SHOWNORMAL,
        ) as usize
            > 32
    };
    if ok {
        unsafe { DestroyWindow(control) };
    } else {
        log!("reload: couldn't start a new copy");
    }
}

/// Turns the circle-to-fan gesture on or off, with a note at screen point (x, y).
pub(crate) fn toggle_fan_gesture(control: HWND, x: i32, y: i32) {
    let on = !hooks::fan_gesture_on();
    hooks::set_fan_gesture_on(on);
    log!("fan gesture turned {}", if on { "on" } else { "off" });
    tray::update(control);
    osd::show(if on { "Fan gesture on" } else { "Fan gesture off" }, on, x, y);
}

unsafe extern "system" fn control_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_APP_GESTURE => fan::open_at(wparam as isize as i32, lparam as i32),
        WM_APP_CANCEL => {
            fan::cancel();
            launcher::cancel();
        }
        WM_APP_WARM => launcher::warm(),
        WM_APP_VIM_KEY => match vim_input::surface_from(wparam) {
            Some(vim_keys::Surface::Launcher) => launcher::on_key(lparam),
            Some(vim_keys::Surface::Fan) => fan::on_key(lparam),
            _ => {}
        },
        WM_APP_VIM_LOST => vim_input::dismiss_active(),
        vim_input::WM_APP_CLOSE_DONE => vim_input::helper_done(wparam, lparam),
        WM_TIMER if vim_input::on_timer(wparam) => {}
        WM_APP_GESTURE_DONE => {
            let (x, y) = win::point_from_lparam(lparam);
            if let Some(result) = hooks::take_result() {
                let fired = result.fired.and_then(|i| gestures::active().get(i).cloned());
                let from = result.path.first().copied().unwrap_or((x, y));
                if settings::get().hud {
                    hud::show_result(result);
                } else if let Some(g) = &fired {
                    osd::show(&g.action.label(), true, x, y);
                }
                if let Some(g) = fired {
                    g.action.run(hwnd, from, x, y);
                }
            }
        }
        WM_APP_RECORD_STROKE => recorder::on_stroke(),
        WM_APP_RECORD_KEY => {
            if !studio::on_key(wparam as u16, lparam as u8) {
                recorder::on_key(wparam as u16, lparam as u8);
            }
        }
        WM_APP_TRAY => tray::on_message(hwnd, lparam),
        WM_APP_TASK_VIEW => corner::toggle_task_view(),
        WM_APP_STICKY_NOTE => quicknote::open(),
        WM_APP_TOGGLE_FAN => toggle_fan_gesture(hwnd, wparam as isize as i32, lparam as i32),
        WM_APP_SWITCH_DESKTOP => {
            // The keys of the Previous desktop and Next desktop actions.
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT};
            let vk = if wparam == chord::Side::Left as usize { VK_LEFT } else { VK_RIGHT };
            gestures::send_combo(vk, gestures::MOD_CTRL | gestures::MOD_WIN);
        }
        WM_APP_CHORD_CLOSE => close_focused(wparam, lparam),
        WM_DESTROY => {
            tray::remove(hwnd);
            unsafe { PostQuitMessage(0) };
        }
        // Explorer restarted: put the tray icon back.
        m if m != 0 && m == TASKBAR_CREATED.get() => tray::add(hwnd),
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    0
}

/// A chord swiped down: one ordinary WM_CLOSE to the window that had focus
/// then (`lparam`), only if it still has focus and may be closed. An
/// elevated window is refused, never asked about; the app may still ask to
/// save or refuse. Says why when nothing was closed, at the cursor (`wparam`).
fn close_focused(wparam: WPARAM, lparam: LPARAM) {
    let now = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount() };
    let outcome = CHORD_CLOSER.with_borrow_mut(|c| {
        // Nothing is ever launched from here, so nothing reports back.
        c.get_or_insert_with(|| window_close::Closer::new(null_mut(), 0)).close_focused(lparam, now)
    });
    log!("desktop swipe: close {outcome:?}");
    if !matches!(outcome, window_close::Outcome::Closing { .. })
        && let Some(text) = outcome.status()
    {
        let (x, y) = win::point_from_lparam(wparam as isize);
        osd::show(&text, false, x, y);
    }
}
