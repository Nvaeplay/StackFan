//! Recorded mouse gestures: cutting the cursor's path into strokes, and
//! matching a stroke against recorded examples. Pure math, no Win32 calls.
//!
//! A stroke is a quick burst of movement: it starts when the cursor speeds up
//! and ends when it slows down or stops. Matching follows the $1 unistroke
//! recognizer: both paths are resampled to the same number of points, centered
//! and scaled to the same size (keeping their proportions), then compared point
//! by point. Direction matters, so a swoop to the left never matches one to the
//! right, but a little tilt is forgiven.

pub type P = (f32, f32);

/// Points every normalized path is resampled to.
pub const POINTS: usize = 48;
/// Largest average point distance (in units of the path's size) for a match.
pub const MATCH_DISTANCE: f32 = 0.13;
/// Tilt forgiven when matching, either way, in radians.
const ROTATION_TOLERANCE: f32 = 0.26;
/// A stroke may be this much bigger or smaller than its example.
const SIZE_RATIO: f32 = 2.6;
/// How much differences in heading count, next to differences in position.
const HEADING_WEIGHT: f32 = 0.35;

/// An angle difference folded into -pi..pi.
fn wrap(mut a: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    while a > PI {
        a -= TAU;
    }
    while a < -PI {
        a += TAU;
    }
    a
}

#[derive(Clone, Copy, Debug)]
pub struct SegmentConfig {
    /// Speed (px/ms) that starts a stroke.
    pub start_speed: f32,
    /// Below this speed (px/ms) for `pause_ms`, the stroke ends.
    pub end_speed: f32,
    pub pause_ms: u32,
    /// Strokes longer than this are ordinary mouse use, not gestures.
    pub max_ms: u32,
    /// Shorter paths (px) are ignored.
    pub min_length: f32,
}

impl Default for SegmentConfig {
    fn default() -> Self {
        SegmentConfig { start_speed: 1.2, end_speed: 0.35, pause_ms: 60, max_ms: 1600, min_length: 140.0 }
    }
}

/// Cuts the stream of cursor positions into strokes.
pub struct Segmenter {
    cfg: SegmentConfig,
    /// Recent positions while idle, so a stroke includes its own start.
    recent: Vec<(f32, f32, u32)>,
    stroke: Vec<(f32, f32, u32)>,
    slow_since: Option<u32>,
    /// How long the last finished stroke took, in ms.
    last_ms: u32,
}

impl Segmenter {
    pub fn new(cfg: SegmentConfig) -> Self {
        Segmenter { cfg, recent: Vec::new(), stroke: Vec::new(), slow_since: None, last_ms: 0 }
    }

    pub fn reset(&mut self) {
        self.recent.clear();
        self.stroke.clear();
        self.slow_since = None;
    }

    /// Speed over roughly the last 30 ms of `pts`, in px/ms.
    fn speed(pts: &[(f32, f32, u32)]) -> f32 {
        let Some(&(x1, y1, t1)) = pts.last() else { return 0.0 };
        let Some(&(x0, y0, t0)) = pts.iter().rev().find(|p| t1.wrapping_sub(p.2) >= 30).or(pts.first()) else {
            return 0.0;
        };
        let dt = t1.wrapping_sub(t0);
        if dt == 0 { 0.0 } else { (x1 - x0).hypot(y1 - y0) / dt as f32 }
    }

    /// Feeds one cursor position (`t` in ms, may wrap). Returns a finished stroke.
    pub fn push(&mut self, x: i32, y: i32, t: u32) -> Option<Vec<P>> {
        let p = (x as f32, y as f32, t);
        if self.stroke.is_empty() {
            self.recent.push(p);
            self.recent.retain(|q| t.wrapping_sub(q.2) <= 80);
            if Self::speed(&self.recent) >= self.cfg.start_speed {
                self.stroke = std::mem::take(&mut self.recent);
            }
            return None;
        }
        self.stroke.push(p);
        if t.wrapping_sub(self.stroke[0].2) > self.cfg.max_ms {
            // Too long for a gesture: ordinary mouse use.
            self.reset();
            return None;
        }
        if Self::speed(&self.stroke) < self.cfg.end_speed {
            let since = *self.slow_since.get_or_insert(t);
            if t.wrapping_sub(since) >= self.cfg.pause_ms {
                return self.finish();
            }
        } else {
            self.slow_since = None;
        }
        None
    }

    /// Called regularly: a cursor that stopped moving sends no more positions,
    /// so the pause that ends a stroke has to be noticed from the clock.
    pub fn tick(&mut self, now: u32) -> Option<Vec<P>> {
        let &(_, _, last) = self.stroke.last()?;
        (now.wrapping_sub(last) >= self.cfg.pause_ms).then(|| self.finish()).flatten()
    }

    /// How long the last finished stroke took, in ms.
    pub fn last_duration(&self) -> u32 {
        self.last_ms
    }

    fn finish(&mut self) -> Option<Vec<P>> {
        if let (Some(first), Some(last)) = (self.stroke.first(), self.stroke.last()) {
            self.last_ms = last.2.wrapping_sub(first.2);
        }
        let pts: Vec<P> = self.stroke.drain(..).map(|(x, y, _)| (x, y)).collect();
        self.reset();
        (path_length(&pts) >= self.cfg.min_length && pts.len() >= 6).then_some(pts)
    }
}

/// A recorded example, normalized.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    pub points: Vec<P>,
    /// The larger side of the original path's bounding box, in pixels.
    pub size: f32,
}

impl Sample {
    pub fn from_path(path: &[P]) -> Option<Sample> {
        let pts = resample(path, POINTS)?;
        let (min_x, min_y, max_x, max_y) = bounds(&pts);
        let size = (max_x - min_x).max(max_y - min_y);
        if size < 1.0 {
            return None;
        }
        let (cx, cy) = centroid(&pts);
        let points = pts.iter().map(|&(x, y)| ((x - cx) / size, (y - cy) / size)).collect();
        Some(Sample { points, size })
    }
}

/// How far apart two normalized samples are (average point distance), at the
/// best tilt within the tolerance. Besides where the points are, it compares
/// which way the path heads at each point: a flat swoop and a straight drag
/// cover nearly the same points, but one turns through half a circle and the
/// other never turns.
pub fn distance(a: &Sample, b: &Sample) -> f32 {
    let headings = |s: &Sample| s.points.windows(2).map(|w| (w[1].1 - w[0].1).atan2(w[1].0 - w[0].0)).collect::<Vec<_>>();
    let (ha, hb) = (headings(a), headings(b));
    let at = |angle: f32| {
        let (s, c) = angle.sin_cos();
        let position = a
            .points
            .iter()
            .zip(&b.points)
            .map(|(&(x, y), &(u, v))| (x * c - y * s - u).hypot(x * s + y * c - v))
            .sum::<f32>()
            / a.points.len() as f32;
        let heading = ha.iter().zip(&hb).map(|(&p, &q)| wrap(p + angle - q).abs()).sum::<f32>()
            / ha.len().max(1) as f32
            / std::f32::consts::PI;
        position + HEADING_WEIGHT * heading
    };
    // Golden-section search over the tilt.
    let phi = 0.5 * (5f32.sqrt() - 1.0);
    let (mut lo, mut hi) = (-ROTATION_TOLERANCE, ROTATION_TOLERANCE);
    let (mut x1, mut x2) = (hi - phi * (hi - lo), lo + phi * (hi - lo));
    let (mut f1, mut f2) = (at(x1), at(x2));
    for _ in 0..12 {
        if f1 < f2 {
            hi = x2;
            (x2, f2) = (x1, f1);
            x1 = hi - phi * (hi - lo);
            f1 = at(x1);
        } else {
            lo = x1;
            (x1, f1) = (x2, f2);
            x2 = lo + phi * (hi - lo);
            f2 = at(x2);
        }
    }
    f1.min(f2).min(at(0.0))
}

/// The closest gesture of about the right size, each gesture a list of
/// samples: (gesture index, distance), however far.
pub fn nearest<'a>(stroke: &Sample, gestures: impl IntoIterator<Item = &'a [Sample]>) -> Option<(usize, f32)> {
    let mut best: Option<(usize, f32)> = None;
    for (g, samples) in gestures.into_iter().enumerate() {
        for s in samples {
            let ratio = stroke.size / s.size;
            if !(1.0 / SIZE_RATIO..=SIZE_RATIO).contains(&ratio) {
                continue;
            }
            let d = distance(stroke, s);
            if best.is_none_or(|(_, b)| d < b) {
                best = Some((g, d));
            }
        }
    }
    best
}

/// The matching gesture, if one is close enough.
pub fn best_match<'a>(stroke: &Sample, gestures: impl IntoIterator<Item = &'a [Sample]>) -> Option<(usize, f32)> {
    nearest(stroke, gestures).filter(|&(_, d)| d <= MATCH_DISTANCE)
}

/// Straight distance from start to end over path length: 1.0 for a straight
/// line. Nearly straight gestures are easy to trigger by ordinary movement.
pub fn straightness(path: &[P]) -> f32 {
    let (Some(a), Some(b)) = (path.first(), path.last()) else { return 0.0 };
    let len = path_length(path);
    if len <= 0.0 { 0.0 } else { (b.0 - a.0).hypot(b.1 - a.1) / len }
}

pub fn path_length(pts: &[P]) -> f32 {
    pts.windows(2).map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1)).sum()
}

/// `n` points evenly spaced along the path.
fn resample(path: &[P], n: usize) -> Option<Vec<P>> {
    let total = path_length(path);
    if path.len() < 2 || total <= 0.0 {
        return None;
    }
    let step = total / (n - 1) as f32;
    let mut out = vec![path[0]];
    let mut carried = 0.0;
    let mut prev = path[0];
    for &p in &path[1..] {
        let mut seg = (p.0 - prev.0).hypot(p.1 - prev.1);
        while carried + seg >= step && out.len() < n {
            let t = (step - carried) / seg;
            let q = (prev.0 + (p.0 - prev.0) * t, prev.1 + (p.1 - prev.1) * t);
            out.push(q);
            seg -= step - carried;
            prev = q;
            carried = 0.0;
        }
        carried += seg;
        prev = p;
    }
    while out.len() < n {
        out.push(*path.last()?);
    }
    Some(out)
}

fn bounds(pts: &[P]) -> (f32, f32, f32, f32) {
    pts.iter().fold((f32::MAX, f32::MAX, f32::MIN, f32::MIN), |(a, b, c, d), &(x, y)| {
        (a.min(x), b.min(y), c.max(x), d.max(y))
    })
}

fn centroid(pts: &[P]) -> P {
    let n = pts.len() as f32;
    let (sx, sy) = pts.iter().fold((0.0, 0.0), |(a, b), &(x, y)| (a + x, b + y));
    (sx / n, sy / n)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A swoop: a half-ellipse arc from left to right (or right to left), bulging up.
    fn swoop(width: f32, height: f32, rightward: bool, wobble: f32) -> Vec<P> {
        (0..=40)
            .map(|i| {
                let t = i as f32 / 40.0;
                let a = std::f32::consts::PI * if rightward { 1.0 - t } else { t };
                (500.0 + width / 2.0 * a.cos() + wobble * (i as f32 * 1.3).sin(), 500.0 - height * a.sin())
            })
            .collect()
    }

    fn sample(p: &[P]) -> Sample {
        Sample::from_path(p).unwrap()
    }

    #[test]
    fn a_swoop_matches_a_wobbly_copy_of_itself() {
        let rec = sample(&swoop(400.0, 150.0, true, 0.0));
        let try_ = sample(&swoop(380.0, 165.0, true, 6.0));
        assert!(distance(&rec, &try_) < MATCH_DISTANCE, "{}", distance(&rec, &try_));
    }

    #[test]
    fn a_swoop_matches_at_another_size() {
        let rec = sample(&swoop(400.0, 150.0, true, 0.0));
        let big = sample(&swoop(700.0, 260.0, true, 0.0));
        assert!(best_match(&big, [std::slice::from_ref(&rec)]).is_some());
    }

    #[test]
    fn direction_matters() {
        let right = sample(&swoop(400.0, 150.0, true, 0.0));
        let left = sample(&swoop(400.0, 150.0, false, 0.0));
        assert!(distance(&right, &left) > MATCH_DISTANCE * 2.0, "{}", distance(&right, &left));
    }

    #[test]
    fn a_straight_move_is_not_a_swoop() {
        let rec = sample(&swoop(400.0, 150.0, true, 0.0));
        let line: Vec<P> = (0..=40).map(|i| (300.0 + i as f32 * 10.0, 500.0)).collect();
        assert!(best_match(&sample(&line), [std::slice::from_ref(&rec)]).is_none());
        assert!(straightness(&line) > 0.99 && straightness(&swoop(400.0, 150.0, true, 0.0)) < 0.8);
    }

    #[test]
    fn a_slight_tilt_is_forgiven() {
        let rec = sample(&swoop(400.0, 150.0, true, 0.0));
        let tilted: Vec<P> = swoop(400.0, 150.0, true, 0.0)
            .into_iter()
            .map(|(x, y)| {
                let (s, c) = 0.15f32.sin_cos();
                (500.0 + (x - 500.0) * c - (y - 500.0) * s, 500.0 + (x - 500.0) * s + (y - 500.0) * c)
            })
            .collect();
        assert!(distance(&rec, &sample(&tilted)) < MATCH_DISTANCE);
    }

    /// Feeds a path at `ms_per_point`, then lets the clock run.
    fn segment(path: &[P], ms_per_point: u32) -> Option<Vec<P>> {
        let mut s = Segmenter::new(SegmentConfig::default());
        let mut t = 1000;
        // Resting first.
        for _ in 0..5 {
            s.push(path[0].0 as i32, path[0].1 as i32, t);
            t += 16;
        }
        for &(x, y) in path {
            if let Some(done) = s.push(x as i32, y as i32, t) {
                return Some(done);
            }
            t += ms_per_point;
        }
        s.tick(t + 200)
    }

    #[test]
    fn a_quick_swoop_becomes_one_stroke() {
        let path = swoop(400.0, 150.0, true, 0.0);
        let stroke = segment(&path, 8).expect("no stroke");
        assert!(path_length(&stroke) > 500.0, "{}", path_length(&stroke));
    }

    #[test]
    fn slow_movement_is_not_a_stroke() {
        assert!(segment(&swoop(400.0, 150.0, true, 0.0), 60).is_none());
    }
}

#[cfg(test)]
mod tuning {
    use super::*;

    #[test]
    #[ignore]
    fn print_distances() {
        let s = |p: &[P]| Sample::from_path(p).unwrap();
        let swoop = |w: f32, h: f32, right: bool, wob: f32| -> Vec<P> {
            (0..=40)
                .map(|i| {
                    let t = i as f32 / 40.0;
                    let a = std::f32::consts::PI * if right { 1.0 - t } else { t };
                    (500.0 + w / 2.0 * a.cos() + wob * (i as f32 * 1.3).sin(), 500.0 - h * a.sin())
                })
                .collect()
        };
        let rec = s(&swoop(400.0, 150.0, true, 0.0));
        let line: Vec<P> = (0..=40).map(|i| (300.0 + i as f32 * 10.0, 500.0)).collect();
        let shallow = s(&swoop(400.0, 60.0, true, 0.0));
        println!("wobbly copy {:.3}", distance(&rec, &s(&swoop(380.0, 165.0, true, 6.0))));
        println!("taller      {:.3}", distance(&rec, &s(&swoop(400.0, 240.0, true, 0.0))));
        println!("shallow     {:.3}", distance(&rec, &shallow));
        println!("line        {:.3}", distance(&rec, &s(&line)));
        println!("reversed    {:.3}", distance(&rec, &s(&swoop(400.0, 150.0, false, 0.0))));
    }
}
