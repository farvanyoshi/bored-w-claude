//! MathML Core basics (audit A4-W7). A `<math>` root is one replaced-like
//! box (`BoxKind::Math`); this module lays out its element subtree
//! itself and hands back fragments for every element, plus one
//! [`SvgScene`] for what is drawn as lines (fraction rules, radicals).
//!
//! There is no OpenType MATH table reader: every constant is a heuristic
//! from the font's ascent, x-height and rule thickness (or a TeX-like
//! fraction of the em). What is laid out:
//!
//! * token elements (`mi`, `mn`, `mo`, `mtext`, `ms`) from their glyphs'
//!   ink extents, as Chromium does (an `x` at 16px is about 9 x 8);
//! * `mrow`, and everything unknown as an `mrow`;
//! * `mfrac` (numerator over denominator with a rule), `msup`, `msub`,
//!   `msubsup`, `msqrt` (the radical is drawn as lines), `mspace`;
//! * `mroot` (the index sits in the radical's upper left);
//! * `mo` spacing: `lspace`/`rspace`, else a small operator table;
//! * stretchy fences (`( ) [ ] { } | ‖ ⟨ ⟩ ⌈ ⌉ ⌊ ⌋`) in a row with taller
//!   content stretch vertically, symmetric about the math axis; with no
//!   MATH table to pick glyph variants from they are drawn as strokes.
//!
//! * `mtable`/`mtr`/`mtd`: a grid, columns as wide as their widest cell,
//!   cells centred and on a shared baseline unless `columnalign`/`rowalign`
//!   say otherwise, the table centred on the math axis;
//!   `columnspacing`/`rowspacing` (first value only); solid
//!   `columnlines`/`rowlines`/`frame` with `framespacing`;
//! * `munder`, `mover`, `munderover`: scripts centred under or over the
//!   base; `accent`/`accentunder` keep the script at full size and tight;
//!   outside display style, those on a `movablelimits` operator are laid
//!   out as `msub`/`msup`/`msubsup`.
//!
//! Not done: horizontal stretching (accents, arrows), large operators,
//! dashed table lines, `mmultiscripts`, `menclose`, `mpadded`/`mphantom`
//! effects, `mathvariant`, `dir=rtl`, margins on math elements.

use std::sync::Arc;

use cs_css::style::math_italic;
use cs_css::{Color, ComputedStyle};
use cs_dom::{NodeData, NodeId};
use cs_font::{FontSpec, ShapedRun};

use crate::fragment::{FragKind, Fragment, Rect};
use crate::svg::{SvgFill, SvgItem, SvgScene};
use crate::{Ctx, Decoration, FontInfo};

/// Script size relative to its base (`script-percent-scale-down`).
const SCRIPT_SCALE: f32 = 0.71;
/// 5/18 em, `thickmathspace`.
const THICK: f32 = 5.0 / 18.0;
const MEDIUM: f32 = 4.0 / 18.0;
const THIN: f32 = 3.0 / 18.0;
/// Recursion limit (a hostile page can nest elements deeply).
const MAX_DEPTH: usize = 128;
/// Elements laid out per math root.
const MAX_ELEMENTS: usize = 20_000;

pub(crate) struct MathOut {
    pub w: f32,
    pub asc: f32,
    pub desc: f32,
    /// Fragments for the element subtree, relative to the root's content
    /// box (the root itself excluded), then the scene of lines.
    pub frags: Vec<Fragment>,
}

/// A laid-out element, before it is placed.
struct M {
    node: NodeId,
    style: Arc<ComputedStyle>,
    /// Border-box size; `asc` is above the baseline (padding and border
    /// included), `desc` below.
    w: f32,
    asc: f32,
    desc: f32,
    border: [f32; 4],
    padding: [f32; 4],
    kind: MK,
}

enum MK {
    /// Children left to right on a shared baseline.
    Row(Vec<M>),
    Token {
        run: Arc<ShapedRun>,
        font: Arc<FontSpec>,
        text: String,
        text_node: Option<NodeId>,
        /// Space before the glyphs (`mo`'s lspace).
        lead: f32,
        w: f32,
        asc: f32,
        desc: f32,
        /// A stretchy `mo`: its character and the font's math axis.
        stretch: Option<(char, f32)>,
    },
    /// A stretched fence, drawn as strokes in the glyph box `lead` in
    /// from the left.
    Fence {
        ch: char,
        lead: f32,
        w: f32,
        asc: f32,
        desc: f32,
    },
    Space,
    Frac {
        num: Box<M>,
        den: Box<M>,
        /// Shifts of the two baselines (up is positive) and the rule.
        up: f32,
        down: f32,
        axis: f32,
        rule: f32,
    },
    /// Parts placed by hand (`mtable`, `mtr`, `munder`, `mover`): each is
    /// (part, x from the content's left, baseline shift down). Then table
    /// lines: [x, y below the baseline, width, height].
    Stack(Vec<(M, f32, f32)>, Vec<[f32; 4]>),
    Scripts {
        base: Box<M>,
        sub: Option<(Box<M>, f32)>,
        sup: Option<(Box<M>, f32)>,
    },
    /// `msqrt` and `mroot`: `lead` is the room an index takes before the
    /// radical sign; the index is at (x from the left, baseline raise).
    Sqrt {
        content: Box<M>,
        sign: f32,
        rule: f32,
        gap: f32,
        lead: f32,
        index: Option<(Box<M>, f32, f32)>,
    },
}

#[derive(Clone, Copy)]
struct Env {
    /// Font-size factor of scripts so far.
    scale: f32,
    displaystyle: bool,
    depth: usize,
}

struct Lay<'c, 'a> {
    ctx: &'c Ctx<'a>,
    count: usize,
}

/// Lay out the `<math>` root `root` (all of its descendants).
pub(crate) fn layout_root(ctx: &Ctx, root: NodeId, style: &Arc<ComputedStyle>) -> MathOut {
    let mut lay = Lay { ctx, count: 0 };
    let env = Env {
        scale: 1.0,
        displaystyle: ctx
            .doc
            .attr(root, "display")
            .is_some_and(|v| v.eq_ignore_ascii_case("block")),
        depth: 0,
    };
    let kids = lay.children(root, env);
    let (w, asc, desc, placed) = row(kids);
    let mut frags = Vec::new();
    let mut items = Vec::new();
    for (m, dx) in placed {
        let mut f = emit(&m, dx, asc, &mut items);
        relativize(&mut f, 0.0, 0.0);
        frags.push(f);
    }
    if !items.is_empty() {
        let scene = SvgScene {
            width: w,
            height: asc + desc,
            clip: false,
            items,
            layers: Vec::new(),
        };
        frags.push(Fragment::new(
            None,
            style.clone(),
            FragKind::Svg(Arc::new(scene)),
            Rect::new(0.0, 0.0, w, asc + desc),
        ));
    }
    MathOut {
        w,
        asc,
        desc,
        frags,
    }
}

/// Place children in a row: (width, ascent, descent, children with x).
fn row(kids: Vec<M>) -> (f32, f32, f32, Vec<(M, f32)>) {
    let (mut x, mut asc, mut desc) = (0.0f32, 0.0f32, 0.0f32);
    let mut out = Vec::with_capacity(kids.len());
    for k in kids {
        asc = asc.max(k.asc);
        desc = desc.max(k.desc);
        let at = x;
        x += k.w;
        out.push((k, at));
    }
    (x, asc, desc, out)
}

/// Fragment of `m` with its border box's top left at (x, baseline - asc),
/// where `base` is the baseline's y in the root's content box.
fn emit(m: &M, x: f32, base: f32, items: &mut Vec<SvgItem>) -> Fragment {
    let y = base - m.asc;
    let mut f = Fragment::new(
        Some(m.node),
        m.style.clone(),
        FragKind::Box,
        Rect::new(x, y, m.w, m.asc + m.desc),
    );
    f.border = m.border;
    f.padding = m.padding;
    let ix = x + m.border[3] + m.padding[3];
    let color = m.style.color;
    match &m.kind {
        MK::Row(kids) => {
            let mut at = ix;
            for k in kids {
                f.children.push(emit(k, at, base, items));
                at += k.w;
            }
        }
        MK::Token {
            run,
            font,
            text,
            text_node,
            lead,
            w,
            asc,
            desc,
            ..
        } => {
            let bx = ix + lead;
            let rect = Rect::new(bx, base - asc, *w, asc + desc);
            f.children.push(Fragment::new(
                Some(m.node),
                m.style.clone(),
                FragKind::Text {
                    run: (**run).clone(),
                    font: font.clone(),
                    baseline: base,
                    text: text.clone(),
                    deco: Decoration::default(),
                    text_node: *text_node,
                    before: None,
                },
                rect,
            ));
        }
        MK::Fence {
            ch,
            lead,
            w,
            asc,
            desc,
        } => {
            let t = (m.style.font_size * 0.07).max(1.0);
            items.push(SvgItem {
                polys: fence_polys(*ch, ix + lead, base - asc, *w, asc + desc, t),
                evenodd: false,
                paint: SvgFill::Solid(color),
                clips: Vec::new(),
            });
        }
        MK::Space => {}
        MK::Stack(parts, rules) => {
            for (k, dx, dy) in parts {
                f.children.push(emit(k, ix + dx, base + dy, items));
            }
            for &[x, y, w, h] in rules {
                items.push(rect_item(ix + x, base + y, w, h, color));
            }
        }
        MK::Frac {
            num,
            den,
            up,
            down,
            axis,
            rule,
        } => {
            let inner = m.w - m.border[1] - m.border[3] - m.padding[1] - m.padding[3];
            let nx = ix + (inner - num.w) / 2.0;
            let dx = ix + (inner - den.w) / 2.0;
            f.children.push(emit(num, nx, base - up, items));
            f.children.push(emit(den, dx, base + down, items));
            if *rule > 0.0 {
                let top = base - axis - rule / 2.0;
                items.push(rect_item(ix, top, inner, *rule, color));
            }
        }
        MK::Scripts { base: b, sub, sup } => {
            f.children.push(emit(b, ix, base, items));
            let sx = ix + b.w;
            if let Some((s, down)) = sub {
                f.children.push(emit(s, sx, base + down, items));
            }
            if let Some((s, up)) = sup {
                f.children.push(emit(s, sx, base - up, items));
            }
        }
        MK::Sqrt {
            content,
            sign,
            rule,
            gap,
            lead,
            index,
        } => {
            let ix = ix + lead;
            if let Some((idx, x, raise)) = index {
                f.children.push(emit(
                    idx,
                    x + m.border[3] + m.padding[3],
                    base - raise,
                    items,
                ));
            }
            f.children.push(emit(content, ix + sign, base, items));
            let top = base - content.asc - gap - rule;
            let bottom = base + content.desc;
            let h = bottom - top;
            // the tick, the long stroke down, the stroke up to the bar
            let pts = [
                (ix + sign * 0.05, top + h * 0.60),
                (ix + sign * 0.22, top + h * 0.53),
                (ix + sign * 0.50, bottom - rule * 0.5),
                (ix + sign, top + rule * 0.5),
                (ix + sign + content.w, top + rule * 0.5),
            ];
            let widths = [rule * 0.8, rule * 0.8, rule * 1.6, *rule, *rule];
            let mut polys = Vec::new();
            for i in 0..4 {
                polys.push(segment(pts[i], pts[i + 1], widths[i], i == 3));
            }
            items.push(SvgItem {
                polys,
                evenodd: false,
                paint: SvgFill::Solid(color),
                clips: Vec::new(),
            });
        }
    }
    f
}

/// `emit` works in the root's coordinates; fragments want each box's
/// position relative to its parent (as `absolutize` expects).
fn relativize(f: &mut Fragment, px: f32, py: f32) {
    let (x, y) = (f.rect.x, f.rect.y);
    for c in &mut f.children {
        relativize(c, x, y);
    }
    f.rect.x -= px;
    f.rect.y -= py;
    if let FragKind::Text { baseline, .. } = &mut f.kind {
        *baseline -= py;
    }
}

fn rect_item(x: f32, y: f32, w: f32, h: f32, color: Color) -> SvgItem {
    SvgItem {
        polys: vec![vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)]],
        evenodd: false,
        paint: SvgFill::Solid(color),
        clips: Vec::new(),
    }
}

/// A line segment of width `wd` as a polygon, always wound the same way
/// (so overlaps add up under the non-zero rule). `square` extends the
/// end by half the width (a mitre against the bar).
fn segment(a: (f32, f32), b: (f32, f32), wd: f32, square: bool) -> Vec<(f32, f32)> {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = (dx * dx + dy * dy).sqrt().max(1e-4);
    let (ux, uy) = (dx / len, dy / len);
    let (nx, ny) = (-uy * wd / 2.0, ux * wd / 2.0);
    let ext = if square { wd / 2.0 } else { 0.0 };
    let b = (b.0 + ux * ext, b.1 + uy * ext);
    let mut p = vec![
        (a.0 + nx, a.1 + ny),
        (b.0 + nx, b.1 + ny),
        (b.0 - nx, b.1 - ny),
        (a.0 - nx, a.1 - ny),
    ];
    let mut area = 0.0;
    for i in 0..4 {
        let (p0, p1) = (p[i], p[(i + 1) % 4]);
        area += p0.0 * p1.1 - p1.0 * p0.1;
    }
    if area < 0.0 {
        p.reverse();
    }
    p
}

impl Lay<'_, '_> {
    fn eff_style(&self, el: NodeId, scale: f32) -> Option<Arc<ComputedStyle>> {
        let s = self.ctx.styles.get(el)?;
        if (scale - 1.0).abs() < 1e-4 {
            return Some(s.clone());
        }
        let mut c = (**s).clone();
        c.font_size *= scale;
        Some(Arc::new(c))
    }

    /// Laid-out element children that are rendered.
    fn children(&mut self, el: NodeId, env: Env) -> Vec<M> {
        let kids: Vec<NodeId> = self
            .ctx
            .doc
            .flat_element_children(el)
            .filter(|&c| {
                self.ctx
                    .styles
                    .get(c)
                    .is_some_and(|s| s.display != cs_css::style::Display::None)
            })
            .collect();
        let n = kids.len();
        let mut out = Vec::with_capacity(n);
        for (i, k) in kids.into_iter().enumerate() {
            if let Some(m) = self.element(k, env, (i, n)) {
                out.push(m);
            }
        }
        stretch_fences(&mut out);
        out
    }

    fn inferred_row(&mut self, el: NodeId, style: Arc<ComputedStyle>, env: Env) -> M {
        let kids = self.children(el, env);
        let (w, asc, desc) = row_dims(&kids);
        wrap(el, style, MK::Row(kids), w, asc, desc)
    }

    /// `pos` is (index among rendered siblings, their count).
    fn element(&mut self, el: NodeId, env: Env, pos: (usize, usize)) -> Option<M> {
        self.count += 1;
        if env.depth >= MAX_DEPTH || self.count > MAX_ELEMENTS {
            return None;
        }
        cs_mem::check();
        let style = self.eff_style(el, env.scale)?;
        let tag = self.ctx.doc.tag(el).unwrap_or("");
        let env1 = Env {
            depth: env.depth + 1,
            ..env
        };
        let fi = self.ctx.font(&style);
        let em = style.font_size;
        let m = match tag {
            "mi" | "mn" | "mo" | "mtext" | "ms" => self.token(el, &style, &fi, tag, env, pos),
            "mspace" => {
                let a = |n: &str| self.ctx.doc.attr(el, n).and_then(|v| length(v, em, &fi));
                let w = a("width").unwrap_or(0.0).max(0.0);
                let h = a("height").unwrap_or(0.0).max(0.0);
                let d = a("depth").unwrap_or(0.0).max(0.0);
                wrap(el, style, MK::Space, w, h, d)
            }
            "mfrac" if self.nonempty_children(el) >= 2 => self.frac(el, style, &fi, env1),
            "msup" | "msub" | "msubsup" if self.nonempty_children(el) >= 2 => {
                self.scripts(el, style, &fi, tag, env1)
            }
            "mtable" => self.table(el, style, &fi, env1),
            "munder" | "mover" | "munderover"
                if self.nonempty_children(el) >= if tag == "munderover" { 3 } else { 2 } =>
            {
                if !env.displaystyle && self.movable_limits(el) {
                    let as_tag = match tag {
                        "munder" => "msub",
                        "mover" => "msup",
                        _ => "msubsup",
                    };
                    self.scripts(el, style, &fi, as_tag, env1)
                } else {
                    self.limits(el, style, &fi, tag, env1)
                }
            }
            "msqrt" => self.sqrt(el, style, &fi, env1),
            "mroot" if self.nonempty_children(el) >= 2 => self.root(el, style, &fi, env1),
            _ => {
                let kids = self.children(el, env1);
                let (w, asc, desc) = row_dims(&kids);
                wrap(el, style, MK::Row(kids), w, asc, desc)
            }
        };
        Some(m)
    }

    fn nonempty_children(&self, el: NodeId) -> usize {
        self.ctx
            .doc
            .flat_element_children(el)
            .filter(|&c| {
                self.ctx
                    .styles
                    .get(c)
                    .is_some_and(|s| s.display != cs_css::style::Display::None)
            })
            .count()
    }

    /// Whether the base of `el` (its first element child, through
    /// single-child `mrow`s) is an operator with `movablelimits`: by
    /// attribute, else the operator dictionary's large non-integrals.
    fn movable_limits(&self, el: NodeId) -> bool {
        let doc = self.ctx.doc;
        let mut base = doc.element_children(el).next();
        for _ in 0..MAX_DEPTH {
            let Some(b) = base else {
                return false;
            };
            match doc.tag(b) {
                Some("mo") => {
                    if let Some(v) = doc.attr(b, "movablelimits") {
                        return v.eq_ignore_ascii_case("true");
                    }
                    let mut text = String::new();
                    gather_text(doc, b, &mut text, &mut None, 0);
                    let mut cs = text.trim().chars();
                    return matches!(
                        (cs.next(), cs.next()),
                        (Some(c), None) if "∏∐∑⋀⋁⋂⋃⨀⨁⨂⨃⨄⨅⨆⨉⫼⫿".contains(c)
                    );
                }
                Some("mrow" | "mstyle") if doc.element_children(b).count() == 1 => {
                    base = doc.element_children(b).next();
                }
                _ => return false,
            }
        }
        false
    }

    fn token(
        &mut self,
        el: NodeId,
        style: &Arc<ComputedStyle>,
        fi: &FontInfo,
        tag: &str,
        env: Env,
        pos: (usize, usize),
    ) -> M {
        let doc = self.ctx.doc;
        let mut text = String::new();
        let mut text_node = None;
        gather_text(doc, el, &mut text, &mut text_node, 0);
        let mut text = collapse(&text);
        if tag == "ms" {
            let q = |n: &str, d: &str| doc.attr(el, n).unwrap_or(d).to_string();
            text = format!("{}{}{}", q("lquote", "\""), text, q("rquote", "\""));
        }
        if tag == "mi" && style.italic {
            let mut it = text.chars();
            if let (Some(c), None) = (it.next(), it.next()) {
                if let Some(m) = math_italic(c) {
                    text = m.to_string();
                }
            }
        }
        let _ = env;
        let run = self.ctx.shape(fi, &text);
        let (asc, desc) = ink(self.ctx, &run, &fi.spec);
        let w = run.width;
        let (mut lead, mut trail) = (0.0, 0.0);
        let mut stretch = None;
        if tag == "mo" {
            let mut cs = text.chars();
            if let (Some(c), None) = (cs.next(), cs.next()) {
                if FENCES.contains(c) && doc.attr(el, "stretchy") != Some("false") {
                    stretch = Some((c, fi.m.x_height / 2.0));
                }
            }
            let em = style.font_size;
            let (l, r) = operator_space(&text, pos);
            let attr = |n: &str| doc.attr(el, n).and_then(|v| length(v, em, fi));
            lead = attr("lspace").unwrap_or(l * em);
            trail = attr("rspace").unwrap_or(r * em);
        }
        wrap(
            el,
            style.clone(),
            MK::Token {
                run,
                font: fi.spec.clone(),
                text,
                text_node,
                lead,
                w,
                asc,
                desc,
                stretch,
            },
            lead + w + trail,
            asc,
            desc,
        )
    }

    fn frac(&mut self, el: NodeId, style: Arc<ComputedStyle>, fi: &FontInfo, env: Env) -> M {
        let kids: Vec<NodeId> = self
            .ctx
            .doc
            .flat_element_children(el)
            .filter(|&c| {
                self.ctx
                    .styles
                    .get(c)
                    .is_some_and(|s| s.display != cs_css::style::Display::None)
            })
            .collect();
        let child_env = Env {
            scale: if env.displaystyle {
                env.scale
            } else {
                env.scale * SCRIPT_SCALE
            },
            displaystyle: false,
            ..env
        };
        let num = self.element(kids[0], child_env, (0, 1));
        let den = self.element(kids[1], child_env, (0, 1));
        let (Some(num), Some(den)) = (num, den) else {
            return wrap(el, style, MK::Row(Vec::new()), 0.0, 0.0, 0.0);
        };
        let em = style.font_size;
        let t0 = fi.m.underline_thickness.max(1.0);
        let rule = match self.ctx.doc.attr(el, "linethickness") {
            Some("thin") => t0 * 0.5,
            Some("thick") => t0 * 2.0,
            Some("medium") | None => t0,
            Some(v) => length(v, em, fi).unwrap_or(t0).max(0.0),
        };
        let axis = fi.m.x_height / 2.0;
        let gap = if env.displaystyle { 3.0 * t0 } else { t0 };
        let up = axis + rule / 2.0 + gap + num.desc;
        let down = den.asc + gap + rule / 2.0 - axis;
        let w = num.w.max(den.w);
        let asc = (up + num.asc).max(axis + rule / 2.0);
        let desc = (down + den.desc).max(rule / 2.0 - axis);
        wrap(
            el,
            style,
            MK::Frac {
                num: Box::new(num),
                den: Box::new(den),
                up,
                down,
                axis,
                rule,
            },
            w,
            asc,
            desc,
        )
    }

    /// `mtable`: columns as wide as their widest cell, cells aligned by
    /// `columnalign`/`rowalign` (on the cell, its row, else the table); the
    /// table's middle sits on the math axis.
    fn table(&mut self, el: NodeId, style: Arc<ComputedStyle>, fi: &FontInfo, env: Env) -> M {
        let env = Env {
            displaystyle: false,
            ..env
        };
        let em = style.font_size;
        let rows_el: Vec<NodeId> = self
            .ctx
            .doc
            .flat_element_children(el)
            .filter(|&c| {
                self.ctx
                    .styles
                    .get(c)
                    .is_some_and(|s| s.display != cs_css::style::Display::None)
            })
            .collect();
        // each row: (mtr node and style, laid-out cells)
        let mut rows: Vec<(NodeId, Arc<ComputedStyle>, Vec<M>)> = Vec::new();
        for r in rows_el {
            let Some(rs) = self.eff_style(r, env.scale) else {
                continue;
            };
            let cells = match self.ctx.doc.tag(r) {
                Some("mtr" | "mlabeledtr") => self.children(
                    r,
                    Env {
                        depth: env.depth + 1,
                        ..env
                    },
                ),
                _ => self.element(r, env, (0, 1)).into_iter().collect(),
            };
            rows.push((r, rs, cells));
        }
        let ncols = rows.iter().map(|r| r.2.len()).max().unwrap_or(0);
        let mut colw = vec![0.0f32; ncols];
        for (_, _, cells) in &rows {
            for (i, c) in cells.iter().enumerate() {
                colw[i] = colw[i].max(c.w);
            }
        }
        let doc = self.ctx.doc;
        let attr_len = |n: &str| {
            doc.attr(el, n)
                .and_then(|v| v.split_whitespace().next().and_then(|v| length(v, em, fi)))
        };
        // whether the line after column (row) `i` of `n` is solid
        let solid = |name: &str, i: usize, n: usize| {
            i + 1 < n && doc.attr(el, name).and_then(|v| nth(v, i)) == Some("solid")
        };
        let nrows = rows.len();
        let vline: Vec<bool> = (0..ncols).map(|i| solid("columnlines", i, ncols)).collect();
        let hline: Vec<bool> = (0..nrows).map(|i| solid("rowlines", i, nrows)).collect();
        let frame = doc.attr(el, "frame").map(str::trim) == Some("solid");
        // drawn lines need room: MathML 3's default spacings
        let dflt = |drawn: bool, d: f32| if drawn { d } else { 0.0 };
        let cgap =
            attr_len("columnspacing").unwrap_or_else(|| dflt(vline.contains(&true), 0.8 * em));
        let rgap =
            attr_len("rowspacing").unwrap_or_else(|| dflt(hline.contains(&true), fi.m.x_height));
        let t = fi.m.underline_thickness.max(1.0);
        // the content's inset inside the frame
        let (mut fx, mut fy) = (0.0, 0.0);
        if frame {
            let v = doc.attr(el, "framespacing").unwrap_or("");
            let side = |i: usize, d: f32| {
                v.split_whitespace()
                    .nth(i)
                    .and_then(|v| length(v, em, fi))
                    .unwrap_or(d)
                    .max(0.0)
                    + t
            };
            fx = side(0, 0.4 * em);
            fy = side(1, 0.5 * fi.m.x_height);
        }
        let inner: f32 = colw.iter().sum::<f32>() + cgap * ncols.saturating_sub(1) as f32;
        let width = inner + 2.0 * fx;
        let mut laid: Vec<M> = Vec::new();
        for (r, rs, cells) in rows {
            let aligns: Vec<(&str, &str)> = cells
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let find = |n: &str, at: usize| {
                        doc.attr(c.node, n)
                            .and_then(|v| nth(v, 0))
                            .or_else(|| doc.attr(r, n).and_then(|v| nth(v, at)))
                    };
                    let row_index = laid.len();
                    let h = find("columnalign", i)
                        .or_else(|| doc.attr(el, "columnalign").and_then(|v| nth(v, i)));
                    let v = find("rowalign", 0)
                        .or_else(|| doc.attr(el, "rowalign").and_then(|v| nth(v, row_index)));
                    (h.unwrap_or("center"), v.unwrap_or("baseline"))
                })
                .collect();
            // baseline cells set the baseline; taller others grow the row
            let (mut asc, mut desc, mut tall) = (0.0f32, 0.0f32, 0.0f32);
            let mut on_base = false;
            for (c, (_, v)) in cells.iter().zip(&aligns) {
                if matches!(*v, "top" | "bottom" | "center") {
                    tall = tall.max(c.asc + c.desc);
                } else {
                    on_base = true;
                    asc = asc.max(c.asc);
                    desc = desc.max(c.desc);
                }
            }
            if !on_base {
                asc = tall;
            }
            desc = desc.max(tall - asc);
            let mut x = 0.0;
            let mut parts = Vec::new();
            for (i, (c, (h, v))) in cells.into_iter().zip(aligns).enumerate() {
                let free = colw[i] - c.w;
                let dx = x + match h {
                    "left" => 0.0,
                    "right" => free,
                    _ => free / 2.0,
                };
                x += colw[i] + cgap;
                let (top, bottom) = (c.asc - asc, desc - c.desc);
                let dy = match v {
                    "top" => top,
                    "bottom" => bottom,
                    "center" => (top + bottom) / 2.0,
                    _ => 0.0,
                };
                parts.push((c, dx, dy));
            }
            laid.push(wrap(r, rs, MK::Stack(parts, Vec::new()), inner, asc, desc));
        }
        let h: f32 = laid.iter().map(|r| r.asc + r.desc).sum::<f32>()
            + rgap * laid.len().saturating_sub(1) as f32
            + 2.0 * fy;
        let axis = fi.m.x_height / 2.0;
        let (asc, desc) = (h / 2.0 + axis, h / 2.0 - axis);
        let mut rules = Vec::new();
        let mut x = fx;
        for (i, w) in colw.iter().enumerate() {
            x += w;
            if vline[i] {
                rules.push([x + (cgap - t) / 2.0, -asc, t, h]);
            }
            x += cgap;
        }
        let mut top = fy;
        let mut parts = Vec::new();
        for (i, r) in laid.into_iter().enumerate() {
            let dy = top + r.asc - asc;
            top += r.asc + r.desc;
            if hline[i] {
                rules.push([0.0, top + (rgap - t) / 2.0 - asc, width, t]);
            }
            top += rgap;
            parts.push((r, fx, dy));
        }
        if frame {
            rules.push([0.0, -asc, width, t]);
            rules.push([0.0, desc - t, width, t]);
            rules.push([0.0, -asc, t, h]);
            rules.push([width - t, -asc, t, h]);
        }
        wrap(el, style, MK::Stack(parts, rules), width, asc, desc)
    }

    /// `munder`, `mover`, `munderover`: scripts centred under or over the
    /// base. An `accent` over-script keeps the base's size and sits tight.
    fn limits(
        &mut self,
        el: NodeId,
        style: Arc<ComputedStyle>,
        fi: &FontInfo,
        tag: &str,
        env: Env,
    ) -> M {
        let kids: Vec<NodeId> = self
            .ctx
            .doc
            .flat_element_children(el)
            .filter(|&c| {
                self.ctx
                    .styles
                    .get(c)
                    .is_some_and(|s| s.display != cs_css::style::Display::None)
            })
            .collect();
        let flag = |n: &str| {
            self.ctx
                .doc
                .attr(el, n)
                .is_some_and(|v| v.eq_ignore_ascii_case("true"))
        };
        let (under_el, over_el) = match tag {
            "munder" => (Some(kids[1]), None),
            "mover" => (None, Some(kids[1])),
            _ => (Some(kids[1]), Some(kids[2])),
        };
        let (accent_u, accent_o) = (flag("accentunder"), flag("accent"));
        let script = |accent: bool| Env {
            scale: if accent {
                env.scale
            } else {
                env.scale * SCRIPT_SCALE
            },
            displaystyle: false,
            ..env
        };
        let Some(base) = self.element(kids[0], env, (0, 1)) else {
            return wrap(el, style, MK::Row(Vec::new()), 0.0, 0.0, 0.0);
        };
        let under = under_el.and_then(|k| self.element(k, script(accent_u), (0, 1)));
        let over = over_el.and_then(|k| self.element(k, script(accent_o), (0, 1)));
        let gap = |accent: bool| if accent { 0.0 } else { 0.11 * style.font_size };
        let _ = fi;
        let inner = [Some(&base), under.as_ref(), over.as_ref()]
            .into_iter()
            .flatten()
            .map(|m| m.w)
            .fold(0.0, f32::max);
        let (mut asc, mut desc) = (base.asc, base.desc);
        let (mut up, mut down) = (0.0, 0.0);
        if let Some(o) = &over {
            up = base.asc + gap(accent_o) + o.desc;
            asc = up + o.asc;
        }
        if let Some(u) = &under {
            down = base.desc + gap(accent_u) + u.asc;
            desc = down + u.desc;
        }
        let mut parts = Vec::new();
        let bw = base.w;
        parts.push((base, (inner - bw) / 2.0, 0.0));
        if let Some(o) = over {
            parts.push((o, 0.0, -up));
        }
        if let Some(u) = under {
            parts.push((u, 0.0, down));
        }
        for p in parts.iter_mut().skip(1) {
            p.1 = (inner - p.0.w) / 2.0;
        }
        wrap(el, style, MK::Stack(parts, Vec::new()), inner, asc, desc)
    }

    fn scripts(
        &mut self,
        el: NodeId,
        style: Arc<ComputedStyle>,
        fi: &FontInfo,
        tag: &str,
        env: Env,
    ) -> M {
        let kids: Vec<NodeId> = self
            .ctx
            .doc
            .flat_element_children(el)
            .filter(|&c| {
                self.ctx
                    .styles
                    .get(c)
                    .is_some_and(|s| s.display != cs_css::style::Display::None)
            })
            .collect();
        let sc_env = Env {
            scale: env.scale * SCRIPT_SCALE,
            displaystyle: false,
            ..env
        };
        let base_env = Env { ..env };
        let Some(base) = self.element(kids[0], base_env, (0, 1)) else {
            return wrap(el, style, MK::Row(Vec::new()), 0.0, 0.0, 0.0);
        };
        let (sub_el, sup_el) = match tag {
            "msub" => (kids.get(1), None),
            "msup" => (None, kids.get(1)),
            _ => (kids.get(1), kids.get(2)),
        };
        let sub = sub_el.and_then(|&k| self.element(k, sc_env, (0, 1)));
        let sup = sup_el.and_then(|&k| self.element(k, sc_env, (0, 1)));
        let em = style.font_size;
        let xh = fi.m.x_height;
        let t = fi.m.underline_thickness.max(1.0);
        let script_em = em * SCRIPT_SCALE;
        let mut sup_up = sup.as_ref().map(|s| {
            (0.363 * em)
                .max(base.asc - 0.386 * script_em)
                .max(s.desc + xh / 4.0)
        });
        let mut sub_down = sub.as_ref().map(|s| {
            (0.15 * em)
                .max(s.asc - 0.8 * xh)
                .max(base.desc + 0.05 * script_em)
        });
        if let (Some(u), Some(d), Some(sp), Some(sb)) =
            (sup_up.as_mut(), sub_down.as_mut(), &sup, &sub)
        {
            let gap = (*u - sp.desc) - (sb.asc - *d);
            if gap < 4.0 * t {
                *d += 4.0 * t - gap;
            }
            // keep the superscript's bottom above 4/5 of the x-height
            let lift = 0.8 * xh - (*u - sp.desc);
            if lift > 0.0 {
                *u += lift;
                *d -= lift;
            }
        }
        let space = em / 18.0;
        let sw = sup.as_ref().map_or(0.0, |s| s.w);
        let bw = sub.as_ref().map_or(0.0, |s| s.w);
        let w = base.w + sw.max(bw) + space;
        let asc = base
            .asc
            .max(sup.as_ref().zip(sup_up).map_or(0.0, |(s, u)| u + s.asc));
        let desc = base
            .desc
            .max(sub.as_ref().zip(sub_down).map_or(0.0, |(s, d)| d + s.desc));
        wrap(
            el,
            style,
            MK::Scripts {
                base: Box::new(base),
                sub: sub.zip(sub_down).map(|(s, d)| (Box::new(s), d)),
                sup: sup.zip(sup_up).map(|(s, u)| (Box::new(s), u)),
            },
            w,
            asc,
            desc,
        )
    }

    fn sqrt(&mut self, el: NodeId, style: Arc<ComputedStyle>, fi: &FontInfo, env: Env) -> M {
        let content = self.inferred_row(el, style.clone(), env);
        radical(el, style, fi, env, content, None)
    }

    /// `mroot`: the base, then the index at script-script size.
    fn root(&mut self, el: NodeId, style: Arc<ComputedStyle>, fi: &FontInfo, env: Env) -> M {
        let kids: Vec<NodeId> = self
            .ctx
            .doc
            .flat_element_children(el)
            .filter(|&c| {
                self.ctx
                    .styles
                    .get(c)
                    .is_some_and(|s| s.display != cs_css::style::Display::None)
            })
            .collect();
        let idx_env = Env {
            scale: env.scale * SCRIPT_SCALE * SCRIPT_SCALE,
            displaystyle: false,
            ..env
        };
        let content = self.element(kids[0], env, (0, 1));
        let index = self.element(kids[1], idx_env, (0, 1));
        let (Some(content), Some(index)) = (content, index) else {
            return wrap(el, style, MK::Row(Vec::new()), 0.0, 0.0, 0.0);
        };
        radical(el, style, fi, env, content, Some(index))
    }
}

/// The radical around `content`, with an optional root index.
fn radical(
    el: NodeId,
    style: Arc<ComputedStyle>,
    fi: &FontInfo,
    env: Env,
    content: M,
    index: Option<M>,
) -> M {
    let rule = fi.m.underline_thickness.max(1.0);
    let gap = if env.displaystyle {
        rule + fi.m.x_height / 4.0
    } else {
        rule + rule / 4.0
    };
    let em = style.font_size;
    let sign = 0.6 * em;
    let mut asc = content.asc + gap + rule;
    let desc = content.desc;
    let mut lead = 0.0;
    let mut idx = None;
    if let Some(i) = index {
        // TeX's kerns: 5/18 em before the index, -10/18 em after it, and
        // the index sits 60% of the radical's height above the baseline
        let x = THICK * em;
        lead = (x + i.w - 2.0 * THICK * em).max(0.0);
        let raise = 0.6 * (asc + desc);
        asc = asc.max(raise + i.asc);
        idx = Some((Box::new(i), x, raise));
    }
    let w = lead + sign + content.w;
    wrap(
        el,
        style,
        MK::Sqrt {
            content: Box::new(content),
            sign,
            rule,
            gap,
            lead,
            index: idx,
        },
        w,
        asc,
        desc,
    )
}

/// Operators that stretch vertically by default (the fences and bars).
const FENCES: &str = "()[]{}|‖⟨⟩⌈⌉⌊⌋";

/// Stretch the stretchy `mo`s of a row to the height of its other
/// children, symmetric about the math axis (MathML Core, "stretchy
/// operators"). A fence already tall enough, or alone in its row, is left
/// as the glyph.
fn stretch_fences(kids: &mut [M]) {
    let cand = |m: &M| {
        matches!(
            m.kind,
            MK::Token {
                stretch: Some(_),
                ..
            }
        )
    };
    let (mut asc, mut desc, mut any) = (0.0f32, 0.0f32, false);
    for k in kids.iter().filter(|k| !cand(k)) {
        asc = asc.max(k.asc);
        desc = desc.max(k.desc);
        any = true;
    }
    if !any {
        return;
    }
    for k in kids.iter_mut() {
        let MK::Token {
            stretch: Some((ch, axis)),
            lead,
            w,
            asc: ga,
            desc: gd,
            ..
        } = &k.kind
        else {
            continue;
        };
        let (ch, axis, lead, w, ga, gd) = (*ch, *axis, *lead, *w, *ga, *gd);
        let half = (asc - axis).max(desc + axis);
        let target = 2.0 * half;
        let natural = ga + gd;
        if natural <= 0.0 || target <= natural + 0.5 {
            continue;
        }
        // bars keep their width; curved fences widen a little
        let nw = match ch {
            '|' | '‖' => w,
            _ => w * (1.0 + 0.2 * (target / natural - 1.0)).min(1.8),
        };
        let (na, nd) = (axis + half, (half - axis).max(0.0));
        k.w += nw - w;
        k.asc += na - ga;
        k.desc += nd - gd;
        k.kind = MK::Fence {
            ch,
            lead,
            w: nw,
            asc: na,
            desc: nd,
        };
    }
}

/// A fence of height `h` in the box (`x`, `top`, `w` wide) as polygons
/// of stroke thickness `t`.
fn fence_polys(ch: char, x: f32, top: f32, w: f32, h: f32, t: f32) -> Vec<Vec<(f32, f32)>> {
    let bottom = top + h;
    let cy = top + h / 2.0;
    let mut out = Vec::new();
    let bar = |out: &mut Vec<Vec<(f32, f32)>>, bx: f32| {
        out.push(vec![
            (bx - t / 2.0, top),
            (bx + t / 2.0, top),
            (bx + t / 2.0, bottom),
            (bx - t / 2.0, bottom),
        ]);
    };
    match ch {
        '|' => {
            bar(&mut out, x + w / 2.0);
        }
        '‖' => {
            bar(&mut out, x + w / 2.0 - t);
            bar(&mut out, x + w / 2.0 + t);
        }
        '[' | ']' | '⌈' | '⌉' | '⌊' | '⌋' => {
            let right = matches!(ch, ']' | '⌉' | '⌋');
            let (bx, tx) = if right {
                (x + w * 0.65, x + w * 0.15)
            } else {
                (x + w * 0.35, x + w * 0.85)
            };
            bar(&mut out, bx);
            let ticks = |out: &mut Vec<Vec<(f32, f32)>>, y: f32| {
                let (a, b) = if right {
                    (tx, bx + t / 2.0)
                } else {
                    (bx - t / 2.0, tx)
                };
                out.push(vec![(a, y), (b, y), (b, y + t), (a, y + t)]);
            };
            if !matches!(ch, '⌊' | '⌋') {
                ticks(&mut out, top);
            }
            if !matches!(ch, '⌈' | '⌉') {
                ticks(&mut out, bottom - t);
            }
        }
        '⟨' | '⟩' => {
            let (tip, end) = if ch == '⟨' {
                (x + w * 0.2, x + w * 0.8)
            } else {
                (x + w * 0.8, x + w * 0.2)
            };
            out.push(segment((end, top), (tip, cy), t * 0.9, false));
            out.push(segment((tip, cy), (end, bottom), t * 0.9, false));
        }
        '(' | ')' | '{' | '}' => {
            // x as a function of u in [-1, 1] down the height
            let left = matches!(ch, '(' | '{');
            let (near, far) = (x + w * 0.15, x + w * 0.85);
            let smooth = |a: f32| a * a * (3.0 - 2.0 * a);
            let at = |u: f32| -> f32 {
                let k = u.abs();
                let v = match ch {
                    '(' | ')' => 1.0 - k * k,
                    _ => {
                        // cusp in the middle, a stem, hooks at the ends
                        let c = smooth((k / 0.12).min(1.0));
                        let e = smooth(((k - 0.88) / 0.12).clamp(0.0, 1.0));
                        let stem = 0.6;
                        (1.0 - c) + c * stem - e * stem
                    }
                };
                // v in 0..=1: 1 is the outermost point of the bow
                if left {
                    far - (far - near) * v
                } else {
                    near + (far - near) * v
                }
            };
            let n = 24;
            let pts: Vec<(f32, f32)> = (0..=n)
                .map(|i| {
                    let u = -1.0 + 2.0 * i as f32 / n as f32;
                    (at(u), cy + u * h / 2.0)
                })
                .collect();
            for i in 0..n {
                let u = -1.0 + 2.0 * (i as f32 + 0.5) / n as f32;
                let wd = t * (0.55 + 0.45 * (1.0 - u * u));
                out.push(segment(pts[i], pts[i + 1], wd, false));
            }
        }
        _ => {}
    }
    out
}

fn row_dims(kids: &[M]) -> (f32, f32, f32) {
    let mut w = 0.0;
    let (mut asc, mut desc) = (0.0f32, 0.0f32);
    for k in kids {
        w += k.w;
        asc = asc.max(k.asc);
        desc = desc.max(k.desc);
    }
    (w, asc, desc)
}

/// Add the element's own border and padding around a content size.
fn wrap(node: NodeId, style: Arc<ComputedStyle>, kind: MK, w: f32, asc: f32, desc: f32) -> M {
    let pad = crate::block::padding(&style, 0.0);
    let bor = style.border_width;
    M {
        node,
        w: w + pad[1] + pad[3] + bor[1] + bor[3],
        asc: asc + pad[0] + bor[0],
        desc: desc + pad[2] + bor[2],
        border: bor,
        padding: pad,
        style,
        kind,
    }
}

fn gather_text(
    doc: &cs_dom::Document,
    el: NodeId,
    out: &mut String,
    first: &mut Option<NodeId>,
    depth: usize,
) {
    if depth > 32 {
        return;
    }
    for c in doc.flat_children(el) {
        match &doc.node(c).data {
            NodeData::Text(t) => {
                if first.is_none() {
                    *first = Some(c);
                }
                out.push_str(t);
            }
            NodeData::Element(_) => gather_text(doc, c, out, first, depth + 1),
            _ => {}
        }
    }
}

/// Trim and collapse white space like a token element's content.
fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Ascent above and descent below the baseline of the glyphs' ink.
fn ink(ctx: &Ctx, run: &ShapedRun, spec: &FontSpec) -> (f32, f32) {
    let (mut asc, mut desc) = (0.0f32, 0.0f32);
    for g in &run.glyphs {
        let Some(font) = ctx.fonts.font(g.face) else {
            continue;
        };
        let Some(o) = font.outline(g.gid) else {
            continue;
        };
        if o.contours.is_empty() {
            continue;
        }
        let s = spec.size / font.units_per_em as f32;
        asc = asc.max(o.y_max * s);
        desc = desc.max(-o.y_min * s);
    }
    (asc, desc)
}

/// The `i`th word of a list attribute; the last one repeats.
fn nth(v: &str, i: usize) -> Option<&str> {
    v.split_whitespace().take(i.saturating_add(1)).last()
}

/// A MathML length: `1.5em`, `3px`, a named space, or a bare number
/// (taken as px; `0` is the common one).
fn length(v: &str, em: f32, fi: &FontInfo) -> Option<f32> {
    let v = v.trim();
    let named = [
        ("veryverythinmathspace", 1.0 / 18.0),
        ("verythinmathspace", 2.0 / 18.0),
        ("thinmathspace", 3.0 / 18.0),
        ("mediummathspace", 4.0 / 18.0),
        ("thickmathspace", 5.0 / 18.0),
        ("verythickmathspace", 6.0 / 18.0),
        ("veryverythickmathspace", 7.0 / 18.0),
    ];
    let (neg, body) = match v.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, v),
    };
    for (n, f) in named {
        if body == n {
            return Some(if neg { -f } else { f } * em);
        }
    }
    let split = body
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(body.len());
    let num: f32 = body[..split].parse().ok()?;
    let k = match body[split..].trim() {
        "em" => em,
        "ex" => fi.m.x_height,
        "px" | "" => 1.0,
        "pt" => 96.0 / 72.0,
        "pc" => 16.0,
        "in" => 96.0,
        "cm" => 96.0 / 2.54,
        "mm" => 96.0 / 25.4,
        "q" => 96.0 / 101.6,
        _ => return None,
    };
    let r = num * k * if neg { -1.0 } else { 1.0 };
    r.is_finite().then_some(r)
}

/// Default (lspace, rspace) in em of an operator, from a small subset of
/// the operator dictionary; the form comes from its position among its
/// siblings (first: prefix, last: postfix, else infix).
fn operator_space(op: &str, (i, n): (usize, usize)) -> (f32, f32) {
    const RELATIONS: &str = "=<>≤≥≠≈≡≅≃∼∝∈∉∋⊂⊃⊆⊇⊄→←↔⇒⇐⇔↦∥⊥∣≪≫≺≻⊢⊨≔:";
    const FENCES: &str = "()[]{}⟨⟩⌈⌉⌊⌋|‖";
    const LARGE: &str = "∑∏∫∬∭∮∐⋃⋂⨁⨂⨀⋁⋀";
    let form = if n >= 2 && i == 0 {
        0 // prefix
    } else if n >= 2 && i == n - 1 {
        2 // postfix
    } else {
        1
    };
    let all = |set: &str| !op.is_empty() && op.chars().all(|c| set.contains(c));
    if all(FENCES) {
        return (0.0, 0.0);
    }
    match form {
        0 => {
            if all(LARGE) {
                (0.0, THIN)
            } else if all("+-−±∓¬∇∂") {
                (0.0, 0.0)
            } else if all(RELATIONS) {
                (THICK, THICK)
            } else {
                (THICK, THICK)
            }
        }
        2 => {
            if all("!′″'%°†‡") {
                (0.0, 0.0)
            } else {
                (THICK, THICK)
            }
        }
        _ => {
            if all(RELATIONS) {
                (THICK, THICK)
            } else if all("+-−±∓∪∩∧∨⊕⊖⊗∘⋅·×∗*⊙∖") {
                (MEDIUM, MEDIUM)
            } else if all(",;") {
                (0.0, THIN)
            } else if all("/.") {
                (0.0, 0.0)
            } else {
                (THICK, THICK)
            }
        }
    }
}
