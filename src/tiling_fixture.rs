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

unsafe extern "system" fn test_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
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
        let mut fx = Fx { windows: Vec::new(), now: 10_000, work: primary_work_area() };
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

    fn set_min(&self, h: isize, w: i32, hh: i32) {
        unsafe {
            SetPropW(h as HWND, wide(MIN_W).as_ptr(), w as isize as _);
            SetPropW(h as HWND, wide(MIN_H).as_ptr(), hh as isize as _);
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

    fn rest(&mut self, d: &Drag, ms: u32) {
        for _ in 0..ms.div_ceil(16) {
            self.tick(d.pt, 16);
        }
    }

    fn release(&mut self, d: Drag) {
        tiling::sim_pointer(d.pt, self.now);
        tiling::on_win_event(EVENT_SYSTEM_MOVESIZEEND, d.h);
    }

    /// Esc during the drag: Windows puts the window back, then ends the loop.
    fn escape(&mut self, d: Drag, start: Rect) {
        tiling::note_escape();
        crate::stack::put(d.h as HWND, crate::stack::Place { frame: start, maximized: false });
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

#[test]
fn a_window_that_wont_shrink_rolls_everything_back() {
    on_hidden_desktop("minimum", |fx| {
        let a = fx.window("A", r(100, 100, 900, 600));
        let b = fx.window("B", r(300, 760, 500, 300));
        fx.set_min(a, 800, 200);
        let (a_before, b_before) = (frame(a), frame(b));
        let mut d = fx.grab(b);
        let t = frame(a);
        fx.move_to(&mut d, (t.right - 60, centre(t).1));
        fx.rest(&d, EDGE_DWELL_MS + 40);
        // A refused to make way that far: nothing is offered.
        assert!(overlay::highlight_rect().is_none());
        assert_eq!(frame(a), a_before);
        let dropped = frame(b);
        fx.release(d);
        assert_eq!(frame(a), a_before);
        assert!(tiling::arrangement_slots().is_empty());
        let fb = frame(b);
        assert!(fb == dropped || fb == b_before, "B stays where it was dropped: {fb:?}");
        // Learned: the next try doesn't even arm a split that can't fit.
        let mut d = fx.grab(b);
        fx.move_to(&mut d, (t.right - 60, centre(t).1));
        fx.rest(&d, EDGE_DWELL_MS + 40);
        assert_eq!(frame(a), a_before);
        fx.release(d);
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
        tiling::on_win_event(EVENT_SYSTEM_MOVESIZESTART, a);
        unsafe {
            SetWindowPos(a as HWND, null_mut(), wr.left, wr.top, wr.width() + 80, wr.height(), SWP_NOZORDER | SWP_NOACTIVATE);
        }
        fx.tick((wr.right + 78, centre(fa).1), 16);
        let (la, lb) = (frame(a), frame(b));
        assert_eq!(la.right, fa.right + 80);
        assert_side_by_side(la, lb, gap());
        assert_eq!(lb.right, fb.right);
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
        fx.dock(b, a, 'R');
        let fa = frame(a);
        assert_eq!(frame(b).right, fx.work.right);
        // Near the left edge of the screen, but not on it (that's Windows Snap's).
        let mut d = fx.grab(c);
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
        fx.move_to(&mut d, (t.right - 80, centre(t).1));
        fx.rest(&d, EDGE_DWELL_MS + 40);
        assert!(unsafe { IsZoomed(a as HWND) } == 0, "A made way");
        assert!(overlay::highlight_rect().is_some());
        fx.move_to(&mut d, (centre(t).0, t.bottom + 400));
        fx.release(d);
        assert!(unsafe { IsZoomed(a as HWND) } != 0, "A is maximized again");
        assert!(crate::stack::remembered_place(a as HWND).is_none(), "nothing left behind on A");
    });
}
