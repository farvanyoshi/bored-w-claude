//! Flexbox tests. Expected numbers are worked out from CSS Flexbox 1 and CSS
//! Box Alignment 3 by hand, for boxes of set sizes.

use crate::tests::{frag, lay};

/// The rects (x, y, w, h) of `ids` in a container 100px wide.
fn flex(css: &str, items: &str, ids: &[&str]) -> Vec<[f32; 4]> {
    let page = format!(
        "<body style='margin:0'><div style='display:flex;width:100px;{css}'>{items}</div></body>"
    );
    let (d, r) = lay(&page, 800.0);
    let rect = |id: &&str| {
        let f = frag(&d, &r, id).rect;
        [f.x, f.y, f.w, f.h].map(|v| (v * 100.0).round() / 100.0)
    };
    ids.iter().map(rect).collect()
}

const BOX: &str = "<div id=a style='width:10px;height:10px'></div>";
const TWO: &str = "<div id=a style='width:60px;height:10px'></div>\
                   <div id=b style='width:60px;height:20px'></div>";

#[test]
fn min_height_is_room_to_align_in() {
    let a = |css: &str| flex(css, BOX, &["a"])[0];
    assert_eq!(a("min-height:100px;align-items:center")[1], 45.0);
    let column = "min-height:100px;flex-direction:column;";
    assert_eq!(a(&format!("{column}justify-content:center"))[1], 45.0);
    assert_eq!(a(&format!("{column}justify-content:flex-end"))[1], 90.0);
    let r = flex(
        "min-height:100px",
        "<div id=a style='width:10px'></div>",
        &["a"],
    );
    assert_eq!(r[0], [0.0, 0.0, 10.0, 100.0]);
    // a footer at the bottom of a short page
    let r = flex(
        column,
        "<div id=a style='flex:1'></div><div id=b style='height:10px'></div>",
        &["a", "b"],
    );
    assert_eq!(r, [[0.0, 0.0, 100.0, 90.0], [0.0, 90.0, 100.0, 10.0]]);
}

#[test]
fn max_height_shrinks_a_column() {
    let r = flex(
        "max-height:50px;flex-direction:column",
        "<div id=a style='height:100px;min-height:0'></div>",
        &["a"],
    );
    assert_eq!(r[0][3], 50.0);
}

#[test]
fn wrap_reverse_stacks_the_lines_upwards() {
    let r = flex("flex-wrap:wrap-reverse", TWO, &["a", "b"]);
    assert_eq!((r[0][1], r[1][1]), (20.0, 0.0));
    // `flex-start` is at the bottom of a line, `start` at its top
    let two = |al: &str| {
        let css = format!("flex-wrap:wrap-reverse;height:50px;align-items:{al}");
        flex(&css, BOX, &["a"])[0][1]
    };
    assert_eq!((two("flex-start"), two("start")), (40.0, 0.0));
    assert_eq!((two("flex-end"), two("end")), (0.0, 40.0));
}

#[test]
fn one_wrapping_line_is_aligned_too() {
    let y = |css: &str| flex(&format!("height:100px;{css}"), BOX, &["a"])[0][1];
    assert_eq!(y("flex-wrap:wrap;align-content:center"), 45.0);
    assert_eq!(y("flex-wrap:nowrap;align-content:center"), 0.0);
}

#[test]
fn start_and_end_follow_the_text_not_the_direction() {
    let x = |j: &str| {
        let css = format!("flex-direction:row-reverse;justify-content:{j}");
        flex(&css, BOX, &["a"])[0][0]
    };
    assert_eq!((x("flex-start"), x("start"), x("left")), (90.0, 0.0, 0.0));
    assert_eq!((x("flex-end"), x("end"), x("right")), (0.0, 90.0, 90.0));
}

#[test]
fn safe_alignment_starts_what_does_not_fit_at_the_start() {
    let wide = "<div id=a style='flex:none;width:200px;height:10px'></div>";
    let x = |j: &str, item: &str| flex(&format!("justify-content:{j}"), item, &["a"])[0][0];
    assert_eq!((x("center", wide), x("safe center", wide)), (-50.0, 0.0));
    assert_eq!((x("center", BOX), x("safe center", BOX)), (45.0, 45.0));
}

#[test]
fn a_reversed_scroller_starts_where_it_can_scroll_to() {
    let y = |o: &str| {
        let css = format!("flex-direction:column-reverse;height:50px;overflow:{o}");
        let item = "<div id=a style='flex:none;height:80px'></div>";
        flex(&css, item, &["a"])[0][1]
    };
    assert_eq!((y("hidden"), y("auto")), (-30.0, 0.0));
}

#[test]
fn absolute_children_are_aligned_like_the_only_item() {
    let abs = "<div style='height:10px'></div>\
               <div id=a style='position:absolute;width:10px;height:10px'></div>";
    let css = "position:relative;height:100px;justify-content:center;align-items:flex-end";
    assert_eq!(flex(css, abs, &["a"])[0], [45.0, 90.0, 10.0, 10.0]);
    let column = format!("{css};flex-direction:column");
    assert_eq!(flex(&column, abs, &["a"])[0], [90.0, 45.0, 10.0, 10.0]);
    let grid = "display:grid;position:relative;height:100px;place-items:center";
    assert_eq!(flex(grid, abs, &["a"])[0], [45.0, 45.0, 10.0, 10.0]);
}

#[test]
fn controls_fill_a_column_and_take_their_flexed_height() {
    let r = flex(
        "flex-direction:column;height:100px",
        "<textarea id=a style='flex:1;margin:0'></textarea>\
         <input id=b type=checkbox style='margin:0'>",
        &["a", "b"],
    );
    assert_eq!(r[0], [0.0, 0.0, 100.0, 87.0]);
    assert_eq!(r[1], [0.0, 87.0, 13.0, 13.0]);
}

#[test]
fn an_item_shrinks_to_its_content_not_to_its_height() {
    let r = flex(
        "flex-direction:column;height:10px",
        "<div id=a style='height:200px'><div style='height:60px'></div></div>",
        &["a"],
    );
    assert_eq!(r[0][3], 60.0);
}

#[test]
fn grid_rows_share_the_minimum_height() {
    let grid = |css: &str| {
        let items = "<div id=a></div><div id=b style='height:10px'></div>";
        flex(
            &format!("display:grid;min-height:100px;{css}"),
            items,
            &["a", "b"],
        )
    };
    let r = grid("grid-template-rows:1fr auto");
    assert_eq!((r[0][3], r[1][1]), (90.0, 90.0));
    let r = grid("grid-template-rows:20px 10px;align-content:center");
    assert_eq!((r[0][1], r[1][1]), (35.0, 55.0));
}

/// A box with a line per height, each with its baseline that far below its
/// top in a container with `line-height: 0`.
fn lines(id: &str, css: &str, lines: &[u32]) -> String {
    let line = |h: &u32| format!("<i style='display:inline-block;width:10px;height:{h}px'></i>");
    let lines: Vec<String> = lines.iter().map(line).collect();
    format!("<div id={id} style='{css}'>{}</div>", lines.join("<br>"))
}

// (the numbers are also what Chromium gives)
#[test]
fn last_baselines_and_those_of_what_is_inside() {
    let top = |css: &str, other: &str| {
        let items = lines("a", "", &[5]) + other;
        flex(&format!("line-height:0;{css}"), &items, &["a"])[0][1]
    };
    let two = lines("b", "padding-bottom:4px", &[10, 30]);
    assert_eq!(top("align-items:baseline", &two), 5.0);
    assert_eq!(top("align-items:last baseline", &two), 35.0);
    // the first item from the left, though it comes last
    let (x, y) = (lines("x", "", &[10]), lines("y", "", &[30]));
    let reversed = format!("<div style='display:flex;flex-direction:row-reverse'>{x}{y}</div>");
    assert_eq!(top("align-items:baseline", &reversed), 25.0);
    // what a scroller hides doesn't count
    let tall = lines("x", "", &[50]);
    let scroller = format!("<div style='overflow:hidden;height:20px'>{tall}</div>");
    assert_eq!(top("align-items:baseline", &scroller), 15.0);
}

#[test]
fn baseline_source_picks_the_first_line() {
    let top = |css: &str| {
        let line = lines("a", "display:inline-block", &[5]);
        let b = lines("b", &format!("display:inline-block;{css}"), &[20, 30]);
        flex("display:block;line-height:0", &(line + &b), &["a"])[0][1]
    };
    assert_eq!(top(""), 45.0);
    assert_eq!(top("baseline-source:first"), 15.0);
    // a flexbox or a grid that comes last gives its first
    for display in ["flex", "grid"] {
        let inner = format!(
            "<div style='display:{display}'>{}</div>",
            lines("x", "", &[20, 30])
        );
        let b = format!("<div style='display:inline-block'>{inner}</div>");
        let line = lines("a", "display:inline-block", &[5]) + &b;
        let r = flex("display:block;line-height:0", &line, &["a"]);
        assert_eq!(r[0][1], 15.0, "{display}");
    }
}
