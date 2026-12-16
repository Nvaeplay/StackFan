//! Recursive workspace model for docked Explorer windows. Pure data and math, no Win32 calls.
//!
//! The workspace is a tree. Leaves are windows, named by caller-chosen `LeafId`s that never change
//! while the leaf lives. Inner nodes split their rectangle side by side or top to bottom, giving
//! each child a share proportional to its weight. Splitting a leaf halves its share and keeps
//! every other window where it was.
//!
//! The tree also tracks a focused leaf and a view: the subtree currently shown across the whole
//! work area. Step in narrows the view one level toward the focused leaf, step out widens it one
//! level, root shows everything, and frame shows the focused leaf alone. The view always
//! contains the focused leaf.
//!
//! Layout is deterministic: integer math only, children tile their parent exactly, leftover odd
//! pixels go to the later children, and a child too small for its windows' minimum size takes
//! space from its siblings when they can spare it.

// Not every helper is wired into the launcher yet.
#![allow(dead_code)]

use crate::geom::Rect;

/// Stable name of one leaf (window slot). The caller chooses it and maps it to a window.
pub type LeafId = u32;

/// Minimum usable (width, height) in pixels for a leaf.
pub type MinSize<'a> = &'a dyn Fn(LeafId) -> (i32, i32);

/// How a split divides its rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    /// Children sit left to right, divided by vertical lines.
    SideBySide,
    /// Children sit top to bottom, divided by horizontal lines.
    TopBottom,
}

impl Axis {
    /// The natural split for a rectangle: portrait splits top to bottom, square or landscape
    /// splits side by side.
    pub fn for_rect(r: &Rect) -> Axis {
        if r.height() > r.width() { Axis::TopBottom } else { Axis::SideBySide }
    }

    pub fn other(self) -> Axis {
        match self {
            Axis::SideBySide => Axis::TopBottom,
            Axis::TopBottom => Axis::SideBySide,
        }
    }
}

/// Where a new leaf goes relative to the leaf it splits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// Left or top.
    Before,
    /// Right or bottom.
    After,
}

#[derive(Clone, Debug)]
enum Node {
    Leaf(LeafId),
    Split { axis: Axis, kids: Vec<Kid> },
}

#[derive(Clone, Debug)]
struct Kid {
    weight: u64,
    node: Node,
}

/// The workspace tree, its focused leaf and its view.
#[derive(Clone, Debug)]
pub struct Tree {
    root: Option<Node>,
    focus: Option<LeafId>,
    /// The view is the lowest common ancestor of these two leaves. Naming it by leaves rather
    /// than by path keeps it pointing at the same subtree while other parts of the tree change.
    view: (LeafId, LeafId),
    /// The view to return to when `toggle_frame` unframes.
    unframed: Option<(LeafId, LeafId)>,
}

impl Tree {
    /// A workspace holding one leaf, focused and shown alone.
    pub fn new(root: LeafId) -> Tree {
        Tree { root: Some(Node::Leaf(root)), focus: Some(root), view: (root, root), unframed: None }
    }

    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    pub fn len(&self) -> usize {
        self.leaves().len()
    }

    /// All leaves in reading order (left to right, top to bottom, depth first).
    pub fn leaves(&self) -> Vec<LeafId> {
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            collect_leaves(root, &mut out);
        }
        out
    }

    pub fn contains(&self, leaf: LeafId) -> bool {
        self.path_to(leaf).is_some()
    }

    /// Splits `leaf`, putting `new_leaf` to its right or below it. See `split_at`.
    pub fn split(&mut self, leaf: LeafId, axis: Axis, new_leaf: LeafId) -> bool {
        self.split_at(leaf, axis, new_leaf, Side::After)
    }

    /// Splits `leaf` in two along `axis` and focuses `new_leaf`. The two halves share the space
    /// `leaf` had; nothing else moves. When `leaf`'s parent already splits along `axis`, the new
    /// leaf joins it as a sibling instead of nesting a level deeper. A view framed on `leaf`
    /// widens to show both halves. Returns false when `leaf` is missing or `new_leaf` exists.
    pub fn split_at(&mut self, leaf: LeafId, axis: Axis, new_leaf: LeafId, side: Side) -> bool {
        let Some(lp) = self.path_to(leaf) else { return false };
        if self.contains(new_leaf) {
            return false;
        }
        let framed_on_leaf = self.view_path() == lp;
        let joins_parent = match lp.split_last() {
            Some((_, pp)) => matches!(self.node_at(pp), Node::Split { axis: a, .. } if *a == axis),
            None => false,
        };
        if joins_parent {
            let (&i, pp) = lp.split_last().unwrap();
            let Node::Split { kids, .. } = self.node_at_mut(pp) else { unreachable!() };
            if kids[i].weight < 2 || kids[i].weight % 2 == 1 {
                for k in kids.iter_mut() {
                    k.weight *= 2;
                }
            }
            let half = kids[i].weight / 2;
            kids[i].weight = half;
            let at = if side == Side::Before { i } else { i + 1 };
            kids.insert(at, Kid { weight: half, node: Node::Leaf(new_leaf) });
            normalize(kids);
            if framed_on_leaf {
                self.anchor(&pp.to_vec());
            }
        } else {
            let old = Kid { weight: 1, node: Node::Leaf(leaf) };
            let new = Kid { weight: 1, node: Node::Leaf(new_leaf) };
            let kids = if side == Side::Before { vec![new, old] } else { vec![old, new] };
            *self.node_at_mut(&lp) = Node::Split { axis, kids };
            if framed_on_leaf {
                self.anchor(&lp);
            }
        }
        self.focus(new_leaf);
        true
    }

    /// Whether splitting `leaf` along `axis` would leave both halves, and every leaf that met
    /// its minimum before, at least at its minimum size in the current view laid out over
    /// `area`. The new half is checked against `leaf`'s minimum.
    pub fn can_split(&self, leaf: LeafId, axis: Axis, area: Rect, gap: i32, min: MinSize) -> bool {
        if !self.contains(leaf) {
            return false;
        }
        let probe = self.unused_id();
        let mut after = self.clone();
        after.split(leaf, axis, probe);
        let probe_min = |l: LeafId| if l == probe { min(leaf) } else { min(l) };
        let before_small = undersized(&self.view_layout(area, gap, min), min);
        let after_small = undersized(&after.view_layout(area, gap, &probe_min), &probe_min);
        !after_small.contains(&leaf)
            && !after_small.contains(&probe)
            && after_small.iter().all(|l| before_small.contains(l))
    }

    /// The axis to split `leaf` along: the natural one for its current shape in the view (see
    /// `Axis::for_rect`) if it fits, else the other one, else None when neither fits.
    pub fn best_split_axis(&self, leaf: LeafId, area: Rect, gap: i32, min: MinSize) -> Option<Axis> {
        let frames = self.view_layout(area, gap, min);
        let r = frames.iter().find(|(l, _)| *l == leaf).map(|(_, r)| *r).unwrap_or(area);
        let natural = Axis::for_rect(&r);
        [natural, natural.other()].into_iter().find(|&a| self.can_split(leaf, a, area, gap, min))
    }

    /// Removes `leaf`. Its neighbor (the previous sibling, or the next one when it was first)
    /// takes its share, and a split left with one child is replaced by that child. Focus moves
    /// to the neighboring leaf nearest the removed one. A view framed on the removed leaf moves
    /// to the neighbor. Removing the last leaf empties the tree. Returns false when missing.
    pub fn remove(&mut self, leaf: LeafId) -> bool {
        let Some(lp) = self.path_to(leaf) else { return false };
        self.unframed = None;
        let Some((&i, pp)) = lp.split_last() else {
            self.root = None;
            self.focus = None;
            return true;
        };
        let pp = pp.to_vec();
        let vp = self.view_path();
        let Node::Split { kids, .. } = self.node_at_mut(&pp) else { unreachable!() };
        let j = if i > 0 { i - 1 } else { 1 };
        let heir = if j < i { last_leaf(&kids[j].node) } else { first_leaf(&kids[j].node) };
        let gone = kids.remove(i);
        let jj = if j < i { j } else { j - 1 };
        kids[jj].weight += gone.weight;
        normalize(kids);
        let heir_path = if kids.len() == 1 {
            let only = kids.pop().unwrap().node;
            *self.node_at_mut(&pp) = only;
            pp.clone()
        } else {
            [pp.as_slice(), &[jj]].concat()
        };
        if self.focus == Some(leaf) {
            self.focus = Some(heir);
        }
        if vp == lp {
            self.anchor(&heir_path);
        } else if lp.starts_with(&vp) {
            self.anchor(&vp);
        }
        self.reveal_focus();
        true
    }

    /// Lays out every leaf over `area`. Sibling rectangles tile their parent exactly with `gap`
    /// pixels between them. Leaves outside the view get rectangles too, as if the root were
    /// shown; use `view_layout` for what is on screen.
    pub fn layout(&self, area: Rect, gap: i32, min: MinSize) -> Vec<(LeafId, Rect)> {
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            layout_node(root, area, gap.max(0), min, &mut out);
        }
        out
    }

    /// Lays out only the view's leaves, with the view filling `area`. Leaves not returned are
    /// hidden by the current zoom.
    pub fn view_layout(&self, area: Rect, gap: i32, min: MinSize) -> Vec<(LeafId, Rect)> {
        let mut out = Vec::new();
        if self.root.is_some() {
            layout_node(self.node_at(&self.view_path()), area, gap.max(0), min, &mut out);
        }
        out
    }

    pub fn focused(&self) -> Option<LeafId> {
        self.focus
    }

    /// Focuses `leaf`. If the view does not contain it, the view widens to the smallest subtree
    /// that contains both. Returns false when missing.
    pub fn focus(&mut self, leaf: LeafId) -> bool {
        if !self.contains(leaf) {
            return false;
        }
        self.focus = Some(leaf);
        self.reveal_focus();
        true
    }

    /// Widens the view to its parent. False when the view is already the root.
    pub fn step_out(&mut self) -> bool {
        let vp = self.view_path();
        let Some((_, parent)) = vp.split_last() else { return false };
        self.anchor(&parent.to_vec());
        self.unframed = None;
        true
    }

    /// Narrows the view one level toward the focused leaf. False when the view is the leaf.
    pub fn step_in(&mut self) -> bool {
        let Some(fp) = self.focus.and_then(|f| self.path_to(f)) else { return false };
        let depth = self.view_path().len();
        if depth >= fp.len() {
            return false;
        }
        self.anchor(&fp[..depth + 1].to_vec());
        self.unframed = None;
        true
    }

    /// Shows the whole tree. False when it already was shown, or the tree is empty.
    pub fn show_root(&mut self) -> bool {
        if self.root.is_none() || self.view_is_root() {
            return false;
        }
        self.anchor(&Vec::new());
        self.unframed = None;
        true
    }

    /// Shows the focused leaf alone. False when it already was, or nothing is focused.
    pub fn frame(&mut self) -> bool {
        let Some(f) = self.focus else { return false };
        if self.view == (f, f) {
            return false;
        }
        self.view = (f, f);
        true
    }

    /// Frames the focused leaf, or, when it is framed, returns to the view it was framed from
    /// (if that view still exists and contains the focused leaf; otherwise the parent).
    pub fn toggle_frame(&mut self) -> bool {
        let Some(f) = self.focus else { return false };
        if self.view != (f, f) {
            self.unframed = Some(self.view);
            return self.frame();
        }
        match self.unframed.take() {
            Some((a, b)) if self.contains(a) && self.contains(b) => {
                self.view = (a, b);
                let vp = self.view_path();
                self.anchor(&vp);
                self.reveal_focus();
                true
            }
            _ => self.step_out(),
        }
    }

    pub fn view_is_root(&self) -> bool {
        self.root.is_some() && self.view_path().is_empty()
    }

    pub fn is_framed(&self) -> bool {
        self.focus.is_some_and(|f| self.view == (f, f))
    }

    /// Leaves in the view, in reading order.
    pub fn view_leaves(&self) -> Vec<LeafId> {
        let mut out = Vec::new();
        if self.root.is_some() {
            collect_leaves(self.node_at(&self.view_path()), &mut out);
        }
        out
    }

    /// Leaves under `leaf`'s parent split, in reading order. None when `leaf` is the root or
    /// missing.
    pub fn parent_region(&self, leaf: LeafId) -> Option<Vec<LeafId>> {
        let lp = self.path_to(leaf)?;
        let (_, pp) = lp.split_last()?;
        let mut out = Vec::new();
        collect_leaves(self.node_at(pp), &mut out);
        Some(out)
    }

    /// How many splits lie between the root and `leaf`.
    pub fn depth(&self, leaf: LeafId) -> Option<usize> {
        self.path_to(leaf).map(|p| p.len())
    }

    // Paths are child indices from the root. They are only valid until the tree changes.

    fn path_to(&self, leaf: LeafId) -> Option<Vec<usize>> {
        fn walk(n: &Node, leaf: LeafId, path: &mut Vec<usize>) -> bool {
            match n {
                Node::Leaf(l) => *l == leaf,
                Node::Split { kids, .. } => {
                    for (i, k) in kids.iter().enumerate() {
                        path.push(i);
                        if walk(&k.node, leaf, path) {
                            return true;
                        }
                        path.pop();
                    }
                    false
                }
            }
        }
        let mut path = Vec::new();
        walk(self.root.as_ref()?, leaf, &mut path).then_some(path)
    }

    fn node_at(&self, path: &[usize]) -> &Node {
        let mut n = self.root.as_ref().expect("empty tree");
        for &i in path {
            let Node::Split { kids, .. } = n else { panic!("path through a leaf") };
            n = &kids[i].node;
        }
        n
    }

    fn node_at_mut(&mut self, path: &[usize]) -> &mut Node {
        let mut n = self.root.as_mut().expect("empty tree");
        for &i in path {
            let Node::Split { kids, .. } = n else { panic!("path through a leaf") };
            n = &mut kids[i].node;
        }
        n
    }

    fn view_path(&self) -> Vec<usize> {
        let (Some(a), Some(b)) = (self.path_to(self.view.0), self.path_to(self.view.1)) else {
            return Vec::new();
        };
        a.iter().zip(&b).take_while(|(x, y)| x == y).map(|(x, _)| *x).collect()
    }

    /// Points the view at the node at `path`.
    fn anchor(&mut self, path: &[usize]) {
        let n = self.node_at(path);
        self.view = (first_leaf(n), last_leaf(n));
    }

    /// Widens the view until it contains the focused leaf.
    fn reveal_focus(&mut self) {
        let Some(fp) = self.focus.and_then(|f| self.path_to(f)) else { return };
        let vp = self.view_path();
        if !fp.starts_with(&vp) {
            let common: Vec<usize> = vp.iter().zip(&fp).take_while(|(x, y)| x == y).map(|(x, _)| *x).collect();
            self.anchor(&common);
        } else {
            self.anchor(&vp);
        }
    }

    fn unused_id(&self) -> LeafId {
        let leaves = self.leaves();
        let mut id = leaves.iter().copied().max().map_or(0, |m| m.wrapping_add(1));
        while leaves.contains(&id) {
            id = id.wrapping_add(1);
        }
        id
    }
}

/// Converts device-independent pixels (96 per inch) to physical pixels at `dpi`, rounding up so
/// a minimum size never shrinks.
pub fn dip_to_px(dip: i32, dpi: u32) -> i32 {
    let n = dip as i64 * dpi as i64;
    (-((-n).div_euclid(96))) as i32
}

/// The smallest rectangle covering the given leaves' frames. None when none are present.
pub fn region_rect(frames: &[(LeafId, Rect)], leaves: &[LeafId]) -> Option<Rect> {
    frames.iter().filter(|(l, _)| leaves.contains(l)).map(|(_, r)| *r).reduce(|a, b| a.union(&b))
}

/// Leaves whose frame is narrower or shorter than their minimum.
pub fn undersized(frames: &[(LeafId, Rect)], min: MinSize) -> Vec<LeafId> {
    frames
        .iter()
        .filter(|(l, r)| {
            let (w, h) = min(*l);
            r.width() < w || r.height() < h
        })
        .map(|(l, _)| *l)
        .collect()
}

fn collect_leaves(n: &Node, out: &mut Vec<LeafId>) {
    match n {
        Node::Leaf(l) => out.push(*l),
        Node::Split { kids, .. } => kids.iter().for_each(|k| collect_leaves(&k.node, out)),
    }
}

fn first_leaf(n: &Node) -> LeafId {
    match n {
        Node::Leaf(l) => *l,
        Node::Split { kids, .. } => first_leaf(&kids[0].node),
    }
}

fn last_leaf(n: &Node) -> LeafId {
    match n {
        Node::Leaf(l) => *l,
        Node::Split { kids, .. } => last_leaf(&kids[kids.len() - 1].node),
    }
}

/// Divides sibling weights by their common factor so repeated splits do not grow them.
fn normalize(kids: &mut [Kid]) {
    fn gcd(a: u64, b: u64) -> u64 {
        if b == 0 { a } else { gcd(b, a % b) }
    }
    let g = kids.iter().fold(0, |g, k| gcd(g, k.weight));
    if g > 1 {
        kids.iter_mut().for_each(|k| k.weight /= g);
    }
}

/// The least length a node needs along `axis` so all its leaves meet their minimum.
fn min_along(n: &Node, axis: Axis, gap: i32, min: MinSize) -> i64 {
    match n {
        Node::Leaf(l) => {
            let (w, h) = min(*l);
            (if axis == Axis::SideBySide { w } else { h }).max(0) as i64
        }
        Node::Split { axis: a, kids } => {
            let each = kids.iter().map(|k| min_along(&k.node, axis, gap, min));
            if *a == axis {
                each.sum::<i64>() + gap as i64 * (kids.len() as i64 - 1)
            } else {
                each.max().unwrap_or(0)
            }
        }
    }
}

fn layout_node(n: &Node, area: Rect, gap: i32, min: MinSize, out: &mut Vec<(LeafId, Rect)>) {
    let (axis, kids) = match n {
        Node::Leaf(l) => return out.push((*l, area)),
        Node::Split { axis, kids } => (*axis, kids),
    };
    let along = if axis == Axis::SideBySide { area.width() } else { area.height() }.max(0) as i64;
    let count = kids.len() as i64;
    let gap = if along >= gap as i64 * (count - 1) { gap as i64 } else { 0 };
    let avail = along - gap * (count - 1);
    let weights: Vec<u64> = kids.iter().map(|k| k.weight).collect();
    let mins: Vec<i64> = kids.iter().map(|k| min_along(&k.node, axis, gap as i32, min)).collect();
    let sizes = distribute(avail, &weights, &mins);
    let mut pos = if axis == Axis::SideBySide { area.left } else { area.top } as i64;
    for (k, size) in kids.iter().zip(sizes) {
        let r = if axis == Axis::SideBySide {
            Rect { left: pos as i32, right: (pos + size) as i32, ..area }
        } else {
            Rect { top: pos as i32, bottom: (pos + size) as i32, ..area }
        };
        layout_node(&k.node, r, gap as i32, min, out);
        pos += size + gap;
    }
}

/// Splits `total` pixels among children by weight, raising any child below its minimum to that
/// minimum at the others' expense. When the minimums cannot all fit, every child gets a share
/// proportional to its minimum instead. The sizes always add up to `total`.
fn distribute(total: i64, weights: &[u64], mins: &[i64]) -> Vec<i64> {
    if total <= 0 {
        return vec![0; weights.len()];
    }
    let min_sum: i64 = mins.iter().sum();
    if min_sum >= total {
        let by_min: Vec<u64> = mins.iter().map(|&m| m as u64).collect();
        return if min_sum > 0 { proportional(total, &by_min) } else { proportional(total, weights) };
    }
    // Water filling: pin any child whose share falls short of its minimum, then reshare the rest.
    let mut pinned = vec![false; weights.len()];
    loop {
        let free = total - (0..mins.len()).filter(|&i| pinned[i]).map(|i| mins[i]).sum::<i64>();
        let w_sum: i128 = (0..weights.len()).filter(|&i| !pinned[i]).map(|i| weights[i] as i128).sum();
        let mut changed = false;
        for i in 0..weights.len() {
            if !pinned[i] && (free as i128) * (weights[i] as i128) < (mins[i] as i128) * w_sum {
                pinned[i] = true;
                changed = true;
            }
        }
        if !changed {
            let free_w: Vec<u64> = (0..weights.len()).filter(|&i| !pinned[i]).map(|i| weights[i]).collect();
            let mut shares = proportional(free, &free_w).into_iter();
            return (0..weights.len()).map(|i| if pinned[i] { mins[i] } else { shares.next().unwrap() }).collect();
        }
    }
}

/// Splits `total` by weight using cumulative floors, so the parts add up exactly and any
/// leftover pixels land on the later parts.
fn proportional(total: i64, weights: &[u64]) -> Vec<i64> {
    let sum: i128 = weights.iter().map(|&w| w as i128).sum();
    if sum == 0 {
        let even = vec![1; weights.len()];
        return proportional(total, &even);
    }
    let mut cum: i128 = 0;
    let mut prev: i64 = 0;
    weights
        .iter()
        .map(|&w| {
            cum += w as i128;
            let edge = (total as i128 * cum / sum) as i64;
            let size = edge - prev;
            prev = edge;
            size
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect { left, top, right, bottom }
    }

    fn no_min(_: LeafId) -> (i32, i32) {
        (0, 0)
    }

    fn frame_of(frames: &[(LeafId, Rect)], l: LeafId) -> Rect {
        frames.iter().find(|(x, _)| *x == l).unwrap().1
    }

    /// Frames cover `area` exactly once: total area matches and no two overlap.
    fn assert_tiles(frames: &[(LeafId, Rect)], area: Rect) {
        let sum: i64 = frames.iter().map(|(_, r)| r.area()).sum();
        assert_eq!(sum, area.area(), "{frames:?}");
        for (i, (_, a)) in frames.iter().enumerate() {
            assert_eq!(a.intersect(&area), *a, "outside area: {a:?}");
            for (_, b) in &frames[i + 1..] {
                assert!(a.intersect(b).is_empty(), "overlap {a:?} {b:?}");
            }
        }
    }

    #[test]
    fn split_halves_only_the_target() {
        let area = rect(0, 0, 1200, 800);
        let mut t = Tree::new(1);
        assert!(t.split(1, Axis::SideBySide, 2));
        assert!(t.split(1, Axis::SideBySide, 3));
        assert_eq!(t.leaves(), vec![1, 3, 2]);
        let f = t.layout(area, 0, &no_min);
        assert_eq!(frame_of(&f, 1), rect(0, 0, 300, 800));
        assert_eq!(frame_of(&f, 3), rect(300, 0, 600, 800));
        assert_eq!(frame_of(&f, 2), rect(600, 0, 1200, 800));
        assert_eq!(t.focused(), Some(3));
        assert_eq!(t.depth(3), Some(1), "same-axis split joins the parent");
    }

    #[test]
    fn recursive_splits_nest() {
        let area = rect(0, 0, 1000, 600);
        let mut t = Tree::new(1);
        t.split(1, Axis::SideBySide, 2);
        t.split(2, Axis::TopBottom, 3);
        t.split_at(3, Axis::SideBySide, 4, Side::Before);
        assert_eq!(t.leaves(), vec![1, 2, 4, 3]);
        assert_eq!(t.depth(4), Some(3));
        let f = t.layout(area, 0, &no_min);
        assert_eq!(frame_of(&f, 1), rect(0, 0, 500, 600));
        assert_eq!(frame_of(&f, 2), rect(500, 0, 1000, 300));
        assert_eq!(frame_of(&f, 4), rect(500, 300, 750, 600));
        assert_eq!(frame_of(&f, 3), rect(750, 300, 1000, 600));
        assert_tiles(&f, area);
    }

    #[test]
    fn rejects_missing_and_duplicate_ids() {
        let mut t = Tree::new(1);
        assert!(!t.split(9, Axis::SideBySide, 2));
        assert!(!t.split(1, Axis::SideBySide, 1));
        assert!(!t.remove(9));
        assert!(!t.focus(9));
        assert_eq!(t.leaves(), vec![1]);
    }

    #[test]
    fn odd_pixels_go_last_and_negative_origins_work() {
        let area = rect(-1921, -7, -1820, 94); // 101 x 101 on a monitor left of the primary
        let mut t = Tree::new(1);
        t.split(1, Axis::SideBySide, 2);
        t.split(2, Axis::SideBySide, 3);
        let f = t.layout(area, 0, &no_min);
        assert_eq!(frame_of(&f, 1).width(), 50);
        assert_eq!(frame_of(&f, 2).width(), 25);
        assert_eq!(frame_of(&f, 3).width(), 26);
        assert_tiles(&f, area);
        assert_eq!(f, t.layout(area, 0, &no_min), "deterministic");
    }

    #[test]
    fn gaps_sit_between_siblings_only() {
        let area = rect(0, 0, 1000, 500);
        let mut t = Tree::new(1);
        t.split(1, Axis::SideBySide, 2);
        t.split(2, Axis::SideBySide, 3);
        let f = t.layout(area, 8, &no_min);
        assert_eq!(frame_of(&f, 1), rect(0, 0, 492, 500));
        assert_eq!(frame_of(&f, 2), rect(500, 0, 746, 500));
        assert_eq!(frame_of(&f, 3), rect(754, 0, 1000, 500));
        // Too small for the gaps: they collapse rather than go negative.
        let tiny = rect(0, 0, 10, 10);
        assert_tiles(&t.layout(tiny, 8, &no_min), tiny);
    }

    #[test]
    fn minimum_size_shifts_the_ratio() {
        let area = rect(0, 0, 300, 400);
        let mut t = Tree::new(1);
        t.split(1, Axis::SideBySide, 2);
        let min = |l: LeafId| if l == 1 { (200, 0) } else { (50, 0) };
        let f = t.layout(area, 0, &min);
        assert_eq!(frame_of(&f, 1).width(), 200);
        assert_eq!(frame_of(&f, 2).width(), 100);
        assert!(undersized(&f, &min).is_empty());
    }

    #[test]
    fn nested_minimums_add_up_along_the_axis() {
        let area = rect(0, 0, 900, 400);
        let mut t = Tree::new(1);
        t.split(1, Axis::SideBySide, 2);
        t.split(2, Axis::SideBySide, 3); // weights 2:1:1
        t.split(1, Axis::TopBottom, 4);
        let min = |_: LeafId| (250, 100);
        let f = t.layout(area, 0, &min);
        assert!(undersized(&f, &min).is_empty(), "{f:?}");
        assert_tiles(&f, area);
    }

    #[test]
    fn impossible_minimums_share_by_minimum_and_report() {
        let area = rect(0, 0, 300, 200);
        let mut t = Tree::new(1);
        t.split(1, Axis::SideBySide, 2);
        let min = |l: LeafId| if l == 1 { (400, 0) } else { (200, 0) };
        let f = t.layout(area, 0, &min);
        assert_eq!(frame_of(&f, 1).width(), 200);
        assert_eq!(frame_of(&f, 2).width(), 100);
        assert_eq!(undersized(&f, &min), vec![1, 2]);
    }

    #[test]
    fn can_split_respects_minimum_and_portrait() {
        let min = |_: LeafId| (dip_to_px(320, 96), dip_to_px(200, 96));
        let t = Tree::new(1);
        let landscape = rect(0, 0, 1920, 1080);
        assert!(t.can_split(1, Axis::SideBySide, landscape, 0, &min));
        assert_eq!(t.best_split_axis(1, landscape, 0, &min), Some(Axis::SideBySide));
        let portrait = rect(0, 0, 600, 1900);
        assert!(!t.can_split(1, Axis::SideBySide, portrait, 0, &min));
        assert_eq!(t.best_split_axis(1, portrait, 0, &min), Some(Axis::TopBottom));
        let tiny = rect(0, 0, 500, 300);
        assert_eq!(t.best_split_axis(1, tiny, 0, &min), None);
        assert_eq!(t.best_split_axis(1, rect(0, 0, 640, 640), 0, &min), Some(Axis::SideBySide));
    }

    #[test]
    fn can_split_refuses_to_squeeze_neighbors() {
        let area = rect(0, 0, 1000, 500);
        let mut t = Tree::new(1);
        t.split(1, Axis::SideBySide, 2);
        let min = |_: LeafId| (300, 0);
        // Splitting 1 needs 600 on the left, leaving 2 only 400: still fine.
        assert!(t.can_split(1, Axis::SideBySide, area, 0, &min));
        t.split(1, Axis::SideBySide, 3);
        // Three at 300 fit in 1000; a fourth would not.
        assert!(!t.can_split(3, Axis::SideBySide, area, 0, &min));
    }

    #[test]
    fn dip_scaling_rounds_up() {
        assert_eq!(dip_to_px(320, 96), 320);
        assert_eq!(dip_to_px(320, 144), 480);
        assert_eq!(dip_to_px(1, 120), 2);
        assert_eq!(dip_to_px(0, 192), 0);
        assert_eq!(dip_to_px(-3, 120), -3);
    }

    #[test]
    fn step_in_out_root_and_frame() {
        let mut t = Tree::new(1);
        t.split(1, Axis::SideBySide, 2);
        t.split(2, Axis::TopBottom, 3);
        // Splitting from a framed single leaf widened the view each time.
        assert!(t.view_is_root());
        assert_eq!(t.focused(), Some(3));
        assert!(!t.step_out());
        assert!(t.step_in());
        assert_eq!(t.view_leaves(), vec![2, 3]);
        assert!(t.step_in());
        assert_eq!(t.view_leaves(), vec![3]);
        assert!(t.is_framed());
        assert!(!t.step_in());
        assert!(t.step_out());
        assert_eq!(t.view_leaves(), vec![2, 3]);
        assert!(t.show_root());
        assert!(!t.show_root());
        assert!(t.frame());
        assert_eq!(t.view_leaves(), vec![3]);
    }

    #[test]
    fn toggle_frame_returns_to_previous_view() {
        let mut t = Tree::new(1);
        t.split(1, Axis::SideBySide, 2);
        t.split(2, Axis::TopBottom, 3);
        t.step_in();
        assert_eq!(t.view_leaves(), vec![2, 3]);
        assert!(t.toggle_frame());
        assert_eq!(t.view_leaves(), vec![3]);
        assert!(t.toggle_frame());
        assert_eq!(t.view_leaves(), vec![2, 3]);
    }

    #[test]
    fn view_layout_fills_the_area_with_the_view() {
        let area = rect(0, 0, 800, 600);
        let mut t = Tree::new(1);
        t.split(1, Axis::SideBySide, 2);
        t.split(2, Axis::TopBottom, 3);
        t.step_in();
        let f = t.view_layout(area, 0, &no_min);
        assert_eq!(f, vec![(2, rect(0, 0, 800, 300)), (3, rect(0, 300, 800, 600))]);
        let all = t.layout(area, 0, &no_min);
        assert_eq!(region_rect(&all, &t.parent_region(3).unwrap()), Some(rect(400, 0, 800, 600)));
        assert_eq!(t.parent_region(1), Some(vec![1, 2, 3]));
        assert_eq!(Tree::new(5).parent_region(5), None);
    }

    #[test]
    fn focus_outside_view_widens_it() {
        let mut t = Tree::new(1);
        t.split(1, Axis::SideBySide, 2);
        t.split(2, Axis::TopBottom, 3);
        t.frame();
        assert!(t.focus(2));
        assert_eq!(t.view_leaves(), vec![2, 3]);
        assert!(t.focus(1));
        assert!(t.view_is_root());
    }

    #[test]
    fn splitting_a_framed_leaf_shows_both_halves() {
        let mut t = Tree::new(1);
        t.split(1, Axis::SideBySide, 2);
        t.split(2, Axis::TopBottom, 3);
        t.focus(1);
        t.frame();
        t.split(1, Axis::TopBottom, 4);
        assert_eq!(t.view_leaves(), vec![1, 4]);
        t.frame();
        t.split(4, Axis::TopBottom, 5); // joins the parent
        assert_eq!(t.view_leaves(), vec![1, 4, 5]);
    }

    #[test]
    fn remove_gives_space_to_neighbor_and_collapses() {
        let area = rect(0, 0, 1200, 600);
        let mut t = Tree::new(1);
        t.split(1, Axis::SideBySide, 2);
        t.split(2, Axis::TopBottom, 3);
        t.split(1, Axis::SideBySide, 4); // [1 | 4 | (2 / 3)]
        assert!(t.remove(4));
        let f = t.layout(area, 0, &no_min);
        assert_eq!(frame_of(&f, 1), rect(0, 0, 600, 600));
        assert_eq!(t.focused(), Some(1));
        assert!(t.remove(3));
        assert_eq!(t.depth(2), Some(1), "one-child split collapsed");
        assert_eq!(t.layout(area, 0, &no_min), vec![(1, rect(0, 0, 600, 600)), (2, rect(600, 0, 1200, 600))]);
        assert!(t.remove(1));
        assert_eq!(t.focused(), Some(2));
        assert_eq!(t.depth(2), Some(0));
        assert!(t.remove(2));
        assert!(t.is_empty());
        assert_eq!(t.focused(), None);
        assert!(t.layout(area, 0, &no_min).is_empty());
        assert!(t.view_layout(area, 0, &no_min).is_empty());
        assert!(!t.step_out() && !t.step_in() && !t.show_root() && !t.frame());
    }

    #[test]
    fn removing_the_first_child_hands_space_forward() {
        let mut t = Tree::new(1);
        t.split(1, Axis::SideBySide, 2);
        t.split(2, Axis::TopBottom, 3);
        t.focus(1);
        t.remove(1);
        assert_eq!(t.focused(), Some(2), "first leaf of the next sibling");
        assert_eq!(t.leaves(), vec![2, 3]);
    }

    #[test]
    fn removing_a_framed_leaf_frames_its_heir_subtree() {
        let mut t = Tree::new(1);
        t.split(1, Axis::SideBySide, 2);
        t.split(2, Axis::TopBottom, 3);
        t.split(1, Axis::TopBottom, 4); // [(1 / 4) | (2 / 3)]
        t.focus(3);
        t.frame();
        t.remove(3);
        assert_eq!(t.focused(), Some(2));
        assert_eq!(t.view_leaves(), vec![2]);
        // A view that merely contained the removed leaf keeps showing what remains of it.
        t.focus(4);
        t.frame();
        t.step_out();
        assert_eq!(t.view_leaves(), vec![1, 4]);
        t.remove(1);
        assert_eq!(t.view_leaves(), vec![4]);
        // Removing a leaf outside the view leaves the view alone.
        t.split(4, Axis::TopBottom, 5);
        assert_eq!(t.view_leaves(), vec![4, 5]);
        t.remove(2);
        assert_eq!(t.view_leaves(), vec![4, 5]);
        assert!(t.view_is_root());
    }

    #[test]
    fn random_edits_keep_invariants() {
        let areas = [rect(0, 0, 1920, 1080), rect(-1080, 0, 0, 1920), rect(0, 0, 1367, 769)];
        let mut seed: u64 = 0x5eed;
        let mut rnd = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        let mut t = Tree::new(0);
        let mut next: LeafId = 1;
        for step in 0..3000 {
            let leaves = t.leaves();
            if leaves.is_empty() {
                t = Tree::new(next);
                next += 1;
                continue;
            }
            let pick = leaves[rnd(leaves.len() as u64) as usize];
            match rnd(8) {
                0 | 1 | 2 => {
                    let axis = if rnd(2) == 0 { Axis::SideBySide } else { Axis::TopBottom };
                    let side = if rnd(2) == 0 { Side::Before } else { Side::After };
                    if leaves.len() < 24 {
                        assert!(t.split_at(pick, axis, next, side));
                        next += 1;
                    }
                }
                3 | 4 => assert!(t.remove(pick)),
                5 => _ = t.step_out(),
                6 => _ = t.step_in(),
                _ => _ = if rnd(2) == 0 { t.toggle_frame() } else { t.focus(pick) },
            }
            if t.is_empty() {
                continue;
            }
            let f = t.focused().expect("focus while not empty");
            assert!(t.view_leaves().contains(&f), "step {step}: view hides focus");
            let area = areas[step % areas.len()];
            let gap = (step % 3) as i32 * 4;
            let all = t.layout(area, gap, &no_min);
            assert_eq!(all.iter().map(|(l, _)| *l).collect::<Vec<_>>(), t.leaves());
            let view = t.view_layout(area, gap, &no_min);
            assert_eq!(view.iter().map(|(l, _)| *l).collect::<Vec<_>>(), t.view_leaves());
            if gap == 0 {
                assert_tiles(&all, area);
                assert_tiles(&view, area);
            }
            let min = |_: LeafId| (120, 90);
            for (_, r) in t.layout(area, gap, &min) {
                assert!(r.width() >= 0 && r.height() >= 0);
            }
        }
    }
}
