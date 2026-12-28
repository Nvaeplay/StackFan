//! Pressing the left and right mouse buttons together, then swiping, acts in
//! one of four directions: sideways switches virtual desktops, up opens the
//! tiling overview and down closes the focused window. This is the decision,
//! as pure state: no Win32.
//!
//! Only a press of the button that goes first is held back (right, by
//! default: `settings::SwipeOrder`), for a moment in case the other one
//! follows. Any hold delays that press, and a drag that starts during it
//! reaches its app through SendInput instead of natively, which feels like
//! resistance; no window is short enough to avoid that (see chord_sim.rs),
//! so left presses, which start most drags, aren't held unless asked for. If it does, the two presses are a chord: nothing reaches the app
//! under the cursor until both buttons are up, and one swipe acts once:
//! sideways switches desktops, the content following the hand like on a
//! touchpad; up or down asks for the overview or a close (see `Side`). If it
//! doesn't (the time runs out, the button comes back up, the cursor moves off,
//! or another button or the wheel is used), the held events are handed back to
//! be sent again in order, with their own times, so clicks, double-clicks,
//! drags and right-click menus work as before, only a moment later.
//!
//! The hook swallows every move it holds or that belongs to a chord, so the
//! cursor stays where the first button went down. Each swallowed move from a
//! mouse then reports where the cursor would have gone from there: its own
//! step, not the sum of the steps so far, so both the swipe and the held path
//! add those steps up. A pen or a remote session reports positions instead
//! (`Event::absolute`), which are used as they are.

/// The second button must go down this soon after the first (ms) for the two
/// to be a chord. Every held press (right only, by default) reaches its app this much later,
/// unless it comes back up sooner (then the click goes out at once). X.org's
/// evdev driver waits as long to tell both buttons from one. To measure your
/// own presses: `cargo test --release chord_fixture::probe -- --ignored --nocapture`.
pub const CHORD_MS: u32 = 50;
/// A held press that moves further than this (px at 96 DPI) is a drag: it
/// goes out at once. Windows' own drag threshold (SM_CXDRAG).
pub const HOLD_SLOP: f32 = 4.0;
/// Travel along an axis that makes a swipe (px at 96 DPI), sideways or up and down.
pub const SWIPE_MIN: f32 = 60.0;
/// A swipe's travel along its axis must be at least this many times its
/// travel across it: within about 27 degrees of level (or of vertical).
/// Anything between, a diagonal, does nothing.
pub const SWIPE_RATIO: f32 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
}

impl Button {
    fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Down(Button),
    Up(Button),
    Move,
    /// Any other mouse message (the middle and side buttons, the wheels),
    /// kept so it can be sent again in its place.
    Other(u32),
}

/// One mouse event, as the hook saw it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    pub kind: Kind,
    pub x: i32,
    pub y: i32,
    /// When it happened (ms), on the clock that times the chord.
    pub t: u32,
    /// Its own time stamp, sent again with it.
    pub stamp: u32,
    /// The hook's `mouseData` (wheel distance, side button).
    pub data: u32,
    /// The device reports positions rather than steps.
    pub absolute: bool,
}

/// What a swipe asks for. The values travel in a message's wparam.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// The desktop to the left (Ctrl+Win+Left): a swipe to the right.
    Left,
    /// The desktop to the right (Ctrl+Win+Right): a swipe to the left.
    Right,
    /// The tiling overview (Ctrl+Alt+Space): a swipe up.
    Up,
    /// Close the focused window: a swipe down.
    Down,
}

/// What to do with an event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Let it through.
    Pass,
    /// Swallow it: it's held, or part of a chord.
    Take,
    /// Swallow it, and send these again in order (it included, last).
    Replay(Vec<Event>),
    /// Swallow it and act on the swipe (switch desktops, overview, close).
    Switch(Side),
}

#[derive(Debug)]
enum State {
    Idle,
    /// The first press, waiting for the second.
    Holding {
        first: Button,
        since: u32,
        /// Where the cursor is held, and where it would be by now.
        at: (i32, i32),
        to: (f32, f32),
        slop: f32,
        held: Vec<Event>,
    },
    /// Both buttons went down together.
    Chord {
        at: (i32, i32),
        travel: (f32, f32),
        /// Which buttons are still down.
        down: [bool; 2],
        min: f32,
        /// It acted already; the rest of the swipe does nothing.
        done: bool,
    },
}

#[derive(Debug)]
pub struct Chord {
    state: State,
    /// How long a press waits for the other button (ms).
    window: u32,
    /// How far a held press may move before it's a drag (px at 96 DPI).
    slop: f32,
}

impl Default for Chord {
    fn default() -> Self {
        Self::new()
    }
}

impl Chord {
    pub fn new() -> Self {
        Self::with(CHORD_MS, HOLD_SLOP)
    }

    /// Other timings than the defaults, for comparing them in tests. A slop
    /// of 0 ends the hold at the first move.
    pub fn with(window: u32, slop: f32) -> Self {
        Chord { state: State::Idle, window, slop }
    }

    /// Nothing held and no chord: every event but a press passes.
    pub fn idle(&self) -> bool {
        matches!(self.state, State::Idle)
    }

    /// Both buttons went down together and aren't both up yet.
    pub fn in_chord(&self) -> bool {
        matches!(self.state, State::Chord { .. })
    }

    /// When a held press goes out if nothing else happens first: call `tick`.
    pub fn deadline(&self) -> Option<u32> {
        match self.state {
            State::Holding { since, .. } => Some(since.wrapping_add(self.window)),
            _ => None,
        }
    }

    /// Time's up for a held press that's still waiting: the events to send again.
    pub fn tick(&mut self, now: u32) -> Option<Vec<Event>> {
        match &self.state {
            State::Holding { since, .. } if now.wrapping_sub(*since) >= self.window => match self.reset() {
                State::Holding { held, .. } => Some(held),
                _ => None,
            },
            _ => None,
        }
    }

    /// Feeds one event. `may_start` says whether a press may wait for a chord
    /// (the gesture is on, nothing else has the mouse, the other button isn't
    /// already down); `scale` is the DPI scale where the cursor is.
    pub fn on_event(&mut self, e: Event, may_start: bool, scale: f32) -> Verdict {
        match &mut self.state {
            State::Idle => match e.kind {
                Kind::Down(b) if may_start => {
                    let at = (e.x, e.y);
                    self.state = State::Holding {
                        first: b,
                        since: e.t,
                        at,
                        to: (e.x as f32, e.y as f32),
                        slop: self.slop * scale,
                        held: vec![e],
                    };
                    Verdict::Take
                }
                _ => Verdict::Pass,
            },
            State::Holding { first, since, at, to, slop, held } => {
                let late = e.t.wrapping_sub(*since) > self.window;
                match e.kind {
                    Kind::Down(b) if b != *first && !late => {
                        let at = (e.x, e.y);
                        let mut down = [false; 2];
                        down[first.index()] = true;
                        down[b.index()] = true;
                        self.state = State::Chord { at, travel: (0.0, 0.0), down, min: SWIPE_MIN * scale, done: false };
                        Verdict::Take
                    }
                    Kind::Move => {
                        // A late move (the timer hasn't caught up) ends the
                        // hold too, its own step included.
                        *to = reach(*to, *at, &e);
                        let moved = (to.0 - at.0 as f32).hypot(to.1 - at.1 as f32);
                        held.push(Event { x: to.0.round() as i32, y: to.1.round() as i32, ..e });
                        if moved > *slop || late { self.give_back() } else { Verdict::Take }
                    }
                    _ => {
                        // Anything else, at the cursor's held-back position.
                        held.push(Event { x: to.0.round() as i32, y: to.1.round() as i32, ..e });
                        self.give_back()
                    }
                }
            }
            State::Chord { at, travel, down, min, done } => match e.kind {
                Kind::Move => {
                    let to = reach((at.0 as f32 + travel.0, at.1 as f32 + travel.1), *at, &e);
                    *travel = (to.0 - at.0 as f32, to.1 - at.1 as f32);
                    if !*done && let Some(side) = swipe(*travel, *min) {
                        *done = true;
                        return Verdict::Switch(side);
                    }
                    Verdict::Take
                }
                Kind::Up(b) => {
                    down[b.index()] = false;
                    if *down == [false; 2] {
                        self.state = State::Idle;
                    }
                    Verdict::Take
                }
                // A press of a button that is already down means its release
                // was missed (Windows was on the secure desktop, say): start over.
                Kind::Down(b) if down[b.index()] => {
                    self.state = State::Idle;
                    self.on_event(e, may_start, scale)
                }
                Kind::Down(b) => {
                    down[b.index()] = true;
                    Verdict::Take
                }
                Kind::Other(_) => Verdict::Pass,
            },
        }
    }

    fn reset(&mut self) -> State {
        std::mem::replace(&mut self.state, State::Idle)
    }

    /// Ends a hold: everything held goes out again.
    fn give_back(&mut self) -> Verdict {
        match self.reset() {
            State::Holding { held, .. } => Verdict::Replay(held),
            _ => Verdict::Take,
        }
    }
}

/// Where a swallowed move takes the cursor from `to`, while it is held at `at`.
fn reach(to: (f32, f32), at: (i32, i32), e: &Event) -> (f32, f32) {
    if e.absolute {
        (e.x as f32, e.y as f32)
    } else {
        (to.0 + (e.x - at.0) as f32, to.1 + (e.y - at.1) as f32)
    }
}

/// Whether travel `(dx, dy)` is a swipe, and what it asks for. Both axes
/// use the same distance and ratio, so a diagonal is neither. Natural
/// direction sideways: swiping left brings the desktop on the right.
pub fn swipe((dx, dy): (f32, f32), min: f32) -> Option<Side> {
    if dx.abs() >= min && dx.abs() >= SWIPE_RATIO * dy.abs() {
        Some(if dx < 0.0 { Side::Right } else { Side::Left })
    } else if dy.abs() >= min && dy.abs() >= SWIPE_RATIO * dx.abs() {
        // Screen y grows downwards.
        Some(if dy < 0.0 { Side::Up } else { Side::Down })
    } else {
        None
    }
}

/// Where a swipe's action goes, decided off the hook's own state so tests
/// see the routing. Nothing here runs the action: the hook only posts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dispatch {
    /// The control window presses Ctrl+Win+Left or Right.
    Desktop(Side),
    /// Tiling's host window opens the overview (as Ctrl+Alt+Space would).
    Overview,
    /// The control window closes the window that has focus now: `Closer::close_focused`.
    CloseFocused,
    /// Tiling isn't on: a swipe up does nothing.
    Nothing,
}

/// What a swipe does. `overview`: tiling is built and turned on.
pub fn dispatch(side: Side, overview: bool) -> Dispatch {
    match side {
        Side::Left | Side::Right => Dispatch::Desktop(side),
        Side::Up if overview => Dispatch::Overview,
        Side::Up => Dispatch::Nothing,
        Side::Down => Dispatch::CloseFocused,
    }
}

/// What the hook does with an event, from `Gate::on_event`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hook {
    Pass,
    Take,
    /// Take it and act on the swipe.
    Switch(Side),
}

/// The hook's whole share of the gesture: the decision (`Chord`) and the
/// held events on their way back out. Everything the mouse hook does about
/// chords goes through here, so tests can drive the same routing the hook
/// runs (see chord_sim.rs).
///
/// Once held events are handed to the replay thread, every later event from
/// the mouse is swallowed and queued behind them until they're sent, so the
/// order holds. A swallowed move reports where the cursor would go from where
/// it really is, and the replayed batch moves it while later moves are still
/// arriving, so each queued move is turned back into its own step from the
/// cursor's real position (`applied`, kept up to date from every event that
/// gets through, replays included) and added to where the queue leaves the
/// cursor (`tail`). Taken as they came, they'd pull the cursor back to where
/// it was held, losing the drag's first few pixels on every batch.
#[derive(Debug, Default)]
pub struct Gate {
    chord: Chord,
    /// Events waiting to be sent again, in order.
    queue: Vec<Event>,
    /// When the replay thread was handed its batch, until it's sent.
    in_flight: Option<u32>,
    /// Where the cursor really is: the last position Windows applied.
    applied: (i32, i32),
    /// Where the cursor will be once everything queued and in flight is sent.
    tail: (f32, f32),
    /// Tests only: queue moves at the positions they report, as #16 did.
    #[cfg(test)]
    pub legacy: bool,
}

/// What became of one event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Out {
    pub hook: Hook,
    /// A press is held: call `Gate::tick` in this many ms.
    pub arm: Option<u32>,
    /// This press made a chord.
    pub chord_started: bool,
}

impl Gate {
    pub fn new() -> Self {
        Self::default()
    }

    /// See `Chord::with`.
    #[cfg(test)]
    pub fn with(window: u32, slop: f32) -> Self {
        Gate { chord: Chord::with(window, slop), ..Self::default() }
    }

    /// Feeds one event from the hook. `replayed`: it's one of ours, sent
    /// again, or another program's; it passes, and only says where the
    /// cursor is. `may_start` is asked only for a press that could start a hold:
    /// whether it may wait for the other button, and the DPI scale there.
    pub fn on_event(&mut self, e: Event, replayed: bool, may_start: impl FnOnce() -> (bool, f32)) -> Out {
        let out = |hook| Out { hook, arm: None, chord_started: false };
        if replayed {
            self.applied = (e.x, e.y);
            return out(Hook::Pass);
        }
        // Anything but a move happens where the cursor really is, taken or not.
        if e.kind != Kind::Move {
            self.applied = (e.x, e.y);
        }
        if self.in_flight.is_some() || !self.queue.is_empty() {
            let (x, y) = self.queued_at(&e);
            self.queue.push(Event { x, y, ..e });
            return out(Hook::Take);
        }
        // Ordinary movement costs nothing here.
        if self.chord.idle() && !matches!(e.kind, Kind::Down(_)) {
            self.applied = (e.x, e.y);
            return out(Hook::Pass);
        }
        let (may, scale) = if matches!(e.kind, Kind::Down(_)) { may_start() } else { (false, 1.0) };
        let started = self.chord.idle();
        let v = self.chord.on_event(e, may, scale);
        let arm = if started { self.chord.deadline().map(|d| d.wrapping_sub(e.t)) } else { None };
        let chord_started = v == Verdict::Take && matches!(e.kind, Kind::Down(_)) && self.chord.in_chord();
        let hook = match v {
            Verdict::Pass => {
                self.applied = (e.x, e.y);
                Hook::Pass
            }
            Verdict::Take => Hook::Take,
            Verdict::Replay(events) => {
                self.queue_held(events);
                Hook::Take
            }
            Verdict::Switch(side) => Hook::Switch(side),
        };
        Out { hook, arm, chord_started }
    }

    /// The held press's time may be up: Some(ms) to look again in, if it's
    /// still waiting.
    pub fn tick(&mut self, now: u32) -> Option<u32> {
        if let Some(events) = self.chord.tick(now) {
            self.queue_held(events);
            None
        } else {
            self.chord.deadline().map(|d| d.wrapping_sub(now).max(1))
        }
    }

    /// The next batch for the replay thread, unless it's still sending one.
    pub fn take_batch(&mut self, now: u32) -> Option<Vec<Event>> {
        if self.in_flight.is_some() || self.queue.is_empty() {
            return None;
        }
        self.in_flight = Some(now);
        Some(std::mem::take(&mut self.queue))
    }

    /// The replay thread sent its batch (or it's given up on).
    pub fn sent(&mut self) {
        self.in_flight = None;
    }

    /// When the batch being sent was handed over.
    pub fn in_flight_since(&self) -> Option<u32> {
        self.in_flight
    }

    fn queue_held(&mut self, events: Vec<Event>) {
        if let Some(last) = events.last() {
            self.tail = (last.x as f32, last.y as f32);
        }
        self.queue.extend(events);
    }

    /// Where an event behind a pending replay goes.
    fn queued_at(&mut self, e: &Event) -> (i32, i32) {
        #[cfg(test)]
        if self.legacy {
            return (e.x, e.y);
        }
        if e.kind == Kind::Move {
            self.tail = if e.absolute {
                (e.x as f32, e.y as f32)
            } else {
                (self.tail.0 + (e.x - self.applied.0) as f32, self.tail.1 + (e.y - self.applied.1) as f32)
            };
        }
        (self.tail.0.round() as i32, self.tail.1.round() as i32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(kind: Kind, x: i32, y: i32, t: u32) -> Event {
        Event { kind, x, y, t, stamp: t, data: 0, absolute: false }
    }
    const L: Button = Button::Left;
    const R: Button = Button::Right;

    /// Feeds events with the gesture on, at 96 DPI.
    fn feed(c: &mut Chord, events: &[Event]) -> Vec<Verdict> {
        events.iter().map(|&e| c.on_event(e, true, 1.0)).collect()
    }

    /// Presses both buttons at (100, 100) and returns the chord.
    fn chord() -> Chord {
        let mut c = Chord::new();
        feed(&mut c, &[ev(Kind::Down(L), 100, 100, 0), ev(Kind::Down(R), 100, 100, 20)]);
        assert!(c.in_chord());
        c
    }

    /// A swallowed move reports one step from the held cursor.
    fn step(dx: i32, dy: i32, t: u32) -> Event {
        ev(Kind::Move, 100 + dx, 100 + dy, t)
    }

    #[test]
    fn both_buttons_together_are_a_chord_in_either_order() {
        for (a, b) in [(L, R), (R, L)] {
            let mut c = Chord::new();
            let v = feed(&mut c, &[ev(Kind::Down(a), 5, 5, 1000), ev(Kind::Down(b), 5, 5, 1000 + CHORD_MS)]);
            assert_eq!(v, [Verdict::Take, Verdict::Take]);
            assert!(c.in_chord());
            assert_eq!(c.deadline(), None);
        }
    }

    #[test]
    fn a_click_goes_out_whole_the_moment_it_ends() {
        let mut c = Chord::new();
        let down = ev(Kind::Down(L), 10, 20, 500);
        assert_eq!(c.on_event(down, true, 1.0), Verdict::Take);
        assert_eq!(c.deadline(), Some(500 + CHORD_MS));
        let up = ev(Kind::Up(L), 10, 20, 530);
        assert_eq!(c.on_event(up, true, 1.0), Verdict::Replay(vec![down, up]));
        assert!(c.idle());
    }

    #[test]
    fn a_press_held_past_the_interval_goes_out_on_time() {
        let mut c = Chord::new();
        let down = ev(Kind::Down(R), 10, 20, u32::MAX - 10);
        c.on_event(down, true, 1.0);
        assert_eq!(c.tick((u32::MAX - 10).wrapping_add(CHORD_MS - 1)), None);
        assert_eq!(c.tick((u32::MAX - 10).wrapping_add(CHORD_MS)), Some(vec![down]));
        assert!(c.idle());
        // Its release, later, passes.
        assert_eq!(c.on_event(ev(Kind::Up(R), 10, 20, 200), true, 1.0), Verdict::Pass);
    }

    #[test]
    fn a_second_press_too_late_is_no_chord() {
        // The timer can run late; the times decide.
        let mut c = Chord::new();
        let a = ev(Kind::Down(L), 0, 0, 0);
        let b = ev(Kind::Down(R), 0, 0, CHORD_MS + 1);
        c.on_event(a, true, 1.0);
        assert_eq!(c.on_event(b, true, 1.0), Verdict::Replay(vec![a, b]));
        assert!(c.idle());
    }

    #[test]
    fn small_wobble_is_held_and_a_drag_goes_out_in_order() {
        let mut c = Chord::new();
        let down = ev(Kind::Down(L), 100, 100, 0);
        c.on_event(down, true, 1.0);
        // Each swallowed move is one step from (100, 100): +2, +1, +2 adds up to 5.
        assert_eq!(c.on_event(step(2, 0, 8), true, 1.0), Verdict::Take);
        assert_eq!(c.on_event(step(1, 1, 16), true, 1.0), Verdict::Take);
        let v = c.on_event(step(2, 0, 24), true, 1.0);
        let path = |v: &Verdict| match v {
            Verdict::Replay(e) => e.iter().map(|e| (e.kind, e.x, e.y, e.t)).collect::<Vec<_>>(),
            _ => vec![],
        };
        assert_eq!(
            path(&v),
            [(Kind::Down(L), 100, 100, 0), (Kind::Move, 102, 100, 8), (Kind::Move, 103, 101, 16), (Kind::Move, 105, 101, 24)]
        );
        assert!(c.idle());
    }

    #[test]
    fn a_move_after_the_interval_ends_the_hold_with_its_step() {
        let mut c = Chord::new();
        let down = ev(Kind::Down(L), 100, 100, 0);
        c.on_event(down, true, 1.0);
        // The timer is late: the move comes first, one 2 px step from (100, 100).
        let Verdict::Replay(e) = c.on_event(step(2, 0, CHORD_MS + 1), true, 1.0) else { panic!() };
        assert_eq!(e.iter().map(|e| (e.kind, e.x)).collect::<Vec<_>>(), [(Kind::Down(L), 100), (Kind::Move, 102)]);
        assert!(c.idle());
    }

    #[test]
    fn the_drag_slop_scales_with_dpi() {
        let mut c = Chord::new();
        c.on_event(ev(Kind::Down(L), 100, 100, 0), true, 2.0);
        assert_eq!(c.on_event(step(6, 0, 8), true, 2.0), Verdict::Take);
        assert!(matches!(c.on_event(step(3, 0, 16), true, 2.0), Verdict::Replay(_)));
    }

    #[test]
    fn a_release_after_wobble_goes_out_where_the_cursor_got_to() {
        let mut c = Chord::new();
        c.on_event(ev(Kind::Down(L), 100, 100, 0), true, 1.0);
        c.on_event(step(1, 1, 8), true, 1.0);
        let Verdict::Replay(e) = c.on_event(ev(Kind::Up(L), 100, 100, 20), true, 1.0) else { panic!() };
        assert_eq!((e[2].kind, e[2].x, e[2].y), (Kind::Up(L), 101, 101));
    }

    #[test]
    fn the_wheel_or_another_button_ends_the_hold_in_order() {
        let mut c = Chord::new();
        let down = ev(Kind::Down(L), 0, 0, 0);
        c.on_event(down, true, 1.0);
        let wheel = Event { kind: Kind::Other(0x020A), x: 0, y: 0, t: 10, stamp: 10, data: 120 << 16, absolute: false };
        assert_eq!(c.on_event(wheel, true, 1.0), Verdict::Replay(vec![down, wheel]));
    }

    #[test]
    fn nothing_is_held_when_the_gesture_cant_start() {
        let mut c = Chord::new();
        assert_eq!(c.on_event(ev(Kind::Down(L), 0, 0, 0), false, 1.0), Verdict::Pass);
        assert_eq!(c.on_event(ev(Kind::Down(R), 0, 0, 10), false, 1.0), Verdict::Pass);
        assert!(c.idle());
        assert_eq!(c.on_event(ev(Kind::Move, 3, 0, 20), true, 1.0), Verdict::Pass);
    }

    #[test]
    fn swiping_left_brings_the_desktop_on_the_right_once() {
        let mut c = chord();
        let mut verdicts = vec![];
        for i in 1..=20 {
            verdicts.push(c.on_event(step(-10, 1, 20 + i * 8), true, 1.0));
        }
        let switches: Vec<_> = verdicts.iter().filter(|v| matches!(v, Verdict::Switch(_))).collect();
        assert_eq!(switches, [&Verdict::Switch(Side::Right)]);
        // It fires as soon as the travel is enough: the sixth 10 px step.
        assert_eq!(verdicts[5], Verdict::Switch(Side::Right));
        // Everything else is swallowed, the releases too, and then it's over.
        assert!(verdicts.iter().all(|v| *v != Verdict::Pass));
        assert_eq!(c.on_event(ev(Kind::Up(L), 100, 100, 400), true, 1.0), Verdict::Take);
        assert!(c.in_chord());
        assert_eq!(c.on_event(ev(Kind::Up(R), 100, 100, 410), true, 1.0), Verdict::Take);
        assert!(c.idle());
    }

    #[test]
    fn swiping_right_brings_the_desktop_on_the_left() {
        let mut c = chord();
        let v = feed(&mut c, &[step(30, 0, 30), step(30, 0, 38)]);
        assert_eq!(v, [Verdict::Take, Verdict::Switch(Side::Left)]);
    }

    #[test]
    fn diagonal_or_short_motion_does_nothing() {
        let mut c = chord();
        // 120 px down and 80 px sideways: neither level nor vertical enough.
        let v = feed(&mut c, &(1..=10).map(|i| step(8, 12, 20 + i * 8)).collect::<Vec<_>>());
        assert!(v.iter().all(|v| *v == Verdict::Take));
        // The same diagonal the other way round, and up.
        for (dx, dy) in [(12, 8), (-12, -8), (8, -12), (-8, 12)] {
            let mut c = chord();
            let v = feed(&mut c, &(1..=15).map(|i| step(dx, dy, 20 + i * 8)).collect::<Vec<_>>());
            assert!(v.iter().all(|v| *v == Verdict::Take), "({dx}, {dy}): {v:?}");
        }
        let mut c = chord();
        // Not far enough.
        let v = feed(&mut c, &[step(-25, 0, 30), step(-25, 0, 38), ev(Kind::Up(L), 100, 100, 50)]);
        assert!(v.iter().all(|v| *v == Verdict::Take));
        assert_eq!(c.on_event(ev(Kind::Up(R), 100, 100, 60), true, 1.0), Verdict::Take);
        assert!(c.idle());
    }

    #[test]
    fn swiping_up_asks_for_the_overview_once() {
        let mut c = chord();
        let v = feed(&mut c, &(1..=20).map(|i| step(1, -10, 20 + i * 8)).collect::<Vec<_>>());
        assert_eq!(v.iter().filter(|v| matches!(v, Verdict::Switch(_))).count(), 1);
        // The sixth 10 px step, like sideways.
        assert_eq!(v[5], Verdict::Switch(Side::Up));
        assert_eq!(c.on_event(ev(Kind::Up(R), 100, 100, 400), true, 1.0), Verdict::Take);
        assert_eq!(c.on_event(ev(Kind::Up(L), 100, 100, 410), true, 1.0), Verdict::Take);
        assert!(c.idle());
    }

    #[test]
    fn swiping_down_asks_for_a_close_once() {
        let mut c = chord();
        let v = feed(&mut c, &(1..=20).map(|i| step(-1, 10, 20 + i * 8)).collect::<Vec<_>>());
        let acts: Vec<_> = v.iter().filter(|v| matches!(v, Verdict::Switch(_))).collect();
        assert_eq!(acts, [&Verdict::Switch(Side::Down)]);
        assert_eq!(v[5], Verdict::Switch(Side::Down));
    }

    #[test]
    fn one_action_per_chord_even_when_the_hand_turns() {
        // Down first, then back up and sideways: only the first counts.
        let mut c = chord();
        let mut steps: Vec<_> = (1..=7).map(|i| step(0, 10 * i, 20 + i as u32 * 8)).collect();
        steps.extend((1..=20).map(|i| step(-10 * i, 70 - 10 * i, 100 + i as u32 * 8)));
        let v = feed(&mut c, &steps);
        let acts: Vec<_> = v.iter().filter(|v| matches!(v, Verdict::Switch(_))).collect();
        assert_eq!(acts, [&Verdict::Switch(Side::Down)]);
    }

    #[test]
    fn each_direction_goes_to_its_own_action() {
        assert_eq!(dispatch(Side::Left, true), Dispatch::Desktop(Side::Left));
        assert_eq!(dispatch(Side::Right, false), Dispatch::Desktop(Side::Right));
        assert_eq!(dispatch(Side::Up, true), Dispatch::Overview);
        assert_eq!(dispatch(Side::Up, false), Dispatch::Nothing);
        assert_eq!(dispatch(Side::Down, false), Dispatch::CloseFocused);
        assert_eq!(dispatch(Side::Down, true), Dispatch::CloseFocused);
    }

    #[test]
    fn the_swipe_scales_with_dpi() {
        assert_eq!(swipe((-SWIPE_MIN, 0.0), SWIPE_MIN), Some(Side::Right));
        assert_eq!(swipe((-SWIPE_MIN, 0.0), SWIPE_MIN * 1.5), None);
        assert_eq!(swipe((SWIPE_MIN * 1.5, 0.0), SWIPE_MIN * 1.5), Some(Side::Left));
        // The ratio's edge counts.
        assert_eq!(swipe((100.0, 50.0), SWIPE_MIN), Some(Side::Left));
        assert_eq!(swipe((100.0, 51.0), SWIPE_MIN), None);
        // Up and down use the same distance and ratio.
        assert_eq!(swipe((0.0, -SWIPE_MIN), SWIPE_MIN), Some(Side::Up));
        assert_eq!(swipe((0.0, SWIPE_MIN), SWIPE_MIN), Some(Side::Down));
        assert_eq!(swipe((0.0, SWIPE_MIN), SWIPE_MIN * 1.5), None);
        assert_eq!(swipe((0.0, -SWIPE_MIN * 1.5), SWIPE_MIN * 1.5), Some(Side::Up));
        assert_eq!(swipe((50.0, 100.0), SWIPE_MIN), Some(Side::Down));
        assert_eq!(swipe((51.0, 100.0), SWIPE_MIN), None);
        assert_eq!(swipe((-50.0, -100.0), SWIPE_MIN), Some(Side::Up));
        // Just short on either axis, at 150%.
        assert_eq!(swipe((0.0, -SWIPE_MIN * 1.5 + 1.0), SWIPE_MIN * 1.5), None);
        // A perfect diagonal is never a swipe, however long.
        assert_eq!(swipe((500.0, 500.0), SWIPE_MIN), None);
        assert_eq!(swipe((-500.0, 500.0), SWIPE_MIN), None);
    }

    #[test]
    fn positions_from_a_pen_or_remote_session_are_used_as_they_are() {
        let abs = |x: i32, t: u32| Event { absolute: true, ..ev(Kind::Move, x, 100, t) };
        // Held: 2 px, then 3 px from the press: still within the slop.
        let mut c = Chord::new();
        c.on_event(ev(Kind::Down(L), 100, 100, 0), true, 1.0);
        assert_eq!(feed(&mut c, &[abs(102, 8), abs(103, 16)]), [Verdict::Take, Verdict::Take]);
        let Verdict::Replay(e) = c.on_event(abs(105, 24), true, 1.0) else { panic!() };
        assert_eq!(e.iter().map(|e| e.x).collect::<Vec<_>>(), [100, 102, 103, 105]);
        // A swipe: 70 px to the left, reported as positions.
        let mut c = chord();
        let v = feed(&mut c, &(1..=7).map(|i| abs(100 - i * 10, 20 + i as u32 * 8)).collect::<Vec<_>>());
        assert_eq!(v.iter().filter(|v| matches!(v, Verdict::Switch(Side::Right))).count(), 1);
        assert_eq!(v[5], Verdict::Switch(Side::Right));
    }

    #[test]
    fn pressing_a_button_again_during_the_chord_is_swallowed() {
        let mut c = chord();
        assert_eq!(c.on_event(ev(Kind::Up(L), 100, 100, 50), true, 1.0), Verdict::Take);
        assert_eq!(c.on_event(ev(Kind::Down(L), 100, 100, 60), true, 1.0), Verdict::Take);
        assert!(c.in_chord());
        // The middle button and the wheel still work.
        assert_eq!(c.on_event(ev(Kind::Other(0x020A), 100, 100, 70), true, 1.0), Verdict::Pass);
    }

    #[test]
    fn a_missed_release_heals_at_the_next_press() {
        let mut c = chord();
        c.on_event(ev(Kind::Up(R), 100, 100, 50), true, 1.0);
        // Left's release never came. Its next press starts over, as a fresh hold.
        let down = ev(Kind::Down(L), 300, 300, 5000);
        assert_eq!(c.on_event(down, true, 1.0), Verdict::Take);
        assert_eq!(c.deadline(), Some(5000 + CHORD_MS));
        let up = ev(Kind::Up(L), 300, 300, 5010);
        assert_eq!(c.on_event(up, true, 1.0), Verdict::Replay(vec![down, up]));
    }
}
