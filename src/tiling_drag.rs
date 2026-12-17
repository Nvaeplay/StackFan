//! What a title-bar drag means for tiling, as pure state: no Win32.
//!
//! While a window is dragged, the pointer has to rest on a drop target for a
//! moment before anything happens, so an ordinary drag that passes over other
//! windows never rearranges them. Resting on another window's edge (or on the
//! outer edge of an arrangement) arms a split; resting on the middle of a
//! window arms a tab group, which takes a longer, deliberate pause. Moving to
//! another target disarms the old one and starts the pause over; releasing
//! commits only what is armed at that moment.

/// Pointer movement (px) that still counts as resting.
pub const REST_SLOP: i32 = 6;
/// How long the pointer rests on an edge before the split is armed.
pub const EDGE_DWELL_MS: u32 = 220;
/// How long it rests on the middle of a window before a tab group is armed.
pub const CENTER_DWELL_MS: u32 = 650;
/// A docked window must be dragged this far (px) before it leaves its place,
/// so a click or a nudge on its title bar leaves the arrangement alone.
pub const PULL_OUT_PX: i32 = 24;

/// The kind of drop target under the pointer. The caller keeps the details
/// (which window, which side); the dwell only needs to know whether the
/// target changed and how long to wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Edge,
    Center,
}

/// What `Dwell::update` asks the caller to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Nothing new.
    None,
    /// The target under the pointer has been rested on long enough: show
    /// what releasing would do.
    Arm,
    /// The armed target is no longer under the pointer: put things back.
    Disarm,
}

/// Tracks how long the pointer has rested on one target. `T` identifies the
/// target (equal means the same target).
#[derive(Debug)]
pub struct Dwell<T> {
    current: Option<(T, Kind)>,
    since: u32,
    anchor: (i32, i32),
    armed: bool,
}

impl<T: PartialEq + Clone> Default for Dwell<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: PartialEq + Clone> Dwell<T> {
    pub fn new() -> Self {
        Dwell { current: None, since: 0, anchor: (0, 0), armed: false }
    }

    pub fn armed(&self) -> Option<&T> {
        if self.armed { self.current.as_ref().map(|(t, _)| t) } else { None }
    }

    /// Feeds the target under the pointer at `pt`, `now` ms.
    pub fn update(&mut self, target: Option<(T, Kind)>, pt: (i32, i32), now: u32) -> Change {
        let same = match (&self.current, &target) {
            (Some((a, ka)), Some((b, kb))) => a == b && ka == kb,
            (None, None) => true,
            _ => false,
        };
        if !same {
            let was_armed = self.armed;
            self.current = target;
            self.since = now;
            self.anchor = pt;
            self.armed = false;
            return if was_armed { Change::Disarm } else { Change::None };
        }
        let Some((_, kind)) = &self.current else { return Change::None };
        if self.armed {
            return Change::None;
        }
        // Still moving: the pause starts over from here.
        if (pt.0 - self.anchor.0).abs() > REST_SLOP || (pt.1 - self.anchor.1).abs() > REST_SLOP {
            self.anchor = pt;
            self.since = now;
            return Change::None;
        }
        let wait = match kind {
            Kind::Edge => EDGE_DWELL_MS,
            Kind::Center => CENTER_DWELL_MS,
        };
        if now.wrapping_sub(self.since) >= wait {
            self.armed = true;
            return Change::Arm;
        }
        Change::None
    }

    /// Forgets the target.
    #[cfg(test)]
    /// Returns Disarm if something was armed.
    pub fn clear(&mut self) -> Change {
        let was = self.armed;
        self.current = None;
        self.armed = false;
        if was { Change::Disarm } else { Change::None }
    }
}

/// Which edge of a docked window a native resize moved, from its slot and its
/// frame now. One edge at a time; None when nothing moved (or it only moved).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

pub fn resized_edge(slot: (i32, i32, i32, i32), now: (i32, i32, i32, i32)) -> Option<(Edge, i32)> {
    let (sl, st, sr, sb) = slot;
    let (l, t, r, b) = now;
    // A move keeps the size; that isn't a resize.
    if r - l == sr - sl && b - t == sb - st {
        return None;
    }
    let moved = [(Edge::Left, l - sl, l), (Edge::Right, r - sr, r), (Edge::Top, t - st, t), (Edge::Bottom, b - sb, b)];
    moved.into_iter().filter(|(_, d, _)| *d != 0).max_by_key(|(_, d, _)| d.abs()).map(|(e, _, pos)| (e, pos))
}

/// The window's new left/top when it leaves an arrangement at `own` size: the
/// point of the title bar under the pointer stays under it.
pub fn float_origin(frame: (i32, i32, i32, i32), own: (i32, i32), pt: (i32, i32)) -> (i32, i32) {
    let (l, t, r, _) = frame;
    let w = (r - l).max(1);
    let fx = (pt.0 - l) as f32 / w as f32;
    let x = pt.0 - (fx.clamp(0.0, 1.0) * own.0 as f32).round() as i32;
    let y = t.min(pt.1 - 8);
    (x, y)
}

/// The smallest rectangle, at least `target` and within `work`, that has
/// room for `need` (w, h). It grows from `target` in the direction the
/// incoming window docks (`toward`: -1, 0 or 1 per axis; 0 grows both ways
/// evenly) and slides back inside `work` if it would leave it. None when the
/// work area itself is too small. Works with negative coordinates (monitors
/// left of or above the primary).
pub fn grow_to_fit(target: (i32, i32, i32, i32), work: (i32, i32, i32, i32), need: (i32, i32), toward: (i32, i32)) -> Option<(i32, i32, i32, i32)> {
    let (wl, wt, wr, wb) = work;
    let (l, t, r, b) = (target.0.max(wl), target.1.max(wt), target.2.min(wr), target.3.min(wb));
    let (w, h) = ((r - l).max(need.0), (b - t).max(need.1));
    if w > wr - wl || h > wb - wt {
        return None;
    }
    let grow = |lo: i32, hi: i32, len: i32, dir: i32, min: i32, max: i32| {
        let extra = len - (hi - lo);
        let lo = match dir {
            d if d > 0 => lo,
            d if d < 0 => lo - extra,
            _ => lo - extra / 2,
        };
        let lo = lo.clamp(min, max - len);
        (lo, lo + len)
    };
    let (nl, nr) = grow(l, r, w, toward.0, wl, wr);
    let (nt, nb) = grow(t, b, h, toward.1, wt, wb);
    Some((nl, nt, nr, nb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passing_over_a_target_never_arms_it() {
        let mut d = Dwell::new();
        for i in 0..20 {
            assert_eq!(d.update(Some((1, Kind::Edge)), (i * 20, 0), i as u32 * 16), Change::None);
        }
        assert!(d.armed().is_none());
    }

    #[test]
    fn resting_on_an_edge_arms_it_and_leaving_disarms() {
        let mut d = Dwell::new();
        assert_eq!(d.update(Some((7, Kind::Edge)), (100, 100), 0), Change::None);
        assert_eq!(d.update(Some((7, Kind::Edge)), (102, 101), 100), Change::None);
        assert_eq!(d.update(Some((7, Kind::Edge)), (101, 100), EDGE_DWELL_MS), Change::Arm);
        assert_eq!(d.armed(), Some(&7));
        // Small wiggles keep it armed.
        assert_eq!(d.update(Some((7, Kind::Edge)), (130, 100), 400), Change::None);
        assert_eq!(d.update(None, (900, 100), 420), Change::Disarm);
        assert!(d.armed().is_none());
    }

    #[test]
    fn the_middle_needs_a_longer_pause() {
        let mut d = Dwell::new();
        d.update(Some((3, Kind::Center)), (0, 0), 0);
        assert_eq!(d.update(Some((3, Kind::Center)), (0, 0), EDGE_DWELL_MS + 10), Change::None);
        assert_eq!(d.update(Some((3, Kind::Center)), (0, 0), CENTER_DWELL_MS), Change::Arm);
    }

    #[test]
    fn switching_targets_restarts_the_pause() {
        let mut d = Dwell::new();
        d.update(Some((1, Kind::Edge)), (0, 0), 0);
        assert_eq!(d.update(Some((1, Kind::Edge)), (0, 0), 300), Change::Arm);
        assert_eq!(d.update(Some((2, Kind::Edge)), (0, 0), 310), Change::Disarm);
        assert_eq!(d.update(Some((2, Kind::Edge)), (0, 0), 400), Change::None);
        assert_eq!(d.update(Some((2, Kind::Edge)), (0, 0), 310 + EDGE_DWELL_MS), Change::Arm);
        assert_eq!(d.clear(), Change::Disarm);
        assert_eq!(d.clear(), Change::None);
    }

    #[test]
    fn a_resize_reports_the_edge_that_moved() {
        let slot = (0, 0, 500, 400);
        assert_eq!(resized_edge(slot, (0, 0, 560, 400)), Some((Edge::Right, 560)));
        assert_eq!(resized_edge(slot, (-30, 0, 500, 400)), Some((Edge::Left, -30)));
        assert_eq!(resized_edge(slot, (0, 0, 500, 350)), Some((Edge::Bottom, 350)));
        assert_eq!(resized_edge(slot, (10, 10, 510, 410)), None);
    }

    #[test]
    fn a_pair_grows_only_as_much_as_it_needs_toward_the_dock() {
        let work = (0, 0, 3840, 1600);
        // Room already: the target's frame is kept.
        assert_eq!(grow_to_fit((100, 100, 1300, 800), work, (1000, 500), (1, 0)), Some((100, 100, 1300, 800)));
        // Docking on the right of a 900x600 window with minimums 500 + 6 + 700.
        assert_eq!(grow_to_fit((1000, 500, 1900, 1100), work, (1206, 600), (1, 0)), Some((1000, 500, 2206, 1100)));
        // On the left, it grows leftward.
        assert_eq!(grow_to_fit((1000, 500, 1900, 1100), work, (1206, 600), (-1, 0)), Some((694, 500, 1900, 1100)));
        // Against the work area's edge it slides back inside.
        assert_eq!(grow_to_fit((3000, 500, 3800, 1100), work, (1206, 600), (1, 0)), Some((2634, 500, 3840, 1100)));
        // Top/bottom grows down, staying above the taskbar.
        assert_eq!(grow_to_fit((100, 1200, 900, 1550), (0, 0, 3840, 1560), (800, 966), (0, 1)), Some((100, 594, 900, 1560)));
        // A monitor left of the primary.
        assert_eq!(grow_to_fit((-1800, 200, -1000, 700), (-1920, 0, 0, 1040), (1446, 500), (1, 0)), Some((-1800, 200, -354, 700)));
        // Too big for the work area.
        assert_eq!(grow_to_fit((0, 0, 900, 600), (0, 0, 1920, 1040), (2166, 600), (1, 0)), None);
    }

    #[test]
    fn floating_out_keeps_the_grab_point_under_the_pointer() {
        // Grabbed at the middle of a 1000 px wide slot; its own width is 400.
        let (x, y) = float_origin((0, 0, 1000, 800), (400, 300), (500, 10));
        assert_eq!((x, y), (300, 0));
    }
}
