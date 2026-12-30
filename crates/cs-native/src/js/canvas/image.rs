//! Images in and out of canvases: `drawImage`, patterns, `ImageBitmap`,
//! pixel access and encoding.

use cs_codec::png::{encode_rgba, EncodeOptions, FilterStrategy};
use cs_gfx::canvas2d::premul;
use cs_gfx::canvas2d_paint::box_for;
use cs_gl::gl::Arg;
use cs_layout::svg::transform::Tf;
use kelp::binary::TaKind;
use kelp::{Call, ErrKind, JsResult};

use super::*;
use crate::js::host;
use crate::js::natives::{arg_num, dom_err, node_of, page_mut};
use crate::page::Img;

/// The largest side an SVG image is drawn at (it is stretched past it).
const MAX_SVG_SIDE: f64 = 4096.0;

/// Where an image's pixels are.
pub(super) enum Pixels {
    /// Straight alpha.
    Raster(Arc<Raster>),
    Held(Held),
    Canvas(CanvasRc),
    Bitmap(Rc<Bitmap>),
    /// A canvas nothing was drawn on.
    Blank,
}

impl Pixels {
    /// Call `f` with a paint for the whole image, one image pixel per
    /// device pixel (not at all for an image without pixels).
    pub fn with(&self, f: &mut dyn FnMut(ImagePaint)) {
        let mut go = |width: u32, height: u32, data: &[u8], premultiplied: bool| {
            if !data.is_empty() {
                f(ImagePaint {
                    width,
                    height,
                    data,
                    premultiplied,
                    inverse: affine(&Tf::ID),
                    source: [0, 0, width, height],
                    tile: None,
                    smooth: true,
                    samples: 1.0,
                });
            }
        };
        match self {
            Pixels::Raster(r) => go(r.width, r.height, &r.rgba, false),
            Pixels::Held(h) => go(h.pix.width, h.pix.height, &h.pix.data, true),
            Pixels::Bitmap(b) => go(b.held.pix.width, b.held.pix.height, &b.held.pix.data, true),
            Pixels::Canvas(c) => {
                if let Some(h) = &c.borrow().held {
                    go(h.pix.width, h.pix.height, &h.pix.data, true);
                }
            }
            Pixels::Blank => {}
        }
    }
}

/// Something `drawImage` takes.
pub(super) struct Source {
    pixels: Pixels,
    /// Its size, in CSS pixels for an `<img>`.
    width: f64,
    height: f64,
    tainted: bool,
}

/// The image `v` stands for; `None` while it has nothing to draw (it is
/// still loading, or it is a video).
fn source_of(vm: &mut Vm, v: &Value, what: &str) -> Result<Option<Source>, Value> {
    let fail = |vm: &mut Vm, why: &str| {
        let msg = format!("Failed to execute '{what}: {why}");
        Err(dom_err(vm, "InvalidStateError", &msg))
    };
    let canvas = |c: CanvasRc| {
        let (w, h, tainted) = {
            let mut c = c.borrow_mut();
            webgl::pull(&mut c);
            (c.width, c.height, c.tainted)
        };
        let c = webgl::kept(&c).unwrap_or(c);
        Source {
            pixels: Pixels::Canvas(c),
            width: w as f64,
            height: h as f64,
            tainted,
        }
    };
    let found = if let Some(n) = node_of(vm, v) {
        let page = page_mut(vm);
        match page.doc.tag(n) {
            Some("img" | "image") => {
                let Some((key, density)) = page.img_nodes.get(&n) else {
                    return Ok(None);
                };
                match page.images.get(key) {
                    Some(Img::Loaded(r)) => Source {
                        width: r.width as f64 / *density as f64,
                        height: r.height as f64 / *density as f64,
                        tainted: !page.img_loads.is_clean(key),
                        pixels: Pixels::Raster(r.clone()),
                    },
                    Some(Img::Failed) => {
                        let why = "The HTMLImageElement provided is in the 'broken' state.";
                        return fail(vm, why);
                    }
                    _ => return Ok(None),
                }
            }
            Some("canvas") => match page.canvases.nodes.get(&n) {
                Some(c) => canvas(c.clone()),
                None => {
                    let (w, h) = canvas_size(&page.doc, n);
                    Source {
                        pixels: Pixels::Blank,
                        width: w as f64,
                        height: h as f64,
                        tainted: false,
                    }
                }
            },
            Some("video") => match page.media_picture(n) {
                Some((r, (w, h), tainted)) => Source {
                    pixels: Pixels::Raster(r),
                    width: w as f64,
                    height: h as f64,
                    tainted,
                },
                None => return Ok(None),
            },
            _ => return bad_source(vm, what),
        }
    } else if let Some(c) = host_ref::<OffscreenRef>(vm, v) {
        canvas(c.0.clone())
    } else if let Some(b) = host_ref::<BitmapRef>(vm, v) {
        let Some(b) = b.0.clone() else {
            return fail(vm, "The image source is detached.");
        };
        Source {
            width: b.held.pix.width as f64,
            height: b.held.pix.height as f64,
            tainted: b.tainted,
            pixels: Pixels::Bitmap(b),
        }
    } else {
        return bad_source(vm, what);
    };
    if found.width == 0.0 || found.height == 0.0 {
        let why = "The image argument is a canvas element with a width or height of 0.";
        return fail(vm, why);
    }
    Ok(Some(found))
}

fn bad_source<T>(vm: &mut Vm, what: &str) -> Result<T, Value> {
    vm.type_error(format!(
        "Failed to execute '{what}: The provided value is not of type '(CSSImageValue or HTMLCanvasElement or HTMLImageElement or HTMLVideoElement or ImageBitmap or OffscreenCanvas or SVGImageElement or VideoFrame)'."
    ))
}

impl Source {
    /// Draw the part `s` of the image into the rectangle `d` (both `x, y,
    /// w, h`) of `c`, under its transform.
    fn draw(mut self, fonts: &cs_font::FontDb, c: &CanvasRc, s: [f64; 4], d: [f64; 4]) {
        // a negative size only names the corners in another order
        let norm = |[x, y, w, h]: [f64; 4]| [x.min(x + w), y.min(y + h), w.abs(), h.abs()];
        let ([mut sx, mut sy, mut sw, mut sh], [mut dx, mut dy, mut dw, mut dh]) =
            (norm(s), norm(d));
        // the part outside the image is not drawn
        let clip = |s: &mut f64, sl: &mut f64, d: &mut f64, dl: &mut f64, max: f64| {
            let k = *dl / *sl;
            let (a, b) = (s.clamp(0.0, max), (*s + *sl).clamp(0.0, max));
            *d += (a - *s) * k;
            (*s, *sl, *dl) = (a, b - a, (b - a) * k);
        };
        clip(&mut sx, &mut sw, &mut dx, &mut dw, self.width);
        clip(&mut sy, &mut sh, &mut dy, &mut dh, self.height);
        let used = [sw, sh, dw, dh];
        if !used.iter().all(|v| *v > 0.0 && v.is_finite()) {
            return;
        }
        let (tf, smooth) = {
            let st = &c.borrow().state;
            (st.tf, st.smooth)
        };
        let Some(back) = tf.invert() else { return };
        // an SVG image is drawn at the size it is needed at
        if let Pixels::Raster(r) = &self.pixels {
            if let Some(svg) = &r.svg {
                let k = tf.max_scale();
                let size = |natural: f64, d: f64, s: f64| {
                    (natural * d / s * k).ceil().clamp(1.0, MAX_SVG_SIDE) as u32
                };
                let (w, h) = (size(self.width, dw, sw), size(self.height, dh, sh));
                let Some(r) = svg.render(fonts, w, h) else {
                    return;
                };
                self.pixels = Pixels::Raster(r);
            }
        }
        // a canvas drawn on itself: from a copy of the part
        if let Pixels::Canvas(from) = &self.pixels {
            if Rc::ptr_eq(from, c) {
                let part = Rect::new(
                    sx.floor() as i32,
                    sy.floor() as i32,
                    (sx + sw).ceil() as i32 - sx.floor() as i32,
                    (sy + sh).ceil() as i32 - sy.floor() as i32,
                );
                let held = {
                    let from = from.borrow();
                    let Some(h) = &from.held else { return };
                    let used = Rc::new(Cell::new(0));
                    cs_mem::check_grow(part.w as usize * part.h as usize * 4);
                    let pix = h.pix.crop(part);
                    used.set(pix.data.len());
                    Held { pix, used }
                };
                self.pixels = Pixels::Held(held);
                (self.width, self.height) = (part.w as f64, part.h as f64);
                (sx, sy) = (sx - sx.floor(), sy - sy.floor());
            }
        }
        let (w, h) = (self.width, self.height);
        let shape = quad(&tf, [dx, dy, dw, dh]);
        let mut c = c.borrow_mut();
        c.tainted |= self.tainted;
        // the device pixels this takes, for the effort to spend on each
        let (x0, y0, x1, y1) = tf.bounds_of((dx, dy, dx + dw, dy + dh));
        let clip = c.state.clip.rect;
        let area = (x1 - x0).min(clip.w as f64) * (y1 - y0).min(clip.h as f64);
        let samples = box_for(area as u64);
        self.pixels.with(&mut |img| {
            // image pixels per CSS pixel of the image
            let (kx, ky) = (img.width as f64 / w, img.height as f64 / h);
            let to_image = Tf {
                a: sw / dw * kx,
                b: 0.0,
                c: 0.0,
                d: sh / dh * ky,
                e: (sx - dx * sw / dw) * kx,
                f: (sy - dy * sh / dh) * ky,
            };
            let edge = |v: f64, max: u32| (v.max(0.0) as u32).min(max);
            let x0 = edge((sx * kx + 1e-6).floor(), img.width - 1);
            let y0 = edge((sy * ky + 1e-6).floor(), img.height - 1);
            let x1 = edge(((sx + sw) * kx - 1e-6).ceil(), img.width).max(x0 + 1);
            let y1 = edge(((sy + sh) * ky - 1e-6).ceil(), img.height).max(y0 + 1);
            let paint = ImagePaint {
                inverse: affine(&to_image.then_after(back)),
                source: [x0, y0, x1, y1],
                smooth,
                samples,
                ..img
            };
            c.draw(&shape, &paint);
        });
    }
}

/// A rectangle under a transform. One that keeps to the axes is exact.
pub(super) fn quad(t: &Tf, [x, y, w, h]: [f64; 4]) -> Shape {
    let p = |x: f64, y: f64| {
        let (x, y) = t.apply(x, y);
        (x as f32, y as f32)
    };
    let poly = vec![p(x, y), p(x + w, y), p(x + w, y + h), p(x, y + h)];
    Shape::Polys(vec![poly], cs_gfx::FillRule::NonZero)
}

/// `drawImage(image, dx, dy)`, `(…, dw, dh)` or `(…, sx, sy, sw, sh, dx, dy, dw, dh)`.
pub(super) fn draw_image(vm: &mut Vm, c: &Call) -> JsResult {
    let cv = ctx::this_canvas(vm, c)?;
    let what = "drawImage' on 'CanvasRenderingContext2D'";
    let n = c.args.len();
    if n < 3 {
        return ctx::too_few(vm, "drawImage", 3, n);
    }
    if !matches!(n, 3 | 5) && n < 9 {
        return vm.type_error(format!(
            "Failed to execute '{what}: Valid arities are: [3, 5, 9], but {n} arguments provided."
        ));
    }
    let mut v = [0.0; 8];
    let count = if n >= 9 { 8 } else { n - 1 };
    for (i, v) in v[..count].iter_mut().enumerate() {
        *v = arg_num(vm, c, i + 1)?;
    }
    let Some(src) = source_of(vm, &c.arg(0), what)? else {
        return Ok(Value::Undefined);
    };
    if !v.iter().all(|v| v.is_finite()) {
        return Ok(Value::Undefined);
    }
    let (w, h) = (src.width, src.height);
    let (s, d) = match count {
        2 => ([0.0, 0.0, w, h], [v[0], v[1], w, h]),
        4 => ([0.0, 0.0, w, h], [v[0], v[1], v[2], v[3]]),
        _ => ([v[0], v[1], v[2], v[3]], [v[4], v[5], v[6], v[7]]),
    };
    if ready(vm, &cv) {
        let fonts = ctx::fonts(vm);
        src.draw(&fonts, &cv, s, d);
        touched(vm, &cv);
    }
    Ok(Value::Undefined)
}

/// `ctxPattern(ctx, proto, image, repeat) -> CanvasPattern | null`.
pub(super) fn n_pattern(vm: &mut Vm, c: &Call) -> JsResult {
    let what = "createPattern' on 'CanvasRenderingContext2D'";
    let r = c.arg(3);
    let r = match r {
        Value::Null => String::new(),
        r => vm.to_string(&r)?.to_rust(),
    };
    let repeat = match r.as_str() {
        "" | "repeat" => (true, true),
        "repeat-x" => (true, false),
        "repeat-y" => (false, true),
        "no-repeat" => (false, false),
        _ => {
            let msg = format!("Failed to execute '{what}: The provided type ('{r}') is not one of 'repeat', 'no-repeat', 'repeat-x', or 'repeat-y'.");
            return Err(dom_err(vm, "SyntaxError", &msg));
        }
    };
    let Some(src) = source_of(vm, &c.arg(2), what)? else {
        return Ok(Value::Null);
    };
    let (w, h) = (src.width.round() as u32, src.height.round() as u32);
    let tainted = src.tainted;
    // the image as it is now, one image pixel per CSS pixel
    let image = match &src.pixels {
        Pixels::Raster(r) if r.svg.is_none() && (r.width, r.height) == (w, h) => {
            Pixels::Raster(r.clone())
        }
        Pixels::Bitmap(b) => Pixels::Bitmap(b.clone()),
        Pixels::Blank => Pixels::Blank,
        _ => match copy_of(vm, src, [0.0, 0.0, w as f64, h as f64], (w, h), false) {
            Some(held) => Pixels::Held(held),
            None => return Ok(Value::Null),
        },
    };
    let p = Pattern {
        image,
        repeat,
        tf: Cell::new(Tf::ID),
        tainted,
    };
    Ok(host_object(vm, &c.arg(1), Box::new(PatternRef(Rc::new(p)))))
}

/// `CanvasPattern.prototype.setTransform(matrix)`.
pub(super) fn pattern_set_transform(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(p) = host_ref::<PatternRef>(vm, &c.this) else {
        return vm.type_error("Illegal invocation");
    };
    let p = p.0.clone();
    if let Some(t) = ctx::matrix_arg(vm, &c.arg(0))? {
        p.tf.set(t);
    }
    Ok(Value::Undefined)
}

/// The part `s` of an image drawn on a bitmap of its own, `size` large.
fn copy_of(vm: &mut Vm, src: Source, s: [f64; 4], size: (u32, u32), flip: bool) -> Option<Held> {
    let used = page_mut(vm).canvases.used.clone();
    let c = Rc::new(RefCell::new(Canvas::new(None, size.0, size.1, used)));
    if !ready(vm, &c) {
        return None;
    }
    if flip {
        c.borrow_mut().state.tf = Tf {
            d: -1.0,
            f: size.1 as f64,
            ..Tf::ID
        };
    }
    let fonts = ctx::fonts(vm);
    // (outside the image the bitmap stays transparent)
    let d = [0.0, 0.0, size.0 as f64, size.1 as f64];
    src.draw(&fonts, &c, s, d);
    let held = c.borrow_mut().held.take();
    held
}

/// `bitmapOf(proto, source, kind, width, height, rect | null, dw, dh, flip,
/// plain) -> ImageBitmap | null`. `kind` 0: an image, canvas or bitmap; 1: RGBA
/// bytes, `width` by `height`; 2: the bytes of an image file. `dw` and `dh`
/// are 0 when not given. `null`: the source has nothing to draw.
pub(super) fn n_bitmap(vm: &mut Vm, c: &Call) -> JsResult {
    let what = "createImageBitmap' on 'Window'";
    let mut nums = [0.0; 5];
    for (v, i) in nums.iter_mut().zip([2, 3, 4, 6, 7]) {
        *v = arg_num(vm, c, i)?;
    }
    let [kind, iw, ih, dw, dh] = nums;
    let rect = match c.arg(5) {
        Value::Null => None,
        r => {
            let mut v = [0.0; 4];
            for (i, v) in v.iter_mut().enumerate() {
                let x = vm.get_elem(&r, &Value::Num(i as f64))?;
                *v = vm.to_number(&x)?;
            }
            Some(v)
        }
    };
    let flip = kelp::vm::truthy(&c.arg(8));
    let plain = kelp::vm::truthy(&c.arg(9));
    let raster = |width: u32, height: u32, rgba: Vec<u8>| Source {
        pixels: Pixels::Raster(Arc::new(Raster {
            width,
            height,
            rgba,
            svg: None,
            id: Default::default(),
        })),
        width: width as f64,
        height: height as f64,
        tainted: false,
    };
    let src = if kind == 0.0 {
        source_of(vm, &c.arg(1), what)?
    } else {
        let bytes = vm.buffer_source_bytes(&c.arg(1)).unwrap_or_default();
        if kind == 1.0 {
            let (w, h) = (iw as u32, ih as u32);
            (bytes.len() as u64 == w as u64 * h as u64 * 4).then(|| raster(w, h, bytes))
        } else {
            match cs_codec::decode_image(&bytes) {
                Ok(i) if i.width > 0 && i.height > 0 => Some(raster(i.width, i.height, i.data)),
                _ => {
                    let msg = "The source image could not be decoded.";
                    return Err(dom_err(vm, "InvalidStateError", msg));
                }
            }
        }
    };
    let Some(src) = src else {
        return Ok(Value::Null);
    };
    let s = rect.unwrap_or([0.0, 0.0, src.width, src.height]);
    let (sw, sh) = (s[2].abs(), s[3].abs());
    // one side given: the other keeps the shape
    let (w, h) = match (dw > 0.0, dh > 0.0) {
        (true, true) => (dw, dh),
        (true, false) => (dw, (sh * dw / sw).ceil()),
        (false, true) => ((sw * dh / sh).ceil(), dh),
        (false, false) => (sw, sh),
    };
    let size = (w.round() as u32, h.round() as u32);
    let tainted = src.tainted;
    // (what a bitmap has is as good as an image)
    let own = match &src.pixels {
        Pixels::Bitmap(b) => b.straight.as_ref().map(|s| Raster {
            width: b.held.pix.width,
            height: b.held.pix.height,
            rgba: s.clone(),
            svg: None,
            id: Default::default(),
        }),
        _ => None,
    };
    let own = own.map(|r| Pixels::Raster(Arc::new(r)));
    let straight = match own.as_ref().unwrap_or(&src.pixels) {
        Pixels::Raster(r)
            if plain
                && r.svg.is_none()
                && size == (r.width, r.height)
                && s == [0.0, 0.0, size.0 as f64, size.1 as f64]
                && r.rgba.chunks_exact(4).any(|p| p[3] < 255) =>
        {
            cs_mem::check_grow(r.rgba.len());
            let row = r.width as usize * 4;
            Some(match flip {
                true => r.rgba.chunks_exact(row).rev().flatten().copied().collect(),
                false => r.rgba.clone(),
            })
        }
        _ => None,
    };
    let Some(held) = copy_of(vm, src, s, size, flip) else {
        let msg = "The ImageBitmap could not be allocated.";
        return Err(dom_err(vm, "InvalidStateError", msg));
    };
    let b = Bitmap {
        held,
        tainted,
        plain,
        straight,
    };
    Ok(host_object(
        vm,
        &c.arg(0),
        Box::new(BitmapRef(Some(Rc::new(b)))),
    ))
}

/// `bitmapTake(proto, offscreen) -> ImageBitmap`: `transferToImageBitmap`.
pub(super) fn n_bitmap_take(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(cv) = canvas_arg(vm, &c.arg(1)) else {
        return Ok(Value::Null);
    };
    if !ready(vm, &cv) {
        let msg = "The ImageBitmap could not be allocated.";
        return Err(dom_err(vm, "InvalidStateError", msg));
    }
    let taken = {
        let mut cv = cv.borrow_mut();
        cv.dirty = true;
        if let Some(part) = &cv.gl {
            part.gl.borrow_mut().handed();
        }
        let tainted = cv.tainted;
        cv.held.take().map(|held| Bitmap {
            held,
            tainted,
            plain: false,
            straight: None,
        })
    };
    let b = BitmapRef(taken.map(Rc::new));
    Ok(host_object(vm, &c.arg(0), Box::new(b)))
}

fn bitmap_side(vm: &mut Vm, c: &Call, side: fn(&Pixmap) -> u32) -> JsResult {
    match host_ref::<BitmapRef>(vm, &c.this) {
        Some(b) => {
            let v = b.0.as_ref().map_or(0, |b| side(&b.held.pix));
            Ok(Value::Num(v as f64))
        }
        None => vm.type_error("Illegal invocation"),
    }
}

pub(super) fn bitmap_width(vm: &mut Vm, c: &Call) -> JsResult {
    bitmap_side(vm, c, |p| p.width)
}

pub(super) fn bitmap_height(vm: &mut Vm, c: &Call) -> JsResult {
    bitmap_side(vm, c, |p| p.height)
}

pub(super) fn bitmap_close(vm: &mut Vm, c: &Call) -> JsResult {
    let closed = c.this.as_obj().and_then(|o| {
        let Kind::Host(h) = &mut vm.heap.get_mut(o).kind else {
            return None;
        };
        h.as_any_mut().downcast_mut::<BitmapRef>()
    });
    match closed {
        Some(b) => {
            b.0 = None;
            Ok(Value::Undefined)
        }
        None => vm.type_error("Illegal invocation"),
    }
}

// ------------------------------------------------------------ pixels

/// An image as WebGL takes it: straight alpha, top row first.
pub(super) fn picture_of(vm: &mut Vm, v: &Value, name: &str) -> Result<Arg, Value> {
    let none = Arg::Image(0, 0, Vec::new(), false);
    // `ImageData`
    if node_of(vm, v).is_none()
        && host_ref::<BitmapRef>(vm, v).is_none()
        && host_ref::<OffscreenRef>(vm, v).is_none()
    {
        let data = vm.get_str(v, "data")?;
        if let Some(b) = vm.buffer_source_bytes(&data) {
            let w = vm.get_str(v, "width")?;
            let h = vm.get_str(v, "height")?;
            let (w, h) = (vm.to_number(&w)? as u32, vm.to_number(&h)? as u32);
            if b.len() as u64 == w as u64 * h as u64 * 4 {
                return Ok(Arg::Image(w, h, b, false));
            }
        }
    }
    let what = format!("{name}' on 'WebGLRenderingContext'");
    let Some(src) = source_of(vm, v, &what)? else {
        return Ok(none);
    };
    if src.tainted {
        return webgl::refuse(vm, name);
    }
    if let Pixels::Raster(r) = &src.pixels {
        if r.svg.is_none() {
            cs_mem::check_grow(r.rgba.len());
            return Ok(Arg::Image(r.width, r.height, r.rgba.clone(), false));
        }
    }
    // (a bitmap was turned and multiplied when it was made)
    let bitmap = matches!(src.pixels, Pixels::Bitmap(_));
    let (w, h) = (src.width.ceil() as u32, src.height.ceil() as u32);
    let copy = |pix: &Pixmap| {
        cs_mem::check_grow(pix.data.len());
        let mut out = vec![0; pix.data.len()];
        straight(&pix.data, &mut out);
        Arg::Image(pix.width, pix.height, out, bitmap)
    };
    match &src.pixels {
        Pixels::Bitmap(b) => {
            let pix = &b.held.pix;
            let as_is = match (&b.straight, b.plain) {
                (Some(s), _) => s,
                (None, false) => &pix.data,
                (None, true) => return Ok(copy(pix)),
            };
            cs_mem::check_grow(as_is.len());
            return Ok(Arg::Image(pix.width, pix.height, as_is.clone(), true));
        }
        Pixels::Canvas(c) => {
            if let Some(h) = &c.borrow().held {
                return Ok(copy(&h.pix));
            }
        }
        _ => {}
    }
    let all = [0.0, 0.0, src.width, src.height];
    Ok(copy_of(vm, src, all, (w, h), false).map_or(none, |h| copy(&h.pix)))
}

/// The canvas of a context, an `OffscreenCanvas` or a canvas element with
/// a context.
pub(super) fn canvas_arg(vm: &mut Vm, v: &Value) -> Option<CanvasRc> {
    let c = find_canvas(vm, v)?;
    webgl::pull(&mut c.borrow_mut());
    Some(c)
}

fn find_canvas(vm: &mut Vm, v: &Value) -> Option<CanvasRc> {
    if let Some(c) = host_ref::<CtxRef>(vm, v) {
        return Some(c.0.clone());
    }
    if let Some(c) = host_ref::<OffscreenRef>(vm, v) {
        return Some(c.0.clone());
    }
    let n = node_of(vm, v)?;
    page_mut(vm).canvases.nodes.get(&n).cloned()
}

fn check_clean(vm: &mut Vm, c: &CanvasRc, what: &str) -> Result<(), Value> {
    if !c.borrow().tainted {
        return Ok(());
    }
    let msg = format!("Failed to execute {what}");
    Err(dom_err(vm, "SecurityError", &msg))
}

/// `ctxRead(ctx, x, y, w, h) -> Uint8ClampedArray` (whole numbers, `w` and
/// `h` positive).
pub(super) fn n_read(vm: &mut Vm, c: &Call) -> JsResult {
    let mut v = [0.0; 4];
    for (i, v) in v.iter_mut().enumerate() {
        *v = arg_num(vm, c, i + 1)?;
    }
    let Some(cv) = canvas_arg(vm, &c.arg(0)) else {
        return vm.type_error("Illegal invocation");
    };
    let what = "'getImageData' on 'CanvasRenderingContext2D': The canvas has been tainted by cross-origin data.";
    check_clean(vm, &cv, what)?;
    if !(v[2] >= 1.0 && v[3] >= 1.0 && v[2] * v[3] <= MAX_PIXELS as f64) {
        return vm.throw(
            ErrKind::Range,
            "Failed to execute 'getImageData' on 'CanvasRenderingContext2D': Out of memory at ImageData creation",
        );
    }
    let at = |v: f64| v.clamp(-1e9, 1e9) as i32;
    let r = Rect::new(at(v[0]), at(v[1]), at(v[2]), at(v[3]));
    cs_mem::check_grow(r.w as usize * r.h as usize * 4);
    let mut out = match &cv.borrow().held {
        Some(h) => h.pix.crop(r).data,
        None => vec![0; r.w as usize * r.h as usize * 4],
    };
    for p in out.chunks_exact_mut(4) {
        let q = unpremul([p[0], p[1], p[2], p[3]]);
        p.copy_from_slice(&q);
    }
    let n = out.len();
    let buf = vm.new_array_buffer_from(out)?;
    let proto = vm.ta_proto(TaKind::Uint8Clamped);
    Ok(Value::Obj(vm.new_typed_array(
        TaKind::Uint8Clamped,
        proto,
        buf,
        0,
        Some(n),
    )))
}

/// `ctxWrite(ctx, data, w, h, dx, dy, x, y, dw, dh)`: put the part `x, y,
/// dw, dh` of an `ImageData`'s pixels on the canvas.
pub(super) fn n_write(vm: &mut Vm, c: &Call) -> JsResult {
    let mut v = [0.0; 8];
    for (i, v) in v.iter_mut().enumerate() {
        *v = arg_num(vm, c, i + 2)?;
    }
    let Some(cv) = canvas_arg(vm, &c.arg(0)) else {
        return vm.type_error("Illegal invocation");
    };
    let Some(mut data) = vm.buffer_source_bytes(&c.arg(1)) else {
        return vm.type_error("Illegal invocation");
    };
    let (w, h) = (v[0] as u32, v[1] as u32);
    if data.len() as u64 != w as u64 * h as u64 * 4 || !ready(vm, &cv) {
        return Ok(Value::Undefined);
    }
    for p in data.chunks_exact_mut(4) {
        let q = premul([p[0], p[1], p[2], p[3]]);
        p.copy_from_slice(&q);
    }
    let i = |v: f64| v.clamp(-1e9, 1e9) as i32;
    let at = Rect::new(i(v[2]), i(v[3]), w as i32, h as i32);
    let only = Rect::new(
        at.x.saturating_add(i(v[4])),
        at.y.saturating_add(i(v[5])),
        i(v[6]),
        i(v[7]),
    );
    let src = Pixmap {
        width: w,
        height: h,
        data,
    };
    {
        let mut cv = cv.borrow_mut();
        let opaque = !cv.alpha;
        if let Some(held) = &mut cv.held {
            held.pix.put(&src, at, Some(only));
            if opaque {
                held.pix.make_opaque(only);
            }
        }
    }
    touched(vm, &cv);
    Ok(Value::Undefined)
}

/// `canvasPng(canvas, what) -> Uint8Array | null` (null: no pixels). The
/// bytes of a PNG file, the one format canvases are saved as.
pub(super) fn n_png(vm: &mut Vm, c: &Call) -> JsResult {
    let what = vm.to_string(&c.arg(1))?.to_rust();
    let (w, h, held) = match canvas_arg(vm, &c.arg(0)) {
        Some(cv) => {
            check_clean(vm, &cv, &what)?;
            let cv = webgl::kept(&cv).unwrap_or(cv);
            let cv = cv.borrow();
            (
                cv.width,
                cv.height,
                cv.held.as_ref().map(|h| h.pix.data.clone()),
            )
        }
        None => match node_of(vm, &c.arg(0)) {
            Some(n) => {
                let (w, h) = canvas_size(&page_mut(vm).doc, n);
                (w, h, None)
            }
            None => return vm.type_error("Illegal invocation"),
        },
    };
    if !fits(w, h) {
        return Ok(Value::Null);
    }
    let size = w as usize * h as usize * 4;
    cs_mem::check_grow(size * 2);
    let mut rgba = vec![0; size];
    if let Some(p) = &held {
        straight(p, &mut rgba);
    }
    // large pictures are packed quickly rather than well
    let small = size <= 1 << 22;
    let opts = EncodeOptions {
        level: if small { 6 } else { 1 },
        filter: if small {
            FilterStrategy::Adaptive
        } else {
            FilterStrategy::Fast
        },
        alpha: rgba.chunks_exact(4).any(|p| p[3] != 255),
    };
    let png = encode_rgba(w, h, &rgba, opts);
    Ok(Value::Obj(vm.new_uint8_array(png)?))
}

/// `offscreen(proto, w, h) -> OffscreenCanvas`.
pub(super) fn n_offscreen(vm: &mut Vm, c: &Call) -> JsResult {
    let (w, h) = (arg_num(vm, c, 1)? as u32, arg_num(vm, c, 2)? as u32);
    let used = host(vm)
        .page
        .as_ref()
        .map(|p| p.canvases.used.clone())
        .unwrap_or_default();
    let cv = Canvas::new(None, w, h, used);
    let o = OffscreenRef(Rc::new(RefCell::new(cv)));
    Ok(host_object(vm, &c.arg(0), Box::new(o)))
}

/// `offscreenSize(offscreen[, w, h]) -> [w, h]`: set and get.
pub(super) fn n_offscreen_size(vm: &mut Vm, c: &Call) -> JsResult {
    let set = if c.args.len() > 1 {
        Some((arg_num(vm, c, 1)? as u32, arg_num(vm, c, 2)? as u32))
    } else {
        None
    };
    let Some(o) = host_ref::<OffscreenRef>(vm, &c.arg(0)) else {
        return vm.type_error("Illegal invocation");
    };
    let cv = o.0.clone();
    if let Some((w, h)) = set {
        cv.borrow_mut().resize(w, h);
    }
    let (w, h) = (cv.borrow().width, cv.borrow().height);
    Ok(crate::js::natives::nums(vm, &[w as f64, h as f64]))
}
