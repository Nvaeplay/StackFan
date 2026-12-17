//! Decides, on the input-hook thread, whether a key belongs to an open
//! StackFan surface (fan, launcher, tiling overview) or to the app behind it.
//!
//! The surfaces take plain keys only while one of them is open, and only
//! keys the user meant for it:
//! - A key already held when the surface opened stays the app's until it is
//!   released, autorepeat included. Holding `x` in an editor while a fan
//!   opens types x's; it never closes a window.
//! - If the user was typing into an app just before the surface opened (a key
//!   reached an app less than `TYPING_GAP_MS` earlier), keys keep going to
//!   the app until the keyboard rests that long. Typing "explorer" while a
//!   gesture opens the fan types all of it.
//! - If focus moves to another program's window while a surface is still on
//!   screen, the surface is told to close (`Route::Lost`). Until it has, its
//!   own keys are swallowed: a key meant for the surface never lands in a
//!   window that just happened to get the focus. Other keys go through.
//!   If the window that had the focus went away (`x` closed it) and Windows
//!   focused the next one, that isn't a switch: the surface keeps its keys
//!   (`focus`, `Focus::Reanchor`).
//! - Esc is always the surface's: it never destroys anything.
//!
//! Keys StackFan itself swallowed (its own shortcuts) don't count as typing,
//! so Ctrl+Alt+Space followed at once by an arrow moves in the overview.
//! Modifiers never count either.
//!
//! `Router` adds ownership on top: a key StackFan took stays StackFan's,
//! autorepeat included, until it is released, even if the surface closed or
//! a modifier went down meanwhile. Holding Enter to pick a window, or `x`
//! while the surface closes, never repeats into the window that comes up.

/// Rest after the last key typed into an app before the surface takes keys.
/// Typing runs at roughly 100-250 ms between keys; a pause to look at a new
/// overlay is longer.
pub const TYPING_GAP_MS: u32 = 500;

const VK_ESCAPE: usize = 0x1B;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// Not the surface's: let it through to the app.
    Pass,
    /// The surface's. `repeat` is keyboard autorepeat of a key it took.
    Take { repeat: bool },
    /// Focus went to another program: close the surface. `swallow`: the key
    /// was one of the surface's, so it goes nowhere; otherwise it goes through.
    Lost { swallow: bool },
    /// One of the surface's keys while it closes after losing the focus: swallowed.
    Drop,
}

/// Where the focus is, against where it was when the surface opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    /// The same window, StackFan's own, or none.
    Ours,
    /// The window focused at opening is gone (closed with `x`, say) and
    /// Windows focused another: that's the window to compare with from now on.
    Reanchor,
    /// The user switched to another program.
    Other,
}

/// Classifies the foreground window `fg` against `recorded`, the one focused
/// when the surface opened. `fg_ours`: `fg` is StackFan's. `recorded_alive`:
/// `recorded` still exists.
pub fn focus(fg: isize, recorded: isize, fg_ours: bool, recorded_alive: bool) -> Focus {
    if fg == 0 || fg == recorded || fg_ours {
        Focus::Ours
    } else if recorded == 0 || !recorded_alive {
        Focus::Reanchor
    } else {
        Focus::Other
    }
}

pub struct KeyGate {
    down: [bool; 256],
    /// Held when the surface opened: the app's until released.
    held_at_open: [bool; 256],
    /// When a key last went to an app.
    last_typed: Option<u32>,
    open: bool,
    typing: bool,
    lost: bool,
}

impl Default for KeyGate {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyGate {
    pub const fn new() -> KeyGate {
        KeyGate { down: [false; 256], held_at_open: [false; 256], last_typed: None, open: false, typing: false, lost: false }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The key is down now (as far as the hook has seen).
    pub fn is_down(&self, vk: usize) -> bool {
        self.down[vk & 0xFF]
    }

    /// A surface opened at `now`.
    pub fn open(&mut self, now: u32) {
        if self.open {
            return;
        }
        self.open = true;
        self.lost = false;
        self.typing = self.last_typed.is_some_and(|t| now.wrapping_sub(t) < TYPING_GAP_MS);
        self.held_at_open = self.down;
    }

    /// No surface is open any more.
    pub fn close(&mut self) {
        self.open = false;
        self.typing = false;
        self.lost = false;
        self.held_at_open = [false; 256];
    }

    /// A key went up.
    pub fn up(&mut self, vk: usize) {
        self.down[vk & 0xFF] = false;
        self.held_at_open[vk & 0xFF] = false;
    }

    /// A key went down that StackFan took for something else (a shortcut):
    /// it is down, but it wasn't typing.
    pub fn taken(&mut self, vk: usize) {
        self.down[vk & 0xFF] = true;
    }

    /// A key went down at `now`. `claimed`: the open surface uses this key
    /// (plain, no Ctrl/Alt/Win). `modifier`: Shift, Ctrl, Alt or Win.
    /// `focus_ours`: the foreground window is the one focused when the surface
    /// opened, or StackFan's own.
    pub fn down(&mut self, vk: usize, now: u32, claimed: bool, modifier: bool, focus_ours: bool) -> Route {
        let vk = vk & 0xFF;
        let repeat = std::mem::replace(&mut self.down[vk], true);
        let route = self.route(vk, repeat, now, claimed, focus_ours);
        let reached_app = matches!(route, Route::Pass | Route::Lost { swallow: false });
        if reached_app && !modifier {
            self.last_typed = Some(now);
        }
        route
    }

    fn route(&mut self, vk: usize, repeat: bool, now: u32, claimed: bool, focus_ours: bool) -> Route {
        if !self.open || self.held_at_open[vk] {
            return Route::Pass;
        }
        if !focus_ours || self.lost {
            // Tell the surface once. Until it's gone, its keys go nowhere.
            let first = !std::mem::replace(&mut self.lost, true);
            return match (first, claimed) {
                (true, _) => Route::Lost { swallow: claimed },
                (false, true) => Route::Drop,
                (false, false) => Route::Pass,
            };
        }
        if !claimed {
            return Route::Pass;
        }
        if vk == VK_ESCAPE {
            return Route::Take { repeat };
        }
        if self.typing {
            if self.last_typed.is_some_and(|t| now.wrapping_sub(t) < TYPING_GAP_MS) {
                return Route::Pass;
            }
            self.typing = false;
        }
        Route::Take { repeat }
    }
}

/// What the keyboard hook does with a key-down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Let it through.
    Pass,
    /// Swallow it.
    Swallow,
    /// Swallow it and hand it to the open surface.
    Forward { repeat: bool },
    /// Close the surface (focus left); swallow the key if `swallow`.
    Lost { swallow: bool },
}

/// The open surface, as the hook sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opening {
    /// Bumped each time a surface opens, so the gate starts afresh.
    pub epoch: usize,
    pub at: u32,
}

/// The hook's key routing: the gate, plus which keys StackFan owns until
/// they're released. Shortcuts taken elsewhere in the hook call `taken`.
pub struct Router {
    gate: KeyGate,
    owned: [bool; 256],
    epoch: usize,
}

impl Default for Router {
    fn default() -> Self {
        Self::new()
    }
}

impl Router {
    pub const fn new() -> Router {
        Router { gate: KeyGate::new(), owned: [false; 256], epoch: 0 }
    }

    /// A key went up. True: swallow it (StackFan had its key-down).
    pub fn up(&mut self, vk: usize) -> bool {
        self.gate.up(vk);
        std::mem::take(&mut self.owned[vk & 0xFF])
    }

    /// StackFan took this key-down for something else (a shortcut, the recorder).
    pub fn taken(&mut self, vk: usize) {
        self.owned[vk & 0xFF] = true;
        self.gate.taken(vk);
    }

    /// A key-down at `now`. `surface`: the open surface, if any. `claimed`:
    /// the surface uses this key and no Ctrl/Alt/Win is held. `focus_ours`:
    /// see `focus` (Reanchor counts as ours).
    pub fn down(&mut self, vk: usize, now: u32, surface: Option<Opening>, claimed: bool, modifier: bool, focus_ours: bool) -> Decision {
        let vk = vk & 0xFF;
        // Autorepeat of a key StackFan took stays StackFan's.
        let owned_repeat = self.owned[vk] && self.gate.is_down(vk);
        match surface {
            Some(o) if self.epoch != o.epoch || !self.gate.is_open() => {
                self.epoch = o.epoch;
                self.gate.close();
                self.gate.open(o.at);
            }
            None if self.gate.is_open() => self.gate.close(),
            _ => {}
        }
        let claimed = claimed && surface.is_some();
        let decision = match self.gate.down(vk, now, claimed, modifier, focus_ours) {
            Route::Take { repeat } => Decision::Forward { repeat },
            Route::Drop => Decision::Swallow,
            Route::Lost { swallow } => Decision::Lost { swallow: swallow || owned_repeat },
            Route::Pass if owned_repeat => Decision::Swallow,
            Route::Pass => Decision::Pass,
        };
        if !matches!(decision, Decision::Pass | Decision::Lost { swallow: false }) {
            self.owned[vk] = true;
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const X: usize = 0x58;

    fn vk(c: char) -> usize {
        c.to_ascii_uppercase() as usize
    }

    /// Types `text` one key every `gap` ms from `t`, returning the routes and the end time.
    fn type_text(g: &mut KeyGate, text: &str, mut t: u32, gap: u32) -> (Vec<Route>, u32) {
        let mut routes = Vec::new();
        for c in text.chars() {
            routes.push(g.down(vk(c), t, true, false, true));
            g.up(vk(c));
            t += gap;
        }
        (routes, t)
    }

    #[test]
    fn typing_explorer_while_a_surface_opens_types_all_of_it() {
        let mut g = KeyGate::new();
        // "e" typed, then a gesture opens the fan 120 ms later; the rest follows.
        let (first, t) = type_text(&mut g, "e", 1000, 120);
        assert_eq!(first, vec![Route::Pass]);
        g.open(t);
        let (rest, t) = type_text(&mut g, "xplorer", t, 120);
        assert!(rest.iter().all(|r| *r == Route::Pass), "{rest:?}");
        // After a rest the surface takes keys.
        assert_eq!(g.down(X, t + TYPING_GAP_MS, true, false, true), Route::Take { repeat: false });
    }

    #[test]
    fn surface_opened_at_rest_takes_keys_at_once() {
        let mut g = KeyGate::new();
        type_text(&mut g, "hello", 0, 100);
        g.open(10_000);
        assert_eq!(g.down(vk('j'), 10_010, true, false, true), Route::Take { repeat: false });
    }

    #[test]
    fn x_held_when_a_surface_opens_stays_the_apps_until_released() {
        let mut g = KeyGate::new();
        assert_eq!(g.down(X, 0, true, false, true), Route::Pass);
        g.open(5_000);
        // Autorepeat for seconds, pointer crossing two windows: never the surface's.
        for t in (5_000..8_000).step_by(33) {
            assert_eq!(g.down(X, t, true, false, true), Route::Pass);
        }
        g.up(X);
        // A fresh press after the rest is the surface's.
        assert_eq!(g.down(X, 8_000 + TYPING_GAP_MS, true, false, true), Route::Take { repeat: false });
    }

    #[test]
    fn x_held_inside_a_surface_is_one_press_then_repeats() {
        let mut g = KeyGate::new();
        g.open(0);
        assert_eq!(g.down(X, 1_000, true, false, true), Route::Take { repeat: false });
        for t in (1_500..4_000).step_by(33) {
            assert_eq!(g.down(X, t, true, false, true), Route::Take { repeat: true });
        }
        g.up(X);
        assert_eq!(g.down(X, 4_100, true, false, true), Route::Take { repeat: false });
    }

    #[test]
    fn esc_is_always_the_surfaces() {
        let mut g = KeyGate::new();
        type_text(&mut g, "ab", 0, 50);
        g.open(100);
        assert_eq!(g.down(VK_ESCAPE, 120, true, false, true), Route::Take { repeat: false });
    }

    #[test]
    fn own_shortcuts_and_modifiers_dont_count_as_typing() {
        let mut g = KeyGate::new();
        // Ctrl+Alt+Space, swallowed by tiling (taken, not typed), opens the overview.
        g.down(0x11, 0, false, true, true);
        g.down(0x12, 10, false, true, true);
        g.taken(0x20);
        g.up(0x20);
        g.up(0x11);
        g.up(0x12);
        g.open(30);
        assert_eq!(g.down(0x27, 60, true, false, true), Route::Take { repeat: false });
    }

    #[test]
    fn focus_moving_to_another_program_hands_keys_back() {
        let mut g = KeyGate::new();
        g.open(0);
        assert_eq!(g.down(X, 1_000, true, false, false), Route::Lost { swallow: true });
        g.up(X);
        assert_eq!(g.down(X, 1_100, true, false, false), Route::Drop, "the surface's keys go nowhere while it closes");
        assert_eq!(g.down(X, 1_200, true, false, true), Route::Drop, "lost until the surface closes");
        assert_eq!(g.down(0x70, 1_250, false, false, false), Route::Pass, "other keys reach the new window");
        g.up(0x70);
        g.up(X);
        g.close();
        g.open(5_000);
        assert_eq!(g.down(X, 6_000, true, false, true), Route::Take { repeat: false });
    }

    #[test]
    fn unclaimed_keys_and_closed_surfaces_pass() {
        let mut g = KeyGate::new();
        assert_eq!(g.down(X, 0, true, false, true), Route::Pass);
        g.up(X);
        g.open(10_000);
        assert_eq!(g.down(0x70, 10_100, false, false, true), Route::Pass);
    }

    // ------------------------------------------------ Router: what the hook does

    const ENTER: usize = 0x0D;
    const CTRL: usize = 0x11;
    const C: usize = 0x43;
    const L: usize = 0x4C;
    const OPEN: Option<Opening> = Some(Opening { epoch: 1, at: 0 });
    const A: isize = 0xA0;
    const C_WIN: isize = 0xC0;

    /// A plain key-down as the hook routes it: claimed while a surface is open.
    fn press(r: &mut Router, vk: usize, t: u32, surface: Option<Opening>, focus_ours: bool) -> Decision {
        r.down(vk, t, surface, surface.is_some(), false, focus_ours)
    }

    #[test]
    fn closing_the_focused_window_keeps_the_surface_its_keys() {
        // A had the focus when the fan opened; x closed it and Windows focused C.
        assert_eq!(focus(C_WIN, A, false, false), Focus::Reanchor);
        // So the next command is the surface's, not C's.
        let mut r = Router::new();
        let ours = !matches!(focus(C_WIN, A, false, false), Focus::Other);
        assert_eq!(press(&mut r, L, 1_000, OPEN, ours), Decision::Forward { repeat: false });
        assert!(r.up(L));
        // From then on C is where the focus counts as being.
        assert_eq!(focus(C_WIN, C_WIN, false, true), Focus::Ours);
    }

    #[test]
    fn a_real_switch_closes_the_surface_and_its_keys_never_reach_the_new_window() {
        // A is still there; the user switched to C (Alt+Tab, a click).
        assert_eq!(focus(C_WIN, A, false, true), Focus::Other);
        let mut r = Router::new();
        assert_eq!(press(&mut r, L, 1_000, OPEN, false), Decision::Lost { swallow: true });
        assert!(r.up(L), "its key-up goes nowhere too");
        // A quick second command before the surface is gone: swallowed, not run in C.
        assert_eq!(press(&mut r, ENTER, 1_020, OPEN, false), Decision::Swallow);
        assert!(r.up(ENTER));
        assert_eq!(press(&mut r, 0x58, 1_040, OPEN, false), Decision::Swallow);
        assert!(r.up(0x58));
        // Shortcuts reach C meanwhile.
        assert_eq!(r.down(CTRL, 1_050, OPEN, false, true, false), Decision::Pass);
        assert_eq!(r.down(C, 1_060, OPEN, false, false, false), Decision::Pass);
        assert!(!r.up(C));
        assert!(!r.up(CTRL));
        // Once the surface has closed, typing reaches C as usual.
        assert_eq!(press(&mut r, L, 1_200, None, true), Decision::Pass);
        assert!(!r.up(L));
    }

    #[test]
    fn a_non_command_key_on_a_real_switch_goes_through() {
        let mut r = Router::new();
        assert_eq!(r.down(0x70 /* F1 */, 1_000, OPEN, false, false, false), Decision::Lost { swallow: false });
        assert!(!r.up(0x70));
    }

    #[test]
    fn enter_held_through_a_pick_never_repeats_into_the_picked_window() {
        let mut r = Router::new();
        assert_eq!(press(&mut r, ENTER, 1_000, OPEN, true), Decision::Forward { repeat: false });
        // The launcher closed and switched windows; Enter is still held.
        for t in (1_500..3_000).step_by(33) {
            assert_eq!(press(&mut r, ENTER, t, None, true), Decision::Swallow);
        }
        assert!(r.up(ENTER), "and its key-up");
        // The next press is the new window's.
        assert_eq!(press(&mut r, ENTER, 3_100, None, true), Decision::Pass);
        assert!(!r.up(ENTER));
    }

    #[test]
    fn x_held_while_the_surface_closes_and_a_modifier_goes_down_stays_ours() {
        let mut r = Router::new();
        assert_eq!(press(&mut r, 0x58, 1_000, OPEN, true), Decision::Forward { repeat: false });
        // Ctrl goes down mid-hold: x is no longer a claimed plain key, still ours.
        assert_eq!(r.down(CTRL, 1_100, OPEN, false, true, true), Decision::Pass);
        assert_eq!(r.down(0x58, 1_133, OPEN, false, false, true), Decision::Swallow);
        // Focus moves and the surface closes; x still repeats: still ours.
        assert_eq!(r.down(0x58, 1_166, OPEN, false, false, false), Decision::Lost { swallow: true });
        assert_eq!(r.down(0x58, 1_200, None, false, false, true), Decision::Swallow);
        assert!(r.up(0x58));
        assert!(!r.up(CTRL));
        assert_eq!(press(&mut r, 0x58, 2_000, None, true), Decision::Pass);
    }

    #[test]
    fn repeats_while_open_still_search_and_move() {
        let mut r = Router::new();
        assert_eq!(press(&mut r, 0x28 /* Down */, 1_000, OPEN, true), Decision::Forward { repeat: false });
        assert_eq!(press(&mut r, 0x28, 1_500, OPEN, true), Decision::Forward { repeat: true });
        assert_eq!(press(&mut r, 0x28, 1_533, OPEN, true), Decision::Forward { repeat: true });
        assert!(r.up(0x28));
        assert_eq!(press(&mut r, 0x08 /* Backspace */, 2_000, OPEN, true), Decision::Forward { repeat: false });
        assert_eq!(press(&mut r, 0x08, 2_500, OPEN, true), Decision::Forward { repeat: true });
    }

    #[test]
    fn shortcuts_pass_through_an_open_surface() {
        let mut r = Router::new();
        assert_eq!(r.down(CTRL, 1_000, OPEN, false, true, true), Decision::Pass);
        assert_eq!(r.down(C, 1_010, OPEN, false, false, true), Decision::Pass, "Ctrl+C isn't claimed");
        assert!(!r.up(C));
        assert!(!r.up(CTRL));
    }

    #[test]
    fn typing_and_held_keys_at_opening_still_reach_the_app() {
        let mut r = Router::new();
        assert_eq!(press(&mut r, 0x45 /* e */, 1_000, None, true), Decision::Pass);
        assert!(!r.up(0x45));
        let opened = Some(Opening { epoch: 2, at: 1_100 });
        assert_eq!(press(&mut r, 0x58, 1_200, opened, true), Decision::Pass, "still typing");
        assert!(!r.up(0x58));
        // A key held from before the opening repeats into the app.
        assert_eq!(press(&mut r, L, 3_000, None, true), Decision::Pass);
        let opened = Some(Opening { epoch: 3, at: 3_100 });
        assert_eq!(press(&mut r, L, 3_700, opened, true), Decision::Pass);
        assert!(!r.up(L));
        assert_eq!(press(&mut r, L, 4_400, opened, true), Decision::Forward { repeat: false });
    }

    #[test]
    fn a_shortcut_taken_elsewhere_keeps_its_repeats() {
        let mut r = Router::new();
        r.taken(0x20);
        assert_eq!(press(&mut r, 0x20, 1_500, None, true), Decision::Swallow);
        assert!(r.up(0x20));
        assert_eq!(press(&mut r, 0x20, 2_000, None, true), Decision::Pass);
    }
}
