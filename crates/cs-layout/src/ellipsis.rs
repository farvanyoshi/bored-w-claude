//! `text-overflow: ellipsis` (CSS Overflow 3) and `-webkit-line-clamp`
//! (CSS Overflow 4): ending a line that has been laid out with "…".

use std::sync::Arc;

use cs_css::style::Display;
use cs_css::ComputedStyle;
use cs_dom::NodeId;
use cs_font::ShapedGlyph;

use crate::block::{shift, ContentOut, Margin};
use crate::boxes::LBox;
use crate::fragment::{FragKind, Fragment, Line, Rect};
use crate::Ctx;

/// End the line made of `frags` with an ellipsis in the font of `b`, the
/// block container: whatever does not fit before the ellipsis, with it
/// between `left` and `right`, is hidden. `frags` uses the coordinates of the line.
pub(crate) fn end_line(
    ctx: &Ctx,
    node: Option<NodeId>,
    style: &Arc<ComputedStyle>,
    frags: &mut Vec<Fragment>,
    line: std::ops::Range<usize>,
    (left, right): (f32, f32),
    baseline: f32,
) {
    let fi = ctx.font(style);
    let run = (*ctx.shape(&fi, "…")).clone();
    let edges = frags[line.clone()]
        .iter()
        .map(|f| (f.rect.x, f.rect.right()));
    let Some((mut start, mut end)) = edges.reduce(|a, b| (a.0.min(b.0), a.1.max(b.1))) else {
        return;
    };
    let mut room = right;
    if style.rtl {
        (start, end, room) = (-end, -start, -left);
    }
    let mut cut = Cut {
        limit: if end + run.width <= room + 0.01 {
            f32::INFINITY
        } else {
            room - run.width
        },
        end: start,
        any: false,
        full: false,
        rtl: style.rtl,
    };
    cut.walk(&mut frags[line], 0.0);
    let rect = Rect::new(
        match style.rtl {
            true => -cut.end - run.width,
            false => cut.end,
        },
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

/// Places count along the line: from the left, or negative from the right.
struct Cut {
    limit: f32,
    /// Where the kept content ends.
    end: f32,
    /// Something has been kept (the first character or box always is).
    any: bool,
    /// The limit has been reached: hide the rest.
    full: bool,
    /// The line starts on the right.
    rtl: bool,
}

impl Cut {
    /// Where something between two edges ends.
    fn far(&self, left: f32, right: f32) -> f32 {
        if self.rtl {
            -left
        } else {
            right
        }
    }

    fn fits(&self, left: f32, right: f32) -> bool {
        self.far(left, right) <= self.limit + 0.01
    }

    fn walk(&mut self, frags: &mut [Fragment], ox: f32) {
        let n = frags.len();
        for i in 0..n {
            let f = &mut frags[if self.rtl { n - 1 - i } else { i }];
            if matches!(f.kind, FragKind::Placeholder(_)) {
                continue;
            }
            if self.full {
                hide(f);
                continue;
            }
            let (x, right) = (ox + f.rect.x, ox + f.rect.right());
            if self.fits(x, right) {
                (self.end, self.any) = (self.far(x, right), true);
                continue;
            }
            match &mut f.kind {
                FragKind::Text { run, text, .. } => {
                    let fits = |g: &ShapedGlyph| self.fits(x + g.x, x + g.x + g.advance);
                    let g = &run.glyphs;
                    let cluster = |i: usize| g.get(i).map(|g| g.cluster);
                    let split = |i: usize| i > 0 && i < g.len() && cluster(i) == cluster(i - 1);
                    // whole clusters only, and at least one; text that runs
                    // against the line loses its start
                    let (mut from, mut to) = (0, g.len());
                    if run.rtl == self.rtl {
                        to = g.partition_point(fits);
                        while split(to) {
                            to -= 1;
                        }
                        if to == 0 && !self.any {
                            to = g.partition_point(|g| Some(g.cluster) <= cluster(0));
                        }
                    } else {
                        from = g.partition_point(|g| !fits(g));
                        while split(from) {
                            from += 1;
                        }
                        if from == to && !self.any {
                            let last = g.last().map(|g| g.cluster);
                            from = g.partition_point(|g| Some(g.cluster) < last);
                        }
                    }
                    let base = cluster(0).unwrap_or(0);
                    let at = |i: usize| cluster(i).map_or(text.len(), |c| c - base);
                    let kept = text.get(at(from)..at(to)).unwrap_or("").to_string();
                    *text = kept;
                    run.glyphs.truncate(to);
                    run.glyphs.drain(..from);
                    let edges = run.glyphs.iter().map(|g| (g.x, g.x + g.advance));
                    let (l, r) =
                        edges
                            .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
                            .unwrap_or(if self.rtl {
                                (run.width, run.width)
                            } else {
                                (0.0, 0.0)
                            });
                    for g in &mut run.glyphs {
                        g.x -= l;
                    }
                    run.width = r - l;
                    f.rect.x += l;
                    f.rect.w = run.width;
                    self.end = self.far(x + l, x + r);
                }
                FragKind::InlineBox => {
                    self.walk(&mut f.children, x);
                    if !self.full {
                        self.end = self.far(x, right);
                    }
                }
                _ if !self.any => self.end = self.far(x, right),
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
    let mut left = 0.0;
    for i in path {
        let k = &mut kids[i];
        left = k.border[3] + k.padding[3];
        (node, style) = (k.node, k.style.clone());
        kids = &mut k.children;
    }
    end_line(
        ctx,
        node,
        &style,
        kids,
        line.kids.clone(),
        (left, line.right),
        line.baseline,
    );
    out.height = bottom;
    out.mb_pending = Margin::default();
}
