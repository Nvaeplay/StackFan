//! Workspaces against a made-up desktop: a 1920x1040 work area with a
//! FancyZones-like right half zone.

use super::*;

#[derive(Clone)]
struct FakeWin {
    id: Win,
    place: Place,
    min: (i32, i32),
    alive: bool,
    minimized: bool,
    here: bool,
    monitor: isize,
    refuse: bool,
    source: Option<Source>,
}

#[derive(Default)]
struct FakeDesk {
    wins: Vec<FakeWin>,
    opens: Vec<(u32, Win, Provider)>,
    cancels: Vec<u32>,
    activated: Vec<Win>,
    puts: usize,
    /// Installed file managers, if not all.
    only: Option<Vec<Provider>>,
}

const WORK: Rect = Rect { left: 0, top: 0, right: 1920, bottom: 1040 };

fn id(n: usize) -> Win {
    WindowId { hwnd: (0x1000 + n * 16) as HWND, pid: 7, tid: n as u32 }
}

fn fake(id: Win, frame: Rect, source: Source) -> FakeWin {
    FakeWin {
        id,
        place: Place { frame, maximized: false },
        min: (0, 0),
        alive: true,
        minimized: false,
        here: true,
        monitor: 1,
        refuse: false,
        source: Some(source),
    }
}

impl FakeDesk {
    fn add(&mut self, n: usize, frame: Rect, source: Source) -> Win {
        self.wins.push(fake(id(n), frame, source));
        id(n)
    }

    fn get(&self, w: Win) -> Option<&FakeWin> {
        self.wins.iter().find(|f| f.id == w && f.alive)
    }

    fn get_mut(&mut self, w: Win) -> &mut FakeWin {
        self.wins.iter_mut().find(|f| f.id == w).unwrap()
    }
}

impl Desk for FakeDesk {
    fn alive(&self, w: Win) -> bool {
        self.get(w).is_some()
    }

    fn place_of(&self, w: Win) -> Option<Place> {
        self.get(w).map(|f| f.place)
    }

    fn minimized(&self, w: Win) -> bool {
        self.get(w).is_some_and(|f| f.minimized)
    }

    fn put(&mut self, w: Win, p: Place) -> bool {
        self.puts += 1;
        let f = self.get_mut(w);
        if f.refuse {
            return false;
        }
        let r = p.frame;
        // Like a real window, it keeps at least its minimum size.
        f.place = Place {
            frame: Rect { right: r.left + r.width().max(f.min.0), bottom: r.top + r.height().max(f.min.1), ..r },
            maximized: p.maximized,
        };
        true
    }

    fn work_area(&self, _: Win) -> Option<Rect> {
        Some(WORK)
    }

    fn monitor(&self, w: Win) -> Option<isize> {
        self.get(w).map(|f| f.monitor)
    }

    fn dpi(&self, _: Win) -> u32 {
        96
    }

    fn on_current_desktop(&self, w: Win) -> Option<bool> {
        self.get(w).map(|f| f.here)
    }

    fn classify(&self, w: Win) -> Option<Source> {
        self.get(w).and_then(|f| f.source)
    }

    fn raise(&mut self, _: Win) {}

    fn activate(&mut self, w: Win) {
        self.activated.push(w);
    }

    fn open_manager(&mut self, source: Win, provider: Provider) -> u32 {
        let id = self.opens.len() as u32 + 1;
        self.opens.push((id, source, provider));
        id
    }

    fn cancel_open(&mut self, id: u32) {
        self.cancels.push(id);
    }

    fn installed(&self) -> Vec<Provider> {
        self.only.clone().unwrap_or(Provider::ALL.to_vec())
    }
}

fn r(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect { left, top, right, bottom }
}

/// An app in the right half zone, and a file manager open elsewhere.
fn setup() -> (Workspaces<FakeDesk>, Win, Win) {
    let mut desk = FakeDesk::default();
    let app = desk.add(1, r(960, 0, 1920, 1040), Source::App);
    let fm = desk.add(2, r(100, 100, 900, 700), Source::Manager(Provider::Explorer));
    (Workspaces::new(desk, Provider::Explorer), app, fm)
}

fn opened(w: Win) -> Opened {
    Opened::Window { window: w, folder: crate::explorer_shell::FolderCheck::Confirmed }
}

fn frame(ws: &Workspaces<FakeDesk>, w: Win) -> Rect {
    ws.desk.place_of(w).unwrap().frame
}

/// Splits `target` and has `new` open for it.
fn split_with(ws: &mut Workspaces<FakeDesk>, target: Win, how: Split, new: Win) {
    let id = ws.split(target, how).unwrap();
    ws.on_opened(id, opened(new)).unwrap();
}

#[test]
fn a_split_stays_in_the_zone_and_nothing_moves_before_the_window_opens() {
    let (mut ws, app, fm) = setup();
    let id = ws.split(app, Split::SideBySide).unwrap();
    assert_eq!(ws.desk.opens, vec![(id, app, Provider::Explorer)]);
    assert_eq!(ws.desk.puts, 0);
    assert_eq!(ws.split(app, Split::TopBottom), Err(Refused::Busy));
    assert_eq!(ws.desk.opens.len(), 1);
    ws.on_opened(id, opened(fm)).unwrap();
    assert_eq!(frame(&ws, app), r(960, 0, 1440, 1040));
    assert_eq!(frame(&ws, fm), r(1440, 0, 1920, 1040));
    assert_eq!(ws.desk.activated.last(), Some(&fm));
    // A late or repeated answer does nothing.
    assert_eq!(ws.on_opened(id, opened(fm)), Err(Refused::Gone));
}

#[test]
fn a_file_manager_splits_with_its_own_kind_and_apps_with_the_preferred_one() {
    let (mut ws, app, fm) = setup();
    ws.desk.get_mut(fm).source = Some(Source::Manager(Provider::Arke));
    ws.preferred = Provider::DirectoryOpus;
    let a = ws.split(fm, Split::SideBySide).unwrap();
    assert_eq!(ws.on_opened(a, Opened::Unsupported), Err(Refused::NoWindow));
    ws.split(app, Split::SideBySide).unwrap();
    let providers: Vec<_> = ws.desk.opens.iter().map(|o| o.2).collect();
    assert_eq!(providers, vec![Provider::Arke, Provider::DirectoryOpus], "no fallback to Explorer");
}

#[test]
fn no_new_window_moves_nothing() {
    let (mut ws, app, fm) = setup();
    for o in [Opened::Tab { frame: fm }, Opened::Ambiguous, Opened::TimedOut, Opened::Failed, Opened::Unsupported, Opened::SourceGone, Opened::Cancelled] {
        let id = ws.split(app, Split::SideBySide).unwrap();
        assert_eq!(ws.on_opened(id, o), Err(Refused::NoWindow));
    }
    assert_eq!(ws.desk.puts, 0);
    assert_eq!(ws.count(), 0);
}

#[test]
fn nested_splits_focus_step_out_and_end() {
    let (mut ws, app, fm) = setup();
    let fm2 = ws.desk.add(3, r(0, 0, 500, 500), Source::Manager(Provider::Explorer));
    split_with(&mut ws, app, Split::SideBySide, fm);
    split_with(&mut ws, fm, Split::TopBottom, fm2);
    assert_eq!(frame(&ws, fm), r(1440, 0, 1920, 520));
    assert_eq!(frame(&ws, fm2), r(1440, 520, 1920, 1040));

    ws.focus(fm2).unwrap();
    assert_eq!(frame(&ws, fm2), r(960, 0, 1920, 1040), "fills the zone, no more");
    assert_eq!(ws.desk.activated.last(), Some(&fm2));
    ws.step_out(fm2).unwrap();
    assert_eq!(frame(&ws, fm), r(960, 0, 1920, 520));
    assert_eq!(frame(&ws, fm2), r(960, 520, 1920, 1040));
    assert_eq!(ws.desk.activated.last(), Some(&fm2), "focus stays on the last focused window");
    ws.root(fm2).unwrap();
    assert_eq!(frame(&ws, app), r(960, 0, 1440, 1040));
    assert_eq!(frame(&ws, fm2), r(1440, 520, 1920, 1040));
    // Already at the root: a hand-moved window goes back to its cell.
    ws.desk.get_mut(fm).place.frame = r(0, 0, 300, 300);
    assert_eq!(ws.step_out(app), Ok(()));
    assert_eq!(frame(&ws, fm), r(1440, 0, 1920, 520));

    ws.end(app).unwrap();
    assert_eq!(frame(&ws, app), r(960, 0, 1920, 1040), "back in its zone");
    assert_eq!(frame(&ws, fm), r(100, 100, 900, 700), "back where it opened");
    assert!(ws.desk.wins.iter().all(|w| w.alive), "nothing closed");
    assert_eq!(ws.count(), 0);
}

#[test]
fn splitting_inside_a_focused_region_keeps_to_that_region() {
    let (mut ws, app, fm) = setup();
    let fm2 = ws.desk.add(3, r(0, 0, 500, 500), Source::Manager(Provider::Explorer));
    split_with(&mut ws, app, Split::SideBySide, fm);
    ws.focus(fm).unwrap();
    split_with(&mut ws, fm, Split::TopBottom, fm2);
    // Shown: fm's region (the framed leaf widened to its two halves), filling the zone.
    assert_eq!(frame(&ws, fm), r(960, 0, 1920, 520));
    assert_eq!(frame(&ws, fm2), r(960, 520, 1920, 1040));
    for w in [app, fm, fm2] {
        let f = frame(&ws, w);
        assert_eq!(f.intersect(&r(960, 0, 1920, 1040)), f, "inside the zone");
    }
}

#[test]
fn a_refused_move_puts_everything_back() {
    let (mut ws, app, fm) = setup();
    ws.desk.get_mut(fm).refuse = true;
    let id = ws.split(app, Split::SideBySide).unwrap();
    assert_eq!(ws.on_opened(id, opened(fm)), Err(Refused::MoveFailed));
    assert_eq!(frame(&ws, app), r(960, 0, 1920, 1040));
    assert!(!ws.is_member(app) && !ws.is_member(fm));
}

#[test]
fn minimum_sizes_move_the_divider_or_refuse() {
    let (mut ws, app, fm) = setup();
    ws.desk.get_mut(fm).min = (600, 0);
    split_with(&mut ws, app, Split::SideBySide, fm);
    assert_eq!(frame(&ws, fm), r(1320, 0, 1920, 1040), "the divider moved for its minimum");
    assert_eq!(frame(&ws, app), r(960, 0, 1320, 1040));

    // Too big for the zone at all: refused, and put back.
    let (mut ws, app, fm) = setup();
    ws.desk.get_mut(fm).min = (900, 0);
    ws.desk.get_mut(fm).place.frame = r(0, 100, 1000, 700);
    let id = ws.split(app, Split::SideBySide).unwrap();
    assert_eq!(ws.on_opened(id, opened(fm)), Err(Refused::TooSmall));
    assert_eq!(frame(&ws, app), r(960, 0, 1920, 1040));
    assert_eq!(frame(&ws, fm), r(0, 100, 1000, 700));

    // A spot under twice the floor can't be split that way.
    let (mut ws, app, _) = setup();
    ws.desk.get_mut(app).place.frame = r(0, 0, 300, 1040);
    assert_eq!(ws.split(app, Split::SideBySide), Err(Refused::TooSmall));
    assert!(ws.split(app, Split::TopBottom).is_ok());
}

#[test]
fn a_closed_member_gives_its_cell_back_and_a_reused_handle_is_left_alone() {
    let (mut ws, app, fm) = setup();
    let fm2 = ws.desk.add(3, r(0, 0, 500, 500), Source::Manager(Provider::Explorer));
    split_with(&mut ws, app, Split::SideBySide, fm);
    split_with(&mut ws, fm, Split::TopBottom, fm2);
    // fm2 closes and its handle goes to another process's window.
    ws.desk.get_mut(fm2).alive = false;
    let stranger = WindowId { pid: 99, ..fm2 };
    ws.desk.wins.push(fake(stranger, r(5, 5, 50, 50), Source::App));
    ws.prune();
    assert_eq!(frame(&ws, fm), r(1440, 0, 1920, 1040));
    assert_eq!(frame(&ws, stranger), r(5, 5, 50, 50));
    // Then the file manager closes too: the app gets the zone back and it ends.
    ws.desk.get_mut(fm).alive = false;
    ws.prune();
    assert_eq!(frame(&ws, app), r(960, 0, 1920, 1040));
    assert_eq!(ws.count(), 0);
}

#[test]
fn pairing_an_open_window_brings_it_back_on_end() {
    let (mut ws, app, fm) = setup();
    let other = ws.desk.add(3, r(10, 10, 400, 400), Source::App);
    ws.pair(app, fm, Split::TopBottom).unwrap();
    assert_eq!(ws.desk.opens.len(), 0, "no file manager opened");
    assert_eq!(frame(&ws, fm), r(960, 520, 1920, 1040));
    assert_eq!(ws.pair(app, fm, Split::SideBySide), Err(Refused::AlreadyMember));
    assert_eq!(ws.pair(app, app, Split::SideBySide), Err(Refused::NotEligible));
    ws.desk.get_mut(other).here = false;
    assert_eq!(ws.pair(app, other, Split::SideBySide), Err(Refused::OtherDesktop));
    ws.end(fm).unwrap();
    assert_eq!(frame(&ws, fm), r(100, 100, 900, 700));
    assert_eq!(frame(&ws, app), r(960, 0, 1920, 1040));
    assert_eq!(frame(&ws, other), r(10, 10, 400, 400));
}

#[test]
fn a_maximized_window_splits_its_work_area_and_comes_back_maximized() {
    let (mut ws, app, fm) = setup();
    ws.desk.get_mut(app).place = Place { frame: r(-8, -8, 1928, 1048), maximized: true };
    split_with(&mut ws, app, Split::SideBySide, fm);
    assert_eq!(frame(&ws, app), r(0, 0, 960, 1040));
    ws.end(app).unwrap();
    assert!(ws.desk.place_of(app).unwrap().maximized);
}

#[test]
fn ending_while_a_file_manager_opens_cancels_it() {
    let (mut ws, app, fm) = setup();
    let fm2 = ws.desk.add(3, r(0, 0, 500, 500), Source::Manager(Provider::Explorer));
    split_with(&mut ws, app, Split::SideBySide, fm);
    let id = ws.split(fm, Split::TopBottom).unwrap();
    ws.end(app).unwrap();
    assert_eq!(ws.desk.cancels, vec![id]);
    assert_eq!(ws.on_opened(id, opened(fm2)), Err(Refused::Gone));
    assert_eq!(frame(&ws, fm2), r(0, 0, 500, 500));
}

#[test]
fn windows_elsewhere_are_refused_or_left_alone() {
    let (mut ws, app, fm) = setup();
    ws.desk.get_mut(app).here = false;
    assert_eq!(ws.split(app, Split::SideBySide), Err(Refused::OtherDesktop));
    ws.desk.get_mut(app).here = true;
    ws.desk.get_mut(app).minimized = true;
    assert_eq!(ws.split(app, Split::SideBySide), Err(Refused::Minimized));
    ws.desk.get_mut(app).minimized = false;
    ws.desk.get_mut(app).source = None;
    assert_eq!(ws.split(app, Split::SideBySide), Err(Refused::NotEligible));
    ws.desk.get_mut(app).source = Some(Source::App);
    split_with(&mut ws, app, Split::SideBySide, fm);
    // A member on another desktop isn't moved by a later re-layout.
    let fm2 = ws.desk.add(3, r(0, 0, 500, 500), Source::Manager(Provider::Explorer));
    ws.desk.get_mut(fm).here = false;
    let before = frame(&ws, fm);
    split_with(&mut ws, app, Split::TopBottom, fm2);
    assert_eq!(frame(&ws, fm), before);
    ws.desk.get_mut(fm).here = true;
    // Dragged to another monitor: it leaves.
    ws.desk.get_mut(fm).monitor = 2;
    ws.prune();
    assert!(!ws.is_member(fm));
}

#[test]
fn a_manager_that_isnt_installed_is_refused_without_opening_another() {
    let (mut ws, app, _) = setup();
    ws.preferred = Provider::TotalCommander;
    ws.desk.only = Some(vec![Provider::Explorer, Provider::Arke]);
    assert_eq!(ws.split(app, Split::SideBySide), Err(Refused::NotInstalled));
    assert!(ws.desk.opens.is_empty());
}

#[test]
fn an_unrelated_window_of_the_same_manager_is_offered_not_moved() {
    use crate::explorer_shell::FolderCheck;
    let (mut ws, app, _) = setup();
    ws.preferred = Provider::DirectoryOpus;
    // While Directory Opus was asked for a lister, the user opened one of their
    // own; the adapter can only say "one new window, folder unverified".
    let theirs = ws.desk.add(5, r(50, 50, 650, 450), Source::Manager(Provider::DirectoryOpus));
    let id = ws.split(app, Split::SideBySide).unwrap();
    let got = ws.on_opened(id, Opened::Window { window: theirs, folder: FolderCheck::Unverified });
    assert_eq!(got, Err(Refused::Unconfirmed));
    assert_eq!(ws.desk.puts, 0, "nothing moved");
    assert_eq!(frame(&ws, theirs), r(50, 50, 650, 450));
    // Offered in the app's menu only; confirming pairs it, and ending puts it back.
    assert_eq!(ws.menu_state(app).offer.map(|o| o.window), Some(theirs));
    assert!(ws.menu_state(theirs).offer.is_none());
    ws.pair(app, theirs, Split::SideBySide).unwrap();
    assert!(ws.offer.is_none());
    ws.end(app).unwrap();
    assert_eq!(frame(&ws, theirs), r(50, 50, 650, 450));

    // No folder asked is a guess too, whatever the manager; a confirmed folder is one step.
    for p in [Provider::Files, Provider::Arke, Provider::Explorer] {
        let (mut ws, app, fm) = setup();
        ws.preferred = p;
        let id = ws.split(app, Split::SideBySide).unwrap();
        let got = ws.on_opened(id, Opened::Window { window: fm, folder: FolderCheck::Default });
        assert_eq!(got, Err(Refused::Unconfirmed), "{p:?}");
    }
    let (mut ws, app, fm) = setup();
    ws.desk.get_mut(app).source = Some(Source::Manager(Provider::Arke));
    let id = ws.split(app, Split::SideBySide).unwrap();
    assert_eq!(ws.on_opened(id, Opened::Window { window: fm, folder: FolderCheck::Confirmed }), Ok(()));
}

#[test]
fn waiting_for_the_first_split_can_be_given_up() {
    let (mut ws, app, fm) = setup();
    let id = ws.split(app, Split::SideBySide).unwrap();
    assert!(ws.menu_state(app).waiting);
    ws.end(app).unwrap();
    assert_eq!(ws.desk.cancels, vec![id]);
    assert!(!ws.is_busy());
    assert_eq!(ws.on_opened(id, opened(fm)), Err(Refused::Gone));
    assert!(ws.split(app, Split::TopBottom).is_ok(), "not busy any more");
}

#[test]
fn a_layout_that_cant_fit_minimum_sizes_is_refused_and_left_as_it_was() {
    let (mut ws, app, fm) = setup();
    split_with(&mut ws, app, Split::SideBySide, fm);
    // The app can't be narrower than 700: framed, it fills the zone anyway,
    // while the file manager stays behind it, overlapping, as a hidden member.
    ws.desk.get_mut(app).min = (700, 0);
    ws.desk.get_mut(fm).min = (450, 0);
    assert_eq!(ws.focus(fm), Ok(()));
    assert_eq!(frame(&ws, fm), r(960, 0, 1920, 1040));
    // Whole again: 700 + 450 > 960 can't fit; refused, and left as it was.
    assert_eq!(ws.root(fm), Err(Refused::TooSmall));
    assert_eq!(frame(&ws, fm), r(960, 0, 1920, 1040));
    assert!(ws.is_member(fm), "still arranged; End is always there");
}
