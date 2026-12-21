//! SVG group compositing: a [`cs_layout::svg::SvgLayer`] (group opacity,
//! `<mask>`) drawn offscreen and composited. Work package 2.
//!
//! The real version draws the layer's items into a [`cs_gfx::Layer`] over
//! the canvas clip (with [`SceneDraw::shifted`]), turns the mask's content
//! into a coverage mask (luminance or alpha, [`mask_value`]) limited to the
//! mask region, and composites with [`Canvas::composite`].

use cs_api::Rect;
use cs_gfx::raster::Mask;
use cs_gfx::{Canvas, FillRule, Layer};

use crate::svg_image::{rule, DevPolys, SceneDraw};

/// The device pixels of `polys` (whole pixels around them), within `clip`.
fn bounds_in(polys: &DevPolys, clip: Rect) -> Rect {
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for &(x, y) in polys.iter().flatten() {
        (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
    }
    if x0 > x1 || y0 > y1 || ![x0, y0, x1, y1].iter().all(|v| v.is_finite()) {
        return Rect::new(0, 0, 0, 0);
    }
    let c = |v: f32| v.clamp(-1.0e7, 1.0e7);
    let (x0, y0) = (c(x0).floor() as i32, c(y0).floor() as i32);
    let (x1, y1) = (c(x1).ceil() as i32, c(y1).ceil() as i32);
    Rect::new(x0, y0, x1 - x0, y1 - y0).intersect(&clip)
}

/// Draw layer `li` of `d.scene` (its items `start..end`, and the layers
/// nested in it, which follow it in `scene.layers`): the items into a
/// transparent [`Layer`] over their bounds, composited with the layer's
/// opacity and mask. A layer too large to allocate is drawn straight onto
/// the canvas with the opacity folded in and no mask.
pub fn draw_layer(d: &mut SceneDraw, canvas: &mut Canvas, li: usize) {
    let scene = d.scene;
    let Some(l) = scene.layers.get(li) else {
        return;
    };
    let (start, end) = (l.start, l.end.min(scene.items.len()));
    // where the items (and the mask region) can reach
    let mut rect = Rect::new(0, 0, 0, 0);
    let mut first = true;
    for it in &scene.items[start.min(end)..end] {
        let r = bounds_in(&d.dev(&it.polys), canvas.clip());
        rect = if first { r } else { union(rect, r) };
        first = false;
    }
    if let Some(reg) = l.mask.as_ref().and_then(|m| m.region.as_ref()) {
        let parts: DevPolys = reg.parts.iter().flat_map(|(p, _)| d.dev(p)).collect();
        rect = rect.intersect(&bounds_in(&parts, canvas.clip()));
    }
    if rect.is_empty() || d.over_budget() {
        return;
    }
    d.work = d.work.saturating_add(rect.w as u64 * rect.h as u64);
    let Some(mut layer) = Layer::new(rect) else {
        let saved = d.alpha;
        d.alpha *= l.opacity;
        d.draw_range(canvas, start, end, li + 1);
        d.alpha = saved;
        return;
    };
    let (dx, dy) = (-rect.x as f32, -rect.y as f32);
    let mut inner = d.shifted(dx, dy);
    inner.draw_range(&mut layer.canvas(), start, end, li + 1);
    d.work = inner.work;
    let mask = match &l.mask {
        Some(m) => match mask_of(d, m, rect, (dx, dy)) {
            Some(m) => Some(m),
            None => return, // nothing of the mask shows
        },
        None => None,
    };
    canvas.composite(&layer, l.opacity, mask.as_ref());
}

fn union(a: Rect, b: Rect) -> Rect {
    if a.is_empty() {
        return b;
    }
    if b.is_empty() {
        return a;
    }
    let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
    Rect::new(
        x0,
        y0,
        a.right().max(b.right()) - x0,
        a.bottom().max(b.bottom()) - y0,
    )
}

/// The coverage of `m` over `rect` (device pixels): its content drawn
/// offscreen, turned into values, times its region. `None`: all zero.
fn mask_of(
    d: &mut SceneDraw,
    m: &cs_layout::svg::SvgMask,
    rect: Rect,
    shift: (f32, f32),
) -> Option<Mask> {
    let mut ml = Layer::new(rect)?;
    let mut md = d.other(&m.content).shifted(shift.0, shift.1);
    md.alpha = 1.0;
    md.draw_range(&mut ml.canvas(), 0, m.content.items.len(), 0);
    d.work = md.work;
    let lum = m.luminance;
    let mut mask = ml.to_mask(|p| mask_value(p, lum));
    if let Some(reg) = &m.region {
        // the region, in the layer's pixels
        let parts: Vec<(DevPolys, FillRule)> = reg
            .parts
            .iter()
            .map(|(ps, eo)| (md.dev(ps), rule(*eo)))
            .collect();
        let rm = ml.canvas().clip_mask(&parts)?;
        let w = rect.w as usize;
        for (i, v) in mask.cov.iter_mut().enumerate() {
            let (x, y) = ((i % w) as i32, (i / w) as i32);
            *v = ((*v as u32 * rm.get(x, y) as u32 + 127) / 255) as u8;
        }
    }
    Some(mask)
}

/// The mask value of a premultiplied mask pixel: for `luminance`, the
/// luminance of CSS Masking §7.2 (0.2125 R + 0.7154 G + 0.0721 B, in sRGB
/// as browsers do; premultiplied, so it is already times alpha); else
/// alpha.
pub fn mask_value(px: [u8; 4], luminance: bool) -> u8 {
    if !luminance {
        return px[3];
    }
    let l = 2125 * px[0] as u32 + 7154 * px[1] as u32 + 721 * px[2] as u32;
    ((l + 5000) / 10000).min(255) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::svg_image::draw_scene;
    use cs_api::Frame;
    use cs_css::{Cascade, ElementState, MediaContext};
    use cs_layout::svg::SvgScene;

    fn build(body: &str) -> SvgScene {
        let doc = cs_html::parse_document(&format!("<body>{body}"), false);
        let ctx = MediaContext {
            width: 800.0,
            height: 600.0,
            dpr: 1.0,
            dark: false,
        };
        let styles = Cascade::new().compute(&doc, &ctx, &ElementState::default());
        let root = doc
            .descendants(cs_dom::ROOT)
            .find(|&n| doc.tag(n) == Some("svg"))
            .unwrap();
        let fonts = cs_font::FontDb::reference();
        cs_layout::svg::build(&doc, &styles, &fonts, root, 20.0, 20.0).0
    }

    /// The scene drawn on a white 20x20 page.
    fn page(body: &str) -> impl Fn(usize, usize) -> [u8; 3] {
        let scene = build(body);
        let mut f = Frame::filled(20, 20, [255, 255, 255, 255]);
        draw_scene(&mut Canvas::new(&mut f), &scene, 0.0, 0.0, 1.0, 1.0);
        move |x, y| {
            let p = &f.pixels[(y * 20 + x) * 4..];
            [p[0], p[1], p[2]]
        }
    }

    #[test]
    fn group_opacity_composites_the_group_once() {
        let px = page(
            "<svg><g opacity=.5><rect width=12 height=20 fill=red></rect>\
             <rect x=8 width=12 height=20 fill=red></rect></g></svg>",
        );
        assert_eq!(px(2, 5), [255, 127, 127]);
        assert_eq!(px(10, 5), [255, 127, 127], "overlap is not 255,63,63");
    }

    #[test]
    fn nested_group_opacity_multiplies() {
        let px = page(
            "<svg><g opacity=.5><g opacity=.5><rect width=20 height=20 fill=red></rect>\
             <rect width=20 height=20 fill=red></rect></g></g></svg>",
        );
        assert_eq!(px(5, 5), [255, 191, 191]);
    }

    #[test]
    fn mask_luminance_and_region() {
        let m = |inner: &str, attrs: &str, rest: &str| {
            page(&format!(
                "<svg><mask id=m {attrs}>{inner}</mask>\
                 <rect width=20 height=20 fill=red mask=url(#m) {rest}></rect></svg>"
            ))
        };
        let px = m("<rect width=10 height=20 fill=white></rect>", "", "");
        assert_eq!(px(5, 5), [255, 0, 0]);
        assert_eq!(px(15, 5), [255, 255, 255]);
        // luminance of #808080 is 128
        let px = m("<rect width=20 height=20 fill=#808080></rect>", "", "");
        assert_eq!(px(5, 5), [255, 127, 127]);
        // a black mask hides
        let px = m("<rect width=20 height=20></rect>", "", "");
        assert_eq!(px(5, 5), [255, 255, 255]);
        // alpha masks use the alpha of black
        let px = m(
            "<rect width=20 height=20 fill-opacity=.5></rect>",
            "style='mask-type:alpha'",
            "",
        );
        assert_eq!(px(5, 5), [255, 127, 127]);
        let px = m("<rect width=20 height=20 fill-opacity=.5></rect>", "", "");
        assert_eq!(px(5, 5), [255, 255, 255], "luminance of black is 0");
        // the region
        let px = m(
            "<rect width=20 height=20 fill=white></rect>",
            "maskUnits=userSpaceOnUse x=0 width=5",
            "",
        );
        assert_eq!(px(2, 5), [255, 0, 0]);
        assert_eq!(px(7, 5), [255, 255, 255]);
        // default region is -10%..110% of the bounding box: the whole rect
        let px = m("<rect width=20 height=20 fill=white></rect>", "", "");
        assert_eq!(px(19, 19), [255, 0, 0]);
    }

    #[test]
    fn mask_in_bounding_box_content_units() {
        // content 0..0.5 of the box, which is the rect at x 10..20
        let px = page(
            "<svg><mask id=m maskContentUnits=objectBoundingBox>\
             <rect width=.5 height=1 fill=white></rect></mask>\
             <rect x=10 width=10 height=20 fill=red mask=url(#m)></rect></svg>",
        );
        assert_eq!(px(12, 5), [255, 0, 0]);
        assert_eq!(px(17, 5), [255, 255, 255]);
    }

    #[test]
    fn missing_empty_and_cyclic_masks() {
        let px = page("<svg><rect width=20 height=20 fill=red mask=url(#nope)></rect></svg>");
        assert_eq!(px(5, 5), [255, 0, 0], "missing: unmasked");
        let px = page(
            "<svg><mask id=m></mask>\
             <rect width=20 height=20 fill=red mask=url(#m)></rect></svg>",
        );
        assert_eq!(px(5, 5), [255, 255, 255], "empty: hidden");
        let px = page(
            "<svg><mask id=m><rect width=20 height=20 fill=white mask=url(#m)></rect></mask>\
             <rect width=20 height=20 fill=red mask=url(#m)></rect></svg>",
        );
        assert_eq!(px(5, 5), [255, 255, 255], "self reference: hidden");
        let px = page(
            "<svg><mask id=m><rect width=20 height=20 fill=white></rect></mask>\
             <rect width=20 height=20 fill=red mask=url(#m) opacity=0></rect></svg>",
        );
        assert_eq!(px(5, 5), [255, 255, 255]);
    }

    #[test]
    fn layers_inside_a_mask() {
        // the group in the mask has opacity .5 over two overlapping white
        // rects: mask value 128 (not more where they overlap)
        let px = page(
            "<svg><mask id=m><g opacity=.5>\
             <rect width=20 height=20 fill=white></rect>\
             <rect width=20 height=20 fill=white></rect></g></mask>\
             <rect width=20 height=20 fill=red mask=url(#m)></rect></svg>",
        );
        assert_eq!(px(5, 5), [255, 127, 127]);
    }

    #[test]
    fn mask_and_opacity_together() {
        let px = page(
            "<svg><mask id=m><rect width=20 height=20 fill=white></rect></mask>\
             <g opacity=.5 mask=url(#m)><rect width=20 height=20 fill=red></rect>\
             <rect width=20 height=20 fill=red></rect></g></svg>",
        );
        assert_eq!(px(5, 5), [255, 127, 127]);
    }

    #[test]
    fn mask_values() {
        assert_eq!(mask_value([255, 255, 255, 255], true), 255);
        assert_eq!(mask_value([128, 128, 128, 255], true), 128);
        assert_eq!(mask_value([0, 0, 0, 255], true), 0);
        assert_eq!(mask_value([255, 0, 0, 255], true), 54);
        assert_eq!(mask_value([0, 255, 0, 255], true), 182);
        assert_eq!(mask_value([0, 0, 0, 77], false), 77);
        assert_eq!(mask_value([0, 0, 0, 77], true), 0);
    }
}
