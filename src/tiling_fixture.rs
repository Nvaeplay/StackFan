//! Acceptance tests for tiling with real windows on a hidden desktop.
//!
//! Each test makes its own Win32 desktop (never shown, never switched to)
//! and its own ordinary top-level windows on it, then drives tiling through
//! the same entry points Windows does: the WinEvent handler for move/size
//! start and end, the drag timer's tick, and the host window's command
//! message that the input hooks post. The pointer, clock and Shift key are
//! simulated; the windows are moved as Windows' move loop moves them. Nothing
//! on the user's desktop is touched.

use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::StationsAndDesktops::{CloseDesktop, CreateDesktopW, SetThreadDesktop};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, EVENT_OBJECT_DESTROY, EVENT_OBJECT_LOCATIONCHANGE,
    EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART, GetPropW, GetWindowRect, IsZoomed, MINMAXINFO, SW_MAXIMIZE,
    SW_RESTORE, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetPropW, SetWindowPos, ShowWindow, WM_GETMINMAXINFO,
    WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use crate::geom::Rect;
use crate::tiling::{self, Cmd, Ev};
use crate::tiling_drag::{CENTER_DWELL_MS, EDGE_DWELL_MS};
use crate::tiling_overlay::{self as overlay, StripAction};
use crate::win::{self, wide};

/// Tiling shares a little state with the input-hook thread (process-wide),
/// so fixtures run one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

const MIN_W: &str = "StackFanTest_MinW";
const MIN_H: &str = "StackFanTest_MinH";
/// A minimum the window enforces without reporting it in WM_GETMINMAXINFO
/// (some apps clamp in WM_WINDOWPOSCHANGING instead).
const HIDDEN_W: &str = "StackFanTest_HiddenMinW";
const HIDDEN_H: &str = "StackFanTest_HiddenMinH";

unsafe extern "system" fn test_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == windows_sys::Win32::UI::WindowsAndMessaging::WM_WINDOWPOSCHANGING {
        let (w, h) = unsafe { (GetPropW(hwnd, wide(HIDDEN_W).as_ptr()) as i32, GetPropW(hwnd, wide(HIDDEN_H).as_ptr()) as i32) };
        let wp = unsafe { &mut *(lparam as *mut windows_sys::Win32::UI::WindowsAndMessaging::WINDOWPOS) };
        if wp.flags & windows_sys::Win32::UI::WindowsAndMessaging::SWP_NOSIZE == 0 {
            wp.cx = wp.cx.max(w);
            wp.cy = wp.cy.max(h);
        }
        return 0;
    }
    if msg == WM_GETMINMAXINFO {
        let (w, h) = unsafe { (GetPropW(hwnd, wide(MIN_W).as_ptr()) as i32, GetPropW(hwnd, wide(MIN_H).as_ptr()) as i32) };
        let mmi = unsafe { &mut *(lparam as *mut MINMAXINFO) };
        if w > 0 {
            mmi.ptMinTrackSize.x = w;
        }
        if h > 0 {
            mmi.ptMinTrackSize.y = h;
        }
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Runs `f` on a new thread attached to a new hidden desktop, with tiling
/// set up there in test mode.
fn on_hidden_desktop(name: &str, f: impl FnOnce(&mut Fx) + Send + 'static) {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let name = format!("StackFanTilingTest-{}-{name}", std::process::id());
    let result = std::thread::spawn(move || unsafe {
        let desk = CreateDesktopW(wide(&name).as_ptr(), null(), null(), 0, 0x10000000 /* GENERIC_ALL */, null());
        assert!(!desk.is_null(), "couldn't make a hidden desktop");
        assert!(SetThreadDesktop(desk) != 0, "couldn't attach to the hidden desktop");
        let hinst = GetModuleHandleW(null());
        win::register_class(hinst, "StackFanTilingTestWindow", Some(test_proc), null_mut());
        tiling::set_test_mode();
        tiling::init(hinst);
        let mut fx = Fx { windows: Vec::new(), now: 10_000, work: primary_work_area(), desk: name.clone() };
        f(&mut fx);
        tiling::reset_here();
        for w in fx.windows.drain(..) {
            DestroyWindow(w as HWND);
        }
        CloseDesktop(desk);
    })
    .join();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

fn primary_work_area() -> Rect {
    unsafe {
        let m = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(m, &mut mi);
        Rect::from(mi.rcWork)
    }
}

struct Fx {
    windows: Vec<isize>,
    now: u32,
    work: Rect,
    /// The hidden desktop's name, for windows of other processes.
    desk: String,
}

fn frame(h: isize) -> Rect {
    win::frame_bounds(h as HWND).expect("window frame")
}

fn r(left: i32, top: i32, w: i32, h: i32) -> Rect {
    Rect { left, top, right: left + w, bottom: top + h }
}

fn centre(r: Rect) -> (i32, i32) {
    ((r.left + r.right) / 2, (r.top + r.bottom) / 2)
}

impl Fx {
    /// An ordinary resizable top-level window whose visible frame is `at`
    /// (relative to the work area's top-left).
    fn window(&mut self, title: &str, at: Rect) -> isize {
        let at = at.offset(self.work.left, self.work.top);
        let h = unsafe {
            CreateWindowExW(
                0,
                wide("StackFanTilingTestWindow").as_ptr(),
                wide(title).as_ptr(),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                at.left,
                at.top,
                at.width(),
                at.height(),
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            )
        } as isize;
        assert!(h != 0);
        crate::stack::put(h as HWND, crate::stack::Place { frame: at, maximized: false });
        self.windows.push(h);
        h
    }

    /// A minimum window size (whole window, as WM_GETMINMAXINFO has it) the window reports.
    fn set_min(&self, h: isize, w: i32, hh: i32) {
        unsafe {
            SetPropW(h as HWND, wide(MIN_W).as_ptr(), w as isize as _);
            SetPropW(h as HWND, wide(MIN_H).as_ptr(), hh as isize as _);
        }
    }

    /// A minimum window size the window enforces but doesn't report.
    fn set_hidden_min(&self, h: isize, w: i32, hh: i32) {
        unsafe {
            SetPropW(h as HWND, wide(HIDDEN_W).as_ptr(), w as isize as _);
            SetPropW(h as HWND, wide(HIDDEN_H).as_ptr(), hh as isize as _);
        }
    }

    fn tick(&mut self, pt: (i32, i32), ms: u32) {
        self.now += ms;
        tiling::sim_pointer(pt, self.now);
        tiling::push(Ev::Tick);
    }

    /// Starts a title-bar drag of `h`, grabbed `grab` px right of its frame's
    /// left edge, in its title bar.
    fn grab(&mut self, h: isize) -> Drag {
        let f = frame(h);
        let grab = (f.width() / 2, 12);
        let pt = (f.left + grab.0, f.top + grab.1);
        tiling::sim_pointer(pt, self.now);
        tiling::sim_move_loop(h);
        tiling::on_win_event(EVENT_SYSTEM_MOVESIZESTART, h);
        Drag { h, grab, pt }
    }

    /// Moves the pointer (and, like Windows' move loop, the window) to `to`
    /// in 16 ms steps of at most 40 px.
    fn move_to(&mut self, d: &mut Drag, to: (i32, i32)) {
        let steps = ((to.0 - d.pt.0).abs().max((to.1 - d.pt.1).abs()) / 40).max(1);
        let from = d.pt;
        for i in 1..=steps {
            let p = (from.0 + (to.0 - from.0) * i / steps, from.1 + (to.1 - from.1) * i / steps);
            let f = frame(d.h);
            crate::stack::put(d.h as HWND, crate::stack::Place { frame: f.offset(p.0 - d.grab.0 - f.left, p.1 - d.grab.1 - f.top), maximized: false });
            d.pt = p;
            self.tick(p, 16);
        }
    }

    /// Like `move_to`, but with outline dragging ("Show window contents
    /// while dragging" off): only the pointer (and Windows' outline) moves;
    /// the window stays where it was until the release.
    fn outline_to(&mut self, d: &mut Drag, to: (i32, i32)) {
        let steps = ((to.0 - d.pt.0).abs().max((to.1 - d.pt.1).abs()) / 40).max(1);
        let from = d.pt;
        for i in 1..=steps {
            let p = (from.0 + (to.0 - from.0) * i / steps, from.1 + (to.1 - from.1) * i / steps);
            d.pt = p;
            self.tick(p, 16);
        }
    }

    /// The release of an outline drag: Windows moves the window to where the
    /// outline was, then ends the loop.
    fn outline_release(&mut self, d: Drag, start: Rect) {
        let to = start.offset(d.pt.0 - d.grab.0 - start.left, d.pt.1 - d.grab.1 - start.top);
        crate::stack::put(d.h as HWND, crate::stack::Place { frame: to, maximized: false });
        self.release(d);
    }

    fn rest(&mut self, d: &Drag, ms: u32) {
        for _ in 0..ms.div_ceil(16) {
            self.tick(d.pt, 16);
        }
    }

    fn move_to_and_release(&mut self, mut d: Drag, to: (i32, i32)) {
        self.move_to(&mut d, to);
        self.release(d);
    }

    fn release(&mut self, d: Drag) {
        tiling::sim_pointer(d.pt, self.now);
        tiling::sim_move_loop(0);
        tiling::on_win_event(EVENT_SYSTEM_MOVESIZEEND, d.h);
    }

    /// Esc during the drag: Windows puts the window back, then ends the loop.
    fn escape(&mut self, d: Drag, start: Rect) {
        tiling::note_escape();
        crate::stack::put(d.h as HWND, crate::stack::Place { frame: start, maximized: false });
        tiling::sim_move_loop(0);
        tiling::on_win_event(EVENT_SYSTEM_MOVESIZEEND, d.h);
    }

    /// What the input hooks post, sent to the tiling host the same way.
    fn command(&mut self, cmd: Cmd, pt: (i32, i32)) {
        tiling::sim_pointer(pt, self.now);
        unsafe { SendMessageW(tiling::host_here(), tiling::WM_TILING_CMD, cmd as usize, tiling::pack(pt.0, pt.1)) };
    }

    /// Drags `h` onto `target`'s `side` edge, pauses, and releases.
    fn dock(&mut self, h: isize, target: isize, side: char) {
        let t = frame(target);
        let (cx, cy) = centre(t);
        let pt = match side {
            'L' => (t.left + t.width() / 10, cy),
            'R' => (t.right - t.width() / 10, cy),
            'T' => (cx, t.top + t.height() / 10 + 26),
            _ => (cx, t.bottom - t.height() / 10),
        };
        let mut d = self.grab(h);
        self.move_to(&mut d, pt);
        self.rest(&d, EDGE_DWELL_MS + 50);
        self.release(d);
    }
}

struct Drag {
    h: isize,
    grab: (i32, i32),
    pt: (i32, i32),
}

/// Rects tile `area`: no overlaps, gaps of exactly `gap` where cells meet.
fn assert_side_by_side(a: Rect, b: Rect, gap: i32) {
    assert_eq!(a.right + gap, b.left, "{a:?} | {b:?}");
    assert_eq!((a.top, a.bottom), (b.top, b.bottom), "{a:?} | {b:?}");
}

fn assert_stacked(a: Rect, b: Rect, gap: i32) {
    assert_eq!(a.bottom + gap, b.top, "{a:?} over {b:?}");
    assert_eq!((a.left, a.right), (b.left, b.right), "{a:?} over {b:?}");
}

fn gap() -> i32 {
    crate::settings::get().tiling_gap
}

#[test]
fn pausing_on_an_edge_opens_the_space_before_release_and_release_commits_it() {
    on_hidden_desktop("edge", |fx| {
        let a = fx.window("Arke - A", r(100, 100, 900, 600));
        let b = fx.window("Explorer - B", r(300, 760, 500, 300));
        let a_before = frame(a);

        let mut d = fx.grab(b);
        let t = frame(a);
        let pt = (t.right - 60, centre(t).1);
        fx.move_to(&mut d, pt);
        // Just arriving changes nothing.
        assert_eq!(frame(a), a_before);
        assert!(overlay::highlight_rect().is_none());
        fx.rest(&d, EDGE_DWELL_MS + 40);
        // Before the release: A already made way, and the highlight shows B's slot.
        let a_live = frame(a);
        let hl = overlay::highlight_rect().expect("highlight shows the slot");
        assert_eq!(a_live.left, a_before.left);
        assert!(a_live.right < a_before.right - 300, "A made way: {a_live:?}");
        assert_side_by_side(a_live, hl, gap());
        assert_eq!(hl.right, a_before.right);
        fx.release(d);

        // After: exactly the predicted slots, filling A's old frame.
        assert!(overlay::highlight_rect().is_none());
        assert_eq!(frame(a), a_live);
        assert_eq!(frame(b), hl);
        let slots = tiling::arrangement_slots();
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0].iter().map(|s| s.0).collect::<Vec<_>>(), vec![a, b]);
        assert!(tiling::arranged_at(centre(frame(b)).0, centre(frame(b)).1), "the hooks see B as arranged");
    });
}

#[test]
fn passing_over_a_window_without_pausing_is_an_ordinary_drag() {
    on_hidden_desktop("pass", |fx| {
        let a = fx.window("A", r(100, 100, 900, 600));
        let b = fx.window("B", r(300, 760, 500, 300));
        let a_before = frame(a);
        let mut d = fx.grab(b);
        let t = frame(a);
        fx.move_to(&mut d, (t.right - 60, centre(t).1));
        fx.move_to(&mut d, (t.right + 400, t.top + 40));
        fx.release(d);
        assert_eq!(frame(a), a_before);
        assert!(tiling::arrangement_slots().is_empty());
    });
}

#[test]
fn moving_on_or_pressing_escape_puts_everything_back() {
    on_hidden_desktop("cancel", |fx| {
        let a = fx.window("A", r(100, 100, 900, 600));
        let b = fx.window("B", r(300, 760, 500, 300));
        let (a_before, b_before) = (frame(a), frame(b));
        let t = frame(a);

        // Arm, then leave the target: A comes back before any release.
        let mut d = fx.grab(b);
        fx.move_to(&mut d, (t.right - 60, centre(t).1));
        fx.rest(&d, EDGE_DWELL_MS + 40);
        assert_ne!(frame(a), a_before);
        fx.move_to(&mut d, (t.right + 300, t.bottom + 100));
        fx.tick(d.pt, 16);
        assert_eq!(frame(a), a_before);
        assert!(overlay::highlight_rect().is_none());
        fx.release(d);
        assert!(tiling::arrangement_slots().is_empty());

        // Arm, then Esc.
        crate::stack::put(b as HWND, crate::stack::Place { frame: b_before, maximized: false });
        let mut d = fx.grab(b);
        fx.move_to(&mut d, (t.left + 60, centre(t).1));
        fx.rest(&d, EDGE_DWELL_MS + 40);
        assert_ne!(frame(a), a_before);
        fx.escape(d, b_before);
        assert_eq!(frame(a), a_before);
        assert_eq!(frame(b), b_before);
        assert!(tiling::arrangement_slots().is_empty());
        assert!(!tiling::is_dragging_here());
    });
}

#[test]
fn shift_leaves_the_drag_to_fancyzones() {
    on_hidden_desktop("shift", |fx| {
        let a = fx.window("A", r(100, 100, 900, 600));
        let b = fx.window("B", r(300, 760, 500, 300));
        let a_before = frame(a);
        let t = frame(a);
        tiling::sim_shift(true);
        let mut d = fx.grab(b);
        fx.move_to(&mut d, (t.right - 60, centre(t).1));
        fx.rest(&d, EDGE_DWELL_MS * 3);
        assert_eq!(frame(a), a_before);
        fx.release(d);
        tiling::sim_shift(false);
        assert!(tiling::arrangement_slots().is_empty());
    });
}

#[test]
fn split_again_step_in_and_out_restores_exactly() {
    on_hidden_desktop("nested", |fx| {
        let a = fx.window("A", r(60, 60, 1200, 700));
        let b = fx.window("B", r(200, 780, 400, 260));
        let c = fx.window("C", r(700, 780, 400, 260));
        fx.dock(b, a, 'R');
        fx.dock(c, b, 'B');
        let (fa, fb, fc) = (frame(a), frame(b), frame(c));
        // A | (B over C)
        assert_eq!(fa.right + gap(), fb.left);
        assert_stacked(fb, fc, gap());
        assert_eq!((fa.top, fa.bottom), (fb.top, fc.bottom));

        // Alt+wheel up over B: B over C fill the arrangement, B still above C.
        fx.command(Cmd::StepIn, centre(fb));
        let (ib, ic) = (frame(b), frame(c));
        assert_stacked(ib, ic, gap());
        assert_eq!((ib.left, ib.right), (fa.left, fb.right), "B and C span the whole arrangement");
        assert!(tiling::framed_here(b).is_some());
        // A wasn't moved; it's behind.
        assert_eq!(frame(a), fa);

        // Alt+wheel down: exactly A | (B over C) again.
        fx.command(Cmd::StepOut, centre(ib));
        assert_eq!((frame(a), frame(b), frame(c)), (fa, fb, fc));
        assert!(tiling::framed_here(b).is_none());

        // Reversing straight away (in, out, in, out) still lands exactly.
        fx.command(Cmd::StepIn, centre(fb));
        fx.command(Cmd::StepOut, centre(frame(b)));
        fx.command(Cmd::StepIn, centre(fb));
        fx.command(Cmd::StepOut, centre(frame(b)));
        assert_eq!((frame(a), frame(b), frame(c)), (fa, fb, fc));

        // Past the top, Alt+wheel down opens the overview; a stale pick is ignored.
        fx.command(Cmd::StepOut, centre(fa));
        if tiling::view_is_open_here() {
            tiling::push(Ev::ViewPick(0x7fff_0000));
            assert!(!tiling::view_is_open_here());
        }
        assert_eq!((frame(a), frame(b), frame(c)), (fa, fb, fc));
    });
}

#[test]
fn pulling_a_docked_window_out_floats_it_and_the_rest_close_up() {
    on_hidden_desktop("pull", |fx| {
        let a = fx.window("A", r(60, 60, 1200, 700));
        let b = fx.window("B", r(200, 780, 400, 260));
        let c = fx.window("C", r(700, 780, 450, 280));
        let own_c = frame(c);
        fx.dock(b, a, 'R');
        let (fa2, fb2) = (frame(a), frame(b));
        fx.dock(c, b, 'B');
        // Drag C away, release over nothing.
        let mut d = fx.grab(c);
        let to = (fx.work.left + 1500.min(fx.work.width() - 300), fx.work.top + 900.min(fx.work.height() - 60));
        fx.move_to(&mut d, to);
        // The gap closed while still dragging.
        assert_eq!((frame(a), frame(b)), (fa2, fb2));
        fx.release(d);
        let fc = frame(c);
        assert_eq!((fc.width(), fc.height()), (own_c.width(), own_c.height()), "C floats at its own size");
        assert_eq!(tiling::arrangement_slots()[0].len(), 2);

        // Esc while pulling out puts C back in its slot.
        fx.dock(c, b, 'B');
        let (fb3, fc3) = (frame(b), frame(c));
        let mut d = fx.grab(c);
        fx.move_to(&mut d, to);
        fx.escape(d, fc3);
        assert_eq!((frame(b), frame(c)), (fb3, fc3));
        assert_eq!(tiling::arrangement_slots()[0].len(), 3);
    });
}

#[test]
fn a_deliberate_pause_on_the_middle_makes_tabs_that_select_and_tear_off() {
    on_hidden_desktop("tabs", |fx| {
        let a = fx.window("A", r(100, 100, 900, 600));
        let b = fx.window("B", r(300, 760, 500, 300));
        let a_before = frame(a);
        let mut d = fx.grab(b);
        fx.move_to(&mut d, centre(a_before));
        // An edge-length pause isn't enough in the middle.
        fx.rest(&d, EDGE_DWELL_MS + 40);
        assert!(overlay::highlight_rect().is_none());
        fx.rest(&d, CENTER_DWELL_MS);
        assert!(overlay::highlight_rect().is_some());
        fx.release(d);
        let (fa, fb) = (frame(a), frame(b));
        assert_eq!(fa, fb, "tabs share a slot");
        assert_eq!(fa.top, a_before.top + overlay::strip_height(unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(a as HWND) }), "below the tab strip");
        assert_eq!(overlay::strips().len(), 1);

        // Click tab A, then tear tab B off.
        overlay::push_action(StripAction::Select(a));
        tiling::pump();
        overlay::push_action(StripAction::TearOff(b, (fa.left + 400, fa.bottom + 100)));
        tiling::pump();
        assert!(tiling::arrangement_slots().is_empty(), "a group of one is no group");
        assert!(overlay::strips().is_empty());
        assert_ne!(frame(b), fb);
    });
}

/// The window's invisible borders: whole window less visible frame (w, h).
fn borders(h: isize) -> (i32, i32) {
    let wr = win::window_rect(h as HWND).unwrap();
    let f = frame(h);
    (wr.width() - f.width(), wr.height() - f.height())
}

/// Drags `h` onto `target`'s `side` edge and pauses there, without releasing.
fn dwell_on(fx: &mut Fx, h: isize, target: isize, side: char) -> Drag {
    let t = frame(target);
    let (cx, cy) = centre(t);
    let pt = match side {
        'L' => (t.left + t.width() / 10, cy),
        'R' => (t.right - t.width() / 10, cy),
        'T' => (cx, t.top + t.height() / 10 + 26),
        'B' => (cx, t.bottom - t.height() / 10),
        _ => (cx, cy),
    };
    let mut d = fx.grab(h);
    fx.move_to(&mut d, pt);
    fx.rest(&d, if side == 'C' { CENTER_DWELL_MS + 50 } else { EDGE_DWELL_MS + 50 });
    d
}

/// Like `dwell_on` for a window that starts over `target`: off it first
/// (past its bottom-right corner), then back onto it on purpose.
fn dwell_from_outside(fx: &mut Fx, h: isize, target: isize, side: char) -> Drag {
    let t = frame(target);
    let (cx, cy) = centre(t);
    let pt = match side {
        'L' => (t.left + t.width() / 10, cy),
        'R' => (t.right - t.width() / 10, cy),
        'T' => (cx, t.top + t.height() / 10 + 26),
        'B' => (cx, t.bottom - t.height() / 10),
        _ => (cx, cy),
    };
    let mut d = fx.grab(h);
    fx.move_to(&mut d, (t.right + 40, t.bottom + 40));
    fx.move_to(&mut d, pt);
    fx.rest(&d, if side == 'C' { CENTER_DWELL_MS + 50 } else { EDGE_DWELL_MS + 50 });
    d
}

/// Pulls a docked window well clear of everything and drops it there.
fn pull_away(fx: &mut Fx, h: isize) {
    let mut d = fx.grab(h);
    let to = (fx.work.right - 200, fx.work.bottom - 60);
    fx.move_to(&mut d, to);
    fx.release(d);
}

#[test]
fn a_refusal_on_one_axis_teaches_only_that_axis() {
    // Width refused (side by side), then top/bottom with the same windows.
    on_hidden_desktop("axis-w", |fx| {
        let a = fx.window("A", r(100, 100, 900, 600));
        let b = fx.window("B", r(300, 760, 500, 300));
        fx.set_hidden_min(a, 800, 0);
        let d = dwell_on(fx, b, a, 'R');
        // A refused the first slot; the pair grows to fit what it learned.
        assert!(overlay::highlight_rect().is_some(), "offered after learning");
        assert!(overlay::area_rect().is_some(), "the growth is outlined");
        let promised = overlay::highlight_rect().unwrap();
        fx.release(d);
        assert_eq!(frame(b), promised, "release gives exactly the slot shown");
        assert!(frame(a).width() >= 786 - 1, "A keeps its width: {:?}", frame(a));
        let (_, learned_h) = tiling::min_of_here(a);
        assert_eq!(learned_h, 140, "the refused width taught nothing about height");
        // Now one above the other, same windows: fits in A's height.
        pull_away(fx, b);
        assert!(tiling::arrangement_slots().is_empty());
        let fa = frame(a);
        fx.dock(b, a, 'B');
        assert_stacked(frame(a), frame(b), gap());
        assert_eq!((frame(a).top, frame(b).bottom), (fa.top, fa.bottom), "no growth needed");
    });
    // And the converse: height refused, then side by side.
    on_hidden_desktop("axis-h", |fx| {
        let a = fx.window("A", r(100, 100, 900, 600));
        let b = fx.window("B", r(300, 760, 500, 300));
        fx.set_hidden_min(a, 0, 500);
        let d = dwell_on(fx, b, a, 'B');
        assert!(overlay::highlight_rect().is_some());
        fx.release(d);
        assert_stacked(frame(a), frame(b), gap());
        let (learned_w, _) = tiling::min_of_here(a);
        assert_eq!(learned_w, 220, "the refused height taught nothing about width");
        pull_away(fx, b);
        let fa = frame(a);
        fx.dock(b, a, 'R');
        assert_side_by_side(frame(a), frame(b), gap());
        assert_eq!((frame(a).left, frame(b).right), (fa.left, fa.right), "no growth needed");
    });
}

#[test]
fn the_dragged_windows_minimum_is_known_before_the_highlight() {
    // The reviewer's case: a 1200x700 target, minimums 500 + 800 (windows).
    on_hidden_desktop("dragged-min", |fx| {
        let a = fx.window("A", r(100, 100, 1200, 700));
        let b = fx.window("B", r(300, 900, 900, 300));
        fx.set_min(a, 500, 200);
        fx.set_min(b, 800, 200);
        let (ba, bb) = (borders(a), borders(b));
        let a_before = frame(a);
        let d = dwell_on(fx, b, a, 'R');
        let hl = overlay::highlight_rect().expect("offered");
        assert!(hl.width() >= 800 - bb.0, "the slot fits B's own minimum: {hl:?}");
        let a_live = frame(a);
        assert!(a_live.width() >= 500 - ba.0);
        assert_side_by_side(a_live, hl, gap());
        assert!(overlay::area_rect().is_some(), "grown past A's frame, outlined");
        fx.release(d);
        assert_eq!((frame(a), frame(b)), (a_live, hl), "exactly as previewed, no rollback");
        assert_eq!(frame(a).left, a_before.left, "grown toward the docking side only");
        assert!(tiling::last_feedback_here().is_none());
    });
    // A 900x600 target on a big work area, minimums 500 + 700: grows, previews, Esc restores exactly.
    on_hidden_desktop("grow-esc", |fx| {
        let a = fx.window("A", r(100, 100, 900, 600));
        let b = fx.window("B", r(300, 760, 800, 300));
        fx.set_min(a, 500, 200);
        fx.set_min(b, 700, 200);
        let (a_before, b_before) = (frame(a), frame(b));
        let d = dwell_on(fx, b, a, 'R');
        let area = overlay::area_rect().expect("growth outlined");
        assert!(area.width() > a_before.width() && area.left <= a_before.left);
        assert!(area.right <= fx.work.right && area.bottom <= fx.work.bottom, "inside the work area");
        fx.escape(d, b_before);
        assert_eq!((frame(a), frame(b)), (a_before, b_before));
        assert!(overlay::area_rect().is_none() && overlay::highlight_rect().is_none());
        assert!(tiling::arrangement_slots().is_empty());
    });
}

#[test]
fn a_minimum_that_changes_after_the_preview_rolls_back_and_says_so() {
    on_hidden_desktop("changed-min", |fx| {
        let a = fx.window("A", r(100, 100, 900, 600));
        let b = fx.window("B", r(300, 760, 500, 300));
        let a_before = frame(a);
        let d = dwell_on(fx, b, a, 'R');
        assert!(overlay::highlight_rect().is_some());
        // B becomes unable to shrink to its slot after the preview (an app
        // changing its own minimum, say on a DPI change).
        fx.set_hidden_min(b, fx.work.width() / 2, 0);
        let dropped = frame(b);
        fx.release(d);
        assert_eq!(frame(a), a_before, "A back exactly");
        // B stays where it was dropped (now at least as big as its new minimum),
        // not lost or snapped back to where the drag started.
        let fb = frame(b);
        assert_eq!((fb.left, fb.top), (dropped.left, dropped.top), "{fb:?} vs {dropped:?}");
        assert!(tiling::arrangement_slots().is_empty());
        assert!(tiling::last_feedback_here().is_some_and(|f| f.starts_with("Couldn't dock")));
    });
}

#[test]
fn when_neither_side_fits_it_says_so_in_red_and_offers_tabs() {
    on_hidden_desktop("neither", |fx| {
        let (mw, mh) = (fx.work.width() * 6 / 10, fx.work.height() * 6 / 10);
        let a = fx.window("A", r(20, 20, mw + 40, mh + 40));
        let b = fx.window("B", r(60, 60, mw + 20, mh + 20));
        fx.set_min(a, mw, mh);
        fx.set_min(b, mw, mh);
        let (a_before, b_before) = (frame(a), frame(b));
        // B starts over A: off A first, then back onto its edge on purpose.
        let t = frame(a);
        let mut d = fx.grab(b);
        fx.move_to(&mut d, (t.right + 40, t.bottom + 40));
        fx.move_to(&mut d, (t.right - t.width() / 10, centre(t).1));
        fx.rest(&d, EDGE_DWELL_MS + 50);
        assert_eq!(overlay::mark(), Some(overlay::Mark::Refused), "red, not a false blue slot");
        assert_eq!(frame(a), a_before, "nothing made way");
        assert_eq!(tiling::last_feedback_here(), Some("Too small side by side: pause in the middle for tabs"));
        fx.release(d);
        assert_eq!(tiling::last_feedback_here(), Some("Not docked: too small there"));
        assert!(tiling::arrangement_slots().is_empty());
        assert_eq!(frame(a), a_before);
        // Esc on a refused target is quiet.
        crate::stack::put(b as HWND, crate::stack::Place { frame: b_before, maximized: false });
        let d = dwell_from_outside(fx, b, a, 'B');
        assert_eq!(tiling::last_feedback_here(), Some("Too small one above the other: pause in the middle for tabs"));
        fx.escape(d, b_before);
        assert!(tiling::last_feedback_here().is_none());
        assert!(overlay::highlight_rect().is_none());
        // Tabs do fit.
        let d = dwell_from_outside(fx, b, a, 'C');
        assert_eq!(overlay::mark(), Some(overlay::Mark::Slot));
        fx.release(d);
        assert_eq!(frame(a), frame(b));
    });
}

#[test]
fn when_only_one_axis_fits_it_points_to_it() {
    on_hidden_desktop("one-axis", |fx| {
        let (mw, mh) = (fx.work.width() * 3 / 10, fx.work.height() * 6 / 10);
        let a = fx.window("A", r(20, 20, mw + 40, mh + 40));
        let b = fx.window("B", r(fx.work.width() / 2, 60, mw + 20, mh + 20));
        fx.set_min(a, mw, mh);
        fx.set_min(b, mw, mh);
        let d = dwell_on(fx, b, a, 'B');
        assert_eq!(overlay::mark(), Some(overlay::Mark::Refused));
        assert_eq!(tiling::last_feedback_here(), Some("Too small one above the other: try a left or right edge"));
        fx.move_to_and_release(d, (fx.work.right - 100, fx.work.bottom - 40));
        // Side by side works, growing the pair as needed.
        fx.dock(b, a, 'R');
        assert_side_by_side(frame(a), frame(b), gap());
        assert!(frame(b).width() >= mw - borders(b).0);
    });
}

#[test]
fn dragging_a_docked_border_moves_the_seam_live() {
    on_hidden_desktop("seam", |fx| {
        let a = fx.window("A", r(100, 100, 1000, 600));
        let b = fx.window("B", r(300, 760, 500, 300));
        fx.dock(b, a, 'R');
        let (fa, fb) = (frame(a), frame(b));
        // A native resize from A's right border: Windows grows A, B follows live.
        let wr = {
            let mut w = unsafe { zeroed() };
            unsafe { GetWindowRect(a as HWND, &mut w) };
            Rect::from(w)
        };
        tiling::sim_pointer((wr.right - 2, centre(fa).1), fx.now);
        tiling::sim_move_loop(a);
        tiling::on_win_event(EVENT_SYSTEM_MOVESIZESTART, a);
        unsafe {
            SetWindowPos(a as HWND, null_mut(), wr.left, wr.top, wr.width() + 80, wr.height(), SWP_NOZORDER | SWP_NOACTIVATE);
        }
        fx.tick((wr.right + 78, centre(fa).1), 16);
        let (la, lb) = (frame(a), frame(b));
        assert_eq!(la.right, fa.right + 80);
        assert_side_by_side(la, lb, gap());
        assert_eq!(lb.right, fb.right);
        tiling::sim_move_loop(0);
        tiling::on_win_event(EVENT_SYSTEM_MOVESIZEEND, a);
        assert_side_by_side(frame(a), frame(b), gap());
        assert_eq!(frame(b).right, fb.right);

        // A press on the desktop in the gap, as the mouse hook posts it.
        let seam_x = frame(a).right + gap() / 2;
        fx.command(Cmd::SeamDown, (seam_x, centre(fa).1));
        fx.command(Cmd::SeamMove, (seam_x - 100, centre(fa).1));
        fx.command(Cmd::SeamUp, (seam_x - 100, centre(fa).1));
        assert_eq!(frame(a).right, la.right - 100);
        assert_side_by_side(frame(a), frame(b), gap());
    });
}

#[test]
fn closing_a_docked_window_closes_the_gap() {
    on_hidden_desktop("close", |fx| {
        let a = fx.window("A", r(60, 60, 1200, 700));
        let b = fx.window("B", r(200, 780, 400, 260));
        let c = fx.window("C", r(700, 780, 400, 260));
        fx.dock(b, a, 'R');
        let (fa2, fb2) = (frame(a), frame(b));
        fx.dock(c, b, 'B');
        unsafe { DestroyWindow(c as HWND) };
        fx.windows.retain(|w| *w != c);
        tiling::on_win_event(EVENT_OBJECT_DESTROY, c);
        assert_eq!((frame(a), frame(b)), (fa2, fb2));
    });
}

#[test]
fn double_click_maximize_then_restore_returns_to_the_slot() {
    on_hidden_desktop("zoom", |fx| {
        let a = fx.window("A", r(100, 100, 1000, 600));
        let b = fx.window("B", r(300, 760, 500, 300));
        fx.dock(b, a, 'R');
        let fb = frame(b);
        unsafe { ShowWindow(b as HWND, SW_MAXIMIZE) };
        tiling::on_win_event(EVENT_OBJECT_LOCATIONCHANGE, b);
        assert!(unsafe { IsZoomed(b as HWND) } != 0);
        unsafe { ShowWindow(b as HWND, SW_RESTORE) };
        tiling::on_win_event(EVENT_OBJECT_LOCATIONCHANGE, b);
        assert_eq!(frame(b), fb);
    });
}

#[test]
fn outer_edge_of_a_full_screen_arrangement_docks_along_all_of_it() {
    on_hidden_desktop("outer", |fx| {
        let (w, h) = (fx.work.width(), fx.work.height());
        let a = fx.window("A", r(0, 0, w, h));
        let b = fx.window("B", r(100, 100, 500, 300));
        let c = fx.window("C", r(200, 200, 500, 300));
        // B starts over A, which fills the screen: the edge band is the way in.
        let t = frame(a);
        let mut d = fx.grab(b);
        fx.move_to(&mut d, (t.right - 12, centre(t).1));
        fx.rest(&d, EDGE_DWELL_MS + 50);
        fx.release(d);
        let fa = frame(a);
        assert_eq!(frame(b).right, fx.work.right);
        // Near the left edge of the screen, but not on it (that's Windows Snap's).
        // C starts over A, which doesn't fill the screen: by way of B first.
        let mut d = fx.grab(c);
        fx.move_to(&mut d, centre(frame(b)));
        fx.move_to(&mut d, (fa.left + 10, centre(fa).1));
        fx.rest(&d, EDGE_DWELL_MS + 40);
        fx.release(d);
        let fc = frame(c);
        assert_eq!((fc.left, fc.top, fc.bottom), (fx.work.left, fx.work.top, fx.work.bottom), "C runs down the whole left side: {fc:?}");
        assert_side_by_side(fc, frame(a), gap());
    });
}

#[test]
fn focus_toggle_back_and_float_all() {
    on_hidden_desktop("focus", |fx| {
        let a = fx.window("A", r(60, 60, 1200, 700));
        let b = fx.window("B", r(200, 780, 400, 260));
        let own_b = frame(b);
        fx.dock(b, a, 'R');
        let (fa, fb) = (frame(a), frame(b));
        // Ctrl+Alt+Down from A: A fills the arrangement; Ctrl+Alt+Backspace: back.
        tiling::sim_foreground(a);
        fx.command(Cmd::KeyStepIn, (0, 0));
        assert_eq!((frame(a).left, frame(a).right), (fa.left, fb.right));
        fx.command(Cmd::Back, (0, 0));
        assert_eq!((frame(a), frame(b)), (fa, fb));
        // Ctrl+Alt+Enter twice: A alone, then exactly as before.
        fx.command(Cmd::Focus, (0, 0));
        assert_eq!(frame(a).right, fb.right);
        fx.command(Cmd::Focus, (0, 0));
        assert_eq!((frame(a), frame(b)), (fa, fb));
        // Ctrl+Alt+Up from a docked window at the top opens the overview; Esc closes it.
        fx.command(Cmd::KeyStepOut, (0, 0));
        if tiling::view_is_open_here() {
            fx.command(Cmd::ViewKey, (0x1B, 0));
            assert!(!tiling::view_is_open_here());
        }
        // Ctrl+Alt+F: back to floating, at their own places.
        fx.command(Cmd::FloatAll, centre(fa));
        assert!(tiling::arrangement_slots().is_empty());
        assert_eq!(frame(b), own_b);
    });
}

#[test]
fn a_maximized_window_that_made_way_comes_back_maximized() {
    on_hidden_desktop("maximized", |fx| {
        let a = fx.window("A", r(100, 100, 900, 600));
        let b = fx.window("B", r(300, 300, 500, 300));
        unsafe { ShowWindow(a as HWND, SW_MAXIMIZE) };
        let t = frame(a);
        let mut d = fx.grab(b);
        // A fills the screen and can't be left: the edge band is the way in.
        fx.move_to(&mut d, (t.right - 12, centre(t).1));
        fx.rest(&d, EDGE_DWELL_MS + 40);
        assert!(unsafe { IsZoomed(a as HWND) } == 0, "A made way");
        assert!(overlay::highlight_rect().is_some());
        fx.move_to(&mut d, (centre(t).0, t.bottom + 400));
        fx.release(d);
        assert!(unsafe { IsZoomed(a as HWND) } != 0, "A is maximized again");
        assert!(crate::stack::remembered_place(a as HWND).is_none(), "nothing left behind on A");
    });
}

// ---------------------------------------------------------------- windows of another process

const CHILD_ENV: &str = "STACKFAN_FIXTURE_CHILD";

/// Arke-style chrome: no system title bar (the client area reaches the top
/// edge) and the app's own drag strip answers HTCAPTION, with the system's
/// resize borders and the app's own minimum size.
unsafe extern "system" fn child_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    use windows_sys::Win32::UI::WindowsAndMessaging::{HTCAPTION, HTCLIENT, NCCALCSIZE_PARAMS, WM_NCCALCSIZE, WM_NCHITTEST};
    match msg {
        WM_NCCALCSIZE if wparam != 0 => unsafe {
            let p = &mut *(lparam as *mut NCCALCSIZE_PARAMS);
            let top = p.rgrc[0].top;
            DefWindowProcW(hwnd, msg, wparam, lparam);
            p.rgrc[0].top = top;
            0
        },
        WM_NCHITTEST => unsafe {
            let hit = DefWindowProcW(hwnd, msg, wparam, lparam);
            let (_, y) = win::point_from_lparam(lparam);
            let wr = win::window_rect(hwnd).unwrap_or_default();
            let strip = 32 * windows_sys::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96) as i32 / 96;
            if hit == HTCLIENT as LRESULT && y < wr.top + strip { HTCAPTION as LRESULT } else { hit }
        },
        _ => unsafe { test_proc(hwnd, msg, wparam, lparam) },
    }
}

/// Not a test of its own: another test runs this test binary again with
/// CHILD_ENV set, to host one Arke-style window in a separate process on its
/// hidden desktop. Without CHILD_ENV it does nothing.
#[test]
fn child_window_host() {
    use std::io::Write;
    use windows_sys::Win32::System::StationsAndDesktops::OpenDesktopW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, MSG, PostQuitMessage, TranslateMessage};
    let Ok(spec) = std::env::var(CHILD_ENV) else { return };
    let f: Vec<&str> = spec.split('|').collect();
    let n = |i: usize| f[i].parse::<i32>().unwrap();
    unsafe {
        let desk = OpenDesktopW(wide(f[0]).as_ptr(), 0, 0, 0x10000000);
        assert!(!desk.is_null() && SetThreadDesktop(desk) != 0, "child can't reach the hidden desktop");
        let hinst = GetModuleHandleW(null());
        win::register_class(hinst, "StackFanTilingChildWindow", Some(child_proc), null_mut());
        let h = CreateWindowExW(
            0,
            wide("StackFanTilingChildWindow").as_ptr(),
            wide(f[1]).as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            n(4),
            n(5),
            n(6),
            n(7),
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        SetPropW(h, wide(MIN_W).as_ptr(), n(2) as isize as _);
        SetPropW(h, wide(MIN_H).as_ptr(), n(3) as isize as _);
        // Ends on its own if the parent never kills it.
        windows_sys::Win32::UI::WindowsAndMessaging::SetTimer(null_mut(), 0, 60_000, None);
        println!("HWND={}", h as isize);
        std::io::stdout().flush().ok();
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if msg.message == windows_sys::Win32::UI::WindowsAndMessaging::WM_TIMER && msg.hwnd.is_null() {
                PostQuitMessage(0);
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// A window owned by another process, on the fixture's hidden desktop.
struct ChildWindow {
    process: std::process::Child,
    hwnd: isize,
}

impl Drop for ChildWindow {
    fn drop(&mut self) {
        self.process.kill().ok();
        self.process.wait().ok();
    }
}

impl Fx {
    /// An Arke-style window in a separate process whose own minimum (whole
    /// window, physical px) is `min`, at `at` relative to the work area.
    fn child_window(&mut self, title: &str, min: (i32, i32), at: Rect) -> ChildWindow {
        use std::io::BufRead;
        let at = at.offset(self.work.left, self.work.top);
        let spec = format!("{}|{title}|{}|{}|{}|{}|{}|{}", self.desk, min.0, min.1, at.left, at.top, at.width(), at.height());
        let mut process = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tiling_fixture::child_window_host", "--nocapture", "--test-threads=1"])
            .env(CHILD_ENV, spec)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start the child window process");
        // Read its handle on another thread while this one keeps answering
        // messages: making a window on this desktop waits on this thread.
        let out = process.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let h = std::io::BufReader::new(out)
                .lines()
                .map_while(Result::ok)
                // The test runner's own "test ... " may share the line.
                .find_map(|l| l.split("HWND=").nth(1).and_then(|v| v.trim().parse::<isize>().ok()));
            tx.send(h).ok();
        });
        let started = std::time::Instant::now();
        let hwnd = loop {
            pump_messages();
            if let Ok(h) = rx.try_recv() {
                break h.expect("the child window's handle");
            }
            assert!(started.elapsed().as_secs() < 20, "the child window never came");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(hwnd != 0);
        ChildWindow { process, hwnd }
    }
}

#[test]
fn another_process_answers_its_own_minimum_size() {
    on_hidden_desktop("probe", |fx| {
        let c = fx.child_window("Arke probe", (901, 601), r(100, 100, 1200, 800));
        let h = c.hwnd;
        assert_ne!(crate::tiling::pid_here(h), std::process::id(), "really another process");
        let (bw, bh) = borders(h);
        assert_eq!(tiling::ask_min_here(h), Some((901 - bw, 601 - bh)), "visible-frame minimum, borders taken off");
        // A window that sets no minimum reports the system's (small) one.
        let own = fx.window("plain", r(100, 100, 600, 400));
        let m = tiling::ask_min_here(own).unwrap();
        assert!(m.0 < 220 && m.1 < 140, "{m:?}");
        drop(c);
    });
}

/// Arke 0.13.2's minimum: 720x480 logical px times its interface scale, at
/// the monitor's DPI. For each scale, two such windows (each in its own
/// process) docked side by side and one above the other on this machine's
/// primary work area: when the work area has room, the result keeps both
/// minimums exactly as previewed; when it hasn't, red with the right hint
/// and nothing moves.
#[test]
fn arke_style_windows_at_100_125_150_percent() {
    for scale in [1.0f32, 1.25, 1.5] {
        on_hidden_desktop(&format!("arke-{}", (scale * 100.0) as i32), move |fx| {
            let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForSystem() }.max(96) as f32;
            let min = ((720.0 * scale * dpi / 96.0).round() as i32, (480.0 * scale * dpi / 96.0).round() as i32);
            let (w, h) = (fx.work.width(), fx.work.height());
            let size = (min.0.min(w - 40), min.1.min(h - 40));
            let a = fx.child_window("Arke A", min, r(20, 20, size.0, size.1));
            let b = fx.child_window("Arke B", min, r(w - size.0 - 20, h - size.1 - 20, size.0, size.1));
            let (ba, bb) = (borders(a.hwnd), borders(b.hwnd));
            let vis = |m: (i32, i32), bd: (i32, i32)| (m.0 - bd.0, m.1 - bd.1);
            let (ma, mb) = (vis(min, ba), vis(min, bb));
            let side_fits = ma.0 + gap() + mb.0 <= w && ma.1.max(mb.1) <= h;
            let stack_fits = ma.1 + gap() + mb.1 <= h && ma.0.max(mb.0) <= w;
            log_line(&format!(
                "arke {scale}x at {dpi} dpi: visible minimum {ma:?}, work {w}x{h}: side by side fits={side_fits}, stacked fits={stack_fits}"
            ));
            let (a_before, b_before) = (frame(a.hwnd), frame(b.hwnd));
            for (side, fits, other) in [('R', side_fits, stack_fits), ('B', stack_fits, side_fits)] {
                let d = dwell_on(fx, b.hwnd, a.hwnd, side);
                if fits {
                    let hl = overlay::highlight_rect().expect("offered");
                    assert_eq!(overlay::mark(), Some(overlay::Mark::Slot));
                    fx.release(d);
                    let (fa, fb) = (frame(a.hwnd), frame(b.hwnd));
                    assert_eq!(fb, hl, "as previewed");
                    assert!(fa.width() >= ma.0 && fa.height() >= ma.1 && fb.width() >= mb.0 && fb.height() >= mb.1, "{fa:?} {fb:?}");
                    if side == 'R' { assert_side_by_side(fa, fb, gap()) } else { assert_stacked(fa, fb, gap()) }
                    assert!(fa.right <= fx.work.right && fb.bottom <= fx.work.bottom);
                    pull_away(fx, b.hwnd);
                    // A keeps the place it got; put both back for the next case.
                    crate::stack::put(a.hwnd as HWND, crate::stack::Place { frame: a_before, maximized: false });
                    crate::stack::put(b.hwnd as HWND, crate::stack::Place { frame: b_before, maximized: false });
                } else {
                    assert_eq!(overlay::mark(), Some(overlay::Mark::Refused));
                    let said = tiling::last_feedback_here().unwrap_or_default();
                    let wanted = match (side, other) {
                        ('R', true) => "try a top or bottom edge",
                        ('B', true) => "try a left or right edge",
                        _ => "pause in the middle for tabs",
                    };
                    assert!(said.ends_with(wanted), "{said}");
                    assert_eq!(frame(a.hwnd), a_before);
                    fx.escape(d, b_before);
                    assert_eq!((frame(a.hwnd), frame(b.hwnd)), (a_before, b_before));
                }
                assert!(tiling::arrangement_slots().is_empty());
            }
        });
    }
}

/// Handles this thread's pending messages (sent ones included).
fn pump_messages() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};
    unsafe {
        let mut msg: MSG = zeroed();
        while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn log_line(s: &str) {
    crate::log!("{s}");
}

/// While stepped in, a dock that is refused, cancelled with Esc, or fails at
/// the release changes nothing: not the arrangement, not what is framed,
/// not where any window is, and stepping back out still restores exactly.
#[test]
fn a_dock_that_doesnt_happen_while_stepped_in_leaves_the_framing_alone() {
    on_hidden_desktop("framed-refusal", |fx| {
        let a = fx.window("A", r(60, 60, 1200, 700));
        let b = fx.window("B", r(200, 780, 400, 260));
        let c = fx.window("C", r(700, 780, 400, 260));
        fx.dock(b, a, 'R');
        fx.dock(c, b, 'B');
        let outside = (frame(a), frame(b), frame(c));
        fx.command(Cmd::StepIn, centre(frame(b)));
        let framed = tiling::framed_here(b).expect("stepped in");
        let inside = (frame(a), frame(b), frame(c));
        let slots = tiling::arrangement_slots();

        let (mw, mh) = (fx.work.width() * 6 / 10, fx.work.height() * 6 / 10);
        let big = fx.window("Big", r(fx.work.width() - mw - 20, fx.work.height() - mh - 20, mw, mh));
        fx.set_min(big, mw, mh);
        let big_before = frame(big);
        let unchanged = |what: &str| {
            assert_eq!(tiling::framed_here(b), Some(framed), "{what}: framing");
            assert_eq!(tiling::arrangement_slots(), slots, "{what}: arrangement");
            assert_eq!((frame(a), frame(b), frame(c)), inside, "{what}: windows");
        };

        // Refused (too big for either side), then released there.
        let d = dwell_on(fx, big, b, 'R');
        assert_eq!(overlay::mark(), Some(overlay::Mark::Refused));
        fx.release(d);
        unchanged("refused");
        crate::stack::put(big as HWND, crate::stack::Place { frame: big_before, maximized: false });

        // A small window that fits, armed, then Esc.
        let small = fx.window("Small", r(40, 820, 400, 260));
        let small_before = frame(small);
        let d = dwell_on(fx, small, b, 'R');
        assert_eq!(overlay::mark(), Some(overlay::Mark::Slot));
        fx.escape(d, small_before);
        unchanged("escaped");

        // Armed, but it can't shrink to its slot by the release: rolled back.
        let d = dwell_on(fx, small, b, 'R');
        assert_eq!(overlay::mark(), Some(overlay::Mark::Slot));
        fx.set_hidden_min(small, fx.work.width(), 0);
        fx.release(d);
        unchanged("failed at release");
        assert!(tiling::last_feedback_here().is_some_and(|f| f.starts_with("Couldn't dock")));

        // Stepping back out is still exact.
        fx.command(Cmd::StepOut, centre(frame(b)));
        assert_eq!((frame(a), frame(b), frame(c)), outside);
        assert!(tiling::framed_here(b).is_none());
    });
}

// ---------------------------------------------------------------- regrabs, stale drags and refresh

/// The window behind the grab point is no target anywhere (middle, any
/// edge) until the pointer leaves it and comes back; then it is.
#[test]
fn the_window_behind_the_grab_point_is_never_a_target_by_accident() {
    on_hidden_desktop("behind", |fx| {
        let a = fx.window("A", r(100, 100, 900, 600));
        // B lies over A's middle, so its title bar is over A too.
        let b = fx.window("B", r(400, 300, 500, 300));
        let a_before = frame(a);
        let t = frame(a);
        let mut d = fx.grab(b);
        let start = d.pt;
        // Middle, right edge, bottom edge, left edge: all still A.
        for to in [(start.0 + 10, start.1 + 8), centre(t), (t.right - 40, centre(t).1), (centre(t).0, t.bottom - 40), (t.left + 40, centre(t).1)] {
            fx.move_to(&mut d, to);
            fx.rest(&d, CENTER_DWELL_MS + 100);
            assert!(overlay::highlight_rect().is_none(), "nothing on A armed at {to:?}");
            assert_eq!(frame(a), a_before);
        }
        // Off A onto the desktop, and back onto its right edge: deliberate.
        fx.move_to(&mut d, (t.left + 40, t.bottom + 80));
        fx.move_to(&mut d, (t.right - 40, centre(t).1));
        fx.rest(&d, EDGE_DWELL_MS + 40);
        assert!(overlay::highlight_rect().is_some(), "a deliberate edge still docks");
        fx.release(d);
        assert_eq!(tiling::arrangement_slots().len(), 1);
    });
}

/// Shift (FancyZones) at the start doesn't hide what was underneath: the
/// window behind still needs a fresh entry once Shift is let go. From empty
/// desktop the first window reached counts as soon as Shift is up.
#[test]
fn shift_at_the_start_neither_frees_nor_blocks_the_first_target() {
    on_hidden_desktop("shift-start", |fx| {
        let a = fx.window("A", r(100, 100, 900, 600));
        let b = fx.window("B", r(400, 300, 500, 300));
        let t = frame(a);
        tiling::sim_shift(true);
        let mut d = fx.grab(b);
        fx.move_to(&mut d, (t.right - 40, centre(t).1));
        tiling::sim_shift(false);
        fx.rest(&d, EDGE_DWELL_MS * 3);
        assert!(overlay::highlight_rect().is_none(), "A was underneath at the start");
        fx.release(d);
        assert!(tiling::arrangement_slots().is_empty());

        // From empty desktop, with Shift up only on arrival.
        let c = fx.window("C", r(300, 760, 400, 260));
        tiling::sim_shift(true);
        let mut d = fx.grab(c);
        fx.move_to(&mut d, (t.left + 40, centre(t).1));
        tiling::sim_shift(false);
        fx.rest(&d, EDGE_DWELL_MS + 40);
        assert!(overlay::highlight_rect().is_some(), "no extra entry needed from empty desktop");
        fx.release(d);
        assert_eq!(tiling::arrangement_slots().len(), 1);
    });
}

/// Pulling a docked window out: the neighbour that fills its old slot is
/// under the pointer at once, and none of it (outer band, edges, middle)
/// becomes a target until the pointer leaves it.
#[test]
fn pulling_out_never_docks_onto_the_neighbour_that_fills_the_slot() {
    on_hidden_desktop("refill", |fx| {
        let a = fx.window("A", r(60, 60, 1200, 700));
        let b = fx.window("B", r(200, 780, 400, 260));
        fx.dock(b, a, 'R');
        let mut d = fx.grab(b);
        let start = d.pt;
        // Just past Windows' drag threshold: out at once, no 24 px pull.
        fx.move_to(&mut d, (start.0 - 6, start.1 + 6));
        assert_eq!(tiling::arrangement_slots()[0].len(), 1, "B left at the drag threshold");
        let fa = frame(a);
        for to in [(start.0 - 6, start.1 + 6), centre(fa), (fa.left + 30, centre(fa).1), (centre(fa).0, fa.bottom - 30)] {
            fx.move_to(&mut d, to);
            fx.rest(&d, CENTER_DWELL_MS + 100);
            assert!(overlay::highlight_rect().is_none(), "nothing armed on A at {to:?}");
        }
        let fb = frame(b);
        fx.release(d);
        assert!(tiling::arrangement_slots().is_empty(), "B floats; A alone is no arrangement");
        assert_ne!(frame(b), fb, "B got its own size back");
    });
}

/// A plain click on a docked window's title bar (no movement) leaves it docked.
#[test]
fn a_click_on_a_docked_title_bar_leaves_it_docked() {
    on_hidden_desktop("click", |fx| {
        let a = fx.window("A", r(60, 60, 1200, 700));
        let b = fx.window("B", r(200, 780, 400, 260));
        fx.dock(b, a, 'R');
        let slots = tiling::arrangement_slots();
        let d = fx.grab(b);
        fx.rest(&d, 200);
        fx.release(d);
        assert_eq!(tiling::arrangement_slots(), slots);
    });
}

/// With outline dragging the window doesn't move until release; tiling goes
/// by the pointer, so previews, docking and floating out work the same.
#[test]
fn outline_dragging_docks_and_floats_out_by_the_pointer() {
    on_hidden_desktop("outline", |fx| {
        let a = fx.window("A", r(100, 100, 900, 600));
        let b = fx.window("B", r(300, 760, 500, 300));
        let own_b = frame(b);
        let a_before = frame(a);
        let mut d = fx.grab(b);
        let t = frame(a);
        fx.outline_to(&mut d, (t.right - 60, centre(t).1));
        assert_eq!(frame(b), own_b, "the window itself stays put");
        fx.rest(&d, EDGE_DWELL_MS + 40);
        let hl = overlay::highlight_rect().expect("preview from the pointer alone");
        assert!(frame(a).right < a_before.right - 300, "A made way");
        fx.outline_release(d, own_b);
        assert_eq!(frame(b), hl, "B lands in the slot that was shown");
        assert_eq!(tiling::arrangement_slots().len(), 1);

        // Out again by outline: B floats at its own size where it's dropped.
        let fb = frame(b);
        let mut d = fx.grab(b);
        let to = (fx.work.left + 300, fx.work.bottom - 200);
        fx.outline_to(&mut d, to);
        assert_eq!(frame(b), fb, "still in its slot until release");
        fx.outline_release(d, fb);
        let f = frame(b);
        assert_eq!((f.width(), f.height()), (own_b.width(), own_b.height()));
        assert!(tiling::arrangement_slots().is_empty());
    });
}

/// An end that arrives before the pause was over (between ticks) never
/// commits a preview that was never on screen.
#[test]
fn a_late_end_never_commits_an_unseen_preview() {
    on_hidden_desktop("late-end", |fx| {
        let a = fx.window("A", r(100, 100, 900, 600));
        let b = fx.window("B", r(300, 760, 500, 300));
        let a_before = frame(a);
        let mut d = fx.grab(b);
        let t = frame(a);
        fx.move_to(&mut d, (t.right - 60, centre(t).1));
        fx.rest(&d, EDGE_DWELL_MS - 40);
        assert!(overlay::highlight_rect().is_none());
        // The end comes 200 ms later with no tick in between.
        fx.now += 200;
        fx.release(d);
        assert!(tiling::arrangement_slots().is_empty());
        assert_eq!(frame(a), a_before);
        assert!(overlay::highlight_rect().is_none());
    });
}

/// A new drag wins over one whose end never came: the stale one is dropped
/// without committing, and its end arriving later changes nothing.
#[test]
fn a_new_drag_wins_over_a_stale_one() {
    on_hidden_desktop("regrab", |fx| {
        let a = fx.window("A", r(100, 100, 900, 600));
        let b = fx.window("B", r(300, 760, 400, 260));
        let c = fx.window("C", r(800, 760, 400, 260));
        let a_before = frame(a);
        let t = frame(a);
        let d = dwell_on(fx, b, a, 'R');
        assert_ne!(frame(a), a_before, "A made way for B");
        // B's end is lost. The user grabs C.
        let mut dc = fx.grab(c);
        assert_eq!(frame(a), a_before, "the stale preview is put back");
        assert!(overlay::highlight_rect().is_none());
        fx.move_to(&mut dc, (t.left + 60, centre(t).1));
        fx.rest(&dc, EDGE_DWELL_MS + 40);
        assert!(overlay::highlight_rect().is_some());
        fx.release(dc);
        let slots = tiling::arrangement_slots();
        assert_eq!(slots.len(), 1);
        assert!(slots[0].iter().all(|(w, _)| *w != b), "B was never docked");
        // B's end, very late.
        fx.release(d);
        assert_eq!(tiling::arrangement_slots(), slots);
    });
}

/// Windows says the move loop is over but no end event comes: after a
/// while the drag is dropped, put back, and nothing commits later.
#[test]
fn a_drag_whose_end_never_comes_is_dropped() {
    on_hidden_desktop("stale", |fx| {
        let a = fx.window("A", r(100, 100, 900, 600));
        let b = fx.window("B", r(300, 760, 500, 300));
        let a_before = frame(a);
        let d = dwell_on(fx, b, a, 'R');
        assert_ne!(frame(a), a_before);
        tiling::sim_move_loop(0);
        // Shortly after, a late end would still win; the drag is still followed.
        fx.rest(&d, 100);
        assert!(tiling::is_dragging_here());
        fx.rest(&d, crate::tiling_drag::STALE_DRAG_MS);
        assert!(!tiling::is_dragging_here());
        assert_eq!(frame(a), a_before);
        assert!(overlay::highlight_rect().is_none());
        fx.release(d);
        assert!(tiling::arrangement_slots().is_empty());
    });
}

/// Ctrl+Alt+R during a preview: what made way goes back, the committed
/// arrangement is untouched, the release commits nothing, and the next drag
/// docks as usual.
#[test]
fn refresh_cancels_a_pending_preview_and_keeps_the_arrangement() {
    on_hidden_desktop("refresh", |fx| {
        let a = fx.window("A", r(60, 60, 1200, 700));
        let b = fx.window("B", r(200, 780, 400, 260));
        let c = fx.window("C", r(700, 780, 400, 260));
        fx.dock(b, a, 'R');
        let committed = (frame(a), frame(b));
        let slots = tiling::arrangement_slots();
        let c_before = frame(c);
        let d = dwell_on(fx, c, b, 'B');
        assert_ne!(frame(b), committed.1, "B made way");
        let c_moving = frame(c);
        fx.command(Cmd::Refresh, d.pt);
        assert_eq!((frame(a), frame(b)), committed, "back to the committed slots");
        assert_eq!(tiling::arrangement_slots(), slots);
        assert_eq!(frame(c), c_moving, "the dragged window isn't touched");
        assert!(overlay::highlight_rect().is_none());
        assert!(!tiling::is_dragging_here());
        assert_eq!(tiling::last_feedback_here(), Some("Tiling refreshed: pending drop cancelled"));
        // Ticks and the end for the cancelled drag do nothing.
        fx.rest(&d, EDGE_DWELL_MS * 2);
        fx.release(d);
        assert_eq!(tiling::arrangement_slots(), slots);
        assert_eq!((frame(a), frame(b)), committed);

        // The next drag is free.
        crate::stack::put(c as HWND, crate::stack::Place { frame: c_before, maximized: false });
        fx.dock(c, b, 'B');
        assert_eq!(tiling::arrangement_slots()[0].len(), 3);
    });
}

/// Ctrl+Alt+R with nothing pending changes nothing: not where windows are,
/// not the arrangement, not what is framed.
#[test]
fn refresh_while_idle_changes_nothing() {
    on_hidden_desktop("refresh-idle", |fx| {
        fx.command(Cmd::Refresh, (10, 10));
        assert_eq!(tiling::last_feedback_here(), Some("Tiling refreshed: nothing was pending"));
        let a = fx.window("A", r(60, 60, 1200, 700));
        let b = fx.window("B", r(200, 780, 400, 260));
        let c = fx.window("C", r(700, 780, 400, 260));
        fx.dock(b, a, 'R');
        fx.dock(c, b, 'B');
        fx.command(Cmd::StepIn, centre(frame(b)));
        let framed = tiling::framed_here(b);
        assert!(framed.is_some());
        let before = (frame(a), frame(b), frame(c), tiling::arrangement_slots());
        fx.command(Cmd::Refresh, centre(frame(b)));
        assert_eq!((frame(a), frame(b), frame(c), tiling::arrangement_slots()), before);
        assert_eq!(tiling::framed_here(b), framed);
        fx.command(Cmd::StepOut, centre(frame(b)));
        assert!(tiling::framed_here(b).is_none());
    });
}

/// Ctrl+Alt+R during a seam drag puts the seam back where it was committed;
/// the rest of the press does nothing.
#[test]
fn refresh_during_a_seam_drag_puts_the_seam_back() {
    on_hidden_desktop("refresh-seam", |fx| {
        let a = fx.window("A", r(100, 100, 1000, 600));
        let b = fx.window("B", r(300, 760, 500, 300));
        fx.dock(b, a, 'R');
        let committed = (frame(a), frame(b));
        let seam_x = frame(a).right + gap() / 2;
        let y = centre(frame(a)).1;
        fx.command(Cmd::SeamDown, (seam_x, y));
        fx.command(Cmd::SeamMove, (seam_x - 120, y));
        assert_ne!(frame(a), committed.0);
        fx.command(Cmd::Refresh, (seam_x - 120, y));
        assert_eq!((frame(a), frame(b)), committed);
        fx.command(Cmd::SeamMove, (seam_x - 200, y));
        fx.command(Cmd::SeamUp, (seam_x - 200, y));
        assert_eq!((frame(a), frame(b)), committed);
    });
}

/// Ctrl+Alt+R while a docked window is grabbed never moves it, nothing pulls
/// it back while the drag goes on (even a relayout of its arrangement), and
/// once Windows lets go it floats at its own size: dragged away, it isn't
/// docked again just because the refresh came before the pull-out.
#[test]
fn refresh_never_moves_the_window_being_dragged() {
    on_hidden_desktop("refresh-drag", |fx| {
        let a = fx.window("A", r(100, 100, 1000, 600));
        let b = fx.window("B", r(300, 760, 500, 300));
        let c = fx.window("C", r(900, 760, 500, 300));
        let own_c = frame(c);
        fx.dock(b, a, 'R');
        fx.dock(c, b, 'B');
        // Grabbed but not yet past the threshold: still docked.
        let mut d = fx.grab(c);
        fx.command(Cmd::Refresh, d.pt);
        assert!(!tiling::is_dragging_here());
        // The drag goes on, untracked; a seam drag lays out the arrangement.
        fx.move_to(&mut d, (fx.work.left + 200, fx.work.bottom - 120));
        let fc = frame(c);
        let seam_x = frame(a).right + gap() / 2;
        let y = centre(frame(a)).1;
        fx.command(Cmd::SeamDown, (seam_x, y));
        fx.command(Cmd::SeamMove, (seam_x - 60, y));
        fx.command(Cmd::SeamUp, (seam_x - 60, y));
        assert_eq!(frame(c), fc, "C stays under the pointer");
        fx.rest(&d, 1000);
        assert_eq!(frame(c), fc, "still untouched while Windows moves it");
        fx.release(d);
        let f = frame(c);
        assert_eq!((f.width(), f.height()), (own_c.width(), own_c.height()), "C floats at its own size");
        let slots = tiling::arrangement_slots();
        assert_eq!(slots.len(), 1);
        assert!(slots[0].iter().all(|(w, _)| *w != c), "C wasn't docked again");
    });
}

/// Ctrl+Alt+R with a docked window grabbed but hardly moved: on release it
/// goes back to its committed slot, as a click would.
#[test]
fn refresh_then_a_click_release_keeps_the_window_docked() {
    on_hidden_desktop("refresh-click", |fx| {
        let a = fx.window("A", r(60, 60, 1200, 700));
        let b = fx.window("B", r(200, 780, 400, 260));
        fx.dock(b, a, 'R');
        let committed = (frame(a), frame(b));
        let slots = tiling::arrangement_slots();
        let d = fx.grab(b);
        fx.command(Cmd::Refresh, d.pt);
        fx.release(d);
        assert_eq!(tiling::arrangement_slots(), slots);
        assert_eq!((frame(a), frame(b)), committed);
    });
}

/// Ctrl+Alt+R during a border resize: the neighbour goes back at once, the
/// window being resized is left alone until Windows lets go, then it takes
/// its committed slot again. Nothing jumps later.
#[test]
fn refresh_during_a_border_resize_settles_on_release() {
    on_hidden_desktop("refresh-resize", |fx| {
        let a = fx.window("A", r(100, 100, 1000, 600));
        let b = fx.window("B", r(300, 760, 500, 300));
        fx.dock(b, a, 'R');
        let committed = (frame(a), frame(b));
        let wr = win::window_rect(a as HWND).unwrap();
        tiling::sim_pointer((wr.right - 2, centre(committed.0).1), fx.now);
        tiling::sim_move_loop(a);
        tiling::on_win_event(EVENT_SYSTEM_MOVESIZESTART, a);
        unsafe { SetWindowPos(a as HWND, null_mut(), wr.left, wr.top, wr.width() + 80, wr.height(), SWP_NOZORDER | SWP_NOACTIVATE) };
        fx.tick((wr.right + 78, centre(committed.0).1), 16);
        assert_ne!(frame(b), committed.1, "B followed live");
        let grown = frame(a);
        fx.command(Cmd::Refresh, (wr.right + 78, centre(committed.0).1));
        assert_eq!(frame(b), committed.1, "B back at once");
        assert_eq!(frame(a), grown, "A is still being resized: untouched");
        tiling::sim_move_loop(0);
        tiling::on_win_event(EVENT_SYSTEM_MOVESIZEEND, a);
        assert_eq!((frame(a), frame(b)), committed, "A takes its committed slot on release");
    });
}

/// Ctrl+Alt+R after a docked window was pulled out: it stays out, and on
/// release floats at its own size like any pulled-out window.
#[test]
fn refresh_after_pulling_out_floats_it_on_release() {
    on_hidden_desktop("refresh-pulled", |fx| {
        let a = fx.window("A", r(60, 60, 1200, 700));
        let b = fx.window("B", r(200, 780, 400, 260));
        let c = fx.window("C", r(700, 780, 450, 280));
        let own_c = frame(c);
        fx.dock(b, a, 'R');
        fx.dock(c, b, 'B');
        let mut d = fx.grab(c);
        fx.move_to(&mut d, (fx.work.left + 300, fx.work.bottom - 100));
        assert_eq!(tiling::arrangement_slots()[0].len(), 2, "pulled out");
        fx.command(Cmd::Refresh, d.pt);
        let fc = frame(c);
        fx.move_to(&mut d, (fx.work.left + 360, fx.work.bottom - 140));
        assert_ne!(frame(c), fc, "the drag goes on freely");
        fx.release(d);
        let f = frame(c);
        assert_eq!((f.width(), f.height()), (own_c.width(), own_c.height()));
        assert_eq!(tiling::arrangement_slots()[0].len(), 2);
    });
}

/// Refresh, then Windows lets go without an end event: the window is still
/// settled after a while, keeping where it was put.
#[test]
fn refresh_then_a_missing_end_still_settles() {
    on_hidden_desktop("refresh-noend", |fx| {
        let a = fx.window("A", r(60, 60, 1200, 700));
        let b = fx.window("B", r(200, 780, 400, 260));
        let c = fx.window("C", r(700, 780, 450, 280));
        let own_c = frame(c);
        fx.dock(b, a, 'R');
        fx.dock(c, b, 'B');
        let mut d = fx.grab(c);
        fx.command(Cmd::Refresh, d.pt);
        fx.move_to(&mut d, (fx.work.left + 300, fx.work.top + 100));
        let fc = frame(c);
        tiling::sim_move_loop(0);
        fx.rest(&d, 100);
        assert_eq!(frame(c), fc, "a late end could still come");
        fx.rest(&d, crate::tiling_drag::STALE_DRAG_MS + 200);
        let f = frame(c);
        assert_eq!((f.left, f.top), (fc.left, fc.top), "it keeps its place");
        assert_eq!((f.width(), f.height()), (own_c.width(), own_c.height()), "at its own size");
        assert!(tiling::arrangement_slots()[0].iter().all(|(w, _)| *w != c));
        // The end, much later, changes nothing.
        fx.release(d);
        assert_eq!(frame(c), f);
    });
}

/// Refresh, the end is lost, and another window is grabbed: the first one is
/// settled at once (only one move loop runs at a time); the new drag works.
#[test]
fn a_new_drag_settles_a_window_left_after_refresh() {
    on_hidden_desktop("refresh-regrab", |fx| {
        let a = fx.window("A", r(60, 60, 1200, 700));
        let b = fx.window("B", r(200, 780, 400, 260));
        let c = fx.window("C", r(700, 780, 450, 280));
        let own_c = frame(c);
        fx.dock(b, a, 'R');
        fx.dock(c, b, 'B');
        let mut d = fx.grab(c);
        fx.command(Cmd::Refresh, d.pt);
        fx.move_to(&mut d, (fx.work.left + 300, fx.work.bottom - 100));
        // C's end is lost; the user drags B out.
        let mut db = fx.grab(b);
        let f = frame(c);
        assert_eq!((f.width(), f.height()), (own_c.width(), own_c.height()), "C settled as the new drag began");
        fx.move_to(&mut db, (fx.work.right - 300, fx.work.bottom - 100));
        assert!(tiling::is_dragging_here());
        fx.release(db);
        assert!(tiling::arrangement_slots().is_empty());
        fx.release(d);
    });
}

/// A window closed while being dragged, or while left to the user after a
/// refresh: what made way goes back, its arrangement closes up, and no timer
/// keeps acting for it.
#[test]
fn closing_a_dragged_window_stops_everything_for_it() {
    on_hidden_desktop("close-drag", |fx| {
        let a = fx.window("A", r(100, 100, 900, 600));
        let b = fx.window("B", r(300, 760, 500, 300));
        let a_before = frame(a);
        let d = dwell_on(fx, b, a, 'R');
        assert_ne!(frame(a), a_before);
        unsafe { DestroyWindow(b as HWND) };
        tiling::on_win_event(EVENT_OBJECT_DESTROY, b);
        assert!(!tiling::is_dragging_here());
        assert_eq!(frame(a), a_before, "A back");
        assert!(overlay::highlight_rect().is_none());
        fx.rest(&d, 1000);
        assert_eq!(frame(a), a_before);

        // Left to the user after a refresh, then closed.
        let c = fx.window("C", r(300, 760, 500, 300));
        let e = fx.window("E", r(900, 760, 500, 300));
        fx.dock(c, a, 'R');
        fx.dock(e, c, 'B');
        let mut d = fx.grab(e);
        fx.command(Cmd::Refresh, d.pt);
        fx.move_to(&mut d, (fx.work.left + 300, fx.work.bottom - 100));
        unsafe { DestroyWindow(e as HWND) };
        tiling::on_win_event(EVENT_OBJECT_DESTROY, e);
        let slots = tiling::arrangement_slots();
        assert_eq!(slots[0].len(), 2, "the others closed the gap");
        tiling::sim_move_loop(0);
        fx.rest(&d, crate::tiling_drag::STALE_DRAG_MS + 200);
        assert_eq!(tiling::arrangement_slots(), slots);
    });
}

/// The edge band along the screen is a way in only for a window that fills
/// the whole work area. A window beside which there is room (here the left
/// half, against three screen edges) has to be left and re-entered.
#[test]
fn the_edge_band_only_opens_a_window_that_fills_the_screen() {
    on_hidden_desktop("edge-band", |fx| {
        let (w, h) = (fx.work.width(), fx.work.height());
        let a = fx.window("A", r(0, 0, w / 2, h));
        let b = fx.window("B", r(100, 200, 500, 300));
        let a_before = frame(a);
        let t = frame(a);
        let mut d = fx.grab(b);
        fx.move_to(&mut d, (t.left + 10, centre(t).1));
        fx.rest(&d, EDGE_DWELL_MS * 3);
        assert!(overlay::highlight_rect().is_none(), "A can be left: its edge band is no way in");
        assert_eq!(frame(a), a_before);
        // Off A (the empty right half) and back to its edge band: deliberate.
        fx.move_to(&mut d, (t.right + 200, centre(t).1));
        fx.move_to(&mut d, (t.left + 10, centre(t).1));
        fx.rest(&d, EDGE_DWELL_MS + 40);
        assert!(overlay::highlight_rect().is_some());
        fx.release(d);
        assert_eq!(tiling::arrangement_slots().len(), 1);
    });
}
