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
//! - If focus moves to another program's window while a surface is open,
//!   keys go to that window again and the surface is told (`Route::Lost`).
//! - Esc is always the surface's: it never destroys anything.
//!
//! Keys StackFan itself swallowed (its own shortcuts) don't count as typing,
//! so Ctrl+Alt+Space followed at once by an arrow moves in the overview.
//! Modifiers never count either.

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
    /// Focus went to another program: let it through, and close the surface.
    Lost,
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
        if route != (Route::Take { repeat }) && !modifier {
            self.last_typed = Some(now);
        }
        route
    }

    fn route(&mut self, vk: usize, repeat: bool, now: u32, claimed: bool, focus_ours: bool) -> Route {
        if !self.open {
            return Route::Pass;
        }
        if !focus_ours {
            // Tell the surface once; afterwards it's closing, keys go through.
            return if std::mem::replace(&mut self.lost, true) { Route::Pass } else { Route::Lost };
        }
        if self.lost || !claimed || self.held_at_open[vk] {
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
        assert_eq!(g.down(X, 1_000, true, false, false), Route::Lost);
        g.up(X);
        assert_eq!(g.down(X, 1_100, true, false, false), Route::Pass);
        assert_eq!(g.down(X, 1_200, true, false, true), Route::Pass, "lost until the surface closes");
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
}
