//! Close the selected window with x, or an elevated one with x x.
//!
//! A close is always one ordinary WM_CLOSE: the app may still ask to save or
//! refuse, and nothing is terminated or retried. Windows running with higher
//! privileges than StackFan (an app started "as administrator") don't accept
//! messages from it, so the first x on one only arms ("X again ...") and a
//! second, separate x on the same window within `DOUBLE_MS` asks Windows for
//! permission (the normal UAC prompt) to run StackFan once more in a narrow
//! helper mode that re-checks that one window and posts that one WM_CLOSE.
//! When StackFan itself runs elevated the double x is still required, and
//! the close is posted directly.
//!
//! Everything a press acts on is checked first: the window is a real,
//! visible top-level app window on this desktop and session, not StackFan's,
//! not the shell's and not a system service's, and it is still the very
//! window (same handle, process, thread and process start time) the first
//! press saw. It must be shown on the current virtual desktop (minimized
//! and pinned-to-all-desktops windows count): a window on another virtual
//! desktop, or cloaked in any other way, or whose cloaking Windows can't
//! report, is refused. These checks run at every press, once more just
//! before the WM_CLOSE is posted, and in the elevated helper after consent.
//!
//! The virtual desktop manager lives in Explorer, which can hang. Its
//! questions go to one COM worker thread through a short queue, and each
//! press waits at most `PRESS_BUDGET_MS` for all of its answers. No answer
//! in time means the press closes nothing ("Windows didn't answer"); a late
//! answer finds no one waiting and is dropped. The worker only reads.
//!
//! The desktop chord's swipe down (`Closer::close_focused`) uses the same
//! checks and the same single WM_CLOSE on the window that has focus, but has
//! no second press: an elevated window is refused, never armed, so it never
//! asks for permission.
//!
//! The state machine is generic over `Platform` so tests drive it with a
//! synthetic privilege layer and a simulated clock; `Win32` is the real one.

#![allow(dead_code)] // Wired up by the window-command views.

use std::cell::Cell;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    BOOL, CloseHandle, FILETIME, GetLastError, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM,
};
use windows_sys::Win32::Graphics::Dwm::{DWM_CLOAKED_SHELL, DWMWA_CLOAKED, DwmGetWindowAttribute};
#[cfg(test)]
use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
use windows_sys::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, IsWellKnownSid, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TOKEN_USER, TokenIntegrityLevel, TokenUser, WinLocalServiceSid, WinLocalSystemSid,
    WinNetworkServiceSid,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetExitCodeProcess, GetProcessTimes, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject,
};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GA_ROOT, GW_OWNER, GWL_EXSTYLE, GetAncestor, GetDesktopWindow, GetForegroundWindow, GetWindow, GetWindowLongPtrW,
    GetWindowThreadProcessId, IsWindow, IsWindowVisible, PostMessageW, SW_HIDE, WM_CLOSE, WS_EX_APPWINDOW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

use crate::win::{self, wide};

/// The second x of an elevated close must come within this long of the
/// first; after a normal close, any x this soon is ignored so a quick double
/// tap can't also close the card that took its place.
pub const DOUBLE_MS: u32 = 650;
/// Presses closer together than this are switch chatter, not a person.
pub const MIN_GAP_MS: u32 = 50;
/// How long the elevated helper may act after the second x: the UAC prompt
/// plus the helper's own check. A later consent closes nothing.
pub const HELPER_DEADLINE_MS: u32 = 120_000;
/// Extra wait for the helper's answer past its deadline before giving up.
const HELPER_GRACE_MS: u32 = 5_000;
/// How long the worker waits for the consented helper to finish its check.
const HELPER_EXIT_WAIT_MS: u32 = 10_000;
/// The most one press waits for the virtual desktop manager, all of its
/// questions together. A healthy Explorer answers in microseconds.
pub const PRESS_BUDGET_MS: u64 = 150;
/// The elevated helper starts COM cold, so it may wait longer.
const HELPER_BUDGET_MS: u64 = 2_000;
/// Questions waiting for the desktop worker; more are refused at once.
const QUERY_QUEUE: usize = 2;

/// The one command line the helper accepts, after the program path.
pub const HELPER_FLAG: &str = "--stackfan-close-window";

/// Helper and worker result codes (the helper's exit code, or the worker's
/// own when the helper never ran).
pub mod code {
    pub const OK: i32 = 0;
    pub const BAD_ARGS: i32 = 2;
    pub const STALE: i32 = 3;
    pub const INELIGIBLE: i32 = 4;
    pub const POST_FAILED: i32 = 5;
    pub const EXPIRED: i32 = 6;
    pub const LAUNCH_FAILED: i32 = 7;
    pub const NO_ANSWER: i32 = 8;
    /// ERROR_CANCELLED: the person said no to the UAC prompt.
    pub const DECLINED: i32 = 1223;
}

const SHELL_CLASSES: &[&str] = &["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"];

/// The window a press acts on, as precisely as Windows can say: a reused
/// handle or process id never matches an old identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub hwnd: isize,
    pub pid: u32,
    pub tid: u32,
    /// The process's start time (FILETIME ticks).
    pub created: u64,
    pub session: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Privilege {
    /// StackFan's own WM_CLOSE reaches it.
    Normal,
    /// Elevated (high integrity), or StackFan can't read its token while
    /// StackFan itself isn't elevated: needs x x.
    Elevated,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub id: Identity,
    pub privilege: Privilege,
    pub title: String,
}

/// Why a press did nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    NoWindow,
    Gone,
    NotTopLevel,
    NotAppWindow,
    Hidden,
    OtherDesktop,
    OtherSession,
    Own,
    Shell,
    System,
    /// Not the window the first x armed (handle reused, app restarted...).
    Stale,
    /// The selection or view changed, or another key came, after the first x.
    TargetChanged,
    /// Too soon after a close: the next card isn't closed by the same tap.
    Cooldown,
    /// Waiting for the answer to a permission prompt.
    Pending,
    /// Held key auto-repeat (only with `key`).
    Repeat,
    Chatter,
    /// Windows (the virtual desktop manager) didn't answer in time.
    NoAnswer,
    /// Runs as administrator, and only x x may ask for that (not a swipe).
    Elevated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    PostFailed,
    LaunchFailed,
    Stale,
    Ineligible,
    Expired,
    NoAnswer,
    Other(i32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Nothing,
    /// WM_CLOSE posted; the app decides (it may ask to save, or refuse).
    Closing { hwnd: isize, title: String },
    /// First x on an elevated window; a second one before `until_ms` closes it.
    Armed { hwnd: isize, title: String, until_ms: u32 },
    /// The UAC prompt is (about to be) shown.
    AskingWindows { hwnd: isize, title: String },
    /// The elevated helper re-checked the window and posted its WM_CLOSE.
    Closed { hwnd: isize, title: String },
    Declined { title: String },
    Failed { title: String, why: Failure },
    TimedOut { title: String },
    /// The armed x lapsed.
    Expired,
    Ignored(Why),
    Rejected(Why),
}

impl Outcome {
    /// A line for the view's status bar, or None to leave it alone.
    pub fn status(&self) -> Option<String> {
        Some(match self {
            Outcome::Nothing | Outcome::Ignored(_) => return None,
            Outcome::Closing { title, .. } => format!("Asked \u{201c}{title}\u{201d} to close"),
            Outcome::Armed { title, .. } => format!("X again to close \u{201c}{title}\u{201d} as administrator"),
            Outcome::AskingWindows { title, .. } => format!("Asking Windows for permission to close \u{201c}{title}\u{201d}\u{2026}"),
            Outcome::Closed { title, .. } => format!("Asked \u{201c}{title}\u{201d} to close (as administrator)"),
            Outcome::Declined { title } => format!("Permission declined; \u{201c}{title}\u{201d} stays open"),
            Outcome::Failed { title, why } => format!("Couldn't close \u{201c}{title}\u{201d}: {}", failure_text(*why)),
            Outcome::TimedOut { title } => format!("No answer from Windows; \u{201c}{title}\u{201d} stays open"),
            Outcome::Expired => String::new(),
            Outcome::Rejected(why) => match why {
                Why::TargetChanged => "Selection changed; nothing closed".into(),
                Why::Stale | Why::Gone => "That window changed; nothing closed".into(),
                Why::Own => "That's StackFan's own window".into(),
                Why::Shell => "That's part of the Windows shell".into(),
                Why::System => "That window belongs to Windows itself".into(),
                Why::OtherSession | Why::OtherDesktop => "That window is on another desktop".into(),
                Why::NoAnswer => "Windows didn't answer in time; nothing closed".into(),
                Why::Elevated => "That window runs as administrator; nothing closed".into(),
                _ => "That window can't be closed from here".into(),
            },
        })
    }
}

fn failure_text(f: Failure) -> &'static str {
    match f {
        Failure::PostFailed => "Windows refused the request",
        Failure::LaunchFailed => "couldn't ask Windows for permission",
        Failure::Stale => "the window changed",
        Failure::Ineligible => "it can't be closed from here",
        Failure::Expired => "permission came too late",
        Failure::NoAnswer => "the helper didn't answer",
        Failure::Other(_) => "something went wrong",
    }
}

/// What the elevated helper gets: one window identity and a deadline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HelperRequest {
    pub id: Identity,
    /// System time (FILETIME ticks) after which the helper does nothing.
    pub deadline: u64,
}

impl HelperRequest {
    fn to_args(self) -> String {
        format!("{HELPER_FLAG} {} {} {} {} {}", self.id.hwnd, self.id.pid, self.id.tid, self.id.created, self.deadline)
    }

    /// Exactly the five decimal numbers `to_args` writes; anything else is refused.
    fn parse(args: &[String]) -> Option<HelperRequest> {
        if args.len() != 5 {
            return None;
        }
        let n = |s: &str| -> Option<u64> {
            (!s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok()).flatten()
        };
        let hwnd = n(&args[0])?;
        let pid = u32::try_from(n(&args[1])?).ok()?;
        let tid = u32::try_from(n(&args[2])?).ok()?;
        let created = n(&args[3])?;
        let deadline = n(&args[4])?;
        if hwnd == 0 || hwnd > isize::MAX as u64 || pid == 0 || tid == 0 || created == 0 {
            return None;
        }
        // The session is the helper's own; it is checked against the target's.
        Some(HelperRequest { id: Identity { hwnd: hwnd as isize, pid, tid, created, session: 0 }, deadline })
    }
}

/// The parts of Windows the state machine uses; tests substitute their own.
pub trait Platform {
    /// Everything about `hwnd` a close depends on, or why it can't be closed.
    fn inspect(&self, hwnd: isize) -> Result<Target, Why>;
    fn self_elevated(&self) -> bool;
    /// One WM_CLOSE, posted (never sent: a hung app can't stall StackFan).
    /// May refuse (false) if the window is no longer shown on this desktop.
    fn post_close(&self, hwnd: isize) -> bool;
    /// Starts the elevated helper without waiting; its result comes back
    /// later through `Closer::helper_done` with this ticket.
    fn launch_helper(&mut self, ticket: u32, req: HelperRequest) -> bool;
    /// System time, FILETIME ticks.
    fn now_filetime(&self) -> u64;
    /// The window that has focus now (0 for none).
    fn foreground(&self) -> isize {
        0
    }
    /// A press (or the helper's run) starts: its checks share one time budget.
    fn begin_press(&self) {}
    fn end_press(&self) {}
}

enum State {
    Idle,
    Armed { target: Target, at: u32, spoiled: bool },
    /// Presses before `until` are ignored.
    Guard { until: u32 },
    Pending { ticket: u32, hwnd: isize, title: String, give_up: u32 },
}

/// The close state machine. Main thread only; nothing here blocks.
pub struct Closer<P: Platform = Win32> {
    platform: P,
    state: State,
    ticket: u32,
    /// For `key`: the close key is down and no key-up has come since.
    held: bool,
}

impl Closer<Win32> {
    /// The UAC worker reports to `notify_hwnd` with `notify_msg`
    /// (wparam = ticket, lparam = code); pass those to `helper_done`.
    pub fn new(notify_hwnd: HWND, notify_msg: u32) -> Self {
        Closer::with_platform(Win32::new(notify_hwnd, notify_msg))
    }
}

impl<P: Platform> Closer<P> {
    pub fn with_platform(platform: P) -> Self {
        Closer { platform, state: State::Idle, ticket: 0, held: false }
    }

    pub fn platform(&self) -> &P {
        &self.platform
    }

    /// Armed or waiting for a permission answer: keep calling `tick`.
    pub fn busy(&self) -> bool {
        matches!(self.state, State::Armed { .. } | State::Pending { .. })
    }

    /// For callers that see raw key-downs and key-ups (auto-repeat sends
    /// more downs without ups): only a fresh down reaches `close_key`.
    pub fn key(&mut self, hwnd: Option<isize>, down: bool, now: u32) -> Outcome {
        if !down {
            self.held = false;
            return Outcome::Nothing;
        }
        if std::mem::replace(&mut self.held, true) {
            return Outcome::Ignored(Why::Repeat);
        }
        match hwnd {
            Some(h) => self.close_key(h, now),
            None => {
                self.cancel(now);
                Outcome::Rejected(Why::NoWindow)
            }
        }
    }

    /// One fresh x press with `hwnd` selected. Returns within
    /// `PRESS_BUDGET_MS` (plus local Win32 calls) even if Explorer hangs.
    pub fn close_key(&mut self, hwnd: isize, now: u32) -> Outcome {
        self.platform.begin_press();
        let out = self.press(hwnd, now);
        self.platform.end_press();
        out
    }

    /// One close of the window that had focus when a gesture was made
    /// (`hwnd`, read then). It must still have focus, pass every check,
    /// and not be elevated: there is no second press, so nothing asks for
    /// permission. Only ever one WM_CLOSE, after a last look that it's still
    /// the same window and still has focus. Same time budget as `close_key`.
    pub fn close_focused(&mut self, hwnd: isize, now: u32) -> Outcome {
        self.platform.begin_press();
        let out = self.focused(hwnd, now);
        self.platform.end_press();
        out
    }

    fn focused(&mut self, hwnd: isize, now: u32) -> Outcome {
        self.expire(now);
        match self.state {
            State::Idle => {}
            State::Guard { .. } => return Outcome::Ignored(Why::Cooldown),
            State::Pending { .. } => return Outcome::Ignored(Why::Pending),
            // Not reached from a gesture; an x armed meanwhile is spoiled.
            State::Armed { .. } => {
                self.cancel(now);
                return Outcome::Rejected(Why::TargetChanged);
            }
        }
        if hwnd == 0 {
            return Outcome::Rejected(Why::NoWindow);
        }
        if self.platform.foreground() != hwnd {
            return Outcome::Rejected(Why::TargetChanged);
        }
        let target = match self.platform.inspect(hwnd) {
            Ok(t) if t.privilege == Privilege::Normal => t,
            Ok(_) => return Outcome::Rejected(Why::Elevated),
            Err(why) => return Outcome::Rejected(why),
        };
        self.state = State::Guard { until: now.wrapping_add(DOUBLE_MS) };
        match self.platform.inspect(hwnd) {
            Ok(t) if t.id == target.id && t.privilege == Privilege::Normal => {}
            Ok(_) | Err(Why::Gone) => return Outcome::Rejected(Why::Stale),
            Err(why) => return Outcome::Rejected(why),
        }
        if self.platform.foreground() != hwnd {
            return Outcome::Rejected(Why::TargetChanged);
        }
        if self.platform.post_close(hwnd) {
            Outcome::Closing { hwnd, title: target.title }
        } else {
            Outcome::Failed { title: target.title, why: Failure::PostFailed }
        }
    }

    fn press(&mut self, hwnd: isize, now: u32) -> Outcome {
        self.expire(now);
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Idle => self.first(hwnd, now),
            State::Guard { until } => {
                self.state = State::Guard { until };
                Outcome::Ignored(Why::Cooldown)
            }
            s @ State::Pending { .. } => {
                self.state = s;
                Outcome::Ignored(Why::Pending)
            }
            State::Armed { target, at, spoiled } => {
                if spoiled || hwnd != target.id.hwnd {
                    // Swallowed: the "X again" status named another window.
                    self.state = State::Guard { until: at.wrapping_add(DOUBLE_MS) };
                    return Outcome::Rejected(Why::TargetChanged);
                }
                if now.wrapping_sub(at) < MIN_GAP_MS {
                    self.state = State::Armed { target, at, spoiled };
                    return Outcome::Ignored(Why::Chatter);
                }
                self.second(target, now)
            }
        }
    }

    /// Anything other than x: another key, a selection, cursor or view
    /// change, Esc, focus loss. An armed x is spoiled, and an x that still
    /// arrives within its window is swallowed. A permission prompt already
    /// shown can't be withdrawn; its consent still only closes that window.
    pub fn cancel(&mut self, now: u32) {
        self.expire(now);
        if let State::Armed { spoiled, .. } = &mut self.state {
            *spoiled = true;
        }
    }

    /// The worker's report (from `notify_msg`). Unknown or late tickets are ignored.
    pub fn helper_done(&mut self, wparam: WPARAM, lparam: LPARAM, now: u32) -> Outcome {
        let (ticket, result) = (wparam as u32, lparam as i32);
        let State::Pending { ticket: t, hwnd, title, .. } = &self.state else { return Outcome::Nothing };
        if *t != ticket {
            return Outcome::Nothing;
        }
        let (hwnd, title) = (*hwnd, title.clone());
        self.state = State::Guard { until: now.wrapping_add(DOUBLE_MS) };
        match result {
            code::OK => Outcome::Closed { hwnd, title },
            code::DECLINED => Outcome::Declined { title },
            code::STALE => Outcome::Failed { title, why: Failure::Stale },
            code::INELIGIBLE => Outcome::Failed { title, why: Failure::Ineligible },
            code::POST_FAILED => Outcome::Failed { title, why: Failure::PostFailed },
            code::EXPIRED => Outcome::Failed { title, why: Failure::Expired },
            code::LAUNCH_FAILED => Outcome::Failed { title, why: Failure::LaunchFailed },
            code::NO_ANSWER => Outcome::Failed { title, why: Failure::NoAnswer },
            c => Outcome::Failed { title, why: Failure::Other(c) },
        }
    }

    /// Call from a timer while `busy`: reports a lapsed arm or an
    /// unanswered permission request so the status can be cleared.
    pub fn tick(&mut self, now: u32) -> Option<Outcome> {
        match &self.state {
            State::Armed { at, .. } if now.wrapping_sub(*at) > DOUBLE_MS => {
                self.state = State::Idle;
                Some(Outcome::Expired)
            }
            State::Pending { give_up, title, .. } if after(now, *give_up) => {
                let title = title.clone();
                self.state = State::Guard { until: now.wrapping_add(DOUBLE_MS) };
                Some(Outcome::TimedOut { title })
            }
            State::Guard { until } if after(now, *until) => {
                self.state = State::Idle;
                None
            }
            _ => None,
        }
    }

    fn expire(&mut self, now: u32) {
        match &self.state {
            State::Armed { at, .. } if now.wrapping_sub(*at) > DOUBLE_MS => self.state = State::Idle,
            State::Guard { until } if after(now, *until) => self.state = State::Idle,
            _ => {}
        }
    }

    fn first(&mut self, hwnd: isize, now: u32) -> Outcome {
        let target = match self.platform.inspect(hwnd) {
            Ok(t) => t,
            Err(why) => return Outcome::Rejected(why),
        };
        match target.privilege {
            Privilege::Normal => self.post(target, now),
            Privilege::Elevated => {
                let out = Outcome::Armed { hwnd, title: target.title.clone(), until_ms: now.wrapping_add(DOUBLE_MS) };
                self.state = State::Armed { target, at: now, spoiled: false };
                out
            }
        }
    }

    fn second(&mut self, armed: Target, now: u32) -> Outcome {
        let target = match self.platform.inspect(armed.id.hwnd) {
            Ok(t) if t.id == armed.id && t.privilege == Privilege::Elevated => t,
            Ok(_) | Err(Why::Gone) => {
                self.state = State::Guard { until: now.wrapping_add(DOUBLE_MS) };
                return Outcome::Rejected(Why::Stale);
            }
            Err(why) => {
                self.state = State::Guard { until: now.wrapping_add(DOUBLE_MS) };
                return Outcome::Rejected(why);
            }
        };
        if self.platform.self_elevated() {
            return self.post(target, now);
        }
        self.ticket = self.ticket.wrapping_add(1);
        let req = HelperRequest {
            id: target.id,
            deadline: self.platform.now_filetime() + HELPER_DEADLINE_MS as u64 * 10_000,
        };
        let (hwnd, title) = (target.id.hwnd, target.title);
        if !self.platform.launch_helper(self.ticket, req) {
            self.state = State::Guard { until: now.wrapping_add(DOUBLE_MS) };
            return Outcome::Failed { title, why: Failure::LaunchFailed };
        }
        let give_up = now.wrapping_add(HELPER_DEADLINE_MS + HELPER_GRACE_MS);
        self.state = State::Pending { ticket: self.ticket, hwnd, title: title.clone(), give_up };
        Outcome::AskingWindows { hwnd, title }
    }

    fn post(&mut self, target: Target, now: u32) -> Outcome {
        self.state = State::Guard { until: now.wrapping_add(DOUBLE_MS) };
        // Last look right before dispatch: still the same window, still
        // shown on this virtual desktop.
        match self.platform.inspect(target.id.hwnd) {
            Ok(t) if t.id == target.id => {}
            Ok(_) | Err(Why::Gone) => return Outcome::Rejected(Why::Stale),
            Err(why) => return Outcome::Rejected(why),
        }
        if self.platform.post_close(target.id.hwnd) {
            Outcome::Closing { hwnd: target.id.hwnd, title: target.title }
        } else {
            Outcome::Failed { title: target.title, why: Failure::PostFailed }
        }
    }
}

/// `now` is at or past `t` on a wrapping millisecond clock.
fn after(now: u32, t: u32) -> bool {
    (now.wrapping_sub(t) as i32) >= 0
}

// ---------------------------------------------------------------- the elevated helper

/// The elevated helper's entry point. Call it first thing in `main`, before
/// any other start-up: Some(exit code) means this process is the helper and
/// must exit with it; None means a normal start. Only the exact command
/// line `<exe> --stackfan-close-window <hwnd> <pid> <tid> <created> <deadline>`
/// is accepted; with the flag but anything else, it refuses (exit 2), so a
/// malformed elevated start never becomes a full StackFan.
pub fn helper_main() -> Option<i32> {
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    if args.first().map(String::as_str) != Some(HELPER_FLAG) {
        return None;
    }
    let Some(req) = HelperRequest::parse(&args[1..]) else { return Some(code::BAD_ARGS) };
    let p = Win32::helper();
    Some(helper_run(&p, req))
}

/// The helper's whole job, after consent: check that the deadline holds and
/// that the window is still exactly the one asked about and still closable,
/// then post one WM_CLOSE.
pub fn helper_run<P: Platform>(p: &P, req: HelperRequest) -> i32 {
    p.begin_press();
    let result = helper_check_and_post(p, req);
    p.end_press();
    result
}

fn helper_check_and_post<P: Platform>(p: &P, mut req: HelperRequest) -> i32 {
    let now = p.now_filetime();
    if now > req.deadline {
        return code::EXPIRED;
    }
    if req.deadline - now > 2 * HELPER_DEADLINE_MS as u64 * 10_000 {
        return code::BAD_ARGS;
    }
    let target = match p.inspect(req.id.hwnd) {
        Ok(t) => t,
        Err(Why::Gone | Why::Stale) => return code::STALE,
        Err(Why::NoAnswer) => return code::NO_ANSWER,
        Err(_) => return code::INELIGIBLE,
    };
    // The request can't name a session; it must be the helper's own, which
    // `inspect` already required of the target.
    req.id.session = target.id.session;
    if target.id != req.id {
        return code::STALE;
    }
    // Only ever the one window named on the command line.
    if p.post_close(req.id.hwnd) { code::OK } else { code::POST_FAILED }
}

// ---------------------------------------------------------------- Windows

/// The real platform.
pub struct Win32 {
    notify: isize,
    notify_msg: u32,
    own_pid: u32,
    own_session: u32,
    own_integrity: u32,
    /// Test fixtures close their own windows; StackFan never does.
    allow_own: bool,
    /// Test fixtures pretend their windows and themselves are elevated, to
    /// drive the x x path without UAC.
    fake_elevation: bool,
    desktops: Option<Arc<DesktopQueries>>,
    budget: Duration,
    /// When the current press's budget runs out.
    press_deadline: Cell<Option<Instant>>,
}

const INTEGRITY_HIGH: u32 = 0x3000;
const INTEGRITY_SYSTEM: u32 = 0x4000;

impl Win32 {
    /// Starts the process's desktop worker on first use (it warms up the
    /// virtual desktop manager at once, so the first press isn't slow).
    fn new(notify: HWND, notify_msg: u32) -> Win32 {
        Win32::with_desktops(notify, notify_msg, DesktopQueries::shared(), PRESS_BUDGET_MS)
    }

    fn with_desktops(notify: HWND, notify_msg: u32, desktops: Option<Arc<DesktopQueries>>, budget_ms: u64) -> Win32 {
        let own_pid = unsafe { GetCurrentProcessId() };
        let mut own_session = u32::MAX;
        unsafe { ProcessIdToSessionId(own_pid, &mut own_session) };
        let own_integrity = unsafe { process_token(GetCurrentProcess()) }.map_or(0, |t| t.integrity);
        Win32 {
            notify: notify as isize,
            notify_msg,
            own_pid,
            own_session,
            own_integrity,
            allow_own: false,
            fake_elevation: false,
            desktops,
            budget: Duration::from_millis(budget_ms),
            press_deadline: Cell::new(None),
        }
    }

    fn helper() -> Win32 {
        Win32::with_desktops(null_mut(), 0, DesktopQueries::shared(), HELPER_BUDGET_MS)
    }

    /// For tests with windows of their own process on a hidden desktop.
    #[cfg(test)]
    pub fn for_tests(notify: HWND, notify_msg: u32) -> Win32 {
        Win32 { allow_own: true, ..Win32::new(notify, notify_msg) }
    }

    /// Where the virtual desktop manager stands: Ok(Some(here)) when it
    /// answered, Ok(None) when it couldn't (no shell), Err(NoAnswer) when the
    /// press's budget ran out or the worker is busy or gone.
    fn membership(&self, hwnd: HWND) -> Result<Option<bool>, Why> {
        let deadline = self.press_deadline.get().unwrap_or_else(|| Instant::now() + self.budget);
        let left = deadline.saturating_duration_since(Instant::now());
        let Some(desktops) = &self.desktops else { return Err(Why::NoAnswer) };
        if left.is_zero() {
            return Err(Why::NoAnswer);
        }
        desktops.ask(hwnd as isize, left).ok_or(Why::NoAnswer)
    }

    /// Shown on the current virtual desktop: DWM must say the window isn't
    /// cloaked (windows on other virtual desktops are cloaked by the shell),
    /// and the virtual desktop manager must not place it on another desktop.
    /// When DWM can't answer, it's refused; when the manager says it can't
    /// (Explorer restarting, no shell), DWM's answer stands; when it doesn't
    /// answer in time, it's refused. Minimized windows and those pinned to
    /// all desktops are uncloaked and pass.
    fn shown_here(&self, hwnd: HWND) -> Result<(), Why> {
        uncloaked(hwnd)?;
        if self.membership(hwnd)? == Some(false) {
            return Err(Why::OtherDesktop);
        }
        Ok(())
    }

    fn on_my_desktop(hwnd: HWND) -> bool {
        unsafe extern "system" fn find(h: HWND, lparam: LPARAM) -> BOOL {
            let want = unsafe { &mut *(lparam as *mut (HWND, bool)) };
            if h == want.0 {
                want.1 = true;
                return 0;
            }
            1
        }
        let mut want = (hwnd, false);
        unsafe { EnumWindows(Some(find), &mut want as *mut (HWND, bool) as LPARAM) };
        want.1
    }
}

/// DWM reports the window as not cloaked; an unreadable state is refused.
fn uncloaked(hwnd: HWND) -> Result<(), Why> {
    let mut cloaked = 0u32;
    let hr = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as _, (&mut cloaked as *mut u32).cast(), 4) };
    if hr != 0 {
        return Err(Why::Hidden);
    }
    if cloaked & DWM_CLOAKED_SHELL != 0 {
        return Err(Why::OtherDesktop);
    }
    if cloaked != 0 {
        return Err(Why::Hidden);
    }
    Ok(())
}

/// One question for the desktop worker; the answer goes back on `reply`
/// if anyone is still waiting for it.
struct Query {
    hwnd: isize,
    reply: SyncSender<Option<bool>>,
}

/// One COM-initialized worker thread that asks the virtual desktop manager
/// which desktop a window is on, so a hung Explorer can't stall the caller.
/// It only reads, never posts or closes anything, and never waits on the
/// process: it ends when its queue is dropped, or with the process.
pub struct DesktopQueries {
    queue: SyncSender<Query>,
}

impl DesktopQueries {
    /// The process's one worker, started on first use. None if no thread
    /// could be started (every press is then refused).
    fn shared() -> Option<Arc<DesktopQueries>> {
        static SHARED: OnceLock<Option<Arc<DesktopQueries>>> = OnceLock::new();
        SHARED.get_or_init(|| DesktopQueries::spawn(production_ask, true).map(Arc::new)).clone()
    }

    fn spawn(ask: fn(isize) -> Option<bool>, com: bool) -> Option<DesktopQueries> {
        let (queue, rx) = sync_channel::<Query>(QUERY_QUEUE);
        std::thread::Builder::new()
            .name("stackfan-desktop-queries".into())
            .spawn(move || desktop_worker(rx, ask, com))
            .ok()?;
        Some(DesktopQueries { queue })
    }

    /// The manager's answer for `hwnd`, waiting at most `wait`. None when
    /// the queue is full, the worker is gone, or time ran out; an answer
    /// that comes later is dropped by the worker.
    fn ask(&self, hwnd: isize, wait: Duration) -> Option<Option<bool>> {
        let (reply, answer) = sync_channel(1);
        match self.queue.try_send(Query { hwnd, reply }) {
            Ok(()) => {}
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => return None,
        }
        answer.recv_timeout(wait).ok()
    }
}

fn production_ask(hwnd: isize) -> Option<bool> {
    crate::desktop::on_current(hwnd as HWND)
}

fn desktop_worker(rx: Receiver<Query>, ask: fn(isize) -> Option<bool>, com: bool) {
    if com {
        // Multithreaded: this worker blocks on its queue and never pumps
        // messages, which a single-threaded apartment would need.
        unsafe { CoInitializeEx(null(), COINIT_MULTITHREADED as u32) };
        // Make the manager now, not on the first press.
        ask(unsafe { GetDesktopWindow() } as isize);
    }
    while let Ok(q) = rx.recv() {
        let answer = ask(q.hwnd);
        // Whoever asked may have given up; then this goes nowhere.
        let _ = q.reply.try_send(answer);
    }
}

struct TokenFacts {
    integrity: u32,
    service: bool,
}

/// Integrity level and service-account check of a process's token, or None
/// when its token can't be read.
unsafe fn process_token(process: HANDLE) -> Option<TokenFacts> {
    unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let mut buf = [0u64; 64];
        let mut len = 0u32;
        let mut facts = None;
        if GetTokenInformation(token, TokenIntegrityLevel, buf.as_mut_ptr().cast(), size_of::<[u64; 64]>() as u32, &mut len) != 0 {
            let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
            let sid = label.Label.Sid;
            let n = *GetSidSubAuthorityCount(sid);
            if n > 0 {
                facts = Some(TokenFacts { integrity: *GetSidSubAuthority(sid, n as u32 - 1), service: false });
            }
        }
        if let Some(f) = &mut facts {
            if GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), size_of::<[u64; 64]>() as u32, &mut len) != 0 {
                let sid = (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid;
                f.service = [WinLocalSystemSid, WinLocalServiceSid, WinNetworkServiceSid].into_iter().any(|k| IsWellKnownSid(sid, k) != 0);
            } else {
                facts = None;
            }
        }
        CloseHandle(token);
        facts
    }
}

impl Platform for Win32 {
    fn inspect(&self, h: isize) -> Result<Target, Why> {
        let hwnd = h as HWND;
        unsafe {
            if h == 0 {
                return Err(Why::NoWindow);
            }
            if IsWindow(hwnd) == 0 {
                return Err(Why::Gone);
            }
            if hwnd == GetDesktopWindow() || GetAncestor(hwnd, GA_ROOT) != hwnd {
                return Err(Why::NotTopLevel);
            }
            let mut pid = 0u32;
            let tid = GetWindowThreadProcessId(hwnd, &mut pid);
            if tid == 0 || pid == 0 {
                return Err(Why::Gone);
            }
            if pid == self.own_pid && !self.allow_own {
                return Err(Why::Own);
            }
            if SHELL_CLASSES.contains(&win::class_name(hwnd).as_str()) {
                return Err(Why::Shell);
            }
            if IsWindowVisible(hwnd) == 0 {
                return Err(Why::Hidden);
            }
            self.shown_here(hwnd)?;
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            if ex & WS_EX_NOACTIVATE != 0
                || (ex & WS_EX_APPWINDOW == 0 && (ex & WS_EX_TOOLWINDOW != 0 || !GetWindow(hwnd, GW_OWNER).is_null()))
            {
                return Err(Why::NotAppWindow);
            }
            let title = win::title(hwnd);
            if title.is_empty() {
                return Err(Why::NotAppWindow);
            }
            if !Win32::on_my_desktop(hwnd) {
                return Err(Why::OtherDesktop);
            }
            let mut session = u32::MAX;
            if ProcessIdToSessionId(pid, &mut session) == 0 || session != self.own_session {
                return Err(Why::OtherSession);
            }
            // Protected and system processes don't even open for limited queries.
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return Err(Why::System);
            }
            let (mut created, mut x1, mut x2, mut x3): (FILETIME, FILETIME, FILETIME, FILETIME) = (zeroed(), zeroed(), zeroed(), zeroed());
            let timed = GetProcessTimes(process, &mut created, &mut x1, &mut x2, &mut x3) != 0;
            let token = process_token(process);
            CloseHandle(process);
            if !timed {
                return Err(Why::System);
            }
            let privilege = match token {
                Some(t) if t.service || t.integrity >= INTEGRITY_SYSTEM => return Err(Why::System),
                Some(t) if t.integrity > self.own_integrity => Privilege::Elevated,
                // Elevated StackFan still wants x x for an elevated window.
                Some(t) if t.integrity >= INTEGRITY_HIGH => Privilege::Elevated,
                Some(_) if self.fake_elevation => Privilege::Elevated,
                Some(_) => Privilege::Normal,
                // An elevated app of this user usually hides its token from a
                // non-elevated StackFan; the helper, once elevated, reads it
                // and refuses a system process. Elevated StackFan should read
                // any token of this session that isn't Windows' own.
                None if self.own_integrity < INTEGRITY_HIGH => Privilege::Elevated,
                None => return Err(Why::System),
            };
            // Re-read the window's owner: the handle may have been reused meanwhile.
            let mut pid2 = 0u32;
            if GetWindowThreadProcessId(hwnd, &mut pid2) != tid || pid2 != pid {
                return Err(Why::Stale);
            }
            let created = (created.dwHighDateTime as u64) << 32 | created.dwLowDateTime as u64;
            Ok(Target { id: Identity { hwnd: h, pid, tid, created, session }, privilege, title })
        }
    }

    fn self_elevated(&self) -> bool {
        self.fake_elevation || self.own_integrity >= INTEGRITY_HIGH
    }

    fn foreground(&self) -> isize {
        unsafe { GetForegroundWindow() as isize }
    }

    fn post_close(&self, hwnd: isize) -> bool {
        // Closest possible to the post: a window moved to another virtual
        // desktop (cloaked) since the last full check gets nothing. DWM only:
        // the manager was asked in that check, moments ago.
        if uncloaked(hwnd as HWND).is_err() {
            return false;
        }
        unsafe { PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0) != 0 }
    }

    fn launch_helper(&mut self, ticket: u32, req: HelperRequest) -> bool {
        let Ok(exe) = std::env::current_exe() else { return false };
        let (notify, msg) = (self.notify, self.notify_msg);
        // The prompt's owner: StackFan's own control window, which lives as
        // long as StackFan; never the target or an overlay that may be gone.
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(notify as HWND, &mut pid) };
        let owner = if notify != 0 && unsafe { IsWindow(notify as HWND) } != 0 && pid == self.own_pid { notify } else { 0 };
        // ShellExecuteEx waits for the person to answer the UAC prompt, so
        // it runs on its own thread; the answer comes back as a message.
        std::thread::Builder::new()
            .name("stackfan-close-helper".into())
            .spawn(move || {
                let result = run_elevated(&exe, &req.to_args(), owner);
                unsafe { PostMessageW(notify as HWND, msg, ticket as WPARAM, result as LPARAM) };
            })
            .is_ok()
    }

    fn begin_press(&self) {
        self.press_deadline.set(Some(Instant::now() + self.budget));
    }

    fn end_press(&self) {
        self.press_deadline.set(None);
    }

    fn now_filetime(&self) -> u64 {
        let mut ft: FILETIME = unsafe { zeroed() };
        unsafe { GetSystemTimeAsFileTime(&mut ft) };
        (ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64
    }
}

/// Runs `exe args` through the UAC prompt and waits (bounded) for its exit code.
fn run_elevated(exe: &std::path::Path, args: &str, owner: isize) -> i32 {
    let file = wide(&exe.to_string_lossy());
    let params = wide(args);
    let verb = wide("runas");
    // ShellExecuteEx may hand off to shell extensions: it wants COM, in a
    // single-threaded apartment, on the calling thread.
    let com = unsafe { CoInitializeEx(null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) } >= 0;
    let result = shell_execute_elevated(&file, &params, &verb, owner);
    if com {
        unsafe { CoUninitialize() };
    }
    result
}

fn shell_execute_elevated(file: &[u16], params: &[u16], verb: &[u16], owner: isize) -> i32 {
    unsafe {
        let mut sei: SHELLEXECUTEINFOW = zeroed();
        sei.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        sei.hwnd = owner as HWND;
        sei.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
        sei.lpVerb = verb.as_ptr();
        sei.lpFile = file.as_ptr();
        sei.lpParameters = params.as_ptr();
        sei.lpDirectory = null();
        sei.nShow = SW_HIDE;
        if ShellExecuteExW(&mut sei) == 0 {
            return if GetLastError() == code::DECLINED as u32 { code::DECLINED } else { code::LAUNCH_FAILED };
        }
        if sei.hProcess.is_null() {
            return code::NO_ANSWER;
        }
        let mut exit = code::NO_ANSWER as u32;
        if WaitForSingleObject(sei.hProcess, HELPER_EXIT_WAIT_MS) == WAIT_OBJECT_0 {
            GetExitCodeProcess(sei.hProcess, &mut exit);
        }
        CloseHandle(sei.hProcess);
        exit as i32
    }
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    /// A synthetic privilege layer: windows, their identities and
    /// privileges, and every request the machine makes.
    #[derive(Default)]
    struct Fake {
        windows: RefCell<HashMap<isize, Result<Target, Why>>>,
        elevated: bool,
        posts: RefCell<Vec<isize>>,
        launches: Rc<RefCell<Vec<(u32, HelperRequest)>>>,
        launch_ok: bool,
        clock_ft: u64,
        /// How many times `inspect` has been asked.
        inspects: std::cell::Cell<u32>,
        /// (n, hwnd, state): from the n-th inspect on (1-based), `hwnd` is in
        /// `state`, e.g. moved to another virtual desktop mid-way.
        script: RefCell<Vec<(u32, isize, Result<Target, Why>)>>,
        /// The last-instant check inside `post_close` refuses (the window
        /// moved after the final `inspect`).
        refuse_post: std::cell::Cell<bool>,
        /// The focused window, and (n, hwnd): from the n-th `foreground`
        /// call on (1-based), focus is on `hwnd`.
        focus: std::cell::Cell<isize>,
        focus_script: RefCell<Vec<(u32, isize)>>,
        foregrounds: std::cell::Cell<u32>,
    }

    impl Fake {
        fn new() -> Fake {
            Fake { launch_ok: true, clock_ft: 1_000_000_000, ..Default::default() }
        }
        fn add(&self, hwnd: isize, privilege: Privilege) {
            let id = Identity { hwnd, pid: hwnd as u32 + 1000, tid: hwnd as u32 + 2000, created: 77, session: 1 };
            self.windows.borrow_mut().insert(hwnd, Ok(Target { id, privilege, title: format!("W{hwnd}") }));
        }
        /// The same handle now belongs to a different process instance.
        fn restart(&self, hwnd: isize) {
            if let Some(Ok(t)) = self.windows.borrow_mut().get_mut(&hwnd) {
                t.id.created += 1;
            }
        }
        fn set(&self, hwnd: isize, r: Result<Target, Why>) {
            self.windows.borrow_mut().insert(hwnd, r);
        }
        /// `hwnd` changes to `r` at the `n`-th inspect from now.
        fn at_inspect(&self, n: u32, hwnd: isize, r: Result<Target, Why>) {
            self.script.borrow_mut().push((self.inspects.get() + n, hwnd, r));
        }
    }

    impl Platform for Fake {
        fn inspect(&self, hwnd: isize) -> Result<Target, Why> {
            let n = self.inspects.get() + 1;
            self.inspects.set(n);
            let due: Vec<_> = self.script.borrow().iter().filter(|(at, ..)| *at == n).cloned().collect();
            for (_, h, r) in due {
                self.windows.borrow_mut().insert(h, r);
            }
            self.windows.borrow().get(&hwnd).cloned().unwrap_or(Err(Why::Gone))
        }
        fn self_elevated(&self) -> bool {
            self.elevated
        }
        fn post_close(&self, hwnd: isize) -> bool {
            if self.refuse_post.get() {
                return false;
            }
            self.posts.borrow_mut().push(hwnd);
            true
        }
        fn launch_helper(&mut self, ticket: u32, req: HelperRequest) -> bool {
            self.launches.borrow_mut().push((ticket, req));
            self.launch_ok
        }
        fn now_filetime(&self) -> u64 {
            self.clock_ft
        }
        fn foreground(&self) -> isize {
            let n = self.foregrounds.get() + 1;
            self.foregrounds.set(n);
            if let Some(&(_, h)) = self.focus_script.borrow().iter().find(|(at, _)| *at == n) {
                self.focus.set(h);
            }
            self.focus.get()
        }
    }

    const N: isize = 10; // a normal window
    const N2: isize = 11; // the next card
    const E: isize = 20; // an elevated window
    const E2: isize = 21;

    fn machine() -> Closer<Fake> {
        let f = Fake::new();
        f.add(N, Privilege::Normal);
        f.add(N2, Privilege::Normal);
        f.add(E, Privilege::Elevated);
        f.add(E2, Privilege::Elevated);
        Closer::with_platform(f)
    }

    fn posts(c: &Closer<Fake>) -> Vec<isize> {
        c.platform.posts.borrow().clone()
    }

    fn launches(c: &Closer<Fake>) -> usize {
        c.platform.launches.borrow().len()
    }

    fn ticket(c: &Closer<Fake>) -> u32 {
        c.platform.launches.borrow().last().unwrap().0
    }

    fn focus(c: &Closer<Fake>, hwnd: isize) {
        c.platform.focus.set(hwnd);
    }

    #[test]
    fn swipe_down_closes_the_focused_window_once() {
        let mut c = machine();
        focus(&c, N);
        assert!(matches!(c.close_focused(N, 1000), Outcome::Closing { hwnd: N, .. }));
        assert_eq!(posts(&c), vec![N]);
        // The next window takes focus; a second swipe within the guard does nothing.
        focus(&c, N2);
        assert_eq!(c.close_focused(N2, 1300), Outcome::Ignored(Why::Cooldown));
        assert_eq!(posts(&c), vec![N]);
        assert!(matches!(c.close_focused(N2, 1000 + DOUBLE_MS + 1), Outcome::Closing { hwnd: N2, .. }));
        assert_eq!(posts(&c), vec![N, N2]);
        assert!(!c.busy() && launches(&c) == 0);
    }

    #[test]
    fn swipe_down_never_closes_another_window_than_the_focused_one() {
        // Focus moved between the swipe and its turn on the UI thread.
        let mut c = machine();
        focus(&c, N2);
        assert_eq!(c.close_focused(N, 1000), Outcome::Rejected(Why::TargetChanged));
        // Focus moves during the checks, before the post.
        let mut c = machine();
        focus(&c, N);
        c.platform.focus_script.borrow_mut().push((2, N2));
        assert_eq!(c.close_focused(N, 1000), Outcome::Rejected(Why::TargetChanged));
        // No focused window at all.
        let mut c = machine();
        assert_eq!(c.close_focused(0, 1000), Outcome::Rejected(Why::NoWindow));
        assert!(posts(&c).is_empty());
    }

    #[test]
    fn swipe_down_refuses_elevated_and_ineligible_windows_without_asking() {
        let mut c = machine();
        focus(&c, E);
        let out = c.close_focused(E, 1000);
        assert_eq!(out, Outcome::Rejected(Why::Elevated));
        assert_eq!(out.status().unwrap(), "That window runs as administrator; nothing closed");
        // Again: still refused, never armed into a permission prompt.
        assert_eq!(c.close_focused(E, 1200), Outcome::Rejected(Why::Elevated));
        assert!(!c.busy() && launches(&c) == 0 && posts(&c).is_empty());
        // Elevated StackFan: still refused.
        let mut c = machine();
        c.platform.elevated = true;
        focus(&c, E);
        assert_eq!(c.close_focused(E, 1000), Outcome::Rejected(Why::Elevated));
        for why in [Why::Own, Why::Shell, Why::System, Why::NotAppWindow, Why::Hidden, Why::OtherDesktop] {
            let mut c = machine();
            c.platform.set(N, Err(why));
            focus(&c, N);
            assert_eq!(c.close_focused(N, 1000), Outcome::Rejected(why));
            assert!(posts(&c).is_empty() && launches(&c) == 0);
        }
    }

    #[test]
    fn swipe_down_on_a_stale_or_refused_window_closes_nothing() {
        // The app restarted under the same handle between the checks.
        let mut c = machine();
        focus(&c, N);
        let mut t = c.platform.inspect(N).unwrap();
        t.id.created += 1;
        c.platform.at_inspect(2, N, Ok(t));
        assert_eq!(c.close_focused(N, 1000), Outcome::Rejected(Why::Stale));
        // Gone before the post.
        let mut c = machine();
        focus(&c, N);
        c.platform.at_inspect(2, N, Err(Why::Gone));
        assert_eq!(c.close_focused(N, 1000), Outcome::Rejected(Why::Stale));
        assert!(posts(&c).is_empty());
        // Windows refuses the post: reported, not retried.
        let mut c = machine();
        focus(&c, N);
        c.platform.refuse_post.set(true);
        assert!(matches!(c.close_focused(N, 1000), Outcome::Failed { why: Failure::PostFailed, .. }));
        c.platform.refuse_post.set(false);
        assert_eq!(c.close_focused(N, 1100), Outcome::Ignored(Why::Cooldown));
        assert!(posts(&c).is_empty());
    }

    #[test]
    fn x_on_a_normal_window_posts_one_close() {
        let mut c = machine();
        assert!(matches!(c.close_key(N, 1000), Outcome::Closing { hwnd: N, .. }));
        assert_eq!(posts(&c), vec![N]);
        assert!(!c.busy());
    }

    #[test]
    fn rapid_x_over_two_windows_closes_only_the_first() {
        let mut c = machine();
        c.close_key(N, 1000);
        // The selection moved to the next card as the first closed.
        c.cancel(1050);
        assert_eq!(c.close_key(N2, 1150), Outcome::Ignored(Why::Cooldown));
        assert_eq!(c.close_key(N, 1600), Outcome::Ignored(Why::Cooldown), "no retry on the same window either");
        assert_eq!(posts(&c), vec![N]);
        // After the window, the next card closes normally.
        assert!(matches!(c.close_key(N2, 1000 + DOUBLE_MS + 1), Outcome::Closing { hwnd: N2, .. }));
        assert_eq!(posts(&c), vec![N, N2]);
    }

    #[test]
    fn elevated_window_arms_then_second_distinct_tap_asks_windows() {
        let mut c = machine();
        let a = c.close_key(E, 1000);
        assert_eq!(a, Outcome::Armed { hwnd: E, title: "W20".into(), until_ms: 1000 + DOUBLE_MS });
        assert_eq!(a.status().unwrap(), "X again to close \u{201c}W20\u{201d} as administrator");
        assert!(c.busy());
        assert!(posts(&c).is_empty() && launches(&c) == 0, "first x does nothing to the window");
        assert!(matches!(c.close_key(E, 1200), Outcome::AskingWindows { hwnd: E, .. }));
        assert_eq!(launches(&c), 1);
        let (_, req) = c.platform.launches.borrow()[0];
        assert_eq!(req.id, c.platform.inspect(E).unwrap().id);
        assert_eq!(req.deadline, 1_000_000_000 + HELPER_DEADLINE_MS as u64 * 10_000);
        assert!(posts(&c).is_empty(), "StackFan never posts to an elevated window itself");
        let t = ticket(&c);
        assert!(matches!(c.helper_done(t as WPARAM, code::OK as LPARAM, 5000), Outcome::Closed { hwnd: E, .. }));
        assert!(!c.busy());
    }

    #[test]
    fn held_key_repeat_never_counts_as_the_second_x() {
        let mut c = machine();
        // Key down, then auto-repeat downs with no key-up (typematic delay
        // 250 ms at its shortest, then ~33 ms apart).
        assert!(matches!(c.key(Some(E), true, 1000), Outcome::Armed { .. }));
        for t in [1250, 1283, 1316, 1349, 1382] {
            assert_eq!(c.key(Some(E), true, t), Outcome::Ignored(Why::Repeat));
        }
        c.key(Some(E), false, 1400);
        assert_eq!(launches(&c), 0, "holding x asks nothing");
        // The arm lapses; a later tap starts over.
        assert_eq!(c.tick(1000 + DOUBLE_MS + 1), Some(Outcome::Expired));
        assert!(matches!(c.key(Some(E), true, 2000), Outcome::Armed { .. }));
    }

    #[test]
    fn two_distinct_taps_count_as_double() {
        let mut c = machine();
        assert!(matches!(c.key(Some(E), true, 1000), Outcome::Armed { .. }));
        assert_eq!(c.key(Some(E), false, 1080), Outcome::Nothing);
        assert!(matches!(c.key(Some(E), true, 1180), Outcome::AskingWindows { .. }));
        assert_eq!(launches(&c), 1);
    }

    #[test]
    fn held_x_on_a_normal_window_closes_it_once() {
        let mut c = machine();
        assert!(matches!(c.key(Some(N), true, 1000), Outcome::Closing { .. }));
        for t in (1250..3000).step_by(33) {
            c.key(Some(N2), true, t);
        }
        assert_eq!(posts(&c), vec![N]);
    }

    #[test]
    fn chatter_is_not_a_second_tap() {
        let mut c = machine();
        c.close_key(E, 1000);
        assert_eq!(c.close_key(E, 1000 + MIN_GAP_MS - 1), Outcome::Ignored(Why::Chatter));
        assert_eq!(launches(&c), 0);
        // Still armed: a real second tap works.
        assert!(matches!(c.close_key(E, 1200), Outcome::AskingWindows { .. }));
    }

    #[test]
    fn a_late_second_x_arms_again_instead() {
        let mut c = machine();
        c.close_key(E, 1000);
        assert!(matches!(c.close_key(E, 1000 + DOUBLE_MS + 1), Outcome::Armed { .. }));
        assert_eq!(launches(&c), 0);
        // Exactly at the edge still counts.
        let mut c = machine();
        c.close_key(E, 1000);
        assert!(matches!(c.close_key(E, 1000 + DOUBLE_MS), Outcome::AskingWindows { .. }));
    }

    #[test]
    fn selection_change_or_other_key_spoils_the_arm() {
        let mut c = machine();
        c.close_key(E, 1000);
        c.cancel(1100);
        assert_eq!(c.close_key(E, 1200), Outcome::Rejected(Why::TargetChanged));
        assert_eq!(c.close_key(E, 1300), Outcome::Ignored(Why::Cooldown));
        assert_eq!(launches(&c), 0);
        // Once the window has passed, x arms afresh.
        assert!(matches!(c.close_key(E, 1000 + DOUBLE_MS + 1), Outcome::Armed { .. }));
    }

    #[test]
    fn second_x_on_another_window_closes_nothing() {
        let mut c = machine();
        c.close_key(E, 1000);
        assert_eq!(c.close_key(N, 1200), Outcome::Rejected(Why::TargetChanged));
        assert_eq!(c.close_key(E2, 1300), Outcome::Ignored(Why::Cooldown));
        assert!(posts(&c).is_empty() && launches(&c) == 0);
    }

    #[test]
    fn identity_change_between_taps_is_refused() {
        let mut c = machine();
        c.close_key(E, 1000);
        c.platform.restart(E);
        assert_eq!(c.close_key(E, 1200), Outcome::Rejected(Why::Stale));
        assert_eq!(launches(&c), 0);
        let mut c = machine();
        c.close_key(E, 1000);
        c.platform.set(E, Err(Why::Gone));
        assert_eq!(c.close_key(E, 1200), Outcome::Rejected(Why::Stale));
        assert_eq!(launches(&c), 0);
    }

    #[test]
    fn rejected_targets_do_nothing() {
        let mut c = machine();
        for (h, why) in [(30, Why::System), (31, Why::Own), (32, Why::Shell), (33, Why::OtherSession), (34, Why::NotAppWindow)] {
            c.platform.set(h, Err(why));
            assert_eq!(c.close_key(h, 1000 + h as u32 * 1000), Outcome::Rejected(why));
        }
        assert_eq!(c.close_key(99, 90_000), Outcome::Rejected(Why::Gone));
        assert_eq!(c.key(None, true, 91_000), Outcome::Rejected(Why::NoWindow));
        assert!(posts(&c).is_empty() && launches(&c) == 0);
    }

    #[test]
    fn presses_while_waiting_for_permission_are_ignored_and_answers_count_once() {
        let mut c = machine();
        c.close_key(E, 1000);
        c.close_key(E, 1200);
        let t = ticket(&c);
        for now in [1300, 2000, 30_000] {
            assert_eq!(c.close_key(E, now), Outcome::Ignored(Why::Pending));
            assert_eq!(c.close_key(N, now + 1), Outcome::Ignored(Why::Pending));
        }
        c.cancel(30_100);
        assert!(c.busy(), "a shown prompt can't be withdrawn");
        assert_eq!(c.helper_done((t + 1) as WPARAM, 0, 31_000), Outcome::Nothing, "unknown ticket");
        assert!(matches!(c.helper_done(t as WPARAM, 0, 31_000), Outcome::Closed { .. }));
        assert_eq!(c.helper_done(t as WPARAM, 0, 31_001), Outcome::Nothing, "duplicate answer");
        assert_eq!(launches(&c), 1);
        assert!(posts(&c).is_empty());
    }

    #[test]
    fn declined_permission_leaves_the_window_and_can_be_tried_again() {
        let mut c = machine();
        c.close_key(E, 1000);
        c.close_key(E, 1200);
        let t = ticket(&c);
        let out = c.helper_done(t as WPARAM, code::DECLINED as LPARAM, 9000);
        assert_eq!(out, Outcome::Declined { title: "W20".into() });
        assert_eq!(out.status().unwrap(), "Permission declined; \u{201c}W20\u{201d} stays open");
        // A press still in flight from the prompt is ignored...
        assert_eq!(c.close_key(E, 9100), Outcome::Ignored(Why::Cooldown));
        // ...then it starts over from the first x.
        assert!(matches!(c.close_key(E, 9000 + DOUBLE_MS + 1), Outcome::Armed { .. }));
        assert_eq!(launches(&c), 1);
    }

    #[test]
    fn helper_failures_are_reported() {
        for (code_, why) in [
            (code::STALE, Failure::Stale),
            (code::INELIGIBLE, Failure::Ineligible),
            (code::EXPIRED, Failure::Expired),
            (code::POST_FAILED, Failure::PostFailed),
            (code::LAUNCH_FAILED, Failure::LaunchFailed),
            (code::NO_ANSWER, Failure::NoAnswer),
            (42, Failure::Other(42)),
        ] {
            let mut c = machine();
            c.close_key(E, 1000);
            c.close_key(E, 1200);
            let t = ticket(&c);
            assert_eq!(c.helper_done(t as WPARAM, code_ as LPARAM, 2000), Outcome::Failed { title: "W20".into(), why });
        }
    }

    #[test]
    fn an_unanswered_prompt_times_out_and_a_late_answer_is_dropped() {
        let mut c = machine();
        c.close_key(E, 1000);
        c.close_key(E, 1200);
        let t = ticket(&c);
        assert_eq!(c.tick(1200 + HELPER_DEADLINE_MS), None);
        assert_eq!(c.tick(1200 + HELPER_DEADLINE_MS + HELPER_GRACE_MS), Some(Outcome::TimedOut { title: "W20".into() }));
        assert!(!c.busy());
        assert_eq!(c.helper_done(t as WPARAM, 0, 200_000), Outcome::Nothing);
    }

    #[test]
    fn launch_failure_is_reported_and_not_retried() {
        let mut c = machine();
        c.platform.launch_ok = false;
        c.close_key(E, 1000);
        assert_eq!(c.close_key(E, 1200), Outcome::Failed { title: "W20".into(), why: Failure::LaunchFailed });
        assert_eq!(c.close_key(E, 1300), Outcome::Ignored(Why::Cooldown));
        assert_eq!(launches(&c), 1);
    }

    #[test]
    fn elevated_stackfan_still_wants_x_x_and_posts_directly() {
        let mut c = machine();
        c.platform.elevated = true;
        assert!(matches!(c.close_key(E, 1000), Outcome::Armed { .. }));
        assert!(posts(&c).is_empty());
        assert!(matches!(c.close_key(E, 1200), Outcome::Closing { hwnd: E, .. }));
        assert_eq!(posts(&c), vec![E]);
        assert_eq!(launches(&c), 0);
    }

    #[test]
    fn clock_wraparound() {
        let mut c = machine();
        let t0 = u32::MAX - 100;
        c.close_key(E, t0);
        assert!(matches!(c.close_key(E, t0.wrapping_add(300)), Outcome::AskingWindows { .. }));
        let mut c = machine();
        c.close_key(N, t0);
        assert_eq!(c.close_key(N2, t0.wrapping_add(200)), Outcome::Ignored(Why::Cooldown));
        assert!(matches!(c.close_key(N2, t0.wrapping_add(DOUBLE_MS + 1)), Outcome::Closing { .. }));
    }

    // ------------------------------------------------ virtual desktops and cloaking

    #[test]
    fn a_window_on_another_virtual_desktop_is_refused() {
        let mut c = machine();
        c.platform.set(N, Err(Why::OtherDesktop));
        c.platform.set(E, Err(Why::OtherDesktop));
        let out = c.close_key(N, 1000);
        assert_eq!(out, Outcome::Rejected(Why::OtherDesktop));
        assert_eq!(out.status().unwrap(), "That window is on another desktop");
        assert_eq!(c.close_key(E, 2000), Outcome::Rejected(Why::OtherDesktop));
        assert!(posts(&c).is_empty() && launches(&c) == 0 && !c.busy());
    }

    #[test]
    fn moving_to_another_desktop_between_taps_closes_nothing() {
        for why in [Why::OtherDesktop, Why::Hidden] {
            let mut c = machine();
            assert!(matches!(c.close_key(E, 1000), Outcome::Armed { .. }));
            c.platform.set(E, Err(why));
            assert_eq!(c.close_key(E, 1200), Outcome::Rejected(why));
            assert!(posts(&c).is_empty() && launches(&c) == 0);
            assert_eq!(c.close_key(E, 1300), Outcome::Ignored(Why::Cooldown));
        }
    }

    #[test]
    fn moving_away_just_before_dispatch_closes_nothing() {
        // Normal window: shown at the tap, on another desktop by the final
        // check right before the post.
        let mut c = machine();
        c.platform.at_inspect(2, N, Err(Why::OtherDesktop));
        assert_eq!(c.close_key(N, 1000), Outcome::Rejected(Why::OtherDesktop));
        assert!(posts(&c).is_empty());
        assert_eq!(c.close_key(N2, 1100), Outcome::Ignored(Why::Cooldown), "still guards the next card");

        // Elevated StackFan, elevated window: moved between the second tap's
        // check and the post.
        let mut c = machine();
        c.platform.elevated = true;
        c.close_key(E, 1000);
        c.platform.at_inspect(2, E, Err(Why::OtherDesktop));
        assert_eq!(c.close_key(E, 1200), Outcome::Rejected(Why::OtherDesktop));
        assert!(posts(&c).is_empty());

        // Replaced by another window under the same handle at that instant.
        let mut c = machine();
        let mut other = c.platform.inspect(N).unwrap();
        other.id.created += 1;
        c.platform.at_inspect(2, N, Ok(other));
        assert_eq!(c.close_key(N, 1000), Outcome::Rejected(Why::Stale));
        assert!(posts(&c).is_empty());

        // Moved after the final inspect: the platform's own last-instant
        // check refuses the post.
        let mut c = machine();
        c.platform.refuse_post.set(true);
        assert!(matches!(c.close_key(N, 1000), Outcome::Failed { why: Failure::PostFailed, .. }));
        assert!(posts(&c).is_empty());
    }

    // ------------------------------------------------ the helper, after a simulated UAC answer

    #[test]
    fn helper_refuses_a_window_moved_to_another_desktop_during_the_prompt() {
        let f = Fake::new();
        f.add(E, Privilege::Elevated);
        let req = request_for(&f, E);
        f.set(E, Err(Why::OtherDesktop));
        assert_eq!(helper_run(&f, req), code::INELIGIBLE);
        f.set(E, Err(Why::Hidden));
        assert_eq!(helper_run(&f, req), code::INELIGIBLE);
        // Moved after the helper's check, before its post.
        f.add(E, Privilege::Elevated);
        f.refuse_post.set(true);
        assert_eq!(helper_run(&f, req), code::POST_FAILED);
        assert!(f.posts.borrow().is_empty());
    }

    #[test]
    fn helper_never_acts_on_any_other_window() {
        let f = Fake::new();
        f.add(E, Privilege::Elevated);
        f.add(E2, Privilege::Elevated);
        f.add(N, Privilege::Normal);
        // Another window of the very same process.
        let mut sibling = f.inspect(E).unwrap();
        sibling.id.hwnd = 22;
        f.set(22, Ok(sibling));
        let req = request_for(&f, E);
        // E's process identity under another window's handle matches nothing.
        for h in [E2, N, 99] {
            let wrong = HelperRequest { id: Identity { hwnd: h, ..req.id }, ..req };
            assert_eq!(helper_run(&f, wrong), code::STALE, "hwnd {h}");
        }
        assert!(f.posts.borrow().is_empty());
        assert_eq!(helper_run(&f, req), code::OK);
        assert_eq!(*f.posts.borrow(), vec![E], "exactly the named window, once; not its sibling 22");
    }

    fn request_for(f: &Fake, hwnd: isize) -> HelperRequest {
        let mut id = f.inspect(hwnd).unwrap().id;
        id.session = 0; // the command line doesn't carry it
        HelperRequest { id, deadline: f.clock_ft + HELPER_DEADLINE_MS as u64 * 10_000 }
    }

    #[test]
    fn helper_rechecks_the_target_after_consent() {
        let f = Fake::new();
        f.add(E, Privilege::Elevated);
        let req = request_for(&f, E);
        assert_eq!(helper_run(&f, req), code::OK);
        assert_eq!(*f.posts.borrow(), vec![E]);

        // While the prompt was up, the app restarted and reused the handle.
        let f = Fake::new();
        f.add(E, Privilege::Elevated);
        let req = request_for(&f, E);
        f.restart(E);
        assert_eq!(helper_run(&f, req), code::STALE);
        // ...or closed.
        f.set(E, Err(Why::Gone));
        assert_eq!(helper_run(&f, req), code::STALE);
        // ...or the handle is now a system window, or another session's.
        for why in [Why::System, Why::Shell, Why::OtherSession, Why::OtherDesktop, Why::Hidden] {
            f.set(E, Err(why));
            assert_eq!(helper_run(&f, req), code::INELIGIBLE);
        }
        assert!(f.posts.borrow().is_empty());
    }

    #[test]
    fn helper_refuses_late_or_unbounded_deadlines() {
        let mut f = Fake::new();
        f.add(E, Privilege::Elevated);
        let req = request_for(&f, E);
        f.clock_ft = req.deadline + 1;
        assert_eq!(helper_run(&f, req), code::EXPIRED);
        f.clock_ft = 1_000_000_000;
        let far = HelperRequest { deadline: req.deadline + 10 * HELPER_DEADLINE_MS as u64 * 10_000, ..req };
        assert_eq!(helper_run(&f, far), code::BAD_ARGS);
        assert!(f.posts.borrow().is_empty());
    }

    #[test]
    fn helper_command_line_is_exact() {
        let id = Identity { hwnd: 0x1234, pid: 99, tid: 100, created: 133_000_000_000_000_000, session: 0 };
        let req = HelperRequest { id, deadline: 133_000_000_100_000_000 };
        let line = req.to_args();
        let args: Vec<String> = line.split(' ').map(String::from).collect();
        assert_eq!(args[0], HELPER_FLAG);
        assert_eq!(HelperRequest::parse(&args[1..]), Some(req));
        let bad = |v: &[&str]| HelperRequest::parse(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(bad(&["1", "2", "3", "4"]), None, "too few");
        assert_eq!(bad(&["1", "2", "3", "4", "5", "6"]), None, "too many");
        assert_eq!(bad(&["1", "2", "3", "4", "cmd.exe"]), None);
        assert_eq!(bad(&["-1", "2", "3", "4", "5"]), None);
        assert_eq!(bad(&["+1", "2", "3", "4", "5"]), None);
        assert_eq!(bad(&["0x10", "2", "3", "4", "5"]), None);
        assert_eq!(bad(&["0", "2", "3", "4", "5"]), None);
        assert_eq!(bad(&["1", "4294967296", "3", "4", "5"]), None, "pid out of range");
        assert_eq!(bad(&["1", "2", "3", "4", "99999999999999999999999"]), None);
    }

    // ------------------------------------------------ real windows on a hidden desktop

    mod real {
        use super::super::*;
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicU32, Ordering};
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::System::StationsAndDesktops::{CloseDesktop, CreateDesktopW, SetThreadDesktop};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
            TranslateMessage, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
        };

        static SERIAL: Mutex<()> = Mutex::new(());
        /// WM_CLOSEs the vetoing test window has received (and refused).
        static VETOED: AtomicU32 = AtomicU32::new(0);

        unsafe extern "system" fn veto_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
            if msg == WM_CLOSE {
                // Like an app that asks "Save changes?" and hears Cancel.
                VETOED.fetch_add(1, Ordering::SeqCst);
                return 0;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        unsafe extern "system" fn plain_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        /// Runs `f` on a thread attached to a new hidden desktop: never shown,
        /// never switched to; nothing on the user's desktop is touched.
        fn on_hidden_desktop(name: &str, f: impl FnOnce() + Send + 'static) {
            let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
            let name = format!("StackFanCloseTest-{}-{name}", std::process::id());
            let result = std::thread::spawn(move || unsafe {
                let desk = CreateDesktopW(wide(&name).as_ptr(), null(), null(), 0, 0x10000000, null());
                assert!(!desk.is_null(), "couldn't make a hidden desktop");
                assert!(SetThreadDesktop(desk) != 0);
                let hinst = GetModuleHandleW(null());
                win::register_class(hinst, "StackFanCloseTestVeto", Some(veto_proc), null_mut());
                win::register_class(hinst, "StackFanCloseTestPlain", Some(plain_proc), null_mut());
                // A shell class name, registered privately in this process.
                win::register_class(hinst, "Progman", Some(plain_proc), null_mut());
                f();
                pump();
                CloseDesktop(desk);
            })
            .join();
            if let Err(e) = result {
                std::panic::resume_unwind(e);
            }
        }

        fn window(class: &str, title: &str, ex: u32, owner: HWND) -> isize {
            unsafe {
                let h = CreateWindowExW(
                    ex,
                    wide(class).as_ptr(),
                    wide(title).as_ptr(),
                    WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                    100,
                    100,
                    400,
                    300,
                    owner,
                    null_mut(),
                    GetModuleHandleW(null()),
                    null(),
                );
                assert!(!h.is_null(), "test window");
                h as isize
            }
        }

        fn pump() {
            unsafe {
                let mut msg: MSG = zeroed();
                while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }

        fn alive(h: isize) -> bool {
            unsafe { IsWindow(h as HWND) != 0 }
        }

        #[test]
        fn veto_is_respected_and_nothing_is_retried() {
            on_hidden_desktop("veto", || {
                VETOED.store(0, Ordering::SeqCst);
                let h = window("StackFanCloseTestVeto", "Unsaved doc", 0, null_mut());
                let mut c = Closer::with_platform(Win32::for_tests(null_mut(), 0));
                let t = c.platform().inspect(h).expect("eligible");
                assert_eq!(t.privilege, Privilege::Normal, "own medium-integrity window");
                assert_eq!(t.id.pid, std::process::id());
                assert!(matches!(c.close_key(h, 1000), Outcome::Closing { .. }));
                assert_eq!(c.close_key(h, 1100), Outcome::Ignored(Why::Cooldown));
                pump();
                assert_eq!(VETOED.load(Ordering::SeqCst), 1, "exactly one WM_CLOSE");
                assert!(alive(h), "the app refused; it stays");
                // Waiting longer sends nothing more.
                for now in (1200..5000).step_by(100) {
                    c.tick(now);
                }
                pump();
                assert_eq!(VETOED.load(Ordering::SeqCst), 1);
                unsafe { DestroyWindow(h as HWND) };
            });
        }

        #[test]
        fn a_window_that_accepts_closes() {
            on_hidden_desktop("accept", || {
                let h = window("StackFanCloseTestPlain", "Plain", 0, null_mut());
                let mut c = Closer::with_platform(Win32::for_tests(null_mut(), 0));
                assert!(matches!(c.close_key(h, 1000), Outcome::Closing { .. }));
                pump();
                assert!(!alive(h));
            });
        }

        #[test]
        fn rapid_x_over_two_real_windows_closes_only_the_first() {
            on_hidden_desktop("two", || {
                let a = window("StackFanCloseTestPlain", "First", 0, null_mut());
                let b = window("StackFanCloseTestPlain", "Second", 0, null_mut());
                let mut c = Closer::with_platform(Win32::for_tests(null_mut(), 0));
                c.close_key(a, 1000);
                pump();
                c.cancel(1010);
                assert_eq!(c.close_key(b, 1120), Outcome::Ignored(Why::Cooldown));
                pump();
                assert!(!alive(a) && alive(b));
                unsafe { DestroyWindow(b as HWND) };
            });
        }

        #[test]
        fn ineligible_windows_are_refused() {
            on_hidden_desktop("refuse", || {
                let p = Win32::for_tests(null_mut(), 0);
                let owner = window("StackFanCloseTestPlain", "Owner", 0, null_mut());
                let owned = window("StackFanCloseTestPlain", "Owned dialog", 0, owner as HWND);
                let tool = window("StackFanCloseTestPlain", "Tool", WS_EX_TOOLWINDOW, null_mut());
                let untitled = window("StackFanCloseTestPlain", "", 0, null_mut());
                let shell = window("Progman", "Program Manager", 0, null_mut());
                assert_eq!(p.inspect(owned).unwrap_err(), Why::NotAppWindow);
                assert_eq!(p.inspect(tool).unwrap_err(), Why::NotAppWindow);
                assert_eq!(p.inspect(untitled).unwrap_err(), Why::NotAppWindow);
                assert_eq!(p.inspect(shell).unwrap_err(), Why::Shell);
                assert_eq!(p.inspect(unsafe { GetDesktopWindow() } as isize).unwrap_err(), Why::NotTopLevel);
                assert_eq!(p.inspect(0).unwrap_err(), Why::NoWindow);
                // StackFan itself never closes its own windows.
                let real = Win32::helper();
                assert_eq!(real.inspect(owner).unwrap_err(), Why::Own);
                for h in [owned, tool, untitled, shell, owner] {
                    unsafe { DestroyWindow(h as HWND) };
                }
                assert_eq!(p.inspect(owner).unwrap_err(), Why::Gone);
            });
        }

        #[test]
        fn helper_with_a_changed_identity_posts_nothing() {
            on_hidden_desktop("stale", || {
                VETOED.store(0, Ordering::SeqCst);
                let h = window("StackFanCloseTestVeto", "Doc", 0, null_mut());
                let p = Win32::for_tests(null_mut(), 0);
                let id = p.inspect(h).unwrap().id;
                let deadline = p.now_filetime() + HELPER_DEADLINE_MS as u64 * 10_000;
                for wrong in [
                    Identity { created: id.created + 1, ..id },
                    Identity { pid: id.pid + 4, ..id },
                    Identity { tid: id.tid + 4, ..id },
                ] {
                    assert_eq!(helper_run(&p, HelperRequest { id: wrong, deadline }), code::STALE);
                }
                assert_eq!(helper_run(&p, HelperRequest { id, deadline: p.now_filetime() - 1 }), code::EXPIRED);
                pump();
                assert_eq!(VETOED.load(Ordering::SeqCst), 0, "nothing posted");
                // The exact identity goes through, once.
                assert_eq!(helper_run(&p, HelperRequest { id, deadline }), code::OK);
                pump();
                assert_eq!(VETOED.load(Ordering::SeqCst), 1);
                unsafe { DestroyWindow(h as HWND) };
                // Closed while the prompt was up.
                assert_eq!(helper_run(&p, HelperRequest { id, deadline }), code::STALE);
            });
        }

        fn cloak(h: isize, on: bool) -> bool {
            let v: BOOL = on as BOOL;
            unsafe { DwmSetWindowAttribute(h as HWND, DWMWA_CLOAK as _, (&v as *const BOOL).cast(), 4) == 0 }
        }

        #[test]
        fn cloaked_window_gets_no_close_at_any_step() {
            on_hidden_desktop("cloak", || {
                VETOED.store(0, Ordering::SeqCst);
                let h = window("StackFanCloseTestVeto", "Cloaked doc", 0, null_mut());
                let p = Win32::for_tests(null_mut(), 0);
                let id = p.inspect(h).expect("eligible while shown").id;
                assert!(cloak(h, true), "DWM cloaks a window of this process");
                assert_eq!(p.inspect(h).unwrap_err(), Why::Hidden, "visible style, but cloaked");
                assert!(!p.post_close(h), "the last-instant check refuses too");
                let mut c = Closer::with_platform(Win32::for_tests(null_mut(), 0));
                assert_eq!(c.close_key(h, 1000), Outcome::Rejected(Why::Hidden));
                // Cloaked while the UAC prompt was up: the helper refuses.
                let deadline = p.now_filetime() + HELPER_DEADLINE_MS as u64 * 10_000;
                assert_eq!(helper_run(&p, HelperRequest { id, deadline }), code::INELIGIBLE);
                pump();
                assert_eq!(VETOED.load(Ordering::SeqCst), 0, "no WM_CLOSE reached it");
                // Shown again: closable again.
                assert!(cloak(h, false));
                assert!(matches!(c.close_key(h, 5000), Outcome::Closing { .. }));
                pump();
                assert_eq!(VETOED.load(Ordering::SeqCst), 1);
                unsafe { DestroyWindow(h as HWND) };
            });
        }

        #[test]
        fn minimized_window_is_eligible() {
            use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, SW_SHOWMINNOACTIVE, ShowWindow};
            on_hidden_desktop("min", || {
                let h = window("StackFanCloseTestPlain", "Minimized", 0, null_mut());
                unsafe { ShowWindow(h as HWND, SW_SHOWMINNOACTIVE) };
                assert!(unsafe { IsIconic(h as HWND) } != 0);
                let mut c = Closer::with_platform(Win32::for_tests(null_mut(), 0));
                assert!(matches!(c.close_key(h, 1000), Outcome::Closing { .. }));
                pump();
                assert!(!alive(h));
            });
        }

        // -------- the desktop worker, simulated: hung, slow, other desktop

        use std::sync::Condvar;
        use std::sync::atomic::AtomicU8;

        const ANSWER_HERE: u8 = 0;
        const HANG: u8 = 1;
        const ANSWER_ELSEWHERE: u8 = 2;
        const ANSWER_UNKNOWN: u8 = 3;
        const SLOW_HERE: u8 = 4;
        /// Here for the first question, elsewhere after.
        const MOVES_AWAY: u8 = 5;

        static MODE: AtomicU8 = AtomicU8::new(ANSWER_HERE);
        static ASKED: AtomicU32 = AtomicU32::new(0);
        static RELEASE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

        fn simulated_ask(_hwnd: isize) -> Option<bool> {
            let n = ASKED.fetch_add(1, Ordering::SeqCst);
            match MODE.load(Ordering::SeqCst) {
                HANG => {
                    let (lock, cv) = &RELEASE;
                    let mut released = lock.lock().unwrap();
                    while !*released {
                        released = cv.wait(released).unwrap();
                    }
                    Some(true)
                }
                ANSWER_ELSEWHERE => Some(false),
                ANSWER_UNKNOWN => None,
                SLOW_HERE => {
                    std::thread::sleep(Duration::from_millis(30));
                    Some(true)
                }
                MOVES_AWAY => Some(n == 0),
                _ => Some(true),
            }
        }

        fn simulated(mode: u8, fake_elevation: bool) -> Win32 {
            MODE.store(mode, Ordering::SeqCst);
            ASKED.store(0, Ordering::SeqCst);
            *RELEASE.0.lock().unwrap() = false;
            let q = DesktopQueries::spawn(simulated_ask, false).map(Arc::new);
            Win32 { allow_own: true, fake_elevation, ..Win32::with_desktops(null_mut(), 0, q, PRESS_BUDGET_MS) }
        }

        fn release_hung_queries() {
            MODE.store(ANSWER_HERE, Ordering::SeqCst);
            let (lock, cv) = &RELEASE;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }

        #[test]
        fn hung_desktop_query_returns_promptly_and_late_answers_do_nothing() {
            on_hidden_desktop("hung", || {
                VETOED.store(0, Ordering::SeqCst);
                let a = window("StackFanCloseTestVeto", "A", 0, null_mut());
                let b = window("StackFanCloseTestPlain", "B", 0, null_mut());
                // Pretend elevation (window and StackFan): x x posts directly, no UAC.
                let mut c = Closer::with_platform(simulated(HANG, true));
                let mut slowest = Duration::ZERO;
                for (i, now) in [1000u32, 2000, 3000, 4000, 5000].into_iter().enumerate() {
                    let t = Instant::now();
                    let out = c.close_key(a, now);
                    slowest = slowest.max(t.elapsed());
                    assert_eq!(out, Outcome::Rejected(Why::NoAnswer), "press {i}");
                    assert!(!c.busy(), "nothing armed on a press without an answer");
                }
                eprintln!("hung Explorer: slowest press returned in {slowest:?}");
                assert!(slowest < Duration::from_millis(PRESS_BUDGET_MS + 150), "{slowest:?}");
                assert_eq!(Outcome::Rejected(Why::NoAnswer).status().unwrap(), "Windows didn't answer in time; nothing closed");
                // The worker took one question and hangs on it; the queue
                // holds two more; the rest were refused at once.
                assert_eq!(ASKED.load(Ordering::SeqCst), 1);

                // Explorer recovers: the stale questions get answered (here!)
                // with no one waiting.
                release_hung_queries();
                let t = Instant::now();
                while ASKED.load(Ordering::SeqCst) < 1 + QUERY_QUEUE as u32 && t.elapsed() < Duration::from_secs(2) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                std::thread::sleep(Duration::from_millis(20));
                pump();
                assert_eq!(VETOED.load(Ordering::SeqCst), 0, "late answers closed nothing");
                assert!(alive(a));
                assert!(!c.busy());

                // A new target arms and closes on its own answers only.
                assert!(matches!(c.close_key(b, 9000), Outcome::Armed { hwnd, .. } if hwnd == b));
                assert!(matches!(c.close_key(b, 9200), Outcome::Closing { hwnd, .. } if hwnd == b));
                pump();
                assert!(!alive(b) && alive(a));
                assert_eq!(VETOED.load(Ordering::SeqCst), 0);
                unsafe { DestroyWindow(a as HWND) };
            });
        }

        #[test]
        fn explorer_hanging_between_taps_closes_nothing() {
            on_hidden_desktop("hung-between", || {
                VETOED.store(0, Ordering::SeqCst);
                let a = window("StackFanCloseTestVeto", "A", 0, null_mut());
                let mut c = Closer::with_platform(simulated(ANSWER_HERE, true));
                assert!(matches!(c.close_key(a, 1000), Outcome::Armed { .. }));
                MODE.store(HANG, Ordering::SeqCst);
                let t = Instant::now();
                assert_eq!(c.close_key(a, 1200), Outcome::Rejected(Why::NoAnswer));
                assert!(t.elapsed() < Duration::from_millis(PRESS_BUDGET_MS + 150));
                release_hung_queries();
                std::thread::sleep(Duration::from_millis(30));
                pump();
                assert_eq!(VETOED.load(Ordering::SeqCst), 0);
                // The late answer didn't re-arm anything: a press now is a first x.
                assert_eq!(c.close_key(a, 1300), Outcome::Ignored(Why::Cooldown));
                assert!(matches!(c.close_key(a, 1200 + DOUBLE_MS + 1), Outcome::Armed { .. }));
                unsafe { DestroyWindow(a as HWND) };
            });
        }

        #[test]
        fn slow_but_timely_answers_still_close() {
            on_hidden_desktop("slow", || {
                let h = window("StackFanCloseTestPlain", "Slow shell", 0, null_mut());
                let mut c = Closer::with_platform(simulated(SLOW_HERE, false));
                let t = Instant::now();
                assert!(matches!(c.close_key(h, 1000), Outcome::Closing { .. }));
                eprintln!("two 30 ms answers: press took {:?}", t.elapsed());
                pump();
                assert!(!alive(h));
            });
        }

        #[test]
        fn manager_placing_the_window_elsewhere_closes_nothing() {
            on_hidden_desktop("elsewhere", || {
                VETOED.store(0, Ordering::SeqCst);
                let h = window("StackFanCloseTestVeto", "Elsewhere", 0, null_mut());
                let mut c = Closer::with_platform(simulated(ANSWER_ELSEWHERE, false));
                assert_eq!(c.close_key(h, 1000), Outcome::Rejected(Why::OtherDesktop));
                // Here at the tap, moved by the check right before the post.
                let mut c = Closer::with_platform(simulated(MOVES_AWAY, false));
                assert_eq!(c.close_key(h, 1000), Outcome::Rejected(Why::OtherDesktop));
                // Moved while the (simulated) UAC prompt was up.
                let p = simulated(ANSWER_HERE, false);
                let id = p.inspect(h).unwrap().id;
                MODE.store(ANSWER_ELSEWHERE, Ordering::SeqCst);
                let deadline = p.now_filetime() + HELPER_DEADLINE_MS as u64 * 10_000;
                assert_eq!(helper_run(&p, HelperRequest { id, deadline }), code::INELIGIBLE);
                // Explorer hung after consent: the helper gives up, posts nothing.
                MODE.store(HANG, Ordering::SeqCst);
                assert_eq!(helper_run(&p, HelperRequest { id, deadline }), code::NO_ANSWER);
                release_hung_queries();
                std::thread::sleep(Duration::from_millis(20));
                pump();
                assert_eq!(VETOED.load(Ordering::SeqCst), 0);
                unsafe { DestroyWindow(h as HWND) };
            });
        }

        #[test]
        fn manager_unavailable_falls_back_to_dwm() {
            on_hidden_desktop("no-manager", || {
                let h = window("StackFanCloseTestPlain", "No shell", 0, null_mut());
                let mut c = Closer::with_platform(simulated(ANSWER_UNKNOWN, false));
                assert!(matches!(c.close_key(h, 1000), Outcome::Closing { .. }));
                pump();
                assert!(!alive(h));
            });
        }

        #[test]
        fn one_desktop_worker_per_process() {
            let a = Win32::for_tests(null_mut(), 0);
            let b = Win32::helper();
            let (Some(a), Some(b)) = (&a.desktops, &b.desktops) else { panic!("worker started") };
            assert!(Arc::ptr_eq(a, b), "every Win32 shares the one worker");
            assert!(Arc::ptr_eq(a, &DesktopQueries::shared().unwrap()));
        }

        #[test]
        fn ordinary_press_latency_with_the_real_desktop_worker() {
            on_hidden_desktop("latency", || {
                let p = Win32::for_tests(null_mut(), 0);
                let h = window("StackFanCloseTestVeto", "Latency", 0, null_mut());
                // First use may still be warming up the manager.
                p.inspect(h).ok();
                let t = Instant::now();
                for _ in 0..50 {
                    p.begin_press();
                    p.inspect(h).expect("eligible");
                    p.end_press();
                }
                let each = t.elapsed() / 50;
                eprintln!("real worker: one full check takes {each:?}");
                assert!(each < Duration::from_millis(20), "{each:?}");
                unsafe { DestroyWindow(h as HWND) };
            });
        }

        #[test]
        fn own_process_token_reads_as_this_session() {
            let p = Win32::helper();
            assert!(p.own_integrity >= 0x2000, "medium or above: {:#x}", p.own_integrity);
            assert_ne!(p.own_session, u32::MAX);
            assert_ne!(p.own_session, 0, "tests run in the signed-in session");
        }
    }
}
