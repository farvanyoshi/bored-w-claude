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

/// The rects (x, y, w, h) of the pieces of the element with this id.
fn pieces(d: &Document, r: &LayoutResult, id: &str) -> Vec<[f32; 4]> {
    let n = d.get_element_by_id(id).unwrap();
    let mut out = Vec::new();
    r.walk(&mut |f| {
        if f.node == Some(n) && matches!(f.kind, FragKind::Box) {
            out.push([f.rect.x, f.rect.y, f.rect.w, f.rect.h].map(f32::round));
        }
    });
    out
}

const COLS: &str = "<style>.m{columns:3;column-gap:20px;width:600px;line-height:20px}\
                    p{margin:0 0 10px}.b{height:30px}</style>";

#[test]
fn columns_balance_and_break_between_lines() {
    let (d, r) = scrolled(
        &format!(
            "{COLS}<div class=m id=a><p id=p>1<br>2<br>3<br>4<br>5<br>6<br>7</div>\
             <div class=m id=b><div class=b></div><div class=b id=b2></div>\
             <div class=b id=b3></div><div class=b></div></div>\
             <div class=m id=c style='column-fill:auto;height:50px'><p id=q>1<br>2<br>3</div>\
             <div class=m id=e style='height:20px'><p id=o>1<br>2<br>3<br>4<br>5</div>"
        ),
        &[],
    );
    assert_eq!(
        pieces(&d, &r, "p"),
        [
            [0.0, 0.0, 187.0, 60.0],
            [207.0, 0.0, 187.0, 60.0],
            [413.0, 0.0, 187.0, 40.0]
        ]
    );
    let y = frag(&d, &r, "a").rect.h;
    assert_eq!(
        pieces(&d, &r, "b2"),
        [[0.0, y + 30.0, 187.0, 10.0], [207.0, y, 187.0, 20.0]]
    );
    assert_eq!(
        pieces(&d, &r, "b3"),
        [[207.0, y + 20.0, 187.0, 20.0], [413.0, y, 187.0, 10.0]]
    );
    let y = y + frag(&d, &r, "b").rect.h;
    // three lines: two stay, one moves
    let q = pieces(&d, &r, "q");
    assert_eq!((q[0][3], q[1][3]), (50.0, 20.0));
    assert_eq!(q[1][1], y);
    // what does not fit makes more columns to the right
    let o = pieces(&d, &r, "o");
    assert_eq!((o.len(), o[4][0]), (5, 827.0));
}

#[test]
fn breaks_spanners_and_whole_boxes_in_columns() {
    let (d, r) = scrolled(
        &format!(
            "{COLS}<div class=m id=a><p id=a1>1<p id=a2 style='break-before:column'>2</div>\
             <div class=m id=b><section><p id=b1>1<h3 id=h style='column-span:all;height:40px;\
             margin:5px 0'>x</h3><p id=b2>2<p id=b3>3</section></div>\
             <div class=m id=c><div id=c1 style='overflow:hidden;height:90px'></div>\
             <p id=c2>1<p>2</div>\
             <div class=m id=e><div style='break-inside:avoid'><p>1<p>2</div>\
             <div id=e2 style='break-inside:avoid'><p>1<p>2</div></div>"
        ),
        &[],
    );
    at(&d, &r, "a1", 0.0, 0.0);
    at(&d, &r, "a2", 206.67, 0.0);
    let y = frag(&d, &r, "a").rect.h;
    at(&d, &r, "b1", 0.0, y);
    assert_eq!(pieces(&d, &r, "h"), [[0.0, y + 25.0, 600.0, 40.0]]);
    at(&d, &r, "b2", 0.0, y + 70.0);
    at(&d, &r, "b3", 206.67, y + 70.0);
    let y = y + frag(&d, &r, "b").rect.h;
    assert_eq!(pieces(&d, &r, "c1"), [[0.0, y, 187.0, 90.0]]);
    at(&d, &r, "c2", 206.67, y);
    let y = y + frag(&d, &r, "c").rect.h;
    at(&d, &r, "e2", 206.67, y);
}

#[test]
fn a_split_box_keeps_its_border_open() {
    let (d, r) = scrolled(
        &format!(
            "{COLS}<div class=m><div id=a style='border:3px solid;padding:4px'>\
             1<br>2<br>3<br>4<br>5<br>6</div></div>\
             <div style='float:left;columns:2;column-gap:10px' id=f><i>wide</i></div>"
        ),
        &[],
    );
    let a = pieces(&d, &r, "a");
    assert_eq!(a.len(), 3);
    let f = frag(&d, &r, "a");
    assert_eq!((f.border[0], f.border[2]), (3.0, 0.0));
    assert_eq!((f.padding[0], f.padding[2]), (4.0, 0.0));
    // a float is as wide as its columns
    let w = boxes(&d, &r, "f").w;
    assert!(w > 60.0 && w < 200.0, "{w}");
}

#[test]
fn columns_stay_bounded() {
    let many = |s: &str, n: usize| s.repeat(n);
    let started = std::time::Instant::now();
    for body in [
        // one tall box, and many tall ones side by side
        "<div style='height:1e9px'></div>".to_string(),
        many(
            "<div style='float:left;width:0;height:100000px'></div>",
            3000,
        ),
        many("<h3 style='column-span:all'>x</h3><p>y", 3000),
        many("<p style='break-before:column'>x", 5000),
        many("<div style='margin-bottom:-9px'>x</div>", 5000),
    ] {
        for css in ["height:40px", "column-fill:auto", "columns:1000 1px"] {
            scrolled(&format!("{COLS}<div class=m style='{css}'>{body}"), &[]);
        }
    }
    let deep = many("<div style='columns:2;padding:1px'>", 400) + "x";
    scrolled(&deep, &[]);
    let deep = many("<div style='padding:1px'>", 505) + "x";
    scrolled(&format!("<div style='columns:2'>{deep}"), &[]);
    assert!(started.elapsed().as_secs() < 60);
}

#[test]
fn sizing_keywords_for_widths() {
    let (d, r) = scrolled(
        "<style>i{display:inline-block;width:30px;height:10px}body{margin:0;width:200px}</style>\
         <div id=a style='width:max-content'><i></i><i></i></div>\
         <div id=b style='width:min-content'><i></i><i></i></div>\
         <div id=c style='width:fit-content;margin:auto'><i></i><i></i></div>\
         <div id=e style='max-width:max-content'><i></i><i></i></div>\
         <div id=f style='width:0;min-width:min-content'><i></i><i></i></div>\
         <div style='display:flex'><div id=g style='flex:1;max-width:max-content'><i></i></div>\
         <div id=h style='width:stretch;flex:none'><i></i></div></div>\
         <div style='display:grid'><div id=j style='width:fit-content'><i></i></div></div>",
        &[],
    );
    for (id, x, w) in [
        ("a", 0.0, 60.0),
        ("b", 0.0, 30.0),
        ("c", 70.0, 60.0),
        ("e", 0.0, 60.0),
        ("f", 0.0, 30.0),
        ("g", 0.0, 30.0),
        ("h", 30.0, 200.0),
        ("j", 0.0, 30.0),
    ] {
        let b = pieces(&d, &r, id)[0];
        assert_eq!((b[0], b[2]), (x, w), "#{id}");
    }
}

#[test]
fn inside_markers_and_details() {
    let (d, r) = scrolled(
        "<style>ul{list-style-position:inside;padding:0;margin:0}</style>\
         <ul><li><i id=a>x</i><li id=b><p id=p style='margin:0'>y</ul>\
         <details id=c>hidden<summary id=s><i id=t>z</i></summary>hidden</details>",
        &[],
    );
    // 16px text: a gap of 1em after a 5px bullet
    at(&d, &r, "a", 22.0, boxes(&d, &r, "a").y);
    // the marker has a line of its own above a block
    let (b, p) = (boxes(&d, &r, "b"), boxes(&d, &r, "p"));
    assert!(p.y > b.y + 10.0);
    assert!(near(boxes(&d, &r, "t").x, 16.96));
    assert_eq!(boxes(&d, &r, "c").h, boxes(&d, &r, "s").h);
}

#[test]
fn old_pages_are_laid_out_in_quirks_mode() {
    let page = "<style>body{margin:8px;font:16px/20px 'DejaVu Sans'}img{width:20px;height:10px}</style>\
                <center><table id=t width=100><tr><td id=c>x</table><div id=d style='width:50'>x</div></center>\
                <div id=l><img></div><div id=b><br></div><div id=p style='height:25%'></div>";
    let (d, r) = lay(page, 800.0);
    // the table is centred, but not what is in it
    assert!(near(boxes(&d, &r, "t").x, 350.0));
    let x = frag(&d, &r, "c").children[0].rect.x;
    assert!(near(x, boxes(&d, &r, "c").x + 1.0), "{x}");
    assert!(near(boxes(&d, &r, "d").w, 50.0));
    // a line is as high as the picture in it, unless it is empty
    assert!(near(boxes(&d, &r, "l").h, 10.0));
    assert!(near(boxes(&d, &r, "b").h, 20.0));
    assert!(boxes(&d, &r, "p").h > 100.0);

    let (d, r) = lay(&format!("<!doctype html>{page}"), 800.0);
    assert!(near(boxes(&d, &r, "t").x, 350.0));
    let x = frag(&d, &r, "c").children[0].rect.x;
    assert!(x > boxes(&d, &r, "c").x + 20.0, "{x}");
    assert!(near(boxes(&d, &r, "l").h, 20.0));
    assert!(near(boxes(&d, &r, "p").h, 0.0));
}

#[test]
fn pictures_follow_the_height_of_their_container() {
    let logo = "viewBox='0 0 40 10' style='display:block;height:100%'";
    let (d, r) = lay(
        &format!(
            "<!doctype html><style>body{{margin:0}}div{{height:20px}}</style>\
             <div style='display:grid;place-items:center'><svg id=a {logo}></svg></div>\
             <div style='display:flex'><a id=b><svg {logo}></svg></a></div>\
             <div style='float:left' id=c><svg {logo}></svg></div>"
        ),
        800.0,
    );
    let a = boxes(&d, &r, "a");
    assert!(
        near(a.x, 360.0) && near(a.w, 80.0) && near(a.h, 20.0),
        "{a:?}"
    );
    assert!(near(boxes(&d, &r, "b").w, 80.0));
    assert!(near(boxes(&d, &r, "c").w, 80.0));
}

#[test]
fn flex_basis_counts_for_the_width_of_the_container() {
    let (d, r) = lay(
        "<!doctype html><div style='display:flex'><div id=a style='display:flex;flex:none'>\
         <i style='flex:0 0 30px;margin:0 5px'></i><i style='flex:0 0 99px;max-width:20px'></i>\
         <i style='flex:0 1 30px'></i></div></div>",
        800.0,
    );
    assert!(near(boxes(&d, &r, "a").w, 60.0));
}

#[test]
fn a_grid_row_is_as_high_as_a_picture_sized_by_it() {
    let page = |rows: &str| {
        let canvas = "<canvas id=a width=100 height=100 style='height:100%'></canvas>";
        format!("<!doctype html><div style='display:grid;grid-template-rows:{rows}'>{canvas}</div>")
    };
    let (d, r) = lay(&page("min-content"), 800.0);
    assert!(near(boxes(&d, &r, "a").h, 100.0));
}
