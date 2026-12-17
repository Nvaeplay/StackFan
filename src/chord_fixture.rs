//! End-to-end tests for the left+right chord (chord.rs) with real Windows input.
//!
//! They install StackFan's own hooks, open test windows in a second process
//! (a plain window that logs what it receives, with an edit box in it) and
//! click, double-click, drag, right-click and swipe on them with SendInput:
//! once as another program's input, which the chord never holds (before), and
//! once standing in for a real mouse (after). Then they compare what the
//! windows got, in what order, with which times, and how late.
//!
//! They move the pointer and click, so they refuse to run on a desktop in use.
//! Run them in Windows Sandbox, from a folder shared into it:
//! `set STACKFAN_SANDBOX=1 && stackfan-<hash>.exe chord_fixture::end_to_end --ignored --nocapture`

use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, ReleaseCapture, SendInput, SetCapture, VK_ESCAPE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowExW, FindWindowW,
    GetCursorPos, GetForegroundWindow, GetMessageTime, WindowFromPoint, GetMessageW, GetSystemMetrics, GetWindowRect, HWND_MESSAGE,
    IDC_ARROW, LoadCursorW, MSG, PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassExW,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SPI_SETMOUSE, SPI_SETMOUSESPEED,
    SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetCursorPos, SetForegroundWindow, SetWindowPos, SystemParametersInfoW,
    TranslateMessage, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WNDCLASSEXW, WS_BORDER, WS_CHILD,
    WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use crate::chord::{CHORD_MS, Side};
use crate::win::wide;

/// `dwExtraInfo` on test input that the hook treats as a real mouse's.
pub const SIMULATED: usize = 0x5346_5349;
/// Set (to its log file) in the second process: it shows the test windows.
const TARGET_ENV: &str = "STACKFAN_CHORD_TARGET";
const TARGET_CLASS: &str = "StackFanChordTarget";
const EM_GETSEL: u32 = 0x00B0;
const EM_SETSEL: u32 = 0x00B1;
const ES_AUTOHSCROLL: u32 = 0x0080;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryPerformanceCounter(count: *mut i64) -> i32;
    fn QueryPerformanceFrequency(freq: *mut i64) -> i32;
}

/// Microseconds on a clock both processes share.
fn now_us() -> i64 {
    let (mut c, mut f) = (0i64, 0i64);
    unsafe {
        QueryPerformanceCounter(&mut c);
        QueryPerformanceFrequency(&mut f);
    }
    (c as i128 * 1_000_000 / f as i128) as i64
}

static TARGET_LOG: Mutex<Option<std::fs::File>> = Mutex::new(None);

unsafe extern "system" fn target_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let name = match msg {
        WM_MOUSEMOVE => "move",
        WM_LBUTTONDOWN => "ldown",
        WM_LBUTTONUP => "lup",
        WM_LBUTTONDBLCLK => "ldbl",
        WM_RBUTTONDOWN => "rdown",
        WM_RBUTTONUP => "rup",
        WM_RBUTTONDBLCLK => "rdbl",
        WM_CONTEXTMENU => "menu",
        _ => "",
    };
    if !name.is_empty() {
        use std::io::Write;
        let (x, y) = (lparam as u16 as i16 as i32, (lparam >> 16) as u16 as i16 as i32);
        let line = format!("{} {name} {x} {y} {}\n", now_us(), unsafe { GetMessageTime() } as u32);
        if let Ok(mut f) = TARGET_LOG.lock()
            && let Some(f) = f.as_mut()
        {
            let _ = f.write_all(line.as_bytes());
        }
    }
    match msg {
        WM_LBUTTONDOWN => unsafe {
            SetCapture(hwnd);
        },
        WM_LBUTTONUP => unsafe {
            ReleaseCapture();
        },
        WM_DESTROY => unsafe { PostQuitMessage(0) },
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// The second process: a window that logs the mouse messages it gets, with
/// an edit box for selecting text and its right-click menu.
#[test]
#[ignore]
fn target_window() {
    let Ok(path) = std::env::var(TARGET_ENV) else { return };
    *TARGET_LOG.lock().unwrap() = Some(std::fs::File::create(path).unwrap());
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hinst = GetModuleHandleW(null());
        let class = wide(TARGET_CLASS);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(target_proc),
            hInstance: hinst,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: 6 as _, // COLOR_WINDOW + 1
            lpszClassName: class.as_ptr(),
            ..zeroed()
        };
        RegisterClassExW(&wc);
        let title = wide("Chord target");
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            40,
            40,
            900,
            640,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        let edit = wide("EDIT");
        let text = wide("alpha beta gamma delta epsilon zeta eta theta iota kappa");
        CreateWindowExW(
            0,
            edit.as_ptr(),
            text.as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_BORDER | ES_AUTOHSCROLL,
            20,
            300,
            600,
            28,
            hwnd,
            null_mut(),
            hinst,
            null(),
        );
        SetForegroundWindow(hwnd);
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Desktop switches the hook asked the control window for.
static SWITCHES: Mutex<Vec<usize>> = Mutex::new(Vec::new());

unsafe extern "system" fn control_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == crate::WM_APP_SWITCH_DESKTOP {
        SWITCHES.lock().unwrap().push(wparam);
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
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

/// Waits `ms` precisely (a spin; the hook runs on its own thread).
fn wait(ms: u32) {
    let until = Instant::now() + Duration::from_micros(ms as u64 * 1000);
    while Instant::now() < until {
        pump();
        std::hint::spin_loop();
    }
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Wait(u32),
    Left(bool),
    Right(bool),
    /// A mouse's relative step.
    Move(i32, i32),
}
use Step::*;

fn send_mouse(flags: u32, dx: i32, dy: i32, extra: usize) {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: 0, dwFlags: flags, time: 0, dwExtraInfo: extra } },
    };
    assert_eq!(unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) }, 1);
}

fn send_key(vk: u16) {
    let key = |up| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { 0 }, time: 0, dwExtraInfo: 0 },
        },
    };
    let inputs = [key(false), key(true)];
    unsafe { SendInput(2, inputs.as_ptr(), size_of::<INPUT>() as i32) };
}

/// One message the target window got.
#[derive(Clone, Debug)]
struct Got {
    at_us: i64,
    name: String,
    x: i32,
    y: i32,
    time: u32,
}

fn read_log(path: &std::path::Path, from_us: i64, to_us: i64) -> Vec<Got> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(' ').collect();
            let got = Got {
                at_us: f.first()?.parse().ok()?,
                name: f.get(1)?.to_string(),
                x: f.get(2)?.parse().ok()?,
                y: f.get(3)?.parse().ok()?,
                time: f.get(4)?.parse().ok()?,
            };
            (got.at_us >= from_us && got.at_us <= to_us).then_some(got)
        })
        .collect()
}

/// What a run of steps produced.
struct Run {
    got: Vec<Got>,
    /// When each press and release was sent (us), in order.
    sent: Vec<(&'static str, i64)>,
    switches: Vec<usize>,
}

struct Rig {
    log: std::path::PathBuf,
    target: HWND,
}

impl Rig {
    /// Puts the pointer at the target's client point, plays `steps` as
    /// `extra` input, waits for things to settle and collects what happened.
    fn play(&self, client: (i32, i32), steps: &[Step], extra: usize) -> Run {
        let mut pt = POINT { x: client.0, y: client.1 };
        unsafe {
            ClientToScreen(self.target, &mut pt);
            SetCursorPos(pt.x, pt.y);
        }
        wait(80);
        SWITCHES.lock().unwrap().clear();
        let start = now_us();
        let mut sent = vec![];
        for &s in steps {
            let mut note = |name| sent.push((name, now_us()));
            match s {
                Wait(ms) => wait(ms),
                Left(down) => {
                    note(if down { "ldown" } else { "lup" });
                    send_mouse(if down { MOUSEEVENTF_LEFTDOWN } else { MOUSEEVENTF_LEFTUP }, 0, 0, extra);
                }
                Right(down) => {
                    note(if down { "rdown" } else { "rup" });
                    send_mouse(if down { MOUSEEVENTF_RIGHTDOWN } else { MOUSEEVENTF_RIGHTUP }, 0, 0, extra);
                }
                Move(dx, dy) => send_mouse(MOUSEEVENTF_MOVE, dx, dy, extra),
            }
        }
        wait(250);
        let got = read_log(&self.log, start, now_us());
        // Past the double-click time, so the next run starts fresh.
        wait(unsafe { GetDoubleClickTime() } + 50);
        Run { got, sent, switches: SWITCHES.lock().unwrap().clone() }
    }
}

/// The button messages and moves, without times, to compare before and after.
/// Moves that go nowhere are left out: Windows adds them after clicks and
/// capture changes, a different number each run.
fn shape(got: &[Got]) -> Vec<String> {
    let mut last = None;
    got.iter()
        .filter(|g| {
            let here = Some((g.x, g.y));
            let keep = g.name != "move" || here != last;
            last = here;
            keep
        })
        .map(|g| format!("{} {},{}", g.name, g.x, g.y))
        .collect()
}

/// Whether `a` is `b` with some of its moves left out: held moves go out in
/// one burst, and Windows merges moves that queue up into the last one.
fn follows(a: &[String], b: &[String]) -> bool {
    let mut rest = b.iter();
    a.iter().all(|x| rest.any(|y| y == x)) && a.last() == b.last()
}

fn buttons(got: &[Got]) -> Vec<String> {
    shape(&got.iter().filter(|g| g.name != "move").cloned().collect::<Vec<_>>())
}

/// How late (ms) the window got each sent press and release.
fn delays(run: &Run) -> Vec<(String, f64)> {
    let mut used = vec![false; run.got.len()];
    run.sent
        .iter()
        .filter_map(|(name, at)| {
            let i = run.got.iter().enumerate().position(|(i, g)| !used[i] && g.name == *name && g.at_us >= *at)?;
            used[i] = true;
            Some((name.to_string(), (run.got[i].at_us - at) as f64 / 1000.0))
        })
        .collect()
}

/// Message times relative to the first, as the app sees them.
fn times(got: &[Got]) -> Vec<String> {
    let t0 = got.first().map_or(0, |g| g.time);
    got.iter().filter(|g| g.name != "move").map(|g| format!("{}@{}", g.name, g.time.wrapping_sub(t0))).collect()
}

fn click(hold: u32) -> Vec<Step> {
    vec![Left(true), Wait(hold), Left(false)]
}

fn double_click(gap: u32) -> Vec<Step> {
    vec![Left(true), Wait(80), Left(false), Wait(gap.saturating_sub(80)), Left(true), Wait(80), Left(false)]
}

fn drag() -> Vec<Step> {
    let mut s = vec![Left(true)];
    for _ in 0..15 {
        s.extend([Move(8, 2), Wait(8)]);
    }
    s.push(Left(false));
    s
}

fn chord(first: Step, second: Step, gap: u32, step: (i32, i32), steps: usize) -> Vec<Step> {
    let up = |s: Step| match s {
        Left(_) => Left(false),
        Right(_) => Right(false),
        s => s,
    };
    let mut s = vec![first, Wait(gap), second];
    for _ in 0..steps {
        s.extend([Wait(8), Move(step.0, step.1)]);
    }
    s.extend([Wait(60), up(first), Wait(20), up(second)]);
    s
}

fn stats(values: &mut [f64]) -> String {
    values.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = values.len();
    if n == 0 {
        return "none".into();
    }
    let mean = values.iter().sum::<f64>() / n as f64;
    format!("n={n} min {:.1} median {:.1} mean {:.1} p90 {:.1} max {:.1} ms", values[0], values[n / 2], mean, values[n * 9 / 10], values[n - 1])
}

#[test]
#[ignore]
fn end_to_end() {
    assert!(
        std::env::var_os("STACKFAN_SANDBOX").is_some(),
        "this test moves the pointer and clicks: run it in Windows Sandbox with STACKFAN_SANDBOX=1"
    );
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // Plain one-to-one pointer steps, for this session only (not saved).
        let mut accel = [0i32; 3];
        SystemParametersInfoW(SPI_SETMOUSE, 0, accel.as_mut_ptr().cast(), 0);
        SystemParametersInfoW(SPI_SETMOUSESPEED, 0, 10 as _, 0);
    }
    check_absolute_coordinates();

    let log = std::env::temp_dir().join("stackfan-chord-target.log");
    let exe = std::env::current_exe().unwrap();
    let mut child = std::process::Command::new(exe)
        .args(["chord_fixture::target_window", "--exact", "--ignored", "--nocapture"])
        .env(TARGET_ENV, &log)
        .spawn()
        .unwrap();
    let class = wide(TARGET_CLASS);
    let started = Instant::now();
    let target = loop {
        let h = unsafe { FindWindowW(class.as_ptr(), null()) };
        if !h.is_null() {
            break h;
        }
        assert!(started.elapsed() < Duration::from_secs(15), "the target window never showed");
        std::thread::sleep(Duration::from_millis(50));
    };
    let edit_class = wide("EDIT");
    let edit = unsafe { FindWindowExW(target, null_mut(), edit_class.as_ptr(), null()) };
    let control = unsafe {
        let hinst = GetModuleHandleW(null());
        let class = crate::win::register_class(hinst, "StackFanChordControl", Some(control_proc), null_mut());
        CreateWindowExW(0, class.as_ptr(), null(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), hinst, null())
    };
    crate::hooks::start(control);
    wait(500);
    let rig = Rig { log: log.clone(), target };
    let mut failures = vec![];
    let mut check = |ok: bool, what: String| {
        println!("{} {what}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            failures.push(what);
        }
    };

    println!("\n== Replay fidelity: before (passed through) vs after (held, then replayed)");
    let cases: Vec<(&str, (i32, i32), Vec<Step>)> = vec![
        ("click, 90 ms", (200, 150), click(90)),
        ("quick click, 25 ms", (220, 150), click(25)),
        ("double-click", (240, 150), double_click(200)),
        ("slow double-click, 430 ms apart", (260, 150), double_click(430)),
        ("drag", (200, 180), drag()),
        ("right click", (300, 150), vec![Right(true), Wait(100), Right(false)]),
        ("press, wobble, release", (320, 150), vec![Left(true), Move(1, 0), Wait(8), Move(1, 1), Wait(8), Left(false)]),
    ];
    for (name, at, steps) in &cases {
        let before = rig.play(*at, steps, 0);
        let after = rig.play(*at, steps, SIMULATED);
        let same = buttons(&before.got) == buttons(&after.got) && follows(&shape(&after.got), &shape(&before.got));
        let merged = shape(&before.got).len() - shape(&after.got).len().min(shape(&before.got).len());
        check(same, format!("{name}: same messages ({}), {merged} held moves merged", buttons(&after.got).join(", ")));
        if !same {
            println!("     before: {:?}\n     after:  {:?}", shape(&before.got), shape(&after.got));
        }
        check(times(&before.got).len() == times(&after.got).len(), format!("{name}: times before {:?} after {:?}", times(&before.got), times(&after.got)));
        println!("     delays before {:?}\n     delays after  {:?}", delays(&before), delays(&after));
    }

    println!("\n== Edit box: text selection, word double-click, right-click menu");
    let sel = || {
        let r = unsafe { SendMessageW(edit, EM_GETSEL, 0, 0) } as u32;
        (r & 0xFFFF, r >> 16)
    };
    let mut er = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe { GetWindowRect(edit, &mut er) };
    let mut origin = POINT { x: 0, y: 0 };
    unsafe { ClientToScreen(target, &mut origin) };
    let in_edit = (er.left - origin.x + 12, er.top - origin.y + 14);
    let under = unsafe { WindowFromPoint(POINT { x: er.left + 12, y: er.top + 14 }) };
    println!("     edit at {:?}, window under its point {:?} (edit {:?}), foreground {:?}", (er.left, er.top), under, edit, unsafe { GetForegroundWindow() });
    for (name, steps) in [("select by dragging", drag()), ("select a word by double-clicking", double_click(150))] {
        let mut result = vec![];
        for extra in [0, SIMULATED] {
            unsafe { SendMessageW(edit, EM_SETSEL, 0, 0) };
            rig.play(in_edit, &steps, extra);
            result.push(sel());
        }
        check(result[0] == result[1] && result[0].0 != result[0].1, format!("{name}: selection before {:?} after {:?}", result[0], result[1]));
    }
    let popup_class = wide("#32768");
    for extra in [0, SIMULATED] {
        rig.play(in_edit, &[Right(true), Wait(100), Right(false)], extra);
        let menu = unsafe { FindWindowW(popup_class.as_ptr(), null()) };
        check(!menu.is_null(), format!("right-click menu in the edit box ({})", if extra == 0 { "before" } else { "after" }));
        send_key(VK_ESCAPE);
        wait(300);
    }

    println!("\n== Moving a window by its title bar");
    for extra in [0, SIMULATED] {
        let mut before = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        unsafe { GetWindowRect(target, &mut before) };
        let title = (300, -15);
        let mut steps = vec![Left(true)];
        for _ in 0..20 {
            steps.extend([Move(5, 3), Wait(10)]);
        }
        steps.extend([Wait(100), Left(false)]);
        rig.play(title, &steps, extra);
        let mut after = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        unsafe { GetWindowRect(target, &mut after) };
        let moved = (after.left - before.left, after.top - before.top);
        check(moved == (100, 60), format!("title-bar drag moved the window by {moved:?} ({})", if extra == 0 { "before" } else { "after" }));
        unsafe { SetWindowPos(target, null_mut(), before.left, before.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER) };
        wait(200);
    }

    println!("\n== Chords");
    let chords: Vec<(&str, Vec<Step>, Option<Side>)> = vec![
        ("left then right, swipe left", chord(Left(true), Right(true), 20, (-10, 0), 10), Some(Side::Right)),
        ("right then left, swipe right", chord(Right(true), Left(true), 20, (10, 1), 10), Some(Side::Left)),
        ("both, no swipe", chord(Left(true), Right(true), 15, (1, 1), 4), None),
        ("both, swipe too short", chord(Left(true), Right(true), 15, (-10, 0), 5), None),
        ("both, mostly vertical", chord(Left(true), Right(true), 15, (4, 12), 12), None),
        ("both, long swipe", chord(Left(true), Right(true), 10, (-12, 1), 40), Some(Side::Right)),
    ];
    for (name, steps, want) in &chords {
        let run = rig.play((400, 200), steps, SIMULATED);
        let got: Vec<_> = run.got.iter().map(|g| g.name.clone()).collect();
        let want_switches: Vec<usize> = want.iter().map(|s| *s as usize).collect();
        check(got.is_empty() && run.switches == want_switches, format!("{name}: window got {got:?}, switches {:?}", run.switches));
    }

    println!("\n== Chord interval (CHORD_MS = {CHORD_MS}): second press after...");
    for gap in [5, 15, 30, 40, 45, 48, 52, 55, 60, 70, 90, 120] {
        let run = rig.play((420, 220), &chord(Left(true), Right(true), gap, (-10, 0), 10), SIMULATED);
        let got = buttons(&run.got);
        println!("     {gap:>3} ms: switches {:?}, window got {:?}", run.switches, got);
    }

    println!("\n== Added delay on ordinary clicks (40 each, 90 ms and 25 ms holds)");
    for hold in [90, 25] {
        let mut d = std::collections::BTreeMap::<(bool, String), Vec<f64>>::new();
        for i in 0..40 {
            for extra in [0, SIMULATED] {
                let run = rig.play((200 + (i % 2) * 60, 400), &click(hold), extra);
                for (name, ms) in delays(&run) {
                    d.entry((extra != 0, name)).or_default().push(ms);
                }
            }
        }
        for ((after, name), mut v) in d {
            println!("     {hold} ms hold, {name} {}: {}", if after { "after " } else { "before" }, stats(&mut v));
        }
    }

    unsafe { PostMessageW(target, WM_CLOSE, 0, 0) };
    let _ = child.wait();
    assert!(failures.is_empty(), "{failures:#?}");
}

/// Absolute SendInput coordinates from hooks::normalized land on their pixel.
fn check_absolute_coordinates() {
    let (vx, vy, vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    let mut misses = 0;
    for (x, y) in (0..vw).map(|x| (x, x * vh / vw)) {
        send_mouse(
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            crate::hooks::normalized(x, vw),
            crate::hooks::normalized(y, vh),
            0,
        );
        let mut p = POINT { x: 0, y: 0 };
        unsafe { GetCursorPos(&mut p) };
        if (p.x, p.y) != (vx + x, vy + y) {
            misses += 1;
        }
    }
    println!("absolute coordinates: {misses} of {vw} points missed on a {vw}x{vh} screen");
    assert_eq!(misses, 0);
}

#[test]
fn absolute_coordinates_land_on_their_pixel() {
    for size in [800, 1024, 1366, 1920, 2560, 3440, 3840, 5760, 7680] {
        for p in 0..size {
            let n = crate::hooks::normalized(p, size);
            assert!((0..=65535).contains(&n));
            assert_eq!(n as i64 * size as i64 / 65536, p as i64, "{p} of {size}");
        }
    }
}

/// Presses and moves seen by the probe: (ms, message, x, y).
static PROBE: Mutex<Vec<(f64, u32, i32, i32)>> = Mutex::new(Vec::new());

unsafe extern "system" fn probe_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CallNextHookEx, HC_ACTION, LLMHF_INJECTED, MSLLHOOKSTRUCT};
    if code == HC_ACTION as i32 {
        let info = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        if info.flags & LLMHF_INJECTED == 0 {
            PROBE.lock().unwrap().push((now_us() as f64 / 1000.0, wparam as u32, info.pt.x, info.pt.y));
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}

/// Measures your own mouse, to tune chord.rs: how far apart your two presses
/// land when you press both buttons at once, how long your ordinary clicks
/// last, and how far your swipes travel. It only watches (nothing is held or
/// swallowed) and saves nothing. Press both buttons and swipe a few dozen
/// times, and click normally, for STACKFAN_PROBE_SECS seconds (default 60):
/// `cargo test --release chord_fixture::probe -- --ignored --nocapture`
#[test]
#[ignore]
fn probe() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowsHookExW, UnhookWindowsHookEx, WH_MOUSE_LL};
    let secs: u64 = std::env::var("STACKFAN_PROBE_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(60);
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(probe_proc), GetModuleHandleW(null()), 0) };
    assert!(!hook.is_null());
    println!("watching the mouse for {secs} s: press both buttons and swipe, and click normally");
    let until = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < until {
        pump();
        std::thread::sleep(Duration::from_millis(5));
    }
    unsafe { UnhookWindowsHookEx(hook) };
    let events = PROBE.lock().unwrap().clone();
    let (mut gaps, mut clicks, mut swipes) = (vec![], vec![], vec![]);
    // Each button's last press, and the pair's start when both are down.
    let (mut left, mut right): (Option<(f64, i32, i32)>, Option<(f64, i32, i32)>) = (None, None);
    let mut pair: Option<(i32, i32)> = None;
    let mut last = (0, 0);
    for &(t, msg, x, y) in &events {
        match msg {
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
                let other = if msg == WM_LBUTTONDOWN { right } else { left };
                if let Some((t0, ..)) = other {
                    gaps.push(t - t0);
                    pair = Some((x, y));
                }
                let slot = if msg == WM_LBUTTONDOWN { &mut left } else { &mut right };
                *slot = Some((t, x, y));
            }
            WM_LBUTTONUP | WM_RBUTTONUP => {
                let (slot, other) = if msg == WM_LBUTTONUP { (&mut left, right) } else { (&mut right, left) };
                if let Some((t0, ..)) = slot.take()
                    && other.is_none()
                    && pair.is_none()
                {
                    clicks.push(t - t0);
                }
                if let Some(start) = pair.take() {
                    swipes.push((last.0 - start.0, last.1 - start.1));
                }
            }
            WM_MOUSEMOVE => last = (x, y),
            _ => {}
        }
    }
    println!("both buttons: second press after (ms): {}", stats(&mut gaps.clone()));
    for limit in [40.0, 50.0, 60.0, 90.0, 120.0] {
        let inside = gaps.iter().filter(|&&g| g <= limit).count();
        println!("  within {limit:>3} ms: {inside} of {}", gaps.len());
    }
    println!("ordinary clicks, down to up (ms): {}", stats(&mut clicks));
    for (dx, dy) in swipes {
        println!("  swipe travel {dx:>5}, {dy:>5} px");
    }
}
