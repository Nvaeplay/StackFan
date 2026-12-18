//! Acceptance tests for what picking a card from the fan does to real windows.
//!
//! Each test makes its own Win32 desktop (never shown, never switched to) and
//! its own top-level windows on it, sized differently from each other, then
//! calls `stack::bring_forward` the way the fan's `finish` does. Every
//! WM_WINDOWPOSCHANGING the windows get is recorded, so a size or place they
//! pass through on the way counts, not just where they end up. Nothing on the
//! user's desktop is touched.

use std::cell::RefCell;
use std::ptr::{null, null_mut};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::StationsAndDesktops::{CloseDesktop, CreateDesktopW, SetThreadDesktop};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, IsIconic, IsZoomed, SW_MAXIMIZE, SW_MINIMIZE, SWP_NOMOVE,
    SWP_NOSIZE, ShowWindow, WINDOWPOS, WM_WINDOWPOSCHANGING, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use crate::geom::Rect;
use crate::stack::{self, Pick, Place};
use crate::win::{self, wide};

static SERIAL: Mutex<()> = Mutex::new(());

const CLASS: &str = "StackFanPickTestWindow";

/// A move or resize a window was asked to make: its new window rect, with
/// `None` for the parts SWP_NOMOVE / SWP_NOSIZE left alone.
#[derive(Clone, Copy, Debug)]
struct Change {
    hwnd: isize,
    pos: Option<(i32, i32)>,
    size: Option<(i32, i32)>,
}

thread_local! {
    static CHANGES: RefCell<Vec<Change>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "system" fn test_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_WINDOWPOSCHANGING {
        let wp = unsafe { &*(lparam as *const WINDOWPOS) };
        let change = Change {
            hwnd: hwnd as isize,
            pos: (wp.flags & SWP_NOMOVE == 0).then_some((wp.x, wp.y)),
            size: (wp.flags & SWP_NOSIZE == 0).then_some((wp.cx, wp.cy)),
        };
        CHANGES.with_borrow_mut(|c| c.push(change));
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn on_hidden_desktop(name: &str, f: impl FnOnce(&mut Fx) + Send + 'static) {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let name = format!("StackFanPickTest-{}-{name}", std::process::id());
    let result = std::thread::spawn(move || unsafe {
        let desk = CreateDesktopW(wide(&name).as_ptr(), null(), null(), 0, 0x10000000 /* GENERIC_ALL */, null());
        assert!(!desk.is_null(), "couldn't make a hidden desktop");
        assert!(SetThreadDesktop(desk) != 0, "couldn't attach to the hidden desktop");
        win::register_class(GetModuleHandleW(null()), CLASS, Some(test_proc), null_mut());
        let mut fx = Fx { windows: Vec::new() };
        f(&mut fx);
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

struct Fx {
    windows: Vec<isize>,
}

fn r(left: i32, top: i32, w: i32, h: i32) -> Rect {
    Rect { left, top, right: left + w, bottom: top + h }
}

fn frame(h: isize) -> Rect {
    win::frame_bounds(h as HWND).expect("window frame")
}

fn window_rect(h: isize) -> Rect {
    win::window_rect(h as HWND).expect("window rect")
}

/// Index of `h` in the z-order, topmost first.
fn z(h: isize) -> usize {
    stack::windows_in_z_order().iter().position(|&w| w as isize == h).expect("window in z-order")
}

impl Fx {
    /// A resizable top-level window whose visible frame is `at`; later
    /// windows open above earlier ones.
    fn window(&mut self, title: &str, at: Rect) -> isize {
        let h = unsafe {
            CreateWindowExW(
                0,
                wide(CLASS).as_ptr(),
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
        assert!(stack::put(h as HWND, Place { frame: at, maximized: false }));
        self.windows.push(h);
        h
    }

    /// Picks `card` from a fan opened over `target`, as `finish` does, and
    /// returns every move or resize `card` was asked to make on the way.
    fn pick(&self, card: isize, target: isize, pick: Pick) -> Vec<Change> {
        CHANGES.with_borrow_mut(|c| c.clear());
        stack::bring_forward(card as HWND, target as HWND, pick);
        CHANGES.with_borrow_mut(|c| c.drain(..).filter(|c| c.hwnd == card).collect())
    }
}

/// A normal pick never moves or resizes the window, not even for a moment,
/// and brings it above the circled one.
fn assert_kept_own_frame(card: isize, target: isize, own: Rect, own_window: Rect, changes: &[Change]) {
    for c in changes {
        assert!(
            c.size.is_none_or(|s| s == (own_window.width(), own_window.height())),
            "picked window passed through another size: {c:?}, own {own_window:?}"
        );
        assert!(
            c.pos.is_none_or(|p| p == (own_window.left, own_window.top)),
            "picked window passed through another place: {c:?}, own {own_window:?}"
        );
    }
    assert_eq!(frame(card), own);
    assert!(z(card) < z(target), "picked window isn't above the circled one");
}

#[test]
fn normal_pick_keeps_own_frame_under_a_bigger_or_smaller_window() {
    on_hidden_desktop("keep", |fx| {
        // Both orders: a small window picked from under a big one, and a big
        // one from under a small one.
        for (card_at, target_at) in
            [(r(230, 200, 550, 350), r(100, 75, 900, 600)), (r(60, 40, 1100, 700), r(400, 300, 420, 260))]
        {
            let card = fx.window("card", card_at);
            let target = fx.window("target", target_at);
            let own_window = window_rect(card);
            let changes = fx.pick(card, target, Pick::KeepSize);
            assert_kept_own_frame(card, target, card_at, own_window, &changes);
            assert_eq!(frame(target), target_at, "the circled window moved");
        }
    });
}

#[test]
fn normal_pick_keeps_own_frame_at_negative_coordinates() {
    on_hidden_desktop("negative", |fx| {
        let card_at = r(-1440, -352, 700, 500);
        let card = fx.window("card", card_at);
        let target = fx.window("target", r(-1500, -400, 1200, 800));
        let own_window = window_rect(card);
        let changes = fx.pick(card, target, Pick::KeepSize);
        assert_kept_own_frame(card, target, card_at, own_window, &changes);
    });
}

#[test]
fn normal_pick_keeps_a_maximized_window_maximized() {
    on_hidden_desktop("maximized", |fx| {
        let card = fx.window("card", r(200, 150, 640, 480));
        unsafe { ShowWindow(card as HWND, SW_MAXIMIZE) };
        let target = fx.window("target", r(100, 75, 900, 600));
        let (own, own_window) = (frame(card), window_rect(card));
        let changes = fx.pick(card, target, Pick::KeepSize);
        assert_kept_own_frame(card, target, own, own_window, &changes);
        assert!(unsafe { IsZoomed(card as HWND) } != 0);
    });
}

#[test]
fn normal_pick_of_a_window_minimized_since_the_fan_opened_restores_its_own_frame() {
    on_hidden_desktop("minimized", |fx| {
        let card_at = r(300, 220, 500, 380);
        let card = fx.window("card", card_at);
        let own_window = window_rect(card);
        let target = fx.window("target", r(100, 75, 1000, 700));
        unsafe { ShowWindow(card as HWND, SW_MINIMIZE) };
        let changes = fx.pick(card, target, Pick::KeepSize);
        assert!(unsafe { IsIconic(card as HWND) } == 0);
        // Restoring passes through no size but its own (the minimized
        // icon's place aside, which is where it starts from).
        for c in changes.iter().filter(|c| c.size.is_some()) {
            assert_eq!(c.size, Some((own_window.width(), own_window.height())), "{c:?}");
        }
        assert_eq!(frame(card), card_at);
        assert!(z(card) < z(target));
    });
}

#[test]
fn shift_pick_takes_the_circled_windows_frame_directly() {
    on_hidden_desktop("shift", |fx| {
        for (card_at, target_at) in
            [(r(230, 200, 550, 350), r(100, 75, 900, 600)), (r(60, 40, 1100, 700), r(400, 300, 420, 260))]
        {
            let card = fx.window("card", card_at);
            let target = fx.window("target", target_at);
            let target_window = window_rect(target);
            let changes = fx.pick(card, target, Pick::TakePlace);
            assert_eq!(frame(card), target_at);
            assert!(z(card) < z(target));
            // Straight to the circled window's size: nothing in between. (The
            // test windows share one class, so their invisible borders match.)
            for c in changes.iter().filter(|c| c.size.is_some()) {
                assert_eq!(c.size, Some((target_window.width(), target_window.height())), "{c:?}");
            }
            assert!(changes.iter().any(|c| c.size.is_some()), "shift pick never resized");
            // Its own place is kept for later.
            assert_eq!(stack::remembered_place(card as HWND).map(|(p, _)| p.frame), Some(card_at));
        }
    });
}
