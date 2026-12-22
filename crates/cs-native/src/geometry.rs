//! Where each element's fragments are, gathered once per layout so that a
//! script reading the geometry of many elements does not walk the whole
//! fragment tree for each one.

use std::collections::HashMap;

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
    pub text: bool,
}

#[derive(Default)]
pub struct Geometry {
    rects: HashMap<NodeId, Vec<NodeRect>>,
    /// Per fragment in preorder: its parent's place here and its index
    /// among the parent's children.
    links: Vec<(u32, u32)>,
    first: HashMap<NodeId, u32>,
}

impl Geometry {
    pub fn new(layout: &LayoutResult) -> Geometry {
        let mut g = Geometry::default();
        if let Some(root) = &layout.root {
            g.add(root, (0, 0), false, None);
        }
        g
    }

    fn add(&mut self, f: &Fragment, link: (u32, u32), fixed: bool, acc: Option<Mat>) {
        let at = self.links.len() as u32;
        self.links.push(link);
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
        if let Some(n) = f.node {
            self.first.entry(n).or_insert(at);
            if !matches!(f.kind, FragKind::Marker { .. }) {
                let rect = match acc {
                    None => [f.rect.x, f.rect.y, f.rect.w, f.rect.h],
                    Some(m) => {
                        let (x0, y0, x1, y1) = m.bounds(f.rect.x, f.rect.y, f.rect.w, f.rect.h);
                        [x0, y0, x1 - x0, y1 - y0]
                    }
                };
                self.rects.entry(n).or_default().push(NodeRect {
                    rect,
                    fixed,
                    text: matches!(f.kind, FragKind::Text { .. }),
                });
            }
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

    pub fn rects(&self, n: NodeId) -> &[NodeRect] {
        self.rects.get(&n).map_or(&[], Vec::as_slice)
    }

    /// The first fragment of `n` in `layout`, which this was made from.
    pub fn first<'a>(&self, layout: &'a LayoutResult, n: NodeId) -> Option<&'a Fragment> {
        let mut at = *self.first.get(&n)?;
        let mut path = Vec::new();
        while at != 0 {
            let (parent, child) = self.links[at as usize];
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
