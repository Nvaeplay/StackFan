//! Tiling model for real windows: a weighted split tree whose leaves are tab
//! groups. Pure and deterministic, no Win32 calls.
//!
//! Behaviour follows the ideas of Trellis-style docking workspaces, written
//! from scratch for windows that can't be scaled:
//!
//! - Splits hold any number of children with weights that sum to 1. After
//!   every edit the tree is normalized: a split with one child is replaced by
//!   that child, and a split nested in a split along the same axis is merged
//!   into it, keeping every window's share.
//! - Docking at a window's edge takes half of its cell. A removed group's
//!   share goes to its next sibling (the previous one at the end).
//! - Group ids are leaf ids. They are never reused, so a group keeps its id
//!   while it exists.
//! - Placement gives every cell at least its windows' minimum size, or fails
//!   as a whole with `TooSmall`. Odd pixels are rounded so cells and gap
//!   strips tile the area exactly.
//! - Framing (which part of the tree fills the screen) is kept apart from the
//!   tree. `place` ignores it; `place_view` lays the framed node out over the
//!   whole area. A framing follows its windows through edits.
//!
//! Anything that previews an edit clones the layout and runs the same edit,
//! so a preview always matches what the drop commits.

#![allow(dead_code)]

use std::collections::BTreeMap;

use crate::geom::Rect;

/// Seams thinner than this are widened, centred on the gap, for hit testing.
pub const SEAM_HIT: i32 = 8;
/// A pointer this close to the edge of the area docks along the whole layout.
pub const OUTER_BAND: i32 = 24;
/// Fraction of a cell, from each edge, that docks instead of grouping.
pub const EDGE_BAND: f64 = 0.28;
/// Gaps are clamped to `0..=MAX_GAP` pixels.
pub const MAX_GAP: i32 = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    pub fn axis(self) -> Axis {
        match self {
            Side::Left | Side::Right => Axis::Horizontal,
            Side::Top | Side::Bottom => Axis::Vertical,
        }
    }

    fn before(self) -> bool {
        matches!(self, Side::Left | Side::Top)
    }
}

/// `Horizontal` lays children side by side, `Vertical` stacks them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Axis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelError {
    NotFound,
    SameWindow,
    TooSmall,
}

/// Where one window goes. Inactive tabs are not visible and share the
/// active tab's rect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    pub id: isize,
    pub rect: Rect,
    pub visible: bool,
    pub group: u32,
}

/// A draggable boundary between two neighbouring cells. `rect` is the gap
/// strip, widened to at least `SEAM_HIT` pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seam {
    pub id: u32,
    pub axis: Axis,
    pub rect: Rect,
}

/// What dropping a window at a point would do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// Split the target's group and put the window on this side.
    Dock { target: isize, side: Side },
    /// Add the window to the target's group as the active tab.
    Group { target: isize },
    /// Dock along the edge of everything on screen (the framed node, or the
    /// whole layout).
    Outer { side: Side },
}

#[derive(Clone, Debug, PartialEq)]
enum Node {
    Split { axis: Axis, kids: Vec<u32>, weights: Vec<f64> },
    Leaf { ids: Vec<isize>, active: usize },
}

#[derive(Clone, Debug, PartialEq)]
enum Back {
    Overview,
    Frame(Vec<isize>),
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Framing {
    node: Option<u32>,
    /// The windows inside `node`, so the framing can follow them when the
    /// node itself goes away.
    members: Vec<isize>,
    /// Where `toggle_overview` returns to.
    overview_return: Option<Vec<isize>>,
    /// Set by `toggle_focus`: the group it framed and the framing before it.
    session: Option<(u32, Back)>,
}

/// Pixel geometry of every node under the laid-out node.
struct Geometry {
    rects: BTreeMap<u32, Rect>,
    /// (split, boundary index, exact gap strip)
    strips: Vec<(u32, usize, Rect)>,
}

type MinFn<'a> = &'a dyn Fn(isize) -> (i32, i32);

fn unit_min(_: isize) -> (i32, i32) {
    (1, 1)
}

/// One arrangement of windows over one monitor's work area.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    area: Rect,
    nodes: BTreeMap<u32, Node>,
    root: Option<u32>,
    next_id: u32,
    focused: Option<isize>,
    frame: Framing,
}

impl Layout {
    pub fn new(area: Rect, first: isize) -> Layout {
        let mut layout = Layout {
            area,
            nodes: BTreeMap::new(),
            root: None,
            next_id: 1,
            focused: Some(first),
            frame: Framing::default(),
        };
        let leaf = layout.new_leaf(first);
        layout.root = Some(leaf);
        layout
    }

    pub fn area(&self) -> Rect {
        self.area
    }

    pub fn set_area(&mut self, area: Rect) {
        self.area = area;
    }

    pub fn contains(&self, id: isize) -> bool {
        self.leaf_of(id).is_some()
    }

    /// Every window, in tree order (left to right, top to bottom).
    pub fn ids(&self) -> Vec<isize> {
        self.root.map(|r| self.members(r)).unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    pub fn focused(&self) -> Option<isize> {
        self.focused
    }

    /// The group (leaf) holding a window.
    pub fn leaf_of(&self, id: isize) -> Option<u32> {
        self.nodes.iter().find_map(|(&n, node)| match node {
            Node::Leaf { ids, .. } if ids.contains(&id) => Some(n),
            _ => None,
        })
    }

    pub fn group_members(&self, group: u32) -> Vec<isize> {
        match self.nodes.get(&group) {
            Some(Node::Leaf { ids, .. }) => ids.clone(),
            _ => Vec::new(),
        }
    }

    /// The active tab of a group.
    pub fn active_of(&self, group: u32) -> Option<isize> {
        match self.nodes.get(&group) {
            Some(Node::Leaf { ids, active }) => ids.get(*active).copied(),
            _ => None,
        }
    }

    // ------------------------------------------------------------- editing

    /// Split the target's group and put `incoming` on `side`, taking half of
    /// the target's cell. A window already in the layout is moved.
    pub fn dock(&mut self, target: isize, incoming: isize, side: Side) -> Result<(), ModelError> {
        if target == incoming {
            return Err(ModelError::SameWindow);
        }
        if !self.contains(target) {
            return Err(ModelError::NotFound);
        }
        if self.detach(incoming) {
            self.tidy();
        }
        let leaf = self.leaf_of(target).expect("target survives detaching another window");
        let fresh = self.new_leaf(incoming);
        if self.frame.node == Some(leaf) {
            // Docking at the framed group's own edge: keep both on screen.
            let split = self.wrap(leaf, fresh, side, 0.5);
            self.frame.node = Some(split);
        } else {
            self.insert_beside(leaf, fresh, side);
        }
        self.focused = Some(incoming);
        self.tidy();
        Ok(())
    }

    /// Add `incoming` to the target's group as its active tab.
    pub fn group(&mut self, target: isize, incoming: isize) -> Result<(), ModelError> {
        if target == incoming {
            return Err(ModelError::SameWindow);
        }
        let Some(leaf) = self.leaf_of(target) else {
            return Err(ModelError::NotFound);
        };
        if self.leaf_of(incoming) != Some(leaf) {
            if self.detach(incoming) {
                self.tidy();
            }
            let leaf = self.leaf_of(target).expect("target survives detaching another window");
            if let Some(Node::Leaf { ids, .. }) = self.nodes.get_mut(&leaf) {
                ids.push(incoming);
            }
        }
        self.activate(incoming);
        self.tidy();
        Ok(())
    }

    /// Dock along the edge of everything on screen: the framed node, or the
    /// whole layout. On an empty layout this places the first window.
    pub fn dock_outer(&mut self, incoming: isize, side: Side) {
        if self.detach(incoming) {
            self.tidy();
        }
        let fresh = self.new_leaf(incoming);
        self.focused = Some(incoming);
        let Some(root) = self.root else {
            self.root = Some(fresh);
            self.tidy();
            return;
        };
        let shown = self.frame.node.unwrap_or(root);
        let axis = side.axis();
        match self.nodes.get_mut(&shown) {
            Some(Node::Split { axis: a, kids, weights }) if *a == axis => {
                // One more equal column (or row) along the edge.
                let n = kids.len() as f64;
                weights.iter_mut().for_each(|w| *w *= n / (n + 1.0));
                let at = if side.before() { 0 } else { kids.len() };
                kids.insert(at, fresh);
                weights.insert(at, 1.0 / (n + 1.0));
            }
            _ => {
                let split = self.wrap(shown, fresh, side, 0.5);
                if self.frame.node.is_some() {
                    self.frame.node = Some(split);
                }
            }
        }
        self.tidy();
    }

    /// Make a window the active tab of its group and the focused window.
    pub fn activate(&mut self, id: isize) -> bool {
        let Some(leaf) = self.leaf_of(id) else {
            return false;
        };
        if let Some(Node::Leaf { ids, active }) = self.nodes.get_mut(&leaf) {
            *active = ids.iter().position(|&m| m == id).unwrap_or(0);
        }
        self.focused = Some(id);
        true
    }

    /// Take a window out of the layout. An emptied group's share goes to its
    /// next sibling, and the tree collapses around it.
    pub fn remove(&mut self, id: isize) -> bool {
        if !self.detach(id) {
            return false;
        }
        self.tidy();
        true
    }

    /// Remove every window that `alive` rejects. Returns how many went.
    pub fn prune(&mut self, alive: &dyn Fn(isize) -> bool) -> usize {
        let dead: Vec<isize> = self.ids().into_iter().filter(|&id| !alive(id)).collect();
        for &id in &dead {
            self.detach(id);
        }
        self.tidy();
        dead.len()
    }

    /// Exchange two windows' places (and tab positions).
    pub fn swap(&mut self, a: isize, b: isize) -> Result<(), ModelError> {
        if a == b {
            return Err(ModelError::SameWindow);
        }
        let (Some(la), Some(lb)) = (self.leaf_of(a), self.leaf_of(b)) else {
            return Err(ModelError::NotFound);
        };
        for leaf in [la, lb] {
            if let Some(Node::Leaf { ids, .. }) = self.nodes.get_mut(&leaf) {
                for m in ids.iter_mut() {
                    if *m == a {
                        *m = b;
                    } else if *m == b {
                        *m = a;
                    }
                }
            }
        }
        self.tidy();
        Ok(())
    }

    // ------------------------------------------------------------ placement

    /// Every window's rect over the whole area, ignoring framing. Fails as a
    /// whole when any cell can't meet its windows' minimum size.
    pub fn place(&self, min: MinFn, gap: i32) -> Result<Vec<Placed>, ModelError> {
        let Some(root) = self.root else {
            return Ok(Vec::new());
        };
        let geo = self.geometry(root, self.area, min, gap)?;
        Ok(self.placed(root, &geo))
    }

    /// Like `place`, but the framed node fills the area. Windows outside it
    /// are not visible; they keep their unframed rect when it fits, or else
    /// the area.
    pub fn place_view(&self, min: MinFn, gap: i32) -> Result<Vec<Placed>, ModelError> {
        let Some(root) = self.root else {
            return Ok(Vec::new());
        };
        let Some(shown) = self.frame.node else {
            return self.place(min, gap);
        };
        let geo = self.geometry(shown, self.area, min, gap)?;
        let full = self.geometry(root, self.area, min, gap).ok();
        let mut out = Vec::new();
        for leaf in self.leaves(root) {
            let Node::Leaf { ids, active } = &self.nodes[&leaf] else { continue };
            let inside = geo.rects.get(&leaf);
            let rect = inside
                .or_else(|| full.as_ref().and_then(|f| f.rects.get(&leaf)))
                .copied()
                .unwrap_or(self.area);
            for (i, &id) in ids.iter().enumerate() {
                out.push(Placed { id, rect, visible: inside.is_some() && i == *active, group: leaf });
            }
        }
        Ok(out)
    }

    /// Clone, dock and place, leaving this layout untouched.
    pub fn preview_dock(
        &self,
        target: isize,
        incoming: isize,
        side: Side,
        min: MinFn,
        gap: i32,
    ) -> Result<Vec<Placed>, ModelError> {
        let mut next = self.clone();
        next.dock(target, incoming, side)?;
        next.place_view(min, gap)
    }

    /// Run a drop target. `hit` produces these.
    pub fn apply(&mut self, incoming: isize, target: Target) -> Result<(), ModelError> {
        match target {
            Target::Dock { target, side } => self.dock(target, incoming, side),
            Target::Group { target } => self.group(target, incoming),
            Target::Outer { side } => {
                self.dock_outer(incoming, side);
                Ok(())
            }
        }
    }

    /// What dropping `incoming` on `target` would look like on screen.
    pub fn preview(&self, incoming: isize, target: Target, min: MinFn, gap: i32) -> Result<Vec<Placed>, ModelError> {
        let mut next = self.clone();
        next.apply(incoming, target)?;
        next.place_view(min, gap)
    }

    /// The drop target under a screen point, using what is on screen
    /// (`place_view`). Gaps between cells and points outside the area give
    /// `None`; the caller handles seams there.
    pub fn hit(&self, x: i32, y: i32, min: MinFn, gap: i32) -> Option<Target> {
        let a = self.area;
        if x < a.left || x >= a.right || y < a.top || y >= a.bottom {
            return None;
        }
        let band = OUTER_BAND.min(a.width() / 8).min(a.height() / 8).max(1);
        let outer = [
            (Side::Left, x - a.left),
            (Side::Right, a.right - 1 - x),
            (Side::Top, y - a.top),
            (Side::Bottom, a.bottom - 1 - y),
        ];
        let (side, dist) = outer.into_iter().min_by_key(|&(_, d)| d).unwrap();
        if dist < band || self.root.is_none() {
            return Some(Target::Outer { side });
        }
        let geo = self.view_geometry(min, gap)?;
        let (&leaf, r) = geo.rects.iter().find(|&(n, r)| {
            matches!(self.nodes.get(n), Some(Node::Leaf { .. }))
                && x >= r.left
                && x < r.right
                && y >= r.top
                && y < r.bottom
        })?;
        let target = self.active_of(leaf)?;
        let fx = (x - r.left) as f64 / r.width().max(1) as f64;
        let fy = (y - r.top) as f64 / r.height().max(1) as f64;
        let edges = [(Side::Left, fx), (Side::Right, 1.0 - fx), (Side::Top, fy), (Side::Bottom, 1.0 - fy)];
        let (side, d) = edges.into_iter().min_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
        Some(if d <= EDGE_BAND { Target::Dock { target, side } } else { Target::Group { target } })
    }

    // ---------------------------------------------------------------- seams

    /// Seams of what is on screen, with every window at least 1 px.
    pub fn seams(&self, gap: i32) -> Vec<Seam> {
        self.seams_with(&unit_min, gap)
    }

    /// Seams of what is on screen (`place_view`) with real minimums; falls
    /// back to 1 px minimums when those don't fit.
    pub fn seams_with(&self, min: MinFn, gap: i32) -> Vec<Seam> {
        let Some(geo) = self.view_geometry(min, gap).or_else(|| self.view_geometry(&unit_min, gap)) else {
            return Vec::new();
        };
        geo.strips
            .iter()
            .map(|&(split, i, strip)| {
                let Some(Node::Split { axis, .. }) = self.nodes.get(&split) else { unreachable!() };
                Seam { id: seam_id(split, i), axis: *axis, rect: widen(strip, *axis) }
            })
            .collect()
    }

    /// Move a seam so its gap is centred on `pos_px` (x for a `Horizontal`
    /// seam, y for `Vertical`), clamped so both sides keep their minimums.
    /// Returns false for an unknown seam or when nothing moved.
    pub fn drag_seam(&mut self, seam: u32, pos_px: i32, min: MinFn, gap: i32) -> bool {
        let (split, i) = (seam / SEAM_STRIDE, (seam % SEAM_STRIDE) as usize);
        let gap = gap.clamp(0, MAX_GAP);
        let Some(Node::Split { axis, kids, .. }) = self.nodes.get(&split) else {
            return false;
        };
        let (axis, kids) = (*axis, kids.clone());
        if i + 1 >= kids.len() {
            return false;
        }
        let Some(geo) = self.view_geometry(min, gap).or_else(|| self.view_geometry(&unit_min, gap)) else {
            return false;
        };
        let (Some(_), Some(_)) = (geo.rects.get(&split), geo.rects.get(&kids[0])) else {
            return false; // not on screen
        };
        let span = |r: &Rect| match axis {
            Axis::Horizontal => (r.left, r.width()),
            Axis::Vertical => (r.top, r.height()),
        };
        let mut ext: Vec<i32> = kids.iter().map(|k| span(&geo.rects[k]).1).collect();
        let start_i = span(&geo.rects[&kids[i]]).0;
        let min_of = |k: u32| {
            let (w, h) = self.min_size(k, min, gap);
            match axis {
                Axis::Horizontal => w,
                Axis::Vertical => h,
            }
        };
        let (lo, pair) = (min_of(kids[i]), ext[i] + ext[i + 1]);
        let hi = pair - min_of(kids[i + 1]);
        if lo > hi {
            return false;
        }
        let want = (pos_px - gap / 2 - start_i).clamp(lo, hi);
        if want == ext[i] {
            return false;
        }
        ext[i] = want;
        ext[i + 1] = pair - want;
        let total: i32 = ext.iter().sum();
        if let Some(Node::Split { weights, .. }) = self.nodes.get_mut(&split) {
            *weights = ext.iter().map(|&e| e as f64 / total as f64).collect();
        }
        true
    }

    // -------------------------------------------------------------- framing

    /// The framed group or split; `None` shows everything.
    pub fn framed(&self) -> Option<u32> {
        self.frame.node
    }

    /// Frame a group or split. Framing the root shows everything.
    pub fn frame(&mut self, node: u32) -> bool {
        if !self.nodes.contains_key(&node) {
            return false;
        }
        self.frame.session = None;
        self.set_frame(Some(node));
        self.tidy();
        true
    }

    /// Back to the whole layout.
    pub fn unframe(&mut self) {
        self.frame.session = None;
        self.set_frame(None);
        self.tidy();
    }

    /// Frame the child of the framed node under the point, using 1 px
    /// minimums and no gap; `step_in_with` matches the real placement.
    pub fn step_in(&mut self, x: i32, y: i32) -> bool {
        self.step_in_with(x, y, &unit_min, 0)
    }

    /// Frame the child of the framed node that lies under the point.
    pub fn step_in_with(&mut self, x: i32, y: i32, min: MinFn, gap: i32) -> bool {
        let Some(shown) = self.frame.node.or(self.root) else {
            return false;
        };
        let Some(Node::Split { axis, kids, .. }) = self.nodes.get(&shown) else {
            return false;
        };
        let Some(geo) = self.view_geometry(min, gap).or_else(|| self.view_geometry(&unit_min, gap)) else {
            return false;
        };
        let along = |r: &Rect| match axis {
            Axis::Horizontal => (x, r.right),
            Axis::Vertical => (y, r.bottom),
        };
        let pick = kids[..kids.len() - 1]
            .iter()
            .copied()
            .find(|k| {
                let (p, end) = along(&geo.rects[k]);
                p < end + gap / 2
            })
            .unwrap_or(*kids.last().unwrap());
        self.frame.session = None;
        self.set_frame(Some(pick));
        self.tidy();
        true
    }

    /// Frame the parent of the framed node; from a child of the root this
    /// shows everything.
    pub fn step_out(&mut self) -> bool {
        let Some(node) = self.frame.node else {
            return false;
        };
        self.frame.session = None;
        let parent = self.parent_of(node).map(|(p, _)| p);
        self.set_frame(parent);
        self.tidy();
        true
    }

    /// Show everything, or go back to the framing before the overview.
    pub fn toggle_overview(&mut self) {
        self.frame.session = None;
        if self.frame.node.is_some() {
            self.frame.overview_return = Some(self.frame.members.clone());
            self.set_frame(None);
        } else if let Some(members) = self.frame.overview_return.take() {
            let node = self.smallest_holding(&members);
            self.set_frame(node);
        }
        self.tidy();
    }

    /// Frame a window's group and activate it; again on the same window
    /// returns to exactly the framing before. Returns false for an unknown
    /// window.
    pub fn toggle_focus(&mut self, id: isize) -> bool {
        let Some(leaf) = self.leaf_of(id) else {
            return false;
        };
        self.activate(id);
        if self.frame.node == Some(leaf) {
            match self.frame.session.take() {
                Some((l, Back::Frame(members))) if l == leaf => {
                    let node = self.smallest_holding(&members);
                    self.set_frame(node);
                }
                Some((l, Back::Overview)) if l == leaf => self.set_frame(None),
                _ => {
                    let parent = self.parent_of(leaf).map(|(p, _)| p);
                    self.set_frame(parent);
                }
            }
        } else {
            let back = match self.frame.node {
                Some(_) => Back::Frame(self.frame.members.clone()),
                None => Back::Overview,
            };
            self.set_frame(Some(leaf));
            self.frame.session = Some((leaf, back));
        }
        self.tidy();
        true
    }

    // ------------------------------------------------------------ internals

    fn new_leaf(&mut self, id: isize) -> u32 {
        let n = self.next_id;
        self.next_id += 1;
        self.nodes.insert(n, Node::Leaf { ids: vec![id], active: 0 });
        n
    }

    fn parent_of(&self, node: u32) -> Option<(u32, usize)> {
        self.nodes.iter().find_map(|(&p, n)| match n {
            Node::Split { kids, .. } => kids.iter().position(|&k| k == node).map(|i| (p, i)),
            _ => None,
        })
    }

    fn members(&self, node: u32) -> Vec<isize> {
        match &self.nodes[&node] {
            Node::Leaf { ids, .. } => ids.clone(),
            Node::Split { kids, .. } => kids.iter().flat_map(|&k| self.members(k)).collect(),
        }
    }

    fn leaves(&self, node: u32) -> Vec<u32> {
        match &self.nodes[&node] {
            Node::Leaf { .. } => vec![node],
            Node::Split { kids, .. } => kids.iter().flat_map(|&k| self.leaves(k)).collect(),
        }
    }

    /// Take a window out of its group, removing the group when it empties.
    /// The tree is left un-normalized; callers `tidy`.
    fn detach(&mut self, id: isize) -> bool {
        let Some(leaf) = self.leaf_of(id) else {
            return false;
        };
        let Some(Node::Leaf { ids, active }) = self.nodes.get_mut(&leaf) else { unreachable!() };
        let at = ids.iter().position(|&m| m == id).unwrap();
        ids.remove(at);
        if at < *active || (*active >= ids.len() && *active > 0) {
            *active -= 1;
        }
        let heir = if ids.is_empty() {
            self.remove_leaf(leaf)
        } else {
            ids.get(*active).copied()
        };
        if self.focused == Some(id) {
            self.focused = heir;
        }
        true
    }

    /// Remove an empty leaf; its share goes to the next sibling. Returns a
    /// window of the sibling that took the space.
    fn remove_leaf(&mut self, leaf: u32) -> Option<isize> {
        self.nodes.remove(&leaf);
        let Some((p, i)) = self.parent_of(leaf) else {
            self.root = None;
            return None;
        };
        let Some(Node::Split { kids, weights, .. }) = self.nodes.get_mut(&p) else { unreachable!() };
        kids.remove(i);
        let share = weights.remove(i);
        let heir = i.min(kids.len() - 1);
        weights[heir] += share;
        let heir = kids[heir];
        let first = self.leaves(heir)[0];
        self.active_of(first)
    }

    /// Put a new leaf beside a leaf. A parent along the same axis takes it
    /// as a sibling; otherwise the leaf is wrapped in a new split.
    fn insert_beside(&mut self, leaf: u32, fresh: u32, side: Side) {
        if let Some((p, i)) = self.parent_of(leaf)
            && let Some(Node::Split { axis, kids, weights }) = self.nodes.get_mut(&p)
            && *axis == side.axis()
        {
            let half = weights[i] / 2.0;
            weights[i] = half;
            let at = if side.before() { i } else { i + 1 };
            kids.insert(at, fresh);
            weights.insert(at, half);
            return;
        }
        self.wrap(leaf, fresh, side, 0.5);
    }

    /// Replace `node` with a new split holding it and `fresh`, which gets
    /// `share` of the space. Returns the new split.
    fn wrap(&mut self, node: u32, fresh: u32, side: Side, share: f64) -> u32 {
        let split = self.next_id;
        self.next_id += 1;
        let parent = self.parent_of(node);
        let (kids, weights) = if side.before() {
            (vec![fresh, node], vec![share, 1.0 - share])
        } else {
            (vec![node, fresh], vec![1.0 - share, share])
        };
        self.nodes.insert(split, Node::Split { axis: side.axis(), kids, weights });
        match parent {
            Some((p, i)) => {
                if let Some(Node::Split { kids, .. }) = self.nodes.get_mut(&p) {
                    kids[i] = split;
                }
            }
            None => self.root = Some(split),
        }
        split
    }

    /// Normalize the tree, drop unreachable nodes, and let framing and focus
    /// follow their windows.
    fn tidy(&mut self) {
        if let Some(root) = self.root {
            self.root = Some(self.normalize(root));
        }
        let reachable: Vec<u32> = match self.root {
            Some(r) => self.all_nodes(r),
            None => Vec::new(),
        };
        self.nodes.retain(|n, _| reachable.contains(n));
        if let Some(f) = self.focused
            && !self.contains(f)
        {
            self.focused = None;
        }
        if self.focused.is_none() {
            self.focused = self.root.and_then(|r| self.active_of(self.leaves(r)[0]));
        }
        let node = match self.frame.node {
            Some(n) if self.nodes.contains_key(&n) => Some(n),
            Some(_) => {
                let members = self.frame.members.clone();
                self.smallest_holding(&members)
            }
            None => None,
        };
        self.set_frame(node);
        if let Some((leaf, _)) = &self.frame.session
            && !self.nodes.contains_key(leaf)
        {
            self.frame.session = None;
        }
    }

    fn all_nodes(&self, node: u32) -> Vec<u32> {
        let mut out = vec![node];
        if let Node::Split { kids, .. } = &self.nodes[&node] {
            for &k in kids {
                out.extend(self.all_nodes(k));
            }
        }
        out
    }

    /// Collapse single-child splits, merge same-axis nesting (except into a
    /// framed split, which would widen the framing) and renormalize weights.
    /// Returns the node that now stands in for `node`.
    fn normalize(&mut self, node: u32) -> u32 {
        let Some(Node::Split { axis, kids, weights }) = self.nodes.get(&node).cloned() else {
            return node;
        };
        let mut new_kids = Vec::new();
        let mut new_weights = Vec::new();
        for (k, w) in kids.into_iter().zip(weights) {
            let w = if w.is_finite() && w > 0.0 { w } else { 1e-3 };
            let k = self.normalize(k);
            match self.nodes.get(&k) {
                Some(Node::Split { axis: a, kids: gk, weights: gw })
                    if *a == axis && self.frame.node != Some(k) =>
                {
                    let total: f64 = gw.iter().sum();
                    new_kids.extend(gk.iter().copied());
                    new_weights.extend(gw.iter().map(|g| w * g / total));
                    self.nodes.remove(&k);
                }
                _ => {
                    new_kids.push(k);
                    new_weights.push(w);
                }
            }
        }
        if new_kids.len() == 1 {
            self.nodes.remove(&node);
            return new_kids[0];
        }
        let total: f64 = new_weights.iter().sum();
        new_weights.iter_mut().for_each(|w| *w /= total);
        self.nodes.insert(node, Node::Split { axis, kids: new_kids, weights: new_weights });
        node
    }

    fn set_frame(&mut self, node: Option<u32>) {
        let node = node.filter(|&n| Some(n) != self.root && self.nodes.contains_key(&n));
        self.frame.node = node;
        self.frame.members = node.map(|n| self.members(n)).unwrap_or_default();
    }

    /// The smallest node holding every surviving window of `ids`; `None`
    /// when none survive or only the root holds them.
    fn smallest_holding(&self, ids: &[isize]) -> Option<u32> {
        let root = self.root?;
        let paths: Vec<Vec<u32>> =
            ids.iter().filter_map(|&id| self.leaf_of(id)).map(|leaf| self.path_to(root, leaf)).collect();
        let first = paths.first()?;
        let mut common = root;
        for (depth, &n) in first.iter().enumerate() {
            if paths.iter().all(|p| p.get(depth) == Some(&n)) {
                common = n;
            } else {
                break;
            }
        }
        (common != root).then_some(common)
    }

    fn path_to(&self, from: u32, to: u32) -> Vec<u32> {
        let mut path = vec![to];
        let mut at = to;
        while at != from {
            match self.parent_of(at) {
                Some((p, _)) => {
                    path.push(p);
                    at = p;
                }
                None => break,
            }
        }
        path.reverse();
        path
    }

    /// Smallest (width, height) a node can take.
    fn min_size(&self, node: u32, min: MinFn, gap: i32) -> (i32, i32) {
        match &self.nodes[&node] {
            Node::Leaf { ids, .. } => ids.iter().fold((1, 1), |(w, h), &id| {
                let (mw, mh) = min(id);
                (w.max(mw), h.max(mh))
            }),
            Node::Split { axis, kids, .. } => {
                let sizes: Vec<(i32, i32)> = kids.iter().map(|&k| self.min_size(k, min, gap)).collect();
                let gaps = gap * (kids.len() as i32 - 1);
                match axis {
                    Axis::Horizontal => (
                        sizes.iter().map(|s| s.0).sum::<i32>() + gaps,
                        sizes.iter().map(|s| s.1).max().unwrap_or(1),
                    ),
                    Axis::Vertical => (
                        sizes.iter().map(|s| s.0).max().unwrap_or(1),
                        sizes.iter().map(|s| s.1).sum::<i32>() + gaps,
                    ),
                }
            }
        }
    }

    fn view_geometry(&self, min: MinFn, gap: i32) -> Option<Geometry> {
        let shown = self.frame.node.or(self.root)?;
        self.geometry(shown, self.area, min, gap).ok()
    }

    fn geometry(&self, node: u32, area: Rect, min: MinFn, gap: i32) -> Result<Geometry, ModelError> {
        let mut geo = Geometry { rects: BTreeMap::new(), strips: Vec::new() };
        self.lay(node, area, min, gap.clamp(0, MAX_GAP), &mut geo)?;
        Ok(geo)
    }

    fn lay(&self, node: u32, r: Rect, min: MinFn, gap: i32, geo: &mut Geometry) -> Result<(), ModelError> {
        let (mw, mh) = self.min_size(node, min, gap);
        if r.width() < mw || r.height() < mh {
            return Err(ModelError::TooSmall);
        }
        geo.rects.insert(node, r);
        let Node::Split { axis, kids, weights } = &self.nodes[&node] else {
            return Ok(());
        };
        let (start, len) = match axis {
            Axis::Horizontal => (r.left, r.width()),
            Axis::Vertical => (r.top, r.height()),
        };
        let n = kids.len();
        let avail = len - gap * (n as i32 - 1);
        let mins: Vec<i32> = kids
            .iter()
            .map(|&k| {
                let (w, h) = self.min_size(k, min, gap);
                if *axis == Axis::Horizontal { w } else { h }
            })
            .collect();
        let bounds = boundaries(avail, weights, &mins);
        for (i, &k) in kids.iter().enumerate() {
            let a = start + bounds[i] + gap * i as i32;
            let b = start + bounds[i + 1] + gap * i as i32;
            let child = match axis {
                Axis::Horizontal => Rect { left: a, right: b, ..r },
                Axis::Vertical => Rect { top: a, bottom: b, ..r },
            };
            if i + 1 < n {
                let strip = match axis {
                    Axis::Horizontal => Rect { left: b, right: b + gap, ..r },
                    Axis::Vertical => Rect { top: b, bottom: b + gap, ..r },
                };
                geo.strips.push((node, i, strip));
            }
            self.lay(k, child, min, gap, geo)?;
        }
        Ok(())
    }

    fn placed(&self, root: u32, geo: &Geometry) -> Vec<Placed> {
        let mut out = Vec::new();
        for leaf in self.leaves(root) {
            let Node::Leaf { ids, active } = &self.nodes[&leaf] else { continue };
            let rect = geo.rects[&leaf];
            for (i, &id) in ids.iter().enumerate() {
                out.push(Placed { id, rect, visible: i == *active, group: leaf });
            }
        }
        out
    }
}

const SEAM_STRIDE: u32 = 4096;

fn seam_id(split: u32, boundary: usize) -> u32 {
    split * SEAM_STRIDE + boundary as u32
}

fn widen(strip: Rect, axis: Axis) -> Rect {
    match axis {
        Axis::Horizontal if strip.width() < SEAM_HIT => {
            let left = strip.left - (SEAM_HIT - strip.width()) / 2;
            Rect { left, right: left + SEAM_HIT, ..strip }
        }
        Axis::Vertical if strip.height() < SEAM_HIT => {
            let top = strip.top - (SEAM_HIT - strip.height()) / 2;
            Rect { top, bottom: top + SEAM_HIT, ..strip }
        }
        _ => strip,
    }
}

/// Share `total` by weight, raising any extent below its minimum and taking
/// the difference from the rest in proportion to their weights. The minimums
/// must fit.
fn distribute(total: f64, weights: &[f64], mins: &[f64]) -> Vec<f64> {
    let n = weights.len();
    let mut fixed = vec![false; n];
    loop {
        let left = total - (0..n).filter(|&i| fixed[i]).map(|i| mins[i]).sum::<f64>();
        let weight: f64 = (0..n).filter(|&i| !fixed[i]).map(|i| weights[i]).sum();
        let free = fixed.iter().filter(|f| !**f).count().max(1) as f64;
        let ext: Vec<f64> = (0..n)
            .map(|i| match fixed[i] {
                true => mins[i],
                false if weight > 0.0 => left * weights[i] / weight,
                false => left / free,
            })
            .collect();
        let mut more = false;
        for i in 0..n {
            if !fixed[i] && ext[i] < mins[i] - 1e-9 {
                fixed[i] = true;
                more = true;
            }
        }
        if !more {
            return ext;
        }
    }
}

/// Integer cell boundaries `0 = b0 <= .. <= bn = avail` for weighted cells,
/// each at least its minimum. Rounding the running total keeps odd pixels
/// from opening gaps or overlaps.
fn boundaries(avail: i32, weights: &[f64], mins: &[i32]) -> Vec<i32> {
    let n = weights.len();
    let mins_f: Vec<f64> = mins.iter().map(|&m| m as f64).collect();
    let ext = distribute(avail as f64, weights, &mins_f);
    let mut b = vec![0; n + 1];
    let mut cum = 0.0;
    for i in 0..n {
        cum += ext[i];
        b[i + 1] = cum.round() as i32;
    }
    b[n] = avail;
    // Guard against float drift: forward for minimums, backward for the end.
    for i in 1..n {
        b[i] = b[i].max(b[i - 1] + mins[i - 1]);
    }
    for i in (1..n).rev() {
        b[i] = b[i].min(b[i + 1] - mins[i]);
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: isize = 0xA;
    const B: isize = 0xB;
    const C: isize = 0xC;
    const D: isize = 0xD;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect { left, top, right, bottom }
    }

    fn area() -> Rect {
        rect(0, 0, 1000, 800)
    }

    fn rect_of(p: &[Placed], id: isize) -> Rect {
        p.iter().find(|x| x.id == id).unwrap().rect
    }

    fn unit(_: isize) -> (i32, i32) {
        (1, 1)
    }

    /// Structural invariants that must hold after every edit.
    fn check(l: &Layout) {
        let Some(root) = l.root else {
            assert!(l.nodes.is_empty());
            assert_eq!(l.frame.node, None);
            return;
        };
        let reachable = l.all_nodes(root);
        assert_eq!(reachable.len(), l.nodes.len(), "unreachable nodes kept");
        let mut seen = Vec::new();
        for n in reachable {
            match &l.nodes[&n] {
                Node::Leaf { ids, active } => {
                    assert!(!ids.is_empty(), "empty group");
                    assert!(*active < ids.len());
                    seen.extend(ids.iter().copied());
                }
                Node::Split { axis, kids, weights } => {
                    assert!(kids.len() >= 2, "single-child split");
                    assert_eq!(kids.len(), weights.len());
                    assert!(weights.iter().all(|w| w.is_finite() && *w > 0.0));
                    assert!((weights.iter().sum::<f64>() - 1.0).abs() < 1e-9);
                    for k in kids {
                        if let Node::Split { axis: a, .. } = &l.nodes[k] {
                            assert!(a != axis || l.frame.node == Some(*k), "same-axis nesting");
                        }
                    }
                }
            }
        }
        let mut sorted = seen.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), seen.len(), "window in two places");
        if let Some(f) = l.focused {
            assert!(l.contains(f));
        }
        if let Some(n) = l.frame.node {
            assert!(l.nodes.contains_key(&n) && Some(n) != l.root);
            assert_eq!(l.frame.members, l.members(n));
        }
    }

    /// Every pixel of the area is covered by exactly one visible cell or one
    /// gap strip, and visible cells don't overlap.
    fn check_tiles(l: &Layout, placed: &[Placed], gap: i32) {
        let a = l.area;
        let (w, h) = (a.width() as usize, a.height() as usize);
        let mut cover = vec![0u8; w * h];
        let mut paint = |r: Rect| {
            for y in r.top..r.bottom {
                for x in r.left..r.right {
                    assert!(x >= a.left && x < a.right && y >= a.top && y < a.bottom, "outside area");
                    cover[(y - a.top) as usize * w + (x - a.left) as usize] += 1;
                }
            }
        };
        for p in placed.iter().filter(|p| p.visible) {
            paint(p.rect);
        }
        let Some(shown) = l.frame.node.or(l.root) else {
            assert!(placed.is_empty());
            return;
        };
        for (_, _, strip) in l.geometry(shown, a, &unit, gap).unwrap().strips {
            paint(strip);
        }
        assert!(cover.iter().all(|&c| c == 1), "gap or overlap in tiling");
    }

    #[test]
    fn recursive_docking_nests_splits() {
        let mut l = Layout::new(area(), A);
        l.dock(A, B, Side::Right).unwrap();
        l.dock(B, C, Side::Bottom).unwrap();
        l.dock(C, D, Side::Left).unwrap();
        check(&l);
        let p = l.place(&unit, 0).unwrap();
        assert_eq!(rect_of(&p, A), rect(0, 0, 500, 800));
        assert_eq!(rect_of(&p, B), rect(500, 0, 1000, 400));
        assert_eq!(rect_of(&p, D), rect(500, 400, 750, 800));
        assert_eq!(rect_of(&p, C), rect(750, 400, 1000, 800));
        assert_eq!(l.ids(), vec![A, B, D, C]);
        assert_eq!(l.focused(), Some(D));
    }

    #[test]
    fn docking_along_the_same_axis_flattens() {
        let mut l = Layout::new(area(), A);
        l.dock(A, B, Side::Right).unwrap();
        l.dock(B, C, Side::Right).unwrap();
        check(&l);
        let Node::Split { kids, .. } = &l.nodes[&l.root.unwrap()] else { panic!() };
        assert_eq!(kids.len(), 3);
        let p = l.place(&unit, 0).unwrap();
        assert_eq!(rect_of(&p, A).width(), 500);
        assert_eq!(rect_of(&p, B).width(), 250);
        assert_eq!(rect_of(&p, C).width(), 250);
    }

    #[test]
    fn removal_gives_share_to_next_sibling_then_collapses() {
        let mut l = Layout::new(area(), A);
        l.dock(A, B, Side::Right).unwrap();
        l.dock(B, C, Side::Right).unwrap(); // A 500, B 250, C 250
        assert!(l.remove(A));
        let p = l.place(&unit, 0).unwrap();
        assert_eq!(rect_of(&p, B).width(), 750, "next sibling takes the share");
        assert!(l.remove(C));
        check(&l);
        assert!(matches!(l.nodes[&l.root.unwrap()], Node::Leaf { .. }));
        assert_eq!(l.place(&unit, 0).unwrap()[0].rect, area());
        assert!(!l.remove(C));
        assert!(l.remove(B));
        assert!(l.is_empty());
        assert_eq!(l.place(&unit, 0).unwrap(), vec![]);
        check(&l);
    }

    #[test]
    fn collapse_merges_into_grandparent_axis() {
        // A | (B / C) | D  ->  remove C  ->  A | B | D, one flat split.
        let mut l = Layout::new(area(), A);
        l.dock(A, D, Side::Right).unwrap();
        l.dock(A, B, Side::Right).unwrap();
        l.dock(B, C, Side::Bottom).unwrap();
        l.remove(C);
        check(&l);
        let Node::Split { kids, .. } = &l.nodes[&l.root.unwrap()] else { panic!() };
        assert_eq!(kids.len(), 3);
        assert_eq!(l.ids(), vec![A, B, D]);
    }

    #[test]
    fn groups_keep_one_visible_tab() {
        let mut l = Layout::new(area(), A);
        l.dock(A, B, Side::Right).unwrap();
        l.group(B, C).unwrap();
        check(&l);
        let p = l.place(&unit, 0).unwrap();
        let g = l.leaf_of(B).unwrap();
        assert_eq!(l.leaf_of(C), Some(g));
        assert_eq!(l.group_members(g), vec![B, C]);
        assert!(p.iter().find(|x| x.id == C).unwrap().visible);
        assert!(!p.iter().find(|x| x.id == B).unwrap().visible);
        assert_eq!(rect_of(&p, B), rect_of(&p, C));
        assert!(l.activate(B));
        assert_eq!(l.active_of(g), Some(B));
        // Closing the active tab shows its neighbour; the group keeps its id.
        l.remove(B);
        assert_eq!(l.active_of(g), Some(C));
        assert_eq!(l.focused(), Some(C));
        check(&l);
    }

    #[test]
    fn moving_never_duplicates_and_rejects_self() {
        let mut l = Layout::new(area(), A);
        l.dock(A, B, Side::Right).unwrap();
        assert_eq!(l.dock(A, A, Side::Left), Err(ModelError::SameWindow));
        assert_eq!(l.group(B, B), Err(ModelError::SameWindow));
        assert_eq!(l.dock(C, A, Side::Left), Err(ModelError::NotFound));
        assert_eq!(l.group(C, A), Err(ModelError::NotFound));
        l.dock(A, B, Side::Left).unwrap(); // move B to A's left
        check(&l);
        assert_eq!(l.ids(), vec![B, A]);
        // Pull a tab out of its group to that group's edge.
        l.group(A, C).unwrap();
        l.dock(A, C, Side::Bottom).unwrap();
        check(&l);
        assert_eq!(l.ids(), vec![B, A, C]);
        assert_ne!(l.leaf_of(A), l.leaf_of(C));
        // Docking the only window to the outside leaves it alone.
        let mut one = Layout::new(area(), A);
        one.dock_outer(A, Side::Left);
        check(&one);
        assert_eq!(one.ids(), vec![A]);
    }

    #[test]
    fn group_ids_are_stable_and_never_reused() {
        let mut l = Layout::new(area(), A);
        let ga = l.leaf_of(A).unwrap();
        l.dock(A, B, Side::Right).unwrap();
        let gb = l.leaf_of(B).unwrap();
        l.dock(B, C, Side::Bottom).unwrap();
        l.remove(C);
        assert_eq!(l.leaf_of(A), Some(ga));
        assert_eq!(l.leaf_of(B), Some(gb));
        l.remove(B);
        l.dock(A, B, Side::Right).unwrap();
        assert_ne!(l.leaf_of(B), Some(gb));
    }

    #[test]
    fn minimums_reject_whole_placement() {
        let mut l = Layout::new(rect(0, 0, 900, 600), A);
        l.dock(A, B, Side::Right).unwrap();
        l.dock(B, C, Side::Right).unwrap();
        let min = |_: isize| (300, 200);
        assert!(l.place(&min, 0).is_ok());
        assert_eq!(l.place(&min, 1), Err(ModelError::TooSmall));
        // Weights 1/2, 1/4, 1/4 are clamped so every cell meets its minimum.
        let p = l.place(&min, 0).unwrap();
        assert!(p.iter().all(|x| x.rect.width() >= 300));
        let big = |id: isize| if id == C { (100, 700) } else { (1, 1) };
        assert_eq!(l.place(&big, 0), Err(ModelError::TooSmall));
        assert_eq!(l.preview_dock(A, D, Side::Right, &min, 0), Err(ModelError::TooSmall));
        // Tabs: a group's minimum is its largest member's.
        let mut t = Layout::new(rect(0, 0, 400, 400), A);
        t.dock(A, B, Side::Right).unwrap();
        t.group(B, C).unwrap();
        let tall = |id: isize| if id == C { (250, 10) } else { (100, 10) };
        let p = t.place(&tall, 0).unwrap();
        assert_eq!(rect_of(&p, B).width(), 250);
        assert_eq!(rect_of(&p, A).width(), 150);
        // A degenerate area fits nothing.
        t.set_area(rect(10, 10, 10, 400));
        assert_eq!(t.place(&unit, 0), Err(ModelError::TooSmall));
    }

    #[test]
    fn seams_drag_within_minimums() {
        let mut l = Layout::new(rect(0, 0, 1000, 500), A);
        l.dock(A, B, Side::Right).unwrap();
        l.dock(B, C, Side::Bottom).unwrap();
        let seams = l.seams(10);
        assert_eq!(seams.len(), 2);
        let v = *seams.iter().find(|s| s.axis == Axis::Horizontal).unwrap();
        assert_eq!(v.rect, rect(495, 0, 505, 500));
        let min = |_: isize| (200, 100);
        assert!(l.drag_seam(v.id, 700, &min, 10));
        let p = l.place(&min, 10).unwrap();
        assert_eq!(rect_of(&p, A), rect(0, 0, 695, 500));
        assert_eq!(rect_of(&p, B).left, 705);
        assert_eq!(l.seams(10)[0].id, v.id, "seam id stable while shape holds");
        // Past the right neighbour's minimum: clamped.
        l.drag_seam(v.id, 990, &min, 10);
        let p = l.place(&min, 10).unwrap();
        assert_eq!(rect_of(&p, B).width(), 200);
        assert!(!l.drag_seam(v.id, 990, &min, 10), "nothing moved");
        l.drag_seam(v.id, -50, &min, 10);
        assert_eq!(rect_of(&l.place(&min, 10).unwrap(), A).width(), 200);
        assert!(!l.drag_seam(999_999, 10, &min, 10));
        // A zero gap still gives a grabbable seam.
        let s = l.seams(0);
        assert!(s.iter().all(|s| s.rect.width() >= SEAM_HIT || s.rect.height() >= SEAM_HIT));
        check(&l);
    }

    #[test]
    fn odd_pixels_tile_exactly_on_negative_monitors() {
        let mut l = Layout::new(rect(-1921, -37, -1921 + 1001, -37 + 777), A);
        l.dock(A, B, Side::Right).unwrap();
        l.dock(B, C, Side::Right).unwrap();
        l.dock(C, D, Side::Bottom).unwrap();
        l.group(A, 0xE).unwrap();
        for gap in [0, 1, 7] {
            let p = l.place(&unit, gap).unwrap();
            check_tiles(&l, &p, gap);
        }
    }

    #[test]
    fn dpi_scaled_minimums_and_gaps() {
        // 150% on a 2560x1440 monitor with a 48 px taskbar.
        let scale = |px: i32| px * 144 / 96;
        let mut l = Layout::new(rect(0, 0, 2560, 1392), A);
        l.dock(A, B, Side::Right).unwrap();
        l.dock(B, C, Side::Bottom).unwrap();
        l.dock(C, D, Side::Right).unwrap();
        let min = move |_: isize| (scale(400), scale(300));
        let gap = scale(8);
        let p = l.place(&min, gap).unwrap();
        check_tiles(&l, &p, gap);
        assert!(p.iter().all(|x| x.rect.width() >= 600 && x.rect.height() >= 450));
        l.dock(D, 0xE, Side::Right).unwrap(); // 600 + 3 x 600 + gaps still fits 2560
        assert!(l.place(&min, gap).is_ok());
        l.dock(0xE, 0xF, Side::Right).unwrap();
        assert_eq!(l.place(&min, gap), Err(ModelError::TooSmall));
        // Portrait monitor at 125%.
        let mut v = Layout::new(rect(0, 0, 1080, 1872), A);
        v.dock(A, B, Side::Bottom).unwrap();
        v.dock(B, C, Side::Bottom).unwrap();
        let p = v.place(&|_| (500, 500), 10).unwrap();
        assert!(p.iter().all(|x| x.rect.height() >= 500));
    }

    #[test]
    fn previews_match_commits() {
        let mut l = Layout::new(area(), A);
        l.dock(A, B, Side::Right).unwrap();
        l.group(B, C).unwrap();
        let targets = [
            Target::Dock { target: A, side: Side::Top },
            Target::Dock { target: B, side: Side::Left },
            Target::Group { target: A },
            Target::Outer { side: Side::Bottom },
        ];
        for incoming in [C, D] {
            for t in targets {
                let before = l.clone();
                let preview = l.preview(incoming, t, &unit, 4).unwrap();
                assert_eq!(l, before, "preview mutated the layout");
                let mut c = l.clone();
                c.apply(incoming, t).unwrap();
                check(&c);
                assert_eq!(preview, c.place_view(&unit, 4).unwrap());
            }
        }
        assert_eq!(
            l.preview_dock(A, D, Side::Left, &unit, 0).unwrap(),
            {
                let mut c = l.clone();
                c.dock(A, D, Side::Left).unwrap();
                c.place(&unit, 0).unwrap()
            }
        );
    }

    #[test]
    fn hit_maps_pointer_to_targets() {
        let mut l = Layout::new(area(), A);
        l.dock(A, B, Side::Right).unwrap();
        assert_eq!(l.hit(250, 400, &unit, 0), Some(Target::Group { target: A }));
        assert_eq!(l.hit(480, 400, &unit, 0), Some(Target::Dock { target: A, side: Side::Right }));
        assert_eq!(l.hit(750, 100, &unit, 0), Some(Target::Dock { target: B, side: Side::Top }));
        assert_eq!(l.hit(3, 400, &unit, 0), Some(Target::Outer { side: Side::Left }));
        assert_eq!(l.hit(500, 799, &unit, 0), Some(Target::Outer { side: Side::Bottom }));
        assert_eq!(l.hit(500, 400, &unit, 10), None, "inside the gap");
        assert_eq!(l.hit(-1, 400, &unit, 0), None);
        // Outer docking spans the whole layout.
        l.apply(C, Target::Outer { side: Side::Bottom }).unwrap();
        let p = l.place(&unit, 0).unwrap();
        assert_eq!(rect_of(&p, C), rect(0, 400, 1000, 800));
        l.apply(D, Target::Outer { side: Side::Bottom }).unwrap();
        let p = l.place(&unit, 0).unwrap();
        assert_eq!(rect_of(&p, D).width(), 1000);
        assert!((rect_of(&p, D).height() - 267).abs() <= 1, "equal rows");
        check(&l);
        let mut empty = Layout::new(area(), A);
        empty.remove(A);
        let t = empty.hit(500, 400, &unit, 0).unwrap();
        empty.apply(B, t).unwrap();
        assert_eq!(empty.place(&unit, 0).unwrap()[0].rect, area());
    }

    fn grid() -> Layout {
        // (A / B) | (C / D)
        let mut l = Layout::new(area(), A);
        l.dock(A, C, Side::Right).unwrap();
        l.dock(A, B, Side::Bottom).unwrap();
        l.dock(C, D, Side::Bottom).unwrap();
        l
    }

    #[test]
    fn framing_steps_in_out_and_overview() {
        let mut l = grid();
        assert_eq!(l.framed(), None);
        assert!(l.step_in(800, 700)); // right column
        let right = l.framed().unwrap();
        assert_eq!(l.frame.members, vec![C, D]);
        let p = l.place_view(&unit, 0).unwrap();
        assert_eq!(rect_of(&p, C), rect(0, 0, 1000, 400));
        assert!(!p.iter().find(|x| x.id == A).unwrap().visible);
        assert!(l.step_in(10, 700)); // now within the column: D
        assert_eq!(l.framed(), l.leaf_of(D));
        assert!(!l.step_in(10, 10), "a group has no children");
        l.step_out();
        assert_eq!(l.framed(), Some(right));
        l.toggle_overview();
        assert_eq!(l.framed(), None);
        assert_eq!(l.place_view(&unit, 0).unwrap(), l.place(&unit, 0).unwrap());
        l.toggle_overview();
        assert_eq!(l.framed(), Some(right));
        l.step_out();
        assert_eq!(l.framed(), None, "child of the root steps out to everything");
        assert!(!l.step_out());
        check(&l);
    }

    #[test]
    fn focus_returns_to_exact_prior_framing() {
        let mut l = grid();
        l.step_in(800, 100);
        let column = l.framed();
        assert!(l.toggle_focus(D));
        assert_eq!(l.framed(), l.leaf_of(D));
        assert_eq!(l.focused(), Some(D));
        l.toggle_focus(D);
        assert_eq!(l.framed(), column);
        // From the overview, focus and back.
        l.toggle_overview();
        l.toggle_focus(A);
        assert_eq!(l.framed(), l.leaf_of(A));
        l.toggle_focus(A);
        assert_eq!(l.framed(), None);
        assert!(!l.toggle_focus(0x99));
    }

    #[test]
    fn edits_while_framed_keep_framing_on_its_windows() {
        let mut l = grid();
        l.toggle_focus(C);
        let leaf_c = l.leaf_of(C).unwrap();
        // Docking at the framed group's edge keeps both on screen, even
        // though the parent runs along the same axis.
        l.dock(C, 0xE, Side::Bottom).unwrap();
        check(&l);
        let p = l.place_view(&unit, 0).unwrap();
        let shown: Vec<isize> = p.iter().filter(|x| x.visible).map(|x| x.id).collect();
        assert_eq!(shown, vec![C, 0xE]);
        check_tiles(&l, &p, 0);
        // Grouping into a framed group keeps the framing.
        l.toggle_focus(C);
        l.toggle_focus(C);
        l.step_in(500, 100);
        assert_eq!(l.framed(), Some(leaf_c));
        l.group(C, B).unwrap();
        assert_eq!(l.framed(), Some(leaf_c));
        // Leaving the framing lets the extra split merge back.
        l.toggle_overview();
        check(&l);
        // Removing framed windows: the framing follows the survivors.
        let mut l = grid();
        l.step_in(800, 100);
        l.remove(C);
        assert_eq!(l.framed(), l.leaf_of(D));
        l.remove(D);
        assert_eq!(l.framed(), None);
        check(&l);
        // Outer docking while framed docks along the framed node.
        let mut l = grid();
        l.step_in(800, 100);
        l.dock_outer(0xE, Side::Right);
        check(&l);
        let p = l.place_view(&unit, 0).unwrap();
        let shown: Vec<isize> = p.iter().filter(|x| x.visible).map(|x| x.id).collect();
        assert_eq!(shown, vec![C, D, 0xE]);
        assert!(!p.iter().find(|x| x.id == A).unwrap().visible);
        check_tiles(&l, &p, 0);
    }

    #[test]
    fn prune_and_swap() {
        let mut l = grid();
        l.swap(A, D).unwrap();
        assert_eq!(l.ids(), vec![D, B, C, A]);
        assert_eq!(l.swap(A, A), Err(ModelError::SameWindow));
        assert_eq!(l.swap(A, 0x99), Err(ModelError::NotFound));
        assert_eq!(l.prune(&|id| id == B || id == C), 2);
        check(&l);
        assert_eq!(l.ids(), vec![B, C]);
    }

    /// Small deterministic generator so property runs repeat exactly.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
        fn side(&mut self) -> Side {
            [Side::Left, Side::Right, Side::Top, Side::Bottom][self.below(4)]
        }
    }

    #[test]
    fn random_edits_keep_every_window_and_a_clean_tiling() {
        for seed in 1..=300u64 {
            let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let w = 40 + r.below(300) as i32;
            let h = 40 + r.below(220) as i32;
            let area = rect(r.below(50) as i32 - 25, r.below(50) as i32 - 25, 0, 0);
            let area = Rect { right: area.left + w, bottom: area.top + h, ..area };
            let mut l = Layout::new(area, 1);
            let mut expect: Vec<isize> = vec![1];
            let mut next: isize = 2;
            for _ in 0..60 {
                let pick = |r: &mut Rng, e: &Vec<isize>| e[r.below(e.len())];
                let before = l.clone();
                match r.below(13) {
                    0..=2 if !expect.is_empty() => {
                        let t = pick(&mut r, &expect);
                        let side = r.side();
                        l.dock(t, next, side).unwrap();
                        expect.push(next);
                        next += 1;
                    }
                    3 if !expect.is_empty() => {
                        let t = pick(&mut r, &expect);
                        l.group(t, next).unwrap();
                        expect.push(next);
                        next += 1;
                    }
                    4 if expect.len() > 1 => {
                        let (a, b) = (pick(&mut r, &expect), pick(&mut r, &expect));
                        let side = r.side();
                        let res = l.dock(a, b, side);
                        assert_eq!(res.is_err(), a == b);
                    }
                    5 if expect.len() > 1 => {
                        let (a, b) = (pick(&mut r, &expect), pick(&mut r, &expect));
                        let _ = l.group(a, b);
                    }
                    6 if !expect.is_empty() => {
                        let a = pick(&mut r, &expect);
                        assert!(l.remove(a));
                        expect.retain(|&x| x != a);
                    }
                    7 => {
                        let x = area.left + r.below(w as usize) as i32;
                        let y = area.top + r.below(h as usize) as i32;
                        if let Some(t) = l.hit(x, y, &unit, 2) {
                            let incoming = if r.below(2) == 0 || expect.is_empty() {
                                expect.push(next);
                                next += 1;
                                next - 1
                            } else {
                                pick(&mut r, &expect)
                            };
                            let preview = l.preview(incoming, t, &unit, 2);
                            let res = l.apply(incoming, t);
                            match res {
                                Ok(()) => assert_eq!(preview, l.place_view(&unit, 2)),
                                Err(e) => {
                                    assert_eq!(preview, Err(e));
                                    assert_eq!(l, before);
                                }
                            }
                        }
                    }
                    8 => {
                        let seams = l.seams(2);
                        if !seams.is_empty() {
                            let s = seams[r.below(seams.len())];
                            let pos = area.left + r.below(w as usize + 40) as i32 - 20;
                            l.drag_seam(s.id, pos, &unit, 2);
                        }
                    }
                    9 => {
                        let x = area.left + r.below(w as usize) as i32;
                        let y = area.top + r.below(h as usize) as i32;
                        l.step_in_with(x, y, &unit, 2);
                    }
                    10 => {
                        if r.below(2) == 0 {
                            l.step_out();
                        } else {
                            l.toggle_overview();
                        }
                    }
                    11 if !expect.is_empty() => {
                        let a = pick(&mut r, &expect);
                        l.toggle_focus(a);
                    }
                    12 if expect.len() > 1 => {
                        let (a, b) = (pick(&mut r, &expect), pick(&mut r, &expect));
                        let _ = l.swap(a, b);
                    }
                    _ => {}
                }
                check(&l);
                let mut have = l.ids();
                have.sort();
                let mut want = expect.clone();
                want.sort();
                assert_eq!(have, want, "seed {seed}: windows lost or invented");
                for view in [false, true] {
                    let placed = if view { l.place_view(&unit, 2) } else { l.place(&unit, 2) };
                    match placed {
                        Ok(p) => {
                            let mut ids: Vec<isize> = p.iter().map(|x| x.id).collect();
                            ids.sort();
                            assert_eq!(ids, want, "seed {seed}: placement lost a window");
                            if !view || l.frame.node.is_none() {
                                for g in p.iter().map(|x| x.group).collect::<std::collections::BTreeSet<_>>() {
                                    let shown = p.iter().filter(|x| x.group == g && x.visible).count();
                                    assert_eq!(shown, 1, "seed {seed}: group without one visible tab");
                                }
                            }
                            if view {
                                check_tiles(&l, &p, 2);
                            }
                        }
                        Err(e) => assert_eq!(e, ModelError::TooSmall),
                    }
                }
            }
        }
    }
}
