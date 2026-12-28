use std::sync::OnceLock;

use cs_css::style::Display;
use cs_css::{Cascade, ElementState, MediaContext};
use cs_dom::{Document, ROOT};
use cs_font::FontDb;

use crate::*;

pub(crate) fn db() -> &'static FontDb {
    // The reference font set, so results do not depend on the machine's
    // other fonts (the numeric checks come from Chromium's references).
    static DB: OnceLock<FontDb> = OnceLock::new();
    DB.get_or_init(FontDb::reference)
}

fn has_fonts() -> bool {
    !db().faces.is_empty()
}

pub(crate) fn lay(html: &str, w: f32) -> (Document, LayoutResult) {
    let doc = cs_html::parse_document(html, false);
    let mut c = Cascade::new();
    let ctx = MediaContext {
        width: w,
        height: 600.0,
        dpr: 1.0,
        dark: false,
    };
    for st in doc.elements_by_tag(ROOT, "style") {
        c.add_author_sheet(&doc.text_content(st), &|u| u.to_string(), &ctx);
    }
    let styles = c.compute(&doc, &ctx, &ElementState::default());
    let r = layout(
        &doc,
        &styles,
        db(),
        &|_| ImageState::Loaded(100.0, 50.0),
        w,
        600.0,
    );
    (doc, r)
}

pub(crate) fn boxes(doc: &Document, r: &LayoutResult, id: &str) -> Rect {
    let n = doc
        .get_element_by_id(id)
        .unwrap_or_else(|| panic!("no #{id}"));
    r.element_boxes()
        .get(&n)
        .unwrap_or_else(|| panic!("#{id} has no box"))
        .0
}

/// The element's own block fragment (not unioned with descendants).
pub(crate) fn frag(doc: &Document, r: &LayoutResult, id: &str) -> Fragment {
    let n = doc.get_element_by_id(id).unwrap();
    let mut found = None;
    r.walk(&mut |f| {
        if found.is_none()
            && f.node == Some(n)
            && matches!(
                f.kind,
                FragKind::Box | FragKind::Image { .. } | FragKind::Control(_) | FragKind::Embed
            )
        {
            found = Some(f.clone());
        }
    });
    found.unwrap_or_else(|| panic!("#{id} has no fragment"))
}

pub(crate) fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.6
}

#[test]
fn margins_collapse_between_siblings_and_through_parents() {
    let (d, r) = lay(
        "<body style='margin:0'>\
         <div id=a style='margin:10px 0; height:20px'></div>\
         <div id=b style='margin:30px 0 0; height:20px'></div>\
         <div id=p style='margin-top:10px'><div id=c style='margin-top:25px;height:5px'></div></div>\
         <div id=e style='margin:15px 0'></div>\
         <div id=f style='margin-top:5px;height:10px'></div></body>",
        800.0,
    );
    let a = frag(&d, &r, "a").rect;
    let b = frag(&d, &r, "b").rect;
    assert!(near(a.y, 10.0), "a.y={}", a.y);
    assert!(near(b.y, 60.0), "b.y={} (10+20+max(10,30))", b.y);
    let p = frag(&d, &r, "p").rect;
    let c = frag(&d, &r, "c").rect;
    assert!(
        near(p.y, 80.0 + 25.0),
        "parent takes the child's larger margin: {}",
        p.y
    );
    assert!(near(c.y, p.y), "child sits at the parent's top");
    // the empty div's margins collapse with c's/p's bottom and f's top
    let f = frag(&d, &r, "f").rect;
    assert!(
        near(f.y, c.bottom() + 15.0),
        "f.y={} c.bottom={}",
        f.y,
        c.bottom()
    );
}

/// Margins collapse through an empty box of height 0 too, not only one of
/// height auto (found by the differential suite, `layout/margins`).
#[test]
fn margins_collapse_through_a_zero_height_box() {
    let (d, r) = lay(
        "<body style='margin:0'>\
         <div id=a style='margin-bottom:10px; height:20px'></div>\
         <div id=e style='margin:15px 0; height:0'></div>\
         <div id=f style='margin-top:20px; height:10px'></div></body>",
        800.0,
    );
    let a = frag(&d, &r, "a").rect;
    let f = frag(&d, &r, "f").rect;
    assert!(
        near(f.y, a.bottom() + 20.0),
        "f.y={} a.bottom={}",
        f.y,
        a.bottom()
    );
}

/// Content in an anonymous block starts at the container's content edge
/// (anonymous boxes had the initial 3px border widths).
#[test]
fn anonymous_blocks_have_no_border() {
    let (d, r) = lay(
        "<body style='margin:0'><div><p style='margin:0'>p</p><span id=s>s</span></div></body>",
        800.0,
    );
    let s = boxes(&d, &r, "s");
    assert!(near(s.x, 0.0), "span.x={}", s.x);
}

#[test]
fn auto_margins_center_with_max_width() {
    let (d, r) = lay("<body style='margin:0'><div id=a style='max-width:200px;margin:0 auto;height:10px'></div><div id=b style='width:50%;margin-left:auto;height:1px'></div>", 800.0);
    let a = frag(&d, &r, "a").rect;
    assert!(near(a.x, 300.0) && near(a.w, 200.0), "{a:?}");
    let b = frag(&d, &r, "b").rect;
    assert!(near(b.x, 400.0) && near(b.w, 400.0), "{b:?}");
}

#[test]
fn floats_and_clearance() {
    let (d, r) = lay(
        "<body style='margin:0'><div style='width:300px'>\
         <div id=f style='float:left;width:100px;height:50px'></div>\
         <div id=g style='float:right;width:80px;height:30px'></div>\
         <div id=bfc style='overflow:hidden;height:10px'></div>\
         <div id=cl style='clear:both;height:5px'></div></div>",
        800.0,
    );
    let f = frag(&d, &r, "f").rect;
    let g = frag(&d, &r, "g").rect;
    assert!(near(f.x, 0.0) && near(f.y, 0.0));
    assert!(near(g.x, 220.0) && near(g.y, 0.0), "{g:?}");
    let bfc = frag(&d, &r, "bfc").rect;
    assert!(
        near(bfc.x, 100.0) && near(bfc.w, 120.0),
        "a BFC avoids floats: {bfc:?}"
    );
    let cl = frag(&d, &r, "cl").rect;
    assert!(near(cl.y, 50.0), "cleared below both floats: {cl:?}");
}

#[test]
fn text_wraps_and_flows_around_floats() {
    if !has_fonts() {
        return;
    }
    let words = "lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor incididunt ut labore ".repeat(4);
    let (d, r) = lay(&format!("<body style='margin:0;font-size:16px'><div id=w style='width:200px'><div style='float:left;width:60px;height:40px'></div>{words}</div>"), 800.0);
    let w = frag(&d, &r, "w");
    let mut lines = std::collections::BTreeMap::new();
    let mut max_right = 0.0f32;
    r.walk(&mut |f| {
        if let FragKind::Text { baseline, .. } = f.kind {
            lines.entry((baseline * 10.0) as i32).or_insert(f.rect.x);
            let e = lines.get_mut(&((baseline * 10.0) as i32)).unwrap();
            *e = e.min(f.rect.x);
            max_right = max_right.max(f.rect.right());
        }
    });
    assert!(lines.len() >= 5, "wrapped into {} lines", lines.len());
    assert!(max_right <= 200.5, "text stays inside the box: {max_right}");
    let first_x = *lines.values().next().unwrap();
    let last_x = *lines.values().last().unwrap();
    assert!(
        first_x >= 60.0,
        "first line starts after the float: {first_x}"
    );
    assert!(
        near(last_x, 0.0),
        "later lines use the full width: {last_x}"
    );
    assert!(w.rect.h >= lines.len() as f32 * 16.0);
}

#[test]
fn text_align_and_inline_boxes() {
    if !has_fonts() {
        return;
    }
    let (d, r) = lay("<body style='margin:0'><p id=p style='text-align:center;width:400px;margin:0'>Hi <a id=l href=#x style='padding:0 5px;background:red'>there</a></p>", 800.0);
    let l = boxes(&d, &r, "l");
    let p = frag(&d, &r, "p").rect;
    assert!(l.x > 150.0 && l.right() < 250.0 + 40.0, "centered: {l:?}");
    assert!(near(p.h, l.h.max(p.h)));
    // hit-test the link text
    let hit = r.hit_test(l.x + l.w / 2.0, l.y + l.h / 2.0, 0.0).unwrap();
    let a = d.get_element_by_id("l").unwrap();
    assert!(hit == a || d.is_ancestor(a, hit), "hit {hit:?}");
}

#[test]
fn absolute_and_fixed_positioning() {
    let (d, r) = lay(
        "<body style='margin:0'><div id=c style='position:relative;width:400px;height:300px;margin-top:50px'>\
         <div id=a style='position:absolute;right:10px;bottom:20px;width:50px;height:40px'></div>\
         <div id=s style='position:absolute;height:5px;width:5px'></div></div>\
         <div id=fx style='position:fixed;top:0;left:0;right:0;height:30px'></div>\
         <div id=m style='position:absolute;left:0;right:0;width:100px;margin:auto;top:0;bottom:0;height:100px'></div>",
        800.0,
    );
    let a = frag(&d, &r, "a").rect;
    assert!(near(a.x, 340.0) && near(a.y, 50.0 + 240.0), "{a:?}");
    let s = frag(&d, &r, "s").rect;
    assert!(near(s.x, 0.0) && near(s.y, 50.0), "static position: {s:?}");
    let fx = frag(&d, &r, "fx");
    assert!(fx.fixed && near(fx.rect.w, 800.0));
    let m = frag(&d, &r, "m").rect;
    assert!(
        near(m.x, 350.0) && near(m.y, 250.0),
        "centered with auto margins: {m:?}"
    );
}

#[test]
fn flexbox_row_and_column() {
    let (d, r) = lay(
        "<body style='margin:0'><div id=f style='display:flex;width:300px;align-items:center'>\
         <div id=a style='flex:1;height:10px'></div><div id=b style='width:100px;height:30px'></div></div>\
         <div style='display:flex;justify-content:space-between;width:300px'><div id=c style='width:50px;height:5px'></div><div id=e style='width:50px;height:5px'></div></div>\
         <div style='display:flex;flex-direction:column;height:100px'><div id=g style='flex:1'></div><div id=h style='height:20px'></div></div>\
         <div style='display:flex;flex-wrap:wrap;width:100px'><div id=w1 style='width:60px;height:10px'></div><div id=w2 style='width:60px;height:10px'></div></div>",
        800.0,
    );
    let a = frag(&d, &r, "a").rect;
    let b = frag(&d, &r, "b").rect;
    assert!(near(a.w, 200.0) && near(b.x, 200.0), "{a:?} {b:?}");
    assert!(near(a.y, 10.0), "centered on the cross axis: {a:?}");
    let e = frag(&d, &r, "e").rect;
    assert!(near(e.x, 250.0), "space-between: {e:?}");
    let g = frag(&d, &r, "g").rect;
    let h = frag(&d, &r, "h").rect;
    assert!(
        near(g.h, 80.0) && near(h.y - g.y, 80.0),
        "column grow: {g:?} {h:?}"
    );
    let w1 = frag(&d, &r, "w1").rect;
    let w2 = frag(&d, &r, "w2").rect;
    assert!(
        near(w2.x, w1.x) && near(w2.y, w1.y + 10.0),
        "wrapped: {w1:?} {w2:?}"
    );
}

/// Three 60x30 items `i1`..`i3` in a 300x120 flex container (D's
/// flexrev.html) with extra container `style`.
fn reversed_flex(style: &str) -> (Document, LayoutResult) {
    lay(
        &format!(
            "<style>#f > div {{ width: 60px; height: 30px }}</style><body style='margin:0'>\
             <div id=f style='display:flex;width:300px;height:120px;{style}'>\
             <div id=i1></div><div id=i2></div><div id=i3></div></div>"
        ),
        800.0,
    )
}

/// The (x, y) of `i1`, `i2`, `i3`.
fn item_origins(d: &Document, r: &LayoutResult) -> [(f32, f32); 3] {
    ["i1", "i2", "i3"].map(|id| {
        let f = frag(d, r, id).rect;
        (f.x, f.y)
    })
}

#[test]
fn flex_row_reverse_starts_at_the_right() {
    // Chromium: 1@240 2@180 3@120 (the first item at the main-start edge)
    let (d, r) = reversed_flex("flex-direction:row-reverse");
    assert_eq!(
        item_origins(&d, &r),
        [(240.0, 0.0), (180.0, 0.0), (120.0, 0.0)]
    );
    // flex-end packs them at the left, still in reverse order
    let (d, r) = reversed_flex("flex-direction:row-reverse;justify-content:flex-end");
    assert_eq!(
        item_origins(&d, &r),
        [(120.0, 0.0), (60.0, 0.0), (0.0, 0.0)]
    );
}

#[test]
fn flex_column_reverse_starts_at_the_bottom() {
    // Chromium: 1@90 2@60 3@30 in the 120px tall container
    let (d, r) = reversed_flex("flex-direction:column-reverse");
    assert_eq!(
        item_origins(&d, &r),
        [(0.0, 90.0), (0.0, 60.0), (0.0, 30.0)]
    );
}

#[test]
fn flex_row_reverse_wraps_from_the_right() {
    // 130px wide: lines [1 2] and [3], each filled from the right
    let (d, r) = reversed_flex("flex-flow:row-reverse wrap;width:130px;height:auto");
    assert_eq!(
        item_origins(&d, &r),
        [(70.0, 0.0), (10.0, 0.0), (70.0, 30.0)]
    );
}

#[test]
fn tables() {
    let (d, r) = lay(
        "<body style='margin:0'><table style='border-spacing:0'>\
         <tr><td id=a style='width:100px;padding:0;height:20px'></td><td id=b style='width:50px;padding:0'></td></tr>\
         <tr><td id=c colspan=2 style='padding:0;height:10px'></td></tr></table>",
        800.0,
    );
    let a = frag(&d, &r, "a").rect;
    let b = frag(&d, &r, "b").rect;
    let c = frag(&d, &r, "c").rect;
    assert!(
        near(a.w, 100.0) && near(b.x - a.x, 100.0) && near(b.w, 50.0),
        "{a:?} {b:?}"
    );
    assert!(near(b.h, 20.0), "cells stretch to the row height: {b:?}");
    assert!(near(c.w, 150.0) && near(c.y - a.y, 20.0), "{c:?}");
}

#[test]
fn replaced_images() {
    let (d, r) = lay("<body style='margin:0'><img id=i src=x><img id=j src=x width=50><div style='width:40px'><img id=k src=x style='max-width:100%'></div>", 800.0);
    let i = frag(&d, &r, "i").rect;
    let j = frag(&d, &r, "j").rect;
    let k = frag(&d, &r, "k").rect;
    assert!(near(i.w, 100.0) && near(i.h, 50.0));
    assert!(near(j.w, 50.0) && near(j.h, 25.0), "ratio kept: {j:?}");
    assert!(near(k.w, 40.0) && near(k.h, 20.0), "max-width: {k:?}");
}

#[test]
fn list_markers_and_document_height() {
    if !has_fonts() {
        return;
    }
    let (_d, r) = lay("<ol start=3><li>one<li>two</ol><ul><li>x</ul>", 800.0);
    let mut markers = Vec::new();
    r.walk(&mut |f| {
        if let FragKind::Marker { text, .. } = &f.kind {
            markers.push(text.clone());
        }
    });
    assert_eq!(markers, vec!["3.", "4.", "•"]);
    assert!(r.height > 50.0);
}

#[test]
fn inline_boxes_close_on_their_line() {
    if !has_fonts() {
        return;
    }
    let words = "word ".repeat(60);
    let (d, r) = lay(&format!("<body style='margin:0'><p id=p style='width:300px;margin:0;line-height:20px'>a<sup id=s>1</sup> {words}</p>"), 800.0);
    let s = d.get_element_by_id("s").unwrap();
    let mut sups = 0;
    r.walk(&mut |f| {
        if f.node == Some(s) && matches!(f.kind, FragKind::InlineBox) {
            sups += 1;
        }
    });
    assert_eq!(sups, 1, "the <sup> box must not continue onto later lines");
    let p = frag(&d, &r, "p").rect;
    // only the first line may grow (a raised <sup> with a 20px line-height
    // pokes out of the strut, as in every browser)
    let lines = (p.h / 20.0).floor();
    assert!(
        p.h - lines * 20.0 < 6.0,
        "later lines keep their 20px height: {}",
        p.h
    );
}

#[test]
fn percentage_columns_leave_room_for_others() {
    let (d, r) = lay(
        "<body style='margin:0'><table id=t style='width:500px;border-spacing:0'><tr>\
         <td id=a style='padding:0'><div style='width:60px;height:10px'></div></td>\
         <td id=b style='width:100%;padding:0'>x</td></tr></table>",
        800.0,
    );
    let t = frag(&d, &r, "t").rect;
    let a = frag(&d, &r, "a").rect;
    let b = frag(&d, &r, "b").rect;
    assert!(near(a.w, 60.0), "{a:?}");
    assert!(
        near(b.x, 60.0) && near(b.right(), t.right()),
        "the 100% column takes the rest: {b:?} in {t:?}"
    );
}

#[test]
fn hit_test_finds_absolutely_positioned_links() {
    let (d, r) = lay("<body style='margin:0;font:20px sans-serif'><div style='position:absolute;left:0;top:0;width:300px;height:100px;background:red'></div><a id=l href=/two style='position:absolute;left:0;top:150px'>go to page two</a>", 800.0);
    let a = d.get_element_by_id("l").unwrap();
    let b = boxes(&d, &r, "l");
    assert!(b.y >= 149.0 && b.h > 10.0, "link box {b:?}");
    let hit = r.hit_test(10.0, 160.0, 0.0);
    assert!(
        hit == Some(a) || hit.map(|h| d.is_ancestor(a, h)).unwrap_or(false),
        "hit {hit:?}, link {a:?}"
    );
}

#[test]
fn a_static_overflow_box_does_not_clip_what_is_positioned_outside_it() {
    let (d, r) = lay(
        "<body style='margin:0'><div style='width:20px;height:20px;overflow:hidden'>\
         <div id=a style='position:absolute;left:0;top:50px;width:30px;height:30px'></div></div>\
         <div style='position:relative;width:20px;height:20px;overflow:hidden'>\
         <div id=b style='position:absolute;left:0;top:100px;width:30px;height:30px'></div></div>",
        800.0,
    );
    let id = |i| d.get_element_by_id(i).unwrap();
    assert_eq!(r.hit_test(10.0, 60.0, 0.0), Some(id("a")));
    // `b` is positioned in the box that clips it
    assert_ne!(r.hit_test(10.0, 130.0, 0.0), Some(id("b")));
}

#[test]
fn collapsed_borders_split_half_into_cells_and_table() {
    // 1px borders everywhere: each cell holds half of each side, the
    // table the outer halves (CSS 2.1 §17.6.2)
    let (d, r) = lay(
        "<body style='margin:0'><style>table{border-collapse:collapse}\
         td{border:1px solid #000;padding:0;width:20px;height:10px}</style>\
         <table id=t><tr id=r1><td id=a></td><td id=b></td></tr>\
         <tr id=r2><td id=c></td><td id=d></td></tr></table>",
        800.0,
    );
    let t = frag(&d, &r, "t").rect;
    // two 21px columns (20 + two halves), plus the outer halves
    assert!(near(t.w, 43.0), "{t:?}");
    let a = frag(&d, &r, "a").rect;
    assert!(
        near(a.x, 0.5) && near(a.y, 0.5),
        "cell inset by the table's half border: {a:?}"
    );
    assert!(near(a.h, 10.0 + 1.0), "cell height holds two halves: {a:?}");
    let c = frag(&d, &r, "c").rect;
    assert!(
        near(c.y, 0.5 + 11.0),
        "rows are one border pitch apart: {c:?}"
    );
    assert!(near(t.h, 22.0 + 1.0), "{t:?}");
    let r1 = frag(&d, &r, "r1").rect;
    assert!(near(r1.x, 0.5) && near(r1.h, 11.0), "{r1:?}");
}

#[test]
fn collapsed_border_conflict_widest_wins() {
    // a 3px table border against 1px cells: the table keeps half (1.5)
    // of the 3px line, the cell the other half
    let (d, r) = lay(
        "<body style='margin:0'><style>table{border-collapse:collapse;border:3px solid #000}\
         td{border:1px solid #000;padding:0;width:20px;height:10px}</style>\
         <table id=t><tr><td id=a></td></tr></table>",
        800.0,
    );
    let t = frag(&d, &r, "t");
    assert!(
        near(t.border[0], 1.5) && near(t.border[3], 1.5),
        "{:?}",
        t.border
    );
    let a = frag(&d, &r, "a");
    assert!(
        near(a.border[0], 1.5),
        "cell side holds half of the winner: {:?}",
        a.border
    );
    assert!(near(a.rect.x, 1.5), "{:?}", a.rect);
    assert!(near(t.rect.w, 20.0 + 6.0), "{:?}", t.rect);
}

#[test]
fn caption_is_outside_the_table_border_box() {
    let (d, r) = lay(
        "<body style='margin:0'><table id=t style='border:2px solid #000;border-spacing:0'>\
         <caption id=c style='height:20px'>x</caption>\
         <tr><td id=a style='padding:0;width:50px;height:10px'></td></tr></table>",
        800.0,
    );
    let t = frag(&d, &r, "t");
    let c = frag(&d, &r, "c").rect;
    assert!(
        near(c.x, 0.0) && near(c.y, 0.0) && near(c.w, 54.0),
        "caption spans the border box: {c:?}"
    );
    assert!(near(t.rect.h, 20.0 + 14.0), "{:?}", t.rect);
    let a = frag(&d, &r, "a").rect;
    assert!(
        near(a.y, 22.0) && near(a.x, 2.0),
        "grid starts below the caption: {a:?}"
    );
    assert!(
        near(t.box_rect().y, 20.0) && near(t.box_rect().h, 14.0),
        "{:?}",
        t.box_rect()
    );
}

#[test]
fn caption_bottom_goes_below_the_table_border() {
    let (d, r) = lay(
        "<body style='margin:0'><table id=t style='border:2px solid #000;border-spacing:0'>\
         <caption id=c style='caption-side:bottom;height:20px;margin-top:3px'>x</caption>\
         <tr><td id=a style='padding:0;width:50px;height:10px'></td></tr></table>",
        800.0,
    );
    let c = frag(&d, &r, "c").rect;
    let a = frag(&d, &r, "a").rect;
    assert!(near(a.y, 2.0), "{a:?}");
    assert!(
        near(c.y, 14.0 + 3.0),
        "caption below the bottom border plus its margin: {c:?}"
    );
    assert!(near(frag(&d, &r, "t").rect.h, 14.0 + 23.0));
}

fn lay_broken_images(html: &str, w: f32) -> (Document, LayoutResult) {
    let doc = cs_html::parse_document(html, false);
    let mut c = Cascade::new();
    let ctx = MediaContext {
        width: w,
        height: 600.0,
        dpr: 1.0,
        dark: false,
    };
    let styles = c.compute(&doc, &ctx, &ElementState::default());
    let r = layout(&doc, &styles, db(), &|_| ImageState::Broken, w, 600.0);
    (doc, r)
}

/// Form controls take Chromium's intrinsic sizes (A4-W1): a text input is
/// `size` average characters plus the widest glyph wide.
#[test]
fn text_input_and_textarea_intrinsic_sizes() {
    if !has_fonts() {
        return;
    }
    let (d, r) = lay(
        "<body style='margin:0'><input id=a><br><input id=b size=8><br>\
         <textarea id=t></textarea><br><textarea id=u cols=10 rows=3></textarea>",
        800.0,
    );
    let a = frag(&d, &r, "a").rect;
    assert!(near(a.w, 185.0) && near(a.h, 21.0), "input {a:?}");
    let b = frag(&d, &r, "b").rect;
    assert!(near(b.w, 89.0), "size=8 input {b:?}");
    let t = frag(&d, &r, "t").rect;
    assert!(near(t.w, 182.0) && near(t.h, 36.0), "textarea {t:?}");
    let u = frag(&d, &r, "u").rect;
    assert!(near(u.w, 102.0) && near(u.h, 51.0), "cols/rows {u:?}");
}

#[test]
fn checkbox_radio_progress_and_select_geometry() {
    if !has_fonts() {
        return;
    }
    let (d, r) = lay(
        "<body style='margin:0;font:16px/20px sans-serif'><span id=l>x</span>\
         <input id=c type=checkbox><input id=r type=radio>\
         <select id=s><option>x<option>y</select><progress id=p value=.4></progress>",
        800.0,
    );
    let c = frag(&d, &r, "c").rect;
    assert!(near(c.w, 13.0) && near(c.h, 13.0), "checkbox {c:?}");
    let rd = frag(&d, &r, "r").rect;
    assert!(near(rd.x - c.right(), 3.0 + 5.0), "margins 3px, then 5px");
    // the checkbox's bottom border edge sits on the baseline, so its
    // 3px bottom margin hangs below the baseline of the text
    let l = boxes(&d, &r, "l");
    // (the inline box's top is the baseline minus the whole-pixel ascent, 14px
    // for 16px sans-serif; the forms/form-controls differential pages agree
    // with Chromium on the checkbox position)
    assert!(near(c.bottom(), l.y + 14.0), "{c:?} vs text {l:?}");
    let s = frag(&d, &r, "s").rect;
    assert!(near(s.h, 19.0) && near(s.w, 7.0 + 22.0), "select {s:?}");
    let p = frag(&d, &r, "p").rect;
    assert!(near(p.w, 160.0) && near(p.h, 16.0), "progress {p:?}");
}

/// A rendered `<legend>` sits over the fieldset's top border (A4-W5).
#[test]
fn legend_is_laid_out_over_the_fieldset_border() {
    if !has_fonts() {
        return;
    }
    let (d, r) = lay(
        "<body style='margin:0;font:16px/20px sans-serif'>\
         <fieldset id=f style='width:200px'><legend id=g>Legend</legend><div id=c>in</div></fieldset>",
        800.0,
    );
    let f = frag(&d, &r, "f");
    let g = frag(&d, &r, "g").rect;
    let c = frag(&d, &r, "c").rect;
    // x: margin 2 + border 2 + padding 12
    assert!(near(g.x, 16.0) && near(g.y, 0.0), "legend {g:?}");
    assert!(g.w < 100.0 && g.w > 20.0, "shrink-to-fit legend {g:?}");
    assert!(near(g.h, 20.0), "legend {g:?}");
    // content starts below the legend plus the 0.35em padding
    assert!(near(c.y, 20.0 + 5.6), "content {c:?}");
    // the top border is drawn at the legend's middle: (20 - 2) / 2
    assert!(
        near(f.border_top_inset, 9.0),
        "inset {}",
        f.border_top_inset
    );
    let (x0, x1) = f.border_gap.expect("border gap behind the legend");
    assert!(
        near(x0, 14.0) && near(x1, g.right() - f.rect.x),
        "{x0} {x1}"
    );
}

/// A failed image with alt text becomes an inline box holding the text,
/// even when width and height are given (A4-W17).
#[test]
fn broken_image_with_alt_text_is_inline() {
    if !has_fonts() {
        return;
    }
    let (d, r) = lay_broken_images(
        "<body style='margin:0;font:16px/20px sans-serif'>\
         <img id=a src=x.png alt='alt text' width=80 height=30>",
        800.0,
    );
    let a = boxes(&d, &r, "a");
    assert!(near(a.h, 20.0), "one line of text: {a:?}");
    assert!(a.w > 40.0 && !near(a.w, 80.0), "text width, not 80: {a:?}");
}

const DJV: &str = "font:16px/20px 'DejaVu Sans'";

fn has_dejavu() -> bool {
    has_fonts()
        && db()
            .query(&["DejaVu Sans".to_string()], 400, false)
            .is_some()
}

#[test]
fn ex_is_the_fonts_x_height() {
    if !has_dejavu() {
        return;
    }
    cs_css::values::set_x_height_provider(|families, weight, italic| {
        let spec = cs_font::FontSpec {
            families: families.to_vec(),
            size: 100.0,
            weight,
            italic,
            ..Default::default()
        };
        db().metrics(&spec).x_height / 100.0
    });
    let (d, r) = lay(
        &format!("<body style=\"margin:0;{DJV}\"><div id=a style='width:20ex;height:5px'></div>"),
        800.0,
    );
    // Chromium: DejaVu Sans x-height 1120/2048 em = 8.75px at 16px
    assert!(
        near(boxes(&d, &r, "a").w, 175.0),
        "{:?}",
        boxes(&d, &r, "a")
    );
}

#[test]
fn line_with_sub_and_mixed_sizes_matches_chromium() {
    if !has_dejavu() {
        return;
    }
    let (d, r) = lay(
        &format!(
            "<body style=\"margin:0;{DJV}\"><p id=p style='width:400px;margin:0'>mixed \
             <span style='font-size:24px'>big</span> small <sup>sup</sup><sub>sub</sub></p>"
        ),
        800.0,
    );
    // Chromium (layout/line-height reference): 30.52
    assert!(
        near(boxes(&d, &r, "p").h, 30.52),
        "{:?}",
        boxes(&d, &r, "p")
    );
}

#[test]
fn inline_blocks_sit_on_the_strut_like_chromium() {
    if !has_dejavu() {
        return;
    }
    let (d, r) = lay(
        &format!(
            "<!doctype html><body style=\"margin:0;{DJV}\"><div id=l>\
             <div id=a style='display:inline-block;width:10px;height:60px;margin:8px'></div>\
             <div id=b style='display:inline-block;width:10px;height:90px;margin:8px'></div></div>"
        ),
        800.0,
    );
    // margin box 106 above the baseline, strut below: rounded ascent 15 +
    // floor(half-leading 0.5) = 15 above, 5 below
    assert_eq!(boxes(&d, &r, "l").h, 111.0);
    assert_eq!(boxes(&d, &r, "b").y, 8.0);
}

// ---- SVG geometry (A4-W6)

/// The box of `#id`, which must exist, as (x, y, w, h).
fn sbox(d: &Document, r: &LayoutResult, id: &str) -> (f32, f32, f32, f32) {
    let b = boxes(d, r, id);
    (b.x, b.y, b.w, b.h)
}

fn svg_page(svg: &str) -> (Document, LayoutResult) {
    lay(&format!("<body style='margin:0'>{svg}"), 800.0)
}

fn same(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) -> bool {
    near(a.0, b.0) && near(a.1, b.1) && near(a.2, b.2) && near(a.3, b.3)
}

#[test]
fn svg_shapes_have_boxes_like_getboundingclientrect() {
    // Chromium (dom/innerhtml): <svg><circle r=1> at (39.27, 8) has its
    // circle at (38.27, 7), 2x2: the box is not clipped to the viewport
    let (d, r) = svg_page("<svg id=s><circle id=c r=1></circle></svg>");
    assert_eq!(sbox(&d, &r, "s"), (0.0, 0.0, 300.0, 150.0));
    assert!(same(sbox(&d, &r, "c"), (-1.0, -1.0, 2.0, 2.0)));
    // paint/images: a 60x60 svg with a rect of the same size
    let (d, r) = svg_page(
        "<span style='display:inline-block;width:20px'></span>\
         <svg id=s width=60 height=60><rect id=a width=60 height=60 fill=teal></rect></svg>",
    );
    let s = sbox(&d, &r, "s");
    assert_eq!((s.2, s.3), (60.0, 60.0));
    assert!(same(sbox(&d, &r, "a"), s), "{:?} {s:?}", sbox(&d, &r, "a"));
}

#[test]
fn every_shape_kind_has_its_bounding_box() {
    let (d, r) = svg_page(
        "<svg id=s width=200 height=200>\
         <rect id=r x=10 y=20 width=30 height=40 rx=5></rect>\
         <circle id=c cx=100 cy=50 r=20></circle>\
         <ellipse id=e cx=100 cy=100 rx=30 ry=10></ellipse>\
         <line id=l x1=5 y1=150 x2=65 y2=190 stroke=black stroke-width=10></line>\
         <polyline id=pl points='10,100 50,120 30,180'></polyline>\
         <polygon id=pg points='150 120 190 120 170 180'></polygon>\
         <path id=p d='M120 160 h30 v20 h-30 z'></path>\
         <path id=q d='M0 0 C 0 100 100 100 100 0' transform='translate(100 0) scale(.5)'></path>\
         </svg>",
    );
    assert!(same(sbox(&d, &r, "r"), (10.0, 20.0, 30.0, 40.0)));
    assert!(same(sbox(&d, &r, "c"), (80.0, 30.0, 40.0, 40.0)));
    assert!(same(sbox(&d, &r, "e"), (70.0, 90.0, 60.0, 20.0)));
    // the stroke is not part of the box
    assert!(same(sbox(&d, &r, "l"), (5.0, 150.0, 60.0, 40.0)));
    assert!(same(sbox(&d, &r, "pl"), (10.0, 100.0, 40.0, 80.0)));
    assert!(same(sbox(&d, &r, "pg"), (150.0, 120.0, 40.0, 60.0)));
    assert!(same(sbox(&d, &r, "p"), (120.0, 160.0, 30.0, 20.0)));
    // the cubic's own box is 100 wide and 75 high (its curve peaks at 75)
    let q = sbox(&d, &r, "q");
    assert!(near(q.0, 100.0) && near(q.2, 50.0), "{q:?}");
    assert!((q.3 - 37.5).abs() < 1.0, "{q:?}");
}

#[test]
fn viewbox_and_preserve_aspect_ratio_place_the_shapes() {
    let rect = "<rect id=a x=10 y=10 width=20 height=20></rect>";
    // 100x100 into 200x100: scale 1, centred horizontally
    let (d, r) = svg_page(&format!(
        "<svg width=200 height=100 viewBox='0 0 100 100'>{rect}</svg>"
    ));
    assert!(same(sbox(&d, &r, "a"), (60.0, 10.0, 20.0, 20.0)));
    let (d, r) = svg_page(&format!(
        "<svg width=200 height=100 viewBox='0 0 100 100' preserveAspectRatio='xMinYMin'>{rect}</svg>"
    ));
    assert!(same(sbox(&d, &r, "a"), (10.0, 10.0, 20.0, 20.0)));
    let (d, r) = svg_page(&format!(
        "<svg width=200 height=100 viewBox='0 0 100 100' preserveAspectRatio='xMaxYMax'>{rect}</svg>"
    ));
    assert!(same(sbox(&d, &r, "a"), (110.0, 10.0, 20.0, 20.0)));
    let (d, r) = svg_page(&format!(
        "<svg width=200 height=100 viewBox='0 0 100 100' preserveAspectRatio='none'>{rect}</svg>"
    ));
    assert!(same(sbox(&d, &r, "a"), (20.0, 10.0, 40.0, 20.0)));
    // slice covers: scale 2, the top 50 of the viewBox is cut off
    let (d, r) = svg_page(&format!(
        "<svg width=200 height=100 viewBox='0 0 100 100' preserveAspectRatio='xMidYMid slice'>{rect}</svg>"
    ));
    assert!(same(sbox(&d, &r, "a"), (20.0, -30.0, 40.0, 40.0)));
    // the viewBox origin
    let (d, r) = svg_page(
        "<svg width=100 height=100 viewBox='10 10 50 50'><rect id=a x=10 y=10 width=5 height=5></rect></svg>",
    );
    assert!(same(sbox(&d, &r, "a"), (0.0, 0.0, 10.0, 10.0)));
    // an invalid viewBox is ignored
    let (d, r) = svg_page(
        "<svg width=100 height=100 viewBox='0 0 0 50'><rect id=a x=10 y=10 width=5 height=5></rect></svg>",
    );
    assert!(same(sbox(&d, &r, "a"), (10.0, 10.0, 5.0, 5.0)));
}

#[test]
fn transforms_and_groups() {
    let (d, r) = svg_page(
        "<svg width=300 height=300>\
         <g id=g transform='translate(100 50)'>\
           <rect id=a width=10 height=10 transform='scale(2)'></rect>\
           <circle id=c cx=50 cy=50 r=10></circle>\
         </g>\
         <rect id=rot x=0 y=0 width=10 height=10 transform='translate(200 200) rotate(45)'></rect>\
         <rect id=m width=10 height=20 transform='matrix(1 0 0 1 7 9)'></rect>\
         <rect id=sk width=10 height=10 transform='skewX(45)'></rect>\
         </svg>",
    );
    assert!(same(sbox(&d, &r, "a"), (100.0, 50.0, 20.0, 20.0)));
    assert!(same(sbox(&d, &r, "c"), (140.0, 90.0, 20.0, 20.0)));
    // a group's box is the union of its children's
    assert!(same(sbox(&d, &r, "g"), (100.0, 50.0, 60.0, 60.0)));
    // the bounds of the rotated square: sqrt(2)*10 wide
    let rr = 10.0 * 2.0f32.sqrt();
    assert!(same(sbox(&d, &r, "rot"), (200.0 - rr / 2.0, 200.0, rr, rr)));
    assert!(same(sbox(&d, &r, "m"), (7.0, 9.0, 10.0, 20.0)));
    assert!(same(sbox(&d, &r, "sk"), (0.0, 0.0, 20.0, 10.0)));
}

#[test]
fn a_nested_svg_is_a_viewport() {
    let (d, r) = svg_page(
        "<svg width=300 height=300><svg id=n x=50 y=60 width=100 height=100 viewBox='0 0 10 10'>\
         <rect id=a x=1 y=1 width=2 height=2></rect></svg></svg>",
    );
    assert!(same(sbox(&d, &r, "a"), (60.0, 70.0, 20.0, 20.0)));
    assert!(same(sbox(&d, &r, "n"), (60.0, 70.0, 20.0, 20.0)));
}

#[test]
fn svg_elements_without_geometry_have_no_box() {
    let (d, r) = svg_page(
        "<svg width=100 height=100>\
         <rect id=none width=10 height=10 style='display:none'></rect>\
         <rect id=zero width=0 height=10></rect>\
         <circle id=nor></circle>\
         <path id=nod></path>\
         <path id=bad d='L 5 5'></path>\
         <g id=empty></g>\
         <defs id=defs><rect id=indefs width=5 height=5></rect></defs>\
         <text id=text x=5 y=5>hi</text>\
         <rect id=ok width=10 height=10 style='visibility:hidden'></rect>\
         </svg>",
    );
    let all = r.element_boxes();
    for id in [
        "none", "zero", "nor", "nod", "bad", "empty", "defs", "indefs",
    ] {
        let n = d.get_element_by_id(id).unwrap();
        assert!(!all.contains_key(&n), "#{id} has a box");
    }
    // text has the box of its glyphs' outlines (when there is a font)
    let text = d.get_element_by_id("text").unwrap();
    assert_eq!(all.contains_key(&text), has_fonts());
    // visibility:hidden keeps the box (it is only not painted)
    assert!(same(sbox(&d, &r, "ok"), (0.0, 0.0, 10.0, 10.0)));
}

#[test]
fn svg_sizes_follow_css_and_the_viewbox() {
    let (d, r) = svg_page(
        "<svg id=s style='width:50px;height:20px'><rect id=a width=100% height=100%></rect></svg>",
    );
    assert_eq!(sbox(&d, &r, "s"), (0.0, 0.0, 50.0, 20.0));
    // percentages are of the viewport
    assert!(same(sbox(&d, &r, "a"), (0.0, 0.0, 50.0, 20.0)));
    let (d, r) = svg_page(
        "<svg id=s width=80 height=40 style='overflow:visible'><rect id=a x=70 width=100 height=10></rect></svg>",
    );
    assert!(same(sbox(&d, &r, "a"), (70.0, 0.0, 100.0, 10.0)));
    assert_eq!(sbox(&d, &r, "s").2, 80.0);
}

#[test]
fn svg_scene_has_fill_and_stroke_polygons() {
    let (d, r) = svg_page(
        "<svg id=s width=50 height=50 style='color:red'>\
         <g fill=blue stroke=currentColor stroke-width=4 opacity=.5>\
           <rect x=10 y=10 width=20 height=20 fill-opacity=.5></rect>\
           <path d='M0 40 L50 40' fill=none stroke=green></path>\
         </g>\
         <circle cx=5 cy=5 r=3 fill=none></circle>\
         </svg>",
    );
    let n = d.get_element_by_id("s").unwrap();
    let mut scene = None;
    r.walk(&mut |f| {
        if f.node == Some(n) {
            if let FragKind::Svg(s) = &f.kind {
                scene = Some(s.clone());
            }
        }
    });
    let s = scene.expect("an svg fragment");
    assert!(s.clip, "svg:not(:root) clips");
    // rect fill, rect stroke, line stroke: no fill for `none`, no circle
    assert_eq!(s.items.len(), 3, "{:?}", s.items);
    let c = |i: usize| s.items[i].solid().unwrap();
    // the group's opacity is a layer over the three items, not in them
    assert_eq!(s.layers.len(), 1);
    assert_eq!(
        (s.layers[0].start, s.layers[0].end, s.layers[0].opacity),
        (0, 3, 0.5)
    );
    assert_eq!((c(0).r, c(0).b, c(0).a), (0, 255, 128), "blue at 50%");
    assert_eq!((c(1).r, c(1).a), (255, 255), "currentColor");
    assert_eq!((c(2).g, c(2).a), (128, 255));
}

#[test]
fn hostile_svg_stays_finite_and_bounded() {
    let big = "9".repeat(400);
    let svg = format!(
        "<svg width=100 height=100 viewBox='0 0 1e300 1e300'>\
         <rect id=a x=-1e308 y=1e308 width=1e308 height=1e308 transform='scale(1e300)'></rect>\
         <circle id=b r={big}></circle>\
         <path id=c d='M0 0 A1e308 1e308 0 1 1 1e308 1e308 C1e308 1e308 -1e308 1e308 1 1' stroke=red stroke-width=1e308></path>\
         <polygon id=d points='{}'></polygon>\
         <g transform='scale(1e308) scale(1e308)'><rect id=e width=1 height=1></rect></g>\
         <path id=f d='M0 0 {}' stroke=black></path>\
         </svg>",
        "1,1 ".repeat(50_000),
        "l1 1 ".repeat(150_000),
    );
    let (d, r) = svg_page(&svg);
    for (_, (b, _)) in r.element_boxes() {
        assert!(
            b.x.is_finite() && b.y.is_finite() && b.w.is_finite() && b.h.is_finite(),
            "{b:?}"
        );
    }
    let _ = d;
}

#[test]
fn svg_overflow_regressions_found_by_the_fuzzer() {
    // a viewBox ratio of 1e308 made the svg infinitely wide
    let (d, r) = svg_page("<svg id=s height=1 viewBox='7 10 1e308 1'></svg>");
    let s = boxes(&d, &r, "s");
    assert!(s.w.is_finite() && s.w <= 1.0e7, "{s:?}");
    let (d, r) = svg_page(&format!(
        "<svg id=s width={} height=3></svg>",
        "9".repeat(60)
    ));
    assert!(boxes(&d, &r, "s").w.is_finite());
    // a transform that overflows only after the points are mapped
    let (d, r) = svg_page(
        "<svg id=s width=50 height=50><polygon id=p points='1 2 -5 5 5 3' \
         transform='rotate(25 3 7) rotate(5 9 5) scale(1e308)'></polygon></svg>",
    );
    let n = d.get_element_by_id("s").unwrap();
    r.walk(&mut |f| {
        if let (Some(m), FragKind::Svg(s)) = (f.node, &f.kind) {
            assert_eq!(m, n);
            for it in &s.items {
                for p in &it.polys {
                    assert!(p.iter().all(|q| q.0.is_finite() && q.1.is_finite()));
                }
            }
        }
    });
}

// ---- MathML Core basics (A4-W7) ----

fn math_page(body: &str) -> (Document, LayoutResult) {
    lay(
        &format!("<!doctype html><style>body{{margin:0;font:16px/20px 'DejaVu Sans',sans-serif}}</style>{body}"),
        800.0,
    )
}

fn display_of(doc: &Document, r: &LayoutResult, id: &str) -> Display {
    let _ = r;
    let n = doc.get_element_by_id(id).unwrap();
    let ctx = MediaContext {
        width: 800.0,
        height: 600.0,
        dpr: 1.0,
        dark: false,
    };
    Cascade::new()
        .compute(doc, &ctx, &ElementState::default())
        .get(n)
        .unwrap()
        .display
}

#[test]
fn math_display_types_follow_the_ua_sheet() {
    let (d, r) = math_page(
        "<math id=a><mi id=i>x</mi></math><math id=b display=block><mrow id=m><mn>1</mn></mrow></math>",
    );
    assert_eq!(display_of(&d, &r, "a"), Display::Math);
    assert_eq!(display_of(&d, &r, "i"), Display::BlockMath);
    assert_eq!(display_of(&d, &r, "b"), Display::BlockMath);
    assert_eq!(display_of(&d, &r, "m"), Display::BlockMath);
}

#[test]
fn single_char_mi_is_italic_and_longer_ones_are_not() {
    let doc = cs_html::parse_document(
        "<math><mi id=a>x</mi><mi id=b>sin</mi><mi id=c>2</mi></math>",
        false,
    );
    let mut c = Cascade::new();
    let ctx = MediaContext {
        width: 800.0,
        height: 600.0,
        dpr: 1.0,
        dark: false,
    };
    let st = c.compute(&doc, &ctx, &ElementState::default());
    let it = |id: &str| st.get(doc.get_element_by_id(id).unwrap()).unwrap().italic;
    assert!(it("a"));
    assert!(!it("b"));
    assert!(!it("c"));
}

#[test]
fn math_token_box_is_its_ink() {
    // The Chromium reference was recorded with DejaVu Sans and no real
    // oblique face (the italic <mi> is a synthetic oblique); skip where
    // the italic query resolves to another face.
    let synthetic_oblique = has_dejavu()
        && db()
            .query(&["DejaVu Sans".to_string()], 400, true)
            .is_some_and(|i| {
                let f = &db().faces[i];
                f.family == "DejaVu Sans" && !f.italic
            });
    if !synthetic_oblique {
        return;
    }
    // Chromium (dom/innerhtml): <math><mi>x</mi></math> is 8.92 x 8 at 16px
    let (d, r) = math_page("<p style='margin:0'><math id=m><mi id=i>x</mi></math></p>");
    let m = boxes(&d, &r, "m");
    let i = boxes(&d, &r, "i");
    assert!((m.w - 8.92).abs() < 1.0, "{m:?}");
    assert!((m.h - 8.0).abs() < 1.0, "{m:?}");
    assert_eq!((i.w, i.h), (m.w, m.h));
    // an inline math sits on the baseline: its bottom is at the baseline
    // (15 = half-leading 2 + ascent 15 - 2... the line's baseline), above
    // the line box bottom
    assert!(m.bottom() < 20.0 && m.bottom() > 12.0, "{m:?}");
}

#[test]
fn display_block_math_fills_the_line() {
    if !has_fonts() {
        return;
    }
    let (d, r) = math_page("<math id=m display=block><mi>x</mi></math><i id=after>y</i>");
    let m = boxes(&d, &r, "m");
    assert_eq!(m.w, 800.0);
    assert!(boxes(&d, &r, "after").y >= m.bottom() - 0.01);
}

#[test]
fn mrow_lays_children_out_in_a_row_on_one_baseline() {
    if !has_fonts() {
        return;
    }
    let (d, r) = math_page(
        "<math><mrow id=r><mi id=a>a</mi><mn id=b>12</mn><mtext id=c>t</mtext></mrow></math>",
    );
    let (a, b, c, row) = (
        boxes(&d, &r, "a"),
        boxes(&d, &r, "b"),
        boxes(&d, &r, "c"),
        boxes(&d, &r, "r"),
    );
    assert!((b.x - a.right()).abs() < 0.01 && (c.x - b.right()).abs() < 0.01);
    assert!((row.w - (a.w + b.w + c.w)).abs() < 0.01);
    // digits are taller than x: the tokens share a baseline
    assert!(b.h > a.h);
    assert!((a.bottom() - b.bottom()).abs() < 3.0);
}

#[test]
fn mo_has_default_spacing_in_infix_position() {
    if !has_fonts() {
        return;
    }
    let (d, r) = math_page(
        "<math><mi>a</mi><mo id=o>=</mo><mi>b</mi><mo id=p lspace=0 rspace=0>=</mo><mo id=q lspace=10px>+</mo></math>",
    );
    let o = boxes(&d, &r, "o");
    let p = boxes(&d, &r, "p");
    // 5/18 em either side of the glyph at 16px
    assert!(
        (o.w - p.w - 2.0 * 16.0 * 5.0 / 18.0).abs() < 0.5,
        "{o:?} {p:?}"
    );
    let q = boxes(&d, &r, "q");
    assert!(q.w > p.w + 9.0);
}

#[test]
fn mspace_takes_its_attributes() {
    if !has_fonts() {
        return;
    }
    let (d, r) = math_page("<math><mspace id=s width=20px height=5px depth=3px></mspace></math>");
    let s = boxes(&d, &r, "s");
    assert_eq!((s.w, s.h), (20.0, 8.0));
}

#[test]
fn mfrac_stacks_numerator_over_denominator_with_a_rule() {
    if !has_fonts() {
        return;
    }
    let (d, r) = math_page(
        "<math><mfrac id=f><mn id=n>1</mn><mrow id=de><mi>x</mi><mo>+</mo><mn>2</mn></mrow></mfrac></math>",
    );
    let (f, n, de) = (boxes(&d, &r, "f"), boxes(&d, &r, "n"), boxes(&d, &r, "de"));
    assert!(
        n.bottom() < de.y,
        "numerator above denominator: {n:?} {de:?}"
    );
    assert!((f.w - de.w).abs() < 0.01, "as wide as the wider part");
    assert!(
        ((n.x + n.w / 2.0) - (f.x + f.w / 2.0)).abs() < 0.5,
        "numerator centred"
    );
    assert!(f.h > n.h + de.h, "room for the rule");
    // the rule is drawn
    let mut rules = 0;
    r.walk(&mut |fr| {
        if matches!(fr.kind, FragKind::Svg(_)) {
            rules += 1;
        }
    });
    assert!(rules >= 1);
    // linethickness=0 draws none
    let (_, r2) = math_page("<math><mfrac linethickness=0><mn>1</mn><mn>2</mn></mfrac></math>");
    let mut rules = 0;
    r2.walk(&mut |fr| {
        if let FragKind::Svg(s) = &fr.kind {
            rules += s.items.len();
        }
    });
    assert_eq!(rules, 0);
}

#[test]
fn msup_and_msub_shift_smaller_scripts() {
    if !has_fonts() {
        return;
    }
    let (d, r) = math_page(
        "<math><msup><mi id=b>x</mi><mn id=p>2</mn></msup><msub><mi id=c>y</mi><mn id=q>1</mn></msub><msubsup><mi>z</mi><mn id=s1>1</mn><mn id=s2>2</mn></msubsup></math>",
    );
    let (b, p) = (boxes(&d, &r, "b"), boxes(&d, &r, "p"));
    assert!(p.x >= b.right() - 0.01);
    assert!(p.y < b.y, "superscript is raised: {p:?} {b:?}");
    let digit = boxes(&d, &r, "p").h;
    assert!(digit < 11.0, "scripts are smaller: {digit}");
    let (c, q) = (boxes(&d, &r, "c"), boxes(&d, &r, "q"));
    assert!(q.bottom() > c.bottom(), "subscript is lowered: {q:?} {c:?}");
    let (s1, s2) = (boxes(&d, &r, "s1"), boxes(&d, &r, "s2"));
    assert!(s2.bottom() < s1.y + 0.01, "sup above sub: {s1:?} {s2:?}");
    assert!((s1.x - s2.x).abs() < 0.01);
}

#[test]
fn msqrt_makes_room_for_the_radical() {
    if !has_fonts() {
        return;
    }
    let (d, r) = math_page("<math><msqrt id=q><mi id=a>x</mi></msqrt></math>");
    let (q, a) = (boxes(&d, &r, "q"), boxes(&d, &r, "a"));
    assert!(a.x > q.x + 4.0, "radical sign on the left: {q:?} {a:?}");
    assert!(a.y > q.y + 0.5, "overbar above the content: {q:?} {a:?}");
    assert!((q.right() - a.right()).abs() < 0.01);
    let mut lines = 0;
    r.walk(&mut |fr| {
        if let FragKind::Svg(s) = &fr.kind {
            lines += s.items.len();
        }
    });
    assert!(lines >= 1);
}

#[test]
fn mroot_puts_a_smaller_index_in_the_radicals_upper_left() {
    if !has_fonts() {
        return;
    }
    let (d, r) = math_page(
        "<math><mroot id=q><mi id=a>x</mi><mn id=n>3</mn></mroot></math>\
         <math><msqrt id=s><mi id=b>x</mi></msqrt></math>",
    );
    let (q, a, n) = (boxes(&d, &r, "q"), boxes(&d, &r, "a"), boxes(&d, &r, "n"));
    let (s, b) = (boxes(&d, &r, "s"), boxes(&d, &r, "b"));
    assert!(n.h < a.h, "the index is smaller: {n:?} {a:?}");
    assert!(
        n.x < a.x - 3.0,
        "the index is left of the base: {n:?} {a:?}"
    );
    assert!(n.bottom() < a.y + a.h * 0.75, "and raised: {n:?} {a:?}");
    assert!(n.y >= q.y - 0.01, "inside the root's box: {q:?} {n:?}");
    assert!((q.right() - a.right()).abs() < 0.01);
    assert!(
        a.x - q.x > b.x - s.x,
        "room for the index before the radical: {} {}",
        a.x - q.x,
        b.x - s.x
    );
    let mut lines = 0;
    r.walk(&mut |fr| {
        if let FragKind::Svg(sc) = &fr.kind {
            lines += sc.items.len();
        }
    });
    assert!(lines >= 2, "a radical for each root: {lines}");
}

#[test]
fn mroot_without_an_index_is_an_mrow() {
    if !has_fonts() {
        return;
    }
    let (d, r) = math_page("<math><mroot id=q><mi id=a>x</mi></mroot></math>");
    let (q, a) = (boxes(&d, &r, "q"), boxes(&d, &r, "a"));
    assert!((q.w - a.w).abs() < 0.01, "{q:?} {a:?}");
}

#[test]
fn fences_stretch_to_the_height_of_their_row() {
    if !has_fonts() {
        return;
    }
    let (d, r) = math_page(
        "<math><mrow><mo id=l>(</mo><mfrac><mi id=n>a</mi><mi id=m>b</mi></mfrac><mo id=r>)</mo></mrow></math>\
         <math><mrow><mo id=l2>(</mo><mi>x</mi><mo id=r2>)</mo></mrow></math>\
         <math><mrow><mo id=l3 stretchy=false>(</mo><mfrac><mi>a</mi><mi>b</mi></mfrac><mo>)</mo></mrow></math>",
    );
    let (l, n, m) = (boxes(&d, &r, "l"), boxes(&d, &r, "n"), boxes(&d, &r, "m"));
    let (l2, l3) = (boxes(&d, &r, "l2"), boxes(&d, &r, "l3"));
    let (lo, hi) = (n.y, m.bottom());
    assert!(
        l.y <= lo + 0.5 && l.bottom() >= hi - 0.5,
        "covers the fraction: {l:?} {n:?} {m:?}"
    );
    assert!(l.h > l2.h + 3.0, "taller than a plain paren: {l:?} {l2:?}");
    assert!(
        (l3.h - l2.h).abs() < 0.01,
        "stretchy=false keeps the glyph: {l3:?}"
    );
    let rr = boxes(&d, &r, "r");
    assert!(
        (rr.y - l.y).abs() < 0.01 && (rr.h - l.h).abs() < 0.01,
        "both fences match"
    );
    let _ = boxes(&d, &r, "r2");
    let mut drawn = 0;
    r.walk(&mut |fr| {
        if let FragKind::Svg(sc) = &fr.kind {
            drawn += sc.items.len();
        }
    });
    assert!(
        drawn >= 3,
        "the stretched fences (and the rule) are drawn: {drawn}"
    );
}

#[test]
fn every_fence_kind_is_drawn_when_stretched() {
    if !has_fonts() {
        return;
    }
    for f in [
        "(", ")", "[", "]", "{", "}", "|", "\u{2016}", "\u{27e8}", "\u{27e9}", "\u{230a}",
        "\u{2309}",
    ] {
        let (d, r) = math_page(&format!(
            "<math><mrow><mo id=f>{f}</mo><mfrac><mi>a</mi><mi>b</mi></mfrac></mrow></math>"
        ));
        let b = boxes(&d, &r, "f");
        assert!(b.h > 20.0, "{f}: {b:?}");
        let mut polys = 0;
        r.walk(&mut |fr| {
            if let FragKind::Svg(sc) = &fr.kind {
                polys += sc.items.iter().map(|i| i.polys.len()).sum::<usize>();
            }
        });
        assert!(polys >= 2, "{f}: the fence and the rule are drawn: {polys}");
    }
}

#[test]
fn unknown_math_elements_lay_out_as_mrow() {
    if !has_fonts() {
        return;
    }
    let (d, r) = math_page("<math><mstyle id=s><mi id=a>a</mi><mi id=b>b</mi></mstyle></math>");
    let (s, a, b) = (boxes(&d, &r, "s"), boxes(&d, &r, "a"), boxes(&d, &r, "b"));
    assert!((s.w - (a.w + b.w)).abs() < 0.01);
    assert!((b.x - a.right()).abs() < 0.01);
}

#[test]
fn transforms_do_not_move_layout_but_move_boxes_and_hits() {
    let (d, r) = lay(
        "<body style='margin:0'><div id=a style='width:20px;height:10px;transform:rotate(90deg)'></div>\
         <div id=b style='width:50px;height:50px'></div>",
        800.0,
    );
    // layout is untouched
    let a = frag(&d, &r, "a");
    assert!(near(a.rect.x, 0.0) && near(a.rect.w, 20.0) && near(a.rect.h, 10.0));
    assert!(near(frag(&d, &r, "b").rect.y, 10.0));
    // the reported box is the transformed bounds: 10x20 about the centre (10, 5)
    let bx = boxes(&d, &r, "a");
    assert!(
        near(bx.x, 5.0) && near(bx.y, -5.0) && near(bx.w, 10.0) && near(bx.h, 20.0),
        "{bx:?}"
    );
    // a point in the rotated box but outside the layout box hits it, and the reverse
    let na = d.get_element_by_id("a");
    assert_eq!(r.hit_test(10.0, -4.0, 0.0), na);
    assert_ne!(r.hit_test(1.0, 5.0, 0.0), na);
}

#[test]
fn transformed_box_contains_fixed_and_absolute_descendants() {
    let (d, r) = lay(
        "<body style='margin:0'><div id=t style='margin:30px;width:200px;height:100px;transform:translate(10px,10px)'>\
         <div id=f style='position:fixed;left:5px;top:6px;width:10px;height:10px'></div>\
         <div id=ab style='position:absolute;left:7px;top:8px;width:10px;height:10px'></div></div>",
        800.0,
    );
    let f = frag(&d, &r, "f");
    assert!(!f.fixed, "a fixed box in a transformed box scrolls with it");
    assert!(near(f.rect.x, 35.0) && near(f.rect.y, 36.0), "{:?}", f.rect);
    let a = frag(&d, &r, "ab").rect;
    assert!(near(a.x, 37.0) && near(a.y, 38.0), "{a:?}");
}

#[test]
fn transformed_box_is_painted_as_a_positioned_layer() {
    let (d, r) = lay(
        "<body><div id=t style='transform:scale(1)'>x</div><p id=p>y</p>",
        800.0,
    );
    assert!(frag(&d, &r, "t").positioned);
    assert!(!frag(&d, &r, "p").positioned);
}

#[test]
fn degenerate_transform_cannot_be_hit() {
    let (d, r) = lay(
        "<body style='margin:0'><div id=a style='width:20px;height:10px;transform:scale(0)'></div>",
        800.0,
    );
    assert!(matches!(frag(&d, &r, "a").transform(), Xf::Degenerate));
    assert_ne!(r.hit_test(5.0, 5.0, 0.0), d.get_element_by_id("a"));
}

#[test]
fn transforms_count_toward_scrollable_overflow() {
    // a 100x100 box translated by (900, 1000) in an 800px viewport: the
    // layout box ends at y 100, the painted one at x 1000, y 1100
    let (_, r) = lay(
        "<!doctype html><body style='margin:0'><div style='width:100px;height:100px;transform:translate(900px,1000px)'></div>",
        800.0,
    );
    assert!(near(r.width, 1000.0), "{}", r.width);
    assert!(near(r.height, 1100.0), "{}", r.height);
    // scale(3) about the centre (50, 50) reaches x 200, y 200
    let (_, r) = lay(
        "<!doctype html><body style='margin:0'><div style='width:100px;height:100px;transform:scale(3)'></div>",
        800.0,
    );
    assert!(near(r.height, 200.0), "{}", r.height);
    // inside a clipping box the transformed child does not reach the page
    let (_, r) = lay(
        "<!doctype html><body style='margin:0'><div style='width:100px;height:100px;overflow:hidden'>\
         <div style='width:10px;height:10px;transform:translate(0,5000px)'></div></div>",
        800.0,
    );
    assert!(near(r.height, 100.0), "{}", r.height);
}

#[test]
fn scroll_containers_report_their_scrollable_overflow() {
    let (d, mut r) = lay(
        "<body style='margin:0'><div id=s style='position:relative;width:100px;height:50px;overflow:auto;border:5px solid'>\
         <div id=in style='width:300px;height:200px'></div>\
         <div id=ab style='position:absolute;left:0;top:250px;width:10px;height:20px'></div>\
         <div id=tf style='width:10px;height:10px;transform:translate(0,400px)'></div></div>\
         <div id=h style='width:100px;height:50px;overflow:hidden'><div style='height:80px'></div></div>",
        800.0,
    );
    let s = d.get_element_by_id("s").unwrap();
    let i = r.scroll_info(s).unwrap();
    // padding box (5, 5) 100x50; content reaches x 305 (the 300px block)
    // and y 615 (the translated box: 5 + 200 + 400 + 10)
    assert_eq!(i.user, (true, true));
    assert!(near(i.max.0, 200.0) && near(i.max.1, 560.0), "{:?}", i.max);
    assert!(near(i.padding_box.x, 5.0) && near(i.padding_box.h, 50.0));
    // hidden scrolls by script only; a plain block is no scroll container
    let hid = r.scroll_info(d.get_element_by_id("h").unwrap()).unwrap();
    assert_eq!(hid.user, (false, false));
    assert!(near(hid.max.1, 30.0));
    assert!(r.scroll_info(d.get_element_by_id("in").unwrap()).is_none());
    // offsets are clamped, written back, and move what the children show
    let mut offs = std::collections::HashMap::from([(s, (50.0, 9999.0))]);
    r.apply_scroll(&mut offs);
    assert_eq!(offs[&s], (50.0, 560.0));
    let mut offs = std::collections::HashMap::from([(s, (0.0, 240.0))]);
    r.apply_scroll(&mut offs);
    // the absolute child (document y 255..275) now shows at 15..35
    let ab = d.get_element_by_id("ab");
    assert_eq!(r.hit_test(8.0, 20.0, 0.0), ab);
    let bx = boxes(&d, &r, "ab");
    assert!(near(bx.y, 15.0), "{bx:?}");
    // the layout itself and the document size don't change
    assert!(near(frag(&d, &r, "ab").rect.y, 255.0));
    // a node that stopped being a scroll container loses its entry
    let n = d.get_element_by_id("in").unwrap();
    let mut offs = std::collections::HashMap::from([(n, (1.0, 1.0))]);
    r.apply_scroll(&mut offs);
    assert!(offs.is_empty());
}

#[test]
fn color_range_and_meter_have_chromium_sizes() {
    if !has_fonts() {
        return;
    }
    let (d, r) = lay(
        "<body style='margin:0;font:16px/20px sans-serif'><input id=c type=color value='#ff8000'>\
         <input id=r type=range><meter id=m value=.3></meter>",
        800.0,
    );
    let c = frag(&d, &r, "c");
    assert!(
        near(c.rect.w, 50.0) && near(c.rect.h, 27.0),
        "color {:?}",
        c.rect
    );
    let FragKind::Control(Control::Color(col)) = &c.kind else {
        panic!("{:?}", c.kind)
    };
    assert_eq!((col.r, col.g, col.b), (255, 128, 0));
    let rg = frag(&d, &r, "r");
    assert!(
        near(rg.rect.w, 129.0) && near(rg.rect.h, 16.0),
        "range {:?}",
        rg.rect
    );
    assert!(matches!(&rg.kind, FragKind::Control(Control::Range(f)) if near(*f, 0.5)));
    let m = frag(&d, &r, "m");
    assert!(
        near(m.rect.w, 80.0) && near(m.rect.h, 16.0),
        "meter {:?}",
        m.rect
    );
}

#[test]
fn range_value_and_meter_regions() {
    use crate::MeterZone::*;
    if !has_fonts() {
        return;
    }
    let (d, r) = lay(
        "<input id=a type=range min=10 max=20 value=15><input id=b type=range min=0 max=10 value=99>\
         <meter id=m1 min=0 max=10 low=3 high=7 optimum=9 value=8></meter>\
         <meter id=m2 min=0 max=10 low=3 high=7 optimum=9 value=5></meter>\
         <meter id=m3 min=0 max=10 low=3 high=7 optimum=9 value=1></meter>\
         <meter id=m4 min=0 max=10 low=3 high=7 optimum=5 value=9></meter>\
         <meter id=m5 min=0 max=10 low=3 high=7 optimum=1 value=9></meter>",
        800.0,
    );
    let rangev = |id| match frag(&d, &r, id).kind {
        FragKind::Control(Control::Range(f)) => f,
        ref k => panic!("{k:?}"),
    };
    assert!(near(rangev("a"), 0.5) && near(rangev("b"), 1.0));
    let zone = |id| match frag(&d, &r, id).kind {
        FragKind::Control(Control::Meter(_, z)) => z,
        ref k => panic!("{k:?}"),
    };
    assert_eq!(zone("m1"), Optimum);
    assert_eq!(zone("m2"), Suboptimal);
    assert_eq!(zone("m3"), EvenLessGood);
    assert_eq!(zone("m4"), Suboptimal);
    assert_eq!(zone("m5"), EvenLessGood);
}

#[test]
fn mtable_columns_are_the_widest_cell_and_cells_are_centred() {
    if !has_fonts() {
        return;
    }
    let (d, r) = math_page(
        "<math><mtable id=t><mtr><mtd id=a><mn>1</mn></mtd><mtd id=b><mn>22222</mn></mtd></mtr>\
         <mtr><mtd id=c><mn>333333</mn></mtd><mtd id=e><mn>4</mn></mtd></mtr></mtable></math>",
    );
    let (a, b, c, e, t) = (
        boxes(&d, &r, "a"),
        boxes(&d, &r, "b"),
        boxes(&d, &r, "c"),
        boxes(&d, &r, "e"),
        boxes(&d, &r, "t"),
    );
    // column 0 is as wide as `c`, column 1 as `b`
    assert!(
        (a.x + a.w / 2.0 - (c.x + c.w / 2.0)).abs() < 0.5,
        "col 0 centred"
    );
    assert!(
        (b.x + b.w / 2.0 - (e.x + e.w / 2.0)).abs() < 0.5,
        "col 1 centred"
    );
    assert!(near(t.w, c.w.max(a.w) + b.w.max(e.w)), "table {t:?}");
    assert!(c.y > a.y + a.h - 0.5, "second row below the first");
}

#[test]
fn munder_mover_centre_their_scripts() {
    if !has_fonts() {
        return;
    }
    let (d, r) = math_page(
        "<math display=block><munderover id=u><mo id=b>∑</mo><mi id=lo>i</mi><mi id=hi>n</mi></munderover>\
         <mover id=v accent=true><mi id=vb>xxxxxx</mi><mo id=va>^</mo></mover></math>",
    );
    let (b, lo, hi) = (boxes(&d, &r, "b"), boxes(&d, &r, "lo"), boxes(&d, &r, "hi"));
    let mid = b.x + b.w / 2.0;
    assert!((lo.x + lo.w / 2.0 - mid).abs() < 0.5 && (hi.x + hi.w / 2.0 - mid).abs() < 0.5);
    assert!(
        hi.bottom() <= b.y + 0.5 && lo.y >= b.bottom() - 0.5,
        "over/under"
    );
    let (vb, va) = (boxes(&d, &r, "vb"), boxes(&d, &r, "va"));
    assert!((va.x + va.w / 2.0 - (vb.x + vb.w / 2.0)).abs() < 0.5);
    assert!(va.bottom() <= vb.y + 0.5);
}

#[test]
fn movablelimits_become_scripts_outside_display_style() {
    if !has_fonts() {
        return;
    }
    let body = "<munderover><mo id=b>∑</mo><mi id=lo>i</mi><mi id=hi>n</mi></munderover>\
        <munder><mrow><mo id=l movablelimits=true>lim</mo></mrow><mi id=n>n</mi></munder>\
        <mover><mo id=o movablelimits=false>∑</mo><mi id=k>k</mi></mover>";
    let (d, r) = math_page(&format!("<math>{body}</math>"));
    let at = |id| boxes(&d, &r, id);
    assert!(at("lo").x >= at("b").right() - 0.5 && at("hi").x >= at("b").right() - 0.5);
    assert!(at("hi").y < at("lo").y);
    assert!(at("n").x >= at("l").right() - 0.5);
    assert!(
        at("k").bottom() <= at("o").y + 0.5,
        "movablelimits=false stays over"
    );
    let (d, r) = math_page(&format!("<math display=block>{body}</math>"));
    let at = |id| boxes(&d, &r, id);
    assert!(at("lo").y >= at("b").bottom() - 0.5 && at("n").y >= at("l").bottom() - 0.5);
}

#[test]
fn mtable_rowalign_and_columnalign() {
    if !has_fonts() {
        return;
    }
    let (d, r) = math_page(
        "<math><mtable columnalign='left right' rowalign=top>\
         <mtr><mtd id=a><mn>1</mn></mtd><mtd id=b><mn>2</mn></mtd>\
         <mtd><mfrac><mn>1</mn><mn>2</mn></mfrac></mtd></mtr>\
         <mtr rowalign=bottom><mtd id=c><mn>333333</mn></mtd><mtd id=e><mn>444444</mn></mtd>\
         <mtd id=f><mfrac><mn>1</mn><mn>2</mn></mfrac></mtd><mtd id=g columnalign=left><mn>5</mn></mtd>\
         </mtr></mtable></math>",
    );
    let at = |id| boxes(&d, &r, id);
    let (a, b, c, e) = (at("a"), at("b"), at("c"), at("e"));
    assert!(near(a.x, c.x), "left: {a:?} {c:?}");
    assert!(near(b.right(), e.right()), "right: {b:?} {e:?}");
    assert!(near(a.y, b.y), "top");
    assert!(
        near(c.bottom(), at("f").bottom()) && near(at("g").bottom(), c.bottom()),
        "bottom"
    );
}

#[test]
fn mtable_lines_and_frame_make_room() {
    if !has_fonts() {
        return;
    }
    let table = |attrs: &str| {
        let (d, r) = math_page(&format!(
            "<math><mtable id=t {attrs}><mtr><mtd id=a><mn>1</mn></mtd><mtd id=b><mn>2</mn></mtd></mtr>\
             <mtr><mtd id=c><mn>3</mn></mtd></mtr></mtable></math>"
        ));
        let at = |id| boxes(&d, &r, id);
        (at("t"), at("a"), at("b"), at("c"))
    };
    let (t0, a0, b0, c0) = table("");
    let (t, a, b, c) = table("frame=solid columnlines=solid rowlines=solid");
    assert!(b.x - a.right() > b0.x - a0.right() + 5.0, "column gap");
    assert!(c.y - a.bottom() > c0.y - a0.bottom() + 3.0, "row gap");
    assert!(a.x - t.x > a0.x - t0.x + 5.0, "frame inset");
    assert!(t.h > t0.h && t.w > t0.w);
    let (none, ..) = table("frame=none columnlines=none");
    assert!(near(none.w, t0.w) && near(none.h, t0.h));
}

#[test]
fn aspect_ratio_sizes_boxes_that_are_not_replaced() {
    // (the numbers are Chromium's)
    let (d, r) = lay(
        "<!doctype html><body style='margin:0'>\
         <div style='width:320px'><div id=wide style='aspect-ratio:16/9'><div id=in style='height:100%'></div></div></div>\
         <div id=tall style='height:50px;aspect-ratio:2/1'></div>\
         <div style='width:100px'><div id=grows style='aspect-ratio:2/1'><div style='height:80px'></div></div></div>\
         <div style='width:100px'><div id=clips style='aspect-ratio:2/1;overflow:hidden'><div style='height:80px'></div></div></div>\
         <div style='position:relative;width:300px;height:170px'><div id=abs style='position:absolute;top:50%;left:50%;height:min(50px,70%);aspect-ratio:1/1'></div></div>\
         <div style='position:relative;width:300px;height:100px'><div id=between style='position:absolute;top:0;bottom:0;left:0;aspect-ratio:2'></div></div>\
         <div style='display:flex;width:400px'><div id=item style='height:50px;aspect-ratio:2/1'></div></div>\
         <div style='display:grid;grid-template-columns:120px 120px;width:240px;height:200px'><div id=cell style='aspect-ratio:1/1'></div><div id=short style='height:40px;aspect-ratio:2'></div></div>\
         <div style='width:300px'><div id=border style='aspect-ratio:2;box-sizing:border-box;padding:10px;width:200px'></div></div>",
        800.0,
    );
    for (id, w, h) in [
        ("wide", 320.0, 180.0),
        ("in", 320.0, 180.0),
        ("tall", 100.0, 50.0),
        ("grows", 100.0, 80.0),
        ("clips", 100.0, 50.0),
        ("abs", 50.0, 50.0),
        ("between", 200.0, 100.0),
        ("item", 100.0, 50.0),
        ("cell", 120.0, 120.0),
        ("short", 80.0, 40.0),
        ("border", 200.0, 100.0),
    ] {
        let b = frag(&d, &r, id).rect;
        assert!(near(b.w, w) && near(b.h, h), "{id}: {}x{}", b.w, b.h);
    }
}

#[test]
fn content_taller_than_an_aspect_ratio_is_not_aligned_within_it() {
    let (d, r) = lay(
        "<!doctype html><body style='margin:0'>\
         <div style='display:grid;width:100px;max-width:50px;aspect-ratio:2;align-content:center'><div id=grid style='height:100px'></div></div>\
         <div style='display:flex;width:40px;aspect-ratio:2;align-items:center'><div id=row style='height:100px;width:10px'></div></div>\
         <div style='display:flex;flex-direction:column;width:40px;aspect-ratio:2;justify-content:center'><div id=column style='height:100px'></div></div>",
        800.0,
    );
    for (id, y) in [("grid", 0.0), ("row", 100.0), ("column", 200.0)] {
        let b = frag(&d, &r, id).rect;
        assert!(near(b.y, y), "{id}: {}", b.y);
    }
}

#[test]
fn the_viewport_takes_the_overflow_of_the_root_or_body() {
    // an app that is positioned over an empty body (YouTube)
    let page = "<!doctype html><style>body{margin:0;overflow:hidden}</style>\
        <body><div id=app style='position:absolute;top:0;left:0;width:100px;height:900px'></div>";
    let (d, r) = lay(page, 800.0);
    let body = frag(&d, &r, "app");
    assert_eq!(body.rect.h, 900.0);
    assert!(r.height >= 900.0, "{}", r.height);
    // once the root has its own, the body's is the body's
    let (_, r) = lay(
        &page.replace("<style>", "<style>html{overflow:scroll}"),
        800.0,
    );
    assert!(r.root.unwrap().children.iter().any(|c| c.clip));
}
