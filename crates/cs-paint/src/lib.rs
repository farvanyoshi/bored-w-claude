//! # cs-paint — painting fragment trees
//!
//! Paints a [`cs_layout::LayoutResult`] into an RGBA [`Frame`] at a device
//! scale and scroll offset, following the CSS 2 painting order (Appendix
//! E) in simplified form. For each stacking context:
//!
//! 1. its own background and borders,
//! 2. positioned descendants with negative `z-index`,
//! 3. in-flow block backgrounds, then floats, then inline content
//!    (text, inline boxes, replaced elements, inline-blocks),
//! 4. positioned descendants with `z-index: auto | 0`, then positive ones.
//!
//! `position: fixed` subtrees ignore the scroll offset. `opacity`
//! multiplies colors (no offscreen group compositing).

use cs_mem::LeanSort;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use cs_api::{Frame, Rect as IRect, TextCells, TextRun};
use cs_css::style::{
    BgBox, BgImage, BgRepeat, BgSize, BorderStyle as CssBorder, DecoStyle, Float, ImageRendering,
    ObjectFit, Overflow, Position, RadialSize, StopPos, Stops,
};
use cs_css::transform::Mat;
use cs_css::values::Lp;
use cs_css::Color as CssColor;
use cs_dom::NodeId;
use cs_font::arabic::visual_line;
use cs_font::{FontDb, FontSpec, LineMetrics};
use cs_gfx::trace::Key;
use cs_gfx::{BorderStyle, Canvas, Color, Image, ImageId, RectF, Sampling, Trace};
use cs_layout::{Control, FragKind, Fragment, LayoutResult, MeterZone, Rect, Xf};

mod captions;
mod effects;
mod field;
mod media;
mod shadow;
pub mod svg_image;
pub mod svg_layer;
pub mod svg_paint;
mod text_mode;

pub use captions::{Caption, CaptionLine, CaptionRun};
pub use field::{FieldMark, FieldText};
pub use media::{parts as media_parts, MediaControls};
pub use svg_image::SvgImage;

use effects::Parts;
use text_mode::{Look, TextSink};

/// A decoded image (straight-alpha RGBA8), or an SVG image.
#[derive(Clone, Debug)]
pub struct Raster {
    /// Pixels; for an SVG image its intrinsic size in CSS px (`rgba` is
    /// then empty: it is drawn from `svg` at the size it is drawn at).
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub svg: Option<Arc<SvgImage>>,
    /// Of this image as it is now.
    pub id: ImageId,
}

impl Raster {
    fn image(&self) -> Image<'_> {
        Image {
            width: self.width,
            height: self.height,
            data: &self.rgba,
            id: Some(self.id),
        }
    }
}

/// Paints the pages in frames: `(element, scale, paint)` calls `paint` with
/// the page shown by a frame element, at `scale` device pixels per CSS px,
/// or not at all.
pub type Frames<'a> = dyn Fn(NodeId, f32, &mut dyn FnMut(&LayoutResult, &PaintOptions)) + 'a;

/// What is selected in a page, and where its caret is.
#[derive(Clone, Copy, Default)]
pub struct Marks<'a> {
    /// The selected part of the texts and boxes, from their left edge: by
    /// the address of the fragment.
    pub selected: Option<&'a HashMap<usize, (f32, f32)>>,
    /// The caret in editable content, in the document, and its colour.
    pub caret: Option<(Rect, CssColor)>,
    /// The selection in each text field.
    pub fields: Option<&'a HashMap<NodeId, FieldMark>>,
}

impl Marks<'_> {
    fn selected(&self, f: &Fragment) -> Option<(f32, f32)> {
        self.selected?
            .get(&(std::ptr::from_ref(f) as usize))
            .copied()
    }
}

/// The colour of what is selected.
const SELECTED: Color = Color {
    r: 60,
    g: 130,
    b: 246,
    a: 115,
};

pub struct PaintOptions<'a> {
    pub fonts: &'a FontDb,
    /// Device pixels per CSS px (includes zoom).
    pub scale: f32,
    /// Scroll offset in CSS px.
    pub scroll_x: f32,
    pub scroll_y: f32,
    /// Decoded `<img>` content by element.
    pub images: &'a dyn Fn(NodeId) -> Option<Arc<Raster>>,
    /// Decoded background images by URL.
    pub backgrounds: &'a dyn Fn(&str) -> Option<Arc<Raster>>,
    /// Focused element (focus ring, caret).
    pub focus: Option<NodeId>,
    pub marks: Marks<'a>,
    /// Find-in-page matches (document coordinates).
    pub highlights: &'a [Rect],
    pub current_highlight: &'a [Rect],
    pub frames: Option<&'a Frames<'a>>,
    /// The controls to draw over a media element.
    pub media: &'a dyn Fn(NodeId) -> Option<MediaControls>,
}

fn col(c: CssColor, alpha: f32) -> Color {
    Color::rgba(
        c.r,
        c.g,
        c.b,
        (c.a as f32 * alpha).round().clamp(0.0, 255.0) as u8,
    )
}

/// The colour of one side of an inset or outset border, as Blink's
/// `CalculateBorderStyleColor` picks it: the shaded sides are darkened and
/// the lit sides lightened, unless the colour is already close to the
/// extreme (near black, near white).
fn border_side_color(c: Color, side: usize, inset: bool) -> Color {
    let dist = |o: [i32; 3]| {
        (c.r as i32 - o[0]).pow(2) + (c.g as i32 - o[1]).pow(2) + (c.b as i32 - o[2]).pow(2)
    };
    let top_left = side == 0 || side == 3;
    if top_left == inset {
        if dist([0, 0, 0]) > dist([0x20; 3]) {
            c.dark()
        } else {
            c
        }
    } else if dist([255; 3]) > dist([0xEB; 3]) {
        c.light()
    } else {
        c
    }
}

/// Fill in the missing colour-stop positions the way CSS Images does: the
/// ends default to 0 and 1, positions never decrease, and a run of
/// unpositioned stops is spread evenly between its neighbours.
fn resolve_stops(stops: &Stops, alpha: f32, line: f32, scale: f32) -> Vec<(f32, Color)> {
    let n = stops.len();
    let mut pos: Vec<Option<f32>> = stops
        .iter()
        .map(|s| {
            s.1.map(|p| match p {
                StopPos::Frac(f) => f,
                StopPos::Px(v) if line > 0.0 => v * scale / line,
                StopPos::Px(_) => 0.0,
            })
        })
        .collect();
    if n == 0 {
        return Vec::new();
    }
    pos[0] = Some(pos[0].unwrap_or(0.0));
    pos[n - 1] = Some(pos[n - 1].unwrap_or(1.0));
    let mut hi = f32::MIN;
    for p in pos.iter_mut().flatten() {
        *p = p.max(hi);
        hi = *p;
    }
    let mut i = 0;
    while i < n {
        if pos[i].is_some() {
            i += 1;
            continue;
        }
        let start = i - 1;
        let mut end = i;
        while pos[end].is_none() {
            end += 1;
        }
        let (a, b) = (pos[start].unwrap(), pos[end].unwrap());
        for k in start + 1..end {
            pos[k] = Some(a + (b - a) * (k - start) as f32 / (end - start) as f32);
        }
        i = end;
    }
    stops
        .iter()
        .zip(pos)
        .map(|((c, _), p)| (p.unwrap_or(0.0), col(*c, alpha)))
        .collect()
}

/// One text decoration line of thickness `th` starting at `(x, y)` (its
/// top), `w` long. `dir` is the side a second line goes: 1 below, -1 above,
/// 0 both sides of `y` (line-through).
fn deco_line(
    c: &mut Canvas,
    style: DecoStyle,
    (x, y): (f32, f32),
    w: f32,
    th: f32,
    dir: f32,
    k: Color,
) {
    let bar = |c: &mut Canvas, x0: f32, len: f32, y: f32| {
        let len = len.min(x + w - x0);
        if len > 0.0 {
            c.fill_rect(RectF::new(x0, y, len, th), k);
        }
    };
    match style {
        DecoStyle::Solid => bar(c, x, w, y),
        DecoStyle::Double => {
            let off = if dir == 0.0 { th } else { 2.0 * th * dir };
            let first = if dir == 0.0 { y - th } else { y };
            bar(c, x, w, first);
            bar(c, x, w, if dir == 0.0 { y + th } else { y + off });
        }
        DecoStyle::Dotted | DecoStyle::Dashed => {
            let (on, off) = if style == DecoStyle::Dotted {
                (th, th)
            } else {
                (3.0 * th, 2.0 * th)
            };
            let mut x0 = x;
            while x0 < x + w && x0 - x < 1e5 {
                let len = on.min(x + w - x0);
                if style == DecoStyle::Dotted {
                    c.fill_rounded_rect(RectF::new(x0, y, len, th), [th / 2.0; 4], k);
                } else {
                    bar(c, x0, len, y);
                }
                x0 += on + off;
            }
        }
        DecoStyle::Wavy => {
            // a sine of amplitude 1.5 thicknesses (below the line top for an
            // underline) and wavelength 6 thicknesses, a column at a time
            let (amp, wl) = (1.5 * th, 6.0 * th);
            let mut x0 = x;
            while x0 < x + w {
                let mid = x0 + 0.5;
                let dy = amp * ((mid - x) / wl * std::f32::consts::TAU).sin();
                bar(c, x0, 1.0, y + amp + dy);
                x0 += 1.0;
            }
        }
    }
}

/// Corner radii (horizontal, vertical) shrunk by the insets (top, right,
/// bottom, left) of an inner edge: the inner border or clip curve.
fn shrink_radii(rx: [f32; 4], ry: [f32; 4], d: [f32; 4]) -> ([f32; 4], [f32; 4]) {
    let h = [d[3], d[1], d[1], d[3]];
    let v = [d[0], d[0], d[2], d[2]];
    (
        std::array::from_fn(|i| (rx[i] - h[i]).max(0.0)),
        std::array::from_fn(|i| (ry[i] - v[i]).max(0.0)),
    )
}

/// The radii of a radial gradient's ending shape, in device pixels, for the
/// positioning area `a` and the centre `c` (CSS Images 3, section 3.2.3).
fn radial_radii(
    g: &cs_css::style::RadialGradient,
    a: RectF,
    c: (f32, f32),
    scale: f32,
) -> (f32, f32) {
    let (l, r) = ((c.0 - a.x).abs(), (a.right() - c.0).abs());
    let (t, b) = ((c.1 - a.y).abs(), (a.bottom() - c.1).abs());
    let closest = matches!(g.size, RadialSize::ClosestSide | RadialSize::ClosestCorner);
    let pick = |u: f32, v: f32| if closest { u.min(v) } else { u.max(v) };
    match &g.size {
        RadialSize::Explicit(x, y) => {
            let rx = x.resolve(a.w / scale) * scale;
            if g.circle {
                (rx, rx)
            } else {
                (rx, y.resolve(a.h / scale) * scale)
            }
        }
        RadialSize::ClosestSide | RadialSize::FarthestSide => {
            if g.circle {
                let v = pick(pick(l, r), pick(t, b));
                (v, v)
            } else {
                (pick(l, r), pick(t, b))
            }
        }
        RadialSize::ClosestCorner | RadialSize::FarthestCorner => {
            let (dx, dy) = (pick(l, r), pick(t, b));
            if g.circle {
                let v = dx.hypot(dy);
                (v, v)
            } else if dx <= 0.0 || dy <= 0.0 {
                (dx.max(0.001), dy.max(0.001))
            } else {
                // the ellipse keeps the side-size aspect ratio and passes
                // through the corner
                let k = std::f32::consts::SQRT_2;
                (dx * k, dy * k)
            }
        }
    }
}

/// How an image covers a box: a background layer or an image mask.
struct Tiling<'a> {
    origin: BgBox,
    clip: BgBox,
    position: &'a (Lp, Lp),
    size: &'a BgSize,
    repeat: BgRepeat,
}

#[derive(Clone, Copy)]
struct St {
    fixed: bool,
    alpha: f32,
}

/// A rounded rectangle in device pixels that content is clipped to.
type RoundClip = (RectF, [f32; 4], [f32; 4]);

struct Layer<'f> {
    /// The rounded corners of the clipping ancestors within the context.
    round: Vec<RoundClip>,
    z: i32,
    order: usize,
    f: &'f Fragment,
    fixed: bool,
    clip: Option<IRect>,
    context: bool,
    /// The paint offset (`Painter::off`) in effect for the layer: scrolled
    /// ancestors move it.
    off: (f32, f32),
}

/// Is `f` painted as a layer (after the in-flow content, or as its own
/// stacking context)? Only an element's own box can be: a text run or a
/// list marker carries its element's style (`opacity` included) but is
/// painted with that element, inside its layer.
/// Colours of the broken-image icon (Chromium's: a grey-bordered page with
/// a torn corner, a green hill and blue sky).
const ICON_BORDER: [u8; 3] = [128, 128, 128];
const ICON_SKY: [u8; 3] = [74, 144, 226];
const ICON_HILL: [u8; 3] = [52, 160, 72];

/// The broken-image icon, one string per row of 16 cells: `.` is
/// transparent, `g` the border, `w` the page, `b` the sky and `G` the hill.
/// The top-right corner is torn off along a diagonal.
const BROKEN_ICON: [&str; 16] = [
    ".gggggggggg.....",
    ".gwwwwwwwwwg....",
    ".gwwwwwwwwwwg...",
    ".gwwwwwwwwwwwg..",
    ".gwwwwwwwwwwwwg.",
    ".gbbbbbbbbbbbbg.",
    ".gbbbbbbbbbbbbg.",
    ".gbbbbbbbbbbbbg.",
    ".gbbbbGGGGbbbbg.",
    ".gbbGGGGGGGGbbg.",
    ".gbGGGGGGGGGGbg.",
    ".gGGGGGGGGGGGGg.",
    ".gGGGGGGGGGGGGg.",
    ".gGGGGGGGGGGGGg.",
    ".gGGGGGGGGGGGGg.",
    ".gggggggggggggg.",
];

/// The source sampling for an image with `image-rendering` `r`.
fn sampling(r: ImageRendering) -> Sampling {
    match r {
        ImageRendering::Auto => Sampling::Smooth,
        ImageRendering::Pixelated => Sampling::Nearest,
    }
}

fn is_layer(f: &Fragment) -> bool {
    !matches!(
        f.kind,
        FragKind::Text { .. }
            | FragKind::Marker { .. }
            | FragKind::Placeholder(_)
            | FragKind::SvgShape
    ) && (f.positioned
        || f.style.opacity < 1.0
        || !matches!(f.transform(), Xf::None)
        || effects::has_effects(f))
}

fn is_atomic(f: &Fragment) -> bool {
    matches!(f.kind, FragKind::Box)
        && (f.style.float != Float::None || f.style.display.is_inline_level())
}

/// Where the absolutely positioned descendants of a box are clipped and
/// scrolled: as at their containing block, so a static `overflow` box
/// between the two does neither.
struct Abs {
    clip: Option<IRect>,
    round: Vec<RoundClip>,
    off: (f32, f32),
}

struct Painter<'a, 'c> {
    canvas: Canvas<'c>,
    o: &'a PaintOptions<'a>,
    bg_node: Option<NodeId>,
    canvas_bg: Color,
    metrics: HashMap<*const FontSpec, LineMetrics>,
    fw: f32,
    fh: f32,
    /// Offset added to every coordinate (CSS px): a translated subtree, or
    /// the origin of an offscreen buffer.
    off: (f32, f32),
    /// Outlines waiting for the end of their stacking context.
    outlines: Vec<shadow::Outline>,
    /// Text mode: where text goes instead of the canvas.
    text: Option<TextSink>,
    /// The page's root box: its `filter` covers the whole frame.
    root: *const Fragment,
    /// Something on the page has a `mix-blend-mode`.
    blends: bool,
    /// Layer pixels left to spend on effects, and how deep in layers.
    budget: usize,
    depth: u8,
}

/// The thickness of a scrollbar thumb (CSS px).
const SCROLLBAR: f32 = 4.0;

/// The most pixels an offscreen buffer for a transformed subtree may have.
const MAX_OFFSCREEN_PIXELS: usize = 4_000_000;
/// The widest or tallest an offscreen buffer may be.
const MAX_OFFSCREEN_SIDE: i64 = 8192;

/// Paint `layout` into `frame`.
pub fn paint(layout: &LayoutResult, frame: &mut Frame, o: &PaintOptions) {
    paint_with(layout, Canvas::new(frame), o, None);
}

/// Paint what is new since `last`, the trace of what `frame` shows; that is
/// all of it without one. `last` is then that of the frame. Returns where the
/// frame changed.
pub fn repaint(
    layout: &LayoutResult,
    frame: &mut Frame,
    o: &PaintOptions,
    last: &mut Option<Trace>,
) -> Vec<IRect> {
    let mut trace = Trace::new(frame.width, frame.height);
    paint_with(layout, Canvas::tracing(frame, &mut trace), o, None);
    let changes = last.as_ref().and_then(|old| trace.changes(old));
    *last = Some(trace);
    let changes = changes.unwrap_or_else(|| vec![frame.bounds()]);
    for r in &changes {
        paint_with(layout, Canvas::within(frame, *r), o, None);
    }
    changes
}

/// Paint `layout` (laid out with [`FontDb::on_grid`] fonts) into `frame`
/// without its text, and return the text that can be seen.
pub fn paint_text_mode(
    layout: &LayoutResult,
    frame: &mut Frame,
    o: &PaintOptions,
    cells: TextCells,
) -> Vec<TextRun> {
    paint_with(layout, Canvas::new(frame), o, Some(TextSink::new(cells)))
        .map_or_else(Vec::new, |t| t.finish(frame))
}

fn paint_with(
    layout: &LayoutResult,
    mut canvas: Canvas,
    o: &PaintOptions,
    text: Option<TextSink>,
) -> Option<TextSink> {
    let canvas_bg = col(layout.canvas_background, 1.0);
    let (fw, fh) = (canvas.frame.width as f32, canvas.frame.height as f32);
    canvas.clear(Color::rgba(canvas_bg.r, canvas_bg.g, canvas_bg.b, 255));
    let mut budget = effects::group_budget(fw as usize * fh as usize);
    let work = (&mut budget, 0, true);
    paint_at(layout, canvas, o, (0.0, 0.0), (fw, fh), 1.0, text, work)
}

/// Paint `layout` with its viewport's corner at `off` (CSS px) of a canvas
/// of `size` device pixels. Its effects may cost `budget`, at `depth` layers;
/// filters on its root need the canvas to be its own (`own`).
fn paint_at(
    layout: &LayoutResult,
    canvas: Canvas,
    o: &PaintOptions,
    off: (f32, f32),
    size: (f32, f32),
    alpha: f32,
    text: Option<TextSink>,
    (budget, depth, own): (&mut usize, u8, bool),
) -> Option<TextSink> {
    let Some(root) = &layout.root else {
        return text;
    };
    let mut p = Painter {
        canvas,
        o,
        bg_node: layout.background_node,
        canvas_bg: col(layout.canvas_background, 1.0),
        metrics: HashMap::new(),
        fw: size.0,
        fh: size.1,
        off,
        outlines: Vec::new(),
        text,
        root: std::ptr::from_ref(root),
        blends: effects::any_blend(root),
        budget: *budget,
        depth,
    };
    p.context(
        root,
        St {
            fixed: false,
            alpha,
        },
        None,
    );
    if let Some((r, c)) = o.marks.caret {
        let (r, c) = (p.dev(r, false), col(c, 1.0));
        match p.text.is_some() {
            true => p.put_cursor(r.x, r.y + r.h / 2.0, c),
            false => p.caret_line(r.x, r.y, r.h, c),
        }
    }
    *budget = p.budget;
    if own && p.text.is_none() {
        let filters = p.root_filters(root);
        if !filters.is_empty() && !p.canvas.lose() {
            cs_gfx::filter::apply(p.canvas.frame, &filters, cs_gfx::filter::Edge::Mirror);
        }
    }
    for h in o.highlights {
        let r = p.dev(*h, false);
        let c = if o.current_highlight.contains(h) {
            Color::rgba(255, 150, 50, 150)
        } else {
            Color::rgba(255, 230, 0, 110)
        };
        p.canvas.fill_rect(r, c);
    }
    p.text
}

impl<'a, 'c> Painter<'a, 'c> {
    fn dev(&self, r: Rect, fixed: bool) -> RectF {
        self.dev_at(r, fixed, self.off)
    }

    /// [`Painter::dev`] under the paint offset `off`.
    fn dev_at(&self, r: Rect, fixed: bool, off: (f32, f32)) -> RectF {
        let (ox, oy) = self.origin_at(fixed, off);
        let s = self.o.scale;
        let x0 = ((r.x - ox) * s).round();
        let y0 = ((r.y - oy) * s).round();
        let x1 = ((r.x + r.w - ox) * s).round();
        let y1 = ((r.y + r.h - oy) * s).round();
        RectF::new(x0, y0, x1 - x0, y1 - y0)
    }

    /// The document point (CSS px) at the device origin.
    fn origin(&self, fixed: bool) -> (f32, f32) {
        self.origin_at(fixed, self.off)
    }

    fn origin_at(&self, fixed: bool, off: (f32, f32)) -> (f32, f32) {
        let (sx, sy) = if fixed {
            (0.0, 0.0)
        } else {
            (self.o.scroll_x, self.o.scroll_y)
        };
        (sx - off.0, sy - off.1)
    }

    /// Run `body` with the children of `f` moved by its scroll offset.
    fn scrolled(&mut self, f: &Fragment, body: impl FnOnce(&mut Self)) {
        if f.scroll == (0.0, 0.0) {
            body(self);
        } else {
            let old = self.off;
            self.off = (old.0 - f.scroll.0, old.1 - f.scroll.1);
            body(self);
            self.off = old;
        }
    }

    /// Thin overlay scrollbar thumbs inside the padding box of a scroll
    /// container that the user can scroll and that overflows.
    fn scrollbars(&mut self, f: &Fragment, st: St) {
        if !f.is_scroll_container() {
            return;
        }
        let (ux, uy) = f.user_scrollable();
        let (mx, my) = f.max_scroll();
        let pb = f.padding_box();
        let c = Color::rgba(0, 0, 0, (100.0 * st.alpha).round() as u8);
        let thumb = |extent: f32, max: f32, at: f32| {
            let len = (extent * extent / (extent + max)).clamp(extent.min(8.0), extent);
            let pos = if max > 0.0 {
                (extent - len) * (at / max).clamp(0.0, 1.0)
            } else {
                0.0
            };
            (pos, len)
        };
        if uy && my > 0.5 && pb.h > 0.0 {
            let (pos, len) = thumb(pb.h, my, f.scroll.1);
            let r = Rect::new(pb.right() - SCROLLBAR - 1.0, pb.y + pos, SCROLLBAR, len);
            let r = self.dev(r, st.fixed);
            self.canvas.fill_rect(r, c);
        }
        if ux && mx > 0.5 && pb.w > 0.0 {
            let (pos, len) = thumb(pb.w, mx, f.scroll.0);
            let r = Rect::new(pb.x + pos, pb.bottom() - SCROLLBAR - 1.0, len, SCROLLBAR);
            let r = self.dev(r, st.fixed);
            self.canvas.fill_rect(r, c);
        }
    }

    fn on_screen(&self, r: &RectF) -> bool {
        r.right() >= 0.0 && r.bottom() >= 0.0 && r.x <= self.fw && r.y <= self.fh
    }

    /// Is `r` with `margin` (CSS px) around it in the part that is painted?
    /// (An outline is not clipped with its box.)
    fn shows(&self, r: &RectF, margin: f32) -> bool {
        let (c, m) = (self.canvas.part(), margin * self.o.scale);
        r.right() + m >= c.x as f32
            && r.bottom() + m >= c.y as f32
            && r.x - m <= c.right() as f32
            && r.y - m <= c.bottom() as f32
    }

    fn metrics(&mut self, spec: &Arc<FontSpec>) -> LineMetrics {
        let k = Arc::as_ptr(spec);
        if let Some(m) = self.metrics.get(&k) {
            return *m;
        }
        let m = self.o.fonts.metrics(spec);
        self.metrics.insert(k, m);
        m
    }

    fn clip_rect(&self, f: &Fragment, fixed: bool) -> IRect {
        self.dev(f.padding_box(), fixed).round_out()
    }

    fn clip_rect_at(&self, f: &Fragment, fixed: bool, off: (f32, f32)) -> IRect {
        self.dev_at(f.padding_box(), fixed, off).round_out()
    }

    /// The curve `f` clips its content to, if it clips both axes and has
    /// rounded corners: the inner edge of its border.
    fn round_clip(&self, f: &Fragment, fixed: bool, off: (f32, f32)) -> Option<RoundClip> {
        let s = &f.style;
        if !f.clip || s.overflow_x == Overflow::Visible || s.overflow_y == Overflow::Visible {
            return None;
        }
        let (rx, ry) = self.radii(f);
        let bw = f.border.map(|v| v * self.o.scale);
        let (rx, ry) = shrink_radii(rx, ry, bw);
        rx.iter()
            .zip(&ry)
            .any(|(x, y)| *x > 0.5 && *y > 0.5)
            .then(|| (self.dev_at(f.padding_box(), fixed, off), rx, ry))
    }

    /// Run `body` and take back what it painted outside each rounded clip.
    fn with_round(&mut self, clips: &[RoundClip], body: impl FnOnce(&mut Self)) {
        let saved: Vec<_> = clips
            .iter()
            .map(|c| self.canvas.begin_rounded_clip(c.0, c.1, c.2))
            .collect();
        body(self);
        for s in saved.into_iter().rev() {
            self.canvas.end_rounded_clip(s);
        }
    }

    fn with_clip(&mut self, clip: Option<IRect>, body: impl FnOnce(&mut Self)) {
        if let Some(c) = clip {
            self.canvas.push_clip(c);
            body(self);
            self.canvas.pop_clip();
        } else {
            body(self);
        }
    }

    /// Paint the stacking context rooted at `f`, through its transform.
    fn context(&mut self, f: &Fragment, st: St, clip: Option<IRect>) {
        match f.transform() {
            Xf::None => self.composited(f, st, clip, Parts::ALL),
            // singular, infinite or huge: nothing to see
            Xf::Degenerate => {}
            Xf::M(m) if m.is_translation() => {
                // a pure translation moves the subtree: no buffer needed
                let old = self.off;
                self.off = (old.0 + m.e, old.1 + m.f);
                self.composited(f, st, clip, Parts::ALL);
                self.off = old;
            }
            Xf::M(m) if self.text.is_some() && m.det() > 0.05 && text_mode::has_text(f) => {
                // characters cannot be turned or scaled: move the box's
                // middle to where it belongs and keep the text readable
                let r = f.rect;
                let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
                let (x, y) = m.apply(cx, cy);
                let old = self.off;
                self.off = (old.0 + x - cx, old.1 + y - cy);
                self.composited(f, st, clip, Parts::ALL);
                self.off = old;
            }
            Xf::M(m) => self.with_clip(clip, |p| p.transformed(f, st, &m)),
        }
    }

    /// Paint `f` and its subtree into a transparent buffer and draw the
    /// buffer into this canvas resampled through `m` (document space, the
    /// box's own transform with its origin applied).
    fn offscreen(&mut self, f: &Fragment, st: St, m: &Mat) {
        let vis = self.canvas.whole_clip();
        if vis.is_empty() {
            return;
        }
        let s = self.o.scale;
        let (ox, oy) = self.origin(st.fixed || f.fixed);
        // the subtree's extent in its own (untransformed) space, with room
        // for anti-aliasing, focus rings and the like
        let b = f.overflow_rect();
        let (bx0, by0, bx1, by1) = (b.x - 4.0, b.y - 4.0, b.right() + 4.0, b.bottom() + 4.0);
        if ![bx0, by0, bx1, by1].iter().all(|v| v.is_finite()) {
            return;
        }
        // device = s * (m(local) - origin); buffer device = local * se - at
        let to_dev = Mat::scale(s, s).mul(&Mat::translate(-ox, -oy)).mul(m);
        let mut k = m.det().abs().sqrt().clamp(1.0, 4.0);
        let (se, at, w, h) = loop {
            if k < 1.0 / 64.0 {
                return;
            }
            let se = s * k;
            let d0 = to_dev.mul(&Mat::scale(1.0 / se, 1.0 / se));
            let Some(inv0) = d0.inverse() else { return };
            let (vx0, vy0, vx1, vy1) = (
                vis.x as f32,
                vis.y as f32,
                vis.right() as f32,
                vis.bottom() as f32,
            );
            // where the visible device rectangle falls in buffer space
            let (sx0, sy0, sx1, sy1) = inv0.bounds(vx0, vy0, vx1 - vx0, vy1 - vy0);
            let x0 = (sx0 - 2.0).max(bx0 * se).floor();
            let y0 = (sy0 - 2.0).max(by0 * se).floor();
            let x1 = (sx1 + 2.0).min(bx1 * se).ceil();
            let y1 = (sy1 + 2.0).min(by1 * se).ceil();
            if ![x0, y0, x1, y1].iter().all(|v| v.is_finite()) || x1 <= x0 || y1 <= y0 {
                return;
            }
            let (w, h) = ((x1 - x0) as i64, (y1 - y0) as i64);
            let fits = w <= MAX_OFFSCREEN_SIDE
                && h <= MAX_OFFSCREEN_SIDE
                && (w * h) as usize <= MAX_OFFSCREEN_PIXELS
                && !cs_mem::would_exceed((w * h) as usize * 12);
            if fits {
                break (se, (x0, y0), w as u32, h as u32);
            }
            k = if k > 1.0 { 1.0 } else { k / 2.0 };
        };
        // buffer pixel -> device pixel
        let dm = to_dev
            .mul(&Mat::scale(1.0 / se, 1.0 / se))
            .mul(&Mat::translate(at.0, at.1));
        let Some(inv) = dm.inverse() else { return };
        let vis = self.canvas.clip();
        let (dx0, dy0, dx1, dy1) = dm.bounds(0.0, 0.0, w as f32, h as f32);
        let x0 = (dx0.floor().max(vis.x as f32)) as i32;
        let y0 = (dy0.floor().max(vis.y as f32)) as i32;
        let x1 = (dx1.ceil().min(vis.right() as f32)) as i32;
        let y1 = (dy1.ceil().min(vis.bottom() as f32)) as i32;
        let landing = IRect::new(x0, y0, x1 - x0, y1 - y0);
        if landing.is_empty() {
            return;
        }
        // paint it
        let o2 = PaintOptions {
            media: self.o.media,
            fonts: self.o.fonts,
            scale: se,
            scroll_x: 0.0,
            scroll_y: 0.0,
            images: self.o.images,
            backgrounds: self.o.backgrounds,
            focus: self.o.focus,
            marks: self.o.marks,
            highlights: &[],
            current_highlight: &[],
            frames: self.o.frames,
        };
        let mut buffer = Frame::filled(w, h, [0, 0, 0, 0]);
        let mut trace = self.canvas.traces().then(|| Trace::new(w, h));
        let mut p = Painter {
            canvas: match &mut trace {
                Some(t) => Canvas::tracing(&mut buffer, t),
                None => Canvas::new(&mut buffer),
            },
            o: &o2,
            bg_node: self.bg_node,
            canvas_bg: self.canvas_bg,
            metrics: HashMap::new(),
            fw: w as f32,
            fh: h as f32,
            off: (-at.0 / se, -at.1 / se),
            outlines: Vec::new(),
            text: None,
            root: self.root,
            blends: self.blends,
            budget: self.budget,
            depth: self.depth + 1,
        };
        // inside, nothing is fixed: a fixed box in a transformed one
        // is contained by it
        let inside = St {
            fixed: false,
            alpha: st.alpha,
        };
        p.composited(f, inside, None, Parts::INNER);
        self.budget = p.budget;
        drop(p);
        if let Some(t) = trace {
            let key = |k: &mut Key| {
                k.f(&[inv.a, inv.b, inv.c, inv.d, inv.e, inv.f]);
            };
            return self.canvas.note_layer(landing, &t, true, key);
        }
        let tex = buffer.pixels;
        let fw = self.canvas.frame.width as usize;
        let snap = |t: f32| {
            if t < 1.0e-3 {
                0.0
            } else if t > 1.0 - 1.0e-3 {
                1.0
            } else {
                t
            }
        };
        let texel = |x: i64, y: i64| -> [f32; 4] {
            if x < 0 || y < 0 || x >= w as i64 || y >= h as i64 {
                return [0.0; 4];
            }
            let i = (y as usize * w as usize + x as usize) * 4;
            [
                tex[i] as f32,
                tex[i + 1] as f32,
                tex[i + 2] as f32,
                tex[i + 3] as f32,
            ]
        };
        for y in y0..y1 {
            for x in x0..x1 {
                let (u, v) = inv.apply(x as f32 + 0.5, y as f32 + 0.5);
                if u < 0.0 || v < 0.0 || u > w as f32 || v > h as f32 {
                    continue;
                }
                let (fu, fv) = (u - 0.5, v - 0.5);
                let (ix, iy) = (fu.floor(), fv.floor());
                let (tx, ty) = (snap(fu - ix), snap(fv - iy));
                let (ix, iy) = (ix as i64, iy as i64);
                let p = [
                    texel(ix, iy),
                    texel(ix + 1, iy),
                    texel(ix, iy + 1),
                    texel(ix + 1, iy + 1),
                ];
                let wt = [
                    (1.0 - tx) * (1.0 - ty),
                    tx * (1.0 - ty),
                    (1.0 - tx) * ty,
                    tx * ty,
                ];
                let mut c = [0f32; 4];
                for (q, wq) in p.iter().zip(wt) {
                    for ch in 0..4 {
                        c[ch] += q[ch] * wq;
                    }
                }
                if c[3] < 0.5 {
                    continue;
                }
                let inv_a = 1.0 - c[3] / 255.0;
                let i = (y as usize * fw + x as usize) * 4;
                let d = &mut self.canvas.frame.pixels[i..i + 4];
                for ch in 0..4 {
                    d[ch] = (c[ch] + d[ch] as f32 * inv_a + 0.5).min(255.0) as u8;
                }
            }
        }
    }

    /// Paint the stacking context rooted at `f` (its transform and effects,
    /// if any, already dealt with).
    fn context_body(&mut self, f: &Fragment, st: St, clip: Option<IRect>) {
        let st = St {
            fixed: st.fixed,
            alpha: st.alpha * f.style.opacity,
        };
        self.stacked(f, st, clip);
    }

    /// [`Painter::context_body`] with `f`'s opacity already in `st`.
    fn stacked(&mut self, f: &Fragment, st: St, clip: Option<IRect>) {
        if self.canvas.is_lost() {
            return;
        }
        let st = St {
            fixed: st.fixed || f.fixed,
            ..st
        };
        let mut layers = Vec::new();
        let mut order = 0;
        let inner = if f.clip {
            Some(self.intersect(clip, self.clip_rect(f, st.fixed)))
        } else {
            clip
        };
        let base = self.off;
        let off = (base.0 - f.scroll.0, base.1 - f.scroll.1);
        let round: Vec<RoundClip> = self.round_clip(f, st.fixed, self.off).into_iter().collect();
        // a context that positions nothing (only faded, say) does not clip
        // or scroll the boxes that are positioned outside it
        let abs = if f.positioned || f.node.is_none() {
            Abs {
                clip: inner,
                round: round.clone(),
                off,
            }
        } else {
            Abs {
                clip,
                round: Vec::new(),
                off: base,
            }
        };
        self.collect(
            f,
            st.fixed,
            (inner, &round),
            &abs,
            off,
            base,
            &mut layers,
            &mut order,
        );
        layers.lean_sort_by_key(|l| (l.z, l.order));
        let outlines = self.outlines.len();
        self.with_clip(clip, |p| p.own(f, st));
        for l in layers.iter().filter(|l| l.z < 0) {
            self.layer(l, st.alpha);
        }
        self.with_clip(clip, |p| p.flow(f, st));
        for l in layers.iter().filter(|l| l.z >= 0) {
            self.layer(l, st.alpha);
        }
        self.with_clip(clip, |p| p.flush_outlines(outlines));
    }

    fn intersect(&self, a: Option<IRect>, b: IRect) -> IRect {
        match a {
            Some(a) => a.intersect(&b),
            None => b,
        }
    }

    /// Collect the layers among the descendants of `f`, whose children
    /// are painted under the offset `off`; `base` is the offset of the
    /// stacking context (for fixed boxes, which scrolled ancestors don't
    /// move).
    #[allow(clippy::too_many_arguments)]
    fn collect<'f>(
        &self,
        f: &'f Fragment,
        fixed: bool,
        (clip, round): (Option<IRect>, &[RoundClip]),
        abs: &Abs,
        off: (f32, f32),
        base: (f32, f32),
        out: &mut Vec<Layer<'f>>,
        order: &mut usize,
    ) {
        for c in &f.children {
            let cfixed = fixed || c.fixed;
            // a fixed box isn't clipped or moved by scrolled ancestors
            let (cclip, cround, coff) = if c.fixed && !fixed {
                (None, &[][..], base)
            } else if c.positioned && c.style.position == Position::Absolute {
                (abs.clip, &abs.round[..], abs.off)
            } else {
                (clip, round, off)
            };
            if is_layer(c) {
                let context = c.style.z_index.is_some()
                    || c.style.opacity < 1.0
                    || c.fixed
                    || c.sticky.is_some()
                    || !matches!(c.transform(), Xf::None)
                    || effects::has_effects(c);
                out.push(Layer {
                    z: c.style.z_index.unwrap_or(0),
                    order: *order,
                    f: c,
                    fixed: cfixed,
                    clip: cclip,
                    round: cround.to_vec(),
                    context,
                    off: coff,
                });
                *order += 1;
                if context {
                    continue;
                }
            }
            let inner = if c.clip {
                Some(self.intersect(cclip, self.clip_rect_at(c, cfixed, coff)))
            } else {
                cclip
            };
            let noff = (coff.0 - c.scroll.0, coff.1 - c.scroll.1);
            let mut inner_round = cround.to_vec();
            inner_round.extend(self.round_clip(c, cfixed, coff));
            let own;
            let cabs = if c.positioned {
                own = Abs {
                    clip: inner,
                    round: inner_round.clone(),
                    off: noff,
                };
                &own
            } else {
                abs
            };
            self.collect(
                c,
                cfixed,
                (inner, &inner_round),
                cabs,
                noff,
                base,
                out,
                order,
            );
        }
    }

    fn layer(&mut self, l: &Layer, alpha: f32) {
        let st = St {
            fixed: l.fixed,
            alpha,
        };
        let old = self.off;
        self.off = l.off;
        self.with_round(&l.round, |p| {
            if l.context {
                p.context(l.f, st, l.clip);
            } else {
                p.with_clip(l.clip, |p| {
                    p.own(l.f, st);
                    p.flow(l.f, st);
                });
            }
        });
        self.off = old;
    }

    /// A layer's own painting: backgrounds and borders, and the content of
    /// a replaced element (image, form control, embed), which has no
    /// children for `flow` to paint.
    fn own(&mut self, f: &Fragment, st: St) {
        self.decorations(f, st);
        if matches!(
            f.kind,
            FragKind::Image { .. } | FragKind::Control(_) | FragKind::Embed | FragKind::Svg(_)
        ) {
            self.replaced(f, st);
        }
    }

    /// Paint the in-flow content of `f` (not its own decorations).
    fn flow(&mut self, f: &Fragment, st: St) {
        let clip = f.clip.then(|| self.clip_rect(f, st.fixed));
        let round = self.round_clip(f, st.fixed, self.off);
        self.with_clip(clip, |p| {
            p.with_round(round.as_slice(), |p| {
                p.scrolled(f, |p| {
                    p.phase_blocks(f, st);
                    p.phase_floats(f, st);
                    p.phase_inline(f, st);
                })
            })
        });
        self.scrollbars(f, st);
    }

    fn sub(&mut self, c: &Fragment, st: St, body: impl FnOnce(&mut Self, St)) {
        let st = St {
            fixed: st.fixed || c.fixed,
            alpha: st.alpha,
        };
        if c.clip {
            let r = self.clip_rect(c, st.fixed);
            let round = self.round_clip(c, st.fixed, self.off);
            self.canvas.push_clip(r);
            self.with_round(round.as_slice(), |p| p.scrolled(c, |p| body(p, st)));
            self.canvas.pop_clip();
        } else {
            body(self, st);
        }
    }

    fn phase_blocks(&mut self, f: &Fragment, st: St) {
        for c in &f.children {
            if is_layer(c) || is_atomic(c) || !matches!(c.kind, FragKind::Box) {
                continue;
            }
            self.decorations(
                c,
                St {
                    fixed: st.fixed || c.fixed,
                    ..st
                },
            );
            self.sub(c, st, |p, st| p.phase_blocks(c, st));
        }
    }

    fn phase_floats(&mut self, f: &Fragment, st: St) {
        for c in &f.children {
            if is_layer(c) || !matches!(c.kind, FragKind::Box) {
                continue;
            }
            if c.style.float != Float::None {
                self.atomic(c, st);
            } else if !is_atomic(c) {
                self.sub(c, st, |p, st| p.phase_floats(c, st));
            }
        }
    }

    fn phase_inline(&mut self, f: &Fragment, st: St) {
        for c in &f.children {
            if is_layer(c) {
                continue;
            }
            let cst = St {
                fixed: st.fixed || c.fixed,
                ..st
            };
            match &c.kind {
                FragKind::Box if c.style.float != Float::None => {}
                FragKind::Box if is_atomic(c) => self.atomic(c, st),
                FragKind::Box => {
                    self.sub(c, st, |p, st| p.phase_inline(c, st));
                    self.scrollbars(c, cst);
                }
                FragKind::InlineBox => {
                    self.decorations(c, cst);
                    self.phase_inline(c, cst);
                }
                FragKind::Text { .. } => self.text(c, cst),
                FragKind::Image { .. }
                | FragKind::Control(_)
                | FragKind::Embed
                | FragKind::Svg(_) => {
                    self.decorations(c, cst);
                    self.replaced(c, cst);
                }
                FragKind::SvgShape => {}
                FragKind::Marker { .. } => self.marker(c, cst),
                FragKind::Placeholder(_) => {}
            }
        }
    }

    /// Floats and inline-blocks paint like their own stacking contexts.
    fn atomic(&mut self, c: &Fragment, st: St) {
        let st = St {
            fixed: st.fixed || c.fixed,
            ..st
        };
        self.decorations(c, st);
        self.flow(c, st);
    }

    /// The broken-image icon at the top left of `f`'s border box, one device
    /// square per cell of `BROKEN_ICON`.
    fn broken_icon(&mut self, f: &Fragment, st: St) {
        let origin = self.dev(
            Rect::new(f.rect.x + f.border[3], f.rect.y + f.border[0], 16.0, 16.0),
            st.fixed,
        );
        let cell = origin.w / 16.0;
        let a = (255.0 * st.alpha) as u8;
        for (y, row) in BROKEN_ICON.iter().enumerate() {
            for (x, c) in row.bytes().enumerate() {
                let [r, g, b] = match c {
                    b'g' => ICON_BORDER,
                    b'w' => [255, 255, 255],
                    b'b' => ICON_SKY,
                    b'G' => ICON_HILL,
                    _ => continue,
                };
                let cell_rect = RectF::new(
                    origin.x + x as f32 * cell,
                    origin.y + y as f32 * cell,
                    cell,
                    cell,
                );
                self.canvas.fill_rect(cell_rect, Color::rgba(r, g, b, a));
            }
        }
    }

    /// The border box's corner radii (horizontal, vertical), in device
    /// pixels, scaled down together to fit the box (CSS Backgrounds 5.5).
    fn radii(&self, f: &Fragment) -> ([f32; 4], [f32; 4]) {
        let s = &f.style;
        let br = f.box_rect();
        let mut rx = [0.0f32; 4];
        let mut ry = [0.0f32; 4];
        for i in 0..4 {
            rx[i] = s.border_radius[i].resolve(br.w).max(0.0);
            ry[i] = s.border_radius_y[i].resolve(br.h).max(0.0);
        }
        // the corner order is tl, tr, br, bl: sums along each side
        let fit = |len: f32, sum: f32| if sum > len { len / sum } else { 1.0 };
        let k = fit(br.w, rx[0] + rx[1])
            .min(fit(br.w, rx[3] + rx[2]))
            .min(fit(br.h, ry[0] + ry[3]))
            .min(fit(br.h, ry[1] + ry[2]));
        let sc = k * self.o.scale;
        (rx.map(|v| v * sc), ry.map(|v| v * sc))
    }

    fn decorations(&mut self, f: &Fragment, st: St) {
        let s = &f.style;
        if !s.visible
            || matches!(
                f.kind,
                FragKind::Text { .. }
                    | FragKind::Marker { .. }
                    | FragKind::Placeholder(_)
                    | FragKind::SvgShape
            )
        {
            return;
        }
        let mut r = self.dev(f.box_rect(), st.fixed);
        if r.is_empty() || !self.on_screen(&r) || !self.shows(&r, effects::margin(f)) {
            return;
        }
        if f.broken_icon {
            self.broken_icon(f, st);
        }
        // a fieldset's background and border start at its legend's middle
        let inset = f.border_top_inset * self.o.scale;
        if inset > 0.0 {
            r.y += inset;
            r.h = (r.h - inset).max(0.0);
        }
        let (rrx, rry) = self.radii(f);
        let rounded = rrx.iter().zip(&rry).any(|(x, y)| *x > 0.5 && *y > 0.5);
        if !s.box_shadow.is_empty() {
            self.outer_shadows(f, r, (rrx, rry), st);
        }
        self.queue_outline(f, r, (rrx, rry), st);
        // masked elements (icon sprites) would paint as solid boxes
        let skip_bg =
            (f.node.is_some() && f.node == self.bg_node && matches!(f.kind, FragKind::Box))
                || s.has_mask;
        let bg = s.resolve(s.background_color);
        let bg_c = col(bg, st.alpha);
        // native-looking controls: laid out with 2px borders, painted with a
        // thin rounded one (like Chromium's themed controls)
        if s.appearance
            && f.border.iter().all(|b| (*b - 2.0).abs() < 0.01)
            && s.border_color.iter().all(|c| *c == s.border_color[0])
            && !rounded
        {
            let t = self.o.scale.round().max(1.0);
            let rad = 3.0 * self.o.scale;
            let bc = col(s.resolve(s.border_color[0]), st.alpha);
            let inner = r.inset(t, t, t, t);
            let ir = [(rad - t).max(0.0); 4];
            let fill = if bg.is_transparent() {
                Color::rgba(255, 255, 255, (255.0 * st.alpha) as u8)
            } else {
                bg_c
            };
            if fill.a == 255 {
                self.canvas.fill_rounded_rect(r, [rad; 4], bc);
            } else {
                // a translucent fill must not let the frame show through
                self.canvas
                    .fill_rounded_ring(r, [rad; 4], [rad; 4], Some((inner, ir, ir)), bc);
            }
            self.canvas.fill_rounded_rect(inner, ir, fill);
            if self.o.focus.is_some() && f.node == self.o.focus {
                let ring = Color::rgba(16, 16, 16, 255);
                self.canvas
                    .draw_border(r, [t; 4], [ring; 4], [BorderStyle::Solid; 4]);
            }
            return;
        }
        if !skip_bg {
            // the painting area: the border box, or inside the border or
            // the padding
            let sc = self.o.scale;
            let bw = f.border.map(|v| v * sc);
            let pw = f.padding.map(|v| v * sc);
            let inset_for = |b: BgBox| -> [f32; 4] {
                let mut o = [0.0f32; 4];
                for i in 0..4 {
                    o[i] = match b {
                        BgBox::Border => 0.0,
                        BgBox::Padding => bw[i],
                        BgBox::Content => bw[i] + pw[i],
                    };
                }
                o
            };
            let ci = inset_for(s.background_clip);
            let clip_r = r.inset(ci[0], ci[1], ci[2], ci[3]);
            let (crx, cry) = shrink_radii(rrx, rry, ci);
            let oi = inset_for(s.background_origin);
            let origin = r.inset(oi[0], oi[1], oi[2], oi[3]);
            if !bg.is_transparent() {
                if rounded {
                    self.canvas.fill_rounded_rect_xy(clip_r, crx, cry, bg_c);
                } else {
                    self.canvas.fill_rect(clip_r, bg_c);
                }
            }
            let mode = s.background_blend_mode;
            match &s.background_image {
                BgImage::None => {}
                BgImage::Url(u) => {
                    if let Some(img) = (self.o.backgrounds)(u) {
                        if mode.is_normal() || self.text.is_some() {
                            self.bg_image(f, &img, st, (r, rrx, rry));
                        } else {
                            self.blended_background(clip_r, mode, |p, (dx, dy)| {
                                let r = RectF::new(r.x + dx, r.y + dy, r.w, r.h);
                                p.bg_image(f, &img, st, (r, rrx, rry));
                            });
                        }
                    }
                }
                image => {
                    let (alpha, sc) = (st.alpha, self.o.scale);
                    if mode.is_normal() || self.text.is_some() {
                        let clip = (clip_r, crx, cry);
                        effects::gradient(&mut self.canvas, image, origin, clip, alpha, sc);
                    } else {
                        self.blended_background(clip_r, mode, |p, (dx, dy)| {
                            let to = |r: RectF| RectF::new(r.x + dx, r.y + dy, r.w, r.h);
                            let clip = (to(clip_r), crx, cry);
                            effects::gradient(&mut p.canvas, image, to(origin), clip, alpha, sc);
                        });
                    }
                }
            }
        }
        if s.box_shadow.iter().any(|b| b.inset) && !skip_bg {
            let bw = f.border.map(|v| v * self.o.scale);
            let p = r.inset(bw[0], bw[1], bw[2], bw[3]);
            let pr = shrink_radii(rrx, rry, bw);
            self.inset_shadows(f, p, pr, st);
        }
        // borders
        let s_ = self.o.scale;
        let mut w = [0.0f32; 4];
        let drawn = f.paint_border.unwrap_or(f.border);
        for i in 0..4 {
            if drawn[i] > 0.0 && s.border_style[i].visible() {
                w[i] = (drawn[i] * s_).round().max(1.0);
            }
        }
        if w.iter().any(|v| *v > 0.0) {
            let mut colors = [Color::BLACK; 4];
            let mut styles = [BorderStyle::Solid; 4];
            for i in 0..4 {
                let c = col(s.resolve(s.border_color[i]), st.alpha);
                let (c, bs) = match s.border_style[i] {
                    CssBorder::None | CssBorder::Hidden => (c, BorderStyle::None),
                    CssBorder::Solid => (c, BorderStyle::Solid),
                    CssBorder::Dashed => (c, BorderStyle::Dashed),
                    CssBorder::Dotted => (c, BorderStyle::Dotted),
                    CssBorder::Double => (c, BorderStyle::Double),
                    CssBorder::Inset => (border_side_color(c, i, true), BorderStyle::Solid),
                    CssBorder::Outset => (border_side_color(c, i, false), BorderStyle::Solid),
                    // two halves: the outer one like an outset (ridge) or
                    // inset (groove) side, the inner one the opposite
                    CssBorder::Ridge => (
                        border_side_color(c, i, false),
                        BorderStyle::TwoTone(border_side_color(c, i, true)),
                    ),
                    CssBorder::Groove => (
                        border_side_color(c, i, true),
                        BorderStyle::TwoTone(border_side_color(c, i, false)),
                    ),
                };
                colors[i] = c;
                styles[i] = bs;
            }
            // one colour, all solid: a rounded ring, whatever the widths
            let ring = colors.iter().all(|c| *c == colors[0])
                && styles.iter().all(|x| *x == BorderStyle::Solid);
            if rounded && ring && !skip_bg {
                let inner = r.inset(w[0], w[1], w[2], w[3]);
                let (irx, iry) = shrink_radii(rrx, rry, w);
                self.canvas
                    .fill_rounded_ring(r, rrx, rry, Some((inner, irx, iry)), colors[0]);
            } else if let Some((g0, g1)) = f.border_gap.filter(|_| w[0] > 0.0) {
                // the legend interrupts the top border: draw the sides
                // left and right of it whole, and under it without the top
                let x0 = self
                    .dev(Rect::new(f.rect.x + g0, f.rect.y, 0.0, 0.0), st.fixed)
                    .x;
                let x1 = self
                    .dev(Rect::new(f.rect.x + g1, f.rect.y, 0.0, 0.0), st.fixed)
                    .x;
                let band = |x: f32, w: f32| RectF::new(x, r.y - 1.0, w, r.h + 2.0).round_out();
                let mut w_mid = w;
                w_mid[0] = 0.0;
                for (clip, widths) in [
                    (band(r.x - 1.0, x0 - r.x + 1.0), w),
                    (band(x1, r.right() - x1 + 1.0), w),
                    (band(x0, x1 - x0), w_mid),
                ] {
                    self.canvas.push_clip(clip);
                    self.canvas.draw_border(r, widths, colors, styles);
                    self.canvas.pop_clip();
                }
            } else if rounded && !skip_bg && f.paint_border.is_none() {
                self.canvas
                    .draw_rounded_border(r, rrx, rry, w, colors, styles);
            } else {
                let o = f.paint_offset;
                let mut br = f.box_rect();
                br.translate(o[0], o[1]);
                // collapsed borders sit on whole pixels
                let rb = if f.paint_border.is_some() {
                    self.dev(br, st.fixed)
                } else {
                    r
                };
                self.canvas.draw_border(rb, w, colors, styles);
            }
        }
        if self.o.focus.is_some()
            && f.node == self.o.focus
            && matches!(
                f.kind,
                FragKind::Control(_) | FragKind::InlineBox | FragKind::Box | FragKind::Image { .. }
            )
        {
            let ring = Color::rgba(26, 115, 232, 220);
            let o = RectF::new(r.x - 2.0, r.y - 2.0, r.w + 4.0, r.h + 4.0);
            self.canvas
                .draw_border(o, [2.0; 4], [ring; 4], [BorderStyle::Solid; 4]);
        }
    }

    /// `outer`: the border box in device pixels with its corner radii.
    fn bg_image(
        &mut self,
        f: &Fragment,
        img: &Arc<Raster>,
        st: St,
        outer: (RectF, [f32; 4], [f32; 4]),
    ) {
        let s = &f.style;
        let tiling = Tiling {
            origin: s.background_origin,
            clip: s.background_clip,
            position: &s.background_position,
            size: &s.background_size,
            repeat: s.background_repeat,
        };
        self.tile_image(f, img, st, outer, &tiling);
    }

    /// Draw `img` over one of `f`'s boxes, sized, placed and repeated as
    /// `t` says.
    fn tile_image(
        &mut self,
        f: &Fragment,
        img: &Arc<Raster>,
        st: St,
        outer: (RectF, [f32; 4], [f32; 4]),
        t: &Tiling,
    ) {
        let s = &f.style;
        let box_of = |b: BgBox| {
            let r = f.box_rect();
            let mut o = [0.0f32; 4];
            for (i, v) in o.iter_mut().enumerate() {
                *v = match b {
                    BgBox::Border => 0.0,
                    BgBox::Padding => f.border[i],
                    BgBox::Content => f.border[i] + f.padding[i],
                };
            }
            Rect::new(
                r.x + o[3],
                r.y + o[0],
                (r.w - o[1] - o[3]).max(0.0),
                (r.h - o[0] - o[2]).max(0.0),
            )
        };
        let pb = box_of(t.origin);
        let (iw, ih) = (img.width as f32, img.height as f32);
        if iw <= 0.0 || ih <= 0.0 || pb.w <= 0.0 || pb.h <= 0.0 {
            return;
        }
        let (w, h) = match t.size {
            BgSize::Auto => (iw, ih),
            BgSize::Cover => {
                let k = (pb.w / iw).max(pb.h / ih);
                (iw * k, ih * k)
            }
            BgSize::Contain => {
                let k = (pb.w / iw).min(pb.h / ih);
                (iw * k, ih * k)
            }
            BgSize::Explicit(a, b) => match (a.resolve(pb.w), b.resolve(pb.h)) {
                (Some(w), Some(h)) => (w, h),
                (Some(w), None) => (w, w * ih / iw),
                (None, Some(h)) => (h * iw / ih, h),
                (None, None) => (iw, ih),
            },
        };
        if w * self.o.scale < 1.0 || h * self.o.scale < 1.0 {
            return;
        }
        let x0 = pb.x + t.position.0.resolve(pb.w - w);
        let y0 = pb.y + t.position.1.resolve(pb.h - h);
        let (rx, ry) = match t.repeat {
            BgRepeat::Repeat => (true, true),
            BgRepeat::RepeatX => (true, false),
            BgRepeat::RepeatY => (false, true),
            BgRepeat::NoRepeat => (false, false),
        };
        let area = box_of(t.clip);
        let xs: Vec<f32> = if rx {
            let mut x = x0 - ((x0 - area.x) / w).ceil().max(0.0) * w;
            let mut v = Vec::new();
            while x < area.right() && v.len() < 2000 {
                v.push(x);
                x += w;
            }
            v
        } else {
            vec![x0]
        };
        let ys: Vec<f32> = if ry {
            let mut y = y0 - ((y0 - area.y) / h).ceil().max(0.0) * h;
            let mut v = Vec::new();
            while y < area.bottom() && v.len() < 2000 {
                v.push(y);
                y += h;
            }
            v
        } else {
            vec![y0]
        };
        if xs.len() * ys.len() > 20_000 {
            return;
        }
        let clip = self.dev(area, st.fixed).round_out();
        // the painting area's own rounded edge
        let sc = self.o.scale;
        let ci: [f32; 4] = std::array::from_fn(|i| match t.clip {
            BgBox::Border => 0.0,
            BgBox::Padding => f.border[i] * sc,
            BgBox::Content => (f.border[i] + f.padding[i]) * sc,
        });
        let (crx, cry) = shrink_radii(outer.1, outer.2, ci);
        let carea = outer.0.inset(ci[0], ci[1], ci[2], ci[3]);
        let corners = self.canvas.begin_rounded_clip(carea, crx, cry);
        self.canvas.push_clip(clip);
        // an SVG image is rendered at the tile's size (every tile is the
        // same size, give or take rounding, so the rendering is cached)
        let tile = self.dev(Rect::new(0.0, 0.0, w, h), st.fixed);
        let Some(px) = self.pixels_for(img, &tile) else {
            self.canvas.pop_clip();
            self.canvas.end_rounded_clip(corners);
            return;
        };
        let image = px.image();
        for &y in &ys {
            for &x in &xs {
                let d = self.dev(Rect::new(x, y, w, h), st.fixed);
                if self.on_screen(&d) && self.shows(&d, 1.0) {
                    self.canvas.draw_image_sampled(
                        &image,
                        d,
                        st.alpha,
                        sampling(s.image_rendering),
                    );
                }
            }
        }
        self.canvas.pop_clip();
        self.canvas.end_rounded_clip(corners);
    }

    fn text(&mut self, f: &Fragment, st: St) {
        let FragKind::Text {
            run,
            font,
            baseline,
            deco,
            text,
            ..
        } = &f.kind
        else {
            return;
        };
        if !f.style.visible {
            return;
        }
        let r = self.dev(f.rect, st.fixed);
        let near = RectF::new(r.x - 4.0, r.y - 4.0, r.w + 8.0, r.h + 8.0);
        if !self.on_screen(&near) || !self.shows(&r, effects::margin(f)) {
            return;
        }
        let s = self.o.scale;
        let (ox, oy) = self.origin(st.fixed);
        let x = (f.rect.x - ox) * s;
        let by = (baseline - oy) * s;
        let color = col(f.style.color, st.alpha);
        let sel = self.o.marks.selected(f);
        if self.text.is_some() {
            let look = Look {
                underline: deco.underline.is_some(),
                strike: deco.line_through.is_some(),
                ..Look::of(f)
            };
            let mut text = Cow::from(text);
            if text.contains('\u{AD}') {
                // the grid gives a soft hyphen a cell only where it shows
                let shows = run.glyphs.last().is_some_and(|g| g.advance > 0.0);
                let end = text.ends_with('\u{AD}') && shows;
                text = (text.replace('\u{AD}', "") + if end { "-" } else { "" }).into();
            }
            if run.rtl {
                text = cs_font::arabic::left_to_right(&text).into();
            }
            let y = (f.rect.y - oy) * s;
            let sel: Vec<_> = sel.iter().map(|(a, b)| (a * s, b * s)).collect();
            self.put_selected(&text, x, y, color, look, &sel);
            return;
        }
        if let Some((a, b)) = sel {
            let r = RectF::new(x + a * s, r.y, (b - a) * s, r.h);
            self.canvas.fill_rect(r, SELECTED);
        }
        if !f.style.text_shadow.is_empty() {
            self.text_shadows(f, run, font, r, x, by, st);
        }
        self.canvas
            .draw_run_scaled(self.o.fonts, run, font, x, by, s, color, false);
        if !deco.is_none() {
            let m = self.metrics(font);
            let th = (m.underline_thickness * s).round().max(1.0);
            let w = f.rect.w * s;
            let mut line = |d: Option<cs_layout::DecoLine>, y: f32, dir: f32| {
                if let Some(d) = d {
                    let th = d.thickness.map_or(th, |t| (t * s).round().max(1.0));
                    let c = col(d.color, st.alpha);
                    deco_line(
                        &mut self.canvas,
                        d.style,
                        (x, (y * s).round()),
                        w,
                        th,
                        dir,
                        c,
                    );
                }
            };
            line(
                deco.underline,
                baseline - oy + m.underline_position.max(1.0 / s),
                1.0,
            );
            line(deco.overline, baseline - oy - m.ascent, -1.0);
            line(
                deco.line_through,
                baseline - oy - m.x_height.max(font.size * 0.25) * 0.55,
                0.0,
            );
        }
    }

    fn marker(&mut self, f: &Fragment, st: St) {
        let FragKind::Marker {
            text,
            font,
            baseline,
            bullet,
        } = &f.kind
        else {
            return;
        };
        if !f.style.visible {
            return;
        }
        let r = self.dev(f.rect, st.fixed);
        if !self.on_screen(&r) || !self.shows(&r, effects::margin(f)) {
            return;
        }
        let c = col(f.style.color, st.alpha);
        if let Some((cw, ch)) = self.cell() {
            let y = r.y + (r.h - ch) / 2.0;
            let x = match bullet {
                Some(_) => r.x + (r.w - cw) / 2.0,
                None => r.x,
            };
            let text = visual_line(text, false);
            self.put_text(&text, x, y, c, Look::of(f));
            return;
        }
        match bullet {
            Some('•') => self.canvas.fill_rounded_rect(r, [r.w / 2.0; 4], c),
            Some('◦') => {
                self.canvas.fill_rounded_rect(r, [r.w / 2.0; 4], c);
                let t = (r.w * 0.22).max(1.0);
                let inner = r.inset(t, t, t, t);
                self.canvas
                    .fill_rounded_rect(inner, [inner.w / 2.0; 4], self.canvas_bg);
            }
            Some(m @ ('▾' | '▸')) => {
                let at = |x: f32, y: f32| (r.x + r.w * x, r.y + r.h * y);
                let p = match m {
                    '▾' => vec![at(0.0, 0.07), at(1.0, 0.07), at(0.5, 0.93)],
                    _ => vec![at(0.07, 0.0), at(0.93, 0.5), at(0.07, 1.0)],
                };
                self.canvas.fill_path(
                    &[p],
                    cs_gfx::FillRule::NonZero,
                    &cs_gfx::Shader::Solid(c),
                    &[],
                );
            }
            Some(_) => self.canvas.fill_rect(r, c),
            None => {
                let s = self.o.scale;
                let oy = self.origin(st.fixed).1;
                let spec = FontSpec {
                    size: font.size * s,
                    ..(**font).clone()
                };
                self.canvas
                    .draw_text(self.o.fonts, text, &spec, r.x, (baseline - oy) * s, c);
            }
        }
    }

    fn content_box(&self, f: &Fragment, fixed: bool) -> RectF {
        let r = Rect::new(
            f.rect.x + f.border[3] + f.padding[3],
            f.rect.y + f.border[0] + f.padding[0],
            (f.rect.w - f.border[1] - f.border[3] - f.padding[1] - f.padding[3]).max(0.0),
            (f.rect.h - f.border[0] - f.border[2] - f.padding[0] - f.padding[2]).max(0.0),
        );
        self.dev(r, fixed)
    }

    fn replaced(&mut self, f: &Fragment, st: St) {
        if !f.style.visible {
            return;
        }
        let r = self.dev(f.rect, st.fixed);
        // an SVG can draw outside of its box
        let inside = !matches!(&f.kind, FragKind::Svg(s) if !s.clip);
        if !self.on_screen(&r) || (inside && !self.shows(&r, effects::margin(f))) {
            return;
        }
        self.replaced_content(f, st);
        if self.o.marks.selected(f).is_some() {
            self.canvas.fill_rect(r, SELECTED);
        }
    }

    fn replaced_content(&mut self, f: &Fragment, st: St) {
        let cb = self.content_box(f, st.fixed);
        match &f.kind {
            FragKind::Image { node } => {
                self.image(f, *node, cb, st);
                self.media_controls(f, cb, st);
            }
            FragKind::Control(c) => self.control(f, c, cb, st),
            FragKind::Svg(scene) => self.svg(scene, cb, st),
            FragKind::Embed => {
                if f.node.is_some_and(|n| self.embedded(f, n, cb, st)) {
                    return;
                }
                let media = f.node.and_then(|n| (self.o.media)(n));
                if media.is_some() {
                    self.media_controls(f, cb, st);
                    return;
                }
                let s = &f.style;
                if s.background_color == cs_css::values::CColor::Rgba(cs_css::Color::TRANSPARENT)
                    && f.rect.w > 40.0
                    && f.rect.h > 30.0
                    && !matches!(s.background_image, BgImage::Url(_))
                {
                    // a quiet placeholder for content we can't render (iframe, video, canvas)
                    let pc = Color::rgba(128, 128, 128, (40.0 * st.alpha) as u8);
                    self.canvas.fill_rect(cb, pc);
                }
            }
            _ => {}
        }
    }

    /// An image, or what stands for one: a canvas, a video's picture.
    fn image(&mut self, f: &Fragment, node: NodeId, cb: RectF, st: St) {
        let Some(img) = (self.o.images)(node) else {
            return;
        };
        let (iw, ih) = (img.width as f32, img.height as f32);
        if iw <= 0.0 || ih <= 0.0 || cb.is_empty() {
            return;
        }
        let (px, py) = &f.style.object_position;
        let sc = self.o.scale;
        let fit = |k: f32| {
            RectF::new(
                cb.x + px.resolve((cb.w - iw * k) / sc) * sc,
                cb.y + py.resolve((cb.h - ih * k) / sc) * sc,
                iw * k,
                ih * k,
            )
        };
        let natural = self.o.scale;
        let dst = match f.style.object_fit {
            ObjectFit::Fill => cb,
            ObjectFit::Contain => fit((cb.w / iw).min(cb.h / ih)),
            ObjectFit::Cover => fit((cb.w / iw).max(cb.h / ih)),
            ObjectFit::None => fit(natural),
            ObjectFit::ScaleDown => fit(natural.min((cb.w / iw).min(cb.h / ih))),
        };
        let Some(px) = self.pixels_for(&img, &dst) else {
            return;
        };
        // the content box's curve: the border's, shrunk by the
        // border and padding
        let (rx, ry) = self.radii(f);
        let d = std::array::from_fn(|i| (f.border[i] + f.padding[i]) * sc);
        let (rx, ry) = shrink_radii(rx, ry, d);
        self.canvas.push_clip(cb.round_out());
        self.canvas.with_rounded_clip(cb, rx, ry, |c| {
            c.draw_image_sampled(
                &px.image(),
                dst,
                st.alpha,
                sampling(f.style.image_rendering),
            )
        });
        self.canvas.pop_clip();
    }

    /// The page in the frame element `n`, whose content box is `cb`; false
    /// if there is none. A page without a background shows what is behind.
    fn embedded(&mut self, f: &Fragment, n: NodeId, cb: RectF, st: St) -> bool {
        let Some(frames) = self.o.frames else {
            return false;
        };
        let clip = cb.round_out();
        if self.canvas.clip().intersect(&clip).is_empty() {
            return true;
        }
        let scale = self.o.scale;
        let (rx, ry) = self.radii(f);
        let inset = std::array::from_fn(|i| (f.border[i] + f.padding[i]) * scale);
        let (rx, ry) = shrink_radii(rx, ry, inset);
        let save = self.canvas.begin_rounded_clip(cb, rx, ry);
        let size = (self.fw, self.fh);
        let canvas = &mut self.canvas;
        let budget = &mut self.budget;
        let depth = self.depth + 1;
        let mut text = self.text.take();
        let mut painted = false;
        frames(n, scale, &mut |layout, o| {
            painted = true;
            let bg = layout.background_node.is_some();
            let bg = bg.then(|| col(layout.canvas_background, st.alpha));
            let off = (cb.x / scale, cb.y / scale);
            // blending and filters on its root stop at the frame's edges
            let area = canvas.whole_clip().intersect(&clip);
            let layer = layout.root.as_ref().filter(|_| text.is_none());
            let layer = layer.and_then(|r| effects::frame_layer(r, area, budget, depth));
            if let Some(mut layer) = layer {
                if canvas.lose_layer(area.w as usize * area.h as usize) {
                    return;
                }
                let (x, y) = (area.x as f32, area.y as f32);
                let mut c = layer.canvas();
                if let Some(bg) = bg {
                    c.fill_rect(RectF::new(cb.x - x, cb.y - y, cb.w, cb.h), bg);
                }
                let off = (off.0 - x / scale, off.1 - y / scale);
                let size = (area.w as f32, area.h as f32);
                paint_at(
                    layout,
                    c,
                    o,
                    off,
                    size,
                    st.alpha,
                    None,
                    (budget, depth, true),
                );
                canvas.composite(&layer, 1.0, None);
                return;
            }
            let mut c = canvas.nested(clip);
            if let Some(bg) = bg {
                c.fill_rect(cb, bg);
            }
            let work = (&mut *budget, depth, false);
            text = paint_at(layout, c, o, off, size, st.alpha, text.take(), work);
        });
        self.text = text;
        self.canvas.end_rounded_clip(save);
        painted
    }

    /// An `<svg>`'s polygons, from the content box's origin.
    fn svg(&mut self, scene: &cs_layout::svg::SvgScene, cb: RectF, st: St) {
        if cb.is_empty() {
            return;
        }
        if scene.clip {
            self.canvas.push_clip(cb.round_out());
        }
        svg_image::draw_scene_with(
            &mut self.canvas,
            scene,
            cb.x,
            cb.y,
            self.o.scale,
            st.alpha,
            self.o.images,
        );
        if scene.clip {
            self.canvas.pop_clip();
        }
    }

    /// The pixels to draw `img` with into `dst` (device pixels): an SVG
    /// image is rendered at that size.
    fn pixels_for(&self, img: &Arc<Raster>, dst: &RectF) -> Option<Arc<Raster>> {
        match &img.svg {
            None => Some(img.clone()),
            Some(s) => {
                let (w, h) = (dst.w.round(), dst.h.round());
                if !(w >= 1.0 && h >= 1.0 && w < 1.0e5 && h < 1.0e5) {
                    return None;
                }
                s.render(self.o.fonts, w as u32, h as u32)
            }
        }
    }

    fn spec_for(&self, f: &Fragment) -> FontSpec {
        FontSpec {
            size: f.style.font_size * self.o.scale,
            ..cs_layout::font_spec(&f.style)
        }
    }

    fn control(&mut self, f: &Fragment, c: &Control, cb: RectF, st: St) {
        if self.text_control(f, c, cb, st) {
            return;
        }
        let s = &f.style;
        let spec = self.spec_for(f);
        let m = self.o.fonts.metrics(&spec);
        let color = col(s.color, st.alpha);
        let baseline = cb.y + ((cb.h - (m.ascent + m.descent)) / 2.0).max(0.0) + m.ascent;
        let accent = Color::rgba(0, 117, 255, (255.0 * st.alpha) as u8);
        match c {
            Control::Text { placeholder, .. } => {
                let tc = if *placeholder {
                    Color::rgba(117, 117, 117, color.a)
                } else {
                    color
                };
                let clip = cb.inset(-1.0, -1.0, -1.0, -1.0);
                self.field(f, c, cb, clip, (tc, color));
            }
            Control::Button(label) => {
                let w = self.o.fonts.measure(label, &spec);
                self.canvas.push_clip(cb.round_out());
                self.canvas.draw_text(
                    self.o.fonts,
                    label,
                    &spec,
                    cb.x + (cb.w - w) / 2.0,
                    baseline,
                    color,
                );
                self.canvas.pop_clip();
            }
            Control::Checkbox(on) => {
                if *on {
                    let r = self.dev(f.rect, st.fixed);
                    self.canvas
                        .fill_rounded_rect(r, [2.0 * self.o.scale; 4], accent);
                    let k = r.w / 13.0;
                    // a check mark from two strokes
                    for i in 0..((4.0 * k) as i32).max(1) {
                        let t = i as f32;
                        self.canvas.fill_rect(
                            RectF::new(r.x + 3.0 * k + t, r.y + 6.0 * k + t, 1.6 * k, 1.6 * k),
                            Color::WHITE,
                        );
                    }
                    for i in 0..((6.0 * k) as i32).max(1) {
                        let t = i as f32;
                        self.canvas.fill_rect(
                            RectF::new(r.x + 6.0 * k + t, r.y + 9.0 * k - t, 1.6 * k, 1.6 * k),
                            Color::WHITE,
                        );
                    }
                }
            }
            Control::Radio(on) => {
                if *on {
                    let r = self.dev(f.rect, st.fixed);
                    let d = r.w * 0.5;
                    let inner = RectF::new(r.x + (r.w - d) / 2.0, r.y + (r.h - d) / 2.0, d, d);
                    self.canvas.fill_rounded_rect(inner, [d / 2.0; 4], accent);
                }
            }
            Control::List { rows, size } => {
                let row = cb.h / (*size).max(1) as f32;
                self.canvas.push_clip(cb.round_out());
                for (i, (label, on)) in rows.iter().enumerate() {
                    let top = cb.y + row * i as f32;
                    let mut ink = color;
                    if *on {
                        let back = RectF::new(cb.x, top, cb.w, row);
                        self.canvas.fill_rect(back, accent);
                        ink = Color::WHITE;
                    }
                    let base = baseline - cb.y + top;
                    self.canvas
                        .draw_text(self.o.fonts, label, &spec, cb.x, base, ink);
                }
                self.canvas.pop_clip();
            }
            Control::Select(label) => {
                self.canvas.push_clip(cb.round_out());
                let run = self.o.fonts.shape_line(label, &spec, f.style.rtl);
                let aw = 8.0 * self.o.scale;
                let (x, ax) = match f.style.rtl {
                    true => (cb.right() - run.width, cb.x),
                    false => (cb.x, cb.right() - aw),
                };
                self.canvas
                    .draw_run(self.o.fonts, &run, &spec, x, baseline, color);
                self.canvas.pop_clip();
                let ah = aw / 2.0;
                let ay = cb.y + (cb.h - ah) / 2.0;
                let rows = ah.ceil() as i32;
                for i in 0..rows {
                    let t = i as f32 / rows as f32;
                    self.canvas.fill_rect(
                        RectF::new(ax + aw * t / 2.0, ay + i as f32, aw * (1.0 - t), 1.0),
                        color,
                    );
                }
            }
            Control::Progress(frac) => {
                let rad = cb.h / 2.0;
                let track = Color::rgba(239, 239, 239, (255.0 * st.alpha) as u8);
                let edge = Color::rgba(118, 118, 118, (255.0 * st.alpha) as u8);
                self.canvas.fill_rounded_rect(cb, [rad; 4], edge);
                let t = self.o.scale.round().max(1.0);
                let inner = cb.inset(t, t, t, t);
                self.canvas
                    .fill_rounded_rect(inner, [(rad - t).max(0.0); 4], track);
                let done = frac.unwrap_or(1.0).clamp(0.0, 1.0);
                if done > 0.0 && !inner.is_empty() {
                    self.canvas.push_clip(inner.round_out());
                    let fill = RectF::new(inner.x, inner.y, inner.w * done, inner.h);
                    self.canvas
                        .fill_rounded_rect(fill, [(rad - t).max(0.0); 4], accent);
                    self.canvas.pop_clip();
                }
            }
            Control::Color(c) => {
                let a = (255.0 * st.alpha) as u8;
                let edge = Color::rgba(118, 118, 118, a);
                let r = cb;
                self.canvas
                    .fill_rounded_rect(r, [3.0 * self.o.scale; 4], edge);
                let t = self.o.scale.round().max(1.0);
                let r1 = r.inset(t, t, t, t);
                self.canvas.fill_rounded_rect(
                    r1,
                    [2.0 * self.o.scale; 4],
                    Color::rgba(239, 239, 239, a),
                );
                // the swatch: a 1px grey frame round the value colour
                let (dx, dy) = (4.0 * self.o.scale, 4.0 * self.o.scale);
                let sw = r1.inset(dy, dx, dy, dx);
                if !sw.is_empty() {
                    self.canvas.fill_rect(sw, Color::rgba(119, 119, 119, a));
                    let sw1 = sw.inset(t, t, t, t);
                    self.canvas.fill_rect(
                        sw1,
                        Color::rgba(c.r, c.g, c.b, (c.a as f32 * st.alpha) as u8),
                    );
                }
            }
            Control::Range(frac) => {
                let a = (255.0 * st.alpha) as u8;
                let sc = self.o.scale;
                let (th, tr) = (4.0 * sc, 8.0 * sc);
                let ty = cb.y + (cb.h - th) / 2.0;
                let cx = cb.x + tr + (cb.w - 2.0 * tr).max(0.0) * frac.clamp(0.0, 1.0);
                let track = RectF::new(cb.x, ty, cb.w, th);
                self.canvas
                    .fill_rounded_rect(track, [th / 2.0; 4], Color::rgba(185, 185, 185, a));
                let done = RectF::new(cb.x, ty, cx - cb.x, th);
                self.canvas.fill_rounded_rect(done, [th / 2.0; 4], accent);
                let thumb = RectF::new(cx - tr, cb.y + (cb.h - 2.0 * tr) / 2.0, 2.0 * tr, 2.0 * tr);
                self.canvas.fill_rounded_rect(thumb, [tr; 4], accent);
            }
            Control::Meter(frac, zone) => {
                let a = (255.0 * st.alpha) as u8;
                let edge = Color::rgba(118, 118, 118, a);
                self.canvas
                    .fill_rounded_rect(cb, [2.0 * self.o.scale; 4], edge);
                let t = self.o.scale.round().max(1.0);
                let inner = cb.inset(t, t, t, t);
                self.canvas
                    .fill_rounded_rect(inner, [t; 4], Color::rgba(239, 239, 239, a));
                let fill = match zone {
                    MeterZone::Optimum => Color::rgba(30, 168, 60, a),
                    MeterZone::Suboptimal => Color::rgba(255, 196, 0, a),
                    MeterZone::EvenLessGood => Color::rgba(230, 60, 50, a),
                };
                let w = inner.w * frac.clamp(0.0, 1.0);
                if w > 0.0 && !inner.is_empty() {
                    self.canvas.push_clip(inner.round_out());
                    self.canvas.fill_rounded_rect(
                        RectF::new(inner.x, inner.y, w, inner.h),
                        [t; 4],
                        fill,
                    );
                    self.canvas.pop_clip();
                }
            }
            Control::TextArea(_) => self.field(f, c, cb, cb, (color, color)),
        }
    }

    /// The text of a text field, with its selection and caret; `colors` are
    /// the text's and the caret's.
    fn field(&mut self, f: &Fragment, c: &Control, cb: RectF, clip: RectF, colors: (Color, Color)) {
        let s = self.o.scale;
        let b = f.content_box();
        let Some(t) = FieldText::new(self.o.fonts, &f.style, c, (b.w, b.h)) else {
            return;
        };
        let spec = self.spec_for(f);
        let m = self.field_mark(f, &t);
        let (x, y) = (cb.x - m.scroll.0 * s, cb.y - m.scroll.1 * s);
        self.canvas.push_clip(clip.round_out());
        for (line, (left, top)) in t.lines() {
            let top = y + top * s;
            if top > clip.bottom() || top + t.line_height * s < clip.y {
                continue;
            }
            for (a, b) in t.selected(&line, &m.range()) {
                let r = RectF::new(x + a * s, top, (b - a) * s, t.line_height * s);
                self.canvas.fill_rect(r, SELECTED);
            }
            let base = top + t.baseline * s;
            let run = self.o.fonts.shape_line(&t.shown[line], &spec, t.rtl);
            self.canvas
                .draw_run(self.o.fonts, &run, &spec, x + left * s, base, colors.0);
        }
        if self.o.focus.is_some() && f.node == self.o.focus && m.anchor == m.caret {
            let (cx, top) = t.caret(m.caret);
            self.caret_line(x + cx * s, y + top * s, t.line_height * s, colors.1);
        }
        self.canvas.pop_clip();
    }

    /// The selection of a field, inside its text.
    fn field_mark(&self, f: &Fragment, t: &FieldText) -> FieldMark {
        let marks = f.node.and_then(|n| self.o.marks.fields?.get(&n).copied());
        let mut m = marks.unwrap_or_default();
        m.scroll = t.limit(m.scroll);
        if self.o.focus.is_none() || self.o.focus != f.node {
            m.anchor = m.caret;
        }
        m
    }

    fn caret_line(&mut self, x: f32, y: f32, h: f32, c: Color) {
        let r = RectF::new(x.round(), y, self.o.scale.round().max(1.0), h);
        self.canvas.fill_rect(r, c);
    }
}

#[cfg(test)]
mod repaint_tests;
#[cfg(test)]
mod tests {
    use super::*;
    use cs_css::{Cascade, ElementState, MediaContext};

    #[test]
    fn paints_backgrounds_borders_and_text_in_order() {
        let html = "<body style='margin:0;background:#fff'>\
            <div style='float:left;width:50px;height:50px;background:rgb(255,0,0)'></div>\
            <div style='height:60px;background:rgb(0,0,255)'>Hello</div>\
            <div style='position:absolute;left:10px;top:10px;width:10px;height:10px;background:rgb(0,255,0)'></div>\
            <div style='border:4px solid rgb(0,0,0);width:20px;height:20px'></div>";
        let doc = cs_html::parse_document(html, false);
        let mut c = Cascade::new();
        let ctx = MediaContext {
            width: 200.0,
            height: 100.0,
            dpr: 1.0,
            dark: false,
        };
        let styles = c.compute(&doc, &ctx, &ElementState::default());
        let db = FontDb::system();
        let l = cs_layout::layout(
            &doc,
            &styles,
            &db,
            &|_| cs_layout::ImageState::Broken,
            200.0,
            150.0,
        );
        let mut frame = Frame::new(200, 150);
        let none = |_: NodeId| None;
        let nobg = |_: &str| None;
        let o = PaintOptions {
            fonts: &db,
            scale: 1.0,
            scroll_x: 0.0,
            scroll_y: 0.0,
            images: &none,
            backgrounds: &nobg,
            focus: None,
            marks: Marks::default(),
            highlights: &[],
            current_highlight: &[],
            frames: None,
            media: &|_| None,
        };
        paint(&l, &mut frame, &o);
        let px = |x: u32, y: u32| {
            let i = ((y * 200 + x) * 4) as usize;
            [frame.pixels[i], frame.pixels[i + 1], frame.pixels[i + 2]]
        };
        assert_eq!(
            px(30, 40),
            [255, 0, 0],
            "float paints above the following block's background"
        );
        assert_eq!(px(150, 30), [0, 0, 255], "block background");
        assert_eq!(px(15, 15), [0, 255, 0], "positioned box on top");
        assert_eq!(px(1, 62), [0, 0, 0], "border");
        assert_eq!(px(10, 72), [255, 255, 255], "inside the bordered box");
    }

    /// A broken `<img>` with alt text draws the broken-image icon in the
    /// 16x16 box at its top left; one without alt text draws nothing.
    #[test]
    fn broken_image_with_alt_draws_the_icon() {
        let icon_cells = |f: &Frame| {
            (0..16)
                .flat_map(|y| (0..16).map(move |x| (x, y)))
                .filter(|&(x, y)| rgb(f, x, y) != [255, 255, 255])
                .count()
        };
        let with_alt = render(
            "<body style='margin:0'><img alt='alt text' width=80 height=30>",
            120,
            40,
            None,
        );
        let no_alt = render(
            "<body style='margin:0'><img width=80 height=30>",
            120,
            40,
            None,
        );
        assert_eq!(icon_cells(&no_alt), 0, "no alt text, no icon");
        assert!(icon_cells(&with_alt) > 100, "the icon is drawn");
        assert_rgb(&with_alt, 1, 8, ICON_BORDER, "grey border");
        assert_rgb(&with_alt, 4, 6, ICON_SKY, "sky");
        assert_rgb(&with_alt, 6, 12, ICON_HILL, "hill");
    }

    /// A 2x2 image of four colours, upscaled to 60x60 with
    /// `image-rendering: pixelated` (or `crisp-edges`, inherited from the
    /// parent), gives exactly four colours, each filling its 30x30 quadrant.
    #[test]
    fn pixelated_upscale_is_nearest_neighbour() {
        let quad = Arc::new(Raster {
            width: 2,
            height: 2,
            rgba: vec![
                255, 0, 0, 255, 0, 255, 0, 255, //
                0, 0, 255, 255, 255, 255, 0, 255,
            ],
            svg: None,
            id: Default::default(),
        });
        let want = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0]];
        let check = |html: &str| {
            let f = render(html, 60, 60, Some(quad.clone()));
            let mut colours: Vec<[u8; 3]> = (0..60)
                .flat_map(|y| (0..60).map(move |x| (x, y)))
                .map(|(x, y)| rgb(&f, x, y))
                .collect();
            colours.sort();
            colours.dedup();
            assert_eq!(colours.len(), 4, "{html}: exactly four colours");
            for (i, c) in want.iter().enumerate() {
                let (x0, y0) = ((i as u32 % 2) * 30, (i as u32 / 2) * 30);
                for y in y0..y0 + 30 {
                    for x in x0..x0 + 30 {
                        assert_eq!(rgb(&f, x, y), *c, "{html}: quadrant {i} at {x},{y}");
                    }
                }
            }
        };
        check(
            "<body style='margin:0'><img style='display:block;width:60px;height:60px;\
             image-rendering:pixelated'>",
        );
        check(
            "<body style='margin:0'><div style='image-rendering:crisp-edges'>\
             <img style='display:block;width:60px;height:60px'></div>",
        );
    }

    pub(crate) fn db() -> &'static FontDb {
        static DB: std::sync::OnceLock<FontDb> = std::sync::OnceLock::new();
        DB.get_or_init(FontDb::system)
    }

    /// Lay out and paint `html` (inline styles only) into a `w` x `h` frame
    /// at scale 1. Every `<img>` shows `img`, or is broken without one.
    fn render(html: &str, w: u32, h: u32, img: Option<Arc<Raster>>) -> Frame {
        render_at(html, w, h, img, 1.0, 0.0)
    }

    fn render_at(
        html: &str,
        w: u32,
        h: u32,
        img: Option<Arc<Raster>>,
        scale: f32,
        scroll_y: f32,
    ) -> Frame {
        render_scrolled(html, w, h, img, scale, scroll_y, &[])
    }

    #[test]
    fn a_static_overflow_box_does_not_clip_what_is_positioned_outside_it() {
        let html = "<body style='margin:0'>\
            <div style='width:20px;height:20px;overflow:hidden'>\
            <div style='position:absolute;left:0;top:50px;width:30px;height:30px;background:#f00'>\
            </div></div>\
            <div style='position:relative;width:20px;height:20px;overflow:hidden'>\
            <div style='position:absolute;left:0;top:100px;width:30px;height:30px;background:#f00'>\
            </div></div>";
        let f = render(html, 60, 160, None);
        let red = |x: usize, y: usize| {
            // green is the second byte whichever way round red and blue are
            f.pixels[(y * 60 + x) * 4 + 1] < 100
        };
        assert!(red(25, 75), "escapes a static box");
        assert!(!red(25, 125), "clipped by its containing block");
    }

    /// [`render_at`], with the scroll containers of the given ids
    /// scrolled to the given offsets.
    fn render_scrolled(
        html: &str,
        w: u32,
        h: u32,
        img: Option<Arc<Raster>>,
        scale: f32,
        scroll_y: f32,
        scrolls: &[(&str, (f32, f32))],
    ) -> Frame {
        let mut frame = Frame::new(w, h);
        laid_out(html, (w, h), img, scale, scroll_y, scrolls, &mut |l, o| {
            paint(l, &mut frame, o)
        });
        frame
    }

    /// Call `draw` with what [`render_scrolled`] paints.
    pub(crate) fn laid_out(
        html: &str,
        (w, h): (u32, u32),
        img: Option<Arc<Raster>>,
        scale: f32,
        scroll_y: f32,
        scrolls: &[(&str, (f32, f32))],
        draw: &mut dyn FnMut(&LayoutResult, &PaintOptions),
    ) {
        let doc = cs_html::parse_document(html, false);
        let ctx = MediaContext {
            width: w as f32,
            height: h as f32,
            dpr: 1.0,
            dark: false,
        };
        let styles = Cascade::new().compute(&doc, &ctx, &ElementState::default());
        let state = match &img {
            Some(r) => cs_layout::ImageState::Loaded(r.width as f32, r.height as f32),
            None => cs_layout::ImageState::Broken,
        };
        let mut l = cs_layout::layout(
            &doc,
            &styles,
            db(),
            &|_| state,
            w as f32 / scale,
            h as f32 / scale,
        );
        let mut offs: HashMap<NodeId, (f32, f32)> = scrolls
            .iter()
            .map(|(id, o)| (doc.get_element_by_id(id).unwrap(), *o))
            .collect();
        l.apply_scroll(&mut offs);
        let images = |_: NodeId| img.clone();
        let nobg = |_: &str| None;
        let o = PaintOptions {
            fonts: db(),
            scale,
            scroll_x: 0.0,
            scroll_y,
            images: &images,
            backgrounds: &nobg,
            focus: None,
            marks: Marks::default(),
            highlights: &[],
            current_highlight: &[],
            frames: None,
            media: &|_| None,
        };
        draw(&l, &o);
    }

    fn rgb(f: &Frame, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * f.width + x) * 4) as usize;
        [f.pixels[i], f.pixels[i + 1], f.pixels[i + 2]]
    }

    /// The darkest channel value in `x0..x1` x `y0..y1`: 255 means nothing
    /// but white was painted there.
    fn darkest(f: &Frame, x0: u32, y0: u32, x1: u32, y1: u32) -> u8 {
        let mut d = 255;
        for y in y0..y1 {
            for x in x0..x1 {
                d = d.min(*rgb(f, x, y).iter().min().unwrap());
            }
        }
        d
    }

    /// Assert the pixel at (x, y) is `want`, give or take rounding.
    fn assert_rgb(f: &Frame, x: u32, y: u32, want: [u8; 3], what: &str) {
        let got = rgb(f, x, y);
        let close = got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 2);
        assert!(close, "{what}: {got:?}, expected {want:?}");
    }

    #[test]
    fn clip_path_and_masks_cut_what_is_painted() {
        let f = render(
            "<body style='margin:0'>\
             <div style='width:40px;height:40px;background:#000;clip-path:inset(0 20px 0 0)'></div>\
             <div style='width:40px;height:40px;background:#000;\
                  mask-image:linear-gradient(90deg,#000 50%,transparent 50%)'></div>\
             <div style='width:40px;height:40px;clip-path:inset(50%);overflow:hidden'>gone</div>",
            60,
            120,
            None,
        );
        for y in [10, 50] {
            assert_rgb(&f, 10, y, [0, 0, 0], "kept");
            assert_rgb(&f, 30, y, [255, 255, 255], "cut");
        }
        assert_eq!(darkest(&f, 0, 80, 60, 120), 255);
    }

    #[test]
    fn filters_apply_to_images_transforms_and_the_root() {
        let red = Arc::new(Raster {
            width: 1,
            height: 1,
            rgba: vec![255, 0, 0, 255],
            svg: None,
            id: Default::default(),
        });
        let f = render(
            "<html style='filter:invert(1)'><body style='margin:0'>\
             <img style='display:block;width:20px;height:20px;filter:brightness(0.5)'>\
             <div style='width:20px;height:20px;background:#00f;filter:invert(1);\
                  transform:rotate(180deg)'></div>",
            40,
            60,
            Some(red),
        );
        assert_rgb(
            &f,
            10,
            10,
            [127, 255, 255],
            "half red, inverted by the root",
        );
        assert_rgb(&f, 10, 30, [0, 0, 255], "inverted twice");
        assert_rgb(&f, 30, 10, [0, 0, 0], "the canvas behind is inverted too");
    }

    #[test]
    fn a_blur_reaches_in_from_outside_the_window() {
        let f = render(
            "<body style='margin:0'><div style='position:absolute;left:0;top:-30px;width:40px;\
             height:28px;background:#000;filter:blur(4px)'></div>",
            40,
            20,
            None,
        );
        assert!(rgb(&f, 20, 0)[0] < 250);
        assert_rgb(&f, 20, 19, [255, 255, 255], "out of reach");
    }

    #[test]
    fn many_nested_effects_stay_within_the_budget() {
        let html = "<div style='filter:blur(50px);backdrop-filter:blur(50px);padding:1px;\
                    mix-blend-mode:multiply;background:#eee'>"
            .repeat(400);
        let t = std::time::Instant::now();
        render(&html, 640, 480, None);
        assert!(t.elapsed().as_secs() < 30, "{:?}", t.elapsed());
    }

    #[test]
    fn text_inside_translucent_elements_is_painted() {
        if db().faces.is_empty() {
            return;
        }
        // black on white: a fully covered glyph pixel shows 255 * (1 - alpha)
        let f = render(
            "<body style='margin:0;background:#fff;color:#000;font:40px sans-serif'>\
             <p style='margin:0;height:50px;opacity:.5'>Hello</p>\
             <p style='margin:0;height:50px'><span style='opacity:.5'>Hello</span></p>\
             <div style='height:50px;opacity:.5'><div style='opacity:.5'>Hello</div></div>\
             <div style='height:50px;opacity:.5'><p style='margin:0'>Hello</p></div>\
             <ul style='margin:0;padding-left:60px'><li style='height:50px;opacity:.5'>Hi</li></ul>",
            300,
            260,
            None,
        );
        let half = 120..=135;
        for (what, x0, y0, x1, want) in [
            ("<p style=opacity:.5>", 0, 0, 300, &half),
            ("<span style=opacity:.5>", 0, 50, 300, &half),
            ("opacity .5 inside .5", 0, 100, 300, &(185..=197)),
            ("opaque child of .5", 0, 150, 300, &half),
            ("list marker at .5", 0, 200, 55, &half),
            ("list item text at .5", 60, 200, 300, &half),
        ] {
            let d = darkest(&f, x0, y0, x1, y0 + 50);
            assert!(want.contains(&d), "{what}: darkest {d}, expected {want:?}");
        }
    }

    #[test]
    fn translucent_layers_composite_once_per_level() {
        let f = render(
            "<body style='margin:0;background:#fff'>\
             <div style='height:20px;background:rgb(255,0,0);opacity:.5'></div>\
             <div style='opacity:.5'><div style='height:20px;background:rgb(0,0,255);opacity:.5'></div></div>\
             <div style='opacity:.5'><div style='height:20px;background:rgb(0,128,0);position:relative'></div></div>\
             <div style='opacity:.5'><div style='height:20px;background:rgb(0,0,0);position:relative;z-index:2'></div></div>\
             <div style='height:20px;background:rgb(0,0,255);opacity:0'></div>",
            100,
            120,
            None,
        );
        assert_rgb(&f, 50, 10, [255, 127, 127], "background at .5");
        assert_rgb(&f, 50, 30, [191, 191, 255], ".5 inside .5");
        assert_rgb(&f, 50, 50, [127, 191, 127], "positioned child of .5");
        assert_rgb(&f, 50, 70, [127, 127, 127], "z-index child of .5");
        assert_rgb(&f, 50, 90, [255, 255, 255], "opacity:0");
    }

    #[test]
    fn positioned_and_translucent_replaced_elements_paint_their_content() {
        let green = Arc::new(Raster {
            width: 20,
            height: 20,
            rgba: [0, 160, 0, 255].repeat(400),
            svg: None,
            id: Default::default(),
        });
        let f = render(
            "<body style='margin:0;background:#fff'>\
             <img style='display:block'>\
             <img style='display:block;position:relative;left:30px'>\
             <img style='display:block;opacity:.5'>\
             <img style='display:block;position:relative;z-index:1'>\
             <img style='position:absolute;left:60px;top:0'>\
             <input value='HHH' style='display:block;position:relative;border:0;padding:0;\
             background:none;color:#000;font:20px sans-serif;width:80px;height:30px'>\
             <input value='HHH' style='display:block;opacity:.5;border:0;padding:0;\
             background:none;color:#000;font:20px sans-serif;width:80px;height:30px'>",
            100,
            150,
            Some(green),
        );
        assert_rgb(&f, 10, 10, [0, 160, 0], "static image");
        assert_rgb(&f, 40, 30, [0, 160, 0], "position:relative image");
        assert_rgb(&f, 10, 50, [128, 207, 128], "image at opacity .5");
        assert_rgb(&f, 10, 70, [0, 160, 0], "image with z-index");
        assert_rgb(&f, 70, 10, [0, 160, 0], "position:absolute image");
        if db().faces.is_empty() {
            return;
        }
        // the inputs' values: black text, then the same at .5
        let text = darkest(&f, 0, 80, 80, 110);
        assert!(text < 40, "value of a positioned input: darkest {text}");
        let half = darkest(&f, 0, 110, 80, 140);
        assert!((120..=135).contains(&half), "value at .5: darkest {half}");
    }

    #[test]
    fn translucent_frames_do_not_show_through_the_background() {
        // on white, a translucent white box stays white inside its frame
        let f = render(
            "<body style='margin:0;background:#fff'>\
             <div style='height:30px;opacity:.5;background:#fff;border:2px solid #000;\
             border-radius:8px'></div>\
             <input style='display:block;opacity:.5;width:100px;height:20px'>\
             <button style='display:block;opacity:.5;width:100px;height:20px'></button>\
             <select style='display:block;opacity:.5;width:100px;height:20px'></select>",
            120,
            120,
            None,
        );
        assert_rgb(&f, 50, 17, [255, 255, 255], "rounded box at .5");
        assert_rgb(&f, 50, 47, [255, 255, 255], "input at .5");
        assert_rgb(&f, 50, 73, [247, 247, 247], "button (#efefef) at .5");
        assert_rgb(&f, 50, 97, [255, 255, 255], "select at .5");
    }

    // ---- A4-W16: gradients, background boxes and border patterns ----

    const BOX: &str = "<body style='margin:0'>";

    #[test]
    fn radial_gradient_is_a_circle_to_the_farthest_corner() {
        let f = render(
            &format!(
                "{BOX}<div style='width:150px;height:60px;\
                 background:radial-gradient(circle,#ff0,#f00)'></div>"
            ),
            160,
            70,
            None,
        );
        // centre (75,30) is the first stop
        assert_rgb(&f, 75, 30, [255, 255, 0], "centre");
        // radius is hypot(75,30) = 80.78: a point 20px out is a quarter along
        let g = 255.0 * (1.0 - 20.0 / 80.78);
        assert_rgb(&f, 95, 30, [255, g as u8, 0], "20px right");
        assert_rgb(
            &f,
            75,
            50,
            [255, g as u8, 0],
            "20px down (circle, not ellipse)",
        );
        // the far corner is the last stop
        assert_rgb(&f, 0, 0, [255, 0, 0], "corner");
    }

    #[test]
    fn conic_gradient_sweeps_clockwise_from_the_top() {
        // hard stops: four quadrants, clockwise from 12 o'clock
        let f = render(
            &format!(
                "{BOX}<div style='width:100px;height:100px;background:conic-gradient(\
                 #f00 0 25%,#0f0 0 50%,#00f 0 75%,#ff0 0)'></div>"
            ),
            100,
            100,
            None,
        );
        assert_rgb(&f, 75, 25, [255, 0, 0], "top right");
        assert_rgb(&f, 75, 75, [0, 255, 0], "bottom right");
        assert_rgb(&f, 25, 75, [0, 0, 255], "bottom left");
        assert_rgb(&f, 25, 25, [255, 255, 0], "top left");
    }

    #[test]
    fn conic_gradient_from_angle_and_position() {
        // `from 90deg` starts the first stop at 3 o'clock; interpolates
        let f = render(
            &format!(
                "{BOX}<div style='width:100px;height:100px;\
                 background:conic-gradient(from 90deg at 50% 50%,#000,#fff)'></div>"
            ),
            100,
            100,
            None,
        );
        // just clockwise of 3 o'clock is the start: black; just before: white
        let a = rgb(&f, 99, 51);
        let b = rgb(&f, 99, 48);
        assert!(a[0] < 12, "start is black: {a:?}");
        assert!(b[0] > 243, "end is white: {b:?}");
        // 6 o'clock is a quarter in
        assert_rgb(&f, 50, 99, [64, 64, 64], "quarter turn");
    }

    #[test]
    fn repeating_linear_gradient_tiles_with_px_stops() {
        // black 0-10px then white 10-20px, repeated across the width
        let f = render(
            &format!(
                "{BOX}<div style='width:60px;height:10px;background:\
                 repeating-linear-gradient(90deg,#000 0 10px,#fff 10px 20px)'></div>"
            ),
            60,
            10,
            None,
        );
        assert_rgb(&f, 5, 5, [0, 0, 0], "first band");
        assert_rgb(&f, 15, 5, [255, 255, 255], "second band");
        assert_rgb(&f, 25, 5, [0, 0, 0], "repeated black");
        assert_rgb(&f, 55, 5, [255, 255, 255], "repeated white");
    }

    #[test]
    fn repeating_linear_gradient_repeats_a_ramp() {
        // a 20px ramp black to white, repeating (sampled at pixel centres)
        let f = render(
            &format!(
                "{BOX}<div style='width:60px;height:10px;background:\
                 repeating-linear-gradient(90deg,#000,#fff 20px)'></div>"
            ),
            60,
            10,
            None,
        );
        assert_rgb(&f, 5, 5, [70, 70, 70], "first ramp");
        assert_rgb(&f, 25, 5, [70, 70, 70], "second ramp starts over");
        assert_rgb(&f, 18, 5, [236, 236, 236], "near the end of a ramp");
    }

    #[test]
    fn repeating_radial_gradient_rings() {
        // rings of 10px: black then white, around the centre
        let f = render(
            &format!(
                "{BOX}<div style='width:100px;height:100px;background:\
                 repeating-radial-gradient(circle at 50px 50px,#000 0 10px,#fff 10px 20px)'></div>"
            ),
            100,
            100,
            None,
        );
        assert_rgb(&f, 55, 50, [0, 0, 0], "inside the first ring");
        assert_rgb(&f, 65, 50, [255, 255, 255], "second ring");
        assert_rgb(&f, 75, 50, [0, 0, 0], "third ring");
    }

    #[test]
    fn repeating_conic_gradient_repeats_a_wedge() {
        // each 90deg wedge is red then blue: repeats four times
        let f = render(
            &format!(
                "{BOX}<div style='width:100px;height:100px;background:\
                 repeating-conic-gradient(#f00 0 12.5%,#00f 0 25%)'></div>"
            ),
            100,
            100,
            None,
        );
        // 0-45deg red, 45-90 blue, 90-135 red, ...
        assert_rgb(&f, 60, 20, [255, 0, 0], "first red");
        assert_rgb(&f, 80, 40, [0, 0, 255], "first blue");
        assert_rgb(&f, 80, 60, [255, 0, 0], "second red");
        assert_rgb(&f, 60, 80, [0, 0, 255], "second blue");
    }

    #[test]
    fn border_corners_are_mitred_where_the_colours_differ() {
        let f = render(
            &format!(
                "{BOX}<div style='width:20px;height:20px;border:10px solid;\
                 border-color:#f00 #0f0 #00f #ff0'></div>"
            ),
            40,
            40,
            None,
        );
        // top-left corner square is 10x10: above the diagonal is the top
        // side's red, below it the left side's yellow
        assert_rgb(&f, 6, 1, [255, 0, 0], "top-left, top half");
        assert_rgb(&f, 1, 6, [255, 255, 0], "top-left, left half");
        // top-right: green belongs to the right side
        assert_rgb(&f, 33, 1, [255, 0, 0], "top-right, top half");
        assert_rgb(&f, 38, 6, [0, 255, 0], "top-right, right half");
        // bottom-right and bottom-left
        assert_rgb(&f, 38, 33, [0, 255, 0], "bottom-right, right half");
        assert_rgb(&f, 33, 38, [0, 0, 255], "bottom-right, bottom half");
        assert_rgb(&f, 6, 38, [0, 0, 255], "bottom-left, bottom half");
        assert_rgb(&f, 1, 33, [255, 255, 0], "bottom-left, left half");
        // the middle of a side is untouched
        assert_rgb(&f, 20, 4, [255, 0, 0], "top side");
    }

    #[test]
    fn equal_border_colours_are_not_split() {
        let f = render(
            &format!("{BOX}<div style='width:20px;height:20px;border:10px solid #f00'></div>"),
            40,
            40,
            None,
        );
        assert_rgb(&f, 5, 5, [255, 0, 0], "the corner diagonal");
        assert_rgb(&f, 4, 5, [255, 0, 0], "no seam");
    }

    #[test]
    fn a_mitre_against_a_thinner_side_follows_the_corner_rectangle() {
        // 10px top, 2px left: the corner is 2 wide and 10 tall; the
        // diagonal runs from (0,0) to (2,10)
        let f = render(
            &format!(
                "{BOX}<div style='width:20px;height:20px;border-style:solid;\
                 border-width:10px 2px 2px 2px;border-color:#f00 #00f #00f #00f'></div>"
            ),
            30,
            40,
            None,
        );
        assert_rgb(&f, 1, 1, [255, 0, 0], "high in the corner is the top's");
        assert_rgb(&f, 0, 9, [0, 0, 255], "low in the corner is the left's");
    }

    #[test]
    fn a_stretched_fence_is_painted_over_the_whole_row() {
        if db().faces.is_empty() {
            return;
        }
        let f = render(
            "<body style='margin:0;background:#fff;font:20px sans-serif'>\
             <math><mrow><mo>[</mo><mfrac><mi>a</mi><mi>b</mi></mfrac></mrow></math>",
            80,
            60,
            None,
        );
        // the bracket's bar spans the fraction's height: ink near both ends
        let col_has_ink =
            |y0: u32, y1: u32| (0..12).any(|x| (y0..y1).any(|y| rgb(&f, x, y)[0] < 128));
        let rows: Vec<u32> = (0..60)
            .filter(|&y| (0..12).any(|x| rgb(&f, x, y)[0] < 128))
            .collect();
        let (lo, hi) = (*rows.first().unwrap(), *rows.last().unwrap());
        assert!(hi - lo >= 24, "tall bracket: {lo}..{hi}");
        assert!(col_has_ink(lo, lo + 3) && col_has_ink(hi - 2, hi + 1));
    }

    #[test]
    fn radial_gradient_ellipse_and_position() {
        // an ellipse farthest-side at the left edge: the radii are w and h/2
        let f = render(
            &format!(
                "{BOX}<div style='width:100px;height:40px;\
                 background:radial-gradient(ellipse farthest-side at left center,#000,#fff)'>\
                 </div>"
            ),
            110,
            50,
            None,
        );
        assert_rgb(&f, 0, 20, [6, 6, 6], "at the centre");
        assert_rgb(&f, 50, 20, [128, 128, 128], "half way along the x radius");
        assert_rgb(
            &f,
            0,
            39,
            [249, 249, 249],
            "bottom edge is at the y radius (20)",
        );
    }

    #[test]
    fn gradients_interpolate_premultiplied() {
        let f = render(
            &format!(
                "{BOX}<div style='width:100px;height:10px;\
                 background:linear-gradient(90deg,transparent,rgb(0,0,255))'></div>"
            ),
            110,
            20,
            None,
        );
        // half way: blue at half alpha over white, not black at half alpha
        assert_rgb(&f, 50, 5, [127, 127, 255], "premultiplied midpoint");
    }

    #[test]
    fn corner_gradient_line_follows_the_spec() {
        // `to bottom right` on a 100x50 box: the 50% line passes through the
        // other two corners, so the top-right pixel is the middle colour
        let f = render(
            &format!(
                "{BOX}<div style='width:100px;height:50px;\
                 background:linear-gradient(to bottom right,#000,#fff)'></div>"
            ),
            110,
            60,
            None,
        );
        assert_rgb(&f, 99, 0, [128, 128, 128], "top right");
        assert_rgb(&f, 0, 49, [128, 128, 128], "bottom left");
        assert_rgb(&f, 0, 0, [0, 0, 0], "top left");
    }

    #[test]
    fn content_box_background_stops_at_the_padding() {
        let f = render(
            &format!(
                "{BOX}<div style='width:40px;height:20px;padding:10px;border:5px solid #000;\
                 background:#36c content-box'></div>"
            ),
            80,
            60,
            None,
        );
        assert_rgb(&f, 7, 30, [255, 255, 255], "in the padding");
        assert_rgb(&f, 20, 30, [51, 102, 204], "in the content");
        assert_rgb(&f, 2, 30, [0, 0, 0], "border");
        // the longhands do the same
        let f = render(
            &format!(
                "{BOX}<div style='width:40px;height:20px;padding:10px;background-color:#36c;\
                 background-clip:content-box'></div>"
            ),
            80,
            60,
            None,
        );
        assert_rgb(&f, 5, 20, [255, 255, 255], "longhand: in the padding");
        assert_rgb(&f, 20, 20, [51, 102, 204], "longhand: in the content");
        // padding-box stops at the border
        let f = render(
            &format!(
                "{BOX}<div style='width:60px;height:20px;border:10px dashed #000;\
                 background:#36c padding-box'></div>"
            ),
            90,
            50,
            None,
        );
        // the top side has dashes at 0..20, 30..50, 60..80
        assert_rgb(
            &f,
            25,
            5,
            [255, 255, 255],
            "gap of the dashed border stays clear",
        );
        assert_rgb(&f, 40, 20, [51, 102, 204], "padding box");
    }

    #[test]
    fn content_box_origin_places_a_gradient() {
        let f = render(
            &format!(
                "{BOX}<div style='width:100px;height:10px;padding:0 20px;\
                 background:linear-gradient(90deg,#000,#fff) content-box'></div>"
            ),
            160,
            20,
            None,
        );
        assert_rgb(&f, 10, 5, [255, 255, 255], "padding is not painted");
        assert_rgb(&f, 21, 5, [3, 3, 3], "gradient starts at the content box");
        assert_rgb(&f, 70, 5, [128, 128, 128], "and spans it");
    }

    const T: [u8; 3] = [51, 102, 204];
    const LIGHT: [u8; 3] = [63, 127, 255];
    const DARK: [u8; 3] = [30, 60, 120];

    fn border_box(style: &str) -> Frame {
        render(
            &format!("{BOX}<div style='width:40px;height:20px;border:8px {style} #36c'></div>"),
            80,
            50,
            None,
        )
    }

    #[test]
    fn ridge_and_groove_have_two_halves() {
        let f = border_box("ridge");
        // top border: outer half light, inner half dark
        assert_eq!(rgb(&f, 30, 1), LIGHT);
        assert_eq!(rgb(&f, 30, 5), DARK);
        // bottom border (y 28..36): outer half dark, inner half light
        assert_eq!(rgb(&f, 30, 34), DARK);
        assert_eq!(rgb(&f, 30, 30), LIGHT);
        // left: like the top
        assert_eq!(rgb(&f, 1, 20), LIGHT);
        assert_eq!(rgb(&f, 5, 20), DARK);
        let f = border_box("groove");
        assert_eq!(rgb(&f, 30, 1), DARK);
        assert_eq!(rgb(&f, 30, 5), LIGHT);
        assert_eq!(rgb(&f, 30, 34), LIGHT);
        assert_eq!(rgb(&f, 30, 30), DARK);
    }

    #[test]
    fn inset_and_outset_use_chromiums_dark_and_light() {
        let f = border_box("inset");
        assert_eq!(rgb(&f, 30, 3), DARK, "top");
        assert_eq!(rgb(&f, 30, 33), LIGHT, "bottom");
        let f = border_box("outset");
        assert_eq!(rgb(&f, 30, 3), LIGHT, "top");
        assert_eq!(rgb(&f, 30, 33), DARK, "bottom");
        let _ = T;
    }

    /// The runs of `want` along row `y` from `x0` to `x1`, as (start, end).
    fn runs_h(f: &Frame, y: u32, x0: u32, x1: u32, want: [u8; 3]) -> Vec<(u32, u32)> {
        let mut v: Vec<(u32, u32)> = Vec::new();
        for x in x0..x1 {
            if rgb(f, x, y) == want {
                match v.last_mut() {
                    Some(l) if l.1 + 1 == x => l.1 = x,
                    _ => v.push((x, x)),
                }
            }
        }
        v
    }

    fn runs_v(f: &Frame, x: u32, y0: u32, y1: u32, want: [u8; 3]) -> Vec<(u32, u32)> {
        let mut v: Vec<(u32, u32)> = Vec::new();
        for y in y0..y1 {
            if rgb(f, x, y) == want {
                match v.last_mut() {
                    Some(l) if l.1 + 1 == y => l.1 = y,
                    _ => v.push((y, y)),
                }
            }
        }
        v
    }

    #[test]
    fn dashed_border_has_2w_dashes_and_an_adjusted_gap() {
        // 8px wide: dash 16, gap 8 wanted. The top side is 136 long: six
        // dashes with gaps of exactly 8, starting and ending on a dash.
        let f = render(
            &format!("{BOX}<div style='width:120px;height:40px;border:8px dashed #36c'></div>"),
            140,
            60,
            None,
        );
        let top = runs_h(&f, 3, 0, 136, T);
        assert_eq!(
            top,
            vec![(0, 15), (24, 39), (48, 63), (72, 87), (96, 111), (120, 135)]
        );
        // the left side is 56 long: three dashes with gaps of 4
        let left = runs_v(&f, 3, 0, 56, T);
        assert_eq!(left, vec![(0, 15), (20, 35), (40, 55)]);
    }

    #[test]
    fn thin_dashed_border_has_3w_dashes() {
        // 2px wide: dash 6, gap 4 wanted; a side of 66 gives 7 dashes
        // of 6 with gaps of 4
        let f = render(
            &format!("{BOX}<div style='width:62px;height:20px;border:2px dashed #36c'></div>"),
            80,
            40,
            None,
        );
        let top = runs_h(&f, 0, 0, 66, T);
        assert_eq!(top.len(), 7, "{top:?}");
        assert_eq!(top[0], (0, 5));
        assert_eq!(top[6], (60, 65));
    }

    #[test]
    fn dotted_border_is_round_dots_that_fit() {
        let f = render(
            &format!("{BOX}<div style='width:120px;height:40px;border:8px dotted #36c'></div>"),
            140,
            60,
            None,
        );
        // nine dots of 8px with centres 16 apart across the 136px side
        for i in 0..9u32 {
            let cx = 4 + i * 16;
            assert_eq!(rgb(&f, cx, 4), T, "dot {i} centre");
            if i < 8 {
                assert_rgb(&f, cx + 8, 4, [255, 255, 255], "gap after dot");
            }
        }
        // round: the corner of a dot's box is not painted
        assert_eq!(rgb(&f, 24, 0), [255, 255, 255], "dot corner");
        // the left side is 56 long: four dots
        for i in 0..4u32 {
            assert_eq!(rgb(&f, 4, 4 + i * 16), T, "side dot {i}");
        }
        assert_rgb(&f, 4, 12, [255, 255, 255], "between side dots");
    }

    /// Pixels of `frame` that differ from white, and their darkest value.
    fn inked(f: &Frame) -> usize {
        (0..f.height)
            .flat_map(|y| (0..f.width).map(move |x| (x, y)))
            .filter(|&(x, y)| rgb(f, x, y) != [255, 255, 255])
            .count()
    }

    #[test]
    fn an_svg_rect_is_filled_with_teal_by_default_black() {
        let f = render(
            &format!(
                "{BOX}<svg width=40 height=30><rect width=10 height=10 fill=teal></rect>\
                 <rect x=20 y=10 width=10 height=10></rect></svg>"
            ),
            60,
            40,
            None,
        );
        assert_rgb(&f, 5, 5, [0, 128, 128], "teal");
        assert_rgb(&f, 25, 15, [0, 0, 0], "the default fill is black");
        assert_rgb(&f, 15, 5, [255, 255, 255], "outside");
        assert_eq!(inked(&f), 200, "two 10x10 rects");
        assert_rgb(&f, 45, 5, [255, 255, 255], "beyond the svg");
    }

    #[test]
    fn an_svg_circle_has_the_area_of_a_circle() {
        let f = render(
            &format!("{BOX}<svg width=100 height=100><circle cx=50 cy=50 r=40></circle></svg>"),
            100,
            100,
            None,
        );
        let ink: f64 = (0..100)
            .flat_map(|y| (0..100).map(move |x| (x, y)))
            .map(|(x, y)| 1.0 - rgb(&f, x, y)[0] as f64 / 255.0)
            .sum();
        let want = std::f64::consts::PI * 1600.0;
        assert!((ink - want).abs() / want < 0.01, "{ink} vs {want}");
        assert_rgb(&f, 50, 50, [0, 0, 0], "centre");
        assert_rgb(&f, 3, 3, [255, 255, 255], "corner");
    }

    #[test]
    fn svg_strokes_fill_rule_and_opacity() {
        // a stroked square outline; the inside stays white
        let f = render(
            &format!(
                "{BOX}<svg width=50 height=50><rect x=10 y=10 width=30 height=30 fill=none \
                 stroke=red stroke-width=4></rect></svg>"
            ),
            50,
            50,
            None,
        );
        assert_rgb(&f, 10, 25, [255, 0, 0], "on the edge");
        assert_rgb(&f, 25, 25, [255, 255, 255], "inside");
        assert_rgb(&f, 25, 7, [255, 255, 255], "outside the stroke");
        assert_rgb(&f, 25, 9, [255, 0, 0], "outer half of the stroke");
        // a star: nonzero fills the middle, evenodd leaves a hole
        let star = |rule: &str| {
            render(
                &format!(
                    "{BOX}<svg width=100 height=100><path fill-rule={rule} fill=blue \
                     d='M50 5 L79 95 L2 38 L98 38 L21 95 Z'></path></svg>"
                ),
                100,
                100,
                None,
            )
        };
        assert_rgb(&star("nonzero"), 50, 50, [0, 0, 255], "nonzero centre");
        assert_rgb(&star("evenodd"), 50, 50, [255, 255, 255], "evenodd centre");
        assert_rgb(&star("evenodd"), 50, 15, [0, 0, 255], "a point of the star");
        // opacity and currentColor, through CSS
        let f = render(
            &format!(
                "{BOX}<svg width=20 height=20 style='color:blue'>\
                 <rect width=20 height=20 style='fill:currentColor;opacity:.5'></rect></svg>"
            ),
            20,
            20,
            None,
        );
        assert_rgb(&f, 10, 10, [128, 128, 255], "half blue");
    }

    #[test]
    fn svg_viewbox_scales_and_is_clipped() {
        let f = render(
            &format!(
                "{BOX}<svg width=100 height=50 viewBox='0 0 10 10'>\
                 <rect x=0 y=0 width=10 height=10 fill=green></rect>\
                 <circle cx=-100 cy=-100 r=500 fill=red></circle></svg>"
            ),
            200,
            100,
            None,
        );
        // meet: 5x scale, 50x50 centred in 100 wide
        assert_rgb(&f, 50, 25, [255, 0, 0], "the big circle covers");
        assert_rgb(&f, 150, 25, [255, 255, 255], "clipped to the svg");
        assert_rgb(&f, 50, 75, [255, 255, 255], "below the svg");
        let g = render(
            &format!(
                "{BOX}<svg width=100 height=50 viewBox='0 0 10 10'>\
                 <rect x=0 y=0 width=10 height=10 fill=green></rect></svg>"
            ),
            200,
            100,
            None,
        );
        assert_rgb(&g, 24, 25, [255, 255, 255], "left of the centred viewBox");
        assert_rgb(&g, 26, 25, [0, 128, 0], "inside it");
        assert_rgb(&g, 74, 25, [0, 128, 0], "inside it");
        assert_rgb(&g, 76, 25, [255, 255, 255], "right of it");
    }

    #[test]
    fn svg_transform_and_group_inheritance() {
        let f = render(
            &format!(
                "{BOX}<svg width=60 height=60><g fill=purple transform='translate(30 30)'>\
                 <rect width=10 height=10></rect>\
                 <rect x=-30 y=-30 width=10 height=10 fill=orange></rect></g></svg>"
            ),
            60,
            60,
            None,
        );
        assert_rgb(&f, 35, 35, [128, 0, 128], "inherited fill, translated");
        assert_rgb(&f, 5, 5, [255, 165, 0], "own fill");
        assert_rgb(&f, 5, 35, [255, 255, 255], "nothing else");
    }

    const RED: [u8; 3] = [255, 0, 0];
    const WHITE: [u8; 3] = [255, 255, 255];

    /// The bounding box `(x0, y0, x1, y1)` (exclusive) of pixels of `c`.
    fn extent(f: &Frame, c: [u8; 3]) -> Option<(u32, u32, u32, u32)> {
        let mut r: Option<(u32, u32, u32, u32)> = None;
        for y in 0..f.height {
            for x in 0..f.width {
                if rgb(f, x, y) == c {
                    r = Some(match r {
                        None => (x, y, x + 1, y + 1),
                        Some((a, b, c, d)) => (a.min(x), b.min(y), c.max(x + 1), d.max(y + 1)),
                    });
                }
            }
        }
        r
    }

    fn count(f: &Frame, c: [u8; 3]) -> usize {
        (0..f.height)
            .flat_map(|y| (0..f.width).map(move |x| (x, y)))
            .filter(|&(x, y)| rgb(f, x, y) == c)
            .count()
    }

    fn red_box(style: &str) -> String {
        format!(
            "<body style='margin:0'><div style='position:absolute;left:20px;top:20px;width:20px;height:10px;background:red;{style}'></div>"
        )
    }

    #[test]
    fn translate_shifts_exactly() {
        let a = render(&red_box(""), 100, 100, None);
        let b = render(&red_box("transform:translate(7px,13px)"), 100, 100, None);
        assert_eq!(extent(&a, RED), Some((20, 20, 40, 30)));
        assert_eq!(extent(&b, RED), Some((27, 33, 47, 43)));
        assert_eq!(count(&b, RED), 200);
        // percentages are of the border box
        let c = render(&red_box("transform:translate(50%,100%)"), 100, 100, None);
        assert_eq!(extent(&c, RED), Some((30, 30, 50, 40)));
    }

    #[test]
    fn rotate_90_covers_the_swapped_box() {
        let f = render(&red_box("transform:rotate(90deg)"), 100, 100, None);
        // centre (30, 25): 10 wide, 20 tall
        assert_eq!(extent(&f, RED), Some((25, 15, 35, 35)));
        assert_eq!(count(&f, RED), 200);
        let g = render(&red_box("transform:rotate(180deg)"), 100, 100, None);
        assert_eq!(extent(&g, RED), Some((20, 20, 40, 30)));
    }

    #[test]
    fn origin_moves_the_pivot() {
        let f = render(
            &red_box("transform:rotate(90deg);transform-origin:0 0"),
            100,
            100,
            None,
        );
        // the box swings down-left of its corner: x 10..20, y 20..40
        assert_eq!(extent(&f, RED), Some((10, 20, 20, 40)));
        let g = render(
            &red_box("transform:scale(2);transform-origin:left top"),
            100,
            100,
            None,
        );
        assert_eq!(extent(&g, RED), Some((20, 20, 60, 40)));
    }

    #[test]
    fn scale_and_individual_properties() {
        let f = render(&red_box("transform:scale(2)"), 100, 100, None);
        assert_eq!(extent(&f, RED), Some((10, 15, 50, 35)));
        let g = render(&red_box("scale:2;translate:5px 0"), 100, 100, None);
        assert_eq!(extent(&g, RED), Some((15, 15, 55, 35)));
        let h = render(&red_box("rotate:90deg"), 100, 100, None);
        assert_eq!(extent(&h, RED), Some((25, 15, 35, 35)));
    }

    #[test]
    fn a_rotated_box_is_a_diamond_with_the_right_area() {
        let f = render(&red_box("transform:rotate(45deg)"), 100, 100, None);
        // 20x10 = 200 px of area, edges anti-aliased
        let covered: f32 = (0..100)
            .flat_map(|y| (0..100).map(move |x| (x, y)))
            .map(|(x, y)| {
                let p = rgb(&f, x, y);
                1.0 - p[1] as f32 / 255.0
            })
            .sum();
        assert!((covered - 200.0).abs() < 8.0, "area {covered}");
        // the centre is solid, a corner of the layout box is not
        assert_eq!(rgb(&f, 30, 25), RED);
        assert_eq!(rgb(&f, 20, 29), WHITE);
    }

    #[test]
    fn degenerate_transforms_paint_nothing() {
        for t in [
            "scale(0)",
            "matrix(1,2,2,4,0,0)",
            "scale(1e30)",
            "matrix(1e38,0,0,1e38,0,0)",
            "scale(1e-30)",
            "scaleX(0)",
        ] {
            let f = render(&red_box(&format!("transform:{t}")), 100, 100, None);
            assert_eq!(count(&f, RED), 0, "{t}");
        }
    }

    #[test]
    fn huge_but_valid_scales_stay_bounded() {
        // a 20x10 box magnified 1000x fills the page; the buffer is capped
        let f = render(&red_box("transform:scale(1000)"), 100, 100, None);
        assert_eq!(count(&f, RED), 100 * 100);
        let g = render(&red_box("transform:scale(0.001)"), 100, 100, None);
        assert!(count(&g, RED) <= 4);
    }

    #[test]
    fn children_text_and_stacking_follow_the_transform() {
        // the transformed box paints above an earlier positioned sibling
        let f = render(
            "<body style='margin:0'>\
             <div style='position:absolute;left:0;top:0;width:50px;height:50px;background:blue'></div>\
             <div style='margin:10px;width:20px;height:20px;background:red;transform:translate(0,0)'>\
             <div style='width:10px;height:10px;background:green'></div></div>",
            100,
            100,
            None,
        );
        assert_rgb(&f, 12, 12, [0, 128, 0], "child inside");
        assert_rgb(&f, 25, 25, RED, "above the blue sibling");
        // and a rotated parent turns its child with it
        let g = render(
            "<body style='margin:0'><div style='margin:40px;width:20px;height:20px;transform:rotate(90deg);transform-origin:0 0'>\
             <div style='width:10px;height:5px;background:green'></div></div>",
            100,
            100,
            None,
        );
        // child (40..50, 40..45) swings to x 35..40, y 40..50
        assert_eq!(extent(&g, [0, 128, 0]), Some((35, 40, 40, 50)));
    }

    #[test]
    fn text_is_rotated() {
        if db().faces.is_empty() {
            return;
        }
        let f = render(
            "<body style='margin:0'><div style='position:absolute;left:40px;top:40px;font:20px serif;transform:rotate(90deg);transform-origin:0 0'>HHHH</div>",
            100,
            100,
            None,
        );
        // flat text would lie to the right of x=40; rotated it hangs to the left and goes down
        let (x0, y0, x1, y1) = extent_dark(&f);
        assert!(x1 <= 41 && x0 < 30, "{x0} {x1}");
        assert!(y1 - y0 > 30, "{y0} {y1}");
    }

    fn extent_dark(f: &Frame) -> (u32, u32, u32, u32) {
        let mut r = (u32::MAX, u32::MAX, 0, 0);
        for y in 0..f.height {
            for x in 0..f.width {
                if rgb(f, x, y)[0] < 100 {
                    r = (r.0.min(x), r.1.min(y), r.2.max(x + 1), r.3.max(y + 1));
                }
            }
        }
        r
    }

    #[test]
    fn transforms_respect_device_scale_and_scroll() {
        let f = render_at(
            &red_box("transform:rotate(90deg)"),
            200,
            200,
            None,
            2.0,
            0.0,
        );
        assert_eq!(extent(&f, RED), Some((50, 30, 70, 70)));
        let g = render_at(
            &red_box("transform:rotate(90deg)"),
            100,
            100,
            None,
            1.0,
            10.0,
        );
        assert_eq!(extent(&g, RED), Some((25, 5, 35, 25)));
    }

    #[test]
    fn fixed_box_inside_a_transformed_one_moves_with_it() {
        let html = "<body style='margin:0;height:500px'><div style='position:absolute;left:10px;top:50px;width:60px;height:60px;transform:rotate(90deg)'>\
            <div style='position:fixed;left:0;top:0;width:10px;height:10px;background:red'></div></div>";
        let a = render_at(html, 100, 100, None, 1.0, 0.0);
        let b = render_at(html, 100, 100, None, 1.0, 20.0);
        let ea = extent(&a, RED).unwrap();
        let eb = extent(&b, RED).unwrap();
        assert_eq!(ea.1, eb.1 + 20, "scrolls with the page: {ea:?} {eb:?}");
    }

    #[test]
    fn nested_transforms_compose() {
        let f = render(
            "<body style='margin:0'><div style='position:absolute;left:0;top:0;width:100px;height:100px;transform:translate(10px,10px)'>\
             <div style='width:20px;height:10px;background:red;transform:translate(5px,5px) scale(2);transform-origin:0 0'></div></div>",
            100,
            100,
            None,
        );
        assert_eq!(extent(&f, RED), Some((15, 15, 55, 35)));
    }
    #[test]
    fn images_are_transformed() {
        let green = Arc::new(Raster {
            width: 20,
            height: 10,
            rgba: [0, 160, 0, 255].repeat(200),
            svg: None,
            id: Default::default(),
        });
        // a 20x10 image at (40, 40) turned 90deg about its top left corner
        // covers x 30..40, y 40..60
        let f = render(
            "<body style='margin:0'><img style='position:absolute;left:40px;top:40px;\
             transform:rotate(90deg);transform-origin:0 0'>",
            100,
            100,
            Some(green),
        );
        assert_eq!(extent(&f, [0, 160, 0]), Some((30, 40, 40, 60)));
        assert_eq!(count(&f, [0, 160, 0]), 200);
    }

    #[test]
    fn scrolled_containers_move_their_content_and_layers() {
        // 100x100 scroller at (0, 0): red 0..100, blue 100..200, then a
        // relatively positioned green layer at 200..220; a fixed child; a
        // static box outside below
        let html = "<body style='margin:0'><div id=s style='width:100px;height:100px;overflow:auto'>\
             <div style='height:100px;background:red'></div>\
             <div style='height:100px;background:blue'></div>\
             <div style='position:relative;height:20px;background:lime'></div>\
             <div style='height:80px'></div>\
             <div style='position:fixed;left:150px;top:0;width:10px;height:10px;background:orange'></div></div>\
             <div style='height:20px;background:black'></div>";
        let f = render_scrolled(html, 200, 150, None, 1.0, 0.0, &[("s", (0.0, 150.0))]);
        // content moved up by 150: blue shows at 0..50, the layer at 50..70
        assert_rgb(&f, 50, 20, [0, 0, 255], "blue scrolled up");
        assert_rgb(&f, 50, 60, [0, 255, 0], "positioned layer scrolled with it");
        assert_rgb(&f, 50, 90, [255, 255, 255], "empty content");
        // nothing leaks out of the scroller, and what follows stays put
        assert_rgb(&f, 50, 110, [0, 0, 0], "the next box");
        assert_rgb(&f, 155, 5, [255, 165, 0], "fixed boxes don't scroll");
        // a thumb: 100 * 100 / (100 + 200) = 33.3 long, at
        // (100 - 33.3) * 150 / 200 = 50 down, 4px wide at the right edge
        let t = rgb(&f, 97, 70);
        assert!(t[0] < 200 && t[0] == t[1] && t[1] == t[2], "thumb {t:?}");
        assert_rgb(&f, 97, 30, [0, 0, 255], "above the thumb");
        assert_rgb(&f, 90, 70, [255, 255, 255], "beside the thumb");
        // the same page unscrolled shows red, and overflow:hidden has no thumb
        let g = render_scrolled(html, 200, 150, None, 1.0, 0.0, &[]);
        assert_rgb(&g, 50, 20, [255, 0, 0], "unscrolled");
        let hidden = html.replace("overflow:auto", "overflow:hidden");
        let h = render_scrolled(&hidden, 200, 150, None, 1.0, 0.0, &[("s", (0.0, 150.0))]);
        assert_rgb(&h, 50, 20, [0, 0, 255], "hidden scrolls too");
        assert_rgb(&h, 97, 70, [255, 255, 255], "no thumb");
    }

    fn svg_raster(src: &str) -> Arc<Raster> {
        let svg = SvgImage::parse(src.as_bytes()).expect("an svg");
        Arc::new(Raster {
            width: svg.width.round() as u32,
            height: svg.height.round() as u32,
            rgba: Vec::new(),
            svg: Some(Arc::new(svg)),
            id: Default::default(),
        })
    }

    #[test]
    fn svg_linear_gradient_pixels() {
        // black to white across 100px: pixel x has its centre at x + .5,
        // so it gets (x + .5) / 100 of the way, times 255
        let f = render(
            &format!(
                "{BOX}<svg width=100 height=10><linearGradient id=g>\
                 <stop stop-color=#000></stop><stop offset=1 stop-color=#fff></stop>\
                 </linearGradient><rect width=100 height=10 fill='url(#g)'></rect></svg>"
            ),
            120,
            20,
            None,
        );
        for x in [0u32, 25, 49, 75, 99] {
            let v = ((x as f32 + 0.5) / 100.0 * 255.0).round() as u8;
            assert_rgb(&f, x, 5, [v, v, v], &format!("x = {x}"));
        }
        assert_rgb(&f, 110, 5, [255, 255, 255], "beyond the svg");
    }

    #[test]
    fn svg_radial_gradient_and_spread_pixels() {
        // red at the centre to blue at r = 50: at 25px out, half way
        let f = render(
            &format!(
                "{BOX}<svg width=100 height=100><radialGradient id=g>\
                 <stop stop-color=red></stop><stop offset=1 stop-color=blue></stop>\
                 </radialGradient><rect width=100 height=100 fill='url(#g)'></rect></svg>"
            ),
            100,
            100,
            None,
        );
        // pixel (50, 50) has its centre (50.5, 50.5) at .707 from the
        // gradient's centre: t = .0141, so 255 * .9859 = 251 red, 4 blue
        assert_rgb(&f, 50, 50, [251, 0, 4], "the centre");
        // pixel (75, 50): 25.505 out, t = .5101
        let t = 25.505f32 / 50.0;
        let (r, b) = ((255.0 * (1.0 - t)).round() as u8, (255.0 * t).round() as u8);
        assert_rgb(&f, 75, 50, [r, 0, b], "half way out");
        assert_rgb(&f, 99, 99, [0, 0, 255], "past the circle: padded");
        // repeat: a 10px vector over 40px gives four ramps
        let f = render(
            &format!(
                "{BOX}<svg width=40 height=4 style=display:block><linearGradient id=g gradientUnits=userSpaceOnUse \
                 x2=10 spreadMethod=repeat><stop stop-color=#000></stop>\
                 <stop offset=1 stop-color=#fff></stop></linearGradient>\
                 <rect width=40 height=4 fill='url(#g)'></rect></svg>"
            ),
            40,
            4,
            None,
        );
        for x in [2u32, 12, 22, 32] {
            assert_rgb(&f, x, 2, [64, 64, 64], &format!("ramp at {x}"));
        }
    }

    #[test]
    fn svg_clip_path_pixels() {
        let f = render(
            &format!(
                "{BOX}<svg width=60 height=60><clipPath id=c><rect width=20 height=20></rect>\
                 <rect x=40 y=40 width=20 height=20></rect></clipPath>\
                 <rect width=60 height=60 fill=red clip-path='url(#c)'></rect></svg>"
            ),
            60,
            60,
            None,
        );
        assert_rgb(&f, 10, 10, [255, 0, 0], "inside the first part");
        assert_rgb(&f, 50, 50, [255, 0, 0], "inside the second part");
        assert_rgb(&f, 30, 30, [255, 255, 255], "clipped away");
        assert_rgb(&f, 19, 5, [255, 0, 0], "the last pixel column of the part");
        assert_rgb(&f, 20, 5, [255, 255, 255], "the first one outside");
    }

    #[test]
    fn svg_dashes_and_use_pixels() {
        let f = render(
            &format!(
                "{BOX}<svg width=40 height=20><defs><line id=l x2=40 stroke-dasharray='10 10' \
                 stroke-width=4></line></defs><use href=#l y=10 stroke=blue></use></svg>"
            ),
            40,
            20,
            None,
        );
        // dashes at 0-10 and 20-30, 4px wide around y = 10
        assert_rgb(&f, 5, 9, [0, 0, 255], "the first dash");
        assert_rgb(&f, 15, 9, [255, 255, 255], "the gap");
        assert_rgb(&f, 25, 10, [0, 0, 255], "the second dash");
        assert_rgb(&f, 5, 13, [255, 255, 255], "below the stroke");
    }

    #[test]
    fn svg_image_is_drawn_sharp_at_any_size() {
        // a 10x10 image with its left half blue, drawn 40x40: a crisp edge
        let img = svg_raster(
            "<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'>\
             <rect width='5' height='10' fill='blue'/></svg>",
        );
        assert_eq!((img.width, img.height), (10, 10), "the intrinsic size");
        let f = render(
            &format!("{BOX}<img style='display:block;width:40px;height:40px'>"),
            60,
            60,
            Some(img.clone()),
        );
        assert_rgb(&f, 0, 0, [0, 0, 255], "top left");
        assert_rgb(&f, 19, 39, [0, 0, 255], "the last blue column");
        assert_rgb(&f, 20, 20, [255, 255, 255], "transparent: the page shows");
        assert_rgb(&f, 45, 5, [255, 255, 255], "beyond the image");
        // at its own size, and at twice the scale
        let f = render_at(&format!("{BOX}<img>"), 40, 40, Some(img), 2.0, 0.0);
        assert_rgb(&f, 9, 19, [0, 0, 255], "the edge at 2x");
        assert_rgb(&f, 10, 0, [255, 255, 255], "past the edge at 2x");
    }

    #[test]
    fn svg_image_viewbox_and_opacity() {
        // no width/height: 300 wide, the viewBox ratio (2:1) gives 150
        let img = svg_raster(
            "<?xml version='1.0'?><svg viewBox='0 0 20 10'>\
             <circle cx='10' cy='5' r='5' fill='red' fill-opacity='0.5'/></svg>",
        );
        assert_eq!((img.width, img.height), (300, 150));
        let f = render(
            &format!("{BOX}<img style='display:block;width:60px;height:30px'>"),
            60,
            30,
            Some(img),
        );
        // half red over white
        assert_rgb(&f, 30, 15, [255, 128, 128], "the circle's centre");
        assert_rgb(&f, 2, 15, [255, 255, 255], "outside the circle");
    }

    #[test]
    fn svg_image_as_background() {
        let img = svg_raster(
            "<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'>\
             <rect width='5' height='5' fill='green'/></svg>",
        );
        let doc = cs_html::parse_document(
            &format!("{BOX}<div style='width:40px;height:20px;background-image:url(a.svg)'></div>"),
            false,
        );
        let ctx = MediaContext {
            width: 40.0,
            height: 20.0,
            dpr: 1.0,
            dark: false,
        };
        let styles = Cascade::new().compute(&doc, &ctx, &ElementState::default());
        let l = cs_layout::layout(
            &doc,
            &styles,
            db(),
            &|_| cs_layout::ImageState::Broken,
            40.0,
            20.0,
        );
        let mut f = Frame::new(40, 20);
        let images = |_: NodeId| None;
        let bg = |_: &str| Some(img.clone());
        let o = PaintOptions {
            fonts: db(),
            scale: 1.0,
            scroll_x: 0.0,
            scroll_y: 0.0,
            images: &images,
            backgrounds: &bg,
            focus: None,
            marks: Marks::default(),
            highlights: &[],
            current_highlight: &[],
            frames: None,
            media: &|_| None,
        };
        paint(&l, &mut f, &o);
        // tiles of 10x10, each with a green 5x5 square
        for (x, y) in [(2, 2), (12, 2), (32, 12)] {
            assert_rgb(&f, x, y, [0, 128, 0], &format!("tile square at {x},{y}"));
        }
        assert_rgb(&f, 7, 2, [255, 255, 255], "the rest of a tile");
    }

    // --- box-shadow, text-shadow, outline ---

    fn page(style: &str) -> Frame {
        let html = format!(
            "<body style='margin:0;background:#fff'><div style='margin:30px;width:40px;height:40px;{style}'></div>"
        );
        render(&html, 100, 100, None)
    }

    #[test]
    fn outer_shadow_is_offset_and_leaves_the_box_clear() {
        let f = page("box-shadow:10px 10px 0 #f00");
        assert_rgb(&f, 75, 75, [255, 0, 0], "shadow corner");
        assert_rgb(&f, 50, 50, [255, 255, 255], "the box is cut out");
        assert_rgb(&f, 35, 75, [255, 255, 255], "left of the shadow");
        assert_rgb(&f, 85, 85, [255, 255, 255], "past it");
    }

    #[test]
    fn spread_and_several_shadows_stack_in_order() {
        let f = page("box-shadow:0 0 0 4px #f00, 0 0 0 8px #00f");
        assert_rgb(&f, 27, 50, [255, 0, 0], "first shadow is on top, nearer");
        assert_rgb(&f, 23, 50, [0, 0, 255], "second one shows around it");
        assert_rgb(&f, 19, 50, [255, 255, 255], "outside both");
        let g = page("box-shadow:0 0 0 -5px #f00;");
        assert_rgb(
            &g,
            50,
            50,
            [255, 255, 255],
            "negative spread beyond the box paints nothing",
        );
    }

    #[test]
    fn blur_fades_the_shadow_about_its_edge() {
        let f = page("box-shadow:0 0 20px #000");
        let edge = rgb(&f, 29, 50)[0];
        assert!((60..200).contains(&edge), "edge {edge}");
        assert!(rgb(&f, 21, 50)[0] > edge, "fades outwards");
        assert_rgb(&f, 5, 50, [255, 255, 255], "far outside");
        assert_eq!(rgb(&f, 50, 50), [255, 255, 255], "box stays clear");
    }

    #[test]
    fn shadow_follows_the_border_radius() {
        let f = page("border-radius:20px;box-shadow:0 0 0 6px #f00");
        assert_rgb(&f, 50, 26, [255, 0, 0], "top edge");
        assert_rgb(&f, 25, 25, [255, 255, 255], "square corner stays clear");
        let sq = page("box-shadow:0 0 0 6px #f00");
        assert_rgb(&sq, 25, 25, [255, 0, 0], "square box fills the corner");
    }

    #[test]
    fn shadow_follows_elliptical_radii() {
        let f = page("border-radius:20px/4px;box-shadow:0 0 0 6px #f00");
        // a circular 26px corner would leave this white
        assert_rgb(&f, 38, 25, [255, 0, 0], "flat ellipse reaches further");
        assert_rgb(&f, 24, 24, [255, 255, 255], "corner is still curved");
    }

    #[test]
    fn inset_shadow_is_inside_the_padding_box() {
        let f = page("background:#fff;box-shadow:inset 0 0 0 5px #0a0");
        assert_rgb(&f, 32, 50, [0, 170, 0], "inside the edge");
        assert_rgb(&f, 50, 50, [255, 255, 255], "centre");
        assert_rgb(&f, 28, 50, [255, 255, 255], "nothing outside");
        let o = page("background:#fff;box-shadow:inset 10px 10px 0 #0a0");
        assert_rgb(&o, 35, 35, [0, 170, 0], "offset inset: top left covered");
        assert_rgb(&o, 65, 65, [255, 255, 255], "bottom right clear");
    }

    #[test]
    fn shadow_uses_current_color_by_default() {
        let f = page("color:#00f;box-shadow:5px 5px 0");
        assert_rgb(&f, 72, 72, [0, 0, 255], "currentcolor");
    }

    #[test]
    fn text_shadow_draws_offset_copies() {
        let html = |sh: &str| {
            format!("<body style='margin:0;background:#fff'><p style='margin:10px;font:40px sans-serif;color:#000;{sh}'>HI</p>")
        };
        let plain = render(&html(""), 100, 100, None);
        let hard = render(&html("text-shadow:6px 6px 0 #f00"), 100, 100, None);
        let red = (0..100u32)
            .flat_map(|y| (0..100u32).map(move |x| (x, y)))
            .filter(|&(x, y)| rgb(&hard, x, y)[1] < 80 && rgb(&hard, x, y)[0] > 200)
            .count();
        assert!(red > 100, "red shadow pixels {red}");
        assert_eq!(
            darkest(&plain, 0, 0, 100, 100),
            darkest(&hard, 0, 0, 100, 100)
        );
        let soft = render(&html("text-shadow:0 0 6px #000"), 100, 100, None);
        assert!(inked(&soft) > inked(&plain) * 3 / 2, "blur spreads the ink");
        let first_on_top = render(
            &html("text-shadow:8px 0 0 #00f, 8px 0 0 #f00"),
            100,
            100,
            None,
        );
        let blue = (0..100u32)
            .flat_map(|y| (0..100u32).map(move |x| (x, y)))
            .filter(|&(x, y)| rgb(&first_on_top, x, y) == [0, 0, 255])
            .count();
        assert!(
            blue > 100 && blue > inked(&plain) / 4,
            "blue on top: {blue}"
        );
    }

    #[test]
    fn outline_sits_outside_without_changing_layout() {
        let f = page("outline:3px solid #f00;outline-offset:4px");
        assert_rgb(&f, 24, 50, [255, 0, 0], "ring");
        assert_rgb(&f, 28, 50, [255, 255, 255], "gap to the box");
        assert_rgb(&f, 20, 50, [255, 255, 255], "nothing beyond");
        let plain = page("");
        let g = page("background:#888");
        let h = page("background:#888;outline:3px solid #f00");
        assert_eq!(rgb(&g, 40, 40), rgb(&h, 40, 40));
        assert_eq!(rgb(&g, 69, 69), rgb(&h, 69, 69), "the box is not resized");
        assert_eq!(inked(&plain), 0);
    }

    #[test]
    fn outline_styles() {
        let ring = |st: &str| page(&format!("outline:6px {st} #f00;outline-offset:2px"));
        // look along the middle of the top band
        let top = |f: &Frame| runs_h(f, 24, 20, 80, [255, 0, 0]);
        assert_eq!(top(&ring("solid")).len(), 1);
        assert!(top(&ring("dashed")).len() > 2, "dashes");
        assert!(top(&ring("dotted")).len() > 4, "dots");
        let d = ring("double");
        assert_rgb(&d, 50, 22, [255, 0, 0], "outer line");
        assert_rgb(&d, 50, 25, [255, 255, 255], "gap between the lines");
        assert_rgb(&d, 50, 27, [255, 0, 0], "inner line");
        let a = page("outline:auto;outline-color:#f00");
        assert_rgb(&a, 29, 50, [255, 0, 0], "auto is a 2px solid line");
        assert_rgb(&a, 27, 50, [255, 255, 255], "no wider");
    }

    #[test]
    fn unequal_border_widths_keep_the_corners_round() {
        // 6px top/bottom and 2px sides with a 20px radius: the corner is
        // curved (white outside), and the inner edge curves too
        let f = render(
            "<body style='margin:0'><div style='width:76px;height:36px;background:#fff;\
             border:solid #000;border-width:6px 2px;border-radius:20px'></div>",
            80,
            50,
            None,
        );
        assert_rgb(&f, 0, 0, [255, 255, 255], "square corner is gone");
        assert_rgb(&f, 40, 2, [0, 0, 0], "top border");
        assert_rgb(&f, 1, 24, [0, 0, 0], "side border");
        assert_rgb(&f, 5, 8, [0, 0, 0], "inner corner curve is border");
        assert_rgb(&f, 40, 20, [255, 255, 255], "inside");
    }

    #[test]
    fn gradients_are_clipped_to_elliptical_radii() {
        let f = render(
            "<body style='margin:0'><div style='width:100px;height:40px;\
             background:linear-gradient(#f00,#f00);border-radius:25px/12px'></div>",
            100,
            40,
            None,
        );
        assert_rgb(&f, 0, 0, [255, 255, 255], "corner outside the ellipse");
        assert_rgb(&f, 50, 20, [255, 0, 0], "centre");
        // (3, 6) is inside a circle of radius 12 but outside the ellipse
        assert_rgb(
            &f,
            2,
            3,
            [255, 255, 255],
            "ellipse is tighter than a circle",
        );
    }

    #[test]
    fn decoration_line_styles() {
        // lit pixels of a 2px line style over 60px: (rows lit, columns lit in the first row)
        let lit = |style: DecoStyle| {
            let mut f = Frame::filled(60, 20, [255, 255, 255, 255]);
            let mut c = Canvas::new(&mut f);
            deco_line(&mut c, style, (0.0, 4.0), 60.0, 2.0, 1.0, Color::BLACK);
            let dark = |x, y| f.get(x, y)[0] < 128;
            let rows = (0..20).filter(|&y| (0..60).any(|x| dark(x, y))).count();
            let cols = (0..60).filter(|&x| dark(x, 4)).count();
            (rows, cols)
        };
        assert_eq!(lit(DecoStyle::Solid), (2, 60));
        assert_eq!(lit(DecoStyle::Double), (4, 60), "two 2px bars");
        let (dotted_rows, dotted) = lit(DecoStyle::Dotted);
        let (_, dashed) = lit(DecoStyle::Dashed);
        assert_eq!(dotted_rows, 2);
        assert!((25..=35).contains(&dotted), "{dotted}");
        assert!(dashed > dotted && dashed < 60, "{dashed}");
        let (wavy_rows, _) = lit(DecoStyle::Wavy);
        assert!(wavy_rows > 4, "the wave moves up and down: {wavy_rows}");
    }

    #[test]
    fn object_position_places_a_contained_image() {
        // a 2x1 image contained in a 40x40 box: 40x20, at the top or bottom
        let img = Arc::new(Raster {
            width: 2,
            height: 1,
            rgba: [0u8, 0, 255, 255].repeat(2),
            svg: None,
            id: Default::default(),
        });
        let at = |pos: &str| {
            render(
                &format!(
                    "<body style='margin:0'><img style='width:40px;height:40px;display:block;\
                     object-fit:contain;object-position:{pos}'>"
                ),
                40,
                40,
                Some(img.clone()),
            )
        };
        let (top, bottom) = (at("50% 0"), at("50% 100%"));
        assert_rgb(&top, 20, 5, [0, 0, 255], "top: image");
        assert_rgb(&top, 20, 35, [255, 255, 255], "top: empty below");
        assert_rgb(&bottom, 20, 35, [0, 0, 255], "bottom: image");
        assert_rgb(&bottom, 20, 5, [255, 255, 255], "bottom: empty above");
    }
}
