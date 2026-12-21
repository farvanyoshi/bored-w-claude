//! Scenes built from small SVGs, checked against values worked out by
//! hand.

use std::sync::OnceLock;

use cs_css::{Cascade, ElementState, MediaContext};
use cs_dom::Document;
use cs_font::FontDb;

use super::*;

fn fonts() -> &'static FontDb {
    static DB: OnceLock<FontDb> = OnceLock::new();
    DB.get_or_init(FontDb::reference)
}

/// The scene of the last `<svg>` of `body` (laid out `w` by `h`).
fn scene_of(body: &str, w: f32, h: f32) -> (Document, SvgScene, Vec<SvgBox>) {
    let doc = cs_html::parse_document(&format!("<body>{body}"), false);
    let ctx = MediaContext {
        width: 800.0,
        height: 600.0,
        dpr: 1.0,
        dark: false,
    };
    let styles = Cascade::new().compute(&doc, &ctx, &ElementState::default());
    let root = *doc
        .descendants(cs_dom::ROOT)
        .filter(|&n| doc.tag(n) == Some("svg"))
        .collect::<Vec<_>>()
        .last()
        .expect("an svg");
    let (s, b) = build(&doc, &styles, fonts(), root, w, h);
    (doc, s, b)
}

fn scene(body: &str) -> SvgScene {
    scene_of(body, 100.0, 100.0).1
}

/// The bounds of an item's polygons.
fn bounds(polys: &[Vec<(f32, f32)>]) -> (f32, f32, f32, f32) {
    let mut b = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in polys {
        for &(x, y) in p {
            b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
        }
    }
    b
}

fn near(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) -> bool {
    (a.0 - b.0).abs() < 0.01
        && (a.1 - b.1).abs() < 0.01
        && (a.2 - b.2).abs() < 0.01
        && (a.3 - b.3).abs() < 0.01
}

fn gradient(it: &SvgItem) -> &SvgGradient {
    match &it.paint {
        SvgFill::Gradient(g) => g,
        p => panic!("not a gradient: {p:?}"),
    }
}

const RED: Color = Color::rgb(255, 0, 0);
const BLUE: Color = Color::rgb(0, 0, 255);
const GREEN: Color = Color::rgb(0, 128, 0);

#[test]
fn linear_gradient_in_bounding_box_units() {
    let s = scene(
        "<svg><defs><linearGradient id=g><stop offset=0 stop-color=red></stop>\
         <stop offset=1 stop-color=blue></stop></linearGradient></defs>\
         <rect x=10 y=20 width=100 height=50 fill='url(#g)'></rect></svg>",
    );
    assert_eq!(s.items.len(), 1);
    let g = gradient(&s.items[0]);
    // the default vector runs across the box: (0,0) is the box's top
    // left (10,20), (1,1) its bottom right (110,70)
    assert_eq!(
        g.shape,
        GradShape::Linear {
            x1: 0.0,
            y1: 0.0,
            x2: 1.0,
            y2: 0.0
        }
    );
    assert_eq!(g.tf.apply(0.0, 0.0), (10.0, 20.0));
    assert_eq!(g.tf.apply(1.0, 1.0), (110.0, 70.0));
    assert_eq!(g.stops, vec![(0.0, RED), (1.0, BLUE)]);
    assert_eq!(g.spread, Spread::Pad);
}

#[test]
fn gradient_templates_units_transform_and_spread() {
    let s = scene(
        "<svg><linearGradient id=a><stop offset=.2 stop-color=red></stop>\
         <stop offset=10% stop-color=blue></stop></linearGradient>\
         <linearGradient id=b href=#a gradientUnits=userSpaceOnUse x1=0 x2=50% \
         gradientTransform='translate(5)' spreadMethod=reflect></linearGradient>\
         <rect width=10 height=10 fill='url(#b)'></rect></svg>",
    );
    let g = gradient(&s.items[0]);
    // the stops come from the template; 10% is before .2, so it moves up
    assert_eq!(g.stops, vec![(0.2, RED), (0.2, BLUE)]);
    // user space: x2 is 50% of the 100px viewport
    assert_eq!(
        g.shape,
        GradShape::Linear {
            x1: 0.0,
            y1: 0.0,
            x2: 50.0,
            y2: 0.0
        }
    );
    assert_eq!(g.tf.apply(0.0, 0.0), (5.0, 0.0), "gradientTransform");
    assert_eq!(g.spread, Spread::Reflect);
}

#[test]
fn radial_gradient_defaults_and_focal_point() {
    let s = scene(
        "<svg><radialGradient id=r fx=2><stop stop-color=red></stop>\
         <stop offset=1 stop-color=blue></stop></radialGradient>\
         <rect width=10 height=20 fill='url(#r)'></rect></svg>",
    );
    let g = gradient(&s.items[0]);
    // cx = cy = r = 50%; the focal point at x=2 is outside the circle and
    // moves onto it (just inside): .5 + .5 * .999
    match g.shape {
        GradShape::Radial { cx, cy, r, fx, fy } => {
            assert_eq!((cx, cy, r, fy), (0.5, 0.5, 0.5, 0.5));
            assert!((fx - 0.9995).abs() < 1e-9, "{fx}");
        }
        s => panic!("{s:?}"),
    }
    assert_eq!(g.tf.apply(1.0, 1.0), (10.0, 20.0));
}

#[test]
fn gradient_offsets_and_spread_methods() {
    use server::{offset_at, spread};
    let l = GradShape::Linear {
        x1: 0.0,
        y1: 0.0,
        x2: 10.0,
        y2: 0.0,
    };
    assert_eq!(offset_at(&l, 5.0, 7.0), 0.5);
    assert_eq!(offset_at(&l, 15.0, 0.0), 1.5);
    // a centred radial gradient: the offset is the distance over r
    let r = GradShape::Radial {
        cx: 0.0,
        cy: 0.0,
        r: 10.0,
        fx: 0.0,
        fy: 0.0,
    };
    assert!((offset_at(&r, 3.0, 4.0) - 0.5).abs() < 1e-12);
    // focal point at (5, 0): the ray to (7.5, 0) meets the circle at
    // (10, 0), so the offset is 2.5 / 5
    let f = GradShape::Radial {
        cx: 0.0,
        cy: 0.0,
        r: 10.0,
        fx: 5.0,
        fy: 0.0,
    };
    assert!((offset_at(&f, 7.5, 0.0) - 0.5).abs() < 1e-12);
    // ... and towards (-10, 0) the circle is 15 away: (-2.5, 0) is 7.5/15
    assert!((offset_at(&f, -2.5, 0.0) - 0.5).abs() < 1e-12);
    assert_eq!(spread(1.25, Spread::Pad), 1.0);
    assert_eq!(spread(-0.5, Spread::Pad), 0.0);
    assert_eq!(spread(1.25, Spread::Repeat), 0.25);
    assert_eq!(spread(1.25, Spread::Reflect), 0.75);
    assert_eq!(spread(-0.25, Spread::Reflect), 0.25);
}

#[test]
fn paint_server_fallbacks_and_opacity() {
    let s = scene(
        "<svg><linearGradient id=one><stop stop-color=green></stop></linearGradient>\
         <linearGradient id=none></linearGradient>\
         <linearGradient id=half><stop stop-color=red stop-opacity=.5></stop>\
         <stop offset=1 stop-color=blue></stop></linearGradient>\
         <rect id=a width=10 height=10 fill='url(#one)'></rect>\
         <rect width=10 height=10 fill='url(#none)'></rect>\
         <rect width=10 height=10 fill='url(#missing) blue'></rect>\
         <rect width=10 height=10 fill='url(#missing)'></rect>\
         <rect width=10 height=10 fill='url(#a) red'></rect>\
         <rect width=10 height=10 fill='url(#half)' fill-opacity=.5></rect>\
         <line x2=10 stroke='url(#half)'></line></svg>",
    );
    // one stop: its colour; no stops: nothing; a missing reference: the
    // fallback, or nothing; not a paint server: the fallback; a horizontal
    // line has an empty box, so a bounding-box gradient draws nothing
    let solid: Vec<Option<Color>> = s.items.iter().map(|i| i.solid()).collect();
    assert_eq!(solid[..3], [Some(GREEN), Some(BLUE), Some(RED)]);
    assert_eq!(s.items.len(), 4, "{solid:?}");
    // stop-opacity .5 and fill-opacity .5: 255 / 4 = 63.75
    let g = gradient(&s.items[3]);
    assert_eq!(g.stops[0].1.a, 64);
    assert_eq!(g.stops[1].1.a, 128);
}

#[test]
fn use_draws_a_copy_that_inherits_from_the_use() {
    let (d, s, boxes) = scene_of(
        "<svg><defs><rect id=r width=10 height=10></rect>\
         <rect id=blue width=10 height=10 fill=blue></rect></defs>\
         <use id=u href=#r x=5 y=6 fill=green></use>\
         <use xlink:href=#blue x=20 fill=green transform='translate(0 30)'></use></svg>",
        100.0,
        100.0,
    );
    assert_eq!(s.items.len(), 2);
    assert_eq!(bounds(&s.items[0].polys), (5.0, 6.0, 15.0, 16.0));
    assert_eq!(
        s.items[0].solid(),
        Some(GREEN),
        "fill inherited from the use"
    );
    assert_eq!(bounds(&s.items[1].polys), (20.0, 30.0, 30.0, 40.0));
    assert_eq!(s.items[1].solid(), Some(BLUE), "its own fill wins");
    // the use has a box; the referenced rect (in defs) does not
    let u = d.get_element_by_id("u").unwrap();
    let r = d.get_element_by_id("r").unwrap();
    let ub = boxes
        .iter()
        .find(|b| b.node == u)
        .expect("a box for the use");
    assert!(near(
        (ub.rect.x, ub.rect.y, ub.rect.w, ub.rect.h),
        (5.0, 6.0, 10.0, 10.0)
    ));
    assert!(boxes.iter().all(|b| b.node != r));
}

#[test]
fn symbols_have_their_own_viewport() {
    let s = scene(
        "<svg><symbol id=s viewBox='0 0 10 10'><rect width=10 height=10></rect></symbol>\
         <use href=#s width=40 height=20></use>\
         <use href=#s y=50 width=40 height=20 \
          style='transform:none'></use></svg>",
    );
    // a 10x10 viewBox in 40x20, xMidYMid meet: scale 2, centred (x + 10)
    assert_eq!(s.items.len(), 2);
    assert!(near(bounds(&s.items[0].polys), (10.0, 0.0, 30.0, 20.0)));
    assert!(near(bounds(&s.items[1].polys), (10.0, 50.0, 30.0, 70.0)));
    // a symbol is never drawn where it is defined
    let s = scene("<svg><symbol><rect width=10 height=10></rect></symbol></svg>");
    assert!(s.items.is_empty());
}

#[test]
fn sprite_sheets_in_hidden_svgs() {
    // the common icon pattern: symbols in a display:none svg, used by
    // another svg; fill comes from the use, the size from the viewport
    let s = scene(
        "<svg style='display:none'><symbol id=i viewBox='0 0 1 1'>\
         <rect width=1 height=1></rect></symbol></svg>\
         <svg width=10 height=10><use href=#i fill=red></use></svg>",
    );
    assert_eq!(s.items.len(), 1);
    assert_eq!(s.items[0].solid(), Some(RED));
    assert!(near(bounds(&s.items[0].polys), (0.0, 0.0, 100.0, 100.0)));
}

#[test]
fn use_cycles_and_bombs_are_bounded() {
    // a use of its own ancestor draws nothing (and terminates)
    let s = scene("<svg><g id=g><rect width=1 height=1></rect><use href=#g></use></g></svg>");
    assert_eq!(s.items.len(), 1);
    // mutual references
    let s = scene("<svg><use id=a href=#b></use><use id=b href=#a></use></svg>");
    assert!(s.items.is_empty());
    // ten levels of ten uses each would be 10^10 rects: the element cap
    // stops it
    let mut body = String::from("<svg><defs><rect id=l0 width=1 height=1></rect>");
    for i in 1..=10 {
        body.push_str(&format!("<g id=l{i}>"));
        for _ in 0..10 {
            body.push_str(&format!("<use href=#l{}></use>", i - 1));
        }
        body.push_str("</g>");
    }
    body.push_str("</defs><use href=#l10></use></svg>");
    let s = scene(&body);
    assert!(s.items.len() <= MAX_ELEMENTS, "{}", s.items.len());
}

#[test]
fn clip_paths() {
    let s = scene(
        "<svg><clipPath id=c><rect width=5 height=5></rect>\
         <circle cx=50 cy=50 r=1 clip-rule=evenodd></circle></clipPath>\
         <clipPath id=bb clipPathUnits=objectBoundingBox><rect width=.5 height=.5></rect></clipPath>\
         <clipPath id=empty></clipPath>\
         <rect width=10 height=10 clip-path='url(#c)'></rect>\
         <rect x=10 y=10 width=20 height=20 clip-path='url(#bb)'></rect>\
         <rect width=10 height=10 clip-path='url(#missing)'></rect>\
         <rect width=10 height=10 clip-path='url(#empty)'></rect>\
         <g clip-path='url(#c)'><rect width=1 height=1></rect><rect width=2 height=2></rect></g>\
         </svg>",
    );
    assert_eq!(s.items.len(), 5, "the empty clip path hides its rect");
    let c = &s.items[0].clips;
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].parts.len(), 2);
    assert_eq!(bounds(&c[0].parts[0].0), (0.0, 0.0, 5.0, 5.0));
    assert_eq!(
        (c[0].parts[0].1, c[0].parts[1].1),
        (false, true),
        "clip-rule"
    );
    // objectBoundingBox: half the 20x20 box at (10, 10)
    assert_eq!(
        bounds(&s.items[1].clips[0].parts[0].0),
        (10.0, 10.0, 20.0, 20.0)
    );
    assert!(
        s.items[2].clips.is_empty(),
        "a missing clip path clips nothing"
    );
    // a group's clip path applies to all it draws
    assert_eq!((s.items[3].clips.len(), s.items[4].clips.len()), (1, 1));
}

#[test]
fn nested_clip_paths_intersect() {
    let s = scene(
        "<svg><clipPath id=a><rect width=50 height=50></rect></clipPath>\
         <clipPath id=b clip-path='url(#a)'><rect x=25 width=50 height=50></rect></clipPath>\
         <clipPath id=loop clip-path='url(#loop)'><rect width=5 height=5></rect></clipPath>\
         <rect width=100 height=100 clip-path='url(#b)'></rect>\
         <rect width=100 height=100 clip-path='url(#loop)'></rect></svg>",
    );
    assert_eq!(s.items[0].clips.len(), 2);
    assert_eq!(
        bounds(&s.items[0].clips[0].parts[0].0),
        (25.0, 0.0, 75.0, 50.0)
    );
    assert_eq!(
        bounds(&s.items[0].clips[1].parts[0].0),
        (0.0, 0.0, 50.0, 50.0)
    );
    // a clip path that clips itself is an error: nothing is drawn
    assert_eq!(s.items.len(), 1);
}

#[test]
fn dashed_strokes() {
    let s = scene(
        "<svg><line x1=0 y1=5 x2=10 y2=5 stroke=black stroke-width=2 \
         stroke-dasharray='3 2'></line></svg>",
    );
    // two dashes, 0-3 and 5-8, each a 2px-wide quad
    assert_eq!(s.items.len(), 1);
    let p = &s.items[0].polys;
    assert_eq!(p.len(), 2);
    assert_eq!(bounds(&p[0..1]), (0.0, 4.0, 3.0, 6.0));
    assert_eq!(bounds(&p[1..2]), (5.0, 4.0, 8.0, 6.0));
    // stroke-dashoffset 1: the pattern starts 1 in, so the dashes are 0-2,
    // 4-7 and 9-10
    let s = scene(
        "<svg><line x1=0 y1=5 x2=10 y2=5 stroke=black stroke-width=2 \
         stroke-dasharray='3 2' stroke-dashoffset=1></line></svg>",
    );
    let p = &s.items[0].polys;
    assert_eq!(p.len(), 3);
    assert_eq!(bounds(&p[0..1]), (0.0, 4.0, 2.0, 6.0));
    assert_eq!(bounds(&p[1..2]), (4.0, 4.0, 7.0, 6.0));
    assert_eq!(bounds(&p[2..3]), (9.0, 4.0, 10.0, 6.0));
}

#[test]
fn text_is_drawn_from_glyph_outlines() {
    if fonts().faces.is_empty() {
        return; // no fonts on this machine
    }
    let item_bounds = |body: &str| {
        let s = scene(body);
        assert_eq!(s.items.len(), 1, "{body}");
        bounds(&s.items[0].polys)
    };
    let start = item_bounds("<svg><text x=10 y=50 font-size=20>Hello</text></svg>");
    // glyphs sit on the baseline: ascenders above y=50, none far below
    assert!(start.1 < 40.0 && start.1 > 25.0, "{start:?}");
    assert!(start.3 <= 51.0 && start.3 > 49.0, "{start:?}");
    assert!(start.0 >= 10.0 && start.0 < 13.0, "{start:?}");
    let w = start.2 - 10.0;
    assert!(w > 30.0 && w < 70.0, "{start:?}");
    // middle and end move the chunk back by half and all of its advance
    let mid =
        item_bounds("<svg><text x=10 y=50 font-size=20 text-anchor=middle>Hello</text></svg>");
    let end = item_bounds("<svg><text x=10 y=50 font-size=20 text-anchor=end>Hello</text></svg>");
    let adv = start.0 - end.0;
    assert!(adv > w && adv < w + 5.0, "{start:?} {end:?}");
    assert!(((start.0 - mid.0) - adv / 2.0).abs() < 0.01, "{mid:?}");
    // collapsed white space: leading, trailing and repeated spaces go
    let spaced = item_bounds("<svg><text x=10 y=50 font-size=20>\n   Hello   \n </text></svg>");
    assert!(near(spaced, start), "{spaced:?} {start:?}");
    // a tspan with dy moves the rest down; its fill is its own
    let s = scene(
        "<svg><text x=10 y=50 font-size=20 fill=red>He<tspan dy=10 fill=blue>llo</tspan></text></svg>",
    );
    assert_eq!(s.items.len(), 2);
    assert_eq!(
        (s.items[0].solid(), s.items[1].solid()),
        (Some(RED), Some(BLUE))
    );
    let (a, b) = (bounds(&s.items[0].polys), bounds(&s.items[1].polys));
    assert!(
        (b.3 - 60.0).abs() < 1.5 && (a.3 - 50.0).abs() < 1.5,
        "{a:?} {b:?}"
    );
    // x lists place characters one by one
    let s = scene("<svg><text x='10 50' y=50 font-size=20>ab</text></svg>");
    let b = bounds(&s.items[0].polys);
    assert!(b.2 > 50.0 && b.2 < 65.0, "{b:?}");
}

#[test]
fn id_lookups_follow_mutations() {
    let mut doc = cs_html::parse_document(
        "<body><svg><rect id=a width=1 height=1 fill=red></rect>\
         <rect id=b width=2 height=2 fill=blue></rect><use href=#a></use></svg>",
        false,
    );
    let ctx = MediaContext {
        width: 800.0,
        height: 600.0,
        dpr: 1.0,
        dark: false,
    };
    let svg = doc
        .descendants(cs_dom::ROOT)
        .find(|&n| doc.tag(n) == Some("svg"))
        .unwrap();
    let used = |doc: &Document| {
        let styles = Cascade::new().compute(doc, &ctx, &ElementState::default());
        let (s, _) = build(doc, &styles, fonts(), svg, 100.0, 100.0);
        s.items.last().and_then(|i| i.solid())
    };
    assert_eq!(used(&doc), Some(RED));
    // the ids move: the use follows (the cached map is per version)
    let (a, b) = (
        doc.get_element_by_id("a").unwrap(),
        doc.get_element_by_id("b").unwrap(),
    );
    doc.set_attr(a, "id", "x");
    doc.set_attr(b, "id", "a");
    assert_eq!(used(&doc), Some(BLUE));
    // another document with the same ids
    let other = cs_html::parse_document(
        "<body><svg><rect id=a width=1 height=1 fill=green></rect><use href=#a></use></svg>",
        false,
    );
    let svg2 = other
        .descendants(cs_dom::ROOT)
        .find(|&n| other.tag(n) == Some("svg"))
        .unwrap();
    let styles = Cascade::new().compute(&other, &ctx, &ElementState::default());
    let (s, _) = build(&other, &styles, fonts(), svg2, 100.0, 100.0);
    assert_eq!(s.items.last().and_then(|i| i.solid()), Some(GREEN));
    assert_eq!(used(&doc), Some(BLUE));
}

#[test]
fn a_heavy_path_used_many_times_stays_in_budget() {
    // a 20,000-segment stroked path drawn by 500 uses: it is parsed once,
    // and the copies stop when the scene's point budget is spent
    let d: String = (0..20_000)
        .map(|i| format!("L{} {} ", i % 97, i % 89))
        .collect();
    let mut body =
        format!("<svg><defs><path id=p d='M0 0 {d}' fill=none stroke=black></path></defs>");
    for _ in 0..500 {
        body.push_str("<use href=#p></use>");
    }
    body.push_str("</svg>");
    let s = scene(&body);
    let points: usize = s.items.iter().flat_map(|i| &i.polys).map(|p| p.len()).sum();
    assert!(
        !s.items.is_empty() && s.items.len() < 500,
        "{}",
        s.items.len()
    );
    assert!(points <= MAX_SCENE_POINTS, "{points}");
}

#[test]
fn layers_are_sorted_outer_first() {
    let l = |start, end, opacity| SvgLayer {
        start,
        end,
        opacity,
        mask: None,
    };
    // pushed as their elements end: inner before outer
    let got = sort_layers(vec![
        l(1, 2, 0.1),
        l(0, 3, 0.2),
        l(3, 5, 0.3),
        l(4, 4, 0.4),
        l(5, 7, 0.5),
        l(5, 7, 0.6),
    ]);
    let got: Vec<(usize, usize, f32)> = got.iter().map(|l| (l.start, l.end, l.opacity)).collect();
    assert_eq!(
        got,
        [
            (0, 3, 0.2),
            (1, 2, 0.1),
            (3, 5, 0.3),
            // the same items: the later pushed (outer) first; the empty one
            // is dropped
            (5, 7, 0.6),
            (5, 7, 0.5),
        ]
    );
}

#[test]
fn features_not_built_yet_draw_nothing_new() {
    // the skeleton's neutral stubs: patterns fall back, image and markers
    // draw nothing; group opacity is a layer and an empty mask hides
    let s = scene(
        "<svg width=10 height=10><pattern id=p width=1 height=1></pattern>\
         <marker id=m></marker><mask id=k></mask>\
         <g opacity=.5><rect width=5 height=5 fill='url(#p) red' marker-end=url(#m)></rect>\
         <rect width=5 height=5 mask=url(#k)></rect></g>\
         <image href=a.png width=5 height=5></image></svg>",
    );
    // the masked rect is hidden by the empty mask; the pattern rect is
    // alone in its group, so its opacity folds into the colour
    assert!(s.layers.is_empty());
    assert_eq!(s.items.len(), 1);
    assert_eq!(s.items[0].solid().map(|c| (c.r, c.a)), Some((255, 128)));
}

#[test]
fn resource_content_draws_into_a_scene_of_its_own() {
    // the helper patterns and masks build on: a mask's two children drawn
    // at scale 2 into their own scene, the main scene untouched
    let doc = cs_html::parse_document(
        "<svg><mask id=m fill=blue><rect width=5 height=5></rect>\
         <circle r=1 fill=red></circle><mask id=n></mask></mask></svg>",
        false,
    );
    let styles = Cascade::new().compute(
        &doc,
        &MediaContext {
            width: 800.0,
            height: 600.0,
            dpr: 1.0,
            dark: false,
        },
        &ElementState::default(),
    );
    let m = doc.get_element_by_id("m").unwrap();
    let mut b = Builder::new(&doc, &styles, fonts());
    let tf = Tf {
        a: 2.0,
        b: 0.0,
        c: 0.0,
        d: 2.0,
        e: 0.0,
        f: 0.0,
    };
    let s = b.sub_scene(m, tf, 1.0, (100.0, 100.0), 0, 10.0, 10.0);
    assert!(
        b.items.is_empty() && b.boxes.is_empty(),
        "no boxes, no items"
    );
    assert_eq!((s.width, s.items.len()), (10.0, 2));
    assert_eq!(s.items[0].solid(), Some(Color::rgb(0, 0, 255)), "inherits");
    let xs: Vec<f32> = s.items[0].polys[0].iter().map(|p| p.0).collect();
    assert_eq!(xs.iter().cloned().fold(0.0, f32::max), 10.0, "5 at scale 2");
    // a reference back to the element being drawn draws nothing
    b.active.push(m);
    assert!(b
        .sub_scene(m, tf, 1.0, (100.0, 100.0), 0, 1.0, 1.0)
        .items
        .is_empty());
}
