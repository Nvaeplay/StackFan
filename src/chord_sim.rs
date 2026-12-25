//! A model of the mouse path through the desktop-swipe hook, for tests: no
//! hooks, no SendInput, no real input. It drives the hook's own routing
//! (`chord::Gate`, the code `hooks::chord_mouse` runs) with a modelled
//! Windows (a cursor that stays put while the hook swallows moves, swallowed
//! moves reporting where the cursor would go from there), a modelled replay
//! thread that sends batches back after a set delay, and an app that records
//! what reaches it.
//!
//! Every time here is simulated. The replay thread's delays are assumptions,
//! not measurements of Windows; what the model does show exactly is what the
//! routing holds back, for how long relative to the press, and where it puts
//! each event. `report` prints the before/after table:
//! `cargo test --release chord_sim::report -- --ignored --nocapture`.

use std::collections::BinaryHeap;

use crate::chord::{Button, CHORD_MS, Event, Gate, Hook, Kind, Side};

/// A physical event from the mouse, at `t` µs.
#[derive(Clone, Copy, Debug)]
pub enum Phys {
    Down(Button),
    Up(Button),
    /// One report's step (px, after Windows' pointer speed).
    Move(i32, i32),
    Wheel,
}

#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// From handing a batch to the replay thread until SendInput puts it in
    /// the input stream (µs).
    pub inject_us: u64,
    /// From then until the hook thread hears it's sent (µs).
    pub post_us: u64,
    /// How late the hold timer fires (µs).
    pub timer_late_us: u64,
}

pub const TIMING: Timing = Timing { inject_us: 300, post_us: 100, timer_late_us: 500 };
/// A busier machine: the replay thread takes a couple of milliseconds to wake.
pub const SLOW: Timing = Timing { inject_us: 2000, post_us: 500, timer_late_us: 1000 };

#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// The desktop swipe is on.
    pub swipe: bool,
    /// The DPI scale under the cursor.
    pub scale: f32,
    /// Queue moves behind a replay at their reported positions (#16).
    pub legacy: bool,
    pub timing: Timing,
    /// How long a press waits for the other button (ms).
    pub window: u32,
    /// How far a held press may move before it's a drag (px at 96 DPI); 0
    /// ends the hold at the first move.
    pub slop: f32,
    /// Only right presses wait (the left button always passes).
    pub right_first: bool,
    /// Tiling's mouse path runs after the gate, as in `hooks::mouse_proc`,
    /// for presses off any seam (a title-bar drag, a click in a window).
    pub tiling: bool,
}

/// What reached the app under the cursor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Got {
    pub t_us: u64,
    pub kind: Kind,
    pub at: (i32, i32),
}

#[derive(Debug, Default)]
pub struct Run {
    pub got: Vec<Got>,
    pub switches: Vec<Side>,
    /// Where the cursor is after everything, and where the hand put it.
    pub cursor: (i32, i32),
    pub ideal: (i32, i32),
    /// The furthest the cursor ever trailed the hand while moving (px).
    pub max_lag: f32,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Job {
    // Ordered so that at the same time, the input stream goes first.
    Real(usize),
    Inject(usize),
    Sent,
    Timer,
}

const SCREEN: (i32, i32) = (3840, 2160);

/// Plays `script` (µs, event), starting with the cursor at `start`.
pub fn play(cfg: Config, start: (i32, i32), script: &[(u64, Phys)]) -> Run {
    let mut gate = Gate::with(cfg.window, cfg.slop);
    let mut seam = false;
    gate.legacy = cfg.legacy;
    let mut cursor = start;
    let mut ideal = start;
    // Buttons down as Windows sees them (GetAsyncKeyState).
    let mut down = [false; 2];
    let mut run = Run::default();
    let mut jobs: BinaryHeap<std::cmp::Reverse<(u64, Job)>> = BinaryHeap::new();
    let mut batches: Vec<Vec<Event>> = Vec::new();
    for (i, &(t, _)) in script.iter().enumerate() {
        jobs.push(std::cmp::Reverse((t, Job::Real(i))));
    }
    let clamp = |(x, y): (i32, i32)| (x.clamp(0, SCREEN.0 - 1), y.clamp(0, SCREEN.1 - 1));
    let ms = |t: u64| (t / 1000) as u32;
    // Windows applies an event that gets through.
    let apply = |e: &Event, t: u64, cursor: &mut (i32, i32), down: &mut [bool; 2], run: &mut Run| {
        *cursor = (e.x, e.y);
        match e.kind {
            Kind::Down(b) => down[b as usize] = true,
            Kind::Up(b) => down[b as usize] = false,
            _ => {}
        }
        run.got.push(Got { t_us: t, kind: e.kind, at: *cursor });
    };
    while let Some(std::cmp::Reverse((t, job))) = jobs.pop() {
        match job {
            Job::Real(i) => {
                let p = script[i].1;
                let (kind, at) = match p {
                    Phys::Move(dx, dy) => {
                        ideal = clamp((ideal.0 + dx, ideal.1 + dy));
                        (Kind::Move, clamp((cursor.0 + dx, cursor.1 + dy)))
                    }
                    Phys::Down(b) => (Kind::Down(b), cursor),
                    Phys::Up(b) => (Kind::Up(b), cursor),
                    Phys::Wheel => (Kind::Other(0x020A), cursor),
                };
                let e = Event { kind, x: at.0, y: at.1, t: ms(t), stamp: ms(t), data: 0, absolute: false };
                let other_down = |b: Button| down[1 - b as usize];
                let out = gate.on_event(e, false, || match kind {
                    Kind::Down(b) => (cfg.swipe && !other_down(b) && !(cfg.right_first && b == Button::Left), cfg.scale),
                    _ => (false, 1.0),
                });
                // Tiling's seam check comes next for whatever the gate passes.
                let tiling_takes = cfg.tiling && out.hook == Hook::Pass && {
                    use crate::tiling_drag::{Button as T, seam_step};
                    let b = match kind {
                        Kind::Down(Button::Left) => Some(T::Down),
                        Kind::Up(Button::Left) => Some(T::Up),
                        Kind::Move => Some(T::Move),
                        _ => None,
                    };
                    b.is_some_and(|b| {
                        let step = seam_step(seam, b, false);
                        seam = step.pressed;
                        step.take
                    })
                };
                match out.hook {
                    Hook::Pass if tiling_takes => {}
                    Hook::Pass => apply(&e, t, &mut cursor, &mut down, &mut run),
                    Hook::Take => {}
                    Hook::Switch(side) => run.switches.push(side),
                }
                if let Some(arm) = out.arm {
                    jobs.push(std::cmp::Reverse((t + arm as u64 * 1000 + cfg.timing.timer_late_us, Job::Timer)));
                }
                if matches!(p, Phys::Move(..)) {
                    let lag = ((ideal.0 - cursor.0) as f32).hypot((ideal.1 - cursor.1) as f32);
                    run.max_lag = run.max_lag.max(lag);
                }
            }
            Job::Inject(b) => {
                for e in std::mem::take(&mut batches[b]) {
                    let out = gate.on_event(e, true, || (false, 1.0));
                    assert_eq!(out.hook, Hook::Pass);
                    apply(&e, t, &mut cursor, &mut down, &mut run);
                }
                jobs.push(std::cmp::Reverse((t + cfg.timing.post_us, Job::Sent)));
            }
            Job::Sent => gate.sent(),
            Job::Timer => {
                if let Some(again) = gate.tick(ms(t)) {
                    jobs.push(std::cmp::Reverse((t + again as u64 * 1000, Job::Timer)));
                }
            }
        }
        // flush_replay, after every event the hook thread handles.
        if let Some(batch) = gate.take_batch(ms(t)) {
            batches.push(batch);
            jobs.push(std::cmp::Reverse((t + cfg.timing.inject_us, Job::Inject(batches.len() - 1))));
        }
    }
    run.cursor = cursor;
    run.ideal = ideal;
    run
}

/// A press of `b` at `t0`, a drag starting `wait_ms` later of `px` px to the
/// right at `speed` px/ms reported at `hz`, then the release.
pub fn drag(b: Button, wait_ms: u64, hz: u64, speed: f32, px: i32) -> Vec<(u64, Phys)> {
    let t0 = 1_000_000;
    let mut s = vec![(t0, Phys::Down(b))];
    let period = 1_000_000 / hz;
    let (mut t, mut done, mut sum) = (t0 + wait_ms * 1000, 0, 0.0f32);
    while done < px {
        t += period;
        sum += speed * period as f32 / 1000.0;
        let step = (sum.floor() as i32 - done).min(px - done);
        if step > 0 {
            s.push((t, Phys::Move(step, 0)));
            done += step;
        }
    }
    s.push((t + 20_000, Phys::Up(b)));
    s
}

/// Measurements of one run against the script that made it.
#[derive(Debug)]
pub struct Measure {
    /// How late the first press reached the app (ms).
    pub press_delay: f32,
    /// How far from where it was pressed (px).
    pub press_off: f32,
    /// How late the first movement reached the app (ms).
    pub first_move_delay: f32,
    /// Movement steps that went backwards in a rightward drag.
    pub backward: usize,
    pub max_lag: f32,
    /// Where the cursor ended up, against the hand (px).
    pub end_off: f32,
    /// The buttons reached the app in the order they were pressed.
    pub order_ok: bool,
}

pub fn measure(script: &[(u64, Phys)], run: &Run) -> Measure {
    let first = |f: &dyn Fn(&Kind) -> bool| run.got.iter().find(|g| f(&g.kind));
    let phys_down = script.iter().find(|(_, p)| matches!(p, Phys::Down(_))).map(|p| p.0).unwrap_or(0);
    let phys_move = script.iter().find(|(_, p)| matches!(p, Phys::Move(..))).map(|p| p.0);
    let down = first(&|k| matches!(k, Kind::Down(_)));
    let press_delay = down.map_or(f32::NAN, |g| (g.t_us - phys_down) as f32 / 1000.0);
    let press_off = down.map_or(f32::NAN, |g| ((g.at.0 - 1000) as f32).hypot((g.at.1 - 500) as f32));
    let first_move_delay = match (phys_move, first(&|k| *k == Kind::Move)) {
        (Some(p), Some(g)) => (g.t_us as f32 - p as f32) / 1000.0,
        _ => f32::NAN,
    };
    let moves: Vec<i32> = run.got.iter().filter(|g| g.kind == Kind::Move).map(|g| g.at.0).collect();
    let backward = moves.windows(2).filter(|w| w[1] < w[0]).count();
    let end_off = ((run.cursor.0 - run.ideal.0) as f32).hypot((run.cursor.1 - run.ideal.1) as f32);
    let buttons = |k: Vec<Kind>| k.into_iter().filter(|k| matches!(k, Kind::Down(_) | Kind::Up(_))).collect::<Vec<_>>();
    let want = buttons(
        script
            .iter()
            .filter_map(|(_, p)| match p {
                Phys::Down(b) => Some(Kind::Down(*b)),
                Phys::Up(b) => Some(Kind::Up(*b)),
                _ => None,
            })
            .collect(),
    );
    let order_ok = buttons(run.got.iter().map(|g| g.kind).collect()) == want;
    Measure { press_delay, press_off, first_move_delay, backward, max_lag: run.max_lag, end_off, order_ok }
}

pub const START: (i32, i32) = (1000, 500);

pub fn cfg(swipe: bool, legacy: bool) -> Config {
    Config { swipe, scale: 1.0, legacy, timing: TIMING, window: CHORD_MS, slop: crate::chord::HOLD_SLOP, right_first: false, tiling: false }
}

/// The paths compared: the swipe off, #16 as shipped, its queue fixed, shorter
/// windows, ending the hold at the first move, and right-first (the default now).
pub fn variants() -> Vec<(&'static str, Config)> {
    let on = cfg(true, false);
    vec![
        ("off (native)", cfg(false, false)),
        ("#16 either 50ms", cfg(true, true)),
        ("either 50ms fixed", on),
        ("either 10ms", Config { window: 10, ..on }),
        ("either 5ms", Config { window: 5, ..on }),
        ("either 50ms slop0", Config { slop: 0.0, ..on }),
        ("either 10ms slop0", Config { window: 10, slop: 0.0, ..on }),
        ("either 5ms slop0", Config { window: 5, slop: 0.0, ..on }),
        ("right-first 50ms", Config { right_first: true, ..on }),
        ("right-first+tiling", Config { right_first: true, tiling: true, ..on }),
        ("off+tiling", Config { tiling: true, ..cfg(false, false) }),
    ]
}

/// The first press of `a`, then `b` after `gap_ms`, both held 150 ms, still.
pub fn pair(a: Button, b: Button, gap_ms: u64) -> Vec<(u64, Phys)> {
    let t0 = 1_000_000;
    let t1 = t0 + gap_ms * 1000;
    vec![(t0, Phys::Down(a)), (t1, Phys::Down(b)), (t1 + 150_000, Phys::Up(a)), (t1 + 160_000, Phys::Up(b))]
}

#[cfg(test)]
mod tests {
    use super::*;
    use Button::{Left as L, Right as R};

    fn run(c: Config, s: &[(u64, Phys)]) -> Measure {
        measure(s, &play(c, START, s))
    }

    /// With the swipe off, the hook is out of the way: the pre-swipe path.
    #[test]
    fn swipe_off_passes_everything_natively() {
        for wait in [0, 10, 25, 49, 51, 100] {
            for hz in [125, 1000, 8000] {
                for b in [L, R] {
                    let s = drag(b, wait, hz, 2.0, 200);
                    let m = run(cfg(false, false), &s);
                    assert_eq!((m.press_delay, m.press_off, m.first_move_delay), (0.0, 0.0, 0.0), "{wait} {hz}");
                    assert_eq!((m.backward, m.max_lag, m.end_off, m.order_ok), (0, 0.0, 0.0, true));
                }
            }
        }
    }

    /// #16's routing, as it was: an immediate drag reaches the app late and
    /// frozen for its first pixels, and once the replay thread is slower than
    /// the mouse's reports, moves queued behind it pull the cursor back.
    #[test]
    fn the_old_routing_loses_the_start_of_an_immediate_drag() {
        let s = drag(L, 0, 1000, 2.0, 200);
        let m = run(cfg(true, true), &s);
        assert!(m.press_delay > 0.0 && m.max_lag >= 4.0, "{m:?}");
        let m = run(Config { timing: SLOW, ..cfg(true, true) }, &s);
        assert!(m.backward > 0 && m.end_off >= 100.0, "{m:?}");
        // The same queue, fixed, keeps every pixel.
        let m = run(Config { timing: SLOW, ..cfg(true, false) }, &s);
        assert_eq!((m.backward, m.end_off), (0, 0.0), "{m:?}");
        // Held 100 ms first, the press goes out on the timer while the hand is
        // still, and nothing is lost: the "fine if I wait" case.
        let s = drag(L, 100, 1000, 2.0, 200);
        let m = run(cfg(true, true), &s);
        assert!((50.0..52.0).contains(&m.press_delay), "{m:?}");
        assert_eq!((m.backward, m.max_lag, m.end_off), (0, 0.0, 0.0), "{m:?}");
    }

    /// No window is short enough: an immediate drag is still held until it
    /// moves, and starts through the replay thread, frozen meanwhile.
    #[test]
    fn shorter_windows_still_hold_an_immediate_drag() {
        for window in [5, 10] {
            for slop in [crate::chord::HOLD_SLOP, 0.0] {
                for hz in [125, 1000, 8000] {
                    let s = drag(L, 0, hz, 2.0, 200);
                    let m = run(Config { window, slop, ..cfg(true, false) }, &s);
                    assert!(m.press_delay > 0.0, "{window} {slop} {hz} {m:?}");
                    // At 125 Hz the first report can come after the window:
                    // then the press is only late.
                    if hz >= 1000 {
                        assert!(m.first_move_delay > 0.0 && m.max_lag > 0.0, "{window} {slop} {hz} {m:?}");
                    }
                    assert_eq!((m.backward, m.end_off, m.press_off), (0, 0.0, 0.0));
                }
            }
        }
    }

    /// Right-first, the default: left presses and drags are native, a right
    /// then left press swipes, left then right is two ordinary presses.
    #[test]
    fn right_first_leaves_the_left_button_native() {
        let c = Config { right_first: true, ..cfg(true, false) };
        for wait in [0, 10, 25, 49, 51, 100] {
            for hz in [125, 1000, 8000] {
                for scale in [1.0, 1.5, 2.0] {
                    for timing in [TIMING, SLOW] {
                        let s = drag(L, wait, hz, 2.0, 200);
                        let m = run(Config { scale, timing, ..c }, &s);
                        assert_eq!((m.press_delay, m.first_move_delay, m.max_lag, m.end_off), (0.0, 0.0, 0.0, 0.0), "{m:?}");
                    }
                }
            }
        }
        let swipe = |a, b| {
            let mut s = pair(a, b, 20);
            s.extend((1..=15).map(|i| (1_020_000 + i * 1000, Phys::Move(-6, 0))));
            s.sort_by_key(|e| e.0);
            play(c, START, &s)
        };
        let r = swipe(R, L);
        assert_eq!((r.switches.as_slice(), r.got.len()), ([Side::Right].as_slice(), 0));
        let r = swipe(L, R);
        assert!(r.switches.is_empty());
        assert_eq!(r.got.iter().filter(|g| matches!(g.kind, Kind::Down(_))).count(), 2);
        assert_eq!(r.got[0], Got { t_us: 1_000_000, kind: Kind::Down(L), at: START });
    }

    /// The fixed queue: when on, nothing is lost or reversed, whenever the
    /// drag starts, at any polling rate, scale or button.
    #[test]
    fn with_the_swipe_on_drags_keep_every_pixel_in_order() {
        for wait in [0, 10, 25, 49, 51, 100] {
            for hz in [125, 1000, 8000] {
                for scale in [1.0, 1.5, 2.0] {
                    for b in [L, R] {
                        let s = drag(b, wait, hz, 2.0, 200);
                        let m = run(Config { scale, ..cfg(true, false) }, &s);
                        assert_eq!((m.backward, m.end_off, m.press_off), (0, 0.0, 0.0), "{wait} {hz} {scale} {m:?}");
                        assert!(m.order_ok);
                        // Held at most until the hold ends, plus the replay.
                        assert!(m.press_delay <= CHORD_MS as f32 + 1.0, "{m:?}");
                    }
                }
            }
        }
    }

    /// With tiling back, its mouse path holds nothing either: left drags stay
    /// native, swipe off or right-first.
    #[test]
    fn tiling_restored_keeps_left_drags_native() {
        for c in [Config { tiling: true, ..cfg(false, false) }, Config { tiling: true, right_first: true, ..cfg(true, false) }] {
            for wait in [0, 10, 51, 100] {
                for hz in [125, 1000, 8000] {
                    let s = drag(L, wait, hz, 2.0, 200);
                    let m = run(c, &s);
                    assert_eq!((m.press_delay, m.first_move_delay, m.max_lag, m.end_off, m.order_ok), (0.0, 0.0, 0.0, 0.0, true));
                }
            }
        }
    }

    #[test]
    fn clicks_and_releases_go_out_whole_in_order() {
        let click = |b| vec![(1_000_000, Phys::Down(b)), (1_060_000, Phys::Up(b))];
        let quick = |b| vec![(1_000_000, Phys::Down(b)), (1_020_000, Phys::Up(b))];
        for c in [cfg(false, false), cfg(true, false)] {
            for b in [L, R] {
                for s in [click(b), quick(b)] {
                    let r = play(c, START, &s);
                    let kinds: Vec<_> = r.got.iter().map(|g| (g.kind, g.at)).collect();
                    assert_eq!(kinds, [(Kind::Down(b), START), (Kind::Up(b), START)]);
                }
            }
        }
    }

    #[test]
    fn a_genuine_chord_swipes_once_and_the_app_gets_nothing() {
        let mut s = vec![(1_000_000, Phys::Down(L)), (1_020_000, Phys::Down(R))];
        s.extend((1..=20).map(|i| (1_020_000 + i * 1000, Phys::Move(-5, 0))));
        s.extend([(1_100_000, Phys::Up(L)), (1_110_000, Phys::Up(R))]);
        let r = play(cfg(true, false), START, &s);
        assert_eq!(r.switches, [Side::Right]);
        assert!(r.got.is_empty(), "{:?}", r.got);
        assert_eq!(r.cursor, START);
        // Cancelled: no swipe, both up. Nothing happens.
        let s = [(1_000_000, Phys::Down(R)), (1_010_000, Phys::Down(L)), (1_200_000, Phys::Up(L)), (1_210_000, Phys::Up(R))];
        let r = play(cfg(true, false), START, &s);
        assert!(r.got.is_empty() && r.switches.is_empty());
        // Off, the same presses are ordinary clicks.
        let r = play(cfg(false, false), START, &s);
        assert_eq!(r.got.len(), 4);
    }

    /// Up and down, right first (the default), at each scale: one action,
    /// nothing reaches the app, the cursor stays put; a diagonal does
    /// nothing; left first is still two ordinary presses, with no action.
    #[test]
    fn up_and_down_swipes_act_once_and_diagonals_do_nothing() {
        let c = Config { right_first: true, ..cfg(true, false) };
        let swipe = |c: Config, a, b, step: (i32, i32), n: u64| {
            let mut s = pair(a, b, 20);
            s.extend((1..=n).map(|i| (1_020_000 + i * 1000, Phys::Move(step.0, step.1))));
            s.sort_by_key(|e| e.0);
            play(c, START, &s)
        };
        for scale in [1.0, 1.5, 2.0] {
            let c = Config { scale, ..c };
            // 6 px steps, enough for 2x (120 px) in 25 steps.
            for (step, want) in [((0, -6), Side::Up), ((1, 6), Side::Down), ((-6, 1), Side::Right), ((6, 0), Side::Left)] {
                let r = swipe(c, R, L, step, 25);
                assert_eq!((r.switches.as_slice(), r.got.len()), ([want].as_slice(), 0), "{scale} {step:?}");
                assert_eq!(r.cursor, START);
            }
            // Too short at this scale: 54 px.
            let r = swipe(c, R, L, (0, -6), 9);
            assert!(r.switches.is_empty() && r.got.is_empty(), "{scale}");
            for step in [(5, 5), (-5, 5), (4, -6), (-6, -4)] {
                let r = swipe(c, R, L, step, 40);
                assert!(r.switches.is_empty() && r.got.is_empty(), "{scale} {step:?}");
            }
            // Left first: native presses, the moves reach the app, nothing acts.
            let r = swipe(c, L, R, (0, 6), 25);
            assert!(r.switches.is_empty());
            assert_eq!(r.got.iter().filter(|g| matches!(g.kind, Kind::Down(_))).count(), 2);
            assert_eq!(r.got[0], Got { t_us: 1_000_000, kind: Kind::Down(L), at: START });
        }
        // Either order: left first swipes up too.
        let r = swipe(cfg(true, false), L, R, (0, -6), 25);
        assert_eq!((r.switches.as_slice(), r.got.len()), ([Side::Up].as_slice(), 0));
    }

    #[test]
    fn the_wheel_ends_a_hold_in_order() {
        let s = [(1_000_000, Phys::Down(L)), (1_005_000, Phys::Wheel), (1_030_000, Phys::Up(L))];
        let r = play(cfg(true, false), START, &s);
        let kinds: Vec<_> = r.got.iter().map(|g| g.kind).collect();
        assert_eq!(kinds, [Kind::Down(L), Kind::Other(0x020A), Kind::Up(L)]);
    }

    /// The before/after tables. Simulated times only.
    #[test]
    #[ignore]
    fn report() {
        for timing in [TIMING, SLOW] {
            println!(
                "\n### simulated replay: inject {} us, post {} us, timer late {} us",
                timing.inject_us, timing.post_us, timing.timer_late_us
            );
            println!("\nDrags of 200 px at 2 px/ms (press = press delay ms, move1 = first-move delay ms, freeze = max px the cursor trails the hand, lost = px off at the end, back = backward steps)");
            println!("{:<20} {:<5} {:>4} {:>5} {:>5} {:>7} {:>7} {:>6} {:>6} {:>4}", "path", "btn", "wait", "hz", "scale", "press", "move1", "freeze", "lost", "back");
            for (name, c) in variants() {
                for b in [L, R] {
                    for hz in [125, 1000, 8000] {
                        for scale in [1.0, 2.0] {
                            for wait in [0, 5, 10, 25, 49, 51, 100] {
                                let s = drag(b, wait, hz, 2.0, 200);
                                let m = run(Config { scale, timing, ..c }, &s);
                                assert!(m.order_ok && m.press_off == 0.0, "{name} {m:?}");
                                println!(
                                    "{:<20} {:<5} {:>4} {:>5} {:>5} {:>7.2} {:>7.2} {:>6.1} {:>6.1} {:>4}",
                                    name, format!("{b:?}"), wait, hz, scale, m.press_delay, m.first_move_delay, m.max_lag, m.end_off, m.backward
                                );
                            }
                        }
                    }
                }
            }
            println!("\nStill presses (no movement): press delay ms for a 30 ms click, a 60 ms click and a 150 ms hold");
            println!("{:<20} {:<5} {:>7} {:>7} {:>7}", "path", "btn", "30ms", "60ms", "hold");
            for (name, c) in variants() {
                for b in [L, R] {
                    let d: Vec<f32> = [30u64, 60, 150]
                        .iter()
                        .map(|&h| {
                            let s = [(1_000_000, Phys::Down(b)), (1_000_000 + h * 1000, Phys::Up(b))];
                            let r = play(Config { timing, ..c }, START, &s);
                            assert_eq!(r.got.len(), 2);
                            (r.got[0].t_us - 1_000_000) as f32 / 1000.0
                        })
                        .collect();
                    println!("{:<20} {:<5} {:>7.2} {:>7.2} {:>7.2}", name, format!("{b:?}"), d[0], d[1], d[2]);
                }
            }
            println!("\nTwo still presses, the second after a gap (ms): S = chord (app gets nothing), - = two ordinary presses");
            let gaps = [0u64, 2, 4, 6, 9, 12, 20, 35, 49, 60];
            println!("{:<20} {:<6} {}", "path", "order", gaps.map(|g| format!("{g:>3}")).join(""));
            for (name, c) in variants() {
                for (a, b) in [(L, R), (R, L)] {
                    let marks: String = gaps
                        .iter()
                        .map(|&g| {
                            let mut s = pair(a, b, g);
                            // A swipe after both are down.
                            let t = s[1].0;
                            s.extend((1..=15).map(|i| (t + i * 1000, Phys::Move(-6, 0))));
                            s.sort_by_key(|e| e.0);
                            let r = play(Config { timing, ..c }, START, &s);
                            if r.switches.len() == 1 && r.got.is_empty() { "  S".to_string() } else { "  -".to_string() }
                        })
                        .collect();
                    println!("{:<20} {:<6} {}", name, format!("{a:?}{b:?}").replace("Left", "L").replace("Right", "R"), marks);
                }
            }
        }
    }
}
