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

use std::collections::HashMap;
use std::sync::Arc;

use cs_api::{Frame, Rect as IRect};
use cs_css::style::{BgImage, BgRepeat, BgSize, BorderStyle as CssBorder, Float, ObjectFit};
use cs_css::Color as CssColor;
use cs_dom::NodeId;
use cs_font::{FontDb, FontSpec, LineMetrics};
use cs_gfx::{BorderStyle, Canvas, Color, Image, RectF};
use cs_layout::{Control, FragKind, Fragment, LayoutResult, Rect};

/// A decoded image (straight-alpha RGBA8).
#[derive(Clone, Debug)]
pub struct Raster {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Raster {
    fn image(&self) -> Image<'_> {
        Image {
            width: self.width,
            height: self.height,
            data: &self.rgba,
        }
    }
}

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
    /// Caret position (byte offset into the focused control's value).
    pub caret: Option<usize>,
    /// Find-in-page matches (document coordinates).
    pub highlights: &'a [Rect],
    pub current_highlight: Option<Rect>,
}

fn col(c: CssColor, alpha: f32) -> Color {
    Color::rgba(
        c.r,
        c.g,
        c.b,
        (c.a as f32 * alpha).round().clamp(0.0, 255.0) as u8,
    )
}

fn shade(c: Color, f: f32) -> Color {
    if f < 1.0 {
        Color::rgba(
            (c.r as f32 * f) as u8,
            (c.g as f32 * f) as u8,
            (c.b as f32 * f) as u8,
            c.a,
        )
    } else {
        let t = f - 1.0;
        let l = |v: u8| (v as f32 + (255.0 - v as f32) * t) as u8;
        Color::rgba(l(c.r), l(c.g), l(c.b), c.a)
    }
}

#[derive(Clone, Copy)]
struct St {
    fixed: bool,
    alpha: f32,
}

struct Layer<'f> {
    z: i32,
    order: usize,
    f: &'f Fragment,
    fixed: bool,
    clip: Option<IRect>,
    context: bool,
}

/// Is `f` painted as a layer (after the in-flow content, or as its own
/// stacking context)? Only an element's own box can be: a text run or a
/// list marker carries its element's style (`opacity` included) but is
/// painted with that element, inside its layer.
fn is_layer(f: &Fragment) -> bool {
    !matches!(
        f.kind,
        FragKind::Text { .. } | FragKind::Marker { .. } | FragKind::Placeholder(_)
    ) && (f.positioned || f.style.opacity < 1.0)
}

fn is_atomic(f: &Fragment) -> bool {
    matches!(f.kind, FragKind::Box)
        && (f.style.float != Float::None || f.style.display.is_inline_level())
}

struct Painter<'a, 'c> {
    canvas: Canvas<'c>,
    o: &'a PaintOptions<'a>,
    bg_node: Option<NodeId>,
    canvas_bg: Color,
    metrics: HashMap<*const FontSpec, LineMetrics>,
    fw: f32,
    fh: f32,
}

/// Paint `layout` into `frame`.
pub fn paint(layout: &LayoutResult, frame: &mut Frame, o: &PaintOptions) {
    let canvas_bg = col(layout.canvas_background, 1.0);
    let (fw, fh) = (frame.width as f32, frame.height as f32);
    let mut canvas = Canvas::new(frame);
    canvas.clear(Color::rgba(canvas_bg.r, canvas_bg.g, canvas_bg.b, 255));
    let Some(root) = &layout.root else { return };
    let mut p = Painter {
        canvas,
        o,
        bg_node: layout.background_node,
        canvas_bg,
        metrics: HashMap::new(),
        fw,
        fh,
    };
    p.context(
        root,
        St {
            fixed: false,
            alpha: 1.0,
        },
        None,
    );
    for h in o.highlights {
        let r = p.dev(*h, false);
        let c = if Some(*h) == o.current_highlight {
            Color::rgba(255, 150, 50, 150)
        } else {
            Color::rgba(255, 230, 0, 110)
        };
        p.canvas.fill_rect(r, c);
    }
}

impl<'a, 'c> Painter<'a, 'c> {
    fn dev(&self, r: Rect, fixed: bool) -> RectF {
        let (ox, oy) = if fixed {
            (0.0, 0.0)
        } else {
            (self.o.scroll_x, self.o.scroll_y)
        };
        let s = self.o.scale;
        let x0 = ((r.x - ox) * s).round();
        let y0 = ((r.y - oy) * s).round();
        let x1 = ((r.x + r.w - ox) * s).round();
        let y1 = ((r.y + r.h - oy) * s).round();
        RectF::new(x0, y0, x1 - x0, y1 - y0)
    }

    fn on_screen(&self, r: &RectF) -> bool {
        r.right() >= 0.0 && r.bottom() >= 0.0 && r.x <= self.fw && r.y <= self.fh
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

    fn with_clip(&mut self, clip: Option<IRect>, body: impl FnOnce(&mut Self)) {
        if let Some(c) = clip {
            self.canvas.push_clip(c);
            body(self);
            self.canvas.pop_clip();
        } else {
            body(self);
        }
    }

    /// Paint the stacking context rooted at `f`.
    fn context(&mut self, f: &Fragment, st: St, clip: Option<IRect>) {
        let st = St {
            fixed: st.fixed || f.fixed,
            alpha: st.alpha * f.style.opacity,
        };
        let mut layers = Vec::new();
        let mut order = 0;
        let inner = if f.clip {
            Some(self.intersect(clip, self.clip_rect(f, st.fixed)))
        } else {
            clip
        };
        self.collect(f, st.fixed, inner, &mut layers, &mut order);
        layers.sort_by_key(|l| (l.z, l.order));
        self.with_clip(clip, |p| p.own(f, st));
        for l in layers.iter().filter(|l| l.z < 0) {
            self.layer(l, st.alpha);
        }
        self.with_clip(clip, |p| p.flow(f, st));
        for l in layers.iter().filter(|l| l.z >= 0) {
            self.layer(l, st.alpha);
        }
    }

    fn intersect(&self, a: Option<IRect>, b: IRect) -> IRect {
        match a {
            Some(a) => a.intersect(&b),
            None => b,
        }
    }

    fn collect<'f>(
        &self,
        f: &'f Fragment,
        fixed: bool,
        clip: Option<IRect>,
        out: &mut Vec<Layer<'f>>,
        order: &mut usize,
    ) {
        for c in &f.children {
            let cfixed = fixed || c.fixed;
            // a fixed box isn't clipped by scrolled ancestors
            let cclip = if c.fixed && !fixed { None } else { clip };
            if is_layer(c) {
                let context = c.style.z_index.is_some() || c.style.opacity < 1.0 || c.fixed;
                out.push(Layer {
                    z: c.style.z_index.unwrap_or(0),
                    order: *order,
                    f: c,
                    fixed: cfixed,
                    clip: cclip,
                    context,
                });
                *order += 1;
                if context {
                    continue;
                }
            }
            let inner = if c.clip {
                Some(self.intersect(cclip, self.clip_rect(c, cfixed)))
            } else {
                cclip
            };
            self.collect(c, cfixed, inner, out, order);
        }
    }

    fn layer(&mut self, l: &Layer, alpha: f32) {
        let st = St {
            fixed: l.fixed,
            alpha,
        };
        if l.context {
            self.context(l.f, st, l.clip);
        } else {
            self.with_clip(l.clip, |p| {
                p.own(l.f, st);
                p.flow(l.f, st);
            });
        }
    }

    /// A layer's own painting: backgrounds and borders, and the content of
    /// a replaced element (image, form control, embed), which has no
    /// children for `flow` to paint.
    fn own(&mut self, f: &Fragment, st: St) {
        self.decorations(f, st);
        if matches!(
            f.kind,
            FragKind::Image { .. } | FragKind::Control(_) | FragKind::Embed
        ) {
            self.replaced(f, st);
        }
    }

    /// Paint the in-flow content of `f` (not its own decorations).
    fn flow(&mut self, f: &Fragment, st: St) {
        let clip = f.clip.then(|| self.clip_rect(f, st.fixed));
        self.with_clip(clip, |p| {
            p.phase_blocks(f, st);
            p.phase_floats(f, st);
            p.phase_inline(f, st);
        });
    }

    fn sub(&mut self, c: &Fragment, st: St, body: impl FnOnce(&mut Self, St)) {
        let st = St {
            fixed: st.fixed || c.fixed,
            alpha: st.alpha,
        };
        if c.clip {
            let r = self.clip_rect(c, st.fixed);
            self.canvas.push_clip(r);
            body(self, st);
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
                FragKind::Box => self.sub(c, st, |p, st| p.phase_inline(c, st)),
                FragKind::InlineBox => {
                    self.decorations(c, cst);
                    self.phase_inline(c, cst);
                }
                FragKind::Text { .. } => self.text(c, cst),
                FragKind::Image { .. } | FragKind::Control(_) | FragKind::Embed => {
                    self.decorations(c, cst);
                    self.replaced(c, cst);
                }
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

    fn radii(&self, f: &Fragment) -> [f32; 4] {
        let s = &f.style;
        let br = f.box_rect();
        let m = br.w.min(br.h) / 2.0;
        let mut r = [0.0; 4];
        for (i, v) in r.iter_mut().enumerate() {
            *v = s.border_radius[i].resolve(br.w).clamp(0.0, m) * self.o.scale;
        }
        r
    }

    fn decorations(&mut self, f: &Fragment, st: St) {
        let s = &f.style;
        if !s.visible
            || matches!(
                f.kind,
                FragKind::Text { .. } | FragKind::Marker { .. } | FragKind::Placeholder(_)
            )
        {
            return;
        }
        let mut r = self.dev(f.box_rect(), st.fixed);
        if r.is_empty() || !self.on_screen(&r) {
            return;
        }
        // a fieldset's background and border start at its legend's middle
        let inset = f.border_top_inset * self.o.scale;
        if inset > 0.0 {
            r.y += inset;
            r.h = (r.h - inset).max(0.0);
        }
        let radii = self.radii(f);
        let rounded = radii.iter().any(|v| *v > 0.5);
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
                self.ring(r, [rad; 4], inner, ir, bc);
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
            if !bg.is_transparent() {
                if rounded {
                    self.canvas.fill_rounded_rect(r, radii, bg_c);
                } else {
                    self.canvas.fill_rect(r, bg_c);
                }
            }
            match &s.background_image {
                BgImage::None => {}
                BgImage::Url(u) => {
                    if let Some(img) = (self.o.backgrounds)(u) {
                        self.bg_image(f, &img, st);
                    }
                }
                BgImage::Linear(g) => {
                    let n = g.stops.len();
                    let mut stops: Vec<(f32, Color)> = Vec::with_capacity(n);
                    for (i, (c, p)) in g.stops.iter().enumerate() {
                        let pos = p.unwrap_or(if n > 1 {
                            i as f32 / (n - 1) as f32
                        } else {
                            0.0
                        });
                        let pos = stops.last().map_or(pos, |l: &(f32, Color)| pos.max(l.0));
                        stops.push((pos, col(*c, st.alpha)));
                    }
                    let clip = r.round_out();
                    self.canvas.push_clip(clip);
                    self.canvas.linear_gradient(r, g.angle, &stops);
                    self.canvas.pop_clip();
                }
            }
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
                    CssBorder::Inset | CssBorder::Groove => (
                        if i == 0 || i == 3 {
                            shade(c, 0.6)
                        } else {
                            shade(c, 1.4)
                        },
                        BorderStyle::Solid,
                    ),
                    CssBorder::Outset | CssBorder::Ridge => (
                        if i == 0 || i == 3 {
                            shade(c, 1.4)
                        } else {
                            shade(c, 0.6)
                        },
                        BorderStyle::Solid,
                    ),
                };
                colors[i] = c;
                styles[i] = bs;
            }
            let uniform = colors.iter().all(|c| *c == colors[0])
                && w.iter().all(|v| *v == w[0])
                && styles.iter().all(|x| *x == BorderStyle::Solid);
            if rounded && uniform && !skip_bg {
                // ring = outer rounded rect minus the inner one
                let inner = r.inset(w[0], w[1], w[2], w[3]);
                let ir = radii.map(|v| (v - w[0]).max(0.0));
                // (bg_c carries the layer's opacity: below 1 it is translucent)
                if bg_c.a == 255 {
                    self.canvas.fill_rounded_rect(r, radii, colors[0]);
                    self.canvas.fill_rounded_rect(inner, ir, bg_c);
                } else {
                    self.ring(r, radii, inner, ir, colors[0]);
                }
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

    /// A rounded ring over a non-opaque background, one scanline at a time.
    fn ring(&mut self, outer: RectF, or: [f32; 4], inner: RectF, ir: [f32; 4], c: Color) {
        // top, bottom bands and the side columns as straight pieces, corners via rounded fills
        // clipped against the inner rect's complement
        let clip = self.canvas.clip();
        let bands = [
            RectF::new(outer.x, outer.y, outer.w, (inner.y - outer.y).max(0.0)),
            RectF::new(
                outer.x,
                inner.bottom(),
                outer.w,
                (outer.bottom() - inner.bottom()).max(0.0),
            ),
            RectF::new(outer.x, inner.y, (inner.x - outer.x).max(0.0), inner.h),
            RectF::new(
                inner.right(),
                inner.y,
                (outer.right() - inner.right()).max(0.0),
                inner.h,
            ),
        ];
        for b in bands {
            let cr = b.round_out().intersect(&clip);
            if cr.is_empty() {
                continue;
            }
            self.canvas.push_clip(cr);
            self.canvas.fill_rounded_rect(outer, or, c);
            self.canvas.pop_clip();
        }
        let _ = ir;
    }

    fn bg_image(&mut self, f: &Fragment, img: &Raster, st: St) {
        let s = &f.style;
        let pb = f.padding_box();
        let (iw, ih) = (img.width as f32, img.height as f32);
        if iw <= 0.0 || ih <= 0.0 || pb.w <= 0.0 || pb.h <= 0.0 {
            return;
        }
        let (w, h) = match &s.background_size {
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
        let x0 = pb.x + s.background_position.0.resolve(pb.w - w);
        let y0 = pb.y + s.background_position.1.resolve(pb.h - h);
        let (rx, ry) = match s.background_repeat {
            BgRepeat::Repeat => (true, true),
            BgRepeat::RepeatX => (true, false),
            BgRepeat::RepeatY => (false, true),
            BgRepeat::NoRepeat => (false, false),
        };
        let area = f.rect;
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
        self.canvas.push_clip(clip);
        let image = img.image();
        for &y in &ys {
            for &x in &xs {
                let d = self.dev(Rect::new(x, y, w, h), st.fixed);
                if self.on_screen(&d) {
                    self.canvas.draw_image(&image, d, st.alpha);
                }
            }
        }
        self.canvas.pop_clip();
    }

    fn text(&mut self, f: &Fragment, st: St) {
        let FragKind::Text {
            run,
            font,
            baseline,
            deco,
            ..
        } = &f.kind
        else {
            return;
        };
        if !f.style.visible {
            return;
        }
        let r = self.dev(f.rect, st.fixed);
        if !self.on_screen(&RectF::new(r.x - 4.0, r.y - 4.0, r.w + 8.0, r.h + 8.0)) {
            return;
        }
        let s = self.o.scale;
        let oy = if st.fixed { 0.0 } else { self.o.scroll_y };
        let ox = if st.fixed { 0.0 } else { self.o.scroll_x };
        let x = (f.rect.x - ox) * s;
        let by = (baseline - oy) * s;
        let color = col(f.style.color, st.alpha);
        self.canvas
            .draw_run_scaled(self.o.fonts, run, font, x, by, s, color);
        if !deco.is_none() {
            let m = self.metrics(font);
            let th = (m.underline_thickness * s).round().max(1.0);
            let w = f.rect.w * s;
            let mut line = |c: Option<cs_css::Color>, y: f32| {
                if let Some(c) = c {
                    self.canvas
                        .fill_rect(RectF::new(x, (y * s).round(), w, th), col(c, st.alpha));
                }
            };
            line(
                deco.underline,
                baseline - oy + m.underline_position.max(1.0 / s),
            );
            line(deco.overline, baseline - oy - m.ascent);
            line(
                deco.line_through,
                baseline - oy - m.x_height.max(font.size * 0.25) * 0.55,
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
        if !self.on_screen(&r) {
            return;
        }
        let c = col(f.style.color, st.alpha);
        match bullet {
            Some('•') => self.canvas.fill_rounded_rect(r, [r.w / 2.0; 4], c),
            Some('◦') => {
                self.canvas.fill_rounded_rect(r, [r.w / 2.0; 4], c);
                let t = (r.w * 0.22).max(1.0);
                let inner = r.inset(t, t, t, t);
                self.canvas
                    .fill_rounded_rect(inner, [inner.w / 2.0; 4], self.canvas_bg);
            }
            Some(_) => self.canvas.fill_rect(r, c),
            None => {
                let s = self.o.scale;
                let oy = if st.fixed { 0.0 } else { self.o.scroll_y };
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
        if !self.on_screen(&r) {
            return;
        }
        let cb = self.content_box(f, st.fixed);
        match &f.kind {
            FragKind::Image { node } => {
                let Some(img) = (self.o.images)(*node) else {
                    return;
                };
                let (iw, ih) = (img.width as f32, img.height as f32);
                if iw <= 0.0 || ih <= 0.0 || cb.is_empty() {
                    return;
                }
                let fit = |k: f32| {
                    RectF::new(
                        cb.x + (cb.w - iw * k) / 2.0,
                        cb.y + (cb.h - ih * k) / 2.0,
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
                self.canvas.push_clip(cb.round_out());
                self.canvas.draw_image(&img.image(), dst, st.alpha);
                self.canvas.pop_clip();
            }
            FragKind::Control(c) => self.control(f, c, cb, st),
            FragKind::Embed => {
                if let Some(n) = f.node {
                    let _ = n;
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

    fn spec_for(&self, f: &Fragment) -> FontSpec {
        let s = &f.style;
        FontSpec {
            families: (*s.font_family).clone(),
            size: s.font_size * self.o.scale,
            weight: s.font_weight,
            italic: s.italic,
        }
    }

    fn control(&mut self, f: &Fragment, c: &Control, cb: RectF, st: St) {
        let s = &f.style;
        let spec = self.spec_for(f);
        let m = self.o.fonts.metrics(&spec);
        let color = col(s.color, st.alpha);
        let baseline = cb.y + ((cb.h - (m.ascent + m.descent)) / 2.0).max(0.0) + m.ascent;
        let focused = self.o.focus.is_some() && f.node == self.o.focus;
        let accent = Color::rgba(0, 117, 255, (255.0 * st.alpha) as u8);
        match c {
            Control::Text {
                value,
                placeholder,
                password,
            } => {
                let shown: String = if *password && !*placeholder {
                    "•".repeat(value.chars().count())
                } else {
                    value.clone()
                };
                let tc = if *placeholder {
                    Color::rgba(117, 117, 117, color.a)
                } else {
                    color
                };
                self.canvas
                    .push_clip(cb.inset(-1.0, -1.0, -1.0, -1.0).round_out());
                // keep the caret visible: scroll the text left if needed
                let caret_x = if focused && !*placeholder {
                    let off = self.o.caret.unwrap_or(value.len()).min(value.len());
                    let pre: String = if *password {
                        "•".repeat(value[..off].chars().count())
                    } else {
                        value[..off].to_string()
                    };
                    Some(self.o.fonts.measure(&pre, &spec))
                } else if focused {
                    Some(0.0)
                } else {
                    None
                };
                let scroll = caret_x.map(|cx| (cx - cb.w + 2.0).max(0.0)).unwrap_or(0.0);
                self.canvas
                    .draw_text(self.o.fonts, &shown, &spec, cb.x - scroll, baseline, tc);
                if let Some(cx) = caret_x {
                    let x = (cb.x + cx - scroll).round();
                    self.canvas.fill_rect(
                        RectF::new(
                            x,
                            baseline - m.ascent,
                            (self.o.scale).round().max(1.0),
                            m.ascent + m.descent,
                        ),
                        color,
                    );
                }
                self.canvas.pop_clip();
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
            Control::Select(label) => {
                self.canvas.push_clip(cb.round_out());
                self.canvas
                    .draw_text(self.o.fonts, label, &spec, cb.x, baseline, color);
                self.canvas.pop_clip();
                let aw = 8.0 * self.o.scale;
                let ax = cb.right() - aw;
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
            Control::TextArea(text) => {
                self.canvas.push_clip(cb.round_out());
                let lh = (m.ascent + m.descent + m.line_gap).max(spec.size);
                let mut y = cb.y + m.ascent;
                for line in text.split('\n') {
                    if y - m.ascent > cb.bottom() {
                        break;
                    }
                    self.canvas
                        .draw_text(self.o.fonts, line, &spec, cb.x, y, color);
                    y += lh;
                }
                if focused {
                    let x = cb.x;
                    self.canvas.fill_rect(
                        RectF::new(x, cb.y, self.o.scale.round().max(1.0), m.ascent + m.descent),
                        color,
                    );
                }
                self.canvas.pop_clip();
            }
        }
    }
}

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
            caret: None,
            highlights: &[],
            current_highlight: None,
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

    fn db() -> &'static FontDb {
        static DB: std::sync::OnceLock<FontDb> = std::sync::OnceLock::new();
        DB.get_or_init(FontDb::system)
    }

    /// Lay out and paint `html` (inline styles only) into a `w` x `h` frame
    /// at scale 1. Every `<img>` shows `img`, or is broken without one.
    fn render(html: &str, w: u32, h: u32, img: Option<Arc<Raster>>) -> Frame {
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
        let l = cs_layout::layout(&doc, &styles, db(), &|_| state, w as f32, h as f32);
        let mut frame = Frame::new(w, h);
        let images = |_: NodeId| img.clone();
        let nobg = |_: &str| None;
        let o = PaintOptions {
            fonts: db(),
            scale: 1.0,
            scroll_x: 0.0,
            scroll_y: 0.0,
            images: &images,
            backgrounds: &nobg,
            focus: None,
            caret: None,
            highlights: &[],
            current_highlight: None,
        };
        paint(&l, &mut frame, &o);
        frame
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
}
