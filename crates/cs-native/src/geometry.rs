//! Where each element's fragments are, gathered once per layout so that a
//! script reading the geometry of many elements does not walk the whole
//! fragment tree for each one.

use cs_css::transform::Mat;
use cs_dom::NodeId;
use cs_layout::{FragKind, Fragment, LayoutResult, Xf};

/// One fragment's rectangle in document coordinates, after transforms and
/// the scrolling of its ancestors.
#[derive(Clone, Copy)]
pub struct NodeRect {
    pub rect: [f32; 4],
    /// In a `position: fixed` box: viewport coordinates already.
    pub fixed: bool,
    pub kind: Kind,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Box,
    Inline,
    Text,
    Marker,
}

const NONE: u32 = u32::MAX;

struct Entry {
    r: NodeRect,
    /// Its parent's place among the entries and its index among the
    /// parent's children.
    link: (u32, u32),
    /// The next fragment of the same node.
    next: u32,
}

#[derive(Default)]
pub struct Geometry {
    /// The fragments, in preorder.
    all: Vec<Entry>,
    /// The first and last fragment of each node.
    ends: Vec<(u32, u32)>,
}

impl Geometry {
    /// Make this the geometry of `layout`.
    pub fn read(&mut self, layout: &LayoutResult) {
        self.all.clear();
        self.ends.clear();
        if let Some(root) = &layout.root {
            self.add(root, (0, 0), false, None);
        }
    }

    fn add(&mut self, f: &Fragment, link: (u32, u32), fixed: bool, acc: Option<Mat>) {
        let at = self.all.len() as u32;
        let fixed = fixed || f.fixed;
        // like Chromium, the rectangle is the bounds of the box taken
        // through its own transform and those of its ancestors
        let acc = match f.transform() {
            Xf::None => acc,
            Xf::Degenerate => Some(Mat {
                a: 0.0,
                b: 0.0,
                c: 0.0,
                d: 0.0,
                ..acc.unwrap_or(Mat::IDENTITY)
            }),
            Xf::M(t) => Some(acc.map_or(t, |a| a.mul(&t))),
        };
        let rect = match acc {
            None => [f.rect.x, f.rect.y, f.rect.w, f.rect.h],
            Some(m) => {
                let (x0, y0, x1, y1) = m.bounds(f.rect.x, f.rect.y, f.rect.w, f.rect.h);
                [x0, y0, x1 - x0, y1 - y0]
            }
        };
        let kind = match f.kind {
            FragKind::Text { .. } => Kind::Text,
            FragKind::Marker { .. } => Kind::Marker,
            FragKind::InlineBox => Kind::Inline,
            _ => Kind::Box,
        };
        self.all.push(Entry {
            r: NodeRect { rect, fixed, kind },
            link,
            next: NONE,
        });
        if let Some(n) = f.node {
            if self.ends.len() <= n.index() {
                self.ends.resize(n.index() + 1, (NONE, NONE));
            }
            let (first, last) = &mut self.ends[n.index()];
            match *last {
                NONE => *first = at,
                l => self.all[l as usize].next = at,
            }
            *last = at;
        }
        // a scrolled box shows its children moved by minus its offset
        let inner = if f.scroll != (0.0, 0.0) {
            let t = Mat::translate(-f.scroll.0, -f.scroll.1);
            Some(acc.map_or(t, |a| a.mul(&t)))
        } else {
            acc
        };
        for (i, c) in f.children.iter().enumerate() {
            let acc = if c.fixed { acc } else { inner };
            self.add(c, (at, i as u32), fixed, acc);
        }
    }

    /// The places of the fragments of `n`.
    fn of(&self, n: NodeId) -> impl Iterator<Item = u32> + '_ {
        let first = self.ends.get(n.index()).map(|e| e.0);
        std::iter::successors(first.filter(|&i| i != NONE), |&i| {
            Some(self.all[i as usize].next).filter(|&i| i != NONE)
        })
    }

    pub fn rects(&self, n: NodeId) -> impl Iterator<Item = &NodeRect> {
        let rects = self.of(n).map(|i| &self.all[i as usize].r);
        rects.filter(|r| r.kind != Kind::Marker)
    }

    /// The first fragment of `n` in `layout`, which was read last.
    pub fn first<'a>(&self, layout: &'a LayoutResult, n: NodeId) -> Option<&'a Fragment> {
        self.fragment(layout, self.of(n).next()?)
    }

    /// The same, but not a piece of an inline box.
    pub fn first_box<'a>(&self, layout: &'a LayoutResult, n: NodeId) -> Option<&'a Fragment> {
        let inline = |i: &u32| self.all[*i as usize].r.kind == Kind::Inline;
        self.fragment(layout, self.of(n).find(|i| !inline(i))?)
    }

    fn fragment<'a>(&self, layout: &'a LayoutResult, mut at: u32) -> Option<&'a Fragment> {
        let mut path = Vec::new();
        while at != 0 {
            let (parent, child) = self.all[at as usize].link;
            path.push(child);
            at = parent;
        }
        let mut f = layout.root.as_ref()?;
        for i in path.into_iter().rev() {
            f = f.children.get(i as usize)?;
        }
        Some(f)
    }
}
