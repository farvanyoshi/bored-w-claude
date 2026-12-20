//! SVG drawing: the scenes cs-layout builds (inline `<svg>`), and SVG
//! documents used as images (`<img src=x.svg>`, `background-image`,
//! `data:image/svg+xml` URLs).
//!
//! An [`SvgImage`] holds the parsed and styled document; it is drawn by
//! building its scene at the size it is drawn at (in device pixels) and
//! rasterizing that, so it stays sharp at any zoom. The last few
//! renderings are cached. Images are static: scripts do not run, external
//! resources (other images, fonts, stylesheets) are not fetched, and
//! `:hover` and animations do not apply.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use cs_api::Frame;
use cs_css::{Cascade, ElementState, MediaContext, StyleMap};
use cs_dom::{Document, Namespace, NodeId};
use cs_font::FontDb;
use cs_gfx::raster::Mask;
use cs_gfx::{Canvas, Color, FillRule, Shader};
use cs_layout::svg::{server, SvgFill, SvgScene};

use crate::Raster;

/// SVG files larger than this are not parsed.
pub const MAX_SVG_BYTES: usize = 8 << 20;
/// Pixels one rendering may have; a larger one is drawn at this size and
/// scaled up.
pub const MAX_RENDER_PIXELS: u64 = 4 << 20;
/// Raster work one scene may cost when drawn: for each item and clip path,
/// the visible area of its bounds plus the rows each of its edges crosses.
/// Items past it are not drawn (thousands of screen-sized layers, or
/// hundreds of thousands of edges each crossing the whole height).
pub const MAX_SCENE_WORK: u64 = 64 << 20;
/// Renderings kept per image.
const CACHE: usize = 4;

type DevPolys = Vec<Vec<(f32, f32)>>;

/// The raster work of `polys` inside `clip` (see [`MAX_SCENE_WORK`]).
fn work_of(polys: &DevPolys, clip: cs_api::Rect) -> u64 {
    let (cy0, cy1) = (clip.y as f32, clip.bottom() as f32);
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    let mut rows = 0u64;
    for p in polys {
        for (i, &(x, y)) in p.iter().enumerate() {
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            let (_, ny) = p[(i + 1) % p.len()];
            let (a, b) = (y.min(ny).max(cy0), y.max(ny).min(cy1));
            rows += (b - a).max(0.0) as u64 + 1;
        }
    }
    let w = (x1.min(clip.right() as f32) - x0.max(clip.x as f32)).max(0.0) as u64 + 1;
    let h = (y1.min(cy1) - y0.max(cy0)).max(0.0) as u64 + 1;
    rows.saturating_add(w.saturating_mul(h))
}

/// Draw `scene` with its content box's top left at `(ox, oy)` device
/// pixels, `k` device pixels per CSS px, every colour's alpha multiplied
/// by `alpha` (at most [`MAX_SCENE_WORK`] of raster work). A clip path's
/// mask is computed once and shared by the items it clips.
pub fn draw_scene(canvas: &mut Canvas, scene: &SvgScene, ox: f32, oy: f32, k: f32, alpha: f32) {
    let clip = canvas.clip();
    let mut work = 0u64;
    let dev = |p: &Vec<(f32, f32)>| -> Vec<(f32, f32)> {
        p.iter().map(|&(x, y)| (ox + x * k, oy + y * k)).collect()
    };
    let rule = |evenodd: bool| {
        if evenodd {
            FillRule::EvenOdd
        } else {
            FillRule::NonZero
        }
    };
    let fade = |c: cs_css::Color| {
        Color::rgba(
            c.r,
            c.g,
            c.b,
            (c.a as f32 * alpha).round().clamp(0.0, 255.0) as u8,
        )
    };
    // clip masks by clip path (its address)
    let mut masks: HashMap<usize, Option<Mask>> = HashMap::new();
    for item in &scene.items {
        let polys: DevPolys = item.polys.iter().map(dev).collect();
        work = work.saturating_add(work_of(&polys, clip));
        for c in &item.clips {
            let key = Arc::as_ptr(c) as usize;
            if masks.contains_key(&key) {
                continue;
            }
            let parts: Vec<(DevPolys, FillRule)> = c
                .parts
                .iter()
                .map(|(ps, eo)| (ps.iter().map(dev).collect::<DevPolys>(), rule(*eo)))
                .collect();
            for (p, _) in &parts {
                work = work.saturating_add(work_of(p, clip));
            }
            if work > MAX_SCENE_WORK {
                break;
            }
            masks.insert(key, canvas.clip_mask(&parts));
        }
        if work > MAX_SCENE_WORK {
            break;
        }
        let mut clip_refs: Vec<&Mask> = Vec::with_capacity(item.clips.len());
        let mut hidden = false;
        for c in &item.clips {
            match masks.get(&(Arc::as_ptr(c) as usize)) {
                Some(Some(m)) => clip_refs.push(m),
                _ => hidden = true, // a clip path that covers nothing
            }
        }
        if hidden {
            continue;
        }
        match &item.paint {
            SvgFill::Solid(c) => {
                canvas.fill_path(
                    &polys,
                    rule(item.evenodd),
                    &Shader::Solid(fade(*c)),
                    &clip_refs,
                );
            }
            SvgFill::Gradient(g) => {
                // device pixel -> content box -> gradient space
                let Some(inv) = g.tf.invert() else { continue };
                let stops: Vec<(f32, Color)> = g.stops.iter().map(|&(o, c)| (o, fade(c))).collect();
                let f = |x: f32, y: f32| {
                    let (cx, cy) = (((x - ox) / k) as f64, ((y - oy) / k) as f64);
                    let (gx, gy) = inv.apply(cx, cy);
                    let t = server::spread(server::offset_at(&g.shape, gx, gy), g.spread);
                    cs_gfx::sample_stops(&stops, t as f32)
                };
                canvas.fill_path(
                    &polys,
                    rule(item.evenodd),
                    &Shader::Function(&f),
                    &clip_refs,
                );
            }
        }
    }
}

/// A parsed, styled SVG document used as an image.
pub struct SvgImage {
    doc: Document,
    styles: StyleMap,
    root: NodeId,
    /// The intrinsic size in CSS px.
    pub width: f32,
    pub height: f32,
    /// The `viewBox` used when the root has none (its own size).
    default_view_box: (f64, f64, f64, f64),
    cache: Mutex<Vec<((u32, u32), Arc<Raster>)>>,
}

impl std::fmt::Debug for SvgImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SvgImage({}x{})", self.width, self.height)
    }
}

/// An absolute length of the root's `width`/`height` (percentages and
/// `auto` give none).
fn abs_length(v: &str) -> Option<f64> {
    let v = v.trim();
    if v.ends_with('%') {
        return None;
    }
    let (n, rest) = cs_layout::svg::path::number_prefix(v)?;
    let k = match rest.trim().to_ascii_lowercase().as_str() {
        "" | "px" => 1.0,
        "pt" => 4.0 / 3.0,
        "pc" => 16.0,
        "mm" => 96.0 / 25.4,
        "cm" => 96.0 / 2.54,
        "in" => 96.0,
        "em" | "rem" => 16.0,
        "ex" => 8.0,
        _ => return None,
    };
    let r = n * k;
    (r.is_finite() && r > 0.0).then_some(r.min(1.0e5))
}

impl SvgImage {
    /// Parse an SVG file; `None` when it is not one (no `svg` root).
    pub fn parse(bytes: &[u8]) -> Option<SvgImage> {
        if bytes.len() > MAX_SVG_BYTES {
            return None;
        }
        let text = String::from_utf8_lossy(bytes);
        Self::from_document(cs_html::xml::parse(&text))
    }

    /// Style a parsed SVG document (its `<style>` elements apply).
    pub fn from_document(doc: Document) -> Option<SvgImage> {
        let root = doc.document_element()?;
        let e = doc.element(root)?;
        if e.ns != Namespace::Svg || e.name != "svg" {
            return None;
        }
        // intrinsic size: width and height, or what the viewBox ratio
        // gives; 300x150 without either
        let w = e.attr("width").and_then(abs_length);
        let h = e.attr("height").and_then(abs_length);
        let vb = e
            .attr("viewBox")
            .map(|v| cs_layout::svg::path::number_list(v, 5))
            .and_then(|n| match n.as_slice() {
                &[x, y, w, h] if w > 0.0 && h > 0.0 => Some((x, y, w, h)),
                _ => None,
            });
        let ratio = vb.map(|v| v.2 / v.3);
        let (w, h) = match (w, h, ratio) {
            (Some(w), Some(h), _) => (w, h),
            (Some(w), None, Some(r)) => (w, w / r),
            (None, Some(h), Some(r)) => (h * r, h),
            (Some(w), None, None) => (w, 150.0),
            (None, Some(h), None) => (300.0, h),
            (None, None, Some(r)) => (300.0, 300.0 / r),
            (None, None, None) => (300.0, 150.0),
        };
        let (w, h) = (w.clamp(1.0, 1.0e5), h.clamp(1.0, 1.0e5));
        let media = MediaContext {
            width: w as f32,
            height: h as f32,
            dpr: 1.0,
            dark: false,
        };
        let mut cascade = Cascade::new();
        for n in doc.descendants(cs_dom::ROOT) {
            if doc
                .element(n)
                .is_some_and(|e| e.name == "style" && e.ns == Namespace::Svg)
            {
                // no external resources: @import and url() go nowhere
                cascade.add_author_sheet(&doc.text_content(n), &|_| String::new(), &media);
            }
        }
        let styles = cascade.compute(&doc, &media, &ElementState::default());
        Some(SvgImage {
            doc,
            styles,
            root,
            width: w as f32,
            height: h as f32,
            default_view_box: (0.0, 0.0, w, h),
            cache: Mutex::new(Vec::new()),
        })
    }

    /// The image drawn `w` by `h` device pixels (at most
    /// [`MAX_RENDER_PIXELS`]: a larger size is drawn smaller, keeping its
    /// shape). `None` for an empty size.
    pub fn render(&self, fonts: &FontDb, w: u32, h: u32) -> Option<Arc<Raster>> {
        if w == 0 || h == 0 {
            return None;
        }
        let (mut w, mut h) = (w, h);
        let px = w as u64 * h as u64;
        if px > MAX_RENDER_PIXELS {
            let k = (MAX_RENDER_PIXELS as f64 / px as f64).sqrt();
            w = ((w as f64 * k) as u32).max(1);
            h = ((h as f64 * k) as u32).max(1);
        }
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((_, r)) = cache.iter().find(|(s, _)| *s == (w, h)) {
            return Some(r.clone());
        }
        cs_mem::check_grow((w as usize * h as usize).saturating_mul(4));
        let (scene, _) = cs_layout::svg::build_with(
            &self.doc,
            &self.styles,
            fonts,
            self.root,
            w as f32,
            h as f32,
            Some(self.default_view_box),
        );
        let mut frame = Frame::filled(w, h, [0, 0, 0, 0]);
        draw_scene(&mut Canvas::new(&mut frame), &scene, 0.0, 0.0, 1.0, 1.0);
        let r = Arc::new(Raster {
            width: w,
            height: h,
            rgba: unpremultiply(frame.pixels),
            svg: None,
        });
        if cache.len() >= CACHE {
            cache.remove(0);
        }
        cache.push(((w, h), r.clone()));
        Some(r)
    }
}

/// The canvas blends straight-alpha colours over the frame as if it were
/// opaque. Starting from transparent black, a pixel ends with colour
/// channels that are premultiplied by its alpha; images are straight.
fn unpremultiply(mut px: Vec<u8>) -> Vec<u8> {
    for p in px.chunks_exact_mut(4) {
        let a = p[3] as u32;
        if a == 0 {
            p[0] = 0;
            p[1] = 0;
            p[2] = 0;
        } else if a < 255 {
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    px
}

#[cfg(test)]
mod tests {
    use super::*;
    use cs_layout::svg::SvgItem;

    #[test]
    fn scene_work_is_bounded() {
        // 100 opaque 2000x2000 squares on a 2000x2000 canvas, item i in
        // rgb(i, 0, 0). Each costs 4,004 edge rows (1 + 2001 + 1 + 2001)
        // plus 2001 x 2001 of area: 4,008,005. 64 Mi = 67,108,864 holds
        // 16 of them (64,128,080); the 17th would pass it, so the last
        // drawn is item 15.
        let sq = vec![(0.0, 0.0), (2000.0, 0.0), (2000.0, 2000.0), (0.0, 2000.0)];
        let scene = SvgScene {
            width: 2000.0,
            height: 2000.0,
            clip: false,
            items: (0..100)
                .map(|i| SvgItem {
                    polys: vec![sq.clone()],
                    evenodd: false,
                    paint: SvgFill::Solid(cs_css::Color::rgb(i, 0, 0)),
                    clips: Vec::new(),
                })
                .collect(),
        };
        let mut f = Frame::filled(2000, 2000, [255, 255, 255, 255]);
        draw_scene(&mut Canvas::new(&mut f), &scene, 0.0, 0.0, 1.0, 1.0);
        assert_eq!(&f.pixels[..4], &[15, 0, 0, 255]);
    }

    #[test]
    fn a_shared_clip_path_and_transparency() {
        // two items share one clip path (the left half); drawn on a
        // transparent frame, the rendering keeps its alpha
        let clip = Arc::new(cs_layout::svg::SvgClip {
            parts: vec![(
                vec![vec![(0.0, 0.0), (2.0, 0.0), (2.0, 2.0), (0.0, 2.0)]],
                false,
            )],
        });
        let item = |c: cs_css::Color| SvgItem {
            polys: vec![vec![(0.0, 0.0), (4.0, 0.0), (4.0, 2.0), (0.0, 2.0)]],
            evenodd: false,
            paint: SvgFill::Solid(c),
            clips: vec![clip.clone()],
        };
        let scene = SvgScene {
            width: 4.0,
            height: 2.0,
            clip: false,
            items: vec![
                item(cs_css::Color::rgb(0, 0, 255)),
                item(cs_css::Color {
                    a: 128,
                    ..cs_css::Color::rgb(255, 0, 0)
                }),
            ],
        };
        let mut f = Frame::filled(4, 2, [0, 0, 0, 0]);
        draw_scene(&mut Canvas::new(&mut f), &scene, 0.0, 0.0, 1.0, 1.0);
        let px = unpremultiply(f.pixels);
        // half red over blue: (128 * 255 + 127 * 0) / 255 = 128 red, 127 blue
        assert_eq!(&px[..4], &[128, 0, 127, 255]);
        assert_eq!(&px[8..12], &[0, 0, 0, 0], "clipped away: transparent");
        // half red alone on transparent: alpha 128, colour straight again
        let mut f = Frame::filled(4, 2, [0, 0, 0, 0]);
        let red = SvgScene {
            items: vec![item(cs_css::Color {
                a: 128,
                ..cs_css::Color::rgb(255, 0, 0)
            })],
            ..scene
        };
        draw_scene(&mut Canvas::new(&mut f), &red, 0.0, 0.0, 1.0, 1.0);
        assert_eq!(&unpremultiply(f.pixels)[..4], &[255, 0, 0, 128]);
    }
}
