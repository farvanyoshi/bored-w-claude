//! Layout output: a tree of positioned fragments in document coordinates
//! (CSS px), plus hit testing.

use std::sync::Arc;

use cs_css::style::DecoStyle;
use cs_css::transform::Mat;
use cs_css::{Color, ComputedStyle};
use cs_dom::NodeId;
use cs_font::{FontSpec, ShapedRun};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }
    pub fn union(&self, o: &Rect) -> Rect {
        if self.w <= 0.0 && self.h <= 0.0 {
            return *o;
        }
        if o.w <= 0.0 && o.h <= 0.0 {
            return *self;
        }
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        Rect::new(
            x,
            y,
            self.right().max(o.right()) - x,
            self.bottom().max(o.bottom()) - y,
        )
    }
    pub fn intersects(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.x += dx;
        self.y += dy;
    }
}

/// Which kind of form control a replaced fragment draws.
#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Text {
        value: String,
        placeholder: bool,
        password: bool,
    },
    Button(String),
    Checkbox(bool),
    Radio(bool),
    Select(String),
    /// A `<select>` shown as a list: the rows in view, with whether each is
    /// selected, and how many rows tall it is.
    List {
        rows: Vec<(String, bool)>,
        size: usize,
    },
    TextArea(String),
    /// `<progress>`: the fraction done, or `None` when indeterminate.
    Progress(Option<f32>),
    /// `<input type=color>`: a swatch of the value.
    Color(Color),
    /// `<input type=range>`: the thumb position, 0 to 1.
    Range(f32),
    /// `<meter>`: the filled fraction and the region it falls in.
    Meter(f32, MeterZone),
}

/// Which region of a `<meter>` the value is in (sets the bar's colour).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MeterZone {
    Optimum,
    Suboptimal,
    EvenLessGood,
}

/// Text decoration lines (propagated from decorating ancestors).
/// One decoration line: its colour, style and thickness (px; `None` is
/// the font's own).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecoLine {
    pub color: Color,
    pub style: DecoStyle,
    pub thickness: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Decoration {
    pub underline: Option<DecoLine>,
    pub overline: Option<DecoLine>,
    pub line_through: Option<DecoLine>,
}

impl Decoration {
    pub fn is_none(&self) -> bool {
        self.underline.is_none() && self.overline.is_none() && self.line_through.is_none()
    }
    /// Add the decorations `s` declares on top of these.
    pub fn with(mut self, s: &ComputedStyle) -> Decoration {
        let d = &s.text_decoration;
        let line = Some(DecoLine {
            color: s.resolve(d.color),
            style: d.style,
            thickness: d.thickness.as_ref().map(|t| t.resolve(s.font_size)),
        });
        if d.underline {
            self.underline = line;
        }
        if d.overline {
            self.overline = line;
        }
        if d.line_through {
            self.line_through = line;
        }
        self
    }
}

#[derive(Clone, Debug)]
pub enum FragKind {
    /// A block-level or atomic box (backgrounds, borders, children).
    Box,
    /// A piece of an inline element on one line (backgrounds/borders).
    InlineBox,
    /// Shaped text (glyph x positions relative to `rect.x`); `baseline` is
    /// in the same coordinate space as `rect.y`.
    Text {
        run: ShapedRun,
        font: Arc<FontSpec>,
        baseline: f32,
        text: String,
        deco: Decoration,
        text_node: Option<NodeId>,
        /// White space in the source before this text that its line may
        /// not show: a space, or a newline for a forced break.
        before: Option<char>,
    },
    Image {
        node: NodeId,
    },
    Control(Control),
    /// iframe/video/object: an empty replaced box.
    Embed,
    /// An `<svg>`: what to draw inside its content box. Its shapes follow
    /// as `SvgShape` children.
    Svg(Arc<crate::svg::SvgScene>),
    /// An element inside an `<svg>` that has geometry: only its box (for
    /// `getBoundingClientRect` and hit testing). It paints nothing itself.
    SvgShape,
    /// A list-item marker (bullet or number).
    Marker {
        text: String,
        font: Arc<FontSpec>,
        baseline: f32,
        bullet: Option<char>,
    },
    /// Internal: where an absolutely positioned box goes (replaced before
    /// layout returns).
    Placeholder(u32),
}

/// A fragment's transform, see [`Fragment::transform`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Xf {
    None,
    /// Singular, infinite or huge: the box and its subtree are not painted
    /// and cannot be hit.
    Degenerate,
    M(Mat),
}

/// A line box, as `-webkit-line-clamp` and multi-column layout see it.
#[derive(Clone, Debug)]
pub(crate) struct Line {
    pub top: f32,
    pub bottom: f32,
    pub baseline: f32,
    /// Where the room for it ends.
    pub right: f32,
    /// Which children of the block container are on it.
    pub kids: std::ops::Range<usize>,
}

#[derive(Clone, Debug)]
pub struct Fragment {
    pub node: Option<NodeId>,
    pub style: Arc<ComputedStyle>,
    pub kind: FragKind,
    /// Border box.
    pub rect: Rect,
    pub border: [f32; 4],
    /// Border widths to draw, when they differ from `border` (collapsed
    /// table borders: layout holds half of each, painting draws a whole
    /// line from one side only).
    pub paint_border: Option<[f32; 4]>,
    /// Where those borders sit relative to `rect` (their offset).
    pub paint_offset: [f32; 2],
    /// Space at the top and bottom of `rect` taken by table captions:
    /// the table's own box (background, border) is `rect` without it.
    pub caps: [f32; 2],
    pub padding: [f32; 4],
    /// A fieldset with a rendered legend: the background and borders start
    /// this far below the top of `rect` (the legend's vertical middle).
    pub border_top_inset: f32,
    /// The x range (relative to `rect.x`) where the legend interrupts the
    /// top border.
    pub border_gap: Option<(f32, f32)>,
    /// A broken image with alt text: its 16px icon sits at the top left.
    pub broken_icon: bool,
    pub children: Vec<Fragment>,
    /// Clips descendants to the padding box (overflow != visible).
    pub clip: bool,
    /// position: fixed (stays put while the page scrolls).
    pub fixed: bool,
    /// Positioned (relative/absolute/fixed/sticky): painted in a later layer.
    pub positioned: bool,
    /// Scroll offset of a scroll container: its children are shown moved
    /// by minus this. Set by the embedder ([`crate::LayoutResult::apply_scroll`]).
    pub scroll: (f32, f32),
    /// `position: sticky`: how the box is moved now.
    pub sticky: Option<Box<crate::sticky::Sticky>>,
    /// The used sizes of a grid's columns and rows, and how many of them
    /// come before the explicit grid.
    pub grid: Option<Box<GridTracks>>,
    /// This box or one inside it is sticky.
    pub(crate) has_sticky: bool,
    /// The lines of a block container relative to its top left corner; only
    /// recorded where `Ctx::lines` asks for them.
    pub(crate) lines: Vec<Line>,
    /// Which layout of a box this is ([`crate::reuse::Memo`]), or 0.
    pub(crate) memo: u32,
    pub(crate) reused: Reused,
    /// The position and baseline relative to the parent's position, which
    /// `rect` has during layout. Of a `Taken` fragment: where it was.
    pub(crate) rel: [f32; 3],
    /// Does the style have a transform?
    transforms: bool,
    /// [`Fragment::overflow_rect`], once [`Fragment::finish`] ran.
    overflow: Option<Rect>,
}

/// See [`Fragment::grid`].
pub type GridTracks = [(Vec<f32>, usize); 2];

/// Whether a fragment comes from the layout before.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Reused {
    No,
    /// Yes, and what is in it is still at its old place in the document.
    Taken,
    Placed,
}

impl Fragment {
    pub fn new(
        node: Option<NodeId>,
        style: Arc<ComputedStyle>,
        kind: FragKind,
        rect: Rect,
    ) -> Fragment {
        crate::stats::fragment_made();
        let transforms = style.transform.is_set();
        Fragment {
            node,
            style,
            kind,
            rect,
            border: [0.0; 4],
            paint_border: None,
            paint_offset: [0.0; 2],
            caps: [0.0; 2],
            padding: [0.0; 4],
            border_top_inset: 0.0,
            border_gap: None,
            broken_icon: false,
            children: Vec::new(),
            clip: false,
            fixed: false,
            positioned: false,
            scroll: (0.0, 0.0),
            sticky: None,
            grid: None,
            has_sticky: false,
            lines: Vec::new(),
            memo: 0,
            transforms,
            overflow: None,
            reused: Reused::No,
            rel: [0.0; 3],
        }
    }

    /// Move this box and what is in it, except fixed boxes.
    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.rect.translate(dx, dy);
        if let Some(o) = &mut self.overflow {
            o.translate(dx, dy);
        }
        match &mut self.kind {
            FragKind::Text { baseline, .. } | FragKind::Marker { baseline, .. } => *baseline += dy,
            _ => {}
        }
        for c in self.children.iter_mut().filter(|c| !c.fixed) {
            c.translate(dx, dy);
        }
    }

    /// The box that carries the background and borders: `rect` without
    /// the table captions above and below it.
    pub fn box_rect(&self) -> Rect {
        Rect::new(
            self.rect.x,
            self.rect.y + self.caps[0],
            self.rect.w,
            (self.rect.h - self.caps[0] - self.caps[1]).max(0.0),
        )
    }

    pub fn content_box(&self) -> Rect {
        let (b, p) = (self.border, self.padding);
        Rect::new(
            self.rect.x + b[3] + p[3],
            self.rect.y + b[0] + p[0],
            (self.rect.w - b[1] - b[3] - p[1] - p[3]).max(0.0),
            (self.rect.h - b[0] - b[2] - p[0] - p[2]).max(0.0),
        )
    }

    pub fn padding_box(&self) -> Rect {
        let r = self.box_rect();
        Rect::new(
            r.x + self.border[3],
            r.y + self.border[0],
            (r.w - self.border[1] - self.border[3]).max(0.0),
            (r.h - self.border[0] - self.border[2]).max(0.0),
        )
    }

    /// The CSS transform of this box, in the coordinates of its parent
    /// (document, or viewport for fixed boxes): the local matrix moved to
    /// the box's position. Text, markers and inline boxes are not
    /// transformed on their own.
    pub fn transform(&self) -> Xf {
        if !self.transforms
            || matches!(
                self.kind,
                FragKind::Text { .. }
                    | FragKind::Marker { .. }
                    | FragKind::Placeholder(_)
                    | FragKind::SvgShape
                    | FragKind::InlineBox
            )
        {
            return Xf::None;
        }
        let (w, h) = (self.rect.w, self.rect.h);
        let Some(local) = self.style.transform.matrix(w, h) else {
            return Xf::None;
        };
        let m = Mat::translate(self.rect.x, self.rect.y)
            .mul(&local)
            .mul(&Mat::translate(-self.rect.x, -self.rect.y));
        if m.is_usable() {
            Xf::M(m)
        } else {
            Xf::Degenerate
        }
    }

    /// A scroll container: an element box that clips its content
    /// (`overflow: hidden | auto | scroll`; `clip` is not scrollable).
    pub fn is_scroll_container(&self) -> bool {
        use cs_css::style::Overflow;
        self.clip
            && self.node.is_some()
            && matches!(self.kind, FragKind::Box)
            && (self.style.overflow_x != Overflow::Clip || self.style.overflow_y != Overflow::Clip)
    }

    /// Whether the user can scroll this box horizontally and vertically
    /// (`overflow: auto | scroll`; `hidden` scrolls only by script).
    pub fn user_scrollable(&self) -> (bool, bool) {
        use cs_css::style::Overflow;
        let u = |o: Overflow| matches!(o, Overflow::Auto | Overflow::Scroll);
        (u(self.style.overflow_x), u(self.style.overflow_y))
    }

    /// The scrollable overflow of a scroll container, in unscrolled
    /// document coordinates: its padding box and everything its in-flow
    /// and positioned descendants reach (through their transforms).
    pub fn scrollable_overflow(&self) -> Rect {
        let mut r = self.padding_box();
        for c in &self.children {
            if !c.fixed {
                r = r.union(&c.overflow_in_parent());
            }
        }
        r
    }

    /// How far a scroll container can scroll right and down.
    pub fn max_scroll(&self) -> (f32, f32) {
        if !self.is_scroll_container() {
            return (0.0, 0.0);
        }
        let o = self.scrollable_overflow();
        let pb = self.padding_box();
        (
            (o.right() - pb.right()).max(0.0),
            (o.bottom() - pb.bottom()).max(0.0),
        )
    }

    /// Bounding box of this fragment and all descendants (that aren't clipped away).
    /// A transformed box reports the bounds of its transformed overflow.
    pub fn overflow_rect(&self) -> Rect {
        if let Some(o) = self.overflow {
            return o;
        }
        let mut r = self.rect;
        if !self.clip {
            for c in &self.children {
                if !c.fixed {
                    r = r.union(&c.overflow_in_parent());
                }
            }
        }
        r
    }

    /// Forget what [`Self::finish`] found: this box or one in it moved.
    pub(crate) fn unfinish(&mut self) {
        self.overflow = None;
    }

    /// Once the layout is done, work out what depends on all that is in a
    /// box: how far it reaches, and whether a sticky box is in it (then
    /// `sticky::update` visits it). What is still known is not visited.
    pub(crate) fn finish(&mut self) {
        if self.overflow.is_some() {
            return;
        }
        self.has_sticky = self.sticky.is_some();
        for c in &mut self.children {
            c.finish();
            self.has_sticky |= c.has_sticky;
        }
        self.overflow = Some(self.overflow_rect());
    }

    /// The overflow as a parent sees it (through this box's transform).
    /// A sticky box counts where it would be if it were static, so that
    /// scrolling never changes how far there is to scroll.
    pub fn overflow_in_parent(&self) -> Rect {
        let r = self.overflow_rect();
        let mut o = match self.transform() {
            Xf::None => r,
            Xf::Degenerate => Rect::new(self.rect.x, self.rect.y, 0.0, 0.0),
            Xf::M(m) => {
                let (x0, y0, x1, y1) = m.bounds(r.x, r.y, r.w, r.h);
                Rect::new(x0, y0, x1 - x0, y1 - y0)
            }
        };
        if let Some(s) = &self.sticky {
            o.translate(-s.shift.0, -s.shift.1);
        }
        o
    }

    /// The deepest node under (x, y) in document coordinates; `scroll_y`
    /// is used for fixed fragments.
    pub fn hit_test(&self, x: f32, y: f32, scroll_y: f32) -> Option<NodeId> {
        self.hit(Some((x, y)), Some((x, y)), scroll_y)
    }

    /// `flow` is the point as this box's parent has it, `abs` as its
    /// containing block has it if it is absolutely positioned; `None` where
    /// an `overflow` box on the way has clipped the point off. A static
    /// `overflow` box neither clips nor scrolls what is positioned outside it.
    fn hit(
        &self,
        flow: Option<(f32, f32)>,
        abs: Option<(f32, f32)>,
        scroll_y: f32,
    ) -> Option<NodeId> {
        use cs_css::style::Position;
        let escapes = self.positioned && self.style.position == Position::Absolute;
        let own = if escapes { abs } else { flow };
        // nothing left to find: clipped off, here and for what escapes
        let (x, y) = own.or(abs)?;
        let (mut px, mut py) = if self.fixed {
            (x, y - scroll_y)
        } else {
            (x, y)
        };
        // points inside a transformed box are mapped back through its matrix
        match self.transform() {
            Xf::None => {}
            Xf::Degenerate => return None,
            Xf::M(m) => (px, py) = m.inverse()?.apply(px, py),
        }
        let at = (px - self.rect.x, py - self.rect.y);
        let placed = !matches!(self.kind, FragKind::Placeholder(_));
        if placed && own.is_some() && self.style.clipped_away(at, (self.rect.w, self.rect.h)) {
            return None;
        }
        let inside = own.is_some()
            && (!self.clip || self.padding_box().contains(px, py) || self.rect.contains(px, py));
        // positioned children paint on top: test them first, then the rest, in reverse order
        for pass in [true, false] {
            for c in self.children.iter().rev() {
                if c.positioned == pass {
                    // children of a scrolled box are shown moved up and left
                    let moved = (px + self.scroll.0, py + self.scroll.1);
                    let found = if c.fixed {
                        c.hit(Some((x, y)), Some((x, y)), scroll_y)
                    } else {
                        let flow = inside.then_some(moved);
                        let abs = if self.positioned { flow } else { abs };
                        c.hit(flow, abs, scroll_y)
                    };
                    if found.is_some() {
                        return found;
                    }
                }
            }
        }
        if inside && self.rect.contains(px, py) && self.style.pointer_events && self.style.visible {
            if !matches!(self.kind, FragKind::Placeholder(_)) {
                return self.node;
            }
        }
        None
    }

    /// See [`crate::LayoutResult::point_in`].
    pub fn point_in(&self, n: NodeId, x: f32, y: f32, scroll_y: f32) -> Option<(f32, f32)> {
        let (mut px, mut py) = if self.fixed {
            (x, y - scroll_y)
        } else {
            (x, y)
        };
        match self.transform() {
            Xf::None => {}
            Xf::Degenerate => return None,
            Xf::M(m) => (px, py) = m.inverse()?.apply(px, py),
        }
        if self.node == Some(n) {
            let b = self.content_box();
            return Some((px - b.x, py - b.y));
        }
        self.children.iter().find_map(|c| {
            let (cx, cy) = if c.fixed {
                (x, y)
            } else {
                (px + self.scroll.0, py + self.scroll.1)
            };
            c.point_in(n, cx, cy, scroll_y)
        })
    }

    /// Visit every fragment (pre-order).
    pub fn walk<'a>(&'a self, f: &mut dyn FnMut(&'a Fragment)) {
        f(self);
        for c in &self.children {
            c.walk(f);
        }
    }
}
