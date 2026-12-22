//! `position: sticky` (CSS Positioned Layout 3, section 3.4).
//!
//! Layout puts a sticky box where `position: static` would. [`update`] then
//! moves it, with everything inside, so that it stays within its insets of
//! the visible part of the nearest scroll container (or the page) without
//! leaving its containing block. The embedder runs it after every layout
//! and scroll through [`crate::LayoutResult::set_page_scroll`] and
//! `apply_scroll`, so painting, hit testing and boxes need no special case.

use cs_css::style::{Display, Position};
use cs_css::ComputedStyle;

use crate::fragment::{FragKind, Fragment, Rect};

/// What a sticky fragment remembers.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sticky {
    /// Its margins, which must stay inside the containing block too.
    margin: [f32; 4],
    /// How far it is moved from its static position now.
    pub shift: (f32, f32),
}

impl Sticky {
    /// The record for a box of style `s`, if it is sticky.
    pub(crate) fn of(s: &ComputedStyle, cb_w: f32) -> Option<Box<Sticky>> {
        (s.position == Position::Sticky).then(|| {
            Box::new(Sticky {
                margin: crate::block::margins(s, cb_w).map(|m| m.unwrap_or(0.0)),
                shift: (0.0, 0.0),
            })
        })
    }
}

/// Mark the fragments with a sticky box in their subtree, so that `update`
/// visits nothing else. Returns whether `f` is one.
pub(crate) fn mark(f: &mut Fragment) -> bool {
    let mut any = f.sticky.is_some();
    for c in &mut f.children {
        any |= mark(c);
    }
    f.has_sticky = any;
    any
}

/// The part of a scroll container that shows, and the block a sticky box
/// must stay in (both in layout coordinates).
#[derive(Clone, Copy)]
struct Around {
    view: Rect,
    cb: Rect,
}

/// Move every sticky box to where it belongs when the page shows `view`.
pub(crate) fn update(root: &mut Fragment, view: Rect) {
    if root.has_sticky {
        children(root, Around { view, cb: view });
    }
}

fn inset(r: Rect, e: &[f32; 4]) -> Rect {
    Rect::new(
        r.x + e[3],
        r.y + e[0],
        (r.w - e[1] - e[3]).max(0.0),
        (r.h - e[0] - e[2]).max(0.0),
    )
}

fn children(f: &mut Fragment, mut a: Around) {
    // table rows, row groups and inline boxes are not containing blocks
    if matches!(f.kind, FragKind::Box)
        && !matches!(
            f.style.display,
            Display::TableRow
                | Display::TableRowGroup
                | Display::TableHeaderGroup
                | Display::TableFooterGroup
        )
    {
        a.cb = inset(f.padding_box(), &f.padding);
        if f.is_scroll_container() {
            a.view = a.cb;
            a.view.translate(f.scroll.0, f.scroll.1);
            // a scroll container's own content may use all it scrolls over
            if f.children.iter().any(|c| c.sticky.is_some()) {
                a.cb = inset(f.scrollable_overflow(), &f.padding);
            }
        }
    }
    for c in &mut f.children {
        if !c.has_sticky {
            continue;
        }
        if c.sticky.is_some() {
            stick(c, &a);
        }
        let mut a = a;
        if c.fixed {
            (a.view.x, a.view.y) = (0.0, 0.0);
        }
        children(c, a);
    }
}

/// The shift along one axis: the box and its containing block are the
/// intervals `b` and `cb` (without the box's margins), `v` is the view and
/// `ins` the insets at its start and end.
fn axis(b: (f32, f32), cb: (f32, f32), v: (f32, f32), ins: (Option<f32>, Option<f32>)) -> f32 {
    let mut d = 0.0;
    let start = ins.0.map(|i| v.0 + i);
    if let Some(i) = ins.1 {
        // the start inset wins when both cannot hold
        let end = (v.1 - i).max(start.map_or(f32::MIN, |s| s + b.1 - b.0));
        d += (end - b.1).min(0.0).max((cb.0 - b.0).min(0.0));
    }
    if let Some(s) = start {
        d += (s - b.0).max(0.0).min((cb.1 - b.1).max(0.0));
    }
    // 1/64 px steps, so that moving back and forth adds no rounding error
    (d * 64.0).round() / 64.0
}

fn stick(f: &mut Fragment, a: &Around) {
    let Some(st) = f.sticky.as_deref().copied() else {
        return;
    };
    let mut r = f.rect;
    r.translate(-st.shift.0, -st.shift.1);
    let (m, v) = (&st.margin, &a.view);
    let ins = |i: usize, basis: f32| f.style.inset[i].resolve(basis);
    let shift = (
        axis(
            (r.x, r.right()),
            (a.cb.x + m[3], a.cb.right() - m[1]),
            (v.x, v.right()),
            (ins(3, v.w), ins(1, v.w)),
        ),
        axis(
            (r.y, r.bottom()),
            (a.cb.y + m[0], a.cb.bottom() - m[2]),
            (v.y, v.bottom()),
            (ins(0, v.h), ins(2, v.h)),
        ),
    );
    if shift != st.shift && shift.0.is_finite() && shift.1.is_finite() {
        // fixed boxes inside do not move with it
        f.translate(shift.0 - st.shift.0, shift.1 - st.shift.1);
        if let Some(s) = &mut f.sticky {
            s.shift = shift;
        }
    }
}
