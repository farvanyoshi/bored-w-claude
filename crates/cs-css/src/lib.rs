//! # cs-css — CSS from scratch
//!
//! * [`tokenizer`] / [`parser`]: CSS Syntax Level 3 (with nesting)
//! * [`selector`]: Selectors Level 4 subset, specificity, matching
//! * [`values`]: lengths with calc(), colors
//! * [`media`]: media queries and @supports
//! * [`style`]: the computed style of an element
//! * [`cascade`]: UA sheet, presentational hints, author sheets, inline
//!   styles, custom properties → a [`cascade::StyleMap`]

pub mod cascade;
pub mod media;
pub mod parser;
pub mod selector;
pub mod style;
pub mod tokenizer;
pub mod values;

pub use cascade::{Cascade, StyleMap};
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
}
