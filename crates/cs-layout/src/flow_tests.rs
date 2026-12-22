//! Sticky positioning, line clamping and multi-column layout. The numbers
//! are Chromium's.

use std::collections::HashMap;

use crate::tests::{boxes, frag, lay, near};
use crate::*;

/// Lay out `html` (no body margin, 20px lines) with each `(id, x, y)`
/// scrolled there.
fn scrolled(html: &str, offs: &[(&str, f32, f32)]) -> (Document, LayoutResult) {
    let (d, mut r) = lay(
        &format!(
            "<style>body{{margin:0;font:16px/20px 'DejaVu Sans'}}\
             .s{{height:100px;width:200px;overflow:auto;position:relative}}\
             .f{{height:300px}}.k{{position:sticky;height:20px}}</style>{html}"
        ),
        800.0,
    );
    let mut m: HashMap<_, _> = offs
        .iter()
        .map(|(i, x, y)| (d.get_element_by_id(i).unwrap(), (*x, *y)))
        .collect();
    r.apply_scroll(&mut m);
    (d, r)
}

#[track_caller]
fn at(d: &Document, r: &LayoutResult, id: &str, x: f32, y: f32) {
    let b = boxes(d, r, id);
    assert!(near(b.x, x) && near(b.y, y), "#{id}: {b:?}, not {x} {y}");
}

#[test]
fn sticky_holds_to_each_edge_of_its_scroll_container() {
    // the insets count from inside the container's padding
    let (d, r) = scrolled(
        "<div class=s id=s style='padding:10px'><div class=k id=k style='top:5px'></div><div class=f></div></div>",
        &[("s", 0.0, 50.0)],
    );
    at(&d, &r, "k", 10.0, 15.0);
    let (d, r) = scrolled(
        "<div class=s id=s><div class=f></div><div class=k id=k style='bottom:5px'></div></div>",
        &[("s", 0.0, 40.0)],
    );
    at(&d, &r, "k", 0.0, 75.0);
    // a percentage is of the container's height
    let (d, r) = scrolled(
        "<div class=s id=s><div class=k id=k style='top:10%'></div><div class=f></div></div>",
        &[("s", 0.0, 50.0)],
    );
    at(&d, &r, "k", 0.0, 10.0);
    let (d, r) = scrolled(
        "<div class=s id=s><div style='width:600px'><div class=k id=l style='left:5px;width:30px'></div>\
         <div class=k id=r style='right:5px;width:30px;margin-left:500px'></div></div></div>",
        &[("s", 120.0, 0.0)],
    );
    at(&d, &r, "l", 5.0, 0.0);
    // its margin keeps it from moving further left
    at(&d, &r, "r", 380.0, 20.0);
    // start wins over end
    let (d, r) = scrolled(
        "<div class=s id=s><div style='height:20px'></div>\
         <div class=k id=k style='top:10px;bottom:10px;height:90px'></div><div class=f></div></div>",
        &[("s", 0.0, 30.0)],
    );
    at(&d, &r, "k", 0.0, 10.0);
}

#[test]
fn sticky_stays_in_its_containing_block() {
    let (d, r) = scrolled(
        "<div class=s id=s><div style='height:150px;padding:7px 0'>\
         <div class=k id=k style='top:5px;margin:3px 0 9px'></div></div><div class=f></div></div>",
        &[("s", 0.0, 130.0)],
    );
    at(&d, &r, "k", 0.0, -2.0);
    // a grid item's is the grid, not its area
    let (d, r) = scrolled(
        "<div class=s id=s><div style='display:grid;grid-template-rows:80px 200px'>\
         <div class=k id=k style='top:0;align-self:start'></div><div></div></div></div>",
        &[("s", 0.0, 70.0)],
    );
    at(&d, &r, "k", 0.0, 0.0);
    // a header cell's or group's is the table
    for (group, cell) in [
        ("id=k style='position:sticky;top:0'", "id=c"),
        ("", "id=c style='position:sticky;top:0'"),
    ] {
        let (d, r) = scrolled(
            &format!(
                "<div class=s id=s><table style='border-spacing:0'><thead {group}><tr><th {cell}>a</thead>\
                 <tbody>{}</table><div class=f></div></div>",
                "<tr><td>r".repeat(10)
            ),
            &[("s", 0.0, 60.0)],
        );
        at(&d, &r, "c", 0.0, 0.0);
        assert_eq!(r.hit_test(3.0, 3.0, 0.0), d.get_element_by_id("c"));
    }
}

#[test]
fn sticky_boxes_nest_and_carry_their_content() {
    let (d, r) = scrolled(
        "<div class=s id=s><div style='height:250px'><div class=k id=a style='top:0;height:60px'>\
         <div class=k id=b style='top:10px'><div id=p style='position:absolute;left:4px;top:2px'>x</div></div>\
         </div></div><div class=f></div></div>",
        &[("s", 0.0, 100.0)],
    );
    at(&d, &r, "a", 0.0, 0.0);
    at(&d, &r, "b", 0.0, 10.0);
    at(&d, &r, "p", 4.0, 12.0);
    // `overflow: hidden` is a scroll container, `clip` is not
    for (o, y) in [("hidden", -50.0), ("clip", 0.0)] {
        let (d, r) = scrolled(
            &format!(
                "<div class=s id=s><div style='overflow:{o}'><div class=k id=k style='top:0'></div>\
                 <div class=f></div></div></div>"
            ),
            &[("s", 0.0, 50.0)],
        );
        at(&d, &r, "k", 0.0, y);
    }
}

#[test]
fn sticky_follows_the_page_and_leaves_its_size_alone() {
    let (d, mut r) = scrolled(
        "<div style='height:50px'></div><div class=k id=t style='top:0'></div>\
         <div style='height:2000px'></div><div class=k id=b style='bottom:0'></div>",
        &[],
    );
    assert!(near(r.height, 2090.0));
    at(&d, &r, "t", 0.0, 50.0);
    at(&d, &r, "b", 0.0, 580.0);
    r.set_page_scroll(0.0, 1000.3);
    at(&d, &r, "t", 0.0, 1000.3);
    at(&d, &r, "b", 0.0, 1580.3);
    r.set_page_scroll(0.0, 1490.0);
    at(&d, &r, "b", 0.0, 2070.0);
    r.set_page_scroll(0.0, 0.0);
    assert_eq!(boxes(&d, &r, "t").y, 50.0);
    // nor does a bottom one change how far its container scrolls
    let (d, r) = scrolled(
        "<div class=s id=s><div class=f></div><div class=k style='bottom:0'></div></div>",
        &[],
    );
    let s = d.get_element_by_id("s").unwrap();
    assert!(near(r.scroll_info(s).unwrap().max.1, 220.0));
}

/// The text shown inside `#id`, line by line.
fn shown(d: &Document, r: &LayoutResult, id: &str) -> Vec<String> {
    let mut lines: Vec<(f32, String)> = Vec::new();
    frag(d, r, id).walk(&mut |f| {
        if let FragKind::Text { text, baseline, .. } = &f.kind {
            match lines.iter_mut().find(|l| l.0 == *baseline) {
                Some((_, l)) => l.push_str(text),
                _ => lines.push((*baseline, text.clone())),
            }
        }
    });
    lines.into_iter().map(|l| l.1).collect()
}

const CLAMP: &str = "<style>.c{display:-webkit-box;-webkit-box-orient:vertical;\
    -webkit-line-clamp:2;overflow:hidden;width:200px}p{margin:10px 0}</style>";

#[test]
fn line_clamp_ends_the_last_line_with_an_ellipsis() {
    let (d, r) = scrolled(
        &format!(
            "{CLAMP}<div class=c id=a>The quick brown fox jumps over the lazy dog and runs away</div>\
             <div class=c id=b>The quick brown fox jumps over the</div>\
             <div class=c id=c><p>one<p id=q>two words that need another line<p id=z>three</div>"
        ),
        &[],
    );
    let a = shown(&d, &r, "a");
    assert_eq!(a[..2], ["The quick brown fox", "jumps over the lazy do…"]);
    at(&d, &r, "b", 0.0, 40.0);
    assert_eq!(shown(&d, &r, "b")[1], "jumps over the");
    // lines are counted across blocks, and margins after the last one go
    assert!(near(frag(&d, &r, "c").rect.h, 60.0));
    assert_eq!(frag(&d, &r, "q").rect.h, 20.0);
    at(&d, &r, "z", 0.0, 150.0);
}

#[test]
fn text_overflow_hides_what_the_ellipsis_replaces() {
    let (d, r) = scrolled(
        "<style>.e{overflow:hidden;text-overflow:ellipsis;white-space:nowrap;width:200px}</style>\
         <div class=e id=a>The quick brown fox jumps over</div>\
         <div class=e id=b>It fits</div>\
         <div class=e id=c>The <b>quick <i id=i>brown fox jumps</i></b> over <a id=l href=x>it</a></div>\
         <div class=e id=d style='width:5px'>Wide</div>\
         <div class=e id=e style='overflow:visible'>The quick brown fox jumps over</div>",
        &[],
    );
    assert_eq!(shown(&d, &r, "a"), ["The quick brown fox ju…"]);
    assert_eq!(shown(&d, &r, "b"), ["It fits"]);
    assert_eq!(shown(&d, &r, "c"), ["The quick brown fox…"]);
    // hidden content keeps its box but cannot be clicked
    let l = boxes(&d, &r, "l");
    assert!(l.x > 200.0 && l.w > 5.0);
    // the first character always shows
    assert_eq!(shown(&d, &r, "d"), ["W…"]);
    assert_eq!(shown(&d, &r, "e"), ["The quick brown fox jumps over"]);
}
