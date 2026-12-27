//! A minimal SVG renderer's front half: an `<svg>` element's subtree
//! becomes a [`SvgScene`] (polygons to fill, each with a paint and the clip
//! paths that apply) and the page-space bounding box of every element that
//! has geometry.
//!
//! Supported: the viewport from `width`/`height` (the content box), `viewBox`
//! and `preserveAspectRatio`; `rect` (with `rx`/`ry`), `circle`, `ellipse`,
//! `line`, `polyline`, `polygon` and `path` (all commands); `g`, `a` and
//! nested `svg`; `use` of any element, `symbol` (its own viewport) and
//! nested `svg`, with the referenced content inheriting from the `use`;
//! `transform` lists; `fill`, `stroke` and their opacities, `fill-rule`,
//! `stroke-width`, `-linejoin`, `-linecap`, `-miterlimit`, `-dasharray`,
//! `-dashoffset` and `opacity` from attributes or CSS, inherited;
//! `linearGradient` and `radialGradient` (units, `gradientTransform`,
//! `spreadMethod`, `href` templates, focal point) as fill and stroke paint;
//! `clipPath` (units, the clip rule of each child, nested clip paths);
//! `text` and `tspan` (`x`/`y`/`dx`/`dy` lists, `text-anchor`, the font
//! properties) drawn from the font's outlines (see [`text`]); patterns
//! ([`pattern`]), `<image>` ([`image`]), group opacity and masks as
//! layers ([`group`]), markers ([`marker`]). Not supported (not drawn):
//! filters, `foreignObject`, `textPath`.
//!
//! The boxes are what `getBoundingClientRect` reports in Chromium: the
//! bounds of the element's untransformed fill bounding box taken through
//! its transform to the page (no stroke), and for a group the union of its
//! children's. Content drawn through a `use` gets a box only for the `use`.
//!
//! All numbers come from hostile pages: see [`path`] for the caps, and the
//! constants here for the element, depth and point limits. A `use` counts
//! the elements it draws against [`MAX_ELEMENTS`], so nested references
//! cannot multiply the work.

pub mod dom;
pub mod group;
pub mod image;
pub mod marker;
pub mod model;
pub mod path;
pub mod pattern;
pub mod server;
pub mod stroke;
pub mod text;
pub mod transform;

use cs_mem::LeanSort;
use std::collections::HashMap;
use std::sync::Arc;

use cs_css::style::{Overflow, SvgPaint};
use cs_css::{Color, ComputedStyle, StyleMap};
use cs_dom::{Document, ElementData, Namespace, NodeId};
use cs_font::FontDb;

use crate::fragment::Rect;
use path::{Seg, Subpath};
use stroke::{Pen, Poly};
use transform::{parse_transform, viewbox_transform, Tf};

pub use model::{SvgImageRef, SvgLayer, SvgMask, SvgPattern, SvgPixels};
pub use server::{GradShape, Spread, SvgGradient};

/// Elements visited in one `<svg>` (those drawn through `use` included).
pub const MAX_ELEMENTS: usize = 20_000;
/// Nesting depth of groups and `use` references.
pub const MAX_DEPTH: usize = 64;
/// Points kept for painting, in all, per `<svg>`.
pub const MAX_SCENE_POINTS: usize = 2_000_000;
/// Points one shape may flatten to.
pub const MAX_SHAPE_POINTS: usize = 500_000;
/// Coordinates are clamped to this before they reach the rasterizer.
pub const MAX_COORD: f64 = 1.0e6;
/// Clip paths one item may be clipped by (nested `clip-path`s).
pub const MAX_CLIPS: usize = 8;

/// What fills an item's polygons.
#[derive(Clone, Debug)]
pub enum SvgFill {
    Solid(Color),
    Gradient(Arc<SvgGradient>),
    /// A `<pattern>` (see [`pattern`]).
    Pattern(Arc<SvgPattern>),
    /// An `<image>`'s raster (see [`image`]).
    Image(Arc<SvgImageRef>),
}

/// The geometry of a clip path in the content box's space: the union of
/// its parts, each filled by its own rule.
#[derive(Clone, Debug, Default)]
pub struct SvgClip {
    pub parts: Vec<(Vec<Vec<(f32, f32)>>, bool)>,
}

/// Polygons filled with one paint.
#[derive(Clone, Debug)]
pub struct SvgItem {
    /// CSS px from the top left of the svg's content box.
    pub polys: Vec<Vec<(f32, f32)>>,
    pub evenodd: bool,
    pub paint: SvgFill,
    /// Clip paths, all of which apply (their intersection).
    pub clips: Vec<Arc<SvgClip>>,
}

impl SvgItem {
    /// The colour of a solid paint.
    pub fn solid(&self) -> Option<Color> {
        match self.paint {
            SvgFill::Solid(c) => Some(c),
            _ => None,
        }
    }
}

/// What to draw for one `<svg>`, in paint order.
#[derive(Clone, Debug, Default)]
pub struct SvgScene {
    /// The content box.
    pub width: f32,
    pub height: f32,
    /// Clip to the content box (`overflow` is not visible).
    pub clip: bool,
    pub items: Vec<SvgItem>,
    /// Ranges of `items` composited as groups (group opacity, masks),
    /// sorted by start, then by end descending (see [`SvgLayer`]).
    pub layers: Vec<SvgLayer>,
}

/// The box of one element with geometry, relative to the content box.
#[derive(Clone, Debug)]
pub struct SvgBox {
    pub node: NodeId,
    pub style: Arc<ComputedStyle>,
    pub rect: Rect,
}

use model::Bounds;

/// The drawing state handed down the tree.
#[derive(Clone)]
pub(crate) struct Ctx {
    /// User space to the content box.
    ctm: Tf,
    opacity: f64,
    /// The size of the nearest viewport (for percentages).
    vp: (f64, f64),
    depth: usize,
    /// The style the element inherits from (the `use` for referenced
    /// content).
    parent: Arc<ComputedStyle>,
    /// Inside the content of a `use` (no boxes).
    in_use: bool,
}

pub(crate) struct Builder<'a> {
    doc: &'a Document,
    styles: &'a StyleMap,
    fonts: &'a FontDb,
    items: Vec<SvgItem>,
    /// Layers over `items`, in the order they end (sorted when the scene
    /// is done).
    layers: Vec<SvgLayer>,
    boxes: Vec<SvgBox>,
    points: usize,
    elements: usize,
    /// Elements by id, fetched on the first reference.
    ids: Option<Arc<HashMap<String, NodeId>>>,
    /// The shadow root the `<svg>` is in.
    tree: Option<NodeId>,
    /// The `use` elements and clip paths being expanded (cycles).
    active: Vec<NodeId>,
    /// Shape geometry by element: a `use` drawing an element again (or a
    /// clip path used again) does not parse and flatten it again.
    geoms: HashMap<NodeId, Option<Arc<Geometry>>>,
}

/// Build the scene of the `<svg>` element `root`, whose content box is
/// `width` by `height` CSS px.
pub fn build(
    doc: &Document,
    styles: &StyleMap,
    fonts: &FontDb,
    root: NodeId,
    width: f32,
    height: f32,
) -> (SvgScene, Vec<SvgBox>) {
    build_with(doc, styles, fonts, root, width, height, None)
}

/// [`build`], with the `viewBox` to use when the root has none (an SVG
/// image without one is stretched from its own size to the box it is
/// drawn in).
pub fn build_with(
    doc: &Document,
    styles: &StyleMap,
    fonts: &FontDb,
    root: NodeId,
    width: f32,
    height: f32,
    default_view_box: Option<(f64, f64, f64, f64)>,
) -> (SvgScene, Vec<SvgBox>) {
    let (w, h) = (width.max(0.0) as f64, height.max(0.0) as f64);
    let mut b = Builder::new(doc, styles, fonts);
    b.tree = doc.containing_shadow_root(root);
    let root_style = styles.get_svg(root).cloned();
    let clip = root_style
        .as_ref()
        .is_some_and(|s| s.overflow_x != Overflow::Visible || s.overflow_y != Overflow::Visible);
    if let (true, Some(rs)) = (w > 0.0 && h > 0.0, root_style) {
        let (vb, par) = match view_box(doc, root) {
            Some(v) => (
                Some(v),
                attr_ci(doc, root, "preserveAspectRatio").unwrap_or(""),
            ),
            None => (default_view_box.filter(|v| v.2 > 0.0 && v.3 > 0.0), "none"),
        };
        let (ctm, vp) = match vb {
            Some(v) => (viewbox_transform(v, par, w, h), (v.2, v.3)),
            None => (Tf::ID, (w, h)),
        };
        let ctx = Ctx {
            ctm,
            opacity: 1.0,
            vp,
            depth: 0,
            parent: rs,
            in_use: false,
        };
        b.children(root, &ctx);
    }
    let layers = sort_layers(std::mem::take(&mut b.layers));
    (
        SvgScene {
            width: width.max(0.0),
            height: height.max(0.0),
            clip,
            items: b.items,
            layers,
        },
        b.boxes,
    )
}

/// Layers in the order the painter walks them: by start, an enclosing
/// layer (ending later) before the layers it holds; empty ones dropped.
pub(crate) fn sort_layers(mut layers: Vec<SvgLayer>) -> Vec<SvgLayer> {
    layers.retain(|l| l.end > l.start);
    // stable: of two layers over the same items, the one pushed later
    // (the outer one, pushed when its element ends) comes first
    layers.reverse();
    layers.lean_sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
    layers
}

/// An attribute by its SVG (camel-case) name, or the lower-case name the
/// HTML parser may have left.
fn attr_ci<'d>(doc: &'d Document, el: NodeId, name: &str) -> Option<&'d str> {
    let e = doc.element(el)?;
    e.attr(name).or_else(|| {
        let lower = name.to_ascii_lowercase();
        (lower != name).then(|| e.attr(&lower)).flatten()
    })
}

/// `viewBox` as (min-x, min-y, width, height), if valid.
fn view_box(doc: &Document, el: NodeId) -> Option<Bounds> {
    let v = attr_ci(doc, el, "viewBox")?;
    let n = path::number_list(v, 5);
    match n.as_slice() {
        &[x, y, w, h] if w > 0.0 && h > 0.0 => Some((x, y, w, h)),
        _ => None,
    }
}

thread_local! {
    /// The last id map: (document address, version, node count, map).
    static IDS: std::cell::RefCell<Option<(usize, u64, usize, Arc<HashMap<String, NodeId>>)>> =
        const { std::cell::RefCell::new(None) };
}

/// The document's elements by id (the first of each id), built once per
/// document version and shared by every `<svg>` laid out from it (a page
/// of icons would otherwise walk the whole document once per icon).
/// Lookups check the element still has the id, and a map that names an
/// element without it is built again (`fresh`), so a stale map (another
/// document at the same address, version and size) is noticed when it is
/// used.
fn id_map(doc: &Document, fresh: bool) -> Arc<HashMap<String, NodeId>> {
    let key = (
        doc as *const Document as usize,
        doc.version,
        doc.nodes.len(),
    );
    if !fresh {
        let hit = IDS.with(|c| {
            c.borrow()
                .as_ref()
                .filter(|e| (e.0, e.1, e.2) == key)
                .map(|e| e.3.clone())
        });
        if let Some(m) = hit {
            return m;
        }
    }
    let mut m = HashMap::new();
    for n in doc.descendants(cs_dom::ROOT) {
        if let Some(i) = doc.element(n).and_then(|e| e.id()) {
            if !m.contains_key(i) {
                m.insert(i.to_string(), n);
            }
        }
    }
    let m = Arc::new(m);
    IDS.with(|c| *c.borrow_mut() = Some((key.0, key.1, key.2, m.clone())));
    m
}

/// The element an `href` (or `xlink:href`) names, by its fragment.
fn href(e: &ElementData) -> Option<&str> {
    let h = e.attr("href").or_else(|| e.attr("xlink:href"))?.trim();
    h.strip_prefix('#').filter(|id| !id.is_empty())
}

fn union(a: Option<Bounds>, b: Bounds) -> Option<Bounds> {
    Some(match a {
        None => b,
        Some(a) => (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)),
    })
}

fn clamp_f32(v: f64) -> f32 {
    v.clamp(-MAX_COORD, MAX_COORD) as f32
}

/// The style of `own` as content of a `use`: each inherited SVG property
/// it took from its parent in the document (`was`) comes from `now`
/// instead. A property the element sets to its parent's value counts as
/// inherited too, which gives the same result unless `now` differs and the
/// author meant to pin the value.
fn reinherit(own: &ComputedStyle, was: &ComputedStyle, now: &ComputedStyle) -> ComputedStyle {
    let mut s = own.clone();
    macro_rules! re {
        ($($f:ident),*) => {$(
            if own.$f == was.$f {
                s.$f = now.$f.clone();
            }
        )*};
    }
    re!(
        color,
        fill,
        fill_opacity,
        fill_evenodd,
        stroke,
        stroke_opacity,
        stroke_width,
        stroke_linejoin,
        stroke_linecap,
        stroke_miterlimit,
        stroke_dasharray,
        stroke_dashoffset,
        clip_evenodd,
        text_anchor,
        marker_start,
        marker_mid,
        marker_end,
        visible,
        font_family,
        font_size,
        font_weight,
        italic,
        letter_spacing,
        word_spacing
    );
    s
}

/// Geometry of a basic shape or path, in its user space: the subpaths and
/// the exact fill bounding box when it is known without the points.
type Geometry = (Vec<Subpath>, Option<Bounds>);

impl<'a> Builder<'a> {
    pub(crate) fn new(doc: &'a Document, styles: &'a StyleMap, fonts: &'a FontDb) -> Self {
        Builder {
            doc,
            styles,
            fonts: fonts.outlines(),
            items: Vec::new(),
            layers: Vec::new(),
            boxes: Vec::new(),
            points: 0,
            elements: 0,
            ids: None,
            tree: None,
            active: Vec::new(),
            geoms: HashMap::new(),
        }
    }

    fn by_id(&mut self, id: &str) -> Option<NodeId> {
        // an `<svg>` in a shadow tree refers to what is in that tree
        if let Some(tree) = self.tree {
            return self
                .doc
                .descendants(tree)
                .find(|&n| self.doc.element(n).and_then(|e| e.id()) == Some(id));
        }
        self.ensure_ids();
        let found = self.lookup(id);
        if found.is_none() && self.ids.as_ref().is_some_and(|m| m.contains_key(id)) {
            // a stale map: build it again
            self.ids = Some(id_map(self.doc, true));
            return self.lookup(id);
        }
        found
    }

    fn ensure_ids(&mut self) {
        if self.ids.is_none() {
            self.ids = Some(id_map(self.doc, false));
        }
    }

    fn lookup(&self, id: &str) -> Option<NodeId> {
        let n = *self.ids.as_ref()?.get(id)?;
        // the map is cached per document version: check it still holds
        (self.doc.nodes.get(n.index()).is_some()
            && self.doc.element(n).and_then(|e| e.id()) == Some(id))
        .then_some(n)
    }

    /// The style `el` is drawn with, as a child of `ctx.parent`.
    fn style_of(&self, el: NodeId, ctx: &Ctx) -> Option<Arc<ComputedStyle>> {
        let own = self.styles.get_svg(el)?;
        if !ctx.in_use {
            return Some(own.clone());
        }
        let was = self.doc.parent(el).and_then(|p| self.styles.get_svg(p));
        match was {
            Some(was) if Arc::ptr_eq(was, &ctx.parent) => Some(own.clone()),
            Some(was) => Some(Arc::new(reinherit(own, was, &ctx.parent))),
            None => Some(own.clone()),
        }
    }

    /// Draw the children of the resource element `el` (a `pattern`, `mask`
    /// or `marker`) as content: with `ctm` as their parent's user space,
    /// `opacity`, the viewport `vp` for percentages, inheriting from `el`'s
    /// own style, recording no boxes. The union of their bounds in that
    /// space. `el` is marked active while it draws: a reference back to it
    /// from inside draws nothing.
    // used by patterns, masks and markers (docs/svg2-plan.md)
    #[allow(dead_code)]
    pub(crate) fn draw_content(
        &mut self,
        el: NodeId,
        ctm: Tf,
        opacity: f64,
        vp: (f64, f64),
        depth: usize,
    ) -> Option<Bounds> {
        if self.active.contains(&el) || depth >= MAX_DEPTH || !ctm.is_finite() {
            return None;
        }
        let parent = self.styles.get_svg(el)?.clone();
        let ctx = Ctx {
            ctm,
            opacity,
            vp,
            depth,
            parent,
            in_use: true,
        };
        self.active.push(el);
        let b = self.children(el, &ctx);
        self.active.pop();
        b
    }

    /// [`Self::draw_content`] into a scene of its own (a pattern tile, a
    /// mask) of `width` by `height`, instead of the scene being built.
    // used by patterns, masks and markers (docs/svg2-plan.md)
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sub_scene(
        &mut self,
        el: NodeId,
        ctm: Tf,
        opacity: f64,
        vp: (f64, f64),
        depth: usize,
        width: f32,
        height: f32,
    ) -> SvgScene {
        let items = std::mem::take(&mut self.items);
        let layers = std::mem::take(&mut self.layers);
        self.draw_content(el, ctm, opacity, vp, depth);
        let sub_items = std::mem::replace(&mut self.items, items);
        let sub_layers = std::mem::replace(&mut self.layers, layers);
        SvgScene {
            width,
            height,
            clip: false,
            items: sub_items,
            layers: sort_layers(sub_layers),
        }
    }

    /// Draw the children of `el`; the union of their bounds (in `el`'s
    /// space).
    fn children(&mut self, el: NodeId, ctx: &Ctx) -> Option<Bounds> {
        let mut bounds = None;
        if ctx.depth >= MAX_DEPTH {
            return None;
        }
        let kids: Vec<NodeId> = self.doc.element_children(el).collect();
        for c in kids {
            if self.elements >= MAX_ELEMENTS {
                break;
            }
            let cctx = Ctx {
                depth: ctx.depth + 1,
                ..ctx.clone()
            };
            if let Some(b) = self.element(c, &cctx, None) {
                bounds = union(bounds, b);
            }
        }
        bounds
    }

    /// Draw one element; its bounds in the parent's space. `extra` is a
    /// transform applied after the element's own (a `use`'s `x`/`y`) and,
    /// for a `symbol` or `svg` drawn by a `use`, the viewport size.
    fn element(
        &mut self,
        el: NodeId,
        ctx: &Ctx,
        via_use: Option<(Tf, Option<(f64, f64)>)>,
    ) -> Option<Bounds> {
        let e = self.doc.element(el)?;
        if e.ns != Namespace::Svg {
            return None;
        }
        let style = self.style_of(el, ctx)?;
        if style.display == cs_css::style::Display::None {
            return None;
        }
        let tag = e.name.as_str();
        // never drawn where they are; `symbol` only through a `use`
        if matches!(
            tag,
            "defs"
                | "clipPath"
                | "clippath"
                | "linearGradient"
                | "lineargradient"
                | "radialGradient"
                | "radialgradient"
                | "mask"
                | "marker"
                | "pattern"
                | "filter"
                | "style"
                | "script"
                | "title"
                | "desc"
                | "metadata"
        ) || (tag == "symbol" && via_use.is_none())
        {
            return None;
        }
        self.elements += 1;
        let attr = |n: &str| e.attr(n);
        let font = style.font_size as f64;
        let vp = ctx.vp;
        let len = |n: &str, r: f64| attr(n).and_then(|v| length(v, r, font));
        let own = attr("transform")
            .and_then(parse_transform)
            .unwrap_or(Tf::ID);
        // group opacity and masks (see [`group`])
        let plan = self.layer_begin(el, tag, &style, ctx);
        let opacity = plan.opacity;
        let (use_tf, use_size) = via_use.unwrap_or((Tf::ID, None));

        // geometry of a shape, or the content space of a group
        let mut geom: Option<Arc<Geometry>> = None;
        let mut extra = Tf::ID;
        let mut inner_vp = vp;
        let mut referenced: Option<NodeId> = None;
        let mut is_text = false;
        let mut is_image = false;
        let group = match tag {
            "g" | "a" | "switch" => true,
            "svg" | "symbol" => {
                let (x, y) = (len("x", vp.0).unwrap_or(0.0), len("y", vp.1).unwrap_or(0.0));
                let (mut w, mut h) = (
                    len("width", vp.0).unwrap_or(vp.0),
                    len("height", vp.1).unwrap_or(vp.1),
                );
                if let Some((uw, uh)) = use_size {
                    (w, h) = (uw, uh);
                }
                if !(w > 0.0 && h > 0.0) {
                    return None;
                }
                extra = Tf::translate(x, y);
                inner_vp = (w, h);
                if let Some(v) = view_box(self.doc, el) {
                    let par = attr_ci(self.doc, el, "preserveAspectRatio").unwrap_or("");
                    extra = extra.then_after(viewbox_transform(v, par, w, h));
                    inner_vp = (v.2, v.3);
                }
                true
            }
            "use" => {
                let target = href(e).and_then(|id| self.by_id(id))?;
                if self.active.contains(&target)
                    || self.active.contains(&el)
                    || self.doc.is_ancestor(target, el)
                {
                    return None;
                }
                referenced = Some(target);
                true
            }
            "text" => {
                is_text = true;
                false
            }
            "image" => {
                is_image = true;
                false
            }
            _ => {
                geom = Some(self.shape_cached(el, &style, vp, ctx.ctm.max_scale())?);
                false
            }
        };

        let to_parent = use_tf.then_after(own).then_after(extra);
        let ctm = ctx.ctm.then_after(to_parent);
        if !ctm.is_finite() {
            return None;
        }
        let first_item = self.items.len();
        let local = if let Some(target) = referenced {
            let (x, y) = (len("x", vp.0).unwrap_or(0.0), len("y", vp.1).unwrap_or(0.0));
            let tag_t = self.doc.tag(target).unwrap_or("");
            let size = matches!(tag_t, "symbol" | "svg").then(|| {
                let w = len("width", vp.0).filter(|v| *v > 0.0);
                let h = len("height", vp.1).filter(|v| *v > 0.0);
                // a symbol fills the use's viewport, 100% by default
                let tw = self
                    .doc
                    .attr(target, "width")
                    .and_then(|v| length(v, vp.0, font));
                let th = self
                    .doc
                    .attr(target, "height")
                    .and_then(|v| length(v, vp.1, font));
                (w.or(tw).unwrap_or(vp.0), h.or(th).unwrap_or(vp.1))
            });
            self.active.push(el);
            let cctx = Ctx {
                ctm,
                opacity,
                vp,
                depth: ctx.depth + 1,
                parent: style.clone(),
                in_use: true,
            };
            let b = if ctx.depth + 1 < MAX_DEPTH {
                self.element(target, &cctx, Some((Tf::translate(x, y), size)))
            } else {
                None
            };
            self.active.pop();
            b
        } else if group {
            let cctx = Ctx {
                ctm,
                opacity,
                vp: inner_vp,
                depth: ctx.depth,
                parent: style.clone(),
                in_use: ctx.in_use,
            };
            self.children(el, &cctx)
        } else if is_text {
            let runs = if self.points < MAX_SCENE_POINTS {
                text::layout(
                    self.doc,
                    self.styles,
                    self.fonts,
                    el,
                    &style,
                    vp,
                    ctm.max_scale(),
                    MAX_SCENE_POINTS - self.points,
                )
            } else {
                Vec::new()
            };
            let mut b = None;
            for r in &runs {
                for s in &r.subs {
                    for &(x, y) in &s.pts {
                        b = union(b, (x, y, x, y));
                    }
                }
                for p in &r.pictures {
                    b = union(b, p.1);
                }
            }
            if b.is_some() {
                for r in &runs {
                    self.paint(&r.style, &r.subs, b, ctm, opacity, vp);
                    self.pictures(r, ctm, opacity);
                }
            }
            b
        } else if is_image {
            self.image(el, &style, ctm, opacity, vp)
        } else {
            let g = geom.unwrap_or_default();
            let (subs, b) = (&g.0, g.1);
            if b.is_some() {
                self.paint(&style, subs, b, ctm, opacity, vp);
                // markers go over the fill and stroke (see [`marker`])
                self.markers(el, tag, &style, ctm, opacity, vp, ctx.depth);
            }
            b
        };
        // clip-path applies to everything the element drew
        if let Some(id) = style.clip_path.clone() {
            if self.items.len() > first_item {
                match self.clip(&id, ctm, local, ctx.depth) {
                    Some(clips) => {
                        for it in &mut self.items[first_item..] {
                            if it.clips.len() + clips.len() <= MAX_CLIPS {
                                it.clips.extend(clips.iter().cloned());
                            }
                        }
                    }
                    // a clip path with nothing in it (or an empty bounding
                    // box with objectBoundingBox units) hides the element
                    None => self.items.truncate(first_item),
                }
            }
        }
        // opacity and mask composite everything drawn, clipped
        self.layer_end(plan, first_item, ctm, local, ctx.depth);
        let local = local?;
        // the page box, and the box in the parent's space
        let page = ctm.bounds_of(local);
        let up = to_parent.bounds_of(local);
        if ![page.0, page.1, page.2, page.3]
            .iter()
            .all(|v| v.is_finite())
        {
            return None;
        }
        if !ctx.in_use {
            let (x0, y0) = (clamp_f32(page.0), clamp_f32(page.1));
            let (x1, y1) = (clamp_f32(page.2), clamp_f32(page.3));
            self.boxes.push(SvgBox {
                node: el,
                style,
                rect: Rect::new(x0, y0, x1 - x0, y1 - y0),
            });
        }
        Some(up)
    }

    /// [`Self::shape`] of the element `el`, with its bounding box filled
    /// in, computed once per build (while the point budget lasts).
    fn shape_cached(
        &mut self,
        el: NodeId,
        style: &ComputedStyle,
        vp: (f64, f64),
        scale: f64,
    ) -> Option<Arc<Geometry>> {
        if let Some(g) = self.geoms.get(&el) {
            return g.clone();
        }
        let e = self.doc.element(el)?;
        // past the point budget nothing more is drawn: skip the parsing
        let g = if self.points >= MAX_SCENE_POINTS {
            None
        } else {
            self.shape(&e.name, e, style, vp, scale)
                .map(|(subs, exact)| {
                    let mut b = exact;
                    if b.is_none() {
                        for s in &subs {
                            for &(x, y) in &s.pts {
                                b = union(b, (x, y, x, y));
                            }
                        }
                    }
                    Arc::new((subs, b))
                })
        };
        self.geoms.insert(el, g.clone());
        g
    }

    /// The subpaths of a basic shape or path element in its user space
    /// (`None`: not a shape, or nothing to draw).
    fn shape(
        &self,
        tag: &str,
        e: &ElementData,
        style: &ComputedStyle,
        vp: (f64, f64),
        scale: f64,
    ) -> Option<Geometry> {
        let attr = |n: &str| e.attr(n);
        let font = style.font_size as f64;
        let len = |n: &str, r: f64| attr(n).and_then(|v| length(v, r, font));
        Some(match tag {
            "rect" => {
                let (x, y) = (len("x", vp.0).unwrap_or(0.0), len("y", vp.1).unwrap_or(0.0));
                let w = len("width", vp.0).unwrap_or(0.0);
                let h = len("height", vp.1).unwrap_or(0.0);
                if !(w > 0.0 && h > 0.0) {
                    return None;
                }
                let rx = len("rx", vp.0).filter(|v| *v >= 0.0);
                let ry = len("ry", vp.1).filter(|v| *v >= 0.0);
                let (rx, ry) = match (rx, ry) {
                    (None, None) => (0.0, 0.0),
                    (Some(a), None) => (a, a),
                    (None, Some(b)) => (b, b),
                    (Some(a), Some(b)) => (a, b),
                };
                let (rx, ry) = (rx.min(w / 2.0), ry.min(h / 2.0));
                let segs = if rx > 0.0 && ry > 0.0 {
                    let arc = |x, y| Seg::Arc {
                        rx,
                        ry,
                        rot: 0.0,
                        large: false,
                        sweep: true,
                        x,
                        y,
                    };
                    vec![
                        Seg::Move(x + rx, y),
                        Seg::Line(x + w - rx, y),
                        arc(x + w, y + ry),
                        Seg::Line(x + w, y + h - ry),
                        arc(x + w - rx, y + h),
                        Seg::Line(x + rx, y + h),
                        arc(x, y + h - ry),
                        Seg::Line(x, y + ry),
                        arc(x + rx, y),
                        Seg::Close,
                    ]
                } else {
                    vec![
                        Seg::Move(x, y),
                        Seg::Line(x + w, y),
                        Seg::Line(x + w, y + h),
                        Seg::Line(x, y + h),
                        Seg::Close,
                    ]
                };
                (
                    path::flatten(&segs, scale, MAX_SHAPE_POINTS),
                    Some((x, y, x + w, y + h)),
                )
            }
            "circle" | "ellipse" => {
                let diag = ((vp.0 * vp.0 + vp.1 * vp.1) / 2.0).sqrt();
                let (cx, cy) = (
                    len("cx", vp.0).unwrap_or(0.0),
                    len("cy", vp.1).unwrap_or(0.0),
                );
                let (rx, ry) = if tag == "circle" {
                    let r = len("r", diag).unwrap_or(0.0);
                    (r, r)
                } else {
                    let rx = len("rx", vp.0).filter(|v| *v >= 0.0);
                    let ry = len("ry", vp.1).filter(|v| *v >= 0.0);
                    match (rx, ry) {
                        (Some(a), Some(b)) => (a, b),
                        (Some(a), None) => (a, a),
                        (None, Some(b)) => (b, b),
                        (None, None) => (0.0, 0.0),
                    }
                };
                if !(rx > 0.0 && ry > 0.0) {
                    return None;
                }
                let arc = |x, y| Seg::Arc {
                    rx,
                    ry,
                    rot: 0.0,
                    large: false,
                    sweep: true,
                    x,
                    y,
                };
                let segs = [
                    Seg::Move(cx + rx, cy),
                    arc(cx, cy + ry),
                    arc(cx - rx, cy),
                    arc(cx, cy - ry),
                    arc(cx + rx, cy),
                    Seg::Close,
                ];
                (
                    path::flatten(&segs, scale, MAX_SHAPE_POINTS),
                    Some((cx - rx, cy - ry, cx + rx, cy + ry)),
                )
            }
            "line" => {
                let p = |n: &str, r| len(n, r).unwrap_or(0.0);
                let segs = [
                    Seg::Move(p("x1", vp.0), p("y1", vp.1)),
                    Seg::Line(p("x2", vp.0), p("y2", vp.1)),
                ];
                (path::flatten(&segs, 1.0, 4), None)
            }
            "polyline" | "polygon" => {
                let n = path::number_list(attr("points").unwrap_or(""), 2 * MAX_SHAPE_POINTS);
                let pts: Vec<(f64, f64)> = n.chunks_exact(2).map(|c| (c[0], c[1])).collect();
                let mut subs = Vec::new();
                if pts.len() >= 2 {
                    subs.push(Subpath {
                        pts,
                        closed: tag == "polygon",
                    });
                }
                (subs, None)
            }
            "path" => {
                let segs = path::parse(attr("d").unwrap_or(""));
                (path::flatten(&segs, scale, MAX_SHAPE_POINTS), None)
            }
            // image, foreignObject, unknown elements: not drawn
            _ => return None,
        })
    }

    /// Resolve the paint `p` of an element whose fill bounding box is
    /// `bbox` (user space); `None` paints nothing.
    fn resolve_paint(
        &mut self,
        p: &SvgPaint,
        style: &ComputedStyle,
        alpha: f64,
        bbox: Option<Bounds>,
        ctm: Tf,
        vp: (f64, f64),
    ) -> Option<SvgFill> {
        let solid = |c: Color| {
            let a = (c.a as f64 * alpha).clamp(0.0, 255.0).round() as u8;
            (a > 0).then_some(SvgFill::Solid(Color { a, ..c }))
        };
        match p {
            SvgPaint::None => None,
            SvgPaint::Current => solid(style.color),
            SvgPaint::Color(c) => solid(*c),
            SvgPaint::Url(u) => {
                let target = self.by_id(&u.id);
                let this = &*self;
                let resolved = target.and_then(|t| {
                    server::gradient(this.doc, this.styles, t, bbox, ctm, alpha, vp, &|i| {
                        this.lookup(i)
                    })
                });
                // a pattern (see [`pattern`])
                let pattern = match (&resolved, target) {
                    (None, Some(t)) => self.pattern_paint(t, bbox, ctm, alpha),
                    _ => None,
                };
                match resolved {
                    Some(server::Resolved::Gradient(g)) => Some(SvgFill::Gradient(Arc::new(g))),
                    Some(server::Resolved::Solid(c)) => solid(c),
                    Some(server::Resolved::Nothing) => None,
                    None if pattern.is_some() => pattern.flatten(),
                    // not a paint server: the fallback
                    None => match &u.fallback {
                        SvgPaint::Url(_) => None,
                        f => self.resolve_paint(&f.clone(), style, alpha, bbox, ctm, vp),
                    },
                }
            }
        }
    }

    /// Add the fill and stroke of a shape's subpaths.
    fn paint(
        &mut self,
        style: &ComputedStyle,
        subs: &[Subpath],
        bbox: Option<Bounds>,
        ctm: Tf,
        opacity: f64,
        vp: (f64, f64),
    ) {
        if !style.visible || self.points >= MAX_SCENE_POINTS {
            return;
        }
        let fill_a = style.fill_opacity as f64 * opacity;
        if let Some(paint) = self.resolve_paint(&style.fill, style, fill_a, bbox, ctm, vp) {
            let polys: Vec<&[(f64, f64)]> = subs
                .iter()
                .filter(|s| s.pts.len() >= 3)
                .map(|s| s.pts.as_slice())
                .collect();
            self.push(&polys, ctm, style.fill_evenodd, paint);
        }
        if style.stroke_width > 0.0 {
            let stroke_a = style.stroke_opacity as f64 * opacity;
            if let Some(paint) = self.resolve_paint(&style.stroke, style, stroke_a, bbox, ctm, vp) {
                let pen = Pen {
                    width: style.stroke_width as f64,
                    join: style.stroke_linejoin,
                    cap: style.stroke_linecap,
                    miter_limit: style.stroke_miterlimit as f64,
                    scale: ctm.max_scale(),
                };
                let budget = MAX_SCENE_POINTS.saturating_sub(self.points);
                let dashed;
                let subs = match &style.stroke_dasharray {
                    Some(d) => {
                        let pat: Vec<f64> = d.iter().map(|v| *v as f64).collect();
                        dashed =
                            stroke::dash(subs, &pat, style.stroke_dashoffset as f64, budget / 4);
                        &dashed[..]
                    }
                    None => subs,
                };
                let polys: Vec<Poly> = stroke::stroke(subs, &pen, budget / 4);
                let refs: Vec<&[(f64, f64)]> = polys.iter().map(|p| p.as_slice()).collect();
                self.push(&refs, ctm, false, paint);
            }
        }
    }

    /// The polygons of `polys` taken through `ctm` to the content box (a
    /// polygon with a point that is not a number is dropped).
    fn device(polys: &[&[(f64, f64)]], ctm: Tf) -> Vec<Vec<(f32, f32)>> {
        polys
            .iter()
            .filter_map(|p| {
                p.iter()
                    .map(|&(x, y)| {
                        let (x, y) = ctm.apply(x, y);
                        (x.is_finite() && y.is_finite()).then(|| (clamp_f32(x), clamp_f32(y)))
                    })
                    .collect()
            })
            .collect()
    }

    fn push(&mut self, polys: &[&[(f64, f64)]], ctm: Tf, evenodd: bool, paint: SvgFill) {
        let n: usize = polys.iter().map(|p| p.len()).sum();
        if n == 0 {
            return;
        }
        if self.points + n > MAX_SCENE_POINTS {
            // over budget: nothing more is drawn (and no more work done)
            self.points = MAX_SCENE_POINTS;
            return;
        }
        cs_mem::check_grow(n.saturating_mul(std::mem::size_of::<(f32, f32)>()));
        self.points += n;
        let polys = Self::device(polys, ctm);
        if polys.is_empty() {
            return;
        }
        self.items.push(SvgItem {
            polys,
            evenodd,
            paint,
            clips: Vec::new(),
        });
    }

    /// The clip paths `clip-path: url(#id)` stands for, for an element
    /// drawn with `ctm` whose bounding box is `bbox`: the clip path's own
    /// geometry, then those of the clip paths it is clipped by. `None`
    /// clips everything away; a reference to something that isn't a clip
    /// path is `Some(empty)` (no clipping), as in browsers.
    fn clip(
        &mut self,
        id: &str,
        ctm: Tf,
        bbox: Option<Bounds>,
        depth: usize,
    ) -> Option<Vec<Arc<SvgClip>>> {
        let Some(cp) = self.by_id(id) else {
            return Some(Vec::new());
        };
        let Some(ce) = self.doc.element(cp) else {
            return Some(Vec::new());
        };
        if ce.ns != Namespace::Svg || !ce.name.eq_ignore_ascii_case("clipPath") {
            return Some(Vec::new());
        }
        if self.active.contains(&cp) || depth >= MAX_DEPTH {
            return None;
        }
        let units_bbox = attr_ci(self.doc, cp, "clipPathUnits") == Some("objectBoundingBox");
        let mut tf = ctm;
        if units_bbox {
            let (x0, y0, x1, y1) = bbox?;
            if !(x1 > x0 && y1 > y0) {
                return None;
            }
            tf = tf.then_after(Tf {
                a: x1 - x0,
                b: 0.0,
                c: 0.0,
                d: y1 - y0,
                e: x0,
                f: y0,
            });
        }
        if let Some(t) = ce.attr("transform").and_then(parse_transform) {
            tf = tf.then_after(t);
        }
        if !tf.is_finite() {
            return None;
        }
        let cp_style = self.styles.get_svg(cp).cloned();
        self.active.push(cp);
        let mut clip = SvgClip::default();
        let kids: Vec<NodeId> = self.doc.element_children(cp).collect();
        for k in kids {
            if self.elements >= MAX_ELEMENTS {
                break;
            }
            self.elements += 1;
            // a use child draws the element it references
            let (node, ktf) = match self.doc.element(k) {
                Some(ke) if ke.name == "use" => {
                    let t = href(ke).and_then(|i| self.by_id(i));
                    let font = 16.0;
                    let x = ke
                        .attr("x")
                        .and_then(|v| length(v, 0.0, font))
                        .unwrap_or(0.0);
                    let y = ke
                        .attr("y")
                        .and_then(|v| length(v, 0.0, font))
                        .unwrap_or(0.0);
                    match t {
                        Some(t) => (t, Tf::translate(x, y)),
                        None => continue,
                    }
                }
                _ => (k, Tf::ID),
            };
            let Some(ke) = self.doc.element(node) else {
                continue;
            };
            let Some(ks) = self.styles.get_svg(node).cloned() else {
                continue;
            };
            if ks.display == cs_css::style::Display::None || !ks.visible {
                continue;
            }
            let own = ke
                .attr("transform")
                .and_then(parse_transform)
                .unwrap_or(Tf::ID);
            let ktf = tf.then_after(ktf).then_after(own);
            if !ktf.is_finite() {
                continue;
            }
            let vp = (100.0, 100.0);
            let text_subs: Vec<Subpath>;
            let geom;
            let subs: &[Subpath] = if ke.name == "text" {
                if self.points >= MAX_SCENE_POINTS {
                    continue;
                }
                text_subs = text::layout(
                    self.doc,
                    self.styles,
                    self.fonts,
                    node,
                    &ks,
                    vp,
                    ktf.max_scale(),
                    MAX_SCENE_POINTS - self.points,
                )
                .into_iter()
                .flat_map(|r| r.subs)
                .collect();
                &text_subs
            } else {
                match self.shape_cached(node, &ks, vp, ktf.max_scale()) {
                    Some(g) => {
                        geom = g;
                        &geom.0
                    }
                    None => continue,
                }
            };
            let refs: Vec<&[(f64, f64)]> = subs
                .iter()
                .filter(|s| s.pts.len() >= 3)
                .map(|s| s.pts.as_slice())
                .collect();
            let n: usize = refs.iter().map(|p| p.len()).sum();
            if n == 0 {
                continue;
            }
            if self.points + n > MAX_SCENE_POINTS {
                self.points = MAX_SCENE_POINTS;
                continue;
            }
            self.points += n;
            // (clip-path on a child of a clip path is not supported: the
            // child counts whole)
            clip.parts.push((Self::device(&refs, ktf), ks.clip_evenodd));
        }
        let mut out = Vec::new();
        let nested = cp_style.as_ref().and_then(|s| s.clip_path.clone());
        let nested = match nested {
            Some(nid) => self.clip(&nid, ctm, bbox, depth + 1),
            None => Some(Vec::new()),
        };
        self.active.pop();
        if clip.parts.is_empty() {
            return None;
        }
        out.push(Arc::new(clip));
        out.extend(nested?);
        Some(out)
    }
}

/// A length: a number with an optional unit; a percentage is of `pct`.
pub(crate) fn length(s: &str, pct: f64, font: f64) -> Option<f64> {
    let (v, rest) = path::number_prefix(s.trim())?;
    let k = match rest.trim().to_ascii_lowercase().as_str() {
        "" | "px" => 1.0,
        "pt" => 4.0 / 3.0,
        "pc" => 16.0,
        "mm" => 96.0 / 25.4,
        "cm" => 96.0 / 2.54,
        "q" => 96.0 / 101.6,
        "in" => 96.0,
        "em" => font,
        "ex" => font / 2.0,
        "rem" => 16.0,
        "%" => pct / 100.0,
        _ => return None,
    };
    let r = v * k;
    r.is_finite().then_some(r)
}

#[cfg(test)]
mod tests;
