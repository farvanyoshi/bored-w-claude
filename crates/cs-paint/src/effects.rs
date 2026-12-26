//! `filter`, `backdrop-filter`, `mix-blend-mode`, `isolation`, `clip-path`
//! shapes and gradient masks: the subtree is painted into a transparent
//! layer, which is filtered, cut by a coverage mask and composited.
//!
//! Only what can be seen is painted: a layer covers the canvas's clip
//! (widened by how far the filters reach) and no more. A page gets a fixed
//! amount of layer work per paint ([`group_budget`]); past it, elements are
//! painted without their effects.

use cs_css::effects::{BlendMode, ClipShape, Filter as CssFilter, Shape, ShapeRadius};
use cs_css::transform::Mat;
use cs_css::values::Lp;
use cs_gfx::canvas2d::BlendOp;
use cs_gfx::filter::{self, Edge, Filter};
use cs_gfx::layer::{rounded_mask, MAX_LAYER_PIXELS};
use cs_gfx::raster::{self, Mask};
use cs_gfx::{Canvas, FillRule, Layer, RectF};
use cs_layout::svg::path;
use cs_layout::{Fragment, Xf};

use super::*;

/// Layers inside layers.
const MAX_GROUP_DEPTH: u8 = 24;
/// Filter functions applied to one element.
const MAX_FILTERS: usize = 16;

/// Layer pixels one paint of a `pixels`-sized frame may process.
pub(crate) fn group_budget(pixels: usize) -> usize {
    pixels.saturating_mul(24).max(32 << 20)
}

/// The layer that the page of a frame needs, if it blends or its `root` has a
/// filter and there is budget for it. It covers `area` of the canvas.
pub(crate) fn frame_layer(
    root: &Fragment,
    area: cs_api::Rect,
    budget: &mut usize,
    depth: u8,
) -> Option<Layer> {
    if root.style.filter.is_empty() && !any_blend(root) {
        return None;
    }
    let pixels = area.w.max(0) as usize * area.h.max(0) as usize;
    let cost = pixels.saturating_mul(2 + root.style.filter.len().min(MAX_FILTERS));
    if cost > *budget || depth >= MAX_GROUP_DEPTH || cs_mem::would_exceed(pixels * 16) {
        return None;
    }
    *budget -= cost;
    Layer::new(area)
}

/// Does `f` paint as a stacking context of its own because of an effect?
pub(crate) fn has_effects(f: &Fragment) -> bool {
    let s = &f.style;
    s.filter.iter().any(|x| !matches!(x, CssFilter::Url(_)))
        || !s.backdrop_filter.is_empty()
        || !s.mix_blend_mode.is_normal()
        || s.isolate
        || s.shape().is_some()
        || s.mask_image.is_some()
}

/// Does anything in the tree blend with what is under it?
pub(crate) fn any_blend(f: &Fragment) -> bool {
    !f.style.mix_blend_mode.is_normal() || f.children.iter().any(any_blend)
}

fn blend_op(m: BlendMode) -> BlendOp {
    match m.name() {
        "normal" => BlendOp::SourceOver,
        "plus-lighter" => BlendOp::Lighter,
        name => BlendOp::parse(name).unwrap_or_default(),
    }
}

/// Which of an element's effects a group applies. A transformed element is
/// filtered and clipped in its own space (inside the transform's buffer)
/// and blended where it lands.
#[derive(Clone, Copy)]
pub(crate) struct Parts {
    /// `filter`, `clip-path`, `mask-image`.
    pub inner: bool,
    /// `backdrop-filter`, `mix-blend-mode`, `isolation`.
    pub outer: bool,
}

impl Parts {
    pub const ALL: Parts = Parts {
        inner: true,
        outer: true,
    };
    pub const INNER: Parts = Parts {
        inner: true,
        outer: false,
    };
    pub const OUTER: Parts = Parts {
        inner: false,
        outer: true,
    };

    pub fn wanted(self, f: &Fragment) -> bool {
        let s = &f.style;
        (self.inner
            && (s.filter.iter().any(|x| !matches!(x, CssFilter::Url(_)))
                || s.shape().is_some()
                || s.mask_image.is_some()))
            || (self.outer
                && (!s.backdrop_filter.is_empty() || !s.mix_blend_mode.is_normal() || s.isolate))
    }
}

/// A `clip-path` in device pixels.
enum Geometry {
    Round(RectF, [f32; 4], [f32; 4]),
    Poly(Vec<raster::Poly>, FillRule),
}

impl Geometry {
    fn bounds(&self) -> IRect {
        match self {
            Geometry::Round(r, ..) if r.is_empty() => IRect::new(0, 0, 0, 0),
            Geometry::Round(r, ..) => r.round_out(),
            Geometry::Poly(polys, _) => {
                let mut b = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
                for &(x, y) in polys.iter().flatten() {
                    b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
                }
                if b.0 < b.2 && b.1 < b.3 {
                    RectF::new(b.0, b.1, b.2 - b.0, b.3 - b.1).round_out()
                } else {
                    IRect::new(0, 0, 0, 0)
                }
            }
        }
    }

    /// The coverage over `area`.
    fn mask(&self, area: IRect) -> Mask {
        let none = || Mask {
            rect: IRect::new(area.x, area.y, 0, 0),
            cov: Vec::new(),
        };
        match self {
            Geometry::Round(r, rx, ry) => rounded_mask(area, *r, *rx, *ry),
            Geometry::Poly(polys, rule) => {
                raster::coverage(polys, *rule, area).unwrap_or_else(none)
            }
        }
    }
}

fn grow(r: IRect, by: i32) -> IRect {
    IRect::new(r.x - by, r.y - by, r.w + 2 * by, r.h + 2 * by)
}

/// What a walk over a subtree finds out before it is painted into a layer.
struct Survey {
    /// How far past its boxes it may paint (CSS px).
    margin: f32,
    /// Fixed boxes can be anywhere on screen.
    fixed: bool,
}

/// How far past its box `f` itself may paint (CSS px), without its filters.
pub(crate) fn margin(f: &Fragment) -> f32 {
    let s = &f.style;
    // glyphs can overhang their boxes
    let mut m = 4.0 + s.font_size;
    m = m.max(f.paint_offset[0].abs().max(f.paint_offset[1].abs()));
    for b in s.box_shadow.iter().filter(|b| !b.inset) {
        m = m.max(b.x.abs().max(b.y.abs()) + b.blur + b.spread.max(0.0) + 2.0);
    }
    for t in s.text_shadow.iter() {
        m = m.max(t.x.abs().max(t.y.abs()) + t.blur + 2.0);
    }
    if s.outline_style.visible() {
        m = m.max(s.outline_width + s.outline_offset.max(0.0) + 2.0);
    }
    m
}

fn survey(f: &Fragment, out: &mut Survey) {
    let s = &f.style;
    let mut m = margin(f);
    for x in s.filter.iter() {
        match x {
            CssFilter::Blur(b) => m = m.max(3.0 * b),
            CssFilter::DropShadow(d) => m = m.max(d.x.abs().max(d.y.abs()) + 3.0 * d.blur),
            _ => {}
        }
    }
    out.margin = out.margin.max(m.min(2000.0));
    for c in &f.children {
        out.fixed |= c.fixed;
        survey(c, out);
    }
}

impl Painter<'_, '_> {
    /// Paint the stacking context at `f` with whichever of its effects
    /// `parts` names (its transform, if any, already dealt with).
    pub(crate) fn composited(&mut self, f: &Fragment, st: St, clip: Option<IRect>, parts: Parts) {
        let isolate = parts.outer
            && self.blends
            && !std::ptr::eq(f, self.root)
            && f.children.iter().any(any_blend);
        if std::ptr::eq(f, self.root) || !(parts.wanted(f) || isolate) {
            self.context_body(f, st, clip);
        } else if self.text.is_some() {
            self.clipped_text(f, st, clip);
        } else {
            self.with_clip(clip, |p| p.group(f, st, parts, None));
        }
    }

    /// Text mode draws no layers, but what `clip-path` or
    /// `filter: opacity(0)` hides stays hidden.
    fn clipped_text(&mut self, f: &Fragment, st: St, clip: Option<IRect>) {
        if f.style
            .filter
            .iter()
            .any(|x| matches!(x, CssFilter::Opacity(a) if *a <= 0.0))
        {
            return;
        }
        let fixed = st.fixed || f.fixed;
        let shape = f
            .style
            .shape()
            .and_then(|c| self.charged_geometry(f, c, fixed));
        let inner = match shape {
            Some(g) => {
                let b = g.bounds();
                // smaller than a pixel or two: the "visually hidden" idiom
                if b.w < 2 || b.h < 2 {
                    return;
                }
                Some(self.intersect(clip, b))
            }
            None => clip,
        };
        self.context_body(f, st, inner);
    }

    /// Paint `f` into a layer and put the layer on the canvas. `m` is the
    /// box's own transform when the layer is around it (`Parts::OUTER`).
    pub(crate) fn group(&mut self, f: &Fragment, st: St, parts: Parts, m: Option<&Mat>) {
        let vis = self.canvas.whole_clip();
        let unseen = m.is_none() && st.alpha * f.style.opacity <= 0.0;
        if vis.is_empty() || unseen {
            return;
        }
        let s = self.o.scale;
        let fixed = st.fixed || f.fixed;
        let style = &f.style;
        let filters = if parts.inner {
            self.device_filters(f, &style.filter)
        } else {
            Vec::new()
        };
        let reach = filter::reach(&filters);
        let shape = style
            .shape()
            .filter(|_| parts.inner)
            .and_then(|c| self.charged_geometry(f, c, fixed));
        let gradient = style.mask_image.as_ref().filter(|_| parts.inner);
        let border = self.dev(f.box_rect(), fixed);

        // where the subtree can paint
        let mut found = Survey {
            margin: 0.0,
            fixed: false,
        };
        survey(f, &mut found);
        let near = grow(vis, reach);
        let mut region = if found.fixed {
            near
        } else {
            let mut o = f.overflow_rect();
            if let Some(m) = m {
                let (x0, y0, x1, y1) = m.bounds(o.x, o.y, o.w, o.h);
                o = Rect::new(x0, y0, x1 - x0, y1 - y0);
            }
            let pad = (found.margin * s).ceil() as i32;
            grow(self.dev(o, fixed).round_out(), pad + reach).intersect(&near)
        };
        if let Some(g) = &shape {
            region = region.intersect(&grow(g.bounds(), reach));
        }
        if gradient.is_some() {
            region = region.intersect(&grow(border.round_out(), reach));
        }

        let opacity = if m.is_some() {
            1.0
        } else {
            st.alpha * style.opacity
        };
        let inner_st = St {
            fixed: st.fixed,
            alpha: if m.is_some() { st.alpha } else { 1.0 },
        };
        let backdrop = if parts.outer {
            self.device_filters(f, &style.backdrop_filter)
        } else {
            Vec::new()
        };
        let box_radii = self.radii(f);
        let border_box = match m {
            Some(m) => {
                let r = f.box_rect();
                let (x0, y0, x1, y1) = m.bounds(r.x, r.y, r.w, r.h);
                self.dev(Rect::new(x0, y0, x1 - x0, y1 - y0), fixed)
            }
            None => border,
        };
        // a box with no content can still filter what is behind it
        let seen = region.intersects(&self.canvas.clip());
        if !seen && backdrop.is_empty() {
            return;
        }

        let pixels = region.w.max(0) as usize * region.h.max(0) as usize;
        let mut cost = pixels.saturating_mul(2 + filters.len());
        if let Some(Geometry::Poly(polys, _)) = &shape {
            cost = cost.saturating_add(raster::work(polys, region) as usize);
        }
        if pixels as u64 > MAX_LAYER_PIXELS
            || cost > self.budget
            || self.depth >= MAX_GROUP_DEPTH
            || cs_mem::would_exceed(pixels * 16)
        {
            // too much: paint it plain
            match m {
                Some(m) => self.offscreen(f, st, m),
                None => self.stacked(f, self.under(f, st), None),
            }
            return;
        }
        self.budget -= cost;

        if !backdrop.is_empty() {
            self.backdrop(&backdrop, opacity, border_box, box_radii, shape.as_ref());
        }
        let Some(mut layer) = Layer::new(region) else {
            return;
        };
        let off = (
            self.off.0 - region.x as f32 / s,
            self.off.1 - region.y as f32 / s,
        );
        // a filter needs all of the layer, the rest only what is painted now
        let part = match filters.is_empty() {
            true => {
                let c = self.canvas.clip();
                IRect::new(c.x - region.x, c.y - region.y, c.w, c.h)
            }
            false => layer.frame.bounds(),
        };
        let mut trace = self.canvas.traces().then(|| layer.trace());
        let mut p = Painter {
            canvas: match &mut trace {
                Some(t) => Canvas::tracing(&mut layer.frame, t),
                None => Canvas::within(&mut layer.frame, part),
            },
            o: self.o,
            bg_node: self.bg_node,
            canvas_bg: self.canvas_bg,
            metrics: std::mem::take(&mut self.metrics),
            fw: region.w as f32,
            fh: region.h as f32,
            off,
            outlines: Vec::new(),
            text: None,
            root: self.root,
            blends: self.blends,
            budget: self.budget,
            depth: self.depth + 1,
        };
        match m {
            Some(m) => p.offscreen(f, inner_st, m),
            None => p.stacked(f, inner_st, None),
        }
        self.metrics = std::mem::take(&mut p.metrics);
        self.budget = p.budget;
        drop(p);

        if trace.is_none() {
            filter::apply(&mut layer.frame, &filters, Edge::Transparent);
        }
        let mut mask = shape.map(|g| g.mask(layer.rect));
        if let Some(image) = gradient {
            let alpha = match &**image {
                BgImage::Url(url) => self.image_mask(f, url, st, border, box_radii, layer.rect),
                _ => self.gradient_mask(image, border, box_radii, layer.rect),
            };
            mask = Some(match mask {
                Some(m) => m.intersect(&alpha),
                None => alpha,
            });
        }
        let op = if parts.outer {
            blend_op(style.mix_blend_mode)
        } else {
            BlendOp::SourceOver
        };
        if let Some(t) = trace {
            let key = |k: &mut Key| {
                k.n(op as u64).f(&[opacity]);
                k.bytes(format!("{filters:?}").as_bytes());
                if let Some(m) = &mask {
                    for v in [m.rect.x, m.rect.y, m.rect.w] {
                        k.n(v as u64);
                    }
                    k.bytes(&m.cov);
                }
            };
            let mixed = !filters.is_empty();
            return self.canvas.note_layer(layer.rect, &t, mixed, key);
        }
        self.canvas
            .composite_blend(&layer, opacity, mask.as_ref(), op);
    }

    /// `st` with `f`'s own opacity taken in.
    fn under(&self, f: &Fragment, st: St) -> St {
        St {
            fixed: st.fixed,
            alpha: st.alpha * f.style.opacity,
        }
    }

    /// Filter what is on the canvas behind the border box.
    fn backdrop(
        &mut self,
        filters: &[Filter],
        opacity: f32,
        border: RectF,
        (rx, ry): ([f32; 4], [f32; 4]),
        shape: Option<&Geometry>,
    ) {
        let whole = border.round_out().intersect(&self.canvas.whole_clip());
        let cost = whole.w.max(0) as usize * whole.h.max(0) as usize * filters.len();
        if cost > self.budget {
            return;
        }
        self.budget -= cost;
        let area = whole.intersect(&self.canvas.clip());
        if area.is_empty() {
            return;
        }
        if self.canvas.traces() {
            self.canvas.note_backdrop(area, |k| {
                k.bytes(format!("{filters:?}").as_bytes()).f(&[opacity]);
                k.rect(&border).f(&rx).f(&ry);
                match shape {
                    Some(Geometry::Round(r, rx, ry)) => {
                        k.n(1).rect(r).f(rx).f(ry);
                    }
                    Some(Geometry::Poly(polys, rule)) => {
                        k.n(2 + *rule as u64).polys(polys);
                    }
                    None => {}
                }
            });
            return;
        }
        let Some(mut snap) = self.canvas.snapshot(area) else {
            return;
        };
        filter::apply(&mut snap.frame, filters, Edge::Mirror);
        let mut cover = rounded_mask(snap.rect, border, rx, ry);
        if let Some(g) = shape {
            cover = cover.intersect(&g.mask(snap.rect));
        }
        self.canvas.replace_with(&snap, opacity, &cover);
    }

    /// The alpha of an image `mask-image`, tiled over the border box. An
    /// image that has not arrived (or never does) hides the element.
    fn image_mask(
        &mut self,
        f: &Fragment,
        url: &str,
        st: St,
        border: RectF,
        (rx, ry): ([f32; 4], [f32; 4]),
        area: IRect,
    ) -> Mask {
        let area = area.intersect(&border.round_out());
        let empty = Mask {
            rect: IRect::new(area.x, area.y, 0, 0),
            cov: Vec::new(),
        };
        let Some(img) = (self.o.backgrounds)(url) else {
            return empty;
        };
        let Some(mut l) = Layer::new(area) else {
            return empty;
        };
        let geometry = f.style.mask_geometry.as_deref().cloned();
        let geometry = geometry.unwrap_or_default();
        let tiling = Tiling {
            origin: BgBox::Border,
            clip: BgBox::Border,
            position: &geometry.position,
            size: &geometry.size,
            repeat: geometry.repeat,
        };
        let s = self.o.scale;
        let off = (
            self.off.0 - area.x as f32 / s,
            self.off.1 - area.y as f32 / s,
        );
        let mut p = Painter {
            canvas: l.canvas(),
            o: self.o,
            bg_node: self.bg_node,
            canvas_bg: self.canvas_bg,
            metrics: std::mem::take(&mut self.metrics),
            fw: area.w as f32,
            fh: area.h as f32,
            off,
            outlines: Vec::new(),
            text: None,
            root: self.root,
            blends: self.blends,
            budget: self.budget,
            depth: self.depth + 1,
        };
        let r = RectF::new(
            border.x - area.x as f32,
            border.y - area.y as f32,
            border.w,
            border.h,
        );
        let st = St {
            fixed: st.fixed,
            alpha: 1.0,
        };
        p.tile_image(f, &img, st, (r, rx, ry), &tiling);
        self.metrics = std::mem::take(&mut p.metrics);
        drop(p);
        l.to_mask(|p| p[3])
    }

    /// The alpha of a gradient `mask-image` laid over the border box.
    fn gradient_mask(
        &self,
        image: &BgImage,
        border: RectF,
        (rx, ry): ([f32; 4], [f32; 4]),
        area: IRect,
    ) -> Mask {
        let area = area.intersect(&border.round_out());
        let Some(mut l) = Layer::new(area) else {
            return Mask {
                rect: IRect::new(area.x, area.y, 0, 0),
                cov: Vec::new(),
            };
        };
        let r = RectF::new(
            border.x - area.x as f32,
            border.y - area.y as f32,
            border.w,
            border.h,
        );
        gradient(&mut l.canvas(), image, r, (r, rx, ry), 1.0, self.o.scale);
        l.to_mask(|p| p[3])
    }

    fn device_filters(&self, f: &Fragment, list: &[CssFilter]) -> Vec<Filter> {
        let s = self.o.scale;
        list.iter()
            .filter_map(|x| {
                Some(match x {
                    CssFilter::Blur(v) => Filter::Blur(v * s),
                    CssFilter::Brightness(v) => Filter::Brightness(*v),
                    CssFilter::Contrast(v) => Filter::Contrast(*v),
                    CssFilter::Grayscale(v) => Filter::Grayscale(*v),
                    CssFilter::HueRotate(v) => Filter::HueRotate(*v),
                    CssFilter::Invert(v) => Filter::Invert(*v),
                    CssFilter::Opacity(v) => Filter::Opacity(*v),
                    CssFilter::Saturate(v) => Filter::Saturate(*v),
                    CssFilter::Sepia(v) => Filter::Sepia(*v),
                    CssFilter::DropShadow(d) => Filter::DropShadow {
                        dx: (d.x * s).round().clamp(-4096.0, 4096.0) as i32,
                        dy: (d.y * s).round().clamp(-4096.0, 4096.0) as i32,
                        // unlike box-shadow, the length is the deviation
                        sigma: d.blur * s,
                        color: col(f.style.resolve(d.color), 1.0),
                    },
                    CssFilter::Url(_) => return None,
                })
            })
            .take(MAX_FILTERS)
            .collect()
    }

    /// [`Painter::geometry`], counting its points against the budget: a
    /// long `path()` on many elements must not be flattened for all of them.
    fn charged_geometry(&mut self, f: &Fragment, c: &ClipShape, fixed: bool) -> Option<Geometry> {
        if self.budget == 0 {
            return None;
        }
        let g = self.geometry(f, c, fixed);
        if let Geometry::Poly(polys, _) = &g {
            let points: usize = polys.iter().map(Vec::len).sum();
            self.budget = self.budget.saturating_sub(points * 16);
        }
        Some(g)
    }

    /// The `clip-path` shape of `f` in device pixels.
    fn geometry(&self, f: &Fragment, clip: &ClipShape, fixed: bool) -> Geometry {
        let s = self.o.scale;
        let border = self.dev(f.box_rect(), fixed);
        let (rx, ry) = self.radii(f);
        let inset = |b: BgBox| -> [f32; 4] {
            std::array::from_fn(|i| match b {
                BgBox::Border => 0.0,
                BgBox::Padding => f.border[i] * s,
                BgBox::Content => (f.border[i] + f.padding[i]) * s,
            })
        };
        let by = inset(clip.reference);
        let r = border.inset(by[0], by[1], by[2], by[3]);
        let (rx, ry) = shrink_radii(rx, ry, by);
        // the reference box in CSS px: what percentages are of
        let (w, h) = (r.w / s, r.h / s);
        let at = |p: &(Lp, Lp)| (r.x + p.0.resolve(w) * s, r.y + p.1.resolve(h) * s);
        let Some(shape) = &clip.shape else {
            return Geometry::Round(r, rx, ry);
        };
        match shape {
            Shape::Inset {
                inset,
                radius,
                radius_y,
            } => {
                let [t, rt, b, l] = [
                    inset[0].resolve(h),
                    inset[1].resolve(w),
                    inset[2].resolve(h),
                    inset[3].resolve(w),
                ]
                .map(|v| v * s);
                let cut = r.inset(t, rt, b, l);
                let mut x: [f32; 4] = std::array::from_fn(|i| radius[i].resolve(w).max(0.0) * s);
                let mut y: [f32; 4] = std::array::from_fn(|i| radius_y[i].resolve(h).max(0.0) * s);
                // overlapping corners shrink together
                let fit = |len: f32, sum: f32| if sum > len { len / sum } else { 1.0 };
                let k = fit(cut.w, x[0] + x[1])
                    .min(fit(cut.w, x[3] + x[2]))
                    .min(fit(cut.h, y[0] + y[3]))
                    .min(fit(cut.h, y[1] + y[2]));
                x = x.map(|v| v * k);
                y = y.map(|v| v * k);
                Geometry::Round(cut, x, y)
            }
            Shape::Circle { r: radius, at: c } => {
                let (cx, cy) = at(c);
                let sides = [cx - r.x, r.right() - cx, cy - r.y, r.bottom() - cy].map(f32::abs);
                let radius = match radius {
                    ShapeRadius::ClosestSide => sides.into_iter().fold(f32::MAX, f32::min),
                    ShapeRadius::FarthestSide => sides.into_iter().fold(0.0, f32::max),
                    ShapeRadius::Lp(l) => l.resolve((w * w + h * h).sqrt() / 2f32.sqrt()) * s,
                };
                oval(cx, cy, radius, radius)
            }
            Shape::Ellipse { rx, ry, at: c } => {
                let (cx, cy) = at(c);
                let axis = |v: &ShapeRadius, a: f32, b: f32, basis: f32| match v {
                    ShapeRadius::ClosestSide => a.abs().min(b.abs()),
                    ShapeRadius::FarthestSide => a.abs().max(b.abs()),
                    ShapeRadius::Lp(l) => l.resolve(basis) * s,
                };
                oval(
                    cx,
                    cy,
                    axis(rx, cx - r.x, r.right() - cx, w),
                    axis(ry, cy - r.y, r.bottom() - cy, h),
                )
            }
            Shape::Polygon { evenodd, points } => {
                Geometry::Poly(vec![points.iter().map(at).collect()], rule(*evenodd))
            }
            Shape::Path { evenodd, d } => {
                let polys = path::flatten(&path::parse(d), s as f64, 100_000)
                    .into_iter()
                    .map(|sub| {
                        sub.pts
                            .iter()
                            .map(|&(x, y)| (r.x + x as f32 * s, r.y + y as f32 * s))
                            .collect()
                    })
                    .collect();
                Geometry::Poly(polys, rule(*evenodd))
            }
        }
    }

    /// `background-blend-mode`: the background image goes into a layer and
    /// is blended with the colour under it.
    pub(crate) fn blended_background(
        &mut self,
        area: RectF,
        mode: BlendMode,
        draw: impl FnOnce(&mut Painter, (f32, f32)),
    ) {
        let r = area.round_out().intersect(&self.canvas.whole_clip());
        let pixels = r.w.max(0) as usize * r.h.max(0) as usize;
        if pixels > self.budget || self.canvas.lose_layer(pixels) {
            return draw(self, (0.0, 0.0));
        }
        self.budget -= pixels;
        let Some(mut layer) = Layer::new(r) else {
            return;
        };
        let s = self.o.scale;
        let mut p = Painter {
            canvas: layer.canvas(),
            o: self.o,
            bg_node: self.bg_node,
            canvas_bg: self.canvas_bg,
            metrics: HashMap::new(),
            fw: r.w as f32,
            fh: r.h as f32,
            off: (self.off.0 - r.x as f32 / s, self.off.1 - r.y as f32 / s),
            outlines: Vec::new(),
            text: None,
            root: self.root,
            blends: self.blends,
            budget: self.budget,
            depth: self.depth + 1,
        };
        draw(&mut p, (-(r.x as f32), -(r.y as f32)));
        drop(p);
        self.canvas
            .composite_blend(&layer, 1.0, None, blend_op(mode));
    }

    /// The transform of `f` when it has effects that act where it lands.
    pub(crate) fn transformed(&mut self, f: &Fragment, st: St, m: &Mat) {
        let isolate = self.blends && f.children.iter().any(any_blend);
        if self.text.is_none() && (Parts::OUTER.wanted(f) || isolate) {
            self.group(f, st, Parts::OUTER, Some(m));
        } else {
            self.offscreen(f, st, m);
        }
    }

    /// Whether the page's root itself has an effect the whole frame needs.
    pub(crate) fn root_filters(&self, root: &Fragment) -> Vec<Filter> {
        if matches!(root.transform(), Xf::None) {
            self.device_filters(root, &root.style.filter)
        } else {
            Vec::new()
        }
    }
}

fn rule(evenodd: bool) -> FillRule {
    if evenodd {
        FillRule::EvenOdd
    } else {
        FillRule::NonZero
    }
}

fn oval(cx: f32, cy: f32, rx: f32, ry: f32) -> Geometry {
    if !(rx > 0.0 && ry > 0.0) {
        return Geometry::Poly(Vec::new(), FillRule::NonZero);
    }
    let n = (rx.max(ry) * 2.0).clamp(16.0, 1024.0) as usize;
    let poly = (0..n)
        .map(|i| {
            let (s, c) = (i as f32 / n as f32 * std::f32::consts::TAU).sin_cos();
            (cx + rx * c, cy + ry * s)
        })
        .collect();
    Geometry::Poly(vec![poly], FillRule::NonZero)
}

/// Paint a gradient image whose positioning area is `origin`, inside the
/// painting area `clip` with its corner radii (all device pixels).
pub(crate) fn gradient(
    canvas: &mut Canvas,
    image: &BgImage,
    origin: RectF,
    (clip_r, crx, cry): (RectF, [f32; 4], [f32; 4]),
    alpha: f32,
    sc: f32,
) {
    match image {
        BgImage::None | BgImage::Url(_) => {}
        BgImage::Linear(g) => {
            let angle = match g.corner {
                // the 50% line runs through the two other corners
                Some((sx, sy)) => (sx * origin.h).atan2(-sy * origin.w).to_degrees(),
                None => g.angle,
            };
            let a = angle.to_radians();
            let line = origin.w * a.sin().abs() + origin.h * a.cos().abs();
            let stops = resolve_stops(&g.stops, alpha, line, sc);
            canvas.push_clip(clip_r.round_out());
            canvas.with_rounded_clip(clip_r, crx, cry, |c| {
                c.linear_gradient(origin, angle, &stops, g.repeating)
            });
            canvas.pop_clip();
        }
        BgImage::Radial(g) => {
            let cx = origin.x + g.at.0.resolve(origin.w / sc) * sc;
            let cy = origin.y + g.at.1.resolve(origin.h / sc) * sc;
            let (rx, ry) = radial_radii(g, origin, (cx, cy), sc);
            let stops = resolve_stops(&g.stops, alpha, rx, sc);
            canvas.push_clip(clip_r.round_out());
            canvas.with_rounded_clip(clip_r, crx, cry, |c| {
                c.radial_gradient(origin, (cx, cy), rx, ry, &stops, g.repeating)
            });
            canvas.pop_clip();
        }
        BgImage::Conic(g) => {
            let cx = origin.x + g.at.0.resolve(origin.w / sc) * sc;
            let cy = origin.y + g.at.1.resolve(origin.h / sc) * sc;
            let stops = resolve_stops(&g.stops, alpha, 0.0, sc);
            canvas.push_clip(clip_r.round_out());
            canvas.with_rounded_clip(clip_r, crx, cry, |c| {
                c.conic_gradient(origin, (cx, cy), g.from, &stops, g.repeating)
            });
            canvas.pop_clip();
        }
    }
}
