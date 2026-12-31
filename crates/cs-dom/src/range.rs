//! Places in the document ([`Point`]), ranges that follow its changes
//! ([`LiveRange`], what a script's `Range` is) and the user's selection.
//!
//! Every mutation goes through [`Document`], which moves the live ranges as
//! the DOM standard says ("live range pre-remove steps", "replace data").

use std::cmp::Ordering;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Weak};

use super::{Document, NodeData, NodeId, ROOT};

/// A boundary point: between characters (UTF-16 units, as scripts count) of
/// text or a comment, else between children.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Point {
    pub node: NodeId,
    pub offset: usize,
}

impl Point {
    pub fn new(node: NodeId, offset: usize) -> Point {
        Point { node, offset }
    }
}

/// An end of a [`LiveRange`]: a [`Point`] that can be moved. (Atomic, not a
/// `Cell`, so that documents can go to other threads; no two threads use
/// one at a time.)
#[derive(Debug)]
pub struct End(AtomicU64);

impl End {
    fn new(p: Point) -> End {
        End(AtomicU64::new(End::pack(p)))
    }
    fn pack(p: Point) -> u64 {
        (p.node.0 as u64) << 32 | p.offset.min(u32::MAX as usize) as u64
    }
    pub fn get(&self) -> Point {
        let v = self.0.load(Relaxed);
        Point::new(NodeId((v >> 32) as u32), v as u32 as usize)
    }
    pub fn set(&self, p: Point) {
        self.0.store(End::pack(p), Relaxed);
    }
}

/// A range that stays on the same content while the document changes.
#[derive(Debug)]
pub struct LiveRange {
    pub start: End,
    pub end: End,
}

/// Where a script's `NodeIterator` is. It moves on when its node leaves the
/// document. The offset of a place is 1 before the node, 0 after it.
#[derive(Debug)]
pub struct LiveIter {
    pub root: NodeId,
    /// The reference: what `nextNode()` starts from.
    pub at: End,
    /// How far the call that runs now has looked.
    pub looking: End,
}

/// The selection: a range, and which end of it moves.
#[derive(Clone, Debug)]
pub struct Selection {
    pub range: Arc<LiveRange>,
    /// The focus is before the anchor.
    pub backward: bool,
}

impl Selection {
    pub fn anchor(&self) -> Point {
        match self.backward {
            true => self.range.end.get(),
            false => self.range.start.get(),
        }
    }
    pub fn focus(&self) -> Point {
        match self.backward {
            true => self.range.start.get(),
            false => self.range.end.get(),
        }
    }
    pub fn is_collapsed(&self) -> bool {
        self.range.start.get() == self.range.end.get()
    }
}

/// The live ranges of a document. Scripts drop theirs without a word, so
/// the dead ones are swept as the list grows.
#[derive(Default)]
pub(crate) struct Ranges {
    list: Vec<Weak<LiveRange>>,
    sweep_at: usize,
    iters: Vec<Weak<LiveIter>>,
}

impl Ranges {
    pub fn any(&self) -> bool {
        !self.list.is_empty()
    }
}

/// Length of `s` in UTF-16 units.
pub fn utf16_len(s: &str) -> usize {
    if s.is_ascii() {
        return s.len();
    }
    s.chars().map(char::len_utf16).sum()
}

/// The byte offset of UTF-16 offset `at` in `s` (its end if past it, the
/// start of a character if inside one).
pub fn byte_at(s: &str, at: usize) -> usize {
    if s.is_ascii() {
        return at.min(s.len());
    }
    let mut n = 0;
    for (i, c) in s.char_indices() {
        n += c.len_utf16();
        if n > at {
            return i;
        }
    }
    s.len()
}

impl Document {
    /// A range that follows changes for as long as the result is held.
    pub fn new_range(&mut self, start: Point, end: Point) -> Arc<LiveRange> {
        let r = Arc::new(LiveRange {
            start: End::new(start),
            end: End::new(end),
        });
        let rs = &mut self.ranges;
        if rs.list.len() >= rs.sweep_at {
            rs.list.retain(|w| w.strong_count() > 0);
            rs.sweep_at = 2 * rs.list.len() + 16;
        }
        rs.list.push(Arc::downgrade(&r));
        r
    }

    /// A place before `root` that follows changes for as long as the result
    /// is held.
    pub fn new_iter(&mut self, root: NodeId) -> Arc<LiveIter> {
        let it = Arc::new(LiveIter {
            root,
            at: End::new(Point::new(root, 1)),
            looking: End::new(Point::new(root, 1)),
        });
        let l = &mut self.ranges.iters;
        if l.len() == l.capacity() {
            l.retain(|w| w.strong_count() > 0);
        }
        l.push(Arc::downgrade(&it));
        it
    }

    /// Move `it.looking` one node forward or back; `None` at the end.
    pub fn iter_step(&self, it: &LiveIter, forward: bool) -> Option<NodeId> {
        let p = it.looking.get();
        let node = match (forward, p.offset == 1) {
            (true, true) | (false, false) => p.node,
            (true, false) => self.after(p.node, it.root, true)?,
            (false, true) => self.before(p.node, it.root)?,
        };
        it.looking.set(Point::new(node, usize::from(!forward)));
        Some(node)
    }

    /// The node after `n` in `root`, or after all that is in `n`.
    fn after(&self, n: NodeId, root: NodeId, inside: bool) -> Option<NodeId> {
        if let Some(c) = self.node(n).first_child.filter(|_| inside) {
            return Some(c);
        }
        std::iter::once(n)
            .chain(self.ancestors(n))
            .take_while(|&a| a != root)
            .find_map(|a| self.node(a).next_sibling)
    }

    /// The node before `n` in `root`.
    fn before(&self, n: NodeId, root: NodeId) -> Option<NodeId> {
        if n == root {
            return None;
        }
        match self.node(n).prev_sibling {
            Some(p) => Some(self.last_inside(p)),
            None => self.parent(n),
        }
    }

    fn last_inside(&self, mut n: NodeId) -> NodeId {
        while let Some(c) = self.node(n).last_child {
            n = c;
        }
        n
    }

    /// `n` is about to leave its parent: iterators on it or in it go to the
    /// node before, or after if they are before theirs.
    pub(crate) fn iters_removing(&self, n: NodeId) {
        for it in self.ranges.iters.iter().filter_map(Weak::upgrade) {
            if n == it.root || self.is_ancestor(n, it.root) {
                continue;
            }
            for end in [&it.at, &it.looking] {
                let p = end.get();
                if p.node != n && !self.is_ancestor(n, p.node) {
                    continue;
                }
                let next = match p.offset {
                    1 => self.after(n, it.root, false),
                    _ => None,
                };
                end.set(match next {
                    Some(next) => Point::new(next, 1),
                    None => Point::new(self.before(n, it.root).unwrap_or(it.root), 0),
                });
            }
        }
    }

    /// Select from `anchor` to `focus`.
    pub fn select(&mut self, anchor: Point, focus: Point) {
        let backward = self.cmp_points(focus, anchor) == Some(Ordering::Less);
        let (a, b) = if backward {
            (focus, anchor)
        } else {
            (anchor, focus)
        };
        let range = self.new_range(a, b);
        self.selection = Some(Selection { range, backward });
    }

    /// The most a point's offset in `n` can be.
    pub fn length(&self, n: NodeId) -> usize {
        match &self.node(n).data {
            NodeData::Text(t) | NodeData::Comment(t) | NodeData::Pi { data: t, .. } => utf16_len(t),
            NodeData::Doctype { .. } => 0,
            _ => self.children(n).count(),
        }
    }

    /// The place of `n` among its siblings.
    pub fn index(&self, n: NodeId) -> usize {
        std::iter::successors(self.node(n).prev_sibling, |&p| self.node(p).prev_sibling).count()
    }

    pub fn child_at(&self, n: NodeId, i: usize) -> Option<NodeId> {
        self.children(n).nth(i)
    }

    /// The point just before `n`, if it has a parent.
    pub fn point_before(&self, n: NodeId) -> Option<Point> {
        Some(Point::new(self.parent(n)?, self.index(n)))
    }

    /// Is `n` in the document (not in a removed tree or a template)?
    pub fn is_connected(&self, n: NodeId) -> bool {
        n == ROOT || self.composed_ancestors(n).last() == Some(ROOT)
    }

    /// Which point comes first; `None` if they are in different trees.
    pub fn cmp_points(&self, a: Point, b: Point) -> Option<Ordering> {
        if a.node == b.node {
            return Some(a.offset.cmp(&b.offset));
        }
        let path = |n: NodeId| {
            let mut v: Vec<NodeId> = std::iter::once(n).chain(self.ancestors(n)).collect();
            v.reverse();
            v
        };
        let (pa, pb) = (path(a.node), path(b.node));
        let same = pa.iter().zip(&pb).take_while(|(x, y)| x == y).count();
        if same == 0 {
            return None;
        }
        Some(match (pa.get(same), pb.get(same)) {
            // `a` is around `b`: compare with the child `b` is in
            (None, Some(&c)) if self.index(c) < a.offset => Ordering::Greater,
            (None, _) => Ordering::Less,
            (Some(&c), None) if self.index(c) < b.offset => Ordering::Less,
            (_, None) => Ordering::Greater,
            (Some(&x), Some(&y)) => {
                // siblings: walk both ways at once, they are often close
                let step = |n: NodeId| self.node(n).next_sibling;
                let (mut from_x, mut from_y) = (step(x), step(y));
                loop {
                    match (from_x, from_y) {
                        (Some(n), _) if n == y => break Ordering::Less,
                        (_, Some(n)) if n == x => break Ordering::Greater,
                        (None, _) => break Ordering::Greater,
                        (_, None) => break Ordering::Less,
                        (Some(m), Some(n)) => (from_x, from_y) = (step(m), step(n)),
                    }
                }
            }
        })
    }

    /// Apply `f` to both ends of every live range.
    fn move_points(&self, f: impl Fn(Point) -> Point) {
        for r in self.ranges.list.iter().filter_map(Weak::upgrade) {
            r.start.set(f(r.start.get()));
            r.end.set(f(r.end.get()));
        }
    }

    fn any_point(&self, f: impl Fn(Point) -> bool) -> bool {
        let live = self.ranges.list.iter().filter_map(Weak::upgrade);
        live.into_iter().any(|r| f(r.start.get()) || f(r.end.get()))
    }

    /// `child` was inserted into `parent`.
    pub(crate) fn ranges_inserted(&self, parent: NodeId, child: NodeId) {
        if !self.ranges.any() || !self.any_point(|p| p.node == parent && p.offset > 0) {
            return;
        }
        let i = self.index(child);
        self.move_points(|p| match p.node == parent && p.offset > i {
            true => Point::new(parent, p.offset + 1),
            false => p,
        });
    }

    /// `n` is about to leave `parent`.
    pub(crate) fn ranges_removing(&self, parent: NodeId, n: NodeId) {
        if !self.ranges.any() {
            return;
        }
        let inside = |p: Point| p.node == n || self.is_ancestor(n, p.node);
        if !self.any_point(|p| p.node == parent && p.offset > 0 || inside(p)) {
            return;
        }
        let i = self.index(n);
        self.move_points(|p| {
            if inside(p) {
                Point::new(parent, i)
            } else if p.node == parent && p.offset > i {
                Point::new(parent, p.offset - 1)
            } else {
                p
            }
        });
    }

    /// Replace `count` UTF-16 units of the text or comment `n` from `at`.
    pub fn replace_data(&mut self, n: NodeId, at: usize, count: usize, with: &str) {
        let (NodeData::Text(t) | NodeData::Comment(t) | NodeData::Pi { data: t, .. }) =
            &mut self.nodes[n.index()].data
        else {
            return;
        };
        let a = byte_at(t, at);
        let b = byte_at(t, at + count).max(a);
        let was = t.is_empty();
        t.replace_range(a..b, with);
        let empties = was != t.is_empty();
        self.text_changed(self.parent(n), empties);
        self.ranges_replaced(n, at, count, utf16_len(with));
    }

    pub(crate) fn ranges_replaced(&self, n: NodeId, at: usize, count: usize, added: usize) {
        if !self.ranges.any() {
            return;
        }
        self.move_points(|p| {
            if p.node != n || p.offset <= at {
                p
            } else if p.offset <= at + count {
                Point::new(n, at)
            } else {
                Point::new(n, p.offset + added - count)
            }
        });
    }

    /// Join the text after `n` to it (for `normalize()`).
    pub fn join_text(&mut self, n: NodeId, next: NodeId) {
        let more = self.text(next).unwrap_or_default().to_string();
        let len = self.length(n);
        let (parent, i) = (self.parent(next), self.index(next));
        self.replace_data(n, len, 0, &more);
        self.move_points(|p| {
            if p.node == next {
                Point::new(n, len + p.offset)
            } else if Some(p.node) == parent && p.offset == i {
                Point::new(n, len)
            } else {
                p
            }
        });
        self.detach(next);
    }

    /// Split the text `n` at `at`: the rest goes to a new node after it.
    pub fn split_text(&mut self, n: NodeId, at: usize) -> NodeId {
        let t = self.text(n).unwrap_or_default();
        let b = byte_at(t, at);
        let (head, rest) = (t[..b].to_string(), t[b..].to_string());
        let new = self.create_text(&rest);
        if let Some(p) = self.parent(n) {
            let next = self.node(n).next_sibling;
            self.insert_before(p, new, next);
            let i = self.index(new);
            self.move_points(|q| {
                if q.node == n && q.offset > at {
                    Point::new(new, q.offset - at)
                } else if q.node == p && q.offset == i {
                    Point::new(p, i + 1)
                } else {
                    q
                }
            });
        }
        if let NodeData::Text(t) = &mut self.nodes[n.index()].data {
            *t = head;
        }
        self.text_changed(self.parent(n), at == 0);
        self.move_points(|q| match q.node == n && q.offset > at {
            true => Point::new(n, at),
            false => q,
        });
        new
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Namespace;

    /// `<p>one<b>two</b>three</p>`
    fn doc() -> (Document, NodeId, [NodeId; 3], NodeId) {
        let mut d = Document::new();
        let p = d.create_element("p", Namespace::Html, vec![]);
        let b = d.create_element("b", Namespace::Html, vec![]);
        let t = ["one", "two", "three"].map(|s| d.create_text(s));
        d.append_child(ROOT, p);
        d.append_child(p, t[0]);
        d.append_child(p, b);
        d.append_child(b, t[1]);
        d.append_child(p, t[2]);
        (d, p, t, b)
    }

    #[test]
    fn points_compare_in_tree_order() {
        let (d, p, t, b) = doc();
        let order = [
            Point::new(ROOT, 0),
            Point::new(p, 0),
            Point::new(t[0], 0),
            Point::new(t[0], 3),
            Point::new(p, 1),
            Point::new(b, 0),
            Point::new(t[1], 2),
            Point::new(b, 1),
            Point::new(p, 2),
            Point::new(t[2], 1),
            Point::new(p, 3),
            Point::new(ROOT, 1),
        ];
        for (i, x) in order.iter().enumerate() {
            for (j, y) in order.iter().enumerate() {
                assert_eq!(d.cmp_points(*x, *y), Some(i.cmp(&j)), "{x:?} {y:?}");
            }
        }
    }

    #[test]
    fn ranges_follow_changes() {
        let (mut d, p, t, b) = doc();
        let r = d.new_range(Point::new(t[1], 1), Point::new(p, 3));
        let x = d.create_text("x");
        d.insert_before(p, x, Some(t[0]));
        assert_eq!(r.end.get(), Point::new(p, 4));
        d.replace_data(t[1], 0, 0, "TT");
        assert_eq!(r.start.get(), Point::new(t[1], 3));
        d.replace_data(t[1], 1, 3, "");
        assert_eq!(r.start.get(), Point::new(t[1], 1));
        d.detach(b);
        assert_eq!(r.start.get(), Point::new(p, 2));
        assert_eq!(r.end.get(), Point::new(p, 3));
        let q = d.new_range(Point::new(t[2], 1), Point::new(t[2], 4));
        let rest = d.split_text(t[2], 2);
        assert_eq!(q.start.get(), Point::new(t[2], 1));
        assert_eq!(q.end.get(), Point::new(rest, 2));
        assert_eq!(d.text_content(p), "xonethree");
    }

    #[test]
    fn iterators_follow_removals() {
        let (mut d, p, t, b) = doc();
        let walk = |d: &Document, it: &LiveIter, forward| {
            std::iter::from_fn(|| d.iter_step(it, forward)).collect::<Vec<_>>()
        };
        let it = d.new_iter(p);
        assert_eq!(walk(&d, &it, true), [p, t[0], b, t[1], t[2]]);
        assert_eq!(walk(&d, &it, false), [t[2], t[1], b, t[0], p]);
        // on the removed node or in it, after and before
        for (forward, steps, left) in [(true, 4, vec![t[2]]), (false, 2, vec![t[0], p])] {
            let (mut d, ..) = doc();
            let it = d.new_iter(p);
            if !forward {
                walk(&d, &it, true);
            }
            for _ in 0..steps {
                d.iter_step(&it, forward);
            }
            d.detach(b);
            assert_eq!(walk(&d, &it, forward), left);
        }
        // nothing is behind the removed node
        let it = d.new_iter(p);
        walk(&d, &it, true);
        d.iter_step(&it, false);
        d.detach(t[2]);
        assert_eq!(it.looking.get(), Point::new(t[1], 0));
        // its root leaves with it inside
        let it = d.new_iter(b);
        d.iter_step(&it, true);
        d.detach(p);
        assert_eq!(it.looking.get(), Point::new(b, 0));
    }

    #[test]
    fn offsets_are_utf16() {
        assert_eq!(utf16_len("a😀é"), 4);
        assert_eq!(byte_at("a😀é", 1), 1);
        assert_eq!(byte_at("a😀é", 2), 1);
        assert_eq!(byte_at("a😀é", 3), 5);
        assert_eq!(byte_at("a😀é", 9), 7);
    }

    #[test]
    fn dead_ranges_are_swept() {
        let (mut d, p, ..) = doc();
        let kept = d.new_range(Point::new(p, 0), Point::new(p, 0));
        for _ in 0..10_000 {
            d.new_range(Point::new(p, 0), Point::new(p, 1));
        }
        assert!(d.ranges.list.len() < 100);
        d.select(Point::new(p, 2), Point::new(p, 1));
        let s = d.selection.clone().unwrap();
        assert!(s.backward && !s.is_collapsed());
        assert_eq!((s.anchor().offset, s.focus().offset), (2, 1));
        drop(kept);
    }
}
