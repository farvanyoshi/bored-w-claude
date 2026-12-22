//! Geometry for `IntersectionObserver` and `ResizeObserver`: one walk of
//! the layout measures every observed element ([`n_measure`]), then
//! `dom.js` asks about each target. The tab runs the observers after a
//! layout, when the page's geometry changed ([`Schedule`]).

use std::collections::HashMap;
use std::time::Instant;

use cs_css::transform::Mat;
use cs_dom::NodeId;
use cs_layout::{FragKind, Fragment, Xf};
use kelp::{Call, JsResult, Value, Vm};

use super::natives::{arg_node, flush, node_of, nums};
use super::{host, Js, FRAME};

/// `[left, top, right, bottom]` in CSS px, relative to the viewport.
type Edges = [f64; 4];

/// `ResizeObserver` rounds in one frame; a page that needs more gets the
/// rest in the next one.
const MAX_RESIZE_ROUNDS: usize = 64;
/// Observers called per round (each is a task of its own).
const MAX_NOTIFICATIONS: usize = 10_000;

/// A box between a target and the page that clips it or is somebody's root.
struct Link {
    node: Option<NodeId>,
    rect: Edges,
    clips: bool,
    scrolls: bool,
    up: Option<usize>,
}

struct Measured {
    rect: Edges,
    /// From a box of its own, not only from its text.
    boxed: bool,
    /// The innermost link around it.
    link: Option<usize>,
    /// `[content width, content height, padding left, padding top, border
    /// box width, border box height]`
    size: [f64; 6],
}

#[derive(Default)]
pub(crate) struct Geometry {
    active: bool,
    dirty: bool,
    targets: HashMap<NodeId, Measured>,
    /// Observers' root elements.
    roots: HashMap<NodeId, Option<usize>>,
    links: Vec<Link>,
}

impl Geometry {
    /// Does anything observe, and does it wait for its first report?
    pub fn wanted(&self) -> (bool, bool) {
        (self.active, self.active && self.dirty)
    }
}

/// What a page's geometry depends on: layouts and inner scrolls so far,
/// the scroll position and the viewport.
pub(crate) type Key = (u64, [f32; 4]);

/// When the tab should run a page's observers.
#[derive(Default)]
pub(crate) struct Schedule {
    pub active: bool,
    pub dirty: bool,
    seen: Option<Key>,
    last: Option<Instant>,
}

impl Schedule {
    /// When observers are due with the geometry `now`: at most once per
    /// frame, so that observers that keep changing the page can't spin.
    pub fn due(&self, now: Key) -> Option<Instant> {
        (self.active && (self.dirty || self.seen != Some(now)))
            .then(|| self.last.map_or_else(Instant::now, |t| t + FRAME))
    }
}

struct Walk<'a> {
    g: &'a mut Geometry,
    scroll: (f32, f32),
    /// `<html>` and `<body>`: their overflow is the viewport's.
    viewport: [Option<NodeId>; 2],
}

impl Walk<'_> {
    fn edges(&self, r: cs_layout::Rect, acc: Option<Mat>, fixed: bool) -> Edges {
        let (x, y, w, h) = match acc {
            None => (r.x, r.y, r.w, r.h),
            Some(m) => {
                let (x0, y0, x1, y1) = m.bounds(r.x, r.y, r.w, r.h);
                (x0, y0, x1 - x0, y1 - y0)
            }
        };
        let (dx, dy) = if fixed { (0.0, 0.0) } else { self.scroll };
        let (x, y) = ((x - dx) as f64, (y - dy) as f64);
        [x, y, x + w as f64, y + h as f64]
    }

    /// Coordinates work as in `fragment_rects` (natives.rs).
    fn rec(&mut self, f: &Fragment, fixed: bool, acc: Option<Mat>, link: Option<usize>) {
        let fixed = fixed || f.fixed;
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
        let mut inner = link;
        let text = matches!(f.kind, FragKind::Text { .. });
        if let (Some(n), false) = (f.node, matches!(f.kind, FragKind::Marker { .. })) {
            if self.g.targets.contains_key(&n) {
                let rect = self.edges(f.rect, acc, fixed);
                self.target(n, f, rect, text, link);
            }
            let root = self.g.roots.get(&n) == Some(&None);
            let clips = f.clip && !self.viewport.contains(&Some(n));
            if !text && (clips || root) {
                let r = if clips { f.padding_box() } else { f.rect };
                inner = Some(self.g.links.len());
                self.g.links.push(Link {
                    node: f.node,
                    rect: self.edges(r, acc, fixed),
                    clips,
                    scrolls: f.is_scroll_container(),
                    up: link,
                });
                if root {
                    self.g.roots.insert(n, inner);
                }
            }
        }
        let cacc = if f.scroll != (0.0, 0.0) {
            let t = Mat::translate(-f.scroll.0, -f.scroll.1);
            Some(acc.map_or(t, |a| a.mul(&t)))
        } else {
            acc
        };
        for c in &f.children {
            // a fixed box isn't clipped or moved by scrolled ancestors
            if c.fixed && !fixed {
                self.rec(c, true, acc, None);
            } else {
                self.rec(c, fixed, cacc, inner);
            }
        }
    }

    fn target(&mut self, n: NodeId, f: &Fragment, r: Edges, text: bool, link: Option<usize>) {
        let Some(t) = self.g.targets.get_mut(&n) else {
            return;
        };
        let first = t.rect[0].is_nan();
        if first || (!text && !t.boxed) {
            t.rect = r;
            t.boxed = !text;
            t.link = link;
            t.size = match f.kind {
                // inline boxes have no size of their own
                FragKind::Text { .. } | FragKind::InlineBox => [0.0; 6],
                FragKind::SvgShape => {
                    let (w, h) = (f.rect.w as f64, f.rect.h as f64);
                    [w, h, 0.0, 0.0, w, h]
                }
                _ => {
                    let p = f.padding_box();
                    let b = f.box_rect();
                    [
                        (p.w - f.padding[1] - f.padding[3]).max(0.0) as f64,
                        (p.h - f.padding[0] - f.padding[2]).max(0.0) as f64,
                        f.padding[3] as f64,
                        f.padding[0] as f64,
                        b.w as f64,
                        b.h as f64,
                    ]
                }
            };
        } else if text != t.boxed {
            t.rect = [
                t.rect[0].min(r[0]),
                t.rect[1].min(r[1]),
                t.rect[2].max(r[2]),
                t.rect[3].max(r[3]),
            ];
        }
    }
}

/// `watchGeometry(active, dirty)`: is anything observed, and does it wait
/// for its first report?
pub(super) fn n_watch(vm: &mut Vm, c: &Call) -> JsResult {
    let on = |i: usize| matches!(c.arg(i), Value::Bool(true));
    let g = &mut host(vm).geometry;
    g.active = on(0);
    g.dirty |= on(1);
    Ok(Value::Undefined)
}

fn node_list(vm: &mut Vm, v: &Value) -> Result<Vec<NodeId>, Value> {
    let mut out = Vec::new();
    for i in 0..vm.length_of(v)? {
        let e = vm.get_elem(v, &Value::Num(i as f64))?;
        out.extend(node_of(vm, &e));
    }
    Ok(out)
}

/// `measure(targets, roots)`: lay the page out and measure them for
/// `boxSize` and `intersect`.
pub(super) fn n_measure(vm: &mut Vm, c: &Call) -> JsResult {
    let targets = node_list(vm, &c.arg(0))?;
    let roots = node_list(vm, &c.arg(1))?;
    flush(vm);
    let st = host(vm);
    let Some(page) = st.page.as_ref() else {
        return Ok(Value::Undefined);
    };
    let g = &mut st.geometry;
    g.links.clear();
    g.roots = roots.into_iter().map(|n| (n, None)).collect();
    g.targets = targets
        .into_iter()
        .map(|n| {
            let m = Measured {
                rect: [f64::NAN; 4],
                boxed: false,
                link: None,
                size: [0.0; 6],
            };
            (n, m)
        })
        .collect();
    let mut w = Walk {
        g,
        scroll: (page.scroll_x, page.scroll_y),
        viewport: [page.doc.document_element(), page.doc.body()],
    };
    if let Some(r) = &page.layout.root {
        w.rec(r, false, None, None);
    }
    Ok(Value::Undefined)
}

/// `boxSize(target)`: [`Measured::size`] and the depth in the tree.
pub(super) fn n_box_size(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let st = host(vm);
    let size = st.geometry.targets.get(&n).map_or([0.0; 6], |m| m.size);
    let depth = st.page.as_ref().map_or(0, |p| p.doc.ancestors(n).count());
    let mut v = size.to_vec();
    v.push(depth as f64);
    Ok(nums(vm, &v))
}

/// `[px, %]` for each of top, right, bottom, left.
fn margins(vm: &mut Vm, v: &Value) -> Result<[f64; 8], Value> {
    let mut out = [0.0; 8];
    for (i, o) in out.iter_mut().enumerate() {
        let x = vm.get_elem(v, &Value::Num(i as f64))?;
        *o = vm.to_number(&x)?;
    }
    Ok(out)
}

fn expand(r: Edges, m: &[f64; 8]) -> Edges {
    let (w, h) = (r[2] - r[0], r[3] - r[1]);
    let by = |i: usize, of: f64| m[2 * i] + m[2 * i + 1] * of / 100.0;
    [
        r[0] - by(3, w),
        r[1] - by(0, h),
        r[2] + by(1, w),
        r[3] + by(2, h),
    ]
}

/// The overlap, also of zero size when the edges touch.
fn overlap(a: Edges, b: Edges) -> Option<Edges> {
    let r = [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ];
    (r[0] <= r[2] && r[1] <= r[3]).then_some(r)
}

/// `intersect(target, root, rootMargin, scrollMargin)`: `[intersects,
/// target rect, intersection rect, root rect]`, rects as x, y, width,
/// height; `root` null is the viewport.
pub(super) fn n_intersect(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let root = node_of(vm, &c.arg(1));
    let root_margin = margins(vm, &c.arg(2))?;
    let scroll_margin = margins(vm, &c.arg(3))?;
    let st = host(vm);
    let (vw, vh) = st.env.as_ref().map_or((0.0, 0.0), |e| (e.vw, e.vh));
    let g = &st.geometry;
    let root_rect = match root {
        None => [0.0, 0.0, vw as f64, vh as f64],
        Some(r) => match g.roots.get(&r) {
            Some(&Some(i)) => g.links[i].rect,
            _ => [0.0; 4],
        },
    };
    let bounds = expand(root_rect, &root_margin);
    // all zero for a target without a box or not inside the root
    let (mut target, mut shown) = ([0.0; 4], [0.0; 4]);
    let mut hit = None;
    if let Some(m) = g.targets.get(&n).filter(|m| !m.rect[0].is_nan()) {
        let mut seen = Some(m.rect);
        let mut at = m.link;
        let mut inside = root.is_none();
        while let Some(l) = at.map(|i| &g.links[i]) {
            if root.is_some() && l.node == root {
                inside = true;
                break;
            }
            if l.clips {
                let r = if l.scrolls {
                    expand(l.rect, &scroll_margin)
                } else {
                    l.rect
                };
                seen = seen.and_then(|s| overlap(s, r));
            }
            at = l.up;
        }
        if inside {
            (target, shown) = (m.rect, bounds);
            hit = seen.and_then(|s| overlap(s, bounds));
        }
    }
    let mut v = vec![hit.is_some() as u8 as f64];
    for r in [target, hit.unwrap_or_default(), shown] {
        v.extend([r[0], r[1], r[2] - r[0], r[3] - r[1]]);
    }
    Ok(nums(vm, &v))
}

impl Js {
    fn number(&mut self, f: kelp::ObjRef, args: &[Value], what: &str) -> f64 {
        match self.call_hook(Value::Obj(f), args, what) {
            Some(Value::Num(n)) => n,
            _ => -1.0,
        }
    }

    fn notify_observers(&mut self) {
        let f = self.hooks.notify_observer;
        for _ in 0..MAX_NOTIFICATIONS {
            if self.number(f, &[], "observer") <= 0.0 {
                break;
            }
        }
    }

    /// The observer steps of a frame, with `now` as the page's geometry:
    /// resize observers until none has news about a deeper element than
    /// the round before, then intersection observers.
    pub fn run_observers(&mut self, now: Key) {
        self.observers.seen = Some(now);
        self.observers.last = Some(Instant::now());
        host(&mut self.vm).geometry.dirty = false;
        let budget = Instant::now() + super::task_budget();
        let mut depth = -1.0;
        for round in 0..=MAX_RESIZE_ROUNDS {
            let f = self.hooks.gather_resizes;
            let d = self.number(f, &[Value::Num(depth)], "ResizeObserver");
            if d == -1.0 {
                break;
            }
            if d == -2.0 || round == MAX_RESIZE_ROUNDS || Instant::now() > budget {
                let f = Value::Obj(self.hooks.resize_loop_error);
                self.call_hook(f, &[], "ResizeObserver");
                // what is left is reported in the next frame
                host(&mut self.vm).geometry.dirty = true;
                break;
            }
            self.notify_observers();
            depth = d;
        }
        let f = Value::Obj(self.hooks.gather_intersections);
        self.call_hook(f, &[], "IntersectionObserver");
        self.notify_observers();
    }
}
