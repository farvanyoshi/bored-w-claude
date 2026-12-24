//! The `<image>` element (SVG 2 §12.3). Work package 1.
//!
//! Layout adds one item per `<image>`: the viewport rectangle as a polygon,
//! painted with [`SvgFill::Image`]; the painter
//! (`cs_paint::svg_paint::fill_image`) maps the raster into it with
//! `preserveAspectRatio`. cs-native fetches the raster: it asks
//! [`href_of`] for every SVG element and stores the result under the
//! element's node, as for `<img>`.

use std::sync::Arc;

use cs_css::style::{ImageRendering, SvgPaint};
use cs_css::ComputedStyle;
use cs_dom::{Document, Namespace, NodeId};

use super::model::{Bounds, ImageAttrs, SvgPixels};
use super::text::TextRun;
use super::transform::Tf;
use super::{attr_ci, length, Builder, SvgFill, SvgImageRef};

fn is_image(doc: &Document, el: NodeId) -> bool {
    doc.element(el)
        .is_some_and(|e| e.ns == Namespace::Svg && e.name.eq_ignore_ascii_case("image"))
}

/// The URL to fetch for `el` when it is an SVG `<image>` with an `href`
/// (or `xlink:href`); `None` for anything else.
pub fn href_of(doc: &Document, el: NodeId) -> Option<&str> {
    if !is_image(doc, el) {
        return None;
    }
    let e = doc.element(el)?;
    let h = e.attr("href").or_else(|| e.attr("xlink:href"))?.trim();
    (!h.is_empty()).then_some(h)
}

/// The attributes of the `<image>` `el`, lengths resolved against the
/// viewport `vp` and the font size in `style`. A `width` or `height` that
/// is missing, `auto` or invalid is `None`; a negative one is kept (it
/// disables the image).
pub fn attrs(
    doc: &Document,
    el: NodeId,
    style: &ComputedStyle,
    vp: (f64, f64),
) -> Option<ImageAttrs> {
    if !is_image(doc, el) {
        return None;
    }
    let font = style.font_size as f64;
    let len = |n: &str, pct: f64| attr_ci(doc, el, n).and_then(|v| length(v, pct, font));
    Some(ImageAttrs {
        x: len("x", vp.0).unwrap_or(0.0),
        y: len("y", vp.1).unwrap_or(0.0),
        width: len("width", vp.0),
        height: len("height", vp.1),
        par: attr_ci(doc, el, "preserveAspectRatio").unwrap_or("").into(),
        href: href_of(doc, el).unwrap_or("").into(),
    })
}

impl Builder<'_> {
    /// Draw the `<image>` `el`: push its item; its bounds in user space
    /// (the viewport rectangle), `None` when it has no size.
    ///
    /// An `auto` size comes from the raster, which layout never sees: the
    /// item's [`SvgImageRef::viewport`] then has that side 0, the painter
    /// sizes it, and the bounds here (and the item's polygon, a 1 px
    /// placeholder) are 0 on that side.
    pub(super) fn image(
        &mut self,
        el: NodeId,
        style: &ComputedStyle,
        ctm: Tf,
        opacity: f64,
        vp: (f64, f64),
    ) -> Option<Bounds> {
        let a = attrs(self.doc, el, style, vp)?;
        let bad = |v: Option<f64>| v.is_some_and(|v| v.is_nan() || v <= 0.0);
        if bad(a.width) || bad(a.height) {
            return None;
        }
        let (w, h) = (a.width.unwrap_or(0.0), a.height.unwrap_or(0.0));
        let bounds = (a.x, a.y, a.x + w, a.y + h);
        let opacity = opacity.clamp(0.0, 1.0);
        if !style.visible || a.href.is_empty() || opacity <= 0.0 {
            return Some(bounds);
        }
        let (qw, qh) = (if w > 0.0 { w } else { 1.0 }, if h > 0.0 { h } else { 1.0 });
        let quad = [
            (a.x, a.y),
            (a.x + qw, a.y),
            (a.x + qw, a.y + qh),
            (a.x, a.y + qh),
        ];
        let img = SvgImageRef {
            pixels: SvgPixels::Element(el),
            viewport: (a.x, a.y, w, h),
            par: a.par,
            tf: ctm,
            opacity: opacity as f32,
            pixelated: style.image_rendering == ImageRendering::Pixelated,
        };
        self.push(&[&quad], ctm, false, SvgFill::Image(Arc::new(img)));
        Some(bounds)
    }

    /// The colour glyphs of `run`.
    pub(super) fn pictures(&mut self, run: &TextRun, ctm: Tf, opacity: f64) {
        let c = match (&run.style.fill, &run.style.stroke) {
            (SvgPaint::Color(c), _) | (SvgPaint::None, SvgPaint::Color(c)) => *c,
            _ => run.style.color,
        };
        let opacity = opacity * run.style.fill_opacity as f64 * c.a as f64 / 255.0;
        if !run.style.visible || opacity <= 0.0 {
            return;
        }
        for (glyph, (x0, y0, x1, y1)) in &run.pictures {
            let (x0, y0, x1, y1) = (*x0, *y0, *x1, *y1);
            let quad = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
            let img = SvgImageRef {
                pixels: SvgPixels::Glyph(glyph.clone(), [c.r, c.g, c.b]),
                viewport: (x0, y0, x1 - x0, y1 - y0),
                par: "none".into(),
                tf: ctm,
                opacity: opacity as f32,
                pixelated: false,
            };
            self.push(&[&quad], ctm, false, SvgFill::Image(Arc::new(img)));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use cs_css::{Cascade, ElementState, MediaContext};
    use cs_font::FontDb;

    use super::super::{build, SvgBox, SvgScene};
    use super::*;

    fn fonts() -> &'static FontDb {
        static DB: OnceLock<FontDb> = OnceLock::new();
        DB.get_or_init(FontDb::reference)
    }

    fn built(body: &str) -> (Document, SvgScene, Vec<SvgBox>) {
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
        let (s, b) = build(&doc, &styles, fonts(), root, 100.0, 100.0);
        (doc, s, b)
    }

    fn image_ref(s: &SvgScene, i: usize) -> Arc<SvgImageRef> {
        match &s.items[i].paint {
            SvgFill::Image(r) => r.clone(),
            other => panic!("not an image: {other:?}"),
        }
    }

    #[test]
    fn href_of_finds_svg_images_only() {
        let (doc, ..) = built(
            "<svg><image id=a href=' a.png '/><image id=b xlink:href=b.png /><image id=c />\
             <image id=d href='' /><image id=e href=x.png xlink:href=y.png /><rect id=f href=f.png /></svg>\
             <img id=g src=g.png>",
        );
        let get = |id: &str| {
            let n = doc
                .descendants(cs_dom::ROOT)
                .find(|&n| doc.element(n).and_then(|e| e.id()) == Some(id))
                .unwrap();
            href_of(&doc, n)
        };
        assert_eq!(get("a"), Some("a.png"));
        assert_eq!(get("b"), Some("b.png"));
        assert_eq!(get("c"), None);
        assert_eq!(get("d"), None);
        assert_eq!(get("e"), Some("x.png"), "href over xlink:href");
        assert_eq!(get("f"), None);
        assert_eq!(get("g"), None);
    }

    #[test]
    fn the_image_box_is_its_viewport() {
        let (_, s, boxes) = built(
            "<svg><g transform='translate(1 2)'><image x=3 y=4 width=20 height=10 href=a.png /></g></svg>",
        );
        let r = image_ref(&s, 0);
        assert_eq!(r.viewport, (3.0, 4.0, 20.0, 10.0));
        assert_eq!((r.opacity, r.pixelated), (1.0, false));
        let b = boxes.iter().find(|b| b.rect.w == 20.0).expect("a box");
        assert_eq!(
            (b.rect.x, b.rect.y, b.rect.w, b.rect.h),
            (4.0, 6.0, 20.0, 10.0)
        );
        // the item is the viewport quad, through the transform
        let quad = &s.items[0].polys[0];
        assert_eq!(quad[0], (4.0, 6.0));
        assert_eq!(quad[2], (24.0, 16.0));
    }

    #[test]
    fn attributes_lengths_and_preserve_aspect_ratio() {
        let (doc, s, _) = built(
            "<svg><image id=i x=10% width=2em height=50% preserveAspectRatio='xMinYMax slice' \
             style='font-size:10px;image-rendering:pixelated' opacity=.5 href=a.png /></svg>",
        );
        let n = doc
            .descendants(cs_dom::ROOT)
            .find(|&n| doc.tag(n) == Some("image"))
            .unwrap();
        let style = cs_css::ComputedStyle::default();
        let a = attrs(&doc, n, &style, (200.0, 100.0)).unwrap();
        // the default style's font size is 16
        assert_eq!(
            (a.x, a.y, a.width, a.height),
            (20.0, 0.0, Some(32.0), Some(50.0))
        );
        assert_eq!((&*a.par, &*a.href), ("xMinYMax slice", "a.png"));
        let r = image_ref(&s, 0);
        // 100 x 100 viewport: x 10% = 10, width 2em of 10px = 20, height 50
        assert_eq!(r.viewport, (10.0, 0.0, 20.0, 50.0));
        assert_eq!(&*r.par, "xMinYMax slice");
        assert!(r.pixelated);
        assert_eq!(r.opacity, 0.5);
    }

    #[test]
    fn sizes_that_disable_the_image() {
        for attrs in [
            "width=0 height=10",
            "width=10 height=-1",
            "width=-5 height=5",
        ] {
            let (_, s, b) = built(&format!("<svg><image {attrs} href=a.png /></svg>"));
            assert!(s.items.is_empty() && b.is_empty(), "{attrs}");
        }
        // hidden, transparent or without a URL: no item, but the box stays
        for extra in ["visibility=hidden", "opacity=0", "href=''"] {
            let src = if extra.starts_with("href") {
                ""
            } else {
                "href=a.png"
            };
            let (_, s, b) = built(&format!(
                "<svg><image width=5 height=5 {extra} {src} /></svg>"
            ));
            assert!(s.items.is_empty(), "{extra}");
            assert_eq!(b.len(), 1, "{extra}");
        }
        let (_, s, _) =
            built("<svg><image width=5 height=5 style='display:none' href=a.png /></svg>");
        assert!(s.items.is_empty());
    }

    #[test]
    fn auto_sizes_are_left_to_the_painter() {
        let (_, s, boxes) =
            built("<svg><image x=3 y=4 href=a.png /><image width=8 href=b.png /></svg>");
        assert_eq!(image_ref(&s, 0).viewport, (3.0, 4.0, 0.0, 0.0));
        assert_eq!(image_ref(&s, 1).viewport, (0.0, 0.0, 8.0, 0.0));
        assert_eq!(boxes.len(), 2);
    }

    #[test]
    fn clip_paths_and_groups_apply_to_images() {
        let (_, s, _) = built(
            "<svg><clipPath id=c><rect width=5 height=5 /></clipPath>\
             <image width=10 height=10 clip-path='url(#c)' href=a.png /></svg>",
        );
        assert_eq!(s.items[0].clips.len(), 1);
    }
}
