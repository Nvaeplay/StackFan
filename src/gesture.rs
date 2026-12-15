//! Mouse gesture detectors fed with raw cursor positions.
//!
//! Circle (opens the fan): the cursor's heading turns through about one full loop
//! within a short time window, and the path sweeps steadily around its own center
//! (which accepts hand-drawn ellipses and wobble) at a reasonable size. Ordinary pointing and dragging
//! rarely turn a full 360 degrees that quickly, which keeps false triggers low.
//!
//! Shake (closes the fan): several quick, nearly level left-right strokes.

use std::collections::VecDeque;
use std::f32::consts::{PI, TAU};

#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// Minimum distance in pixels between kept samples. Filters hand jitter.
    pub min_step: f32,
    /// Only movement from the last `window_ms` milliseconds counts.
    pub window_ms: u32,
    /// Net heading change in radians needed to count as a loop (TAU = 360 degrees).
    pub min_turn: f32,
    /// How steadily the path goes around the loop's center: net sweep divided by
    /// total absolute sweep. Measured around the center rather than from the
    /// cursor's heading, so hand wobble barely counts but zigzags and shakes do.
    pub min_consistency: f32,
    /// Net sweep around the center needed, in radians.
    pub min_sweep: f32,
    /// Allowed size of the loop's bounding box, in pixels.
    pub min_size: f32,
    pub max_size: f32,
    /// Maximum ratio of the bounding box's long side to its short side.
    pub max_aspect: f32,
    /// After a trigger, ignore movement for this long.
    pub cooldown_ms: u32,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            min_step: 6.0,
            window_ms: 900,
            min_turn: TAU * 0.9,
            min_consistency: 0.8,
            min_sweep: TAU * 0.75,
            min_size: 30.0,
            // Large enough to circle a whole fanned card on a high-resolution screen.
            max_size: 1600.0,
            // Hand-drawn loops are often ellipses; shakes are 6:1 or flatter.
            max_aspect: 3.0,
            // None: each new loop counts, so gestures can be chained quickly. A loop
            // can't count twice because the samples are cleared after a trigger.
            cooldown_ms: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Circle {
    pub cx: i32,
    pub cy: i32,
    pub radius: i32,
    pub clockwise: bool,
}

/// A full loop that failed the shape checks, kept for the log so missed
/// gestures can be diagnosed and the thresholds tuned.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rejection {
    pub width: i32,
    pub height: i32,
    pub consistency: f32,
    pub clockwise: bool,
}

impl std::fmt::Display for Rejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}x{} px, consistency {:.2}, clockwise={}",
            self.width, self.height, self.consistency, self.clockwise
        )
    }
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    x: f32,
    y: f32,
    t: u32,
}

pub struct CircleDetector {
    cfg: Config,
    points: VecDeque<Sample>,
    cooldown_until: Option<u32>,
    rejected: Option<Rejection>,
}

impl CircleDetector {
    pub fn new(cfg: Config) -> Self {
        CircleDetector { cfg, points: VecDeque::new(), cooldown_until: None, rejected: None }
    }

    pub fn reset(&mut self) {
        self.points.clear();
    }

    /// The most recent full loop that failed the shape checks, if any since the last call.
    pub fn take_rejection(&mut self) -> Option<Rejection> {
        self.rejected.take()
    }

    /// Feeds one cursor position. `t` is a millisecond tick count and may wrap.
    pub fn push(&mut self, x: i32, y: i32, t: u32) -> Option<Circle> {
        if let Some(until) = self.cooldown_until {
            if (t.wrapping_sub(until) as i32) < 0 {
                return None;
            }
            self.cooldown_until = None;
        }

        let p = Sample { x: x as f32, y: y as f32, t };
        if let Some(last) = self.points.back() {
            if t.wrapping_sub(last.t) > self.cfg.window_ms {
                self.points.clear();
            } else if (p.x - last.x).hypot(p.y - last.y) < self.cfg.min_step {
                return None;
            }
        }
        self.points.push_back(p);
        while self.points.front().is_some_and(|f| t.wrapping_sub(f.t) > self.cfg.window_ms) {
            self.points.pop_front();
        }

        let circle = self.detect()?;
        self.points.clear();
        self.cooldown_until = Some(t.wrapping_add(self.cfg.cooldown_ms));
        Some(circle)
    }

    /// Walks back from the newest sample, summing heading changes, until the
    /// path has turned about one loop; then checks that stretch's shape.
    fn detect(&mut self) -> Option<Circle> {
        let pts = &self.points;
        let n = pts.len();
        if n < 8 {
            return None;
        }
        let heading = |a: &Sample, b: &Sample| (b.y - a.y).atan2(b.x - a.x);

        let mut net = 0.0f32;
        let last = pts[n - 1];
        let (mut min_x, mut max_x, mut min_y, mut max_y) = (last.x, last.x, last.y, last.y);
        let mut later = heading(&pts[n - 2], &pts[n - 1]);

        for i in (1..n - 1).rev() {
            let h = heading(&pts[i - 1], &pts[i]);
            let turn = wrap_angle(later - h);
            later = h;
            net += turn;
            for p in [pts[i], pts[i - 1]] {
                min_x = min_x.min(p.x);
                max_x = max_x.max(p.x);
                min_y = min_y.min(p.y);
                max_y = max_y.max(p.y);
            }

            if net.abs() >= self.cfg.min_turn {
                let (w, h) = (max_x - min_x, max_y - min_y);
                let (short, long) = (w.min(h), w.max(h));
                let (cx, cy) = ((min_x + max_x) / 2.0, (min_y + max_y) / 2.0);
                let (sweep, sweep_total) = polar_sweep(pts.range(i - 1..), cx, cy);
                let consistency = sweep.abs() / sweep_total.max(f32::EPSILON);
                let round = consistency >= self.cfg.min_consistency
                    && sweep.abs() >= self.cfg.min_sweep
                    && sweep.signum() == net.signum()
                    && short >= self.cfg.min_size
                    && long <= self.cfg.max_size
                    && long / short.max(1.0) <= self.cfg.max_aspect;
                if !round {
                    self.rejected =
                        Some(Rejection { width: w as i32, height: h as i32, consistency, clockwise: net > 0.0 });
                }
                return round.then(|| Circle {
                    cx: ((min_x + max_x) / 2.0).round() as i32,
                    cy: ((min_y + max_y) / 2.0).round() as i32,
                    radius: ((w + h) / 4.0).round() as i32,
                    // Screen y points down, so a positive turn is clockwise on screen.
                    clockwise: net > 0.0,
                });
            }
        }
        None
    }
}

/// Counts loops toward a deliberate trigger: `loops` loops in a row, each
/// detected within `max_gap_ms` of the one before. After it fires, loops are
/// ignored until the cursor has stopped circling for `cooldown_ms`, so circling
/// on can't fire it a second time.
pub struct LoopCounter {
    loops: u32,
    max_gap_ms: u32,
    cooldown_ms: u32,
    count: u32,
    last: Option<u32>,
    cooldown_until: Option<u32>,
}

impl LoopCounter {
    pub fn new(loops: u32, max_gap_ms: u32, cooldown_ms: u32) -> Self {
        LoopCounter { loops, max_gap_ms, cooldown_ms, count: 0, last: None, cooldown_until: None }
    }

    /// Forgets loops counted so far. A running cooldown keeps going.
    pub fn reset(&mut self) {
        self.count = 0;
        self.last = None;
    }

    /// Loops counted toward the next trigger.
    pub fn count(&self) -> u32 {
        self.count
    }

    /// Records one loop at tick `t` (may wrap). True when this loop completes the run.
    pub fn push(&mut self, t: u32) -> bool {
        if let Some(until) = self.cooldown_until {
            if (t.wrapping_sub(until) as i32) < 0 {
                // Still circling: the cooldown starts over.
                self.cooldown_until = Some(t.wrapping_add(self.cooldown_ms));
                return false;
            }
            self.cooldown_until = None;
        }
        if self.last.is_some_and(|last| t.wrapping_sub(last) > self.max_gap_ms) {
            self.count = 0;
        }
        self.count += 1;
        self.last = Some(t);
        if self.count < self.loops {
            return false;
        }
        self.reset();
        self.cooldown_until = Some(t.wrapping_add(self.cooldown_ms));
        true
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ShakeConfig {
    /// Shake up and down instead of left and right. The fields below say
    /// "horizontal" for the shaking axis and "vertical" for the other one.
    pub vertical: bool,
    /// Horizontal travel in pixels for one stroke to count.
    pub min_stroke: f32,
    /// How far the cursor must come back before a stroke counts as ended. Filters jitter.
    pub reverse_slack: f32,
    /// Allowed vertical wander within a stroke, as a fraction of its horizontal
    /// travel. Keeps circles and diagonal moves from counting.
    pub max_slope: f32,
    /// Strokes needed: left, right, left, right = 4.
    pub min_strokes: usize,
    /// All counted strokes must start within this many milliseconds.
    pub window_ms: u32,
    /// The shake must also have gone on this long, from the start of its first
    /// counted stroke.
    pub min_duration_ms: u32,
}

impl Default for ShakeConfig {
    /// A quick left-right shake.
    fn default() -> Self {
        ShakeConfig {
            vertical: false,
            min_stroke: 40.0,
            reverse_slack: 10.0,
            max_slope: 0.35,
            min_strokes: 4,
            window_ms: 900,
            min_duration_ms: 0,
        }
    }
}

/// One horizontal stroke in progress: from `start` to the furthest point so far.
#[derive(Clone, Copy, Debug)]
struct Stroke {
    start: Sample,
    extreme: Sample,
    y_min: f32,
    y_max: f32,
    /// +1 moving right, -1 moving left, 0 not decided yet.
    dir: f32,
}

impl Stroke {
    fn at(p: Sample) -> Stroke {
        Stroke { start: p, extreme: p, y_min: p.y, y_max: p.y, dir: 0.0 }
    }

    fn counts(&self, cfg: &ShakeConfig) -> bool {
        let dx = (self.extreme.x - self.start.x).abs();
        self.dir != 0.0 && dx >= cfg.min_stroke && self.y_max - self.y_min <= cfg.max_slope * dx
    }
}

pub struct ShakeDetector {
    cfg: ShakeConfig,
    stroke: Option<Stroke>,
    last_t: u32,
    /// Start times of completed strokes that counted, oldest first.
    strokes: VecDeque<u32>,
}

impl ShakeDetector {
    pub fn new(cfg: ShakeConfig) -> Self {
        ShakeDetector { cfg, stroke: None, last_t: 0, strokes: VecDeque::new() }
    }

    pub fn reset(&mut self) {
        self.stroke = None;
        self.strokes.clear();
    }

    /// Feeds one cursor position. `t` is a millisecond tick count and may wrap.
    /// Returns true when a shake completes.
    pub fn push(&mut self, x: i32, y: i32, t: u32) -> bool {
        // From here on, x is the shaking axis.
        let (x, y) = if self.cfg.vertical { (y, x) } else { (x, y) };
        let p = Sample { x: x as f32, y: y as f32, t };
        let paused = t.wrapping_sub(self.last_t) > self.cfg.window_ms;
        self.last_t = t;
        let Some(mut s) = self.stroke.filter(|_| !paused) else {
            self.reset();
            self.stroke = Some(Stroke::at(p));
            return false;
        };

        if s.dir == 0.0 {
            let dx = p.x - s.start.x;
            if dx.abs() >= self.cfg.reverse_slack {
                s.dir = dx.signum();
                s.extreme = p;
            }
        } else if (p.x - s.extreme.x) * s.dir >= 0.0 {
            s.extreme = p;
        } else if (s.extreme.x - p.x) * s.dir >= self.cfg.reverse_slack {
            // Turned around: the stroke ends at its furthest point, and the next
            // one starts there going the other way.
            if s.counts(&self.cfg) {
                self.strokes.push_back(s.start.t);
            } else {
                self.strokes.clear();
            }
            let mut next = Stroke::at(s.extreme);
            next.dir = -s.dir;
            next.extreme = p;
            s = next;
        }
        s.y_min = s.y_min.min(p.y);
        s.y_max = s.y_max.max(p.y);
        self.stroke = Some(s);

        while self.strokes.front().is_some_and(|&start| t.wrapping_sub(start) > self.cfg.window_ms) {
            self.strokes.pop_front();
        }
        // The stroke in progress counts as soon as it's long enough, so the last
        // swipe doesn't need one more turn to finish the shake.
        let current = s.counts(&self.cfg) && t.wrapping_sub(s.start.t) <= self.cfg.window_ms;
        let first = self.strokes.front().copied().or(current.then_some(s.start.t));
        let lasted = first.is_some_and(|start| t.wrapping_sub(start) >= self.cfg.min_duration_ms);
        if self.strokes.len() + current as usize >= self.cfg.min_strokes && lasted {
            self.reset();
            return true;
        }
        false
    }
}

/// Net and total absolute change of the angle around (cx, cy) along a path.
fn polar_sweep<'a>(path: impl Iterator<Item = &'a Sample>, cx: f32, cy: f32) -> (f32, f32) {
    let (mut net, mut total) = (0.0f32, 0.0f32);
    let mut prev: Option<f32> = None;
    for p in path {
        let a = (p.y - cy).atan2(p.x - cx);
        if let Some(b) = prev {
            let d = wrap_angle(a - b);
            net += d;
            total += d.abs();
        }
        prev = Some(a);
    }
    (net, total)
}

fn wrap_angle(mut a: f32) -> f32 {
    while a > PI {
        a -= TAU;
    }
    while a < -PI {
        a += TAU;
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds (x, y, t) samples and returns the first detection.
    fn run(samples: impl IntoIterator<Item = (f32, f32, u32)>) -> Option<Circle> {
        let mut d = CircleDetector::new(Config::default());
        samples.into_iter().find_map(|(x, y, t)| d.push(x.round() as i32, y.round() as i32, t))
    }

    /// `turns` loops of radius `r` around (cx, cy) over `ms` milliseconds, sampled every 8 ms.
    fn arc(cx: f32, cy: f32, r: f32, turns: f32, ms: u32, ccw: bool) -> Vec<(f32, f32, u32)> {
        let steps = ms / 8;
        (0..=steps)
            .map(|s| {
                let a = TAU * turns * s as f32 / steps as f32 * if ccw { -1.0 } else { 1.0 };
                (cx + r * a.cos(), cy + r * a.sin(), 1000 + s * 8)
            })
            .collect()
    }

    #[test]
    fn detects_quick_clockwise_circle() {
        let c = run(arc(500.0, 400.0, 60.0, 1.25, 700, false)).expect("circle");
        assert!(c.clockwise);
        assert!((c.cx - 500).abs() <= 6 && (c.cy - 400).abs() <= 6, "{c:?}");
        assert!((c.radius - 60).abs() <= 8, "{c:?}");
    }

    #[test]
    fn detects_counter_clockwise_circle() {
        let c = run(arc(300.0, 300.0, 80.0, 1.25, 800, true)).expect("circle");
        assert!(!c.clockwise);
    }

    #[test]
    fn detects_slightly_oval_circle() {
        let pts = arc(0.0, 0.0, 70.0, 1.3, 800, false).into_iter().map(|(x, y, t)| (x * 1.5 + 800.0, y + 500.0, t));
        assert!(run(pts).is_some());
    }

    /// Deterministic pseudo-random wobble in [-1, 1].
    fn wobble(i: u32) -> f32 {
        ((i as f32 * 12.9898).sin() * 43758.547).fract() * 2.0 - 1.0
    }

    /// An ellipse with radii (rx, ry), tilted by `tilt` radians, with `jitter` px
    /// of hand wobble, `turns` loops over `ms` milliseconds.
    fn ellipse(rx: f32, ry: f32, tilt: f32, jitter: f32, turns: f32, ms: u32) -> Vec<(f32, f32, u32)> {
        let steps = ms / 8;
        (0..=steps)
            .map(|s| {
                let a = TAU * turns * s as f32 / steps as f32;
                let (x, y) = (rx * a.cos(), ry * a.sin());
                let (x, y) = (x * tilt.cos() - y * tilt.sin(), x * tilt.sin() + y * tilt.cos());
                (900.0 + x + jitter * wobble(s), 600.0 + y + jitter * wobble(s + 7919), 1000 + s * 8)
            })
            .collect()
    }

    #[test]
    fn detects_flat_ellipse() {
        assert!(run(ellipse(150.0, 55.0, 0.0, 0.0, 1.1, 700)).is_some());
    }

    #[test]
    fn detects_tilted_ellipse() {
        assert!(run(ellipse(160.0, 60.0, 0.6, 0.0, 1.1, 700)).is_some());
    }

    #[test]
    fn detects_wobbly_hand_drawn_ellipse() {
        assert!(run(ellipse(180.0, 110.0, 0.3, 9.0, 1.1, 700)).is_some());
    }

    #[test]
    fn ignores_horizontal_shake_as_circle() {
        let pts = shake(6, 150.0, 90, 8.0).into_iter().map(|(x, y, t)| (x as f32, y as f32, t));
        assert!(run(pts).is_none());
    }

    #[test]
    fn ignores_straight_line() {
        assert!(run((0..100).map(|i| (i as f32 * 10.0, 200.0, i * 8))).is_none());
    }

    #[test]
    fn ignores_zigzag() {
        let pts = (0..120).map(|i| {
            let x = i as f32 * 9.0;
            let y = if (i / 3) % 2 == 0 { 100.0 } else { 140.0 };
            (x, y, i * 8)
        });
        assert!(run(pts).is_none());
    }

    #[test]
    fn ignores_slow_circle() {
        assert!(run(arc(500.0, 400.0, 60.0, 1.5, 3000, false)).is_none());
    }

    #[test]
    fn ignores_tiny_circle() {
        assert!(run(arc(500.0, 400.0, 10.0, 1.5, 500, false)).is_none());
    }

    #[test]
    fn detects_loop_around_a_large_card() {
        assert!(run(arc(1500.0, 900.0, 400.0, 1.3, 1000, false)).is_some());
    }

    #[test]
    fn ignores_huge_circle() {
        assert!(run(arc(1500.0, 1500.0, 900.0, 1.3, 1000, false)).is_none());
    }

    #[test]
    fn reports_rejected_loop() {
        let mut d = CircleDetector::new(Config::default());
        for (x, y, t) in arc(1500.0, 1500.0, 900.0, 1.3, 1000, false) {
            assert!(d.push(x as i32, y as i32, t).is_none());
        }
        let r = d.take_rejection().expect("rejection");
        assert!(r.width > 1600 && r.clockwise, "{r:?}");
    }

    #[test]
    fn ignores_mostly_closed_loop() {
        assert!(run(arc(500.0, 400.0, 60.0, 0.8, 400, true)).is_none());
    }

    #[test]
    fn ignores_half_circle() {
        assert!(run(arc(500.0, 400.0, 60.0, 0.5, 400, false)).is_none());
    }

    #[test]
    fn detects_single_quick_loop() {
        assert!(run(arc(500.0, 400.0, 60.0, 1.0, 500, false)).is_some());
    }

    /// Horizontal back-and-forth: `strokes` strokes of `width` px, each taking
    /// `stroke_ms`, with `wobble` px of vertical wander, sampled every 8 ms.
    fn shake(strokes: u32, width: f32, stroke_ms: u32, wobble: f32) -> Vec<(i32, i32, u32)> {
        let per = (stroke_ms / 8).max(1);
        (0..=strokes * per)
            .map(|s| {
                let leg = s / per;
                let f = (s % per) as f32 / per as f32;
                let x = if leg % 2 == 0 { f * width } else { width - f * width };
                let y = 300.0 + wobble * (s as f32 * 0.7).sin();
                (500 + x.round() as i32, y.round() as i32, 2000 + s * 8)
            })
            .collect()
    }

    fn shakes(samples: Vec<(i32, i32, u32)>) -> bool {
        let mut d = ShakeDetector::new(ShakeConfig::default());
        samples.into_iter().any(|(x, y, t)| d.push(x, y, t))
    }

    /// Time of the first vertical-shake detection, if any.
    fn vertical_hit(samples: Vec<(i32, i32, u32)>) -> Option<u32> {
        // Up-and-down shaking kept up for more than half a second.
        let cfg = ShakeConfig { vertical: true, min_strokes: 3, window_ms: 1200, min_duration_ms: 500, ..ShakeConfig::default() };
        let mut d = ShakeDetector::new(cfg);
        samples.into_iter().find(|&(x, y, t)| d.push(x, y, t)).map(|(_, _, t)| t)
    }

    fn up_down(strokes: u32, height: f32, stroke_ms: u32) -> Vec<(i32, i32, u32)> {
        shake(strokes, height, stroke_ms, 4.0).into_iter().map(|(x, y, t)| (y, x, t)).collect()
    }

    #[test]
    fn detects_up_down_shake_after_half_a_second() {
        let start = up_down(10, 120.0, 80)[0].2;
        let hit = vertical_hit(up_down(10, 120.0, 80)).expect("sustained up-down shake not detected");
        assert!(hit - start >= 500, "fired after {} ms", hit - start);
    }

    #[test]
    fn ignores_short_up_down_burst() {
        assert!(vertical_hit(up_down(4, 120.0, 80)).is_none());
    }

    #[test]
    fn vertical_ignores_left_right_shake() {
        assert!(vertical_hit(shake(10, 120.0, 80, 4.0)).is_none());
    }

    #[test]
    fn horizontal_ignores_up_down_shake() {
        assert!(!shakes(up_down(10, 120.0, 80)));
    }

    #[test]
    fn detects_quick_shake() {
        assert!(shakes(shake(4, 90.0, 110, 6.0)));
    }

    #[test]
    fn ignores_single_back_and_forth() {
        assert!(!shakes(shake(2, 90.0, 110, 6.0)));
    }

    #[test]
    fn ignores_slow_shake() {
        assert!(!shakes(shake(4, 90.0, 500, 6.0)));
    }

    #[test]
    fn ignores_tiny_jitter() {
        assert!(!shakes(shake(8, 15.0, 40, 2.0)));
    }

    #[test]
    fn ignores_circles_as_shakes() {
        let pts = arc(500.0, 400.0, 60.0, 2.0, 800, false);
        assert!(!shakes(pts.into_iter().map(|(x, y, t)| (x.round() as i32, y.round() as i32, t)).collect()));
    }

    #[test]
    fn ignores_vertical_shake() {
        let pts = shake(4, 90.0, 110, 0.0).into_iter().map(|(x, y, t)| (y, x, t)).collect();
        assert!(!shakes(pts));
    }

    #[test]
    fn back_to_back_loops_each_count() {
        let mut d = CircleDetector::new(Config::default());
        let mut hits = 0;
        for (x, y, t) in arc(500.0, 400.0, 60.0, 2.0, 1000, false) {
            hits += d.push(x as i32, y as i32, t).is_some() as i32;
        }
        assert_eq!(hits, 2);
    }

    #[test]
    fn loop_counter_needs_loops_in_a_row() {
        let mut c = LoopCounter::new(3, 1200, 2000);
        assert!(!c.push(1000));
        assert!(!c.push(1600));
        assert!(c.push(2200));
    }

    #[test]
    fn loop_counter_restarts_after_a_gap() {
        let mut c = LoopCounter::new(3, 1200, 2000);
        assert!(!c.push(1000));
        assert!(!c.push(1600));
        assert!(!c.push(3000), "gap of 1400 ms should restart the count");
        assert_eq!(c.count(), 1);
        assert!(!c.push(3500));
        assert!(c.push(4000));
    }

    #[test]
    fn loop_counter_reset_forgets_loops() {
        let mut c = LoopCounter::new(3, 1200, 2000);
        c.push(1000);
        c.push(1500);
        c.reset();
        assert!(!c.push(2000));
        assert_eq!(c.count(), 1);
    }

    #[test]
    fn loop_counter_ignores_circling_on_after_firing() {
        let mut c = LoopCounter::new(3, 1200, 2000);
        let mut fired = 0;
        // Ten seconds of non-stop loops, one every 500 ms.
        for i in 0..20 {
            fired += c.push(1000 + i * 500) as u32;
        }
        assert_eq!(fired, 1);
    }

    #[test]
    fn loop_counter_counts_again_after_a_pause() {
        let mut c = LoopCounter::new(3, 1200, 2000);
        assert!([1000, 1500, 2000].into_iter().map(|t| c.push(t)).last().unwrap());
        // 2.5 s without loops ends the cooldown.
        assert!(!c.push(4500));
        assert!(!c.push(5000));
        assert!(c.push(5500));
    }

    /// As logged: bursts of quick loops (one every 250 ms) with 750 ms pauses
    /// between them. Each burst toggles once; the pause ends the cooldown.
    #[test]
    fn loop_counter_toggles_once_per_burst() {
        let mut c = LoopCounter::new(3, 1200, 600);
        let mut fired = Vec::new();
        let mut t = 1000;
        for burst in 0..3 {
            for _ in 0..5 {
                if c.push(t) {
                    fired.push(burst);
                }
                t += 250;
            }
            t += 750 - 250;
        }
        assert_eq!(fired, [0, 1, 2]);
    }

    #[test]
    fn loop_counter_handles_tick_wrap() {
        let mut c = LoopCounter::new(2, 1200, 2000);
        assert!(!c.push(u32::MAX - 200));
        assert!(c.push(300));
    }

    #[test]
    fn one_loop_triggers_once() {
        let mut d = CircleDetector::new(Config::default());
        let mut hits = 0;
        for (x, y, t) in arc(500.0, 400.0, 60.0, 1.2, 600, false) {
            hits += d.push(x as i32, y as i32, t).is_some() as i32;
        }
        assert_eq!(hits, 1);
    }
}
