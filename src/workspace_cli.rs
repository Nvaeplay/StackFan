//! `stackfan --workspace HWND STEP...`: drives the launcher's workspace menu
//! from the command line, for the acceptance harness. Each step goes through
//! the same `workspace_menu::build` / `run` calls a right-click in the
//! launcher makes, in this process (workspaces live in memory, so a running
//! StackFan's are not touched). Results go to the log.
//!
//! Steps:
//! - `menu`: logs the menu items for the current window.
//! - `pick TEXT`: picks the first enabled item whose label (submenus joined
//!   with " > ") contains TEXT, waiting for a file manager to open if it
//!   splits; logs the outcome and the arrangement.
//! - `target HWND` / `target new`: the window the next steps act on; `new` is
//!   the window that last joined a workspace.
//! - `wait MS`: handles window messages for MS milliseconds.
//!
//! Example: `--workspace 132456 "pick side by side" "target new" "pick top and
//! bottom" "pick Focus" "pick Step out" "pick End"`.

use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, HWND_MESSAGE, MSG, MsgWaitForMultipleObjects, PM_REMOVE,
    PeekMessageW, QS_ALLINPUT, TranslateMessage,
};

use crate::{WM_APP_MANAGER_OPENED, WM_APP_WORKSPACE_PRUNE, log, stack, win, workspace, workspace_menu};

/// How long a split waits for its file manager (the shell gives up at 5 s).
const OPEN_WAIT: Duration = Duration::from_secs(8);

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_APP_MANAGER_OPENED => workspace::on_opened(wparam as u32),
        WM_APP_WORKSPACE_PRUNE => workspace::on_member_closed(),
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    0
}

pub fn run(args: &[String]) {
    let notify = unsafe {
        let hinst = GetModuleHandleW(null());
        let class = win::register_class(hinst, "StackFanWorkspaceCli", Some(proc), null_mut());
        CreateWindowExW(0, class.as_ptr(), null(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), hinst, null())
    };
    workspace::init(notify, WM_APP_MANAGER_OPENED, WM_APP_WORKSPACE_PRUNE);
    let mut target: HWND = match args.first().and_then(|a| a.parse::<isize>().ok()) {
        Some(h) => h as HWND,
        None => {
            log!("workspace cli: first argument must be a window handle (decimal)");
            return;
        }
    };
    for step in &args[1..] {
        let (verb, rest) = step.split_once(' ').unwrap_or((step.as_str(), ""));
        match verb {
            "menu" => {
                for (id, label, grayed) in build(target).items() {
                    log!("workspace cli: menu {id} {}\"{label}\"", if grayed { "(grayed) " } else { "" });
                }
            }
            "pick" => pick(target, rest.trim()),
            "target" if rest.trim() == "new" => match workspace::last_joined() {
                Some(h) => target = h,
                None => log!("workspace cli: no window has joined yet"),
            },
            "target" => match rest.trim().parse::<isize>() {
                Ok(h) => target = h as HWND,
                Err(_) => log!("workspace cli: bad handle \"{rest}\""),
            },
            "wait" => pump(Duration::from_millis(rest.trim().parse().unwrap_or(0)), || false),
            _ => log!("workspace cli: unknown step \"{step}\""),
        }
    }
}

/// The menu as the launcher builds it, with the other switchable windows to pair with.
fn build(target: HWND) -> workspace_menu::Menu {
    let others: Vec<(HWND, String)> = stack::windows_in_z_order()
        .into_iter()
        .filter(|&h| h != target && stack::is_switchable(h))
        .map(|h| (h, win::title(h)))
        .collect();
    workspace_menu::build(target, &others)
}

fn pick(target: HWND, text: &str) {
    let menu = build(target);
    let Some((id, label, _)) = menu.items().into_iter().find(|(_, l, grayed)| !grayed && l.contains(text)) else {
        log!("workspace cli: no enabled item matches \"{text}\"");
        return;
    };
    log!("workspace cli: picking \"{label}\" for window {}", target as isize);
    let r = workspace_menu::run(target, &menu, id);
    log!("workspace cli: \"{label}\" -> {r:?}");
    if workspace::is_busy() {
        pump(OPEN_WAIT, || !workspace::is_busy());
    }
    for (h, r) in workspace::arrangement(target).unwrap_or_default() {
        let actual = win::frame_bounds(h);
        log!("workspace cli: cell {} {:?} actual {:?}", h as isize, r, actual);
    }
}

/// Handles messages until `done` or `limit` passes.
fn pump(limit: Duration, done: impl Fn() -> bool) {
    let until = Instant::now() + limit;
    while !done() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        unsafe {
            MsgWaitForMultipleObjects(0, null(), 0, left.as_millis().min(100) as u32, QS_ALLINPUT);
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}
