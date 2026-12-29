//! The 2D canvas: the bitmap and drawing state behind `<canvas>`,
//! `OffscreenCanvas`, `ImageBitmap` and `Path2D`.
//!
//! * [`Canvas`] owns the pixels and the state; drawing goes through
//!   [`Canvas::draw`], which adds shadows, the clip, `globalAlpha` and the
//!   blend mode around `cs_gfx::canvas2d`.
//! * [`ctx`] is the context's methods and properties, [`image`] everything
//!   that reads or writes pixels, [`path`] and [`text`] the geometry.
//!   `canvas.js` builds the interfaces around them.
//! * **Limits.** A canvas has at most [`MAX_SIDE`] pixels a side and
//!   [`MAX_PIXELS`] in all, and the bitmaps of a page share
//!   [`MAX_PAGE_BYTES`]. Past them a canvas stays blank: drawing does
//!   nothing and `toDataURL` answers `"data:,"`, as in other browsers.
//! * **Tainting.** Drawing an image the page may not read marks the canvas
//!   ([`Canvas::tainted`]); from then on its pixels can't be read back.
//!
//! No `RefCell` here is borrowed while JavaScript runs: natives convert
//! their arguments first.

macro_rules! host_data {
    ($t:ty, $name:literal $(, $trace:expr)?) => {
        impl HostData for $t {
            $(fn trace(&self, out: &mut Vec<ObjRef>) {
                $trace(self, out)
            })?
            fn as_any(&self) -> &dyn Any {
                self
            }
            fn as_any_mut(&mut self) -> &mut dyn Any {
                self
            }
            fn class_name(&self) -> &'static str {
                $name
            }
        }
    };
}

mod ctx;
mod image;
mod path;
mod text;
mod webgl;

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use cs_api::Rect;
use cs_css::style::{LineCap, LineJoin};
use cs_dom::{Document, NodeId, ROOT};
use cs_gfx::canvas2d::{mul, unpremul, BlendOp, Clip, Cover, Paint, Pixmap, Px, Shape, TextPaint};
use cs_gfx::canvas2d_paint::{box_for, Affine, Gradient, GradientPaint, ImagePaint};
use cs_gfx::raster::Mask;
use cs_gfx::{shadow, Color};
use cs_layout::boxes::canvas_size;
use cs_layout::svg::transform::Tf;
use cs_paint::Raster;
use kelp::{HostData, Kind, ObjRef, Object, Value, Vm};

use path::{Path, Stroke};
use text::TextStyle;

pub(crate) use ctx::install;

/// The largest width or height of a canvas.
const MAX_SIDE: u32 = 32767;
/// The most pixels of one canvas (128 MiB).
pub(crate) const MAX_PIXELS: u64 = 32 << 20;
/// Bytes that all bitmaps of a page may take.
const MAX_PAGE_BYTES: usize = 256 << 20;
/// States `save()` keeps; past them it does nothing.
const MAX_SAVED: usize = 1 << 14;
/// The largest standard deviation of a shadow's blur, in pixels.
const MAX_SIGMA: f64 = 250.0;

pub(crate) type CanvasRc = Rc<RefCell<Canvas>>;

/// The canvases of a page.
#[derive(Default)]
pub(crate) struct Store {
    /// The canvas elements that have a context.
    nodes: HashMap<NodeId, CanvasRc>,
    /// Bytes the page's bitmaps take.
    used: Rc<Cell<usize>>,
    /// Colours parsed lately (scripts set the same few again and again).
    colors: HashMap<String, Color>,
    /// When the running task ends because of WebGL drawings, and how much
    /// later that is.
    excused: Option<(std::time::Instant, std::time::Duration)>,
}

impl Store {
    /// What the element shows; `None` while nothing was drawn.
    pub fn raster(&self, n: NodeId) -> Option<Arc<Raster>> {
        self.nodes.get(&n)?.borrow_mut().raster()
    }

    /// The same, for the page: `None` too if it may not read the pixels.
    pub fn clean_raster(&self, n: NodeId) -> Option<Arc<Raster>> {
        let mut c = self.nodes.get(&n)?.borrow_mut();
        (!c.tainted).then(|| c.raster())?
    }

    pub fn is_tainted(&self, n: NodeId) -> bool {
        self.nodes.get(&n).is_some_and(|c| c.borrow().tainted)
    }
}

/// A bitmap that counts towards the page's limit while it lives.
struct Held {
    pix: Pixmap,
    used: Rc<Cell<usize>>,
}

impl Held {
    /// A blank bitmap; `None` when it would be too large.
    fn new(used: &Rc<Cell<usize>>, w: u32, h: u32) -> Option<Held> {
        if !fits(w, h) {
            return None;
        }
        let bytes = w as usize * h as usize * 4;
        if used.get() + bytes > MAX_PAGE_BYTES {
            return None;
        }
        cs_mem::check_grow(bytes);
        used.set(used.get() + bytes);
        Some(Held {
            pix: Pixmap::new(w, h),
            used: used.clone(),
        })
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.used.set(self.used.get() - self.pix.data.len());
    }
}

/// Can there be a canvas of this size at all?
fn fits(w: u32, h: u32) -> bool {
    w > 0 && h > 0 && w <= MAX_SIDE && h <= MAX_SIDE && w as u64 * h as u64 <= MAX_PIXELS
}

/// `ImageBitmap`'s pixels.
struct Bitmap {
    held: Held,
    tainted: bool,
    /// Made with `premultiplyAlpha: "none"`.
    plain: bool,
    /// The pixels before alpha was multiplied in, if that loses anything
    /// a plain one has to keep.
    straight: Option<Vec<u8>>,
}

/// An image that repeats (`createPattern`).
struct Pattern {
    image: image::Pixels,
    repeat: (bool, bool),
    tf: Cell<Tf>,
    tainted: bool,
}

/// `fillStyle` and `strokeStyle`; the object is what the getter returns.
#[derive(Clone)]
enum Style {
    Color(Color),
    Gradient(Rc<RefCell<Gradient>>, ObjRef),
    Pattern(Rc<Pattern>, ObjRef),
}

/// What `save()` saves.
#[derive(Clone)]
struct State {
    tf: Tf,
    fill: Style,
    stroke: Style,
    line: Stroke,
    alpha: f64,
    op: BlendOp,
    shadow: Color,
    blur: f64,
    offset: (f64, f64),
    text: TextStyle,
    smooth: bool,
    /// `imageSmoothingQuality` (kept, but all three draw the same).
    quality: usize,
    clip: Clip,
}

impl State {
    fn new(w: u32, h: u32) -> State {
        State {
            tf: Tf::ID,
            fill: Style::Color(Color::BLACK),
            stroke: Style::Color(Color::BLACK),
            line: Stroke {
                width: 1.0,
                cap: LineCap::Butt,
                join: LineJoin::Miter,
                miter: 10.0,
                dash: Vec::new(),
                dash_offset: 0.0,
            },
            alpha: 1.0,
            op: BlendOp::SourceOver,
            shadow: Color {
                r: 0,
                g: 0,
                b: 0,
                a: 0,
            },
            blur: 0.0,
            offset: (0.0, 0.0),
            text: TextStyle::default(),
            smooth: true,
            quality: 0,
            clip: Clip::all(w, h),
        }
    }
}

/// A canvas with a context.
pub(crate) struct Canvas {
    /// The element; `None` for an `OffscreenCanvas`.
    node: Option<NodeId>,
    width: u32,
    height: u32,
    /// The pixels, from the first drawing on.
    held: Option<Held>,
    /// The pixels didn't fit in the limits; not tried again until resized.
    refused: bool,
    used: Rc<Cell<usize>>,
    tainted: bool,
    alpha: bool,
    state: State,
    saved: Vec<State>,
    path: Path,
    /// Drawn on since `raster` was made.
    dirty: bool,
    /// The pixels as the page renderer wants them.
    raster: Option<Arc<Raster>>,
    /// Drawn on with WebGL: `held` is a copy.
    gl: Option<webgl::GlPart>,
}

impl Canvas {
    fn new(node: Option<NodeId>, w: u32, h: u32, used: Rc<Cell<usize>>) -> Canvas {
        Canvas {
            node,
            width: w,
            height: h,
            held: None,
            refused: false,
            used,
            tainted: false,
            alpha: true,
            state: State::new(w, h),
            saved: Vec::new(),
            path: Path::default(),
            dirty: false,
            raster: None,
            gl: None,
        }
    }

    /// Setting the width or height, even to the same value: everything
    /// starts over.
    fn resize(&mut self, w: u32, h: u32) {
        // (only a 2D picture starts over at the same size)
        if self.gl.is_some() && (self.width, self.height) == (w, h) {
            return;
        }
        match &mut self.held {
            Some(held) if (held.pix.width, held.pix.height) == (w, h) => {
                held.pix.data.fill(0);
            }
            held => *held = None,
        }
        (self.width, self.height) = (w, h);
        self.refused = false;
        self.tainted = false;
        self.reset_state();
        self.dirty = true;
        if let Some(part) = &self.gl {
            let mut gl = part.gl.borrow_mut();
            if !gl.resize(w, h) {
                gl.resize(1, 1);
            }
        }
    }

    fn reset_state(&mut self) {
        self.state = State::new(self.width, self.height);
        self.saved = Vec::new();
        self.path.clear();
        if let (false, Some(held)) = (self.alpha, &mut self.held) {
            let all = held.pix.bounds();
            held.pix.make_opaque(all);
        }
    }

    /// Make sure there are pixels to draw on.
    fn allocate(&mut self) -> bool {
        if self.held.is_none() && !self.refused {
            self.held = Held::new(&self.used, self.width, self.height);
            self.refused = self.held.is_none();
            if let (false, Some(held)) = (self.alpha, &mut self.held) {
                let all = held.pix.bounds();
                held.pix.make_opaque(all);
            }
        }
        self.held.is_some()
    }

    fn raster(&mut self) -> Option<Arc<Raster>> {
        webgl::pull(self);
        if let Some(part) = &self.gl {
            part.gl.borrow_mut().shown = true;
        }
        let Some(held) = &self.held else {
            (self.raster, self.dirty) = (None, false);
            return None;
        };
        if self.dirty || self.raster.is_none() {
            let pix = &held.pix;
            let (width, height) = (pix.width, pix.height);
            // the old buffer, unless the renderer still holds it
            let old = self.raster.take().and_then(|r| Arc::try_unwrap(r).ok());
            let mut rgba = old.map(|r| r.rgba).unwrap_or_default();
            if rgba.len() != pix.data.len() {
                cs_mem::check_grow(pix.data.len());
                rgba = vec![0; pix.data.len()];
            }
            straight(&pix.data, &mut rgba);
            self.raster = Some(Arc::new(Raster {
                width,
                height,
                rgba,
                svg: None,
                id: Default::default(),
            }));
            self.dirty = false;
        }
        self.raster.clone()
    }

    /// Paint `shape` with everything the state says about compositing.
    fn draw(&mut self, shape: &Shape, paint: &dyn Paint) {
        let text;
        let paint = match shape {
            Shape::Text(_, glyphs) if glyphs.iter().any(|g| g.0.colors.is_some()) => {
                text = TextPaint { ink: paint, glyphs };
                &text
            }
            _ => paint,
        };
        let Some(held) = &mut self.held else { return };
        let (st, pix) = (&self.state, &mut held.pix);
        let alpha = (st.alpha * 255.0).round() as u8;
        // a shape of no area still clears with `copy` and its kin
        let nothing = Cover::Rect(Rect::new(0, 0, 0, 0));
        let shadowed = st.shadow.a > 0 && (st.blur > 0.0 || st.offset != (0.0, 0.0));
        if shadowed && st.op != BlendOp::Copy {
            let cover = shadow_cover(st, shape, paint, alpha);
            let cover = cover.as_ref().unwrap_or(&nothing);
            pix.composite(cover, &st.shadow, 255, st.op, &st.clip);
        }
        let cover = shape.cover(st.clip.rect);
        pix.composite(
            cover.as_ref().unwrap_or(&nothing),
            paint,
            alpha,
            st.op,
            &st.clip,
        );
        // the modes that can make an opaque pixel less so
        let thins = matches!(st.op, BlendOp::Xor | BlendOp::DestinationOut);
        if !self.alpha && (thins || st.op.unbounded()) {
            pix.make_opaque(st.clip.rect);
        }
    }

    /// [`Canvas::draw`] with a fill or stroke style.
    fn draw_styled(&mut self, shape: &Shape, style: &Style) {
        let tf = self.state.tf;
        match style {
            Style::Color(c) => self.draw(shape, c),
            Style::Gradient(g, _) => {
                let g = g.borrow();
                if let (false, Some(inv)) = (g.is_empty(), tf.invert()) {
                    self.draw(shape, &GradientPaint::new(&g, affine(&inv)));
                }
            }
            Style::Pattern(p, _) => {
                self.tainted |= p.tainted;
                let Some(inv) = tf.then_after(p.tf.get()).invert() else {
                    return;
                };
                let smooth = self.state.smooth;
                let r = self.state.clip.rect;
                let samples = box_for(r.w as u64 * r.h as u64);
                p.image.with(&mut |img| {
                    let paint = ImagePaint {
                        inverse: affine(&inv),
                        tile: Some(p.repeat),
                        smooth,
                        samples,
                        ..img
                    };
                    self.draw(shape, &paint);
                });
            }
        }
    }

    /// `clearRect`.
    fn clear(&mut self, shape: &Shape) {
        let (Some(held), st) = (&mut self.held, &self.state) else {
            return;
        };
        let Some(cover) = shape.cover(st.clip.rect) else {
            return;
        };
        match (&cover, &st.clip.mask) {
            (Cover::Rect(r), None) => held.pix.clear(*r),
            _ => {
                let op = BlendOp::DestinationOut;
                held.pix.composite(&cover, &Color::BLACK, 255, op, &st.clip);
            }
        }
        if !self.alpha {
            held.pix.make_opaque(cover.rect());
        }
    }
}

/// The shadow of `shape`: its alpha, moved and blurred.
fn shadow_cover(st: &State, shape: &Shape, paint: &dyn Paint, alpha: u8) -> Option<Cover> {
    const FAR: f64 = 1e6;
    let dx = st.offset.0.clamp(-FAR, FAR).round() as i32;
    let dy = st.offset.1.clamp(-FAR, FAR).round() as i32;
    let sigma = (st.blur / 2.0).min(MAX_SIGMA);
    let pad = (sigma * 3.0).ceil() as i32;
    let clip = st.clip.rect;
    // what can cast a shadow into the clip region
    let within = Rect::new(
        clip.x - dx - pad,
        clip.y - dy - pad,
        clip.w + 2 * pad,
        clip.h + 2 * pad,
    );
    let r = shape.cover(within)?;
    let at = r.rect();
    let out = Rect::new(at.x - pad, at.y - pad, at.w + 2 * pad, at.h + 2 * pad);
    let (w, h) = (out.w as usize, out.h as usize);
    cs_mem::check_grow(w * h * if pad > 0 { 9 } else { 1 });
    let mut cov = vec![0u8; w * h];
    let solid = paint.solid().map(|p| p[3]);
    let mut row: Vec<Px> = vec![[0; 4]; at.w as usize];
    for y in at.y..at.bottom() {
        let dst = &mut cov[(y - out.y) as usize * w + pad as usize..][..at.w as usize];
        if solid.is_none() {
            paint.row(at.x, y, &mut row);
        }
        for (i, d) in dst.iter_mut().enumerate() {
            let k = match &r {
                Cover::Rect(_) => 255,
                Cover::Mask(m, _) => m.get(at.x + i as i32, y),
            };
            *d = mul(mul(k, solid.unwrap_or(row[i][3])), alpha);
        }
    }
    shadow::blur_mask(&mut cov, w, h, sigma as f32);
    let rect = Rect::new(out.x + dx, out.y + dy, out.w, out.h);
    let spans = vec![(0, w as u32); h];
    Some(Cover::Mask(Mask { rect, cov }, spans))
}

/// Premultiplied pixels into straight ones.
fn straight(from: &[u8], to: &mut [u8]) {
    for (s, d) in from.chunks_exact(4).zip(to.chunks_exact_mut(4)) {
        d.copy_from_slice(&unpremul([s[0], s[1], s[2], s[3]]));
    }
}

fn affine(t: &Tf) -> Affine {
    [t.a, t.b, t.c, t.d, t.e, t.f]
}

/// An attribute of `n` was set or removed.
pub(crate) fn attr_changed(vm: &mut Vm, n: NodeId, name: &str) {
    if !matches!(name, "width" | "height") {
        return;
    }
    let page = super::natives::page_mut(vm);
    if let Some(c) = page.canvases.nodes.get(&n) {
        let (w, h) = canvas_size(&page.doc, n);
        c.borrow_mut().resize(w, h);
        page.paint_dirty = true;
    }
}

/// Is the element in the document?
fn connected(doc: &Document, n: NodeId) -> bool {
    doc.is_ancestor(ROOT, n)
}

// ------------------------------------------------------------ host objects

/// `CanvasRenderingContext2D`.
struct CtxRef(CanvasRc);
/// `OffscreenCanvas`.
struct OffscreenRef(CanvasRc);
struct PathRef(Rc<RefCell<Path>>);
struct GradientRef(Rc<RefCell<Gradient>>);
struct PatternRef(Rc<Pattern>);
/// `ImageBitmap`; empty once closed.
struct BitmapRef(Option<Rc<Bitmap>>);

host_data!(CtxRef, "CanvasRenderingContext2D", trace_styles);
host_data!(OffscreenRef, "OffscreenCanvas");
host_data!(PathRef, "Path2D");
host_data!(GradientRef, "CanvasGradient");
host_data!(PatternRef, "CanvasPattern");
host_data!(BitmapRef, "ImageBitmap");

/// The gradient and pattern objects the states of a context name.
fn trace_styles(c: &CtxRef, out: &mut Vec<ObjRef>) {
    let c = c.0.borrow();
    for st in c.saved.iter().chain([&c.state]) {
        for s in [&st.fill, &st.stroke] {
            if let Style::Gradient(_, o) | Style::Pattern(_, o) = s {
                out.push(*o);
            }
        }
    }
}

/// The host data of `v`, if it is a `T`.
fn host_ref<'a, T: 'static>(vm: &'a Vm, v: &Value) -> Option<&'a T> {
    match &vm.heap.get(v.as_obj()?).kind {
        Kind::Host(h) => h.as_any().downcast_ref::<T>(),
        _ => None,
    }
}

/// A new host object whose prototype is `proto`.
fn host_object(vm: &mut Vm, proto: &Value, data: Box<dyn HostData>) -> Value {
    let o = Object::new(proto.as_obj(), Kind::Host(data));
    Value::Obj(vm.alloc(o))
}

/// Get `c` ready to be drawn on. When the page's bitmaps are over their
/// limit, unreachable ones may be holding the room: collect once.
fn ready(vm: &mut Vm, c: &CanvasRc) -> bool {
    let (had, tried) = {
        let c = c.borrow();
        (c.held.is_some(), c.refused)
    };
    if had || tried {
        return had;
    }
    if !c.borrow_mut().allocate() {
        let (w, h) = (c.borrow().width, c.borrow().height);
        if !fits(w, h) {
            return false;
        }
        vm.gc();
        c.borrow_mut().refused = false;
        if !c.borrow_mut().allocate() {
            return false;
        }
    }
    // let the collector know that this object is heavier than it looks
    vm.heap.since_gc += c.borrow().held.as_ref().map_or(0, |h| h.pix.data.len()) >> 11;
    true
}

/// `c` was drawn on: show it.
fn touched(vm: &mut Vm, c: &CanvasRc) {
    let node = {
        let mut c = c.borrow_mut();
        if std::mem::replace(&mut c.dirty, true) {
            return;
        }
        c.node
    };
    let page = super::natives::page_mut(vm);
    if node.is_some_and(|n| connected(&page.doc, n)) {
        page.paint_dirty = true;
    }
}
