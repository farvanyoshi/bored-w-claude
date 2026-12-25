//! # cs-css — CSS from scratch
//!
//! * [`tokenizer`] / [`parser`]: CSS Syntax Level 3 (with nesting)
//! * [`selector`]: Selectors Level 4 subset, specificity, matching
//! * [`values`], [`math`], [`color`]: lengths, math functions, colours
//! * [`media`]: media queries and @supports
//! * [`features`]: the properties that choose OpenType features
//! * [`style`]: the computed style of an element
//! * [`cascade`]: UA sheet, presentational hints, author sheets, inline
//!   styles, custom properties → a [`cascade::StyleMap`]

pub mod breaking;
pub mod cascade;
pub mod color;
pub mod columns;
pub mod direction;
pub mod effects;
pub mod features;
pub mod grid;
pub mod interpolate;
mod invalidate;
pub mod math;
pub mod media;
pub mod parser;
pub mod quirks;
pub mod selector;
pub mod stats;
pub mod style;
pub mod tokenizer;
pub mod transform;
pub mod values;

pub use cascade::{Cascade, ParsedSheet, StyleMap};
pub use media::MediaContext;
pub use selector::ElementState;
pub use style::ComputedStyle;
pub use values::{Color, Lp, LpAuto};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::{Display, Float, LineHeight, ListStyleType};
    use crate::values::CColor;

    fn styles(html_body: &str, css: &str) -> (cs_dom::Document, StyleMap) {
        // a tiny hand-built document: <html><head></head><body>{children}</body></html>
        let mut doc = cs_dom::Document::new();
        let html = doc.create_element("html", cs_dom::Namespace::Html, vec![]);
        doc.append_child(cs_dom::ROOT, html);
        let body = doc.create_element("body", cs_dom::Namespace::Html, vec![]);
        doc.append_child(html, body);
        for (tag, id, class, style) in html_body.split(';').filter(|s| !s.is_empty()).map(|s| {
            let p: Vec<&str> = s.split(',').collect();
            (
                p[0],
                p.get(1).copied().unwrap_or(""),
                p.get(2).copied().unwrap_or(""),
                p.get(3).copied().unwrap_or(""),
            )
        }) {
            let mut attrs = vec![];
            if !id.is_empty() {
                attrs.push(cs_dom::Attr {
                    name: "id".into(),
                    value: id.into(),
                });
            }
            if !class.is_empty() {
                attrs.push(cs_dom::Attr {
                    name: "class".into(),
                    value: class.into(),
                });
            }
            if !style.is_empty() {
                attrs.push(cs_dom::Attr {
                    name: "style".into(),
                    value: style.into(),
                });
            }
            let e = doc.create_element(tag, cs_dom::Namespace::Html, attrs);
            doc.append_child(body, e);
        }
        let mut c = Cascade::new();
        let ctx = MediaContext {
            width: 800.0,
            height: 600.0,
            dpr: 1.0,
            dark: false,
        };
        c.add_author_sheet(css, &|u| u.to_string(), &ctx);
        let m = c.compute(&doc, &ctx, &ElementState::default());
        (doc, m)
    }

    #[test]
    fn cascade_order_and_inheritance() {
        let (doc, m) = styles(
            "p,a,x y,;div,b,,color: green !important;h1,,,",
            "#a { color: red } p { color: blue; font-size: 20px; line-height: 1.5 } .y { color: purple } \
             div { color: orange !important } body { font-family: Arial, sans-serif; } \
             :root { --main: 3em; } h1 { margin-top: var(--main); padding: var(--nope, 7px) } \
             @media (max-width: 500px) { p { color: black } } \
             p::before { content: '> '; color: gray }",
        );
        let p = doc.get_element_by_id("a").unwrap();
        let s = m.get(p).unwrap();
        assert_eq!(s.color, Color::rgb(255, 0, 0), "id beats class beats type");
        assert_eq!(s.font_size, 20.0);
        assert_eq!(s.line_height, LineHeight::Number(1.5));
        assert_eq!(s.display, Display::Block);
        assert_eq!(
            s.font_family.as_slice(),
            &["Arial".to_string(), "sans-serif".to_string()],
            "inherited from body"
        );
        assert_eq!(
            s.margin[0],
            LpAuto::Lp(Lp::Px(20.0)),
            "UA p margin 1em at 20px"
        );
        let before = m.before.get(&p).expect("::before");
        assert_eq!(before.color, Color::rgb(128, 128, 128));
        let div = doc.get_element_by_id("b").unwrap();
        assert_eq!(
            m.get(div).unwrap().color,
            Color::rgb(0, 128, 0),
            "inline !important beats author !important"
        );
        let h1 = doc.elements_by_tag(cs_dom::ROOT, "h1")[0];
        let hs = m.get(h1).unwrap();
        assert_eq!(hs.font_size, 32.0);
        assert_eq!(
            hs.margin[0],
            LpAuto::Lp(Lp::Px(96.0)),
            "var() with em at 32px"
        );
        assert_eq!(hs.padding[0], Lp::Px(7.0), "var() fallback");
        assert_eq!(hs.font_weight, 700);
    }

    #[test]
    fn image_rendering_is_parsed_and_inherited() {
        use crate::style::ImageRendering::{Auto, Pixelated};
        let (doc, m) = styles(
            "p,i,,;p,j,,image-rendering: crisp-edges;p,k,,image-rendering: smooth;p,l,,image-rendering: bogus",
            "body { image-rendering: pixelated }",
        );
        let get = |id| {
            m.get(doc.get_element_by_id(id).unwrap())
                .unwrap()
                .image_rendering
        };
        assert_eq!(get("i"), Pixelated, "inherited from body");
        assert_eq!(get("j"), Pixelated, "crisp-edges is nearest-neighbour");
        assert_eq!(get("k"), Auto, "smooth overrides the inherited value");
        assert_eq!(get("l"), Pixelated, "an invalid value is ignored");
    }

    #[test]
    fn svg_dashes_stops_clips_and_anchors() {
        use crate::style::TextAnchor;
        let (doc, m) = styles(
            "p,a,,;p,b,,;p,c,,;p,d,,",
            "body { stroke-dasharray: 5, 3 2; stroke-dashoffset: 4px; text-anchor: middle; \
                    clip-rule: evenodd } \
             #a { stop-color: red; stop-opacity: 40%; clip-path: url(#clip) } \
             #b { stroke-dasharray: 0 0; text-anchor: end; stop-color: currentColor } \
             #c { stroke-dasharray: 1 -2; stroke-dashoffset: -3; text-anchor: left; clip-path: circle(5px) } \
             #d { stroke-dasharray: none; clip-rule: nonzero }",
        );
        let get = |id| m.get(doc.get_element_by_id(id).unwrap()).unwrap().clone();
        let a = get("a");
        assert_eq!(
            a.stroke_dasharray.as_deref(),
            Some(&[5.0, 3.0, 2.0][..]),
            "inherited"
        );
        assert_eq!(a.stroke_dashoffset, 4.0);
        assert_eq!((a.text_anchor, a.clip_evenodd), (TextAnchor::Middle, true));
        assert_eq!(a.stop_color, CColor::Rgba(Color::rgb(255, 0, 0)));
        assert_eq!(a.stop_opacity, 0.4);
        assert_eq!(a.clip_path.as_deref(), Some("clip"));
        let b = get("b");
        assert_eq!(b.stroke_dasharray, None, "all zeros is a solid line");
        assert_eq!(b.text_anchor, TextAnchor::End);
        assert_eq!(b.stop_color, CColor::Current);
        assert_eq!(b.clip_path, None, "not inherited");
        let c = get("c");
        assert_eq!(
            c.stroke_dasharray.as_deref(),
            Some(&[5.0, 3.0, 2.0][..]),
            "a negative dash is invalid"
        );
        assert_eq!(c.stroke_dashoffset, -3.0, "a negative offset is fine");
        assert_eq!(c.text_anchor, TextAnchor::Middle, "invalid ignored");
        assert_eq!(c.clip_path, None, "basic shapes are not supported");
        let d = get("d");
        assert_eq!((d.stroke_dasharray.clone(), d.clip_evenodd), (None, false));
    }

    #[test]
    fn svg_mask_and_marker_properties() {
        let (doc, m) = styles(
            "p,a,,;p,b,,;p,c,,",
            "body { marker: url(#m) } \
             #a { mask: url(#k); mask-type: alpha; marker-mid: none } \
             #b { mask: url(#k); mask: none; marker-end: url(\"#e\"); mask-type: bogus } \
             #c { mask: linear-gradient(red, blue) }",
        );
        let get = |id| m.get(doc.get_element_by_id(id).unwrap()).unwrap().clone();
        let a = get("a");
        assert_eq!((a.mask.as_deref(), a.mask_type_alpha), (Some("k"), true));
        assert_eq!(a.marker_start.as_deref(), Some("m"), "inherited");
        assert_eq!(a.marker_mid, None);
        assert_eq!(a.marker_end.as_deref(), Some("m"));
        let b = get("b");
        assert_eq!((b.mask.clone(), b.mask_type_alpha), (None, false));
        assert_eq!(b.marker_end.as_deref(), Some("e"));
        assert_eq!(b.marker_mid.as_deref(), Some("m"));
        assert_eq!(get("c").mask, None, "an image is not a `<mask>` reference");
    }

    #[test]
    fn svg_presentation_attributes_and_hidden_sprites() {
        let doc = cs_html::parse_document(
            "<svg style='display:none'><symbol id=s><path id=p fill=red font-size=12 \
             stroke-dasharray='4 2' text-anchor='end'/></symbol></svg>",
            false,
        );
        let m = crate::Cascade::new().compute(
            &doc,
            &crate::MediaContext {
                width: 800.0,
                height: 600.0,
                dpr: 1.0,
                dark: false,
            },
            &crate::ElementState::default(),
        );
        let p = doc.get_element_by_id("p").unwrap();
        assert!(m.get(p).is_none(), "not rendered where it is");
        let s = m.get_svg(p).expect("styled for use");
        assert_eq!(s.fill, crate::style::SvgPaint::Color(Color::rgb(255, 0, 0)));
        assert_eq!(s.font_size, 12.0, "a bare number is user units");
        assert_eq!(s.stroke_dasharray.as_deref(), Some(&[4.0, 2.0][..]));
        assert_eq!(s.text_anchor, crate::style::TextAnchor::End);
    }

    #[test]
    fn svg_paint_properties() {
        use crate::style::{LineCap, LineJoin, SvgPaint};
        let (doc, m) = styles(
            "p,a,,;p,b,,;p,c,,;p,d,,;p,e,,",
            "body { fill: blue; stroke-width: 2px; stroke-opacity: .25 } \
             #a { fill: red; stroke: #00f; stroke-width: 3; fill-opacity: 50% } \
             #c { fill: currentColor; stroke: none } \
             #d { fill: url(#g) green; stroke: url(#g) } \
             #e { fill: bogus; stroke-width: -2; stroke-linejoin: round; stroke-linecap: square; fill-rule: evenodd; stroke-miterlimit: 7 }",
        );
        let get = |id| m.get(doc.get_element_by_id(id).unwrap()).unwrap().clone();
        let a = get("a");
        assert_eq!(a.fill, SvgPaint::Color(Color::rgb(255, 0, 0)));
        assert_eq!(a.stroke, SvgPaint::Color(Color::rgb(0, 0, 255)));
        assert_eq!(
            (a.stroke_width, a.fill_opacity, a.stroke_opacity),
            (3.0, 0.5, 0.25)
        );
        let b = get("b");
        assert_eq!(b.fill, SvgPaint::Color(Color::rgb(0, 0, 255)), "inherited");
        assert_eq!((b.stroke.clone(), b.stroke_width), (SvgPaint::None, 2.0));
        let c = get("c");
        assert_eq!(
            (c.fill.clone(), c.stroke.clone()),
            (SvgPaint::Current, SvgPaint::None)
        );
        let d = get("d");
        let url = |id: &str, fallback| {
            SvgPaint::Url(std::sync::Arc::new(crate::style::SvgUrl {
                id: id.to_string(),
                fallback,
            }))
        };
        assert_eq!(
            d.fill,
            url("g", SvgPaint::Color(Color::rgb(0, 128, 0))),
            "a reference with its fallback"
        );
        assert_eq!(d.stroke, url("g", SvgPaint::None), "no fallback: none");
        let e = get("e");
        assert_eq!(
            e.fill,
            SvgPaint::Color(Color::rgb(0, 0, 255)),
            "invalid ignored"
        );
        assert_eq!(e.stroke_width, 2.0, "negative width ignored");
        assert_eq!(
            (e.stroke_linejoin, e.stroke_linecap),
            (LineJoin::Round, LineCap::Square)
        );
        assert!(e.fill_evenodd);
        assert_eq!(e.stroke_miterlimit, 7.0);
        let top = get("a");
        assert_eq!(top.stroke_linejoin, LineJoin::Miter);
    }

    #[test]
    fn svg_presentation_attributes_have_zero_specificity() {
        use crate::style::SvgPaint;
        let mut doc = cs_dom::Document::new();
        let attr = |n: &str, v: &str| cs_dom::Attr {
            name: n.into(),
            value: v.into(),
        };
        let html = doc.create_element("html", cs_dom::Namespace::Html, vec![]);
        doc.append_child(cs_dom::ROOT, html);
        let body = doc.create_element("body", cs_dom::Namespace::Html, vec![]);
        doc.append_child(html, body);
        let svg = doc.create_element(
            "svg",
            cs_dom::Namespace::Svg,
            vec![attr("fill", "red"), attr("stroke", "blue; display: none")],
        );
        doc.append_child(body, svg);
        let a = doc.create_element(
            "rect",
            cs_dom::Namespace::Svg,
            vec![
                attr("id", "a"),
                attr("fill", "green"),
                attr("stroke-width", "5"),
            ],
        );
        doc.append_child(svg, a);
        let b = doc.create_element(
            "rect",
            cs_dom::Namespace::Svg,
            vec![
                attr("id", "b"),
                attr("fill", "green"),
                attr("style", "fill: yellow"),
            ],
        );
        doc.append_child(svg, b);
        // an HTML element's `fill` attribute is not a presentation attribute
        let p = doc.create_element(
            "p",
            cs_dom::Namespace::Html,
            vec![attr("id", "p"), attr("fill", "green")],
        );
        doc.append_child(body, p);
        let mut c = Cascade::new();
        let ctx = MediaContext {
            width: 800.0,
            height: 600.0,
            dpr: 1.0,
            dark: false,
        };
        c.add_author_sheet(
            "#b, #a { fill: purple } #a { fill: orange }",
            &|u| u.to_string(),
            &ctx,
        );
        let m = c.compute(&doc, &ctx, &ElementState::default());
        let s = |n| m.get(n).unwrap();
        assert_eq!(s(svg).fill, SvgPaint::Color(Color::rgb(255, 0, 0)));
        assert_eq!(
            s(svg).stroke,
            SvgPaint::None,
            "an injected declaration is dropped"
        );
        assert_ne!(s(svg).display, Display::None);
        assert_eq!(
            s(a).fill,
            SvgPaint::Color(Color::rgb(255, 165, 0)),
            "a stylesheet beats the attribute"
        );
        assert_eq!(s(a).stroke_width, 5.0);
        assert_eq!(s(b).fill, SvgPaint::Color(Color::rgb(255, 255, 0)));
        let p = doc.get_element_by_id("p").unwrap();
        assert_eq!(s(p).fill, SvgPaint::Color(Color::BLACK));
    }

    #[test]
    fn conic_and_repeating_gradients_parse() {
        use crate::style::{BgImage, StopPos};
        let (doc, m) = styles(
            "div,a;div,b;div,c",
            "#a { background-image: conic-gradient(from 90deg at 25% 75%, red, blue 50%) } \
             #b { background-image: repeating-linear-gradient(45deg, red 0 10px, blue 10px 20px) } \
             #c { background-image: repeating-conic-gradient(red 0.125turn, blue 45deg) }",
        );
        let a = m.get(doc.get_element_by_id("a").unwrap()).unwrap();
        let BgImage::Conic(g) = &a.background_image else {
            panic!("not conic: {:?}", a.background_image)
        };
        assert_eq!(
            (g.from, g.at.clone()),
            (90.0, (Lp::Pct(25.0), Lp::Pct(75.0)))
        );
        assert_eq!(g.stops[1].1, Some(StopPos::Frac(0.5)));
        assert!(!g.repeating);
        let b = m.get(doc.get_element_by_id("b").unwrap()).unwrap();
        let BgImage::Linear(g) = &b.background_image else {
            panic!("not linear")
        };
        assert!(g.repeating && g.angle == 45.0);
        let pos: Vec<_> = g.stops.iter().map(|s| s.1).collect();
        assert_eq!(
            pos,
            [
                Some(StopPos::Frac(0.0)),
                Some(StopPos::Px(10.0)),
                Some(StopPos::Px(10.0)),
                Some(StopPos::Px(20.0))
            ],
            "two positions make two stops"
        );
        let c = m.get(doc.get_element_by_id("c").unwrap()).unwrap();
        let BgImage::Conic(g) = &c.background_image else {
            panic!("not conic")
        };
        assert!(g.repeating);
        assert_eq!(g.stops[0].1, Some(StopPos::Frac(0.125)));
        assert_eq!(
            g.stops[1].1,
            Some(StopPos::Frac(0.125)),
            "45deg is an eighth"
        );
    }

    #[test]
    fn shorthands() {
        let (doc, m) = styles(
            "div,a,,;div,b,,;div,c,,",
            "#a { margin: 1px 2px 3px; border: 2px solid rgb(1,2,3); background: #fff url(x.png) no-repeat center / cover; font: italic bold 12px/30px Georgia, serif; } \
             #b { flex: 1; border-top: thin dashed; float: left; display: inline; list-style: square inside } \
             #c { border-width: 0 4px; border-style: solid none; padding: 0 calc(10% + 1px) }",
        );
        let a = m.get(doc.get_element_by_id("a").unwrap()).unwrap();
        assert_eq!(a.margin[3], LpAuto::Lp(Lp::Px(2.0)));
        assert_eq!(a.margin[2], LpAuto::Lp(Lp::Px(3.0)));
        assert_eq!(a.border_width, [2.0; 4]);
        assert_eq!(a.border_color[1], CColor::Rgba(Color::rgb(1, 2, 3)));
        assert!(matches!(a.background_image, crate::style::BgImage::Url(ref u) if u == "x.png"));
        assert!(a.italic && a.font_weight == 700 && a.font_size == 12.0);
        assert_eq!(a.line_height, LineHeight::Px(30.0));
        let b = m.get(doc.get_element_by_id("b").unwrap()).unwrap();
        assert_eq!(
            (b.flex_grow, b.flex_basis.clone()),
            (1.0, LpAuto::Lp(Lp::Pct(0.0)))
        );
        assert_eq!(b.float, Float::Left);
        assert_eq!(b.display, Display::Block, "floats are blockified");
        assert_eq!(b.border_width[0], 1.0);
        assert_eq!(b.border_width[1], 0.0, "no style → width 0");
        assert_eq!(b.list_style_type, ListStyleType::Square);
        let c = m.get(doc.get_element_by_id("c").unwrap()).unwrap();
        assert_eq!(c.border_width, [0.0, 0.0, 0.0, 0.0]);
        assert_eq!(c.padding[1].resolve(100.0), 11.0);
    }

    #[test]
    fn negative_values_are_invalid_where_css_forbids_them() {
        // every property gets a valid value first: the negative one after
        // it is an invalid declaration, so the first one stays
        let (doc, m) = styles(
            "div,a,,;div,b,,;div,c,,;div,d,,;div,e,,",
            "#a { line-height: 30px; line-height: -2 } \
             #b { line-height: 30px; line-height: -20px } \
             #c { line-height: 30px; line-height: -10% } \
             #d { padding: 5px; padding: -3px; padding-top: -1px; padding-inline: -2px; \
                  width: 10px; width: -10px; height: 10px; height: -10%; min-width: 1px; \
                  min-width: -1px; max-width: 9px; max-width: -9px; border: 4px solid; \
                  border-width: -1px; border-top: -2px dashed; border-radius: 3px; \
                  border-radius: -3px; gap: 2px; gap: -2px; row-gap: -1px; flex-grow: 2; \
                  flex-grow: -1; flex-shrink: 3; flex-shrink: -1; flex-basis: 7px; \
                  flex-basis: -7px; flex: -1; border-spacing: 2px; border-spacing: -2px } \
             #e { margin-top: -5px; text-indent: -9px; letter-spacing: -1px; \
                  padding: calc(10px - 20px); width: calc(50% - 1000px); line-height: calc(-1px) }",
        );
        let get = |id: &str| m.get(doc.get_element_by_id(id).unwrap()).unwrap();
        for id in ["a", "b", "c"] {
            assert_eq!(get(id).line_height, LineHeight::Px(30.0), "#{id}");
        }
        let d = get("d");
        assert_eq!(
            d.padding,
            [Lp::Px(5.0), Lp::Px(5.0), Lp::Px(5.0), Lp::Px(5.0)]
        );
        assert_eq!(
            (&d.width, &d.height, &d.min_width, &d.max_width),
            (
                &LpAuto::Lp(Lp::Px(10.0)),
                &LpAuto::Lp(Lp::Px(10.0)),
                &LpAuto::Lp(Lp::Px(1.0)),
                &Some(Lp::Px(9.0))
            )
        );
        assert_eq!(d.border_width, [4.0; 4]);
        assert_eq!(d.border_style[0], crate::style::BorderStyle::Solid);
        assert_eq!(d.border_radius[0], Lp::Px(3.0));
        assert_eq!((&d.row_gap, &d.column_gap), (&Lp::Px(2.0), &Lp::Px(2.0)));
        assert_eq!((d.flex_grow, d.flex_shrink), (2.0, 3.0));
        assert_eq!(d.flex_basis, LpAuto::Lp(Lp::Px(7.0)));
        assert_eq!(d.border_spacing, (2.0, 2.0));
        // negative values are fine where CSS allows them...
        let e = get("e");
        assert_eq!(e.margin[0], LpAuto::Lp(Lp::Px(-5.0)));
        assert_eq!(e.text_indent, Lp::Px(-9.0));
        assert_eq!(e.letter_spacing, -1.0);
        // ...and a negative calc() is clamped to 0, not invalid
        assert_eq!(e.padding[0].resolve(100.0), 0.0);
        assert_eq!(e.width.resolve(100.0), Some(0.0));
        assert_eq!(e.line_height, LineHeight::Px(0.0));
    }

    #[test]
    fn lengths_are_clamped_to_a_finite_range() {
        // Chromium's layout units saturate at about 2^25 px
        const MAX: f32 = 33_554_432.0;
        let (doc, m) = styles(
            "div,a,,;div,b,,",
            "#a { width: calc(1e308px * 10); height: 1e30px; margin-left: -1e30px; \
                  padding-top: calc(1e400px - 1e400px); min-height: 1e39px; \
                  max-width: 1e30%; line-height: 1e30; text-indent: calc(-1e308px * 10) } \
             #b { width: calc(100% + 1e308px * 10); height: calc(100% * 1e38 * 10); top: 1e30% }",
        );
        let a = m.get(doc.get_element_by_id("a").unwrap()).unwrap();
        assert_eq!(a.width.resolve(800.0), Some(MAX), "calc(1e308px * 10)");
        assert_eq!(a.height.resolve(800.0), Some(MAX));
        assert_eq!(a.margin[3].resolve(800.0), Some(-MAX));
        assert_eq!(a.padding[0].resolve(800.0), 0.0, "NaN becomes 0");
        assert_eq!(a.min_height.resolve(800.0), Some(MAX));
        assert_eq!(a.max_width.as_ref().unwrap().resolve(800.0), MAX);
        assert_eq!(a.line_height_px(), MAX);
        assert_eq!(a.text_indent.resolve(800.0), -MAX);
        let b = m.get(doc.get_element_by_id("b").unwrap()).unwrap();
        for basis in [0.0, 800.0, f32::MAX] {
            assert_eq!(b.width.resolve(basis), Some(MAX), "basis {basis}");
            assert!(b.height.resolve(basis).is_some_and(f32::is_finite));
            assert!(b.inset[0].resolve(basis).is_some_and(f32::is_finite));
        }
    }

    #[test]
    fn fieldset_border_and_deprecated_system_colors() {
        use crate::style::BorderStyle;
        // the UA sheet draws fieldsets with `threedface`, one of the
        // deprecated system colours CSS Color 4 keeps (section 6.2)
        let (doc, m) = styles(
            "fieldset,f,,;div,a,,;div,b,,",
            "#a { border: 2px solid ThreeDShadow } \
             #b { color: red; color: WindowText; background-color: InfoBackground }",
        );
        let get = |id: &str| m.get(doc.get_element_by_id(id).unwrap()).unwrap();
        let f = get("f");
        assert_eq!(f.border_style, [BorderStyle::Groove; 4], "fieldset");
        assert_eq!(f.border_width, [2.0; 4], "fieldset");
        assert_eq!(f.border_color[0], CColor::Rgba(Color::rgb(239, 239, 239)));
        let a = get("a");
        assert_eq!(
            (a.border_style[0], a.border_width[0], a.border_color[0]),
            (BorderStyle::Solid, 2.0, CColor::Rgba(Color::rgb(0, 0, 0)))
        );
        let b = get("b");
        assert_eq!(b.color, Color::rgb(0, 0, 0));
        assert_eq!(b.background_color, CColor::Rgba(Color::rgb(255, 255, 255)));
        // all of them, with Chromium's light-scheme values (CEF 156)
        let (black, white, face, grey) = (0x000000, 0xffffff, 0xefefef, 0x808080);
        for (name, v) in [
            ("ActiveBorder", black),
            ("ActiveCaption", white),
            ("AppWorkspace", white),
            ("Background", white),
            ("ButtonHighlight", face),
            ("ButtonShadow", face),
            ("CaptionText", black),
            ("InactiveBorder", black),
            ("InactiveCaption", white),
            ("InactiveCaptionText", grey),
            ("InfoBackground", white),
            ("InfoText", black),
            ("Menu", white),
            ("MenuText", black),
            ("Scrollbar", white),
            ("ThreeDDarkShadow", black),
            ("ThreeDFace", face),
            ("ThreeDHighlight", black),
            ("ThreeDLightShadow", black),
            ("ThreeDShadow", black),
            ("Window", white),
            ("WindowFrame", black),
            ("WindowText", black),
        ] {
            let want = Color::rgb((v >> 16) as u8, (v >> 8) as u8, v as u8);
            assert_eq!(values::named_color(name), Some(want), "{name}");
        }
    }

    #[test]
    fn decoration_style_thickness_radii_and_object_position() {
        use crate::style::DecoStyle;
        let (doc, m) = styles(
            "div,a,,;div,b,,;div,c,,",
            "#a { text-decoration: underline wavy red 3px; border-radius: 25px / 12px 6px; \
                  object-position: left 10px } \
             #b { text-decoration: underline dotted; text-decoration-style: dashed; \
                  text-decoration-thickness: 2px; border-top-left-radius: 4px 9px } \
             #c { text-decoration: overline double; text-decoration-line: line-through }",
        );
        let get = |id: &str| m.get(doc.get_element_by_id(id).unwrap()).unwrap();
        let a = get("a");
        assert!(a.text_decoration.underline);
        assert_eq!(a.text_decoration.style, DecoStyle::Wavy);
        assert_eq!(a.text_decoration.thickness, Some(Lp::Px(3.0)));
        assert_eq!(a.border_radius, [25.0, 25.0, 25.0, 25.0].map(Lp::Px));
        assert_eq!(
            a.border_radius_y,
            [Lp::Px(12.0), Lp::Px(6.0), Lp::Px(12.0), Lp::Px(6.0)]
        );
        assert_eq!(a.object_position, (Lp::Pct(0.0), Lp::Px(10.0)));
        let b = get("b");
        assert_eq!(b.text_decoration.style, DecoStyle::Dashed);
        assert_eq!(b.text_decoration.thickness, Some(Lp::Px(2.0)));
        assert_eq!(
            (&b.border_radius[0], &b.border_radius_y[0]),
            (&Lp::Px(4.0), &Lp::Px(9.0))
        );
        // -line changes the lines only, and keeps the style
        let c = get("c");
        assert!(c.text_decoration.line_through && !c.text_decoration.overline);
        assert_eq!(c.text_decoration.style, DecoStyle::Double);
    }
}
