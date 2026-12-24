//! SVG paints drawn from other pixels: `<pattern>` tiles and `<image>`
//! rasters. Work package 1.
//!
//! Each fills `polys` (device pixels, already clipped by `clips`) through
//! [`Canvas::fill_path`] with a [`cs_gfx::Shader::Function`] and returns
//! the raster work it spent beyond the fill itself (a tile's rendering),
//! which the caller adds to the scene's budget.

use std::sync::Arc;

use cs_api::Rect;
use cs_font::GlyphBitmap;
use cs_gfx::canvas2d::unpremul;
use cs_gfx::raster::Mask;
use cs_gfx::{Canvas, Color, FillRule, Layer, Shader};
use cs_layout::svg::transform::{viewbox_transform, Tf};
use cs_layout::svg::{SvgImageRef, SvgPattern};

use crate::svg_image::{work_of, DevPolys, SceneDraw, MAX_RENDER_PIXELS};
use crate::Raster;

/// The pixels of a colour glyph.
pub fn glyph(g: &GlyphBitmap, text: [u8; 3]) -> Option<Arc<Raster>> {
    let px = (0..g.coverage.len()).map_while(|i| g.color_at(i, text));
    Some(Arc::new(Raster {
        width: g.width,
        height: g.height,
        rgba: px.flat_map(unpremul).collect(),
        svg: None,
        id: Default::default(),
    }))
}

/// The device-space map of a content-box space `tf`.
fn to_device(d: &SceneDraw, tf: Tf) -> Tf {
    let (k, ox, oy) = (d.k as f64, d.ox as f64, d.oy as f64);
    Tf {
        a: k,
        b: 0.0,
        c: 0.0,
        d: k,
        e: ox,
        f: oy,
    }
    .then_after(tf)
}

/// Bilinear sample of the RGBA8 image `px` (`w` by `h`) at the texel
/// position `(s, t)` (texel centres at half integers shifted by -0.5: the
/// caller subtracts it), as premultiplied floats. `wrap` repeats the
/// image, else the edge texels extend; `straight` is for straight-alpha
/// pixels.
fn bilinear(px: &[u8], w: usize, h: usize, s: f64, t: f64, wrap: bool, straight: bool) -> [f32; 4] {
    let (x0, y0) = (s.floor(), t.floor());
    let (fx, fy) = ((s - x0) as f32, (t - y0) as f32);
    let idx = |v: f64, n: usize| {
        if wrap {
            (v as i64).rem_euclid(n as i64) as usize
        } else {
            (v.max(0.0) as usize).min(n - 1)
        }
    };
    let (xa, xb) = (idx(x0, w), idx(x0 + 1.0, w));
    let (ya, yb) = (idx(y0, h), idx(y0 + 1.0, h));
    let tex = |x: usize, y: usize| {
        let p = &px[(y * w + x) * 4..][..4];
        let a = p[3] as f32;
        if straight {
            [
                p[0] as f32 * a / 255.0,
                p[1] as f32 * a / 255.0,
                p[2] as f32 * a / 255.0,
                a,
            ]
        } else {
            [p[0] as f32, p[1] as f32, p[2] as f32, a]
        }
    };
    let (a, b, c, d) = (tex(xa, ya), tex(xb, ya), tex(xa, yb), tex(xb, yb));
    let mut out = [0.0; 4];
    for i in 0..4 {
        let top = a[i] + (b[i] - a[i]) * fx;
        let bot = c[i] + (d[i] - c[i]) * fx;
        out[i] = top + (bot - top) * fy;
    }
    out
}

/// A premultiplied sample as a straight colour, its alpha times `k`.
fn straight(p: [f32; 4], k: f32) -> Color {
    if p[3] < 0.5 {
        return Color::rgba(0, 0, 0, 0);
    }
    let c = |v: f32| (v * 255.0 / p[3]).round().clamp(0.0, 255.0) as u8;
    Color::rgba(
        c(p[0]),
        c(p[1]),
        c(p[2]),
        (p[3] * k).round().clamp(0.0, 255.0) as u8,
    )
}

/// Fill `polys` with the pattern `p`: render one tile of `p.content` at the
/// device resolution of `d` (through `p.tf`) into a [`cs_gfx::Layer`],
/// then sample it, repeated, for each pixel. The tile is `p.tile` in
/// pattern space, and `p.content` is in tile space (origin at the tile's
/// corner). A tile past [`MAX_RENDER_PIXELS`] is rendered smaller.
pub fn fill_pattern(
    d: &SceneDraw,
    canvas: &mut Canvas,
    polys: &DevPolys,
    rule: FillRule,
    p: &SvgPattern,
    clips: &[&Mask],
) -> u64 {
    let (tx, ty, tw, th) = p.tile;
    let m = to_device(d, p.tf);
    let Some(inv) = m.invert() else { return 0 };
    let k0 = m.a.hypot(m.b).max(m.c.hypot(m.d));
    if d.over_budget() || !(k0.is_finite() && k0 > 0.0 && tw > 0.0 && th > 0.0) {
        return 0;
    }
    // the tile's size in pixels: about one per device pixel
    let size = |k: f64| ((tw * k).round().max(1.0), (th * k).round().max(1.0));
    // (a tile under one pixel is rendered up to one, its average)
    let (mut kr, cap) = (k0.max(1.0 / tw).max(1.0 / th), MAX_RENDER_PIXELS as f64);
    let (mut w, mut h) = size(kr);
    if w * h > cap {
        kr *= (cap / (w * h)).sqrt();
        (w, h) = size(kr);
    }
    let Some(mut layer) = Layer::new(Rect::new(0, 0, w as i32, h as i32)) else {
        return 0;
    };
    let mut td = d.other(&p.content);
    (td.ox, td.oy, td.k, td.alpha) = (0.0, 0.0, kr as f32, 1.0);
    let before = td.work;
    {
        let mut cv = layer.canvas();
        td.draw_range(&mut cv, 0, p.content.items.len(), 0);
    }
    let spent = td.work - before + (w * h) as u64;
    let (iw, ih) = (w as usize, h as usize);
    let (px, k) = (&layer.frame.pixels, d.alpha);
    let f = |x: f32, y: f32| {
        let (u, v) = inv.apply(x as f64, y as f64);
        let s = (u - tx).rem_euclid(tw) * w / tw - 0.5;
        let t = (v - ty).rem_euclid(th) * h / th - 0.5;
        straight(bilinear(px, iw, ih, s, t, true, false), k)
    };
    canvas.fill_path(polys, rule, &Shader::Function(&f), clips);
    spent
}

/// Fill `polys` (the `<image>` viewport) with `raster` placed by
/// `img.par` in `img.viewport`, through `img.tf`. `None` (not loaded, or
/// an SVG image, which has no pixels here): nothing. A viewport side of 0
/// is `auto`: sized from the raster (keeping its ratio when the other side
/// is given), and `polys`, a placeholder, is replaced by the viewport.
pub fn fill_image(
    d: &SceneDraw,
    canvas: &mut Canvas,
    polys: &DevPolys,
    rule: FillRule,
    img: &SvgImageRef,
    raster: Option<&Raster>,
    clips: &[&Mask],
) -> u64 {
    let Some(r) = raster else { return 0 };
    let (iw, ih) = (r.width as usize, r.height as usize);
    if iw == 0 || ih == 0 || r.rgba.len() != iw * ih * 4 {
        return 0;
    }
    let (vx, vy, mut vw, mut vh) = img.viewport;
    let (rw, rh) = (iw as f64, ih as f64);
    let auto = !(vw > 0.0 && vh > 0.0);
    if auto {
        (vw, vh) = match (vw > 0.0, vh > 0.0) {
            (true, _) => (vw, vw * rh / rw),
            (_, true) => (vh * rw / rh, vh),
            _ => (rw, rh),
        };
    }
    let space =
        Tf::translate(vx, vy).then_after(viewbox_transform((0.0, 0.0, rw, rh), &img.par, vw, vh));
    let Some(inv) = to_device(d, img.tf.then_after(space)).invert() else {
        return 0;
    };
    let mut spent = 0;
    let placed;
    let polys = if auto {
        let c = |x: f64, y: f64| {
            let (x, y) = img.tf.apply(x, y);
            (x as f32, y as f32)
        };
        let quad = vec![
            c(vx, vy),
            c(vx + vw, vy),
            c(vx + vw, vy + vh),
            c(vx, vy + vh),
        ];
        placed = d.dev(&[quad]);
        spent = work_of(&placed, canvas.clip());
        &placed
    } else {
        polys
    };
    let (k, nearest) = (img.opacity * d.alpha, img.pixelated);
    let f = |x: f32, y: f32| {
        let (u, v) = inv.apply(x as f64, y as f64);
        if !(u >= 0.0 && u <= rw && v >= 0.0 && v <= rh) {
            return Color::rgba(0, 0, 0, 0);
        }
        let (s, t) = if nearest {
            (u.floor(), v.floor())
        } else {
            (u - 0.5, v - 0.5)
        };
        straight(bilinear(&r.rgba, iw, ih, s, t, false, true), k)
    };
    canvas.fill_path(polys, rule, &Shader::Function(&f), clips);
    spent
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, OnceLock};

    use cs_api::Frame;
    use cs_css::{Cascade, ElementState, MediaContext};
    use cs_font::FontDb;
    use cs_layout::svg::build;

    use super::*;
    use crate::svg_image::draw_scene_with;

    fn fonts() -> &'static FontDb {
        static DB: OnceLock<FontDb> = OnceLock::new();
        DB.get_or_init(FontDb::reference)
    }

    /// The last `<svg>` of `markup` drawn `w` by `h` on white, 1 px per px,
    /// with `image` as the raster of every `<image>`.
    fn render(markup: &str, w: u32, h: u32, image: Option<Raster>) -> Frame {
        let doc = cs_html::parse_document(&format!("<body>{markup}"), false);
        let ctx = MediaContext {
            width: 800.0,
            height: 600.0,
            dpr: 1.0,
            dark: false,
        };
        let styles = Cascade::new().compute(&doc, &ctx, &ElementState::default());
        let root = doc
            .descendants(cs_dom::ROOT)
            .filter(|&n| doc.tag(n) == Some("svg"))
            .last()
            .expect("an svg");
        let (scene, _) = build(&doc, &styles, fonts(), root, w as f32, h as f32);
        let mut f = Frame::filled(w, h, [255, 255, 255, 255]);
        let image = image.map(Arc::new);
        draw_scene_with(
            &mut Canvas::new(&mut f),
            &scene,
            0.0,
            0.0,
            1.0,
            1.0,
            &|_| image.clone(),
        );
        f
    }

    fn px(f: &Frame, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * f.width + x) * 4) as usize;
        [f.pixels[i], f.pixels[i + 1], f.pixels[i + 2]]
    }

    const WHITE: [u8; 3] = [255; 3];
    const RED: [u8; 3] = [255, 0, 0];
    const BLUE: [u8; 3] = [0, 0, 255];

    fn raster(w: u32, h: u32, rgba: &[u8]) -> Raster {
        Raster {
            width: w,
            height: h,
            rgba: rgba.to_vec(),
            svg: None,
            id: Default::default(),
        }
    }

    #[test]
    fn a_user_space_pattern_repeats_its_tile() {
        let f = render(
            "<svg width=20 height=20><defs><pattern id=p width=10 height=10 patternUnits=userSpaceOnUse>\
             <rect width=5 height=10 fill=blue></pattern></defs>\
             <rect width=20 height=20 fill='url(#p)'></svg>",
            20,
            20,
            None,
        );
        assert_eq!(px(&f, 2, 5), BLUE);
        assert_eq!(px(&f, 12, 5), BLUE);
        assert_eq!(px(&f, 7, 5), WHITE);
        assert_eq!(px(&f, 17, 5), WHITE);
        assert_eq!(px(&f, 12, 19), BLUE, "tiles repeat down too");
    }

    #[test]
    fn bounding_box_units_scale_the_tile_to_the_shape() {
        let f = render(
            "<svg width=40 height=10><defs><pattern id=p width=.5 height=1>\
             <rect width=10 height=10 fill=red></pattern></defs>\
             <rect width=40 height=10 fill='url(#p)'></svg>",
            40,
            10,
            None,
        );
        for (x, want) in [(5, RED), (25, RED), (15, WHITE), (35, WHITE)] {
            assert_eq!(px(&f, x, 5), want, "x {x}");
        }
    }

    #[test]
    fn a_template_pattern_draws_the_content_of_the_one_it_names() {
        let f = render(
            "<svg width=20 height=10><defs>\
             <pattern id=a width=10 height=10 patternUnits=userSpaceOnUse><rect width=5 height=10 fill=blue></pattern>\
             <pattern id=b href=#a></pattern></defs>\
             <rect width=20 height=10 fill='url(#b)'></svg>",
            20,
            10,
            None,
        );
        assert_eq!(px(&f, 2, 5), BLUE);
        assert_eq!(px(&f, 12, 5), BLUE);
        assert_eq!(px(&f, 7, 5), WHITE);
    }

    #[test]
    fn an_empty_tile_paints_nothing_not_the_fallback() {
        let f = render(
            "<svg width=20 height=10><defs><pattern id=p width=0 height=10 patternUnits=userSpaceOnUse>\
             <rect width=10 height=10 fill=blue></pattern></defs>\
             <rect width=20 height=10 fill='url(#p) red'></svg>",
            20,
            10,
            None,
        );
        assert_eq!(px(&f, 5, 5), WHITE);
        // a missing paint server does take the fallback
        let f = render(
            "<svg width=20 height=10><rect width=20 height=10 fill='url(#nope) red'></svg>",
            20,
            10,
            None,
        );
        assert_eq!(px(&f, 5, 5), RED);
    }

    #[test]
    fn tile_offset_view_box_and_transform() {
        // x=5: the tile's corner (and the content's origin) is at 5
        let f = render(
            "<svg width=20 height=10><defs><pattern id=p x=5 width=10 height=10 patternUnits=userSpaceOnUse>\
             <rect width=5 height=10 fill=blue></pattern></defs>\
             <rect width=20 height=10 fill='url(#p)'></svg>",
            20,
            10,
            None,
        );
        assert_eq!(
            [2, 7, 12, 17].map(|x| px(&f, x, 5)),
            [WHITE, BLUE, WHITE, BLUE]
        );
        // a viewBox of 1x1 stretched over a 10x10 tile
        let f = render(
            "<svg width=20 height=10><defs><pattern id=p width=10 height=10 viewBox='0 0 2 1' \
             preserveAspectRatio=none patternUnits=userSpaceOnUse><rect width=1 height=1 fill=blue></pattern></defs>\
             <rect width=20 height=10 fill='url(#p)'></svg>",
            20,
            10,
            None,
        );
        assert_eq!(
            [2, 7, 12, 17].map(|x| px(&f, x, 5)),
            [BLUE, WHITE, BLUE, WHITE]
        );
        // patternTransform scale(2) doubles the tile
        let f = render(
            "<svg width=40 height=10><defs><pattern id=p width=10 height=10 patternTransform='scale(2)' \
             patternUnits=userSpaceOnUse><rect width=5 height=10 fill=blue></pattern></defs>\
             <rect width=40 height=10 fill='url(#p)'></svg>",
            40,
            10,
            None,
        );
        assert_eq!(
            [5, 15, 25, 35].map(|x| px(&f, x, 5)),
            [BLUE, WHITE, BLUE, WHITE]
        );
    }

    #[test]
    fn patterns_nest_and_cycles_stop() {
        // a pattern whose tile is filled with another pattern
        let f = render(
            "<svg width=20 height=10><defs>\
             <pattern id=in width=2 height=2 patternUnits=userSpaceOnUse><rect width=2 height=2 fill=blue></pattern>\
             <pattern id=out width=10 height=10 patternUnits=userSpaceOnUse>\
             <rect width=5 height=10 fill='url(#in)'></pattern></defs>\
             <rect width=20 height=10 fill='url(#out)'></svg>",
            20,
            10,
            None,
        );
        assert_eq!([2, 7, 12].map(|x| px(&f, x, 5)), [BLUE, WHITE, BLUE]);
        // a pattern that fills with itself, and two that fill with each other
        let f = render(
            "<svg width=20 height=10><defs>\
             <pattern id=a width=10 height=10 patternUnits=userSpaceOnUse><rect width=5 height=10 fill='url(#a)'>\
             <rect x=5 width=5 height=10 fill='url(#b)'></pattern>\
             <pattern id=b width=10 height=10 patternUnits=userSpaceOnUse><rect width=10 height=10 fill='url(#a)'></pattern>\
             </defs><rect width=20 height=10 fill='url(#a)'></svg>",
            20,
            10,
            None,
        );
        assert_eq!(px(&f, 2, 5), WHITE);
    }

    #[test]
    fn a_pattern_strokes_and_takes_opacity() {
        let f = render(
            "<svg width=20 height=20><defs><pattern id=p width=10 height=10 patternUnits=userSpaceOnUse>\
             <rect width=10 height=10 fill=blue></pattern></defs>\
             <rect x=2 y=2 width=16 height=16 fill=none stroke='url(#p)' stroke-width=4 stroke-opacity=.5></svg>",
            20,
            20,
            None,
        );
        // half blue over white
        assert_eq!(px(&f, 10, 2), [127, 127, 255]);
        assert_eq!(px(&f, 10, 10), WHITE);
    }

    #[test]
    fn a_tiny_or_huge_tile_is_bounded() {
        // a 0.01 px tile: a sub-pixel average, no hang
        let f = render(
            "<svg width=10 height=10><defs><pattern id=p width=.01 height=.01 patternUnits=userSpaceOnUse>\
             <rect width=.005 height=.01 fill=blue></pattern></defs>\
             <rect width=10 height=10 fill='url(#p)'></svg>",
            10,
            10,
            None,
        );
        let b = px(&f, 5, 5);
        assert!(b[0] > 100 && b[0] < 160, "about half blue: {b:?}");
        // a tile of a million px square draws (scaled down), without a
        // layer past the limit
        let f = render(
            "<svg width=10 height=10><defs><pattern id=p width=1000000 height=1000000 patternUnits=userSpaceOnUse>\
             <rect width=1000000 height=1000000 fill=blue></pattern></defs>\
             <rect width=10 height=10 fill='url(#p)'></svg>",
            10,
            10,
            None,
        );
        assert_eq!(px(&f, 5, 5), BLUE);
    }

    #[test]
    fn an_image_maps_through_preserve_aspect_ratio() {
        // 2x1: red, blue; stretched over 20x10
        let two = raster(2, 1, &[255, 0, 0, 255, 0, 0, 255, 255]);
        let f = render(
            "<svg width=20 height=10><image width=20 height=10 preserveAspectRatio=none href=x.png></svg>",
            20,
            10,
            Some(two),
        );
        assert_eq!(px(&f, 2, 5), RED);
        assert_eq!(px(&f, 17, 5), BLUE);
        // 1x1 red, xMidYMid meet: x 5..15
        let one = raster(1, 1, &[255, 0, 0, 255]);
        let f = render(
            "<svg width=20 height=10><image width=20 height=10 href=x.png></svg>",
            20,
            10,
            Some(one.clone()),
        );
        assert_eq!(px(&f, 2, 5), WHITE);
        assert_eq!(px(&f, 10, 5), RED);
        assert_eq!(px(&f, 17, 5), WHITE);
        // slice fills the viewport and stays inside it
        let f = render(
            "<svg width=30 height=10><image x=5 width=20 height=10 preserveAspectRatio='xMidYMid slice' href=x.png></svg>",
            30,
            10,
            Some(one.clone()),
        );
        assert_eq!(
            [2, 6, 24, 27].map(|x| px(&f, x, 5)),
            [WHITE, RED, RED, WHITE]
        );
        // xMinYMin: the corner
        let f = render(
            "<svg width=20 height=20><image width=20 height=10 preserveAspectRatio=xMinYMin href=x.png></svg>",
            20,
            20,
            Some(one),
        );
        assert_eq!([2, 8, 12].map(|x| px(&f, x, 5)), [RED, RED, WHITE]);
    }

    #[test]
    fn auto_sized_images_use_the_raster() {
        let two = raster(2, 1, &[255, 0, 0, 255, 0, 0, 255, 255]);
        // both auto: 2x1 px at (3, 4)
        let f = render(
            "<svg width=20 height=10><image x=3 y=4 href=x.png></svg>",
            20,
            10,
            Some(two.clone()),
        );
        assert_eq!([3, 4, 5].map(|x| px(&f, x, 4)), [RED, BLUE, WHITE]);
        assert_eq!(px(&f, 3, 5), WHITE);
        // width given: the height follows the ratio (20 -> 10)
        let f = render(
            "<svg width=30 height=30><image width=20 href=x.png></svg>",
            30,
            30,
            Some(two),
        );
        assert_eq!([2, 17].map(|x| px(&f, x, 5)), [RED, BLUE]);
        assert_eq!(px(&f, 2, 15), WHITE);
    }

    #[test]
    fn image_opacity_pixelation_and_missing_rasters() {
        let two = raster(2, 1, &[255, 0, 0, 255, 0, 0, 255, 255]);
        let f = render(
            "<svg width=20 height=10><image width=20 height=10 preserveAspectRatio=none opacity=.5 href=x.png></svg>",
            20,
            10,
            Some(two.clone()),
        );
        assert_eq!(px(&f, 2, 5), [255, 127, 127]);
        // pixelated: the seam at x = 10 is a hard edge, smooth: a blend
        let page = |style: &str| {
            format!(
                "<svg width=20 height=10><image width=20 height=10 preserveAspectRatio=none \
                 style='{style}' href=x.png></svg>"
            )
        };
        let hard = render(
            &page("image-rendering:pixelated"),
            20,
            10,
            Some(two.clone()),
        );
        assert_eq!([9, 10].map(|x| px(&hard, x, 5)), [RED, BLUE]);
        let soft = render(&page(""), 20, 10, Some(two));
        let m = px(&soft, 9, 5);
        assert!(m[0] > 0 && m[2] > 0, "blended at the seam: {m:?}");
        // no raster (not loaded), and an SVG raster (no pixels): nothing
        let f = render(&page(""), 20, 10, None);
        assert_eq!(px(&f, 5, 5), WHITE);
        let f = render(&page(""), 20, 10, Some(raster(20, 10, &[])));
        assert_eq!(px(&f, 5, 5), WHITE);
    }

    #[test]
    fn a_translucent_raster_blends_straight() {
        // 50% blue over white: (127, 127, 255)
        let f = render(
            "<svg width=4 height=4><image width=4 height=4 href=x.png></svg>",
            4,
            4,
            Some(raster(1, 1, &[0, 0, 255, 128])),
        );
        assert_eq!(px(&f, 2, 2), [127, 127, 255]);
    }
}
