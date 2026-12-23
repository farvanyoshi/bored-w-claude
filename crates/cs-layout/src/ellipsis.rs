//! `text-overflow: ellipsis` (CSS Overflow 3) and `-webkit-line-clamp`
//! (CSS Overflow 4): ending a line that has been laid out with "…".

use std::sync::Arc;

use cs_css::style::Display;
use cs_css::ComputedStyle;
use cs_dom::NodeId;

use crate::block::{shift, ContentOut, Margin};
use crate::boxes::LBox;
use crate::fragment::{FragKind, Fragment, Line, Rect};
use crate::Ctx;

/// End the line made of `frags` with an ellipsis in the font of `b`, the
/// block container: whatever does not fit before the ellipsis, with it
/// inside `right`, is hidden. `frags` uses the coordinates of the line.
pub(crate) fn end_line(
    ctx: &Ctx,
    node: Option<NodeId>,
    style: &Arc<ComputedStyle>,
    frags: &mut Vec<Fragment>,
    line: std::ops::Range<usize>,
    right: f32,
    baseline: f32,
) {
    let fi = ctx.font(style);
    let run = (*ctx.shape(&fi, "…")).clone();
    let start = frags[line.clone()]
        .iter()
        .map(|f| f.rect.x)
        .fold(f32::INFINITY, f32::min);
    let end = frags[line.clone()]
        .iter()
        .map(|f| f.rect.right())
        .fold(f32::NEG_INFINITY, f32::max);
    if !start.is_finite() {
        return;
    }
    let mut cut = Cut {
        limit: if end + run.width <= right + 0.01 {
            f32::INFINITY
        } else {
            right - run.width
        },
        end: start,
        any: false,
        full: false,
    };
    cut.walk(&mut frags[line], 0.0);
    let rect = Rect::new(
        cut.end,
        baseline - fi.m.ascent,
        run.width,
        fi.m.ascent + fi.m.descent,
    );
    frags.push(Fragment::new(
        node,
        style.clone(),
        FragKind::Text {
            run,
            font: fi.spec.clone(),
            baseline,
            text: "…".into(),
            deco: Default::default(),
            text_node: None,
            before: None,
        },
        rect,
    ));
}

struct Cut {
    limit: f32,
    /// Where the kept content ends.
    end: f32,
    /// Something has been kept (the first character or box always is).
    any: bool,
    /// The limit has been reached: hide the rest.
    full: bool,
}

impl Cut {
    fn walk(&mut self, frags: &mut [Fragment], ox: f32) {
        for f in frags {
            if matches!(f.kind, FragKind::Placeholder(_)) {
                continue;
            }
            if self.full {
                hide(f);
                continue;
            }
            let (x, right) = (ox + f.rect.x, ox + f.rect.right());
            if right <= self.limit + 0.01 {
                (self.end, self.any) = (right, true);
                continue;
            }
            match &mut f.kind {
                FragKind::Text { run, text, .. } => {
                    let mut k = run
                        .glyphs
                        .partition_point(|g| x + g.x + g.advance <= self.limit + 0.01);
                    // whole clusters only, and at least one
                    let cluster = |i: usize| run.glyphs.get(i).map(|g| g.cluster);
                    while k > 0 && k < run.glyphs.len() && cluster(k) == cluster(k - 1) {
                        k -= 1;
                    }
                    if k == 0 && !self.any {
                        k = run
                            .glyphs
                            .partition_point(|g| Some(g.cluster) <= cluster(0));
                    }
                    if let Some(g) = run.glyphs.get(k) {
                        run.width = g.x;
                        text.truncate(g.cluster - run.glyphs[0].cluster);
                        run.glyphs.truncate(k);
                    }
                    f.rect.w = run.width;
                    self.end = x + run.width;
                }
                FragKind::InlineBox => {
                    self.walk(&mut f.children, x);
                    if !self.full {
                        self.end = right;
                    }
                }
                _ if !self.any => self.end = right,
                _ => hide(f),
            }
            (self.any, self.full) = (true, true);
        }
    }
}

/// Keep the boxes of `f` but show nothing of it.
fn hide(f: &mut Fragment) {
    f.memo = 0;
    if let FragKind::Text { run, text, .. } = &mut f.kind {
        run.glyphs.clear();
        text.clear();
    }
    if f.style.visible {
        Arc::make_mut(&mut f.style).visible = false;
    }
    for c in &mut f.children {
        hide(c);
    }
}

/// Is `f` a block box in the block formatting context of its parent?
pub(crate) fn same_flow(f: &Fragment) -> bool {
    let s = &f.style;
    matches!(f.kind, FragKind::Box)
        && matches!(s.display, Display::Block | Display::ListItem)
        && !s.is_out_of_flow()
        && !f.clip
        && !s.column_style().is_container()
}

/// The blocks around the last line to show (the one at `path`, with that
/// line's bottom at `end`) end with it when their height is `auto`, and what
/// comes after them moves up. Returns by how much.
fn shorten(kids: &mut [Fragment], path: &[usize], end: f32) -> f32 {
    let Some((&i, rest)) = path.split_first() else {
        return 0.0;
    };
    let k = &mut kids[i];
    let by = if rest.is_empty() {
        k.lines.last().map_or(0.0, |l| l.bottom - end)
    } else {
        shorten(&mut k.children, rest, end)
    };
    if !k.style.height.is_auto() || by <= 0.0 {
        return 0.0;
    }
    k.rect.h -= by;
    for f in &mut kids[i + 1..] {
        shift(f, 0.0, -by);
    }
    by
}

/// `-webkit-line-clamp: n`: when `b` has more than `n` lines (counting those
/// of the blocks in it, but not of other formatting contexts), line `n` ends
/// with an ellipsis and the box ends under it.
pub(crate) fn clamp(ctx: &Ctx, b: &LBox, out: &mut ContentOut, n: u32) {
    /// Count the lines; true once there is one after the last to show.
    fn count(
        kids: &[Fragment],
        lines: &[Line],
        y: f32,
        left: &mut u32,
        path: &mut Vec<usize>,
        at: &mut Option<(Vec<usize>, Line, f32)>,
    ) -> bool {
        for l in lines {
            if at.is_some() {
                return true;
            }
            *left -= 1;
            if *left == 0 {
                *at = Some((path.clone(), l.clone(), y + l.bottom));
            }
        }
        for (i, k) in kids.iter().enumerate() {
            if same_flow(k) {
                path.push(i);
                if count(&k.children, &k.lines, y + k.rect.y, left, path, at) {
                    return true;
                }
                path.pop();
            }
        }
        false
    }
    let (mut left, mut at) = (n.max(1), None);
    if !count(
        &out.children,
        &out.lines,
        0.0,
        &mut left,
        &mut Vec::new(),
        &mut at,
    ) {
        return;
    }
    let Some((path, line, bottom)) = at else {
        return;
    };
    shorten(&mut out.children, &path, line.bottom);
    let (mut node, mut style) = (b.node, b.style.clone());
    let mut kids = &mut out.children;
    for i in path {
        let k = &mut kids[i];
        (node, style) = (k.node, k.style.clone());
        kids = &mut k.children;
    }
    end_line(
        ctx,
        node,
        &style,
        kids,
        line.kids.clone(),
        line.right,
        line.baseline,
    );
    out.height = bottom;
    out.mb_pending = Margin::default();
}
