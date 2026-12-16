//! File-manager workspaces: split a window's spot with a file manager, split
//! any part again, zoom into one part and step back out.
//!
//! A workspace starts from one ordinary window (the anchor) and stays inside
//! the spot it had: its visible frame, or its monitor's work area when it was
//! maximized, so a FancyZones zone keeps its size. The spot is divided by an
//! `explorer_tree::Tree` whose leaves are real windows: the anchor, file
//! manager windows StackFan opened for it, and open windows the user paired
//! in. Nothing else is touched.
//!
//! Everything is in memory and only happens when asked (launcher menu,
//! gesture, or the `--workspace` command line for tests). Ending a workspace
//! puts every window back where it was before it joined (a file manager
//! StackFan opened: where it opened); no window is ever closed.
//!
//! `Workspaces` holds the logic and reaches windows only through `Desk`, so
//! tests run it against a made-up desktop. `RealDesk` and the thread-local
//! runtime at the bottom connect it to Windows.

use crate::explorer_shell::{FolderCheck, Opened, Provider, Source, WindowId};
use crate::explorer_tree::{Axis, LeafId, Tree, dip_to_px};
use crate::geom::Rect;
use crate::stack::Place;

pub type Win = WindowId;

/// Each part of a split is at least this big (in DIPs), whatever the window
/// itself would allow.
pub const MIN_CELL_DIP: (i32, i32) = (160, 120);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Split {
    SideBySide,
    TopBottom,
}

impl Split {
    fn axis(self) -> Axis {
        match self {
            Split::SideBySide => Axis::SideBySide,
            Split::TopBottom => Axis::TopBottom,
        }
    }

    /// Side by side for landscape spots, top and bottom for portrait ones.
    pub fn for_rect(r: &Rect) -> Split {
        match Axis::for_rect(r) {
            Axis::SideBySide => Split::SideBySide,
            Axis::TopBottom => Split::TopBottom,
        }
    }
}

/// Why an operation was turned down. Nothing moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Not a window that can take part (taskbar, dialog, StackFan's own...).
    NotEligible,
    /// Closed, or its handle now belongs to another window.
    Gone,
    Minimized,
    OtherDesktop,
    /// A file manager is still being opened for an earlier split.
    Busy,
    /// The file manager it would open isn't installed.
    NotInstalled,
    /// The parts would be smaller than MIN_CELL_DIP or a window's minimum.
    TooSmall,
    /// The picked window already belongs to a workspace.
    AlreadyMember,
    /// Not in a workspace (focus, step out, end).
    NotMember,
    /// Windows refused to move a window (an elevated one, say); everything
    /// was put back.
    MoveFailed,
    /// The file manager didn't give a separate new window (a tab in an open
    /// one, several at once, none in time, or it can't be asked for one).
    NoWindow,
    /// A new window appeared but can't be proven to be the one asked for; it
    /// is offered in the menu (`Offer`) rather than moved.
    Unconfirmed,
}

/// The desktop as `Workspaces` sees it.
pub trait Desk {
    /// Still open and still the same window (not a reused handle).
    fn alive(&self, w: Win) -> bool;
    fn place_of(&self, w: Win) -> Option<Place>;
    fn minimized(&self, w: Win) -> bool;
    /// Moves the window's visible frame to `p`. False if Windows refused.
    fn put(&mut self, w: Win, p: Place) -> bool;
    /// The work area of the window's monitor.
    fn work_area(&self, w: Win) -> Option<Rect>;
    /// The window's monitor, to tell monitors apart.
    fn monitor(&self, w: Win) -> Option<isize>;
    fn dpi(&self, w: Win) -> u32;
    fn on_current_desktop(&self, w: Win) -> Option<bool>;
    fn classify(&self, w: Win) -> Option<Source>;
    /// Brings it to the front without activating it.
    fn raise(&mut self, w: Win);
    fn activate(&mut self, w: Win);
    /// Starts opening a new `provider` window (in `source`'s folder where it
    /// can); the result comes back through `Workspaces::on_opened`.
    fn open_manager(&mut self, source: Win, provider: Provider) -> u32;
    fn cancel_open(&mut self, id: u32);
    /// The file managers that can be opened.
    fn installed(&self) -> Vec<Provider> {
        Provider::ALL.to_vec()
    }
}

struct Member {
    leaf: LeafId,
    win: Win,
    /// Its place before it joined, to go back to when the workspace ends.
    /// Windows StackFan opened go back to where they opened, which also
    /// covers someone else's window taken for ours by mistake.
    own: Option<Place>,
    /// Smallest size it was seen to keep, in pixels.
    min: (i32, i32),
}

struct Workspace {
    tree: Tree,
    root: Rect,
    monitor: Option<isize>,
    members: Vec<Member>,
    next_leaf: LeafId,
}

impl Workspace {
    fn member(&self, w: Win) -> Option<&Member> {
        self.members.iter().find(|m| m.win == w)
    }

    fn by_leaf(&self, leaf: LeafId) -> Option<&Member> {
        self.members.iter().find(|m| m.leaf == leaf)
    }
}

/// A file manager being opened to split `target`'s cell (or to start a
/// workspace from it).
struct Pending {
    id: u32,
    target: Win,
    how: Split,
    provider: Provider,
}

/// A new window a file manager opened that can't be proven to be the one
/// StackFan asked for (another window of the same manager could have
/// appeared meanwhile). It's offered in `target`'s menu instead of moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offer {
    pub target: Win,
    pub window: Win,
    pub how: Split,
    pub provider: Provider,
}

/// What the launcher menu needs to know about a window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MenuState {
    pub eligible: bool,
    pub member: bool,
    /// Its workspace shows less than the whole tree (focused in).
    pub zoomed: bool,
    pub can_step_out: bool,
    pub busy: bool,
    /// The file manager a split from it would open, and whether that one is
    /// installed.
    pub provider: Option<Provider>,
    pub installed: bool,
    /// A window opened for it that needs confirming before it's moved.
    pub offer: Option<Offer>,
    /// A file manager is being opened for it.
    pub waiting: bool,
    /// The file manager it is, if it is one.
    pub source: Option<Provider>,
}

pub struct Workspaces<D: Desk> {
    pub desk: D,
    spaces: Vec<Workspace>,
    pending: Option<Pending>,
    /// The file manager for windows that aren't one.
    pub preferred: Provider,
    /// The window that joined a workspace last.
    pub last_joined: Option<Win>,
    pub offer: Option<Offer>,
}

impl<D: Desk> Workspaces<D> {
    pub fn new(desk: D, preferred: Provider) -> Self {
        Workspaces { desk, spaces: Vec::new(), pending: None, preferred, last_joined: None, offer: None }
    }

    fn space_of(&self, w: Win) -> Option<usize> {
        self.spaces.iter().position(|s| s.member(w).is_some())
    }

    pub fn is_member(&self, w: Win) -> bool {
        self.space_of(w).is_some()
    }

    pub fn is_busy(&self) -> bool {
        self.pending.is_some()
    }

    pub fn count(&self) -> usize {
        self.spaces.len()
    }

    /// Whether a member has handle `hwnd` (it may have closed already).
    pub fn has_handle(&self, hwnd: HWND) -> bool {
        self.spaces.iter().any(|s| s.members.iter().any(|m| m.win.hwnd == hwnd))
    }

    /// The file manager a split from `w` opens: its own if it is one, else
    /// the preferred one. Installed or not: there's no falling back to another.
    pub fn provider_for(&self, w: Win) -> Option<Provider> {
        match self.desk.classify(w)? {
            Source::Manager(p) => Some(p),
            Source::App => Some(self.preferred),
        }
    }

    pub fn menu_state(&mut self, w: Win) -> MenuState {
        self.prune();
        let provider = self.provider_for(w);
        let installed = provider.is_some_and(|p| self.desk.installed().contains(&p));
        let busy = self.is_busy();
        let offer = self.offer.filter(|o| o.target == w && self.desk.alive(o.window) && !self.is_member(o.window));
        let state = match self.space_of(w) {
            Some(i) => {
                let t = &self.spaces[i].tree;
                let zoomed = !t.view_is_root();
                MenuState { eligible: true, member: true, zoomed, can_step_out: zoomed, busy, provider, installed, ..MenuState::default() }
            }
            None => MenuState { eligible: provider.is_some(), busy, provider, installed, ..MenuState::default() },
        };
        let waiting = self.pending.as_ref().is_some_and(|p| p.target == w);
        let source = match self.desk.classify(w) {
            Some(Source::Manager(p)) => Some(p),
            _ => None,
        };
        MenuState { offer, waiting, source, ..state }
    }

    /// The cells of `w`'s workspace as laid out now (whole tree), for checks.
    pub fn arrangement(&self, w: Win) -> Option<Vec<(Win, Rect)>> {
        let s = &self.spaces[self.space_of(w)?];
        let min = |l: LeafId| s.by_leaf(l).map_or((0, 0), |m| m.min);
        let cells = s.tree.layout(s.root, 0, &min);
        Some(cells.into_iter().filter_map(|(l, r)| Some((s.by_leaf(l)?.win, r))).collect())
    }

    /// The spot a workspace started from `w` would fill.
    fn root_for(&self, w: Win) -> Result<Rect, Refused> {
        let p = self.desk.place_of(w).ok_or(Refused::Gone)?;
        let work = self.desk.work_area(w).unwrap_or(p.frame);
        let root = if p.maximized { work } else { p.frame.intersect(&work) };
        if root.is_empty() { Err(Refused::TooSmall) } else { Ok(root) }
    }

    fn floor(&self, w: Win) -> (i32, i32) {
        let dpi = self.desk.dpi(w);
        (dip_to_px(MIN_CELL_DIP.0, dpi), dip_to_px(MIN_CELL_DIP.1, dpi))
    }

    /// A window that can join: open, shown, here, and not part of the shell.
    fn check_joinable(&self, w: Win) -> Result<(), Refused> {
        if !self.desk.alive(w) {
            return Err(Refused::Gone);
        }
        if self.desk.classify(w).is_none() {
            return Err(Refused::NotEligible);
        }
        if self.desk.minimized(w) {
            return Err(Refused::Minimized);
        }
        if self.desk.on_current_desktop(w) == Some(false) {
            return Err(Refused::OtherDesktop);
        }
        Ok(())
    }

    /// Whether `w`'s cell (or spot, if it isn't in a workspace) can be split
    /// `how` with both parts at least the minimum size.
    fn check_room(&self, w: Win, how: Split) -> Result<(), Refused> {
        let floor = self.floor(w);
        match self.space_of(w) {
            Some(i) => {
                let s = &self.spaces[i];
                let leaf = s.member(w).map(|m| m.leaf).ok_or(Refused::NotMember)?;
                let min = |l: LeafId| {
                    let m = s.by_leaf(l).map_or((0, 0), |m| m.min);
                    (m.0.max(floor.0), m.1.max(floor.1))
                };
                // The new window's cell needs the floor too; it has no id yet.
                s.tree.can_split(leaf, how.axis(), s.root, 0, &min).then_some(()).ok_or(Refused::TooSmall)
            }
            None => {
                let root = self.root_for(w)?;
                let fits = match how {
                    Split::SideBySide => root.width() >= 2 * floor.0 && root.height() >= floor.1,
                    Split::TopBottom => root.height() >= 2 * floor.1 && root.width() >= floor.0,
                };
                fits.then_some(()).ok_or(Refused::TooSmall)
            }
        }
    }

    /// Splits `w`'s cell `how` with a new file manager window: the one `w`
    /// is, or the preferred one. If `w` isn't in a workspace yet, its spot
    /// becomes one. Nothing moves until the window is open (`on_opened`).
    pub fn split(&mut self, w: Win, how: Split) -> Result<u32, Refused> {
        self.prune();
        if self.pending.is_some() {
            return Err(Refused::Busy);
        }
        self.check_joinable(w)?;
        self.check_room(w, how)?;
        let provider = self.provider_for(w).ok_or(Refused::NotEligible)?;
        if !self.desk.installed().contains(&provider) {
            return Err(Refused::NotInstalled);
        }
        let id = self.desk.open_manager(w, provider);
        self.pending = Some(Pending { id, target: w, how, provider });
        crate::log!("workspace: opening {} to split a window ({how:?}), request {id}", provider.name());
        Ok(id)
    }

    /// The result of `split`'s file manager request `id`.
    pub fn on_opened(&mut self, id: u32, opened: Opened) -> Result<(), Refused> {
        let Some(p) = self.pending.take_if(|p| p.id == id) else {
            crate::log!("workspace: request {id} is no longer wanted ({opened:?}); nothing moved");
            return Err(Refused::Gone);
        };
        let Opened::Window { window, folder } = opened else {
            crate::log!("workspace: request {id} gave no new window of its own ({opened:?}); nothing moved");
            return Err(Refused::NoWindow);
        };
        crate::log!("workspace: request {id} opened a window (folder: {folder:?})");
        if !proven(p.provider, folder) {
            // One new window of that manager appeared, but it may not be the
            // one launched: offer it rather than move it.
            self.offer = Some(Offer { target: p.target, window, how: p.how, provider: p.provider });
            crate::log!("workspace: not proven to be ours; offered in the menu instead of moved");
            return Err(Refused::Unconfirmed);
        }
        self.prune();
        self.join(p.target, window, p.how)
    }

    /// Splits `w`'s cell `how` with `other`, a window that's already open
    /// (or one offered after an unproven open, now confirmed by the user).
    pub fn pair(&mut self, w: Win, other: Win, how: Split) -> Result<(), Refused> {
        self.prune();
        if self.offer.is_some_and(|o| o.window == other) {
            self.offer = None;
        }
        if self.pending.is_some() {
            return Err(Refused::Busy);
        }
        if w == other {
            return Err(Refused::NotEligible);
        }
        self.check_joinable(w)?;
        self.check_room(w, how)?;
        self.join(w, other, how)
    }

    /// Puts `new` into `target`'s cell, split `how`.
    fn join(&mut self, target: Win, new: Win, how: Split) -> Result<(), Refused> {
        if self.is_member(new) {
            return Err(Refused::AlreadyMember);
        }
        self.check_joinable(target)?;
        self.check_joinable(new)?;
        let created = match self.space_of(target) {
            Some(i) => i,
            None => {
                let root = self.root_for(target)?;
                let own = self.desk.place_of(target);
                self.spaces.push(Workspace {
                    tree: Tree::new(0),
                    root,
                    monitor: self.desk.monitor(target),
                    members: vec![Member { leaf: 0, win: target, own, min: (0, 0) }],
                    next_leaf: 1,
                });
                self.spaces.len() - 1
            }
        };
        let fresh = self.spaces[created].members.len() == 1;
        let own = self.desk.place_of(new);
        let s = &mut self.spaces[created];
        let leaf = s.next_leaf;
        let target_leaf = s.member(target).map(|m| m.leaf).ok_or(Refused::NotMember)?;
        // The view widens to show the split cell if it was zoomed elsewhere.
        s.tree.focus(target_leaf);
        if !s.tree.split(target_leaf, how.axis(), leaf) {
            if fresh {
                self.spaces.remove(created);
            }
            return Err(Refused::TooSmall);
        }
        s.next_leaf += 1;
        s.members.push(Member { leaf, win: new, own, min: (0, 0) });
        match self.apply(created) {
            Ok(()) => {
                self.last_joined = Some(new);
                self.desk.activate(new);
                Ok(())
            }
            Err(e) => {
                let s = &mut self.spaces[created];
                s.tree.remove(leaf);
                s.members.retain(|m| m.leaf != leaf);
                if fresh {
                    self.spaces.remove(created);
                }
                Err(e)
            }
        }
    }

    /// Lays workspace `i`'s shown part out in its spot. If Windows refuses a
    /// move, or the windows can't fit inside the spot even at their minimum
    /// sizes, every window moved is put back and it fails.
    fn apply(&mut self, i: usize) -> Result<(), Refused> {
        let floor = self.spaces[i].members.first().map_or((0, 0), |m| self.floor(m.win));
        let mut before: Vec<(Win, Place)> = Vec::new();
        let mut shown: Vec<(Win, Rect)> = Vec::new();
        for _ in 0..2 {
            let s = &self.spaces[i];
            let min = |l: LeafId| {
                let m = s.by_leaf(l).map_or((0, 0), |m| m.min);
                (m.0.max(floor.0), m.1.max(floor.1))
            };
            let cells: Vec<(Win, Rect)> =
                s.tree.view_layout(s.root, 0, &min).into_iter().filter_map(|(l, r)| Some((s.by_leaf(l)?.win, r))).collect();
            let mut grew = false;
            for &(w, cell) in &cells {
                if !self.movable(w) {
                    continue;
                }
                if !before.iter().any(|b| b.0 == w)
                    && let Some(p) = self.desk.place_of(w)
                {
                    before.push((w, p));
                }
                if !self.desk.put(w, Place { frame: cell, maximized: false }) {
                    crate::log!("workspace: a window refused to move; putting everything back");
                    self.restore(&before);
                    return Err(Refused::MoveFailed);
                }
                // A window bigger than its cell has a minimum size of its own.
                if let Some(now) = self.desk.place_of(w) {
                    let (fw, fh) = (now.frame.width(), now.frame.height());
                    if fw > cell.width() || fh > cell.height() {
                        if let Some(m) = self.spaces[i].members.iter_mut().find(|m| m.win == w) {
                            m.min = (m.min.0.max(fw), m.min.1.max(fh));
                        }
                        grew = true;
                    }
                }
            }
            if !grew {
                self.stack_view(i, &cells);
                return Ok(());
            }
            shown = cells;
        }
        // Still bigger than their cells after laying out again with the sizes
        // they kept: fine as long as the shown windows (members hidden behind
        // a zoomed-in view don't count) stay inside the spot and apart.
        let root = self.spaces[i].root;
        let frames: Vec<Rect> =
            shown.iter().filter(|c| self.movable(c.0)).filter_map(|c| Some(self.desk.place_of(c.0)?.frame)).collect();
        let inside = frames.iter().all(|f| f.intersect(&root) == *f);
        let apart = frames.iter().enumerate().all(|(a, fa)| frames[a + 1..].iter().all(|fb| fa.intersect(fb).is_empty()));
        if inside && apart {
            self.stack_view(i, &shown);
            return Ok(());
        }
        crate::log!("workspace: the windows don't fit their cells at their minimum sizes; putting everything back");
        self.restore(&before);
        Err(Refused::TooSmall)
    }

    /// Raises the shown windows, the focused one last so it's on top.
    fn stack_view(&mut self, i: usize, cells: &[(Win, Rect)]) {
        let focused = self.spaces[i].tree.focused().and_then(|l| self.spaces[i].by_leaf(l)).map(|m| m.win);
        for &(w, _) in cells.iter().filter(|c| Some(c.0) != focused) {
            if self.movable(w) {
                self.desk.raise(w);
            }
        }
        if let Some(f) = focused.filter(|&f| self.movable(f)) {
            self.desk.raise(f);
        }
    }

    fn restore(&mut self, before: &[(Win, Place)]) {
        for &(w, p) in before.iter().rev() {
            if self.desk.alive(w) {
                self.desk.put(w, p);
            }
        }
    }

    /// A member that can be moved now: open, shown, and on this desktop.
    fn movable(&self, w: Win) -> bool {
        self.desk.alive(w) && !self.desk.minimized(w) && self.desk.on_current_desktop(w) != Some(false)
    }

    /// Drops members that closed (or whose handle went to another window)
    /// or were dragged to another monitor, and lays the rest out again. A
    /// workspace left with one window gives it the whole spot and ends.
    pub fn prune(&mut self) {
        let mut i = 0;
        while i < self.spaces.len() {
            let gone: Vec<LeafId> = {
                let s = &self.spaces[i];
                s.members
                    .iter()
                    .filter(|m| {
                        !self.desk.alive(m.win)
                            || (self.movable(m.win) && s.monitor.is_some() && self.desk.monitor(m.win) != s.monitor)
                    })
                    .map(|m| m.leaf)
                    .collect()
            };
            if gone.is_empty() {
                i += 1;
                continue;
            }
            let s = &mut self.spaces[i];
            for leaf in &gone {
                s.tree.remove(*leaf);
                s.members.retain(|m| m.leaf != *leaf);
            }
            crate::log!("workspace: {} window(s) left a workspace; {} remain", gone.len(), s.members.len());
            if s.members.len() > 1 {
                let _ = self.apply(i);
                i += 1;
                continue;
            }
            if s.members.len() == 1 {
                let _ = self.apply(i);
            }
            self.cancel_pending_for(i);
            self.spaces.remove(i);
        }
    }

    fn cancel_pending_for(&mut self, i: usize) {
        if let Some(p) = self.pending.take_if(|p| self.spaces[i].member(p.target).is_some()) {
            self.desk.cancel_open(p.id);
        }
    }

    /// Shows only `w`'s cell, filling the workspace's spot.
    pub fn focus(&mut self, w: Win) -> Result<(), Refused> {
        self.navigate(w, |t, leaf| t.focus(leaf) | t.frame())
    }

    /// Shows the part around what's shown now.
    pub fn step_out(&mut self, w: Win) -> Result<(), Refused> {
        self.navigate(w, |t, _| t.step_out())
    }

    /// Shows the whole workspace again.
    pub fn root(&mut self, w: Win) -> Result<(), Refused> {
        self.navigate(w, |t, _| t.show_root())
    }

    fn navigate(&mut self, w: Win, go: impl FnOnce(&mut Tree, LeafId) -> bool) -> Result<(), Refused> {
        self.prune();
        let i = self.space_of(w).ok_or(Refused::NotMember)?;
        let leaf = self.spaces[i].member(w).map(|m| m.leaf).ok_or(Refused::NotMember)?;
        let s = &mut self.spaces[i];
        let saved = s.tree.clone();
        // Already as far as it goes: the windows are still put back in their
        // cells, in case one was moved by hand.
        go(&mut s.tree, leaf);
        if let Err(e) = self.apply(i) {
            self.spaces[i].tree = saved;
            return Err(e);
        }
        let focused = self.spaces[i].tree.focused().and_then(|l| self.spaces[i].by_leaf(l)).map(|m| m.win);
        if let Some(f) = focused.filter(|&f| self.movable(f)) {
            self.desk.activate(f);
        }
        Ok(())
    }

    /// Ends `w`'s workspace: every window goes back to where it was before it
    /// joined (file managers StackFan opened: where they opened). Nothing is
    /// closed.
    pub fn end(&mut self, w: Win) -> Result<(), Refused> {
        // Not in a workspace yet but waiting for a file manager: stop waiting.
        if !self.is_member(w)
            && let Some(p) = self.pending.take_if(|p| p.target == w)
        {
            self.desk.cancel_open(p.id);
            crate::log!("workspace: stopped waiting for request {}", p.id);
            return Ok(());
        }
        let i = self.space_of(w).ok_or(Refused::NotMember)?;
        self.cancel_pending_for(i);
        let s = self.spaces.remove(i);
        let mut back = 0;
        for m in &s.members {
            if let Some(own) = m.own
                && self.movable(m.win)
                && self.desk.put(m.win, own)
            {
                back += 1;
            }
        }
        crate::log!("workspace: ended; {back} window(s) back in their own places, {} kept open", s.members.len());
        Ok(())
    }
}

/// Whether a new window is known to be the one StackFan launched: it was
/// seen showing the folder asked for (Explorer, Arke). Otherwise "one new
/// window of that manager appeared" is only a guess, since the user may have
/// opened it: Files, Directory Opus and Total Commander can't report their
/// folder, and with no folder asked any manager's new window could be theirs.
fn proven(_provider: Provider, folder: FolderCheck) -> bool {
    folder == FolderCheck::Confirmed
}

// --- Windows -----------------------------------------------------------------

use std::cell::RefCell;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_DESTROY, HWND_TOP, IsHungAppWindow, IsIconic, OBJID_WINDOW, PostMessageW, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOSIZE, SetForegroundWindow, SetWindowPos, WINEVENT_OUTOFCONTEXT,
};

use crate::{explorer_shell, log, stack, win};

/// The real desktop. Results of file manager requests are posted to
/// `notify` as `msg` (wparam = request id).
pub struct RealDesk {
    pub notify: HWND,
    pub msg: u32,
}

impl Desk for RealDesk {
    fn alive(&self, w: Win) -> bool {
        w.is_alive()
    }

    fn place_of(&self, w: Win) -> Option<Place> {
        stack::place_of(w.hwnd)
    }

    fn minimized(&self, w: Win) -> bool {
        unsafe { IsIconic(w.hwnd) != 0 }
    }

    fn put(&mut self, w: Win, p: Place) -> bool {
        // Moving a window waits on its thread; a hung one counts as refused
        // rather than freezing StackFan.
        if unsafe { IsHungAppWindow(w.hwnd) } != 0 {
            log!("workspace: a window isn't responding; not moving it");
            return false;
        }
        stack::put(w.hwnd, p)
    }

    fn work_area(&self, w: Win) -> Option<Rect> {
        unsafe {
            let mut mi: MONITORINFO = std::mem::zeroed();
            mi.cbSize = size_of::<MONITORINFO>() as u32;
            (GetMonitorInfoW(MonitorFromWindow(w.hwnd, MONITOR_DEFAULTTONEAREST), &mut mi) != 0).then(|| Rect::from(mi.rcWork))
        }
    }

    fn monitor(&self, w: Win) -> Option<isize> {
        let m = unsafe { MonitorFromWindow(w.hwnd, MONITOR_DEFAULTTONEAREST) };
        (!m.is_null()).then_some(m as isize)
    }

    fn dpi(&self, w: Win) -> u32 {
        match unsafe { GetDpiForWindow(w.hwnd) } {
            0 => 96,
            d => d,
        }
    }

    fn on_current_desktop(&self, w: Win) -> Option<bool> {
        crate::desktop::on_current(w.hwnd)
    }

    fn classify(&self, w: Win) -> Option<Source> {
        explorer_shell::classify(w.hwnd)
    }

    fn raise(&mut self, w: Win) {
        unsafe { SetWindowPos(w.hwnd, HWND_TOP, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER) };
    }

    fn activate(&mut self, w: Win) {
        unsafe { SetForegroundWindow(w.hwnd) };
    }

    fn open_manager(&mut self, source: Win, provider: Provider) -> u32 {
        explorer_shell::open_async(source.hwnd, provider, self.notify, self.msg)
    }

    fn cancel_open(&mut self, id: u32) {
        explorer_shell::cancel(id);
    }

    fn installed(&self) -> Vec<Provider> {
        explorer_shell::installed()
    }
}

thread_local! {
    static RUNTIME: RefCell<Option<Workspaces<RealDesk>>> = const { RefCell::new(None) };
    /// Watches for member windows closing while any workspace exists.
    static WATCH: std::cell::Cell<HWINEVENTHOOK> = const { std::cell::Cell::new(null_mut()) };
    static CONTROL: std::cell::Cell<(HWND, u32)> = const { std::cell::Cell::new((null_mut(), 0)) };
}

/// Sets up the runtime on the UI thread. File manager results are posted to
/// `notify` as `opened_msg`; a member window closing posts `prune_msg`.
pub fn init(notify: HWND, opened_msg: u32, prune_msg: u32) {
    let preferred = crate::settings::get().file_manager;
    RUNTIME.set(Some(Workspaces::new(RealDesk { notify, msg: opened_msg }, preferred)));
    CONTROL.set((notify, prune_msg));
}

/// What the launcher (or the command line) asks of a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Split(Split),
    Pair(HWND, Split),
    Focus,
    StepOut,
    Root,
    End,
}

/// Runs `cmd` for window `hwnd`; Err says why nothing happened.
pub fn command(hwnd: HWND, cmd: Command) -> Result<(), Refused> {
    let w = Win::of(hwnd).ok_or(Refused::Gone)?;
    let r = with(|ws| {
        ws.preferred = crate::settings::get().file_manager;
        match cmd {
            Command::Split(how) => ws.split(w, how).map(|_| ()),
            Command::Pair(other, how) => ws.pair(w, Win::of(other).ok_or(Refused::Gone)?, how),
            Command::Focus => ws.focus(w),
            Command::StepOut => ws.step_out(w),
            Command::Root => ws.root(w),
            Command::End => ws.end(w),
        }
    })
    .unwrap_or(Err(Refused::NotEligible));
    log!("workspace: {cmd:?} -> {r:?}");
    watch_members();
    r
}

/// The gesture: splits the window at screen point `at` with a file manager,
/// side by side or top and bottom by the shape of its cell.
pub fn split_at(at: (i32, i32)) {
    let Some(hwnd) = stack::window_at(at.0, at.1) else { return };
    let how = win::frame_bounds(hwnd).map_or(Split::SideBySide, |f| Split::for_rect(&f));
    if let Err(r) = command(hwnd, Command::Split(how)) {
        tell(hwnd, r);
    }
}

/// For the launcher's menu.
pub fn menu_state(hwnd: HWND) -> MenuState {
    let Some(w) = Win::of(hwnd) else { return MenuState::default() };
    with(|ws| {
        ws.preferred = crate::settings::get().file_manager;
        ws.menu_state(w)
    })
    .unwrap_or_default()
}

/// A file manager request finished (the notify message's wparam).
pub fn on_opened(id: u32) {
    let Some(opened) = explorer_shell::take_result(id) else { return };
    let r = with(|ws| ws.on_opened(id, opened));
    log!("workspace: request {id} -> {r:?}");
    if let Some(Err(e)) = r
        && e != Refused::Gone
    {
        let mut pt = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt) };
        crate::osd::show(explain(e), false, pt.x, pt.y);
    }
    watch_members();
}

/// A watched window closed; drop it from its workspace.
pub fn on_member_closed() {
    with(|ws| ws.prune());
    watch_members();
}

/// The window that joined a workspace last.
pub fn last_joined() -> Option<HWND> {
    with(|ws| ws.last_joined.map(|w| w.hwnd)).flatten()
}

/// `hwnd`'s workspace cells (whole tree), for checks.
pub fn arrangement(hwnd: HWND) -> Option<Vec<(HWND, Rect)>> {
    let w = Win::of(hwnd)?;
    with(|ws| ws.arrangement(w)).flatten().map(|cells| cells.into_iter().map(|(w, r)| (w.hwnd, r)).collect())
}

/// Whether `hwnd` is part of a workspace.
pub fn is_member(hwnd: HWND) -> bool {
    Win::of(hwnd).is_some_and(|w| with(|ws| ws.is_member(w)).unwrap_or(false))
}

pub fn is_busy() -> bool {
    with(|ws| ws.is_busy()).unwrap_or(false)
}

fn with<T>(f: impl FnOnce(&mut Workspaces<RealDesk>) -> T) -> Option<T> {
    RUNTIME.with_borrow_mut(|r| r.as_mut().map(f))
}

/// Hooks window destruction while any workspace exists, so a closed member's
/// cell goes to its neighbor right away.
fn watch_members() {
    let any = with(|ws| ws.count() > 0).unwrap_or(false);
    let hook = WATCH.get();
    if any && hook.is_null() {
        let h = unsafe {
            SetWinEventHook(EVENT_OBJECT_DESTROY, EVENT_OBJECT_DESTROY, null_mut(), Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT)
        };
        WATCH.set(h);
    } else if !any && !hook.is_null() {
        unsafe { UnhookWinEvent(hook) };
        WATCH.set(null_mut());
    }
}

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, _: u32, hwnd: HWND, id_object: i32, _: i32, _: u32, _: u32) {
    if id_object != OBJID_WINDOW {
        return;
    }
    // Only real member handles; the window is already gone, so compare handles.
    let member = RUNTIME.with(|r| {
        r.try_borrow().ok().and_then(|r| r.as_ref().map(|ws| ws.has_handle(hwnd))).unwrap_or(false)
    });
    if member {
        let (control, msg) = CONTROL.get();
        unsafe { PostMessageW(control, msg, 0, 0) };
    }
}

/// A short note for the user when a command was turned down.
pub fn explain(r: Refused) -> &'static str {
    match r {
        Refused::NotEligible => "That window can't be split",
        Refused::Gone => "That window is gone",
        Refused::Minimized => "Restore the window first",
        Refused::OtherDesktop => "That window is on another desktop",
        Refused::Busy => "Still opening the last one",
        Refused::NotInstalled => "That file manager isn't installed",
        Refused::TooSmall => "Not enough room to split",
        Refused::AlreadyMember => "That window is already in a workspace",
        Refused::NotMember => "Not in a workspace",
        Refused::MoveFailed => "Windows wouldn't move a window; put back",
        Refused::NoWindow => "No separate new window; try Split with an open window",
        Refused::Unconfirmed => "A new window opened; right-click to confirm it's the one",
    }
}

/// Explains `r` near window `hwnd`.
pub fn tell(hwnd: HWND, r: Refused) {
    let at = win::frame_bounds(hwnd).map_or((0, 0), |f| ((f.left + f.right) / 2, (f.top + f.bottom) / 2));
    crate::osd::show(explain(r), false, at.0, at.1);
}

#[cfg(test)]
#[path = "workspace_tests.rs"]
mod tests;
