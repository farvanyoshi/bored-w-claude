//! Layers, scopes, containers, registered properties, `revert` and resting
//! animations. The expectations are what Chromium 159 computes.

use std::collections::HashMap;

use super::*;
use crate::style::Display;
use crate::values::{CColor, Color, LpAuto};

const RED: Color = Color::rgb(255, 0, 0);
const LIME: Color = Color::rgb(0, 255, 0);
const BLUE: Color = Color::rgb(0, 0, 255);

/// Style a page with its `<style>` sheets; `sizes` are container sizes by
/// element id.
fn page(html: &str, sizes: &[(&str, (f32, f32))]) -> (Document, StyleMap) {
    let doc = cs_html::parse_document(html, false);
    let ctx = MediaContext {
        width: 300.0,
        height: 150.0,
        dpr: 1.0,
        dark: false,
    };
    let mut c = Cascade::new();
    for st in doc.elements_by_tag(cs_dom::ROOT, "style") {
        let source = SheetSource {
            scope_root: doc.parent(st),
            ..Default::default()
        };
        c.add_sheet(&doc.text_content(st), &|u| u.to_string(), &ctx, source);
    }
    let sizes: HashMap<_, _> = sizes
        .iter()
        .map(|(id, s)| (doc.get_element_by_id(id).unwrap(), *s))
        .collect();
    c.set_container_sizes(sizes);
    let m = c.compute(&doc, &ctx, &ElementState::default());
    (doc, m)
}

fn style_of(css: &str, body: &str, sizes: &[(&str, (f32, f32))]) -> ComputedStyle {
    let (doc, m) = page(&format!("<style>{css}</style>{body}"), sizes);
    let t = doc.get_element_by_id("t").unwrap();
    (**m.get(t).unwrap()).clone()
}

fn style(css: &str) -> ComputedStyle {
    style_of(css, "<p id=t class=c>x</p>", &[])
}

#[test]
fn layers() {
    for (css, want) in [
        ("@layer a{ p{color:red} @layer b{p{color:lime}} }", RED),
        (
            "@layer a{ p{color:red!important} @layer b{p{color:lime!important}} }",
            LIME,
        ),
        (
            "@layer b,a; @layer a{p{color:red}} @layer b{#t{color:lime}}",
            RED,
        ),
        ("@layer a{#t{color:red}} p{color:lime}", LIME),
        ("@layer {#t{color:red}} @layer {p{color:lime}}", LIME),
        (
            "@layer a.b{p{color:red}} @layer a{@layer b{p{color:lime}} @layer c{p{color:blue}}}",
            BLUE,
        ),
        ("@layer a b{p{color:red}}", Color::BLACK),
        ("p{@layer x{color:red} color:lime}", LIME),
        (
            "@layer a{p{color:lime!important}} #t{color:red!important}",
            LIME,
        ),
    ] {
        assert_eq!(style(css).color, want, "{css}");
    }
    let s = style_of("@layer a{p{color:red}}", "<p id=t style='color:lime'>", &[]);
    assert_eq!(s.color, LIME, "inline styles are above all layers");
}

#[test]
fn layered_imports_nest() {
    let doc = cs_html::parse_document("<p id=t>", false);
    let ctx = MediaContext::default();
    let mut c = Cascade::new();
    let src = |layer: &[&str], leading| SheetSource {
        layer: layer.iter().map(|s| s.to_string()).collect(),
        leading_layers_only: leading,
        ..Default::default()
    };
    let main =
        "@layer low, high; @import url(x.css) layer(high) screen; @layer low { p { color: red } }";
    let id = |u: &str| u.to_string();
    c.add_sheet(main, &id, &ctx, src(&[], true));
    c.add_sheet("p { color: lime }", &id, &ctx, src(&["high"], false));
    assert_eq!(c.add_sheet(main, &id, &ctx, src(&[], false)), ["x.css"]);
    let m = c.compute(&doc, &ctx, &ElementState::default());
    assert_eq!(
        m.get(doc.get_element_by_id("t").unwrap()).unwrap().color,
        LIME
    );
    let rules =
        parse_stylesheet("@import 'a' layer; @import 'b' layer(x.y) supports(color: red) print;");
    let Rule::Import { layer, .. } = &rules[0] else {
        panic!()
    };
    assert_eq!(*layer, Some(None));
    let Rule::Import {
        layer,
        supports,
        media,
        ..
    } = &rules[1]
    else {
        panic!()
    };
    assert_eq!(*layer, Some(Some(vec!["x".into(), "y".into()])));
    assert!(supports.is_some() && media.len() == 1);
}

#[test]
fn revert_and_revert_layer() {
    for (css, want) in [
        (
            "@layer a{p{color:lime}} @layer b{p{color:red;color:revert-layer}}",
            LIME,
        ),
        (
            "@layer a{p{color:lime}} p{color:red} #t{color:revert-layer}",
            LIME,
        ),
        (
            "@layer a{p{color:lime}} @layer b{p{color:red;} #t{color:revert-layer!important}}",
            LIME,
        ),
        ("body{color:lime} p{color:red} #t{color:revert}", LIME),
        ("body{color:lime} p{color:red} #t{all:revert}", LIME),
    ] {
        assert_eq!(style(css).color, want, "{css}");
    }
    let s = style("p{display:inline;margin:0;font-size:9px} #t{display:revert;margin:revert;font-size:revert}");
    assert_eq!((s.display, s.font_size), (Display::Block, 16.0));
    assert_eq!(s.margin[0].resolve(0.0), Some(16.0), "the UA sheet's 1em");
    let s = style("p{all:unset}");
    assert_eq!(
        (s.display, s.margin[0].resolve(0.0)),
        (Display::Inline, Some(0.0))
    );
    let s = style_of("h1{all:unset}", "<h1 id=t>", &[]);
    assert_eq!((s.font_size, s.font_weight), (16.0, 400));
}

#[test]
fn custom_properties() {
    for (css, want) in [
        ("p{--a:initial;color:var(--a,lime)} body{--a:red}", LIME),
        ("body{--a:lime} p{--a:red} #t{--a:inherit;color:var(--a)}", LIME),
        ("@layer a{p{--a:lime}} @layer b{p{--a:red;--a:revert-layer;color:var(--a)}}", LIME),
        ("@property --a{syntax:'<color>';inherits:false;initial-value:lime} body{--a:red} p{color:var(--a)}", LIME),
        ("@property --a{syntax:'*';inherits:true;initial-value:lime} p{color:var(--a)}", LIME),
        ("@property --a{syntax:'<color>';initial-value:lime} p{color:var(--a,red)}", RED),
        ("p{--a:var(--b);--b:var(--a);color:var(--a,lime)}", LIME),
    ] {
        let got = style(css).color;
        assert_eq!(got, want, "{css}");
    }
    let s = style("p{padding-left:max(3px,env(safe-area-inset-left));padding-top:env(foo,4px)}");
    assert_eq!(
        [&s.padding[3], &s.padding[0]].map(|p| p.resolve(0.0)),
        [3.0, 4.0]
    );
    // 2^16 copies are not made
    let mut css = "p{--v0:a a a a".to_string();
    for i in 1..16 {
        let j = i - 1;
        css += &format!(";--v{i}:var(--v{j}) var(--v{j}) var(--v{j}) var(--v{j})");
    }
    assert!(!style(&(css + "}")).custom.contains_key("--v15"));
}

#[test]
fn nesting_keeps_the_order() {
    assert_eq!(style("p{color:red;&{color:blue} color:lime}").color, LIME);
    let (doc, m) = page(
        "<style>p::before{content:'x'; @media all {color:red} color:lime}</style><p id=t>",
        &[],
    );
    let t = doc.get_element_by_id("t").unwrap();
    assert_eq!(m.before[&t].color, LIME, "declarations of a pseudo-element");
}

#[test]
fn scopes() {
    let (doc, m) = page(
        "<style>
        @scope (.a) { .a { color: red } img, .x { color: lime } :scope { background: lime } & > .y { color: blue } }
        @scope (.b) to (.b) { .z { color: red } }
        @scope (.c) to (:scope) { .w { color: red } }
        @scope (.c) to (.lim) { .lim { color: red } .in { color: red } }
        @scope (.d) { > .k { color: red } }
        @scope (.near) { .t { color: lime } } @scope (.far) { .t { color: red } }
        @scope (.s) { .p .q { color: red } }
        @scope (.n) { .m { & .l { color: red } } }
        @scope (.g) { .g:is(&) { color: red } }
        @scope (.u) { color: red; @scope (.v) { .i { color: lime } } }
        </style>
        <div class=a id=a1><p class=x id=x></p><p class=y id=y></p><div class=a id=a2></div></div>
        <div class=b><i class=z id=z1></i></div>
        <div class=c><i class=w id=w></i><div class=lim id=lim><i class=in id=in></i></div></div>
        <div class=d><i class=k id=k1></i><b><i class=k id=k2></i></b></div>
        <div class=far><div class=near><i class=t id=n></i></div></div>
        <div class=p><div class=s><i class=q id=q1></i><b class=p><i class=q id=q2></i></b></div></div>
        <div class=n><i class=m><i class=l id=l></i></i></div><div class=g id=g></div>
        <div class=v><i class=i id=i1></i></div><div class=u id=u><b class=v><i class=i id=i2></i></b></div>
        <div><style>@scope { p { color: red } :scope { background: red } }</style><p id=imp></p></div><p id=imp2></p>",
        &[],
    );
    let color = |id: &str| m.get(doc.get_element_by_id(id).unwrap()).unwrap().color;
    for (id, want) in [
        ("a1", Color::BLACK),
        ("a2", RED),
        ("x", LIME),
        ("y", BLUE),
        ("z1", RED),
        ("w", Color::BLACK),
        ("lim", Color::BLACK),
        ("in", Color::BLACK),
        ("k1", RED),
        ("k2", Color::BLACK),
        ("n", LIME),
        ("q1", Color::BLACK),
        ("q2", RED),
        ("l", RED),
        ("g", RED),
        ("i1", Color::BLACK),
        ("i2", LIME),
        ("u", RED),
        ("imp", RED),
        ("imp2", Color::BLACK),
    ] {
        assert_eq!(color(id), want, "#{id}");
    }
    let bg = |id: &str| {
        m.get(doc.get_element_by_id(id).unwrap())
            .unwrap()
            .background_color
    };
    assert_eq!(
        (bg("a1"), bg("a2")),
        (CColor::Rgba(LIME), CColor::Rgba(LIME))
    );
}

#[test]
fn container_queries() {
    const BODY: &str = "<div id=d><p id=t>x</p></div>";
    let div = |w, h| [("d", (w, h))];
    let lime = |css: &str, w: f32| style_of(css, BODY, &div(w, 50.0)).color == LIME;
    let inline = "div{container-type:inline-size;font-size:32px}";
    for (cond, want) in [
        ("(width >= 10em)", true),
        ("(width > 11em)", false),
        ("(min-width: 100px) and (max-width: 400px)", true),
        ("not (width > 1px)", false),
        ("not (width > 400px)", true),
        ("not (foo: bar)", false),
        ("(width > 1px) or (foo: bar)", false),
        ("(height > 1px)", false),
        ("(orientation: landscape)", false),
        ("(hover)", false),
        ("nope (width > 1px)", false),
    ] {
        let css = format!("{inline} @container {cond} {{p{{color:lime}}}}");
        assert_eq!(lime(&css, 320.0), want, "{cond}");
    }
    let size = "div{container:Box other / size}";
    for (cond, want) in [
        ("Box (height > 40px)", true),
        ("box (height > 40px)", false),
        ("other (aspect-ratio > 2)", true),
        ("(orientation: landscape)", true),
        ("Box", true),
    ] {
        let css = format!("{size} @container {cond} {{p{{color:lime}}}}");
        assert_eq!(lime(&css, 320.0), want, "{cond}");
    }
    // no size yet, no container, and an element is not its own container
    let css = format!("{inline} @container (width > 1px) {{p{{color:lime}}}}");
    assert_ne!(style_of(&css, BODY, &[]).color, LIME);
    assert_ne!(
        style("@container not (width > 1px) {p{color:lime}}").color,
        LIME
    );
    let (doc, m) = page(
        "<style>p{container-type:inline-size} @container (width>1px){p{color:red} p::before{content:'x';color:lime;width:50cqw}}</style><p id=t>x",
        &[("t", (90.0, 10.0))],
    );
    let t = doc.get_element_by_id("t").unwrap();
    assert_eq!(m.get(t).unwrap().color, Color::BLACK);
    assert_eq!(
        (m.before[&t].color, m.before[&t].width.resolve(0.0)),
        (LIME, Some(45.0))
    );
    assert_eq!(m.containers, [t]);
}

#[test]
fn style_queries_and_container_units() {
    const BODY: &str = "<div id=d><p id=t>x</p></div>";
    for (cond, want) in [
        ("style(--x: 1)", true),
        ("style(--x)", true),
        ("style(--x:2)", false),
        ("style(--y)", false),
        ("not style(--x: 2)", true),
        ("(style(--x: 1))", true),
    ] {
        let css = format!("div{{--x: 1}} @container {cond} {{p{{color:lime}}}}");
        assert_eq!(style_of(&css, BODY, &[]).color == LIME, want, "{cond}");
    }
    let css = "div{container-type:inline-size} p{width:10cqw;height:10cqh}";
    let s = style_of(css, BODY, &[("d", (200.0, 50.0))]);
    let px = |l: &LpAuto| l.resolve(0.0);
    assert_eq!(
        (px(&s.width), px(&s.height)),
        (Some(20.0), Some(15.0)),
        "no block container: the viewport"
    );
}

#[test]
fn animations_show_where_they_rest() {
    const LAST: &str = "@keyframes a{from{color:red}to{color:lime}}";
    for (css, want) in [
        (format!("{LAST} p{{animation:a 1s both;color:blue}}"), LIME),
        (format!("{LAST} p{{animation:a 1s;color:blue}}"), BLUE),
        (format!("{LAST} p{{animation:a 1s infinite;color:blue}}"), LIME),
        (format!("{LAST} p{{animation:a 1s both;color:blue!important}}"), BLUE),
        (format!("{LAST} p{{animation:nope 1s both;color:blue}}"), BLUE),
        ("@keyframes a{to{color:red}} @keyframes a{to{color:lime}} p{animation:a 1s both}".into(), LIME),
        ("@layer x{@keyframes a{to{color:red}}} @layer y; @layer y{@keyframes a{to{color:lime}}} @layer x{p{animation:a 1s both}}".into(), LIME),
        ("@keyframes a{to{color:var(--c)}} p{--c:lime;animation:a 1s both}".into(), LIME),
        ("@keyframes a{50%{color:red}} p{animation:a 1s both;color:lime}".into(), LIME),
        ("@keyframes a{0%{color:red}50%{color:lime}to{color:red}} p{animation:a 1s -.6s paused}".into(), LIME),
        ("@keyframes a{to{color:red!important}} p{animation:a 1s both;color:lime}".into(), LIME),
        ("@-webkit-keyframes 'a b'{0%,100%{color:lime}} p{-webkit-animation:'a b' 1s both}".into(), LIME),
    ] {
        assert_eq!(style(&css).color, want, "{css}");
    }
    let s = style_of(
        "@keyframes a{to{color:lime;animation-name:b}} p{animation:a 1s both}",
        "<p id=t style='color:red'>",
        &[],
    );
    assert_eq!(s.color, LIME, "above inline styles");
    assert_eq!(s.motion().animations()[0].name.as_deref(), Some("a"));
}

#[test]
fn currentcolor_mixes_with_the_elements_colour() {
    let s =
        style("p{background:color-mix(in srgb,currentcolor 50%,white);color:red} body{color:blue}");
    assert_eq!(s.background_color, CColor::Rgba(Color::rgb(255, 128, 128)));
    let s = style("body{color:red} p{color:color-mix(in srgb,currentcolor,blue)}");
    assert_eq!(
        s.color,
        Color::rgb(128, 0, 128),
        "`color` mixes with the parent's"
    );
}

#[test]
fn supports_the_new_features() {
    for (name, value, want) in [
        ("color", "oklch(0.7 0.1 200)", true),
        ("color", "color-mix(in oklab, red, blue)", true),
        ("width", "round(up, 10px, 3px)", true),
        ("filter", "blur(4px)", true),
        ("filter", "blur(red)", false),
        ("animation", "a 1s", true),
        ("animation", "1s 1s 1s", false),
        ("transition", "opacity 1s", true),
        ("clip-path", "circle(50%)", true),
        ("container-type", "inline-size", true),
        ("grid-template-rows", "subgrid", true),
        ("position", "sticky", true),
        ("animation-timeline", "scroll()", false),
    ] {
        assert_eq!(supports_declaration(name, value), want, "{name}: {value}");
    }
}

fn ids(doc: &Document, m: &StyleMap, ids: &[&str]) -> Vec<Arc<ComputedStyle>> {
    let of = |i: &&str| m.get(doc.get_element_by_id(i).unwrap()).unwrap().clone();
    ids.iter().map(of).collect()
}

/// Equal elements share a style, also from one pass to the next.
#[test]
fn styles_are_shared_and_kept() {
    let html = "<ul><li id=a>1<li id=b>2<li id=c class=x>3<li id=d style=color:red>4\
                <li id=e style=color:red>5</ul><ol><li id=f>6</ol>";
    let mut doc = cs_html::parse_document(html, false);
    let ctx = MediaContext::default();
    let mut c = Cascade::new();
    c.add_author_sheet(".x{color:lime} .y li{color:blue}", &|u| u.into(), &ctx);
    let state = ElementState::default();
    let all = ["a", "b", "c", "d", "e", "f"];
    let m = c.compute(&doc, &ctx, &state);
    let before = ids(&doc, &m, &all);
    assert!(Arc::ptr_eq(&before[0], &before[1]));
    assert!(Arc::ptr_eq(&before[3], &before[4]));
    assert_eq!((before[2].color, before[3].color), (LIME, RED));
    // the parent's style differs
    assert!(!Arc::ptr_eq(&before[0], &before[5]));

    crate::stats::reset();
    let b = doc.get_element_by_id("b").unwrap();
    doc.set_attr(b, "class", "x");
    let after = ids(&doc, &c.compute(&doc, &ctx, &state), &all);
    assert_eq!(crate::stats::styles_built(), 0, "li.x was known already");
    for i in [0, 2, 3, 4, 5] {
        assert!(Arc::ptr_eq(&before[i], &after[i]), "{}", all[i]);
    }
    assert!(Arc::ptr_eq(&after[1], &after[2]));

    // a class on an ancestor that a selector asks for
    let ul = doc.parent(b).unwrap();
    doc.set_attr(ul, "class", "y");
    let after = ids(&doc, &c.compute(&doc, &ctx, &state), &all);
    assert_eq!((after[0].color, after[1].color), (BLUE, BLUE));
    assert_ne!(after[5].color, BLUE);

    // another viewport: nothing old may stay
    let wide = MediaContext {
        width: 999.0,
        ..ctx
    };
    let li = c.compute(&doc, &wide, &state);
    assert!(!Arc::ptr_eq(&ids(&doc, &li, &all)[0], &after[0]));
}

/// The ancestor filter rules out no selector that matches.
#[test]
fn ancestors_beyond_siblings() {
    let body = "<div class=a><p>1</p><section><b>2</b><i id=t>3</i></section></div>";
    for sel in [
        ".a p ~ section b + i",
        ".a > p + section > i",
        "DIV.a I",
        ":is(.a, .z) i",
        ":is(b, i):last-child",
        ":where(#t)",
        ":is(:is(i, u), .q)",
        "html body .a i",
    ] {
        let s = style_of(&format!("{sel}{{color:lime}}"), body, &[]);
        assert_eq!(s.color, LIME, "{sel}");
    }
    for sel in [".b i", "p i", ":is(.b) i", "#x i"] {
        let s = style_of(&format!("{sel}{{color:lime}}"), body, &[]);
        assert_ne!(s.color, LIME, "{sel}");
    }
}
