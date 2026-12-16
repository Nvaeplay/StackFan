//! The workspace runtime (`workspace::Workspaces`) driving a fake desktop:
//! splits, file manager answers, pairing, focus, step out and end, checked
//! against every window's real frame, including windows that must never move
//! (neighbours in other zones, on another monitor, on another desktop).
//! Windows here are plain data; nothing is shown, focused or moved.

use crate::explorer_shell::{FolderCheck, Opened, Provider, Source, WindowId};
use crate::geom::Rect;
use crate::stack::Place;
use crate::workspace::{Desk, Refused, Split, Workspaces};

type Win = WindowId;

fn r(left: i32, top: i32, w: i32, h: i32) -> Rect {
    Rect { left, top, right: left + w, bottom: top + h }
}

fn wid(hwnd: usize, pid: u32) -> Win {
    WindowId { hwnd: hwnd as _, pid, tid: pid + 1 }
}

#[derive(Clone, Debug)]
struct FakeWin {
    id: Win,
    alive: bool,
    frame: Rect,
    maximized: bool,
    minimized: bool,
    monitor: isize,
    current_desktop: bool,
    /// Smallest frame the app accepts, like WM_GETMINMAXINFO.
    min: (i32, i32),
    /// put() fails, like an elevated window.
    refuses: bool,
    /// The file manager this window belongs to, if it is one.
    manager: Option<Provider>,
}

#[derive(Clone, Debug, PartialEq)]
enum Ev {
    Put(Win, Rect),
    Raise(Win),
    Activate(Win),
    Open(u32, Win, Provider),
    Cancel(u32),
}

struct FakeDesk {
    wins: Vec<FakeWin>,
    /// (monitor id, work area)
    monitors: Vec<(isize, Rect)>,
    events: Vec<Ev>,
    next_request: u32,
    /// put() calls left before every further one fails; None = unlimited.
    puts_left: Option<usize>,
}

impl FakeDesk {
    fn new() -> FakeDesk {
        FakeDesk {
            wins: Vec::new(),
            // A 2560x1440 landscape with a 48 px taskbar, and a portrait one to its left.
            monitors: vec![(1, r(0, 0, 2560, 1392)), (2, r(-1440, -352, 1440, 2512))],
            events: Vec::new(),
            next_request: 1,
            puts_left: None,
        }
    }

    fn add(&mut self, id: Win, frame: Rect, monitor: isize, manager: Option<Provider>) -> Win {
        self.wins.push(FakeWin {
            id,
            alive: true,
            frame,
            maximized: false,
            minimized: false,
            monitor,
            current_desktop: true,
            min: (120, 80),
            refuses: false,
            manager,
        });
        id
    }

    fn get(&self, w: Win) -> Option<&FakeWin> {
        self.wins.iter().rev().find(|f| f.id == w && f.alive)
    }

    fn get_mut(&mut self, w: Win) -> Option<&mut FakeWin> {
        self.wins.iter_mut().rev().find(|f| f.id == w && f.alive)
    }

    fn frame(&self, w: Win) -> Rect {
        self.get(w).expect("window alive").frame
    }

    fn puts_to(&self, w: Win) -> usize {
        self.events.iter().filter(|e| matches!(e, Ev::Put(x, _) if *x == w)).count()
    }

    fn requests(&self) -> Vec<u32> {
        self.events.iter().filter_map(|e| if let Ev::Open(id, ..) = e { Some(*id) } else { None }).collect()
    }

    fn last_activated(&self) -> Option<Win> {
        self.events.iter().rev().find_map(|e| if let Ev::Activate(w) = e { Some(*w) } else { None })
    }

    fn alive_count(&self) -> usize {
        self.wins.iter().filter(|f| f.alive).count()
    }
}

impl Desk for FakeDesk {
    fn alive(&self, w: Win) -> bool {
        self.get(w).is_some()
    }

    fn place_of(&self, w: Win) -> Option<Place> {
        self.get(w).map(|f| Place { frame: f.frame, maximized: f.maximized })
    }

    fn minimized(&self, w: Win) -> bool {
        self.get(w).is_some_and(|f| f.minimized)
    }

    fn put(&mut self, w: Win, p: Place) -> bool {
        self.events.push(Ev::Put(w, p.frame));
        if let Some(n) = self.puts_left.as_mut() {
            if *n == 0 {
                return false;
            }
            *n -= 1;
        }
        let monitors = self.monitors.clone();
        let Some(f) = self.get_mut(w) else { return false };
        if f.refuses {
            return false;
        }
        // The app keeps its top-left but won't shrink below its minimum.
        let mut frame = p.frame;
        frame.right = frame.right.max(frame.left + f.min.0);
        frame.bottom = frame.bottom.max(frame.top + f.min.1);
        f.frame = frame;
        f.maximized = p.maximized;
        f.minimized = false;
        if let Some((m, _)) = monitors.iter().find(|(_, wa)| !wa.intersect(&frame).is_empty()) {
            f.monitor = *m;
        }
        true
    }

    fn work_area(&self, w: Win) -> Option<Rect> {
        let m = self.get(w)?.monitor;
        self.monitors.iter().find(|(id, _)| *id == m).map(|(_, wa)| *wa)
    }

    fn monitor(&self, w: Win) -> Option<isize> {
        self.get(w).map(|f| f.monitor)
    }

    fn on_current_desktop(&self, w: Win) -> Option<bool> {
        self.get(w).map(|f| f.current_desktop)
    }

    fn classify(&self, w: Win) -> Option<Source> {
        let f = self.get(w)?;
        Some(match f.manager {
            Some(p) => Source::Manager(p),
            None => Source::App,
        })
    }

    fn dpi(&self, w: Win) -> u32 {
        if self.get(w).is_some_and(|f| f.monitor == 2) { 192 } else { 96 }
    }

    fn raise(&mut self, w: Win) {
        self.events.push(Ev::Raise(w));
    }

    fn activate(&mut self, w: Win) {
        self.events.push(Ev::Activate(w));
    }

    fn open_manager(&mut self, source: Win, provider: Provider) -> u32 {
        let id = self.next_request;
        self.next_request += 1;
        self.events.push(Ev::Open(id, source, provider));
        id
    }

    fn cancel_open(&mut self, id: u32) {
        self.events.push(Ev::Cancel(id));
    }
}

// The shell adapter's result, built in one place so a rename there is a
// one-line change here.
fn opened(w: Win) -> Opened {
    Opened::Window { window: w, folder: FolderCheck::Confirmed }
}

/// A FancyZones-like slot: the right zone of three on monitor 1, odd sized.
const SLOT: Rect = Rect { left: 1707, top: 0, right: 2560, bottom: 1392 };

struct World {
    ws: Workspaces<FakeDesk>,
    /// Windows that aren't part of the arrangement and must never move.
    bystanders: Vec<(Win, Rect)>,
    next_hwnd: usize,
}

impl World {
    fn new() -> World {
        let mut desk = FakeDesk::new();
        // Neighbours in the other zones, on the other monitor and on another desktop.
        let mut bystanders = Vec::new();
        for (h, frame, mon, current) in [
            (0x900, r(0, 0, 853, 1392), 1, true),
            (0x904, r(853, 0, 854, 1392), 1, true),
            (0x908, r(-1440, -352, 1440, 1256), 2, true),
            (0x90c, SLOT, 1, false),
        ] {
            let w = desk.add(wid(h, h as u32), frame, mon, Some(Provider::Explorer));
            desk.get_mut(w).unwrap().current_desktop = current;
            bystanders.push((w, frame));
        }
        World { ws: Workspaces::new(desk, Provider::Explorer), bystanders, next_hwnd: 0x1000 }
    }

    fn desk(&mut self) -> &mut FakeDesk {
        &mut self.ws.desk
    }

    fn app(&mut self, frame: Rect) -> Win {
        let h = self.fresh();
        self.desk().add(wid(h, 7000 + h as u32), frame, 1, None)
    }

    fn fresh(&mut self) -> usize {
        self.next_hwnd += 4;
        self.next_hwnd
    }

    /// A new Explorer window appearing wherever Windows puts it (cascaded,
    /// over the other zone), as the shell would report it.
    fn new_explorer(&mut self) -> Win {
        let h = self.fresh();
        // All Explorer windows share one explorer.exe process.
        self.desk().add(wid(h, 4242), r(200 + h as i32 % 97, 150, 1100, 700), 1, Some(Provider::Explorer))
    }

    /// split, then the shell answering with a fresh Explorer window.
    fn split_and_open(&mut self, w: Win, how: Split) -> Win {
        let id = self.ws.split(w, how).expect("split accepted");
        assert_eq!(self.ws.desk.requests().last(), Some(&id));
        let e = self.new_explorer();
        self.ws.on_opened(id, opened(e)).expect("window adopted");
        e
    }

    fn cells(&self, w: Win) -> Vec<(Win, Rect)> {
        self.ws.arrangement(w).expect("in a workspace")
    }

    fn assert_bystanders_untouched(&self) {
        for (w, frame) in &self.bystanders {
            assert_eq!(self.ws.desk.puts_to(*w), 0, "bystander {w:?} was moved");
            assert_eq!(self.ws.desk.get(*w).unwrap().frame, *frame);
        }
    }
}

/// The cells tile `root` exactly: inside it, no overlaps, nothing left over,
/// and each window's real frame is its cell.
fn assert_tiles(world: &World, cells: &[(Win, Rect)], root: Rect) {
    let mut area = 0i64;
    for (i, (w, c)) in cells.iter().enumerate() {
        assert!(!c.is_empty(), "{w:?} has an empty cell");
        assert_eq!(c.intersect(&root), *c, "{w:?} cell {c:?} leaves the root {root:?}");
        for (v, d) in &cells[i + 1..] {
            assert!(c.intersect(d).is_empty(), "{w:?} {c:?} overlaps {v:?} {d:?}");
        }
        assert_eq!(world.ws.desk.frame(*w), *c, "{w:?} isn't where its cell is");
        area += c.area();
    }
    assert_eq!(area, root.area(), "cells leave a gap in the root");
}

fn cell_of(cells: &[(Win, Rect)], w: Win) -> Rect {
    cells.iter().find(|(x, _)| *x == w).map(|(_, c)| *c).expect("member")
}

// 1, 2, 3: three levels, same-folder Explorer windows, an app anchor in a slot.

#[test]
fn three_levels_of_splits_tile_the_anchors_slot() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let a = world.split_and_open(editor, Split::SideBySide);
    let b = world.split_and_open(a, Split::TopBottom);
    let c = world.split_and_open(b, Split::SideBySide);
    let cells = world.cells(editor);
    assert_eq!(cells.len(), 4);
    assert_tiles(&world, &cells, SLOT);
    let (ce, ca, cb, cc) = (cell_of(&cells, editor), cell_of(&cells, a), cell_of(&cells, b), cell_of(&cells, c));
    assert!(ce.right <= ca.left, "editor left of the Explorer half");
    assert!(ca.bottom <= cb.top && ca.bottom <= cc.top, "second split is top and bottom");
    assert!(cb.right <= cc.left && cb.top == cc.top, "third split is side by side inside the bottom");
    // Odd widths: 853 split in two can't be even; no pixel lost either way.
    assert_eq!(ce.width() + ca.width(), SLOT.width());
    world.assert_bystanders_untouched();
}

#[test]
fn two_explorer_windows_on_one_folder_stay_distinct() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let a = world.split_and_open(editor, Split::SideBySide);
    let b = world.split_and_open(a, Split::TopBottom);
    // Same process, same folder, same title: only the handle tells them apart.
    assert_eq!(a.pid, b.pid);
    assert_ne!(a, b);
    let cells = world.cells(a);
    assert_ne!(cell_of(&cells, a), cell_of(&cells, b));
    assert!(world.ws.focus(b).is_ok());
    assert_eq!(world.ws.desk.frame(b), SLOT);
    assert_eq!(world.ws.desk.last_activated(), Some(b));
}

#[test]
fn an_app_anchor_keeps_its_fancyzones_slot_as_the_root() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let wa = world.ws.desk.work_area(editor).unwrap();
    assert_ne!(SLOT, wa);
    let a = world.split_and_open(editor, Split::SideBySide);
    let cells = world.cells(editor);
    assert_tiles(&world, &cells, SLOT);
    assert!(cell_of(&cells, a).left >= SLOT.left, "Explorer pulled into the slot from where it opened");
    world.assert_bystanders_untouched();
}

#[test]
fn a_maximized_anchor_uses_its_monitors_work_area() {
    let mut world = World::new();
    let wa = world.ws.desk.monitors[0].1;
    let editor = world.app(wa);
    world.desk().get_mut(editor).unwrap().maximized = true;
    world.split_and_open(editor, Split::SideBySide);
    let cells = world.cells(editor);
    assert_tiles(&world, &cells, wa);
    assert!(!world.ws.desk.get(editor).unwrap().maximized, "a split member isn't left maximized");
}

// 4: minimum sizes.

#[test]
fn a_split_too_small_to_use_is_refused_before_opening_explorer() {
    let mut world = World::new();
    let editor = world.app(r(100, 100, 230, 150));
    assert!(world.ws.split(editor, Split::SideBySide).is_err());
    assert!(world.ws.desk.requests().is_empty(), "no Explorer opened for a refused split");
    assert_eq!(world.ws.desk.puts_to(editor), 0);
}

#[test]
fn an_app_minimum_size_never_pushes_a_window_out_of_the_slot() {
    // 700 px of editor plus a 160 DIP Explorer is more than the 853 px slot:
    // refused once the window is there (no way to know the editor's minimum
    // before), everything put back. A 600 px minimum fits.
    for (min_w, fits) in [(700, false), (600, true)] {
        let mut world = World::new();
        let editor = world.app(SLOT);
        world.desk().get_mut(editor).unwrap().min = (min_w, 400);
        let id = world.ws.split(editor, Split::SideBySide).unwrap();
        let a = world.new_explorer();
        let a_frame = world.ws.desk.frame(a);
        let got = world.ws.on_opened(id, opened(a));
        assert_eq!(got.is_ok(), fits, "min {min_w}: {got:?}");
        if fits {
            let cells = world.cells(editor);
            assert_tiles(&world, &cells, SLOT);
            assert!(cell_of(&cells, editor).width() >= min_w);
        } else {
            assert_eq!(world.ws.desk.frame(editor), SLOT, "anchor not restored");
            assert_eq!(world.ws.desk.frame(a), a_frame, "Explorer not put back");
            assert!(world.ws.desk.alive(a));
            assert!(world.ws.arrangement(editor).is_none());
        }
        world.assert_bystanders_untouched();
    }
}

#[test]
fn an_explorer_that_cant_fit_rolls_the_split_back() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    world.desk().get_mut(editor).unwrap().min = (600, 400);
    world.ws.split(editor, Split::SideBySide).unwrap();
    let id = world.ws.desk.requests()[0];
    let e = world.new_explorer();
    world.desk().get_mut(e).unwrap().min = (600, 400);
    let before_e = world.ws.desk.frame(e);
    let _ = world.ws.on_opened(id, opened(e));
    // 600 + 600 > 853: no layout fits.
    assert!(world.ws.arrangement(editor).is_none(), "an overflowing split was kept");
    assert_eq!(world.ws.desk.frame(editor), SLOT, "anchor restored");
    let ef = world.ws.desk.get(e).expect("the new Explorer is never closed");
    assert_eq!(ef.frame, before_e, "the new Explorer was left half placed");
}

// 5: other monitors and desktops.

#[test]
fn an_explorer_opening_on_another_monitor_is_brought_into_the_slot() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    world.ws.split(editor, Split::SideBySide).unwrap();
    let id = world.ws.desk.requests()[0];
    let e = world.new_explorer();
    world.desk().get_mut(e).unwrap().monitor = 2;
    world.desk().get_mut(e).unwrap().frame = r(-1200, 100, 900, 700);
    let _ = world.ws.on_opened(id, opened(e));
    assert_tiles(&world, &world.cells(editor), SLOT);
}

#[test]
fn an_explorer_opening_on_another_desktop_is_not_adopted() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    world.ws.split(editor, Split::SideBySide).unwrap();
    let id = world.ws.desk.requests()[0];
    let e = world.new_explorer();
    world.desk().get_mut(e).unwrap().current_desktop = false;
    let _ = world.ws.on_opened(id, opened(e));
    assert_eq!(world.ws.desk.puts_to(e), 0, "moved a window on another desktop");
    assert_eq!(world.ws.desk.frame(editor), SLOT);
}

#[test]
fn a_member_on_another_desktop_is_kept_but_never_moved() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let a = world.split_and_open(editor, Split::SideBySide);
    let b = world.split_and_open(a, Split::TopBottom);
    world.desk().get_mut(b).unwrap().current_desktop = false;
    let puts = world.ws.desk.puts_to(b);
    assert!(world.ws.focus(a).is_ok());
    let _ = world.ws.root(a);
    let _ = world.ws.end(a);
    assert_eq!(world.ws.desk.puts_to(b), puts, "moved a member on another desktop");
    world.assert_bystanders_untouched();
}

#[test]
fn a_member_dragged_to_another_monitor_leaves_and_its_sibling_takes_its_space() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let a = world.split_and_open(editor, Split::SideBySide);
    let b = world.split_and_open(a, Split::TopBottom);
    let away = r(-1300, 0, 800, 600);
    {
        let f = world.desk().get_mut(b).unwrap();
        f.monitor = 2;
        f.frame = away;
    }
    world.ws.prune();
    let cells = world.cells(editor);
    assert!(cells.iter().all(|(w, _)| *w != b));
    let _ = world.ws.root(editor);
    assert_tiles(&world, &world.cells(editor), SLOT);
    assert_eq!(world.ws.desk.frame(b), away, "the dragged-away window stays where the user put it");
}

// 6: closed windows and reused handles.

#[test]
fn a_closed_member_leaves_and_its_sibling_fills_the_gap() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let a = world.split_and_open(editor, Split::SideBySide);
    let b = world.split_and_open(a, Split::TopBottom);
    world.desk().get_mut(b).unwrap().alive = false;
    world.ws.prune();
    let _ = world.ws.root(editor);
    let cells = world.cells(editor);
    assert_eq!(cells.len(), 2);
    assert_tiles(&world, &cells, SLOT);
    assert!(cells.iter().any(|(w, _)| *w == a));
}

#[test]
fn a_reused_handle_is_never_moved() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let a = world.split_and_open(editor, Split::SideBySide);
    world.desk().get_mut(a).unwrap().alive = false;
    // An unrelated app gets the same HWND value.
    let stranger = WindowId { hwnd: a.hwnd, pid: 31337, tid: 31338 };
    let stranger_frame = r(50, 60, 700, 500);
    world.desk().add(stranger, stranger_frame, 1, None);
    world.ws.prune();
    let _ = world.ws.root(editor);
    let _ = world.ws.focus(editor);
    let _ = world.ws.step_out(editor);
    let _ = world.ws.end(editor);
    assert_eq!(world.ws.desk.puts_to(stranger), 0, "moved a window that reused a member's handle");
    assert_eq!(world.ws.desk.frame(stranger), stranger_frame);
}

#[test]
fn a_closed_anchor_leaves_the_explorers_arranged_and_end_is_safe() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let a = world.split_and_open(editor, Split::SideBySide);
    let b = world.split_and_open(a, Split::TopBottom);
    world.desk().get_mut(editor).unwrap().alive = false;
    world.ws.prune();
    let _ = world.ws.root(a);
    assert_tiles(&world, &world.cells(a), SLOT);
    let _ = world.ws.end(b);
    assert!(world.ws.desk.alive(a) && world.ws.desk.alive(b));
}

// 7: the shell answering late, twice, ambiguously or not at all.

#[test]
fn nothing_moves_until_explorer_arrives() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    world.ws.split(editor, Split::SideBySide).unwrap();
    assert_eq!(world.ws.desk.puts_to(editor), 0);
    assert_eq!(world.ws.desk.frame(editor), SLOT);
}

#[test]
fn unclear_shell_answers_adopt_nothing() {
    for answer in [Opened::Tab { frame: wid(0x900, 0x900) }, Opened::Ambiguous, Opened::Unsupported, Opened::TimedOut, Opened::Failed, Opened::Cancelled] {
        let mut world = World::new();
        let editor = world.app(SLOT);
        world.ws.split(editor, Split::SideBySide).unwrap();
        let id = world.ws.desk.requests()[0];
        let label = format!("{answer:?}");
        let _ = world.ws.on_opened(id, answer);
        let moved = world.ws.desk.events.iter().filter(|e| matches!(e, Ev::Put(..))).count();
        assert_eq!(moved, 0, "{label}: a window moved");
        assert!(world.ws.arrangement(editor).is_none_or(|c| c.len() == 1), "{label}: a window was adopted");
        // The leaf can be split again afterwards.
        assert!(world.ws.split(editor, Split::SideBySide).is_ok(), "{label}: anchor stuck pending");
    }
}

#[test]
fn late_unknown_and_repeated_answers_are_ignored() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let a = world.split_and_open(editor, Split::SideBySide);
    let snapshot: Vec<_> = world.ws.desk.wins.iter().map(|f| (f.id, f.frame)).collect();
    let stray = world.new_explorer();
    let _ = world.ws.on_opened(1, opened(stray)); // repeated id
    let _ = world.ws.on_opened(999, opened(stray)); // never asked
    assert_eq!(world.ws.desk.puts_to(stray), 0);
    for (w, f) in snapshot {
        assert_eq!(world.ws.desk.get(w).map(|x| x.frame), Some(f));
    }
    assert_eq!(world.cells(a).len(), 2);
}

#[test]
fn an_answer_naming_an_existing_window_is_not_adopted() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let a = world.split_and_open(editor, Split::SideBySide);
    // The shell hands back a window that is already a member.
    world.ws.split(a, Split::TopBottom).unwrap();
    let id = *world.ws.desk.requests().last().unwrap();
    let _ = world.ws.on_opened(id, opened(editor));
    assert_eq!(world.cells(editor).len(), 2, "a member was adopted twice");
}

#[test]
fn a_second_split_while_one_is_pending_is_refused() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    world.ws.split(editor, Split::SideBySide).unwrap();
    assert!(world.ws.split(editor, Split::TopBottom).is_err());
    assert_eq!(world.ws.desk.requests().len(), 1);
}

#[test]
fn ending_with_a_request_pending_cancels_it_and_ignores_the_late_window() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let a = world.split_and_open(editor, Split::SideBySide);
    world.ws.split(a, Split::TopBottom).unwrap();
    let id = *world.ws.desk.requests().last().unwrap();
    let _ = world.ws.end(editor);
    assert!(world.ws.desk.events.contains(&Ev::Cancel(id)), "pending Explorer request not cancelled");
    let late = world.new_explorer();
    let late_frame = world.ws.desk.frame(late);
    let _ = world.ws.on_opened(id, opened(late));
    assert_eq!(world.ws.desk.frame(late), late_frame);
    assert!(world.ws.desk.alive(late));
}

// 8: failure midway.

#[test]
fn a_refused_move_puts_every_touched_window_back() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let a = world.split_and_open(editor, Split::SideBySide);
    let before: Vec<_> = [editor, a].iter().map(|w| (*w, world.ws.desk.frame(*w))).collect();
    let layout_before = world.cells(editor);
    world.ws.split(a, Split::TopBottom).unwrap();
    let id = *world.ws.desk.requests().last().unwrap();
    let b = world.new_explorer();
    let b_frame = world.ws.desk.frame(b);
    // The first move works, the second is refused, restores work again.
    world.desk().get_mut(b).unwrap().refuses = true;
    let _ = world.ws.on_opened(id, opened(b));
    for (w, f) in &before {
        assert_eq!(world.ws.desk.frame(*w), *f, "{w:?} not restored");
    }
    assert_eq!(world.cells(editor), layout_before);
    assert!(world.ws.desk.alive(b), "the new Explorer was closed");
    assert_eq!(world.ws.desk.frame(b), b_frame);
}

#[test]
fn an_anchor_that_refuses_to_move_leaves_nothing_half_done() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    world.desk().get_mut(editor).unwrap().refuses = true;
    if world.ws.split(editor, Split::SideBySide).is_ok() {
        let id = world.ws.desk.requests()[0];
        let e = world.new_explorer();
        let ef = world.ws.desk.frame(e);
        let _ = world.ws.on_opened(id, opened(e));
        assert!(world.ws.desk.alive(e));
        assert_eq!(world.ws.desk.frame(e), ef, "Explorer left half placed");
    }
    assert_eq!(world.ws.desk.frame(editor), SLOT);
    assert!(world.ws.arrangement(editor).is_none_or(|c| c.len() == 1));
}

// 9: focus, step out, root.

#[test]
fn focus_step_out_and_root_come_back_to_the_exact_layout() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let a = world.split_and_open(editor, Split::SideBySide);
    let b = world.split_and_open(a, Split::TopBottom);
    let c = world.split_and_open(b, Split::SideBySide);
    let full = world.cells(editor);

    assert!(world.ws.focus(c).is_ok());
    assert_eq!(world.ws.desk.frame(c), SLOT, "focused leaf fills the root");
    assert_eq!(world.ws.desk.last_activated(), Some(c));

    // One step: c and b share the bottom pair's region, laid out over the root.
    assert!(world.ws.step_out(c).is_ok());
    let (fb, fc) = (world.ws.desk.frame(b), world.ws.desk.frame(c));
    assert_eq!(fb.union(&fc), SLOT);
    assert!(fb.intersect(&fc).is_empty());
    // Two: the Explorer half (a over b|c).
    assert!(world.ws.step_out(c).is_ok());
    assert_eq!(world.ws.desk.frame(a).union(&world.ws.desk.frame(b)).union(&world.ws.desk.frame(c)), SLOT);
    // Three: everything; then no further.
    assert!(world.ws.step_out(c).is_ok());
    assert!(!world.ws.step_out(c).is_ok());
    assert_eq!(world.cells(editor), full);
    assert_tiles(&world, &full, SLOT);
    assert_eq!(world.ws.desk.last_activated(), Some(c), "activation stays on the leaf last focused");

    assert!(world.ws.focus(editor).is_ok());
    assert!(world.ws.root(editor).is_ok());
    assert_eq!(world.cells(editor), full);
    assert_tiles(&world, &full, SLOT);
    world.assert_bystanders_untouched();
}

// 10: ending keeps every window and the user's places.

#[test]
fn ending_closes_nothing_and_gives_every_window_its_place_back() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let id = world.ws.split(editor, Split::SideBySide).unwrap();
    let a = world.new_explorer();
    let a_opened = world.ws.desk.frame(a);
    world.ws.on_opened(id, opened(a)).unwrap();
    let b = world.split_and_open(a, Split::TopBottom);
    let alive = world.ws.desk.alive_count();
    assert!(world.ws.focus(b).is_ok());
    assert!(world.ws.end(b).is_ok());
    assert_eq!(world.ws.desk.alive_count(), alive, "a window was closed");
    assert_eq!(world.ws.desk.frame(editor), SLOT);
    assert_eq!(world.ws.desk.frame(a), a_opened, "an opened manager goes back to where it opened");
    assert!(world.ws.desk.alive(b));
    assert!(world.ws.arrangement(editor).is_none());
    assert!(world.ws.end(b).is_err(), "ending twice does nothing");
    world.assert_bystanders_untouched();
}

#[test]
fn ending_leaves_a_minimized_member_alone() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let a = world.split_and_open(editor, Split::SideBySide);
    world.desk().get_mut(a).unwrap().minimized = true;
    let puts = world.ws.desk.puts_to(a);
    let _ = world.ws.end(editor);
    assert_eq!(world.ws.desk.puts_to(a), puts);
    assert!(world.ws.desk.get(a).unwrap().minimized);
}

/// A member the user moved within the slot stays a member and is put back
/// in its cell by the next navigation, including "whole workspace" while the
/// whole workspace is already shown.
#[test]
#[ignore = "QA finding: root()/step_out() with nothing further to show return Err(NotMember) and re-lay out nothing"]
fn a_member_resized_by_the_user_is_relaid_out_on_the_next_step() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let a = world.split_and_open(editor, Split::SideBySide);
    world.desk().get_mut(a).unwrap().frame = r(1900, 40, 500, 500);
    world.ws.prune();
    assert!(world.ws.is_member(a));
    let got = world.ws.root(editor);
    assert_ne!(got, Err(Refused::NotMember), "a member is told it isn't in a workspace");
    assert_tiles(&world, &world.cells(editor), SLOT);
}

/// Today's behavior behind the ignored test above, pinned so a change shows.
#[test]
fn showing_the_whole_workspace_when_it_already_is_says_not_a_member() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    world.split_and_open(editor, Split::SideBySide);
    assert_eq!(world.ws.root(editor), Err(Refused::NotMember));
    assert_eq!(world.ws.step_out(editor), Err(Refused::NotMember));
}

/// The first split of a window is still pending (no workspace yet); the
/// user gives up. Nothing may stay Busy forever.
#[test]
#[ignore = "QA finding: end() on a window whose first split is pending is NotMember; nothing cancels it"]
fn a_pending_first_split_can_be_given_up() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let id = world.ws.split(editor, Split::SideBySide).unwrap();
    let _ = world.ws.end(editor);
    assert!(world.ws.desk.events.contains(&Ev::Cancel(id)), "the pending open wasn't cancelled");
    assert!(!world.ws.is_busy(), "still busy after giving up");
}

/// A shell result that never comes (lost notify message, worker gone).
#[test]
fn a_result_that_never_comes_leaves_every_split_busy() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    world.ws.split(editor, Split::SideBySide).unwrap();
    let other = world.app(r(0, 0, 853, 1392));
    for _ in 0..3 {
        world.ws.prune();
    }
    assert_eq!(world.ws.split(other, Split::SideBySide), Err(Refused::Busy));
    let h = world.fresh();
    let third = world.desk().add(wid(h, 6000), r(0, 0, 500, 500), 1, None);
    assert_eq!(world.ws.pair(other, third, Split::SideBySide), Err(Refused::Busy));
}

/// A shell answer naming a window that was already open but isn't in any
/// workspace (the shell's before/after check got it wrong) is laid out, and
/// goes back to its own place when the workspace ends.
#[test]
fn a_window_wrongly_named_by_the_shell_gets_its_place_back_on_end() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let id = world.ws.split(editor, Split::SideBySide).unwrap();
    let (mine, mine_frame) = world.bystanders[1];
    world.ws.on_opened(id, opened(mine)).unwrap();
    world.ws.end(editor).unwrap();
    assert_eq!(world.ws.desk.frame(mine), mine_frame);
    assert_eq!(world.ws.desk.frame(editor), SLOT);
}

// Providers: which file manager a split opens.

fn opened_with(world: &World) -> Vec<Provider> {
    world.ws.desk.events.iter().filter_map(|e| if let Ev::Open(_, _, p) = e { Some(*p) } else { None }).collect()
}

#[test]
fn a_file_manager_window_splits_with_its_own_manager() {
    for p in Provider::ALL {
        let mut world = World::new();
        let h = world.fresh();
        let lister = world.desk().add(wid(h, 5000), SLOT, 1, Some(p));
        world.ws.split(lister, Split::SideBySide).unwrap();
        assert_eq!(opened_with(&world), vec![p], "{p:?} source opened another manager");
    }
}

#[test]
fn an_app_window_splits_with_the_preferred_manager() {
    for p in Provider::ALL {
        let mut world = World::new();
        set_preference(&mut world, Some(p));
        let editor = world.app(SLOT);
        world.ws.split(editor, Split::SideBySide).unwrap();
        assert_eq!(opened_with(&world), vec![p]);
    }
    let mut world = World::new();
    set_preference(&mut world, None);
    let editor = world.app(SLOT);
    world.ws.split(editor, Split::SideBySide).unwrap();
    assert_eq!(opened_with(&world), vec![Provider::Explorer], "no preference: Explorer");
}

#[test]
fn an_unsupported_or_failed_manager_doesnt_fall_back_silently() {
    for answer in [Opened::Unsupported, Opened::Failed, Opened::Ambiguous] {
        let mut world = World::new();
        set_preference(&mut world, Some(Provider::Arke));
        let editor = world.app(SLOT);
        world.ws.split(editor, Split::SideBySide).unwrap();
        let _ = world.ws.on_opened(1, answer);
        assert_eq!(opened_with(&world), vec![Provider::Arke], "{answer:?}: tried another manager");
        assert_eq!(world.ws.desk.frame(editor), SLOT, "{answer:?}: anchor moved");
        world.assert_bystanders_untouched();
    }
}

#[test]
fn a_new_window_from_a_forwarding_single_instance_manager_is_adopted() {
    // Directory Opus / Total Commander / Files hand the request to their
    // running process: the new window has an old pid. It's still new.
    let mut world = World::new();
    let h = world.fresh();
    let lister = world.desk().add(wid(h, 5000), SLOT, 1, Some(Provider::DirectoryOpus));
    world.ws.split(lister, Split::SideBySide).unwrap();
    let h = world.fresh();
    let second = world.desk().add(wid(h, 5000), r(10, 10, 900, 600), 1, Some(Provider::DirectoryOpus));
    let _ = world.ws.on_opened(1, opened(second));
    assert_tiles(&world, &world.cells(lister), SLOT);
}

// Pairing with a window the user picked (no file manager launched).

#[test]
fn pairing_with_an_open_window_tiles_both_and_end_restores_both() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let other_place = r(-1300, 100, 900, 800);
    let h = world.fresh();
    let other = world.desk().add(wid(h, 6000), other_place, 2, None);
    world.ws.pair(editor, other, Split::TopBottom).expect("pair accepted");
    assert!(world.ws.desk.requests().is_empty(), "pair launched a file manager");
    let cells = world.cells(editor);
    assert_tiles(&world, &cells, SLOT);
    assert!(cell_of(&cells, editor).bottom <= cell_of(&cells, other).top);
    assert!(world.ws.end(editor).is_ok());
    assert_eq!(world.ws.desk.frame(editor), SLOT);
    assert_eq!(world.ws.desk.frame(other), other_place, "paired window not given its own place back");
    world.assert_bystanders_untouched();
}

#[test]
fn pairing_refuses_members_strangers_on_other_desktops_and_itself() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    let a = world.split_and_open(editor, Split::SideBySide);
    assert!(world.ws.pair(a, editor, Split::TopBottom).is_err(), "paired with a member");
    assert!(world.ws.pair(a, a, Split::TopBottom).is_err(), "paired with itself");
    let elsewhere = world.bystanders[3].0;
    assert!(world.ws.pair(a, elsewhere, Split::TopBottom).is_err(), "paired across desktops");
    let h = world.fresh();
    let gone = world.desk().add(wid(h, 6100), r(0, 0, 500, 500), 1, None);
    world.desk().get_mut(gone).unwrap().alive = false;
    assert!(world.ws.pair(a, gone, Split::TopBottom).is_err(), "paired with a closed window");
    assert_eq!(world.cells(editor).len(), 2);
    world.assert_bystanders_untouched();
}

#[test]
fn pairing_while_a_manager_is_opening_is_refused() {
    let mut world = World::new();
    let editor = world.app(SLOT);
    world.ws.split(editor, Split::SideBySide).unwrap();
    let h = world.fresh();
    let other = world.desk().add(wid(h, 6000), r(0, 0, 700, 700), 1, None);
    assert!(world.ws.pair(editor, other, Split::TopBottom).is_err());
    assert_eq!(world.ws.desk.puts_to(other), 0);
}

fn set_preference(world: &mut World, p: Option<Provider>) {
    world.ws.preferred = p.unwrap_or(Provider::Explorer);
}
