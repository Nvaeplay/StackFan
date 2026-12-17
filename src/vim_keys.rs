//! Keyboard modes for StackFan's surfaces (fan, launcher ring, overview):
//! Vimium-style hints on `f`, h/j/k/l moves by screen geometry, `/` search in
//! the launcher, `?` help, Esc steps back one level. Pure logic, no Win32: the
//! caller translates key messages into `KeyEvent`s, passes the targets as they
//! are drawn right now, and acts on the returned `Action`.
//!
//! Hint labels
//! - Built from home-row keys, best keys first (`HINT_CHARS`). The set is
//!   prefix-free, so a label activates the moment it is complete; no Enter.
//! - Variable length: most targets get one key and a few get two (see
//!   `plan_labels` and the `measured_keystrokes` test, which compares this
//!   with fixed-length labels for 5, 12 and 40 targets).
//! - A label belongs to one window for the whole hint session. A window that
//!   goes away retires its label; it is never handed to another window, and
//!   typing it cancels the hints (`Action::Stale`). A window that appears
//!   mid-session only gets a spare label from the same prefix-free plan, or
//!   none until `f` is pressed again.
//! - Re-entering hints with the same windows gives each the label it had.
//!
//! The launcher opens in Search mode so the first key typed is always text
//! (type-to-search); Tab, routed by the caller, switches it to Normal mode for
//! hints and h/j/k/l. The fan and overview open in Normal mode.
//!
//! Closing windows: a fresh, plain `x` in Normal mode with a selection
//! becomes `Action::CloseKey`. Single-x versus double-x timing lives in
//! window_close.rs; this module only decides which presses count.

use crate::geom::Rect;

/// Window handle as an integer (`hwnd as isize`).
pub type Id = isize;

/// Home-row keys, most comfortable first. Hints only ever use these.
pub const HINT_CHARS: &[char] = &['f', 'j', 'd', 'k', 's', 'l', 'a', 'g', 'h'];

/// A window, or the card standing in for it, where it is drawn on screen now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub id: Id,
    pub rect: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Fan,
    Launcher,
    Overview,
}

/// A key, already translated: `Char` holds what the layout types (`?` is
/// `Char('?')`, whatever Shift did to get it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Left,
    Right,
    Up,
    Down,
    Enter,
    Esc,
    Backspace,
    /// Never ours: the caller routes it (launcher: Search/Normal toggle via
    /// `set_mode`; overview: step in).
    Tab,
    Other,
}

/// Modifiers held with the key. Shift is folded into `Key::Char`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub win: bool,
}

impl Mods {
    fn any(&self) -> bool {
        self.ctrl || self.alt || self.win
    }

    /// Ctrl+Alt without Win is how Windows reports AltGr on many layouts.
    fn altgr(&self) -> bool {
        self.ctrl && self.alt && !self.win
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    pub key: Key,
    pub mods: Mods,
    /// Keyboard autorepeat (the key was already down).
    pub repeat: bool,
}

impl KeyEvent {
    #[cfg(test)]
    pub fn plain(key: Key) -> KeyEvent {
        KeyEvent { key, mods: Mods::default(), repeat: false }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Hints,
    Search,
    Help,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Not ours: let the key go on to whatever else handles it.
    Unhandled,
    /// Swallowed; nothing to do.
    Consumed,
    /// Mode, labels, typed prefix or query changed: repaint the overlays.
    Redraw,
    /// Highlight this window.
    Select(Id),
    /// Bring this window forward. It was in the targets passed with the key;
    /// check it still exists before acting.
    Activate(Id),
    /// A fresh plain `x` for this window; window_close.rs decides what it does.
    CloseKey(Id),
    /// Esc in Normal mode: close the surface.
    Dismiss,
    /// The window a typed hint prefix pointed at went away; hints are cancelled.
    Stale,
    /// The search text changed; refilter and pass the new targets next time.
    SearchChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

impl Dir {
    fn opposite(self) -> Dir {
        match self {
            Dir::Left => Dir::Right,
            Dir::Right => Dir::Left,
            Dir::Up => Dir::Down,
            Dir::Down => Dir::Up,
        }
    }
}

/// One hint session: who holds which label, what is left over, what retired.
#[derive(Default)]
struct Hints {
    assigned: Vec<(Id, String)>,
    spare: Vec<String>,
    retired: Vec<String>,
    typed: String,
}

impl Hints {
    fn label_of(&self, id: Id) -> Option<&str> {
        self.assigned.iter().find(|(i, _)| *i == id).map(|(_, l)| l.as_str())
    }

    fn any_starts_with(&self, prefix: &str) -> bool {
        self.assigned.iter().any(|(_, l)| l.starts_with(prefix))
    }
}

pub struct VimKeys {
    surface: Surface,
    mode: Mode,
    /// Mode to go back to when help closes.
    help_return: Mode,
    selected: Option<Id>,
    anchor: Option<(i32, i32)>,
    /// Last directional move (from, dir, to), so the opposite key walks back.
    last_move: Option<(Id, Dir, Id)>,
    hints: Hints,
    /// Labels from the last hint session, reused when the same windows return.
    remembered: Vec<(Id, String)>,
    query: String,
}

impl VimKeys {
    pub fn new(surface: Surface) -> VimKeys {
        VimKeys {
            surface,
            mode: home_mode(surface),
            help_return: Mode::Normal,
            selected: None,
            anchor: None,
            last_move: None,
            hints: Hints::default(),
            remembered: Vec::new(),
            query: String::new(),
        }
    }

    pub fn surface(&self) -> Surface {
        self.surface
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Hints are on screen (also while help is open over them).
    pub fn hints_visible(&self) -> bool {
        self.mode == Mode::Hints || (self.mode == Mode::Help && self.help_return == Mode::Hints)
    }

    pub fn selected(&self) -> Option<Id> {
        self.selected
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// Hint keys typed so far.
    pub fn typed(&self) -> &str {
        &self.hints.typed
    }

    /// Live labels. Draw the `typed()` part of each dimmed, and hide labels
    /// that don't start with it.
    pub fn hints(&self) -> impl Iterator<Item = (Id, &str)> {
        self.hints.assigned.iter().map(|(i, l)| (*i, l.as_str()))
    }

    #[cfg(test)]
    pub fn label_of(&self, id: Id) -> Option<&str> {
        self.hints.label_of(id)
    }

    /// Cursor position, used to choose the first window when nothing is selected.
    pub fn set_anchor(&mut self, p: Option<(i32, i32)>) {
        self.anchor = p;
    }

    /// Follow a selection made some other way (mouse hover, surface opening).
    /// Switch between Normal and Search (the launcher's Tab). The query is
    /// kept so hints and h/j/k/l work on the filtered results. Hints and Help
    /// are entered by keys only; asking for them here does nothing.
    pub fn set_mode(&mut self, mode: Mode) {
        if !matches!(mode, Mode::Normal | Mode::Search) || self.mode == mode {
            return;
        }
        if self.hints_visible() {
            self.cancel_hints();
        }
        self.mode = mode;
    }

    pub fn set_selected(&mut self, id: Option<Id>) {
        if self.selected != id {
            self.last_move = None;
        }
        self.selected = id;
    }

    /// The window set or layout changed without a key press.
    pub fn refresh(&mut self, targets: &[Target]) -> Action {
        self.sync(targets)
    }

    pub fn key(&mut self, ev: KeyEvent, targets: &[Target]) -> Action {
        if ev.key == Key::Tab {
            return Action::Unhandled;
        }
        match self.sync(targets) {
            // The key was aimed at labels that no longer mean what they did.
            Action::Stale => return Action::Stale,
            _ => {}
        }
        match self.mode {
            Mode::Normal => self.key_normal(ev, targets),
            Mode::Hints => self.key_hints(ev, targets),
            Mode::Search => self.key_search(ev, targets),
            Mode::Help => self.key_help(ev),
        }
    }

    /// Drop anything that points at a window no longer in `targets`.
    fn sync(&mut self, targets: &[Target]) -> Action {
        let live = |id: Id| targets.iter().any(|t| t.id == id);
        let mut changed = false;
        if let Some(s) = self.selected {
            if !live(s) {
                self.selected = None;
                self.last_move = None;
                changed = true;
            }
        }
        if !self.hints_visible() {
            return if changed { Action::Redraw } else { Action::Consumed };
        }
        let h = &mut self.hints;
        let before = h.assigned.len();
        let mut i = 0;
        while i < h.assigned.len() {
            if live(h.assigned[i].0) {
                i += 1;
            } else {
                let (_, label) = h.assigned.remove(i);
                h.retired.push(label);
            }
        }
        changed |= h.assigned.len() != before;
        if !h.typed.is_empty() && !h.any_starts_with(&h.typed) {
            self.cancel_hints();
            return Action::Stale;
        }
        // Newcomers take spare labels that don't clash with what is typed.
        for t in targets {
            if h.label_of(t.id).is_some() {
                continue;
            }
            let Some(pos) = h.spare.iter().position(|l| !l.starts_with(&h.typed) || h.typed.is_empty()) else {
                break;
            };
            let label = h.spare.remove(pos);
            h.assigned.push((t.id, label));
            changed = true;
        }
        if changed { Action::Redraw } else { Action::Consumed }
    }

    fn key_normal(&mut self, ev: KeyEvent, targets: &[Target]) -> Action {
        if ev.mods.any() {
            return Action::Unhandled;
        }
        match ev.key {
            Key::Char('f') => {
                if ev.repeat || targets.is_empty() {
                    return Action::Consumed;
                }
                self.start_hints(targets);
                Action::Redraw
            }
            Key::Char('h') | Key::Left => self.step(Dir::Left, targets),
            Key::Char('l') | Key::Right => self.step(Dir::Right, targets),
            Key::Char('k') | Key::Up => self.step(Dir::Up, targets),
            Key::Char('j') | Key::Down => self.step(Dir::Down, targets),
            Key::Enter => {
                if ev.repeat {
                    return Action::Consumed;
                }
                match self.selected {
                    Some(id) => Action::Activate(id),
                    None => Action::Consumed,
                }
            }
            Key::Char('?') => {
                if ev.repeat {
                    return Action::Consumed;
                }
                self.open_help();
                Action::Redraw
            }
            Key::Char('/') if self.surface == Surface::Launcher => {
                if ev.repeat {
                    return Action::Consumed;
                }
                self.mode = Mode::Search;
                self.query.clear();
                Action::Redraw
            }
            Key::Char('x') => {
                if ev.repeat {
                    return Action::Consumed;
                }
                match self.selected {
                    Some(id) => Action::CloseKey(id),
                    None => Action::Consumed,
                }
            }
            Key::Esc => {
                if ev.repeat {
                    return Action::Consumed;
                }
                Action::Dismiss
            }
            _ => Action::Unhandled,
        }
    }

    fn key_hints(&mut self, ev: KeyEvent, targets: &[Target]) -> Action {
        if ev.mods.any() {
            return Action::Unhandled;
        }
        // Holding a key must not type a label twice or unwind twice.
        if ev.repeat && ev.key != Key::Backspace {
            return Action::Consumed;
        }
        match ev.key {
            Key::Esc => {
                self.cancel_hints();
                Action::Redraw
            }
            Key::Backspace => {
                if self.hints.typed.pop().is_some() { Action::Redraw } else { Action::Consumed }
            }
            Key::Enter => {
                let mut matching = self.hints.assigned.iter().filter(|(_, l)| l.starts_with(&self.hints.typed));
                match (matching.next(), matching.next()) {
                    (Some((id, _)), None) => {
                        let id = *id;
                        self.finish_hint(id)
                    }
                    _ => Action::Consumed,
                }
            }
            Key::Char('?') => {
                self.open_help();
                Action::Redraw
            }
            Key::Char(c) if HINT_CHARS.contains(&c) => {
                let mut next = self.hints.typed.clone();
                next.push(c);
                if let Some(id) = self.hints.assigned.iter().find(|(_, l)| *l == next).map(|(i, _)| *i) {
                    debug_assert!(targets.iter().any(|t| t.id == id));
                    return self.finish_hint(id);
                }
                if self.hints.any_starts_with(&next) {
                    self.hints.typed = next;
                    return Action::Redraw;
                }
                if self.hints.retired.iter().any(|l| l.starts_with(&next)) {
                    // Typed toward a window that went away.
                    self.cancel_hints();
                    return Action::Stale;
                }
                Action::Consumed
            }
            // Everything else, `x` included, is inert while hints are up.
            _ => Action::Consumed,
        }
    }

    fn key_search(&mut self, ev: KeyEvent, targets: &[Target]) -> Action {
        let literal = !ev.mods.any() || ev.mods.altgr();
        match ev.key {
            Key::Char(c) if literal && !c.is_control() => {
                self.query.push(c);
                Action::SearchChanged
            }
            _ if ev.mods.any() => Action::Unhandled,
            Key::Backspace => {
                if self.query.pop().is_some() { Action::SearchChanged } else { Action::Consumed }
            }
            Key::Left => self.step(Dir::Left, targets),
            Key::Right => self.step(Dir::Right, targets),
            Key::Up => self.step(Dir::Up, targets),
            Key::Down => self.step(Dir::Down, targets),
            Key::Enter => {
                if ev.repeat {
                    return Action::Consumed;
                }
                let id = self.selected.or_else(|| reading_order(targets).first().map(|t| t.id));
                match id {
                    Some(id) => {
                        self.query.clear();
                        Action::Activate(id)
                    }
                    None => Action::Consumed,
                }
            }
            Key::Esc => {
                if ev.repeat {
                    return Action::Consumed;
                }
                // One level at a time: clear the text, then close.
                if self.query.is_empty() {
                    return Action::Dismiss;
                }
                self.query.clear();
                Action::SearchChanged
            }
            _ => Action::Consumed,
        }
    }

    fn key_help(&mut self, ev: KeyEvent) -> Action {
        if ev.mods.any() {
            return Action::Unhandled;
        }
        match ev.key {
            Key::Esc | Key::Char('?') if !ev.repeat => {
                self.mode = self.help_return;
                Action::Redraw
            }
            _ => Action::Consumed,
        }
    }

    fn open_help(&mut self) {
        self.help_return = self.mode;
        self.mode = Mode::Help;
    }

    fn start_hints(&mut self, targets: &[Target]) {
        let ordered = reading_order(targets);
        let (mut pool, spare) = plan_labels(ordered.len(), HINT_CHARS);
        let mut assigned: Vec<(Id, String)> = Vec::with_capacity(ordered.len());
        // Windows seen in the last session keep their label if it is in the plan.
        for t in &ordered {
            if let Some((_, l)) = self.remembered.iter().find(|(i, _)| *i == t.id) {
                if let Some(pos) = pool.iter().position(|p| p == l) {
                    assigned.push((t.id, pool.remove(pos)));
                }
            }
        }
        for t in &ordered {
            if !assigned.iter().any(|(i, _)| *i == t.id) {
                assigned.push((t.id, pool.remove(0)));
            }
        }
        self.hints = Hints { assigned, spare, retired: Vec::new(), typed: String::new() };
        self.mode = Mode::Hints;
    }

    fn finish_hint(&mut self, id: Id) -> Action {
        self.cancel_hints();
        self.selected = Some(id);
        self.last_move = None;
        Action::Activate(id)
    }

    fn cancel_hints(&mut self) {
        if !self.hints.assigned.is_empty() {
            self.remembered = self.hints.assigned.clone();
        }
        self.hints = Hints::default();
        self.mode = Mode::Normal;
    }

    fn step(&mut self, dir: Dir, targets: &[Target]) -> Action {
        let next = match self.selected {
            Some(cur) => {
                // Walking back the way we came returns to the same window.
                let back = self.last_move.and_then(|(from, d, to)| {
                    (to == cur && d.opposite() == dir && targets.iter().any(|t| t.id == from)).then_some(from)
                });
                back.or_else(|| neighbour(cur, dir, targets))
            }
            None => self.first_pick(dir, targets),
        };
        match next {
            Some(id) => {
                self.last_move = self.selected.map(|from| (from, dir, id));
                self.selected = Some(id);
                Action::Select(id)
            }
            None => Action::Consumed,
        }
    }

    /// Nothing selected yet: from the cursor, the nearest window that way;
    /// if none lies that way, the nearest window at all.
    fn first_pick(&self, dir: Dir, targets: &[Target]) -> Option<Id> {
        let Some((ax, ay)) = self.anchor else {
            return reading_order(targets).first().map(|t| t.id);
        };
        let p = (ax as f32, ay as f32);
        let point = Rect { left: ax, top: ay, right: ax, bottom: ay };
        directional(p, &point, None, dir, targets).or_else(|| {
            targets
                .iter()
                .min_by(|a, b| dist2(p, center(&a.rect)).total_cmp(&dist2(p, center(&b.rect))))
                .map(|t| t.id)
        })
    }
}

fn home_mode(surface: Surface) -> Mode {
    match surface {
        Surface::Launcher => Mode::Search,
        Surface::Fan | Surface::Overview => Mode::Normal,
    }
}

/// Prefix-free labels for `n` targets: `(assigned, spare)`, best first.
///
/// Start with one key per label; while there are too few, split the shortest,
/// least comfortable label into one child per key. Comfortable keys stay
/// single, and the leftover children are spares for windows that appear later.
pub fn plan_labels(n: usize, chars: &[char]) -> (Vec<String>, Vec<String>) {
    assert!(chars.len() >= 2);
    let mut leaves: Vec<String> = chars.iter().map(|c| c.to_string()).collect();
    while leaves.len() < n {
        let shortest = leaves.iter().map(|l| l.chars().count()).min().unwrap();
        let pos = leaves.iter().rposition(|l| l.chars().count() == shortest).unwrap();
        let parent = leaves.remove(pos);
        leaves.extend(chars.iter().map(|c| format!("{parent}{c}")));
    }
    sort_labels(&mut leaves, chars);
    let spare = leaves.split_off(n.min(leaves.len()));
    (leaves, spare)
}

/// Fixed-length labels: every label as long as the longest. Kept for the
/// keystroke comparison in tests.
#[cfg(test)]
pub fn plan_fixed_labels(n: usize, chars: &[char]) -> Vec<String> {
    let mut len = 1;
    while chars.len().pow(len as u32) < n {
        len += 1;
    }
    let mut out = vec![String::new()];
    for _ in 0..len {
        out = out.iter().flat_map(|p| chars.iter().map(move |c| format!("{p}{c}"))).collect();
    }
    sort_labels(&mut out, chars);
    out.truncate(n);
    out
}

fn sort_labels(labels: &mut [String], chars: &[char]) {
    let rank = |c: char| chars.iter().position(|&k| k == c).unwrap_or(usize::MAX);
    labels.sort_by(|a, b| {
        a.chars().count().cmp(&b.chars().count()).then_with(|| a.chars().map(rank).cmp(b.chars().map(rank)))
    });
}

fn center(r: &Rect) -> (f32, f32) {
    ((r.left + r.right) as f32 / 2.0, (r.top + r.bottom) as f32 / 2.0)
}

fn dist2(a: (f32, f32), b: (f32, f32)) -> f32 {
    (a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)
}

/// Targets top to bottom in rows, left to right within a row. Two targets
/// share a row when their centres are within half the shorter one's height.
fn reading_order(targets: &[Target]) -> Vec<Target> {
    let mut v = targets.to_vec();
    v.sort_by(|a, b| center(&a.rect).1.total_cmp(&center(&b.rect).1));
    let mut rows: Vec<Vec<Target>> = Vec::new();
    for t in v {
        let (_, cy) = center(&t.rect);
        let fits = rows.last().is_some_and(|row| {
            let first = &row[0];
            let tol = first.rect.height().min(t.rect.height()).max(1) as f32 / 2.0;
            (cy - center(&first.rect).1).abs() <= tol
        });
        if fits {
            rows.last_mut().unwrap().push(t);
        } else {
            rows.push(vec![t]);
        }
    }
    rows.into_iter()
        .flat_map(|mut row| {
            row.sort_by(|a, b| center(&a.rect).0.total_cmp(&center(&b.rect).0).then(a.id.cmp(&b.id)));
            row
        })
        .collect()
}

/// The nearest target that way from `cur`, by screen geometry.
pub fn neighbour(cur: Id, dir: Dir, targets: &[Target]) -> Option<Id> {
    let from = targets.iter().find(|t| t.id == cur)?;
    directional(center(&from.rect), &from.rect, Some(cur), dir, targets)
}

/// Candidates must lie past `p` in `dir`, and within 45 degrees of it when
/// any do (so on the launcher ring, `l` from the left card crosses to the
/// right card instead of sliding round to its neighbour below). Score is the distance along `dir`
/// plus twice the sideways offset, so a window in the same row or column
/// beats a closer one off to the side. Sideways offset counts as zero when
/// the two rects overlap across `dir` (same row in a grid, stacked cards in a
/// fan). Ties go to the nearer centre, then to the lower id.
fn directional(p: (f32, f32), from: &Rect, skip: Option<Id>, dir: Dir, targets: &[Target]) -> Option<Id> {
    directional_within(p, from, skip, dir, targets, true)
        .or_else(|| directional_within(p, from, skip, dir, targets, false))
}

fn directional_within(
    p: (f32, f32),
    from: &Rect,
    skip: Option<Id>,
    dir: Dir,
    targets: &[Target],
    cone: bool,
) -> Option<Id> {
    let mut best: Option<(f32, f32, Id)> = None;
    for t in targets {
        if Some(t.id) == skip {
            continue;
        }
        let c = center(&t.rect);
        let (dx, dy) = (c.0 - p.0, c.1 - p.1);
        let (along, side, overlap) = match dir {
            Dir::Right => (dx, dy.abs(), spans_overlap(from.top, from.bottom, t.rect.top, t.rect.bottom)),
            Dir::Left => (-dx, dy.abs(), spans_overlap(from.top, from.bottom, t.rect.top, t.rect.bottom)),
            Dir::Down => (dy, dx.abs(), spans_overlap(from.left, from.right, t.rect.left, t.rect.right)),
            Dir::Up => (-dy, dx.abs(), spans_overlap(from.left, from.right, t.rect.left, t.rect.right)),
        };
        if along < 1.0 || (cone && !overlap && side > along) {
            continue;
        }
        let score = along + if overlap { 0.0 } else { 2.0 * side };
        let d = dist2(p, c);
        let better = match best {
            None => true,
            Some((bs, bd, bid)) => {
                score < bs - 0.01 || ((score - bs).abs() <= 0.01 && (d < bd || (d == bd && t.id < bid)))
            }
        };
        if better {
            best = Some((score, d, t.id));
        }
    }
    best.map(|(_, _, id)| id)
}

fn spans_overlap(a0: i32, a1: i32, b0: i32, b1: i32) -> bool {
    a0.max(b0) < a1.min(b1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { left: x, top: y, right: x + w, bottom: y + h }
    }

    fn t(id: Id, x: i32, y: i32) -> Target {
        Target { id, rect: rect(x, y, 100, 80) }
    }

    /// A `cols` wide grid of 100x80 tiles, 20 px apart, ids from 1.
    fn grid(n: usize, cols: usize) -> Vec<Target> {
        (0..n).map(|i| t(i as Id + 1, (i % cols) as i32 * 120, (i / cols) as i32 * 100)).collect()
    }

    /// `n` cards on a circle of radius 300 around (500, 500), id 1 at the top,
    /// going clockwise, turned by `turn` radians.
    fn ring(n: usize, turn: f32) -> Vec<Target> {
        (0..n)
            .map(|i| {
                let a = turn + i as f32 / n as f32 * std::f32::consts::TAU;
                let (cx, cy) = (500.0 + 300.0 * a.sin(), 500.0 - 300.0 * a.cos());
                Target { id: i as Id + 1, rect: rect(cx as i32 - 40, cy as i32 - 30, 80, 60) }
            })
            .collect()
    }

    /// A launcher after Tab: Normal mode.
    fn launcher_normal() -> VimKeys {
        let mut v = VimKeys::new(Surface::Launcher);
        v.set_mode(Mode::Normal);
        v
    }

    fn ch(c: char) -> KeyEvent {
        KeyEvent::plain(Key::Char(c))
    }

    fn rep(key: Key) -> KeyEvent {
        KeyEvent { key, mods: Mods::default(), repeat: true }
    }

    fn type_label(v: &mut VimKeys, label: &str, ts: &[Target]) -> Action {
        let mut last = Action::Consumed;
        for c in label.chars() {
            last = v.key(ch(c), ts);
        }
        last
    }

    fn is_prefix_free(labels: &[String]) -> bool {
        labels.iter().enumerate().all(|(i, a)| labels.iter().enumerate().all(|(j, b)| i == j || !b.starts_with(a.as_str())))
    }

    #[test]
    fn measured_keystrokes() {
        for n in [5usize, 12, 40] {
            let (var, spare) = plan_labels(n, HINT_CHARS);
            let fixed = plan_fixed_labels(n, HINT_CHARS);
            assert_eq!(var.len(), n);
            assert_eq!(fixed.len(), n);
            let mut all = var.clone();
            all.extend(spare.iter().cloned());
            assert!(is_prefix_free(&all), "variable labels for {n} not prefix-free");
            assert!(is_prefix_free(&fixed));
            let total = |ls: &[String]| ls.iter().map(|l| l.chars().count()).sum::<usize>();
            let (tv, tf) = (total(&var), total(&fixed));
            println!(
                "{n:>2} targets: variable {tv} keys ({:.2}/target, max {}, {} spare), fixed {tf} keys ({:.2}/target)",
                tv as f32 / n as f32,
                var.iter().map(|l| l.len()).max().unwrap(),
                spare.len(),
                tf as f32 / n as f32
            );
            assert!(tv <= tf);
            assert!(var.iter().all(|l| l.chars().all(|c| HINT_CHARS.contains(&c))));
        }
        // The numbers the module doc relies on.
        assert_eq!(plan_labels(5, HINT_CHARS).0, ["f", "j", "d", "k", "s"]);
        let (twelve, _) = plan_labels(12, HINT_CHARS);
        assert_eq!(&twelve[..8], ["f", "j", "d", "k", "s", "l", "a", "g"]);
        assert!(twelve[8..].iter().all(|l| l.starts_with('h') && l.len() == 2));
        let forty: usize = plan_labels(40, HINT_CHARS).0.iter().map(|l| l.len()).sum();
        assert_eq!(forty, 75);
    }

    #[test]
    fn hint_activates_on_complete_label() {
        let ts = grid(5, 5);
        let mut v = VimKeys::new(Surface::Fan);
        assert_eq!(v.key(ch('f'), &ts), Action::Redraw);
        assert_eq!(v.mode(), Mode::Hints);
        // Reading order: id 1 is leftmost and gets the best key.
        assert_eq!(v.label_of(1), Some("f"));
        assert_eq!(v.label_of(3), Some("d"));
        assert_eq!(v.key(ch('d'), &ts), Action::Activate(3));
        assert_eq!(v.mode(), Mode::Normal);
        assert_eq!(v.selected(), Some(3));
    }

    #[test]
    fn two_key_hint_and_backspace_and_enter() {
        let ts = grid(12, 4);
        let mut v = VimKeys::new(Surface::Overview);
        v.key(ch('f'), &ts);
        let (id, label) = v.hints().find(|(_, l)| l.len() == 2).map(|(i, l)| (i, l.to_string())).unwrap();
        let first = label.chars().next().unwrap();
        assert_eq!(v.key(ch(first), &ts), Action::Redraw);
        assert_eq!(v.typed(), first.to_string());
        // Not a hint key, and not a label continuation: ignored.
        assert_eq!(v.key(ch('x'), &ts), Action::Consumed);
        assert_eq!(v.key(ch('q'), &ts), Action::Consumed);
        assert_eq!(v.key(KeyEvent::plain(Key::Backspace), &ts), Action::Redraw);
        assert_eq!(v.typed(), "");
        // Enter only activates once the prefix is unambiguous.
        v.key(ch(first), &ts);
        assert_eq!(v.key(KeyEvent::plain(Key::Enter), &ts), Action::Consumed);
        assert_eq!(type_label(&mut v, &label[1..], &ts), Action::Activate(id));
    }

    #[test]
    fn single_key_matching_is_prefix_conflict_free_for_many_targets() {
        // Typing any complete label never passes through another label.
        for n in [5usize, 12, 40] {
            let ts = grid(n, 8);
            let labels: Vec<(Id, String)> = {
                let mut v = VimKeys::new(Surface::Overview);
                v.key(ch('f'), &ts);
                v.hints().map(|(i, l)| (i, l.to_string())).collect()
            };
            assert_eq!(labels.len(), n);
            for (id, label) in &labels {
                let mut v = VimKeys::new(Surface::Overview);
                v.key(ch('f'), &ts);
                let mut out = Vec::new();
                for c in label.chars() {
                    out.push(v.key(ch(c), &ts));
                }
                assert_eq!(out.last(), Some(&Action::Activate(*id)));
                assert!(out[..out.len() - 1].iter().all(|a| *a == Action::Redraw));
            }
        }
    }

    #[test]
    fn target_vanishing_mid_prefix_cancels_and_label_is_never_transferred() {
        let ts = grid(12, 4);
        let mut v = VimKeys::new(Surface::Overview);
        v.key(ch('f'), &ts);
        let doubles: Vec<(Id, String)> =
            v.hints().filter(|(_, l)| l.len() == 2).map(|(i, l)| (i, l.to_string())).collect();
        assert_eq!(doubles.len(), 4);
        // Type the shared first key, then one of its windows closes.
        v.key(ch('h'), &ts);
        let (gone, gone_label) = doubles[0].clone();
        let fewer: Vec<Target> = ts.iter().copied().filter(|t| t.id != gone).collect();
        assert_eq!(v.refresh(&fewer), Action::Redraw);
        assert_eq!(v.mode(), Mode::Hints);
        // Completing the dead label cancels instead of picking someone else.
        let last = gone_label.chars().nth(1).unwrap();
        assert_eq!(v.key(ch(last), &fewer), Action::Stale);
        assert_eq!(v.mode(), Mode::Normal);

        // Every window that shared the prefix goes away: cancel at once.
        let mut v = VimKeys::new(Surface::Overview);
        v.key(ch('f'), &ts);
        v.key(ch('h'), &ts);
        let none_h: Vec<Target> =
            ts.iter().copied().filter(|t| !doubles.iter().any(|(i, _)| *i == t.id)).collect();
        assert_eq!(v.key(ch('f'), &none_h), Action::Stale);
        assert_eq!(v.mode(), Mode::Normal);
    }

    #[test]
    fn newcomer_takes_a_spare_never_a_retired_label() {
        let ts = grid(12, 4);
        let mut v = VimKeys::new(Surface::Fan);
        v.key(ch('f'), &ts);
        let gone_label = v.label_of(2).unwrap().to_string();
        let mut next: Vec<Target> = ts.iter().copied().filter(|t| t.id != 2).collect();
        next.push(t(99, 0, 400));
        assert_eq!(v.refresh(&next), Action::Redraw);
        let new_label = v.label_of(99).unwrap().to_string();
        assert_ne!(new_label, gone_label);
        let all: Vec<String> = v.hints().map(|(_, l)| l.to_string()).collect();
        assert!(is_prefix_free(&all));
        // Typing the retired label cancels.
        assert_eq!(type_label(&mut v, &gone_label, &next), Action::Stale);
    }

    #[test]
    fn newcomer_without_spare_stays_unlabelled() {
        let ts = grid(9, 9);
        let mut v = VimKeys::new(Surface::Fan);
        v.key(ch('f'), &ts);
        let mut more = ts.clone();
        more.push(t(50, 0, 300));
        assert_eq!(v.refresh(&more), Action::Consumed);
        assert_eq!(v.label_of(50), None);
        assert_eq!(v.hints().count(), 9);
    }

    #[test]
    fn launcher_rotation_keeps_labels_on_their_windows() {
        let before = ring(8, 0.0);
        let mut v = launcher_normal();
        v.key(ch('f'), &before);
        let labels: Vec<(Id, String)> = v.hints().map(|(i, l)| (i, l.to_string())).collect();
        // The ring turns while hints are up; rects move, ids stay.
        let after = ring(8, 1.3);
        assert_eq!(v.refresh(&after), Action::Consumed);
        for (id, l) in &labels {
            assert_eq!(v.label_of(*id), Some(l.as_str()));
        }
        let (id, l) = &labels[3];
        assert_eq!(type_label(&mut v, l, &after), Action::Activate(*id));
    }

    #[test]
    fn reentering_hints_reuses_labels() {
        let ts = grid(6, 3);
        let mut v = VimKeys::new(Surface::Fan);
        v.key(ch('f'), &ts);
        let first: Vec<(Id, String)> = v.hints().map(|(i, l)| (i, l.to_string())).collect();
        v.key(KeyEvent::plain(Key::Esc), &ts);
        // Same windows, drawn in a different place: same labels.
        let moved: Vec<Target> = ts.iter().rev().enumerate().map(|(i, x)| t(x.id, i as i32 * 120, 0)).collect();
        v.key(ch('f'), &moved);
        for (id, l) in &first {
            assert_eq!(v.label_of(*id), Some(l.as_str()));
        }
    }

    #[test]
    fn grid_navigation_matches_geometry() {
        // 1 2 3
        // 4 5 6
        // 7 8 9
        let ts = grid(9, 3);
        let mut v = VimKeys::new(Surface::Overview);
        v.set_selected(Some(5));
        assert_eq!(v.key(ch('l'), &ts), Action::Select(6));
        assert_eq!(v.key(ch('l'), &ts), Action::Consumed); // edge: stays
        assert_eq!(v.key(ch('k'), &ts), Action::Select(3));
        assert_eq!(v.key(ch('h'), &ts), Action::Select(2));
        assert_eq!(v.key(ch('j'), &ts), Action::Select(5));
        assert_eq!(v.key(KeyEvent::plain(Key::Down), &ts), Action::Select(8));
        assert_eq!(v.key(KeyEvent::plain(Key::Left), &ts), Action::Select(7));
        assert_eq!(v.selected(), Some(7));
    }

    #[test]
    fn ring_navigation_follows_the_circle() {
        // 8 cards: 1 top, 3 right, 5 bottom, 7 left.
        let ts = ring(8, 0.0);
        let mut v = launcher_normal();
        v.set_selected(Some(1));
        assert_eq!(v.key(ch('l'), &ts), Action::Select(2));
        v.set_selected(Some(7));
        assert_eq!(v.key(ch('l'), &ts), Action::Select(3));
        v.set_selected(Some(1));
        assert_eq!(v.key(ch('j'), &ts), Action::Select(5));
        v.set_selected(Some(3));
        assert_eq!(v.key(ch('h'), &ts), Action::Select(7));
        assert_eq!(v.key(ch('k'), &ts), Action::Select(8));
    }

    #[test]
    fn fan_cards_in_a_row_with_overlap() {
        // Fan cards overlap sideways and differ in height.
        let ts = vec![
            Target { id: 10, rect: rect(0, 100, 300, 200) },
            Target { id: 11, rect: rect(200, 60, 300, 280) },
            Target { id: 12, rect: rect(400, 120, 300, 160) },
            Target { id: 13, rect: rect(600, 0, 300, 400) },
        ];
        let mut v = VimKeys::new(Surface::Fan);
        v.set_selected(Some(10));
        assert_eq!(v.key(ch('l'), &ts), Action::Select(11));
        assert_eq!(v.key(ch('l'), &ts), Action::Select(12));
        assert_eq!(v.key(ch('l'), &ts), Action::Select(13));
        assert_eq!(v.key(ch('h'), &ts), Action::Select(12));
    }

    #[test]
    fn opposite_key_walks_back() {
        // From the wide bottom tile, k picks one of two tops; j must return.
        let ts = vec![t(1, 0, 0), t(2, 140, 0), Target { id: 3, rect: rect(0, 120, 240, 80) }];
        let mut v = VimKeys::new(Surface::Overview);
        v.set_selected(Some(2));
        assert_eq!(v.key(ch('j'), &ts), Action::Select(3));
        assert_eq!(v.key(ch('k'), &ts), Action::Select(2));
        v.set_selected(Some(1));
        assert_eq!(v.key(ch('j'), &ts), Action::Select(3));
        assert_eq!(v.key(ch('k'), &ts), Action::Select(1));
    }

    #[test]
    fn first_move_starts_near_the_cursor() {
        let ts = grid(9, 3);
        let mut v = VimKeys::new(Surface::Overview);
        // Cursor at the left edge of the bottom row: tile 7 is the first
        // thing to its right.
        v.set_anchor(Some((0, 250)));
        assert_eq!(v.key(ch('l'), &ts), Action::Select(7));
        let mut v = VimKeys::new(Surface::Overview);
        v.set_anchor(Some((115, 250)));
        assert_eq!(v.key(ch('l'), &ts), Action::Select(8));
        let mut v = VimKeys::new(Surface::Overview);
        assert_eq!(v.key(ch('j'), &ts), Action::Select(1));
    }

    #[test]
    fn navigation_repeats_but_actions_do_not() {
        let ts = grid(9, 9);
        let mut v = VimKeys::new(Surface::Fan);
        v.set_selected(Some(1));
        assert_eq!(v.key(rep(Key::Char('l')), &ts), Action::Select(2));
        assert_eq!(v.key(rep(Key::Char('l')), &ts), Action::Select(3));
        assert_eq!(v.key(rep(Key::Enter), &ts), Action::Consumed);
        assert_eq!(v.key(rep(Key::Char('x')), &ts), Action::Consumed);
        assert_eq!(v.key(rep(Key::Char('f')), &ts), Action::Consumed);
        assert_eq!(v.mode(), Mode::Normal);
        assert_eq!(v.key(rep(Key::Esc), &ts), Action::Consumed);
        // In hints, a held key types one label key, not many.
        v.key(ch('f'), &ts);
        assert_eq!(v.key(rep(Key::Char('f')), &ts), Action::Consumed);
        assert_eq!(v.mode(), Mode::Hints);
    }

    #[test]
    fn x_reaches_window_close_only_from_normal_mode() {
        let ts = grid(5, 5);
        let mut v = launcher_normal();
        assert_eq!(v.key(ch('x'), &ts), Action::Consumed); // nothing selected
        v.set_selected(Some(4));
        assert_eq!(v.key(ch('x'), &ts), Action::CloseKey(4));
        assert_eq!(v.key(ch('x'), &ts), Action::CloseKey(4)); // xx: window_close times it
        let ctrl = KeyEvent { key: Key::Char('x'), mods: Mods { ctrl: true, ..Mods::default() }, repeat: false };
        assert_eq!(v.key(ctrl, &ts), Action::Unhandled);
        // Hints: x is inert.
        v.key(ch('f'), &ts);
        assert_eq!(v.key(ch('x'), &ts), Action::Consumed);
        v.key(KeyEvent::plain(Key::Esc), &ts);
        // Search: x is a letter.
        v.key(ch('/'), &ts);
        assert_eq!(v.key(ch('x'), &ts), Action::SearchChanged);
        assert_eq!(v.query(), "x");
        v.set_mode(Mode::Normal);
        // Help: x is inert.
        v.key(ch('?'), &ts);
        assert_eq!(v.key(ch('x'), &ts), Action::Consumed);
        v.key(KeyEvent::plain(Key::Esc), &ts);
        // The selected window closed: nothing to send.
        let rest: Vec<Target> = ts.iter().copied().filter(|t| t.id != 4).collect();
        assert_eq!(v.key(ch('x'), &rest), Action::Consumed);
        assert_eq!(v.selected(), None);
    }

    #[test]
    fn search_types_everything_literally() {
        let ts = grid(5, 5);
        let mut v = VimKeys::new(Surface::Launcher);
        // Opens in Search: the very first key is text.
        assert_eq!(v.mode(), Mode::Search);
        for c in "fix hjkl?/ Ü 42".chars() {
            assert_eq!(v.key(ch(c), &ts), Action::SearchChanged);
        }
        assert_eq!(v.query(), "fix hjkl?/ Ü 42");
        // AltGr characters are text; Ctrl and Alt chords are not.
        let altgr = KeyEvent { key: Key::Char('@'), mods: Mods { ctrl: true, alt: true, win: false }, repeat: false };
        assert_eq!(v.key(altgr, &ts), Action::SearchChanged);
        let alt = KeyEvent { key: Key::Char('a'), mods: Mods { alt: true, ..Mods::default() }, repeat: false };
        assert_eq!(v.key(alt, &ts), Action::Unhandled);
        // Holding a letter or Backspace repeats as in any text box.
        assert_eq!(v.key(rep(Key::Char('z')), &ts), Action::SearchChanged);
        assert_eq!(v.key(rep(Key::Backspace), &ts), Action::SearchChanged);
        assert_eq!(v.query(), "fix hjkl?/ Ü 42@");
        assert_eq!(v.mode(), Mode::Search);
        // Arrows move through the results.
        assert_eq!(v.key(KeyEvent::plain(Key::Right), &ts), Action::Select(1));
        assert_eq!(v.key(KeyEvent::plain(Key::Right), &ts), Action::Select(2));
        assert_eq!(v.key(KeyEvent::plain(Key::Enter), &ts), Action::Activate(2));
        assert_eq!(v.query(), "");
    }

    #[test]
    fn search_enter_picks_first_result_and_esc_unwinds() {
        let ts = grid(5, 5);
        let mut v = VimKeys::new(Surface::Launcher);
        v.key(ch('c'), &ts);
        let filtered = vec![ts[3], ts[1]];
        assert_eq!(v.key(KeyEvent::plain(Key::Enter), &filtered), Action::Activate(2));
        v.key(ch('c'), &ts);
        // Esc clears the text first and stays in Search, then closes.
        assert_eq!(v.key(KeyEvent::plain(Key::Esc), &ts), Action::SearchChanged);
        assert_eq!((v.mode(), v.query()), (Mode::Search, ""));
        assert_eq!(v.key(KeyEvent::plain(Key::Backspace), &ts), Action::Consumed);
        assert_eq!(v.key(KeyEvent::plain(Key::Esc), &ts), Action::Dismiss);
    }

    #[test]
    fn tab_is_never_ours_and_set_mode_toggles_launcher() {
        let ts = grid(12, 4);
        for s in [Surface::Fan, Surface::Launcher, Surface::Overview] {
            let mut v = VimKeys::new(s);
            assert_eq!(v.key(KeyEvent::plain(Key::Tab), &ts), Action::Unhandled);
        }
        let mut v = VimKeys::new(Surface::Launcher);
        v.key(ch('c'), &ts);
        v.set_mode(Mode::Normal);
        // The query survives the switch; '/' goes back to Search.
        assert_eq!((v.mode(), v.query()), (Mode::Normal, "c"));
        assert_eq!(v.key(ch('/'), &ts), Action::Redraw);
        assert_eq!(v.mode(), Mode::Search);
        // Switching away from hints cancels them; Hints/Help are key-only.
        v.set_mode(Mode::Normal);
        v.key(ch('f'), &ts);
        v.key(ch('h'), &ts);
        v.set_mode(Mode::Help);
        assert_eq!(v.mode(), Mode::Hints);
        v.set_mode(Mode::Search);
        assert_eq!((v.mode(), v.typed(), v.hints().count()), (Mode::Search, "", 0));
        // Normal-mode Esc closes the launcher.
        v.set_mode(Mode::Normal);
        assert_eq!(v.key(KeyEvent::plain(Key::Esc), &ts), Action::Dismiss);
    }

    #[test]
    fn surfaces_open_in_their_home_mode() {
        assert_eq!(VimKeys::new(Surface::Launcher).mode(), Mode::Search);
        assert_eq!(VimKeys::new(Surface::Fan).mode(), Mode::Normal);
        assert_eq!(VimKeys::new(Surface::Overview).mode(), Mode::Normal);
    }

    #[test]
    fn vanished_selection_is_dropped_not_moved() {
        let ts = grid(3, 3);
        let mut v = VimKeys::new(Surface::Fan);
        v.set_selected(Some(2));
        let rest = vec![ts[0], ts[2]];
        assert_eq!(v.refresh(&rest), Action::Redraw);
        assert_eq!(v.selected(), None);
        assert_eq!(v.key(ch('x'), &rest), Action::Consumed);
    }

    #[test]
    fn slash_searches_only_in_the_launcher() {
        let ts = grid(3, 3);
        for s in [Surface::Fan, Surface::Overview] {
            let mut v = VimKeys::new(s);
            assert_eq!(v.key(ch('/'), &ts), Action::Unhandled);
            assert_eq!(v.mode(), Mode::Normal);
        }
    }

    #[test]
    fn help_opens_over_any_mode_but_search_and_esc_unwinds_one_level() {
        let ts = grid(12, 4);
        let mut v = launcher_normal();
        v.key(ch('f'), &ts);
        v.key(ch('h'), &ts);
        assert_eq!(v.key(ch('?'), &ts), Action::Redraw);
        assert_eq!(v.mode(), Mode::Help);
        assert!(v.hints_visible());
        assert_eq!(v.key(ch('j'), &ts), Action::Consumed);
        assert_eq!(v.key(KeyEvent::plain(Key::Esc), &ts), Action::Redraw);
        assert_eq!((v.mode(), v.typed()), (Mode::Hints, "h"));
        assert_eq!(v.key(KeyEvent::plain(Key::Esc), &ts), Action::Redraw);
        assert_eq!(v.mode(), Mode::Normal);
        assert_eq!(v.key(ch('?'), &ts), Action::Redraw);
        assert_eq!(v.key(ch('?'), &ts), Action::Redraw);
        assert_eq!(v.mode(), Mode::Normal);
        assert_eq!(v.key(KeyEvent::plain(Key::Esc), &ts), Action::Dismiss);
    }

    #[test]
    fn hint_target_vanishing_while_help_is_open() {
        let ts = grid(12, 4);
        let mut v = VimKeys::new(Surface::Fan);
        v.key(ch('f'), &ts);
        v.key(ch('h'), &ts);
        v.key(ch('?'), &ts);
        let doubles: Vec<Id> = v.hints().filter(|(_, l)| l.starts_with('h')).map(|(i, _)| i).collect();
        let rest: Vec<Target> = ts.iter().copied().filter(|t| !doubles.contains(&t.id)).collect();
        assert_eq!(v.refresh(&rest), Action::Stale);
        assert_eq!(v.mode(), Mode::Normal);
    }

    #[test]
    fn modifiers_pass_through_in_normal_and_hints() {
        let ts = grid(3, 3);
        let mut v = VimKeys::new(Surface::Fan);
        let win_l = KeyEvent { key: Key::Char('l'), mods: Mods { win: true, ..Mods::default() }, repeat: false };
        assert_eq!(v.key(win_l, &ts), Action::Unhandled);
        v.key(ch('f'), &ts);
        let ctrl_f = KeyEvent { key: Key::Char('f'), mods: Mods { ctrl: true, ..Mods::default() }, repeat: false };
        assert_eq!(v.key(ctrl_f, &ts), Action::Unhandled);
        assert_eq!(v.mode(), Mode::Hints);
        assert_eq!(v.key(ch('t'), &ts), Action::Consumed);
        assert_eq!(v.key(ch('Z'), &ts), Action::Consumed);
    }

    #[test]
    fn enter_activates_only_a_live_selection() {
        let ts = grid(3, 3);
        let mut v = VimKeys::new(Surface::Overview);
        assert_eq!(v.key(KeyEvent::plain(Key::Enter), &ts), Action::Consumed);
        v.set_selected(Some(2));
        assert_eq!(v.key(KeyEvent::plain(Key::Enter), &ts), Action::Activate(2));
        let rest = vec![ts[0], ts[2]];
        assert_eq!(v.key(KeyEvent::plain(Key::Enter), &rest), Action::Consumed);
        assert_eq!(v.key(ch('f'), &[]), Action::Consumed);
        assert_eq!(v.mode(), Mode::Normal);
    }
}
