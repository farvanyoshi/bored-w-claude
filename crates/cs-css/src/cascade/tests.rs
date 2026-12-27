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

/// A custom property that changes on a container matters below elements that
/// set their own value, whose styles stay the same.
#[test]
fn style_queries_follow_changes() {
    let css = "#d{container-name:n;--x:1} .on{--x:2!important} div div{--x:3}\
               @container n style(--x: 2){p{color:lime}}";
    let mut doc = cs_html::parse_document("<div id=d><div><p id=t>x</div></div>", false);
    let (ctx, state) = (MediaContext::default(), ElementState::default());
    let mut c = Cascade::new();
    c.add_author_sheet(css, &|u| u.into(), &ctx);
    let mut map = c.compute(&doc, &ctx, &state);
    doc.take_changes();
    let [d, t] = ["d", "t"].map(|i| doc.get_element_by_id(i).unwrap());
    for (class, want) in [("on", true), ("", false), ("on", true)] {
        doc.set_attr(d, "class", class);
        let changes = doc.take_changes();
        let r = c.update(&doc, &ctx, &state, &mut map, &changes);
        assert_eq!(r.err(), None, "{class}");
        assert_eq!(map.get(t).unwrap().color == LIME, want, "{class}");
    }
}

/// A `:has()` on the root costs a full pass only when its answer changes.
#[test]
fn has_reaches_what_it_changes() {
    let css = "html:has(.open) p{color:lime} li:has(> .hot){color:red}";
    let html = "<div id=d></div><ul><li id=l><b id=b>x</b></ul>".to_string() + &"<p>y".repeat(50);
    let mut doc = cs_html::parse_document(&html, false);
    let (ctx, state) = (MediaContext::default(), ElementState::default());
    let mut c = Cascade::new();
    c.add_author_sheet(css, &|u| u.into(), &ctx);
    let mut map = c.compute(&doc, &ctx, &state);
    doc.take_changes();
    let [d, l, b] = ["d", "l", "b"].map(|i| doc.get_element_by_id(i).unwrap());
    let p = doc.children(doc.body().unwrap()).last().unwrap();
    for (n, class, lime, red, most) in [
        // the first time, the old answer is not known
        (d, "open", true, false, 60),
        (b, "open", true, false, 2),
        (d, "", true, false, 1),
        (b, "hot", false, true, 60),
        (d, "hot", false, true, 1),
        (b, "", false, false, 2),
    ] {
        doc.set_attr(n, "class", class);
        crate::stats::reset();
        let changes = doc.take_changes();
        let r = c.update(&doc, &ctx, &state, &mut map, &changes);
        assert_eq!(r.err(), None);
        let color = |n| map.get(n).unwrap().color;
        assert_eq!((color(p) == LIME, color(l) == RED), (lime, red), "{class}");
        let styled = crate::stats::elements_styled();
        assert!(styled <= most, "{class}: {styled}");
    }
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

/// [`Cascade::update`] gives what computing every style does, whatever the
/// rules and the mutations are.
#[test]
fn updates_match_a_full_pass() {
    const SELECTORS: &[&str] = &[
        ".a",
        "#x .b",
        ".a .b",
        ".a > p",
        ".a + *",
        ".b ~ .a p",
        "p:first-child",
        "div:last-child .b",
        "li:nth-child(2n+1)",
        "li:nth-last-child(2) p",
        "p:nth-child(2 of .a)",
        ":not(.a) > .b",
        "p:not(:first-child)",
        "div:not(:only-child) p",
        ":not(.b + p)",
        ":not(.a:first-child p)",
        ":is(.a, #x) p",
        ":is(.b .a, li) .b",
        "div:has(.a)",
        ".b:has(> .a:first-child) p",
        ":has(+ .b)",
        ":has(+ .b) p",
        ":has(~ .b .a) + *",
        "html:has(.a) p",
        ".a:has(p + .b)",
        ".a:has(> p, .b li) .b",
        ":not(:has(.b)) > .a",
        ":is(li:has(p), .b) p",
        "div:has(:disabled) ~ p",
        ":has(:not(.a .b)) p",
        ":has(:empty) > p",
        "p:nth-child(2 of :has(.a))",
        "p:empty",
        ":empty + *",
        "[title] p",
        "[title=t]",
        "input:disabled + p",
        ":checked",
        "li:last-of-type .a",
        "p:first-of-type",
        ":lang(de) p",
        ".a::before",
        "p:first-child::after",
        "x-y:not(:defined)",
        ":root > body > .a",
        ".a p:not(:has(.b)) p",
        ".b > :has(.a) p",
        "#x + div > :is(:has(.a), .c) p",
        ".a:not(.b:not(:has(p))) + * p",
        ".b ~ div:has([class~=b]) li",
        "[class^=a] p",
        "[class*=b] + p",
        "[title=DE i] p",
        "[id=y] > .a",
        "p:not(:empty) + li",
        ".a:empty ~ p",
        ":nth-last-child(3) + * .b",
        "p:only-of-type b",
        ":not(:last-child) p",
        ":nth-child(2 of :not(:last-child)) .a",
        ".a:hover",
        ".b:hover p",
        ":hover + *",
        ":not(:hover) > .a",
        "div:has(:focus) .b",
        ":has(+ :hover)",
        ":focus-visible",
        "p:focus ~ *",
        ":focus-within > p",
        "p:active:first-child b",
        ":nth-child(2 of :hover)",
        ":is(.a, div > .b:hover) p",
        ":where(#x > :not(:first-child), .a + .b:last-child) p",
        ":is(.b + .a, li):first-child p",
        ".a:not(.b) > :last-child p",
        ".b:first-child :not(:first-child) p",
        ":target .a",
        ":not(:nth-last-child(2) + p) .b",
        ".a:last-child ~ p",
        // of use only in the sheets of shadow trees
        ":host",
        ":host(.a)",
        ":host(.b) p",
        ":host([title]) > .a",
        ":host > p:first-child b",
        ":is(:host(.a), .b) > :not(:first-child) *",
        ":host(:hover) p",
        ":host-context(:focus-within) .a",
        "::slotted(:hover)",
        ":host-context(.a) p",
        ":host > .b:has(.a) p",
        ":host(.a) > :not(:has(p)) b",
        ":host-context(div)::before",
        "::slotted(.a)",
        "::slotted(p):empty",
        "slot::slotted(*)",
        ".b slot::slotted(.a)",
        "::slotted(.b)::after",
        "slot",
        "slot > p:first-child",
        ":host::part(q)",
        // and of those around them
        "::part(q)",
        ".a::part(q)",
        ".b x-y::part(r)",
        "::part(q):empty",
        "::part(q):hover",
        "x-y:hover::part(r)",
    ];
    /// Around some of the rules.
    const AROUND: &[&str] = &[
        "@container (min-width: 200px)",
        "@container n (max-width: 20em)",
        "@container n",
        "@container (min-height: 200px) and (min-width: 100px)",
        "@scope (.a)",
        "@scope (.a > p:first-child) to (.b)",
        "@scope (div + .b) to (:scope > li)",
        "@scope (.a) { @container (min-width: 300px)",
        "@container style(--v: 1)",
        "@container n style(--v)",
        "@container not style(--v: 2)",
    ];
    const DECLS: &[&str] = &[
        "color:red",
        "display:none",
        "font-size:2em",
        "display:block;margin:1em",
        "content:'x';color:blue",
        "visibility:hidden",
        "display:contents",
        "display:flex",
        "display:inline",
        "container-type:inline-size",
        "--v:1",
        "--v:2;color:green",
        "--v:initial",
        "container:n / size",
        "container-name:n",
        "margin:10cqw 0",
        "animation:k 1s both",
    ];
    /// Behind some of the sheets.
    const MORE: &[&str] = &[
        "",
        "",
        "@keyframes k { from { color: lime } }",
        "@keyframes k { from { margin: 3px } }",
        "@property --v { syntax: '*'; inherits: false; initial-value: 1 }",
        "@layer l { .a { color: lime } }",
    ];
    const TAGS: &[&str] = &["div", "p", "li", "input", "x-y", "bdi", "svg", "table"];
    let mut seed = 7u32;
    let mut rnd = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as usize % n
    };
    let ctx = MediaContext::default();
    let html = "<div class=a id=x><p>1<p class=b title=t>2<ul><li>3<li class=b><p>4</ul></div>\
                <div><div class='a b'><p></p><p class=a>5</div><input disabled><p>6</div>\
                <table><tr><td>7<td class=a>8</table><svg><g class=b><rect/></g></svg>\
                <svg style=display:none><g id=y><path class=a /></g><b>9</b></svg>";
    let (mut updates, mut shortcuts) = ([0; 2], [0; 2]);
    let shadowed = "<div class=a id=x><template shadowrootmode=open><p class=b>\
        <slot></slot></p><slot name=s class=a><i>f</i></slot><x-y part=q><template \
        shadowrootmode=open><b part=q class=a>1</b><slot></slot></template><slot></slot>\
        </x-y></template><p>1<p class=b title=t slot=s>2<ul><li>3<li class=b><p>4</ul></div>\
        <x-y exportparts='q: r'><template shadowrootmode=closed><div part=q><slot>\
        <p class=a></p></slot></div><span part='q r'></span></template></x-y>\
        <div><div class='a b'><p></p><p class=a>5</div><input disabled><p>6</div>";
    for round in 0..1600 {
        // the last thousand rounds have shadow trees
        let shadows = round >= 600;
        let html = if shadows { shadowed } else { html };
        let ordinary = SELECTORS.iter().position(|s| *s == ":host").unwrap();
        let selectors = if shadows { SELECTORS.len() } else { ordinary };
        let mut sheet = |most: usize| {
            let mut css = String::new();
            for _ in 0..1 + rnd(most) {
                let s = SELECTORS[rnd(selectors)];
                let rule = format!("{s}{{{}}}", DECLS[rnd(DECLS.len())]);
                css += &match rnd(3) {
                    0 => {
                        let a = AROUND[rnd(AROUND.len())];
                        let ends = "}".repeat(1 + a.matches('{').count());
                        format!("{a} {{ {rule} {ends}")
                    }
                    _ => rule,
                };
            }
            css + MORE[rnd(MORE.len())]
        };
        let texts = [6, 2, 2, 1].map(&mut sheet);
        let parsed = texts
            .each_ref()
            .map(|css| Arc::new(ParsedSheet::new(css, &|u| u.into())));
        // some of the document's sheets
        let style = |c: &mut Cascade, on: &[usize]| {
            c.clear_author_sheets();
            for &i in on {
                c.add_parsed(parsed[i].clone(), SheetSource::default());
            }
        };
        let mut on = vec![0];
        let mut css = texts[0].clone();
        let parts = [sheet(8), sheet(8), sheet(8)];
        let parts: Vec<_> = parts
            .iter()
            .map(|css| Arc::new(ParsedSheet::new(css, &|u| u.into())))
            .collect();
        // which of them each shadow root has
        let style_shadows = |c: &mut Cascade, doc: &Document| {
            for (root, _) in doc.shadow_roots() {
                let host = doc.shadow_host(root).unwrap().0 as usize;
                let first = parts[host % parts.len()].clone();
                let more = parts[host / 3 % parts.len()].clone();
                c.set_shadow_sheets(root, vec![first, more]);
            }
        };
        let mut doc = cs_html::parse_document(html, false);
        doc.quirks = rnd(2) == 0;
        let mut c = Cascade::new();
        style(&mut c, &on);
        let size = |i: u32| ((i * 97 % 500) as f32, (i * 61 % 400) as f32);
        let mut sizes: HashMap<_, _> = (0..500).map(|i| (NodeId(i), size(i))).collect();
        c.set_container_sizes(sizes.clone());
        style_shadows(&mut c, &doc);
        let mut state = ElementState::default();
        let mut map = c.compute(&doc, &ctx, &state);
        doc.take_changes();
        for _ in 0..8 {
            let old = map.clone();
            for _ in 0..1 + rnd(4) {
                let nodes: Vec<NodeId> = (0..doc.nodes.len() as u32).map(NodeId).collect();
                let elements: Vec<NodeId> = nodes
                    .iter()
                    .copied()
                    .filter(|&n| doc.is_element(n))
                    .collect();
                let n = elements[rnd(elements.len())];
                let to = elements[rnd(elements.len())];
                let inside: Vec<NodeId> = doc.shadow_including_descendants(cs_dom::ROOT).collect();
                match rnd(if shadows { 20 } else { 15 }) {
                    19 => doc.set_attr(n, "slot", ["", "s", "t"][rnd(3)]),
                    15 => doc.set_attr(n, "name", ["", "s"][rnd(2)]),
                    16 => doc.set_attr(n, "part", ["q", "r", "q r", ""][rnd(4)]),
                    17 => doc.set_attr(n, "exportparts", ["q", "q: r", "r: q", ""][rnd(4)]),
                    18 if inside.contains(&n) && doc.may_host_shadow(n) => {
                        if let Some(root) = doc.attach_shadow(n, Default::default()) {
                            let slot = doc.create_element("slot", cs_dom::Namespace::Html, vec![]);
                            doc.append_child(root, slot);
                        }
                    }
                    0 | 1 => doc.set_attr(n, "class", ["a", "b", "a b", "c", "", "A"][rnd(6)]),
                    2 => doc.set_attr(n, "id", ["x", "y"][rnd(2)]),
                    3 => doc.set_attr(
                        n,
                        ["title", "lang", "disabled", "checked", "border", "hidden"][rnd(6)],
                        ["t", "de"][rnd(2)],
                    ),
                    4 => doc.remove_attr(n, ["class", "title", "disabled", "hidden"][rnd(4)]),
                    5 => doc.set_attr(n, "style", DECLS[rnd(DECLS.len())]),
                    6 if doc.tag(n) != Some("html") => doc.detach(n),
                    7 | 8 if doc.tag(n) != Some("html") => {
                        let before = doc.children(to).nth(rnd(3));
                        doc.insert_before(to, n, before);
                    }
                    9 => {
                        let name = if shadows && rnd(3) == 0 {
                            "slot"
                        } else {
                            TAGS[rnd(8)]
                        };
                        let e = doc.create_element(name, cs_dom::Namespace::Html, vec![]);
                        let to = doc.shadow_root(to).filter(|_| rnd(2) == 0).unwrap_or(to);
                        doc.insert_before(to, e, None);
                    }
                    10 => doc.set_text_content(n, ["", "t", "\u{5d0}"][rnd(3)]),
                    11 => doc.set_attr(n, "dir", ["auto", "auto", "rtl", ""][rnd(4)]),
                    12 => doc.remove_attr(n, "dir"),
                    13 => doc.set_defined(n),
                    _ => doc.set_checked(n, rnd(2) == 0),
                }
            }
            let changes = doc.take_changes();
            if rnd(2) == 0 {
                let mut some = |one: usize| {
                    let n = NodeId(rnd(doc.nodes.len()) as u32);
                    (rnd(one) != 0 && doc.is_element(n)).then_some(n)
                };
                let around = |n: Option<NodeId>| {
                    std::iter::successors(n, |&n| doc.event_parent(n)).collect()
                };
                state.hover = around(some(4));
                state.active = around(some(2));
                state.focus = some(2);
                state.focus_within = around(state.focus);
                state.target = some(2);
            }
            for _ in 0..rnd(3) {
                let n = NodeId(rnd(doc.nodes.len()) as u32);
                match rnd(3) {
                    0 => sizes.remove(&n),
                    _ => sizes.insert(n, size(rnd(500) as u32)),
                };
            }
            c.set_container_sizes(sizes.clone());
            let sheets = usize::from(rnd(3) == 0);
            if sheets == 1 {
                match rnd(3) {
                    0 if !on.is_empty() => drop(on.remove(rnd(on.len()))),
                    _ => {
                        let i = rnd(4);
                        on.retain(|&o| o != i);
                        on.insert(rnd(on.len() + 1), i);
                    }
                }
                css = on
                    .iter()
                    .map(|&i| format!("/* {i} */ {}", texts[i]))
                    .collect();
                style(&mut c, &on);
            }
            let mut fresh = Cascade::new();
            style(&mut fresh, &on);
            fresh.set_container_sizes(sizes.clone());
            style_shadows(&mut fresh, &doc);
            style_shadows(&mut c, &doc);
            let mut want = fresh.compute(&doc, &ctx, &state);
            updates[sheets] += 1;
            let Ok(u) = c.update(&doc, &ctx, &state, &mut map, &changes) else {
                map = c.compute(&doc, &ctx, &state);
                continue;
            };
            shortcuts[sheets] += 1;
            want.containers.sort();
            map.containers.sort();
            assert_eq!(map.containers, want.containers, "{css} {changes:?}");
            let mut moved = false;
            for i in 0..doc.nodes.len() {
                let n = NodeId(i as u32);
                let info = || format!("round {round}: {:?} {css} {changes:?}", doc.nodes[i].data);
                assert_eq!(map.get(n), want.get(n), "{}", info());
                assert_eq!(map.before.get(&n), want.before.get(&n), "{}", info());
                assert_eq!(map.after.get(&n), want.after.get(&n), "{}", info());
                assert_eq!(map.get_svg(n), want.get_svg(n), "{}", info());
                let boxed = |m: &StyleMap| {
                    // a hidden element has no boxes, nor do its pseudo-elements
                    let s = m.get(n).filter(|s| s.display != Display::None)?;
                    let around = (m.before.get(&n).cloned(), m.after.get(&n).cloned());
                    Some((s.clone(), around))
                };
                if boxed(&old) != boxed(&want) {
                    moved = true;
                    // a node that went is only known by its top
                    // above it, as it is rendered or as it is in its trees
                    let mut above = vec![n];
                    let mut known = false;
                    while let Some(n) = above.pop() {
                        known |= u.changed.contains(&n);
                        above.extend(doc.composed_parent(n));
                        above.extend(doc.assigned_slot(n));
                    }
                    assert!(known, "{}", info());
                }
            }
            assert!(
                !u.changed.is_empty() || !moved,
                "round {round}: {css} {changes:?}"
            );
        }
    }
    let enough = shortcuts[0] * 2 > updates[0] && shortcuts[1] * 4 > updates[1];
    assert!(enough, "{shortcuts:?} of {updates:?}");
}

/// Selectors that a change can't matter to cost it nothing.
#[test]
fn updates_touch_what_changed() {
    let mut doc = cs_html::parse_document(
        "<div class=z><section id=s><p>1<p>2</section><section><p>3</section></div>",
        false,
    );
    let css = "[class^=q] p, .off :has(.n) p, .off p:not(:has(:active)) > b, :empty + p,\
               [data-n='1'] p { color: red } .n { color: blue }";
    let mut c = Cascade::new();
    c.add_author_sheet(css, &|u| u.into(), &MediaContext::default());
    let (ctx, state) = Default::default();
    let mut map = c.compute(&doc, &ctx, &state);
    doc.take_changes();
    let s = doc.get_element_by_id("s").unwrap();
    let mut styled = |doc: &mut Document| {
        crate::stats::reset();
        let changes = doc.take_changes();
        c.update(doc, &ctx, &state, &mut map, &changes).unwrap();
        crate::stats::elements_styled()
    };
    doc.set_attr(s, "class", "n");
    doc.set_attr(s, "data-n", "2");
    assert_eq!(styled(&mut doc), 3, "blue is inherited");
    doc.set_attr(s, "class", "n m");
    assert_eq!(styled(&mut doc), 1);
    let b = doc.create_element("b", cs_dom::Namespace::Html, vec![]);
    doc.append_child(s, b);
    // the section, as its last child is another, and what is in it
    let n = styled(&mut doc);
    assert!(n <= 4, "{n}");
    doc.set_attr(s, "data-n", "1");
    assert_eq!(styled(&mut doc), 4);
}

#[test]
fn only_ex_sees_the_fonts() {
    for (css, sees) in [("p { width: 2em }", false), ("p { width: 2ex }", true)] {
        let doc = cs_html::parse_document("<p>x</p>", false);
        let (ctx, state) = Default::default();
        let mut c = Cascade::new();
        c.add_author_sheet(css, &|u| u.into(), &ctx);
        c.compute(&doc, &ctx, &state);
        assert_eq!(c.sees_fonts(), sees, "{css}");
        // which is no matter of another document
        assert!(!Cascade::new().sees_fonts());
    }
}

/// An element that goes from the end of its parent leaves those before it
/// alone, unless rules look ahead.
#[test]
fn what_goes_from_the_end_touches_little() {
    for (css, most) in [
        ("body > :not(:first-child) b { color: red }", 1),
        ("body > :nth-last-child(2) b { color: red }", 5),
    ] {
        let html = "<body><p><b>1</b></p><p><b>2</b></p>";
        let mut doc = cs_html::parse_document(html, false);
        let (ctx, state) = Default::default();
        let mut c = Cascade::new();
        c.add_author_sheet(css, &|u| u.into(), &ctx);
        let body = doc.body().unwrap();
        let add = |doc: &mut Document| {
            let e = doc.create_element("i", cs_dom::Namespace::Html, vec![]);
            doc.append_child(body, e);
            e
        };
        let probe = add(&mut doc);
        let mut map = c.compute(&doc, &ctx, &state);
        doc.take_changes();
        crate::stats::reset();
        doc.detach(probe);
        add(&mut doc);
        let changes = doc.take_changes();
        c.update(&doc, &ctx, &state, &mut map, &changes).unwrap();
        assert_eq!(crate::stats::elements_styled(), most, "{css}");
    }
}

/// Nor does what is under the mouse, but for those with a rule about it.
#[test]
fn hovering_touches_little() {
    let html = "<div><section id=a><p>1<p>2</section><section id=b><p>3</section></div>";
    let doc = cs_html::parse_document(html, false);
    let css =
        "#a:hover p { color: red } p:hover { color: lime !important } b:hover ~ * { color: blue }";
    let mut c = Cascade::new();
    c.add_author_sheet(css, &|u| u.into(), &MediaContext::default());
    let ctx = MediaContext::default();
    let mut state = ElementState::default();
    let mut map = c.compute(&doc, &ctx, &state);
    let [a, b] = ["a", "b"].map(|i| doc.get_element_by_id(i).unwrap());
    let p = doc.children(a).next().unwrap();
    for (over, color, most) in [(a, RED, 3), (p, LIME, 1), (b, Color::BLACK, 3)] {
        state.hover = std::iter::once(over).chain(doc.ancestors(over)).collect();
        crate::stats::reset();
        let changes = Changes::default();
        c.update(&doc, &ctx, &state, &mut map, &changes).unwrap();
        assert_eq!(map.get(p).unwrap().color, color);
        assert_eq!(crate::stats::elements_styled(), most);
    }
}

#[test]
fn shadow_trees_are_scoped() {
    let doc = cs_html::parse_document(
        "<style>p { color: red } x-a { color: red; margin-left: 1px } \
         x-a::part(q) { color: lime } x-a > p { font-weight: bold }</style>\
         <x-a class=on><template shadowrootmode=open>\
         <p id=inner>in</p><p part=q id=part>part</p><div><slot></slot></div></template>\
         <p id=light>light</p></x-a><p id=out>out</p>",
        false,
    );
    let ctx = MediaContext::default();
    let mut c = Cascade::new();
    for st in doc.elements_by_tag(cs_dom::ROOT, "style") {
        c.add_author_sheet(&doc.text_content(st), &|u| u.into(), &ctx);
    }
    let body = doc.body().unwrap();
    let host = doc.element_children(body).next().unwrap();
    let root = doc.shadow_root(host).unwrap();
    let shadow = "p { color: blue } .nothing p { color: red } \
        :host { color: blue; margin-left: 2px; margin-top: 3px } \
        :host(.on) { margin-top: 4px } :host(.off) { margin-top: 5px } \
        div { color: lime } ::slotted(p) { font-style: italic; color: blue } \
        #part { color: red }";
    c.set_shadow_sheets(
        root,
        vec![Arc::new(ParsedSheet::new(shadow, &|u| u.into()))],
    );
    let m = c.compute(&doc, &ctx, &ElementState::default());
    let id = |id: &str| {
        let n = doc
            .shadow_including_descendants(cs_dom::ROOT)
            .find(|&n| doc.attr(n, "id") == Some(id));
        &**m.get(n.unwrap()).unwrap()
    };
    // each tree has its own rules
    assert_eq!((id("inner").color, id("out").color), (BLUE, RED));
    // the tree around wins over `:host`, `::part()` over the tree's own
    let h = m.get(host).unwrap();
    let px = |v| LpAuto::Lp(crate::values::Lp::Px(v));
    // (top, right, bottom, left)
    assert_eq!((h.color, &h.margin[3]), (RED, &px(1.0)));
    assert_eq!(h.margin[0], px(4.0));
    assert_eq!(id("part").color, LIME);
    // a slotted element matches the document's selectors by where it is in
    // the document, and inherits from its slot's ancestors
    let light = id("light");
    assert_eq!((light.color, light.italic), (RED, true));
    assert_eq!(light.font_weight, 700);
}

#[test]
fn text_from_the_right() {
    use crate::direction::UnicodeBidi;
    use crate::style::{Float, TextAlign};
    let s = style("p{direction:rtl;margin-inline:1px 2px;padding-inline-start:3px;border-inline-end:4px solid;inset-inline-start:5px;float:inline-start}");
    assert_eq!(
        (s.margin[1].resolve(0.0), s.margin[3].resolve(0.0)),
        (Some(1.0), Some(2.0))
    );
    assert_eq!((s.padding[1].resolve(0.0), s.border_width[3]), (3.0, 4.0));
    assert_eq!(s.inset[1].resolve(0.0), Some(5.0));
    assert_eq!((s.float, s.text_align), (Float::Right, TextAlign::Right));
    // what is declared first does not matter, and a child can turn it back
    let of = |body: &str| style_of("div{text-align:end} b{text-align:left}", body, &[]);
    let look = |s: &ComputedStyle| (s.rtl, s.text_align, s.unicode_bidi);
    let (l, r) = (TextAlign::Left, TextAlign::Right);
    for (body, want) in [
        ("<p id=t dir=rtl>", (true, r, UnicodeBidi::Isolate)),
        ("<p dir=rtl><i id=t>", (true, r, UnicodeBidi::Normal)),
        (
            "<p dir=rtl><i id=t dir=ltr>",
            (false, l, UnicodeBidi::Isolate),
        ),
        (
            "<div dir=rtl><i id=t dir=ltr>",
            (false, r, UnicodeBidi::Isolate),
        ),
        ("<p dir=rtl><b id=t>", (true, l, UnicodeBidi::Normal)),
        (
            "<p id=t dir=auto>(1) <i dir=ltr>a</i> \u{5d0}",
            (true, r, UnicodeBidi::Isolate),
        ),
        (
            "<p id=t dir=auto>1 a\u{5d0}",
            (false, l, UnicodeBidi::Isolate),
        ),
        ("<bdi id=t>\u{627}", (true, r, UnicodeBidi::Isolate)),
        (
            "<bdo id=t dir=rtl>a",
            (true, r, UnicodeBidi::IsolateOverride),
        ),
        ("<p id=t dir=no>a", (false, l, UnicodeBidi::Normal)),
    ] {
        assert_eq!(look(&of(body)), want, "{body}");
    }
}
