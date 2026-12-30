//! Laying out again after a small change.
//!
//! A [`LayoutResult`] keeps its box tree. [`relayout`](crate::relayout)
//! builds new boxes only for the elements that changed and those around
//! them. A box that is kept remembers in its [`Memo`]s what it was laid out
//! with; under the same constraints its old fragment is moved into the new
//! tree as it is.
//!
//! What a layout of a box depends on is its box tree, its [`Constraints`]
//! and little else: [`key`] names the rest and turns down the cases where
//! more matters (floats around it, lines being recorded, decorations).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

use cs_dom::{Document, NodeId};

use crate::block::{padding, Constraints, Laid, Margin, WidthMode};
use crate::boxes::{BoxKind, LBox};
use crate::fragment::{FragKind, Fragment, Rect, Reused};
use crate::{Ctx, LayoutResult};

/// The constraints of a layout, in bits.
type Key = [u32; 5];

/// Constraints that no layout has.
const NEVER: Key = [u32::MAX; 5];

/// How many layouts a box remembers: flex and grid measure an item before
/// they lay it out at its final size.
const MEMOS: usize = 3;

/// One layout of a box.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Memo {
    key: Key,
    /// The [`Fragment::memo`] of what came out, or 0 if only the sizes can
    /// be used again.
    id: u32,
    size: [f32; 3],
    margin: [f32; 4],
    mb_out: Margin,
    collapsed_through: bool,
    baselines: [Option<f32>; 3],
}

/// The boxes of a layout, for the next one. A copy of a layout has none.
#[derive(Debug, Default)]
pub(crate) struct Kept {
    pub root: Option<Box<LBox>>,
    /// The last [`Memo::id`] used.
    pub last_id: u32,
}

impl Clone for Kept {
    fn clone(&self) -> Kept {
        Kept::default()
    }
}

/// Values by number, to be taken out one by one.
pub(crate) struct Store<T> {
    at: HashMap<u32, u32, BuildHasherDefault<Spread>>,
    all: Vec<Option<T>>,
}

impl<T> Default for Store<T> {
    fn default() -> Store<T> {
        Store {
            at: HashMap::default(),
            all: Vec::new(),
        }
    }
}

impl<T> Store<T> {
    fn put(&mut self, k: u32, v: T) {
        self.at.insert(k, self.all.len() as u32);
        self.all.push(Some(v));
    }

    pub fn take(&mut self, k: u32) -> Option<T> {
        self.all[self.at.remove(&k)? as usize].take()
    }
}

/// Hashes our own numbers, which nobody can choose to collide.
#[derive(Default)]
struct Spread(u64);

impl Hasher for Spread {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.write_u32(*b as u32);
        }
    }
    fn write_u32(&mut self, n: u32) {
        self.0 = (self.0 ^ n as u64)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .rotate_left(29);
    }
}

/// The state of reuse during a layout.
#[derive(Default)]
pub(crate) struct Reuse {
    /// Old fragments by memo.
    frags: RefCell<Store<Fragment>>,
    pub last_id: Cell<u32>,
    /// Above 0: only the size of the box being laid out matters.
    measuring: Cell<u32>,
    /// A box laid out since this was reset has no content, because only
    /// its size was wanted.
    hollow: Cell<bool>,
}

/// The state [`record`] compares with.
pub(crate) struct Before {
    hollow: bool,
    abs: usize,
}

impl LBox {
    /// Forget the layouts, but not which fragments they made: what is
    /// inside those may still be used.
    pub(crate) fn invalidate(&mut self) {
        self.intrinsic.set(None);
        for m in self.memos.get_mut() {
            m.key = NEVER;
        }
    }
}

/// What the layout of `b` depends on, if it can be used again.
pub(crate) fn key(
    ctx: &Ctx,
    b: &LBox,
    c: &Constraints,
    own_bfc: bool,
    absorbed: bool,
) -> Option<Key> {
    if ctx.lines.get() > 0 || ctx.span_w.get().is_some() {
        return None;
    }
    match b.kind {
        BoxKind::Embed | BoxKind::Math => {}
        BoxKind::Block(_) if !b.children.is_empty() || b.legend.is_some() => {}
        _ => return None,
    }
    let decorated = || ctx.deco.borrow().last().is_some_and(|d| !d.is_none());
    if !b.atomic && !b.is_out_of_flow() && decorated() || ctx.is_subgrid(b) {
        return None;
    }
    let (mode, w) = match c.width {
        WidthMode::Fill(w) => (0, w),
        WidthMode::Shrink(w) => (1, w),
        WidthMode::Exact(w) => (2, w),
    };
    let opt = |v: Option<f32>| v.unwrap_or(f32::NAN).to_bits();
    let flags = mode
        | (own_bfc as u32) << 2
        | (absorbed as u32) << 3
        | (b.atomic as u32) << 4
        | (c.bfc_root as u32) << 5
        | (b.is_adapted() as u32) << 6
        | ((c.align.block_share() * 2.0) as u32) << 7
        | (c.rtl as u32) << 9
        | (c.soft as u32) << 10;
    let (cw, ch) = (c.cb_w.to_bits(), opt(c.cb_h));
    Some([flags, cw, ch, w.to_bits(), opt(c.height)])
}

/// The layout of `b` under `key`, if it is known.
#[inline(never)]
pub(crate) fn find(ctx: &Ctx, b: &LBox, c: &Constraints, key: &Key) -> Option<Laid> {
    let memos = b.memos.borrow();
    if memos.is_empty() {
        return None;
    }
    let mut frags = ctx.reuse.frags.borrow_mut();
    let known = memos.iter().find(|m| m.key == *key);
    if let Some(m) = known {
        let r = Rect::new(0.0, 0.0, m.size[0], m.size[1]);
        let frag = if let Some(mut f) = frags.take(m.id) {
            f.rel = [f.rect.x, f.rect.y, 0.0];
            f.reused = Reused::Taken;
            f.rect = r;
            f.unfinish(); // its parent may resize it
            if let Some(s) = &mut f.sticky {
                s.shift = (0.0, 0.0);
            }
            Some(f)
        } else if ctx.reuse.measuring.get() > 0 {
            ctx.reuse.hollow.set(true);
            let mut f = Fragment::new(b.node, b.style.clone(), FragKind::Box, r);
            f.border = b.style.border_width;
            f.padding = padding(&b.style, c.cb_w);
            Some(f)
        } else {
            None
        };
        if let Some(frag) = frag {
            return Some(Laid {
                frag,
                margin: m.margin,
                mb_out: m.mb_out,
                collapsed_through: m.collapsed_through,
                first_baseline: m.baselines[0],
                last_baseline: m.baselines[1],
                inline_baseline: m.baselines[2],
                content_h: m.size[2],
                again: None,
            });
        }
    }
    if ctx.reuse.measuring.get() == 0 {
        for m in memos.iter() {
            if let Some(f) = frags.take(m.id) {
                for c in f.children {
                    scatter(c, false, &HashSet::new(), &mut frags);
                }
            }
        }
    }
    None
}

/// Before the layout of a box whose result will be recorded.
pub(crate) fn before(ctx: &Ctx) -> Before {
    Before {
        hollow: ctx.reuse.hollow.replace(false),
        abs: ctx.abs.borrow().len(),
    }
}

/// Remember the layout `laid` of `b`.
#[inline(never)]
pub(crate) fn record(
    ctx: &Ctx,
    b: &LBox,
    c: &Constraints,
    key: Option<Key>,
    at: Before,
    laid: &mut Laid,
) {
    let hollow = ctx.reuse.hollow.get();
    ctx.reuse.hollow.set(hollow || at.hollow);
    let Some(key) = key else { return };
    // an absolutely positioned box is part of the fragment only when its
    // containing block is too; flex, grid and table may still resize an item
    let around = ctx.positioned.borrow();
    let item = c.bfc_root && !b.atomic && !b.is_out_of_flow();
    let own = b.node.filter(|_| item);
    let inside = |cb: Option<NodeId>| cb.is_some_and(|n| !around.contains(&n)) && cb != own;
    let whole = !hollow && ctx.abs.borrow()[at.abs..].iter().all(|a| inside(a.cb));
    let id = if whole {
        let id = ctx.reuse.last_id.get() + 1;
        ctx.reuse.last_id.set(id);
        id
    } else {
        0
    };
    laid.frag.memo = id;
    let m = Memo {
        key,
        id,
        size: [laid.frag.rect.w, laid.frag.rect.h, laid.content_h],
        margin: laid.margin,
        mb_out: laid.mb_out,
        collapsed_through: laid.collapsed_through,
        baselines: [
            laid.first_baseline,
            laid.last_baseline,
            laid.inline_baseline,
        ],
    };
    let mut memos = b.memos.borrow_mut();
    let old = memos.iter().position(|o| o.key == key);
    if let Some(i) = old.or((memos.len() >= MEMOS).then_some(0)) {
        memos.remove(i);
    }
    if memos.capacity() == 0 {
        memos.reserve_exact(1);
    }
    memos.push(m);
}

/// Run `f`, which lays out a box to learn its size. Returns whether what
/// it made has all its content.
pub(crate) fn measuring<T>(ctx: &Ctx, f: impl FnOnce() -> T) -> (T, bool) {
    let r = &ctx.reuse;
    let outer = r.hollow.replace(false);
    r.measuring.set(r.measuring.get() + 1);
    let out = f();
    r.measuring.set(r.measuring.get() - 1);
    (out, !r.hollow.replace(outer))
}

/// Collect from the old fragment `f` those that may be used again.
/// `stale` are the elements whose boxes are built again; `inside`: the
/// box around `f` is one, so anonymous boxes are too.
fn scatter(f: Fragment, inside: bool, stale: &HashSet<NodeId>, out: &mut Store<Fragment>) {
    let gone = f.node.map_or(inside, |n| stale.contains(&n));
    if f.memo != 0 && !gone {
        out.put(f.memo, f);
        return;
    }
    for c in f.children {
        scatter(c, gone, stale, out);
    }
}

/// Collect from the old box `b` the boxes of elements that are not `stale`.
pub(crate) fn dismantle(b: LBox, stale: &HashSet<NodeId>, out: &mut Store<LBox>) {
    match b.node {
        Some(n) if b.whole && !stale.contains(&n) => {
            out.put(n.0, b);
        }
        _ => {
            for c in b.children.into_iter().chain(b.legend.map(|l| *l)) {
                dismantle(c, stale, out);
            }
        }
    }
}

/// Take `old` apart for a layout in which the boxes of `changed` and their
/// ancestors are built again.
pub(crate) fn take_apart(
    old: LayoutResult,
    doc: &Document,
    changed: &HashSet<NodeId>,
) -> (Reuse, Store<LBox>) {
    let (Some(root), Some(boxes)) = (old.root, old.kept.root) else {
        return Default::default();
    };
    let mut stale = HashSet::with_capacity(changed.len() * 2);
    for &n in changed {
        let mut at = Some(n);
        while let Some(n) = at.filter(|&n| stale.insert(n)) {
            at = doc.flat_parent(n);
        }
    }
    let mut parts = Store::default();
    dismantle(*boxes, &stale, &mut parts);
    let mut frags = Store::default();
    scatter(root, true, &stale, &mut frags);
    let reuse = Reuse {
        frags: RefCell::new(frags),
        last_id: Cell::new(old.kept.last_id),
        ..Default::default()
    };
    (reuse, parts)
}

/// Give a reused fragment, now at its new place in the document, its
/// content back: that is still where it was last time.
pub(crate) fn settle(f: &mut Fragment) {
    let old = (f.rel[0], f.rel[1]);
    f.reused = Reused::Placed;
    if f.has_sticky || old != (f.rect.x, f.rect.y) {
        let (x, y) = (f.rect.x, f.rect.y);
        for c in &mut f.children {
            place(c, x, y);
        }
    }
}

/// Make the children of a reused fragment reused ones, for the caller to
/// move them.
pub(crate) fn open(f: &mut Fragment) {
    if f.reused != Reused::Taken {
        return;
    }
    f.reused = Reused::No;
    for c in &mut f.children {
        c.unfinish();
        let [x, y, base] = std::mem::replace(&mut c.rel, [c.rect.x, c.rect.y, 0.0]);
        (c.rect.x, c.rect.y) = (x, y);
        if let FragKind::Text { baseline, .. } | FragKind::Marker { baseline, .. } = &mut c.kind {
            *baseline = base;
        } else {
            c.reused = Reused::Taken;
            if let Some(s) = &mut c.sticky {
                s.shift = (0.0, 0.0);
            }
        }
    }
}

/// Put `f` and what is in it where it belongs in a parent at (`x`, `y`).
fn place(f: &mut Fragment, x: f32, y: f32) {
    f.unfinish();
    f.rect.x = x + f.rel[0];
    f.rect.y = y + f.rel[1];
    if let FragKind::Text { baseline, .. } | FragKind::Marker { baseline, .. } = &mut f.kind {
        *baseline = y + f.rel[2];
    }
    if let Some(s) = &mut f.sticky {
        s.shift = (0.0, 0.0);
    }
    let (x, y) = (f.rect.x, f.rect.y);
    for c in &mut f.children {
        place(c, x, y);
    }
}
