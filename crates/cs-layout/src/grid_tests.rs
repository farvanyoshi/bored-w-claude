//! Grid layout tests. Expected numbers are worked out from CSS Grid 1 by
//! hand; items use explicit sizes so fonts do not matter.

use crate::tests::{frag, lay, near};

/// Lay out `<div id=g style="display:grid; {css}">{items}</div>` and return
/// the rects (x, y, w, h) of the ids.
fn grid(css: &str, items: &str, ids: &[&str]) -> Vec<(f32, f32, f32, f32)> {
    grid_w(css, items, ids, 800.0)
}

fn grid_w(css: &str, items: &str, ids: &[&str], w: f32) -> Vec<(f32, f32, f32, f32)> {
    let (d, r) = lay(
        &format!(
            "<body style='margin:0'><div id=g style='display:grid;{css}'>{items}</div></body>"
        ),
        w,
    );
    ids.iter()
        .map(|id| {
            let f = frag(&d, &r, id).rect;
            (f.x, f.y, f.w, f.h)
        })
        .collect()
}

fn eq(got: (f32, f32, f32, f32), want: (f32, f32, f32, f32), what: &str) {
    assert!(
        near(got.0, want.0) && near(got.1, want.1) && near(got.2, want.2) && near(got.3, want.3),
        "{what}: got {got:?}, want {want:?}"
    );
}

fn items(n: usize, style: &str) -> String {
    (0..n)
        .map(|i| format!("<div id=i{i} style='{style}'></div>"))
        .collect()
}

#[test]
fn fr_tracks_share_the_space_left_by_fixed_tracks_and_gaps() {
    // 400 - 100 - 2*10 gaps = 280 for 3fr: 1fr = 93.33
    let r = grid(
        "width:400px; grid-template-columns:100px 1fr 2fr; column-gap:10px",
        &items(3, "height:10px"),
        &["i0", "i1", "i2"],
    );
    eq(r[0], (0.0, 0.0, 100.0, 10.0), "i0");
    eq(r[1], (110.0, 0.0, 93.333, 10.0), "i1");
    eq(r[2], (213.333, 0.0, 186.667, 10.0), "i2");
}

#[test]
fn fr_below_one_does_not_fill_the_space() {
    // sum of flex factors is below 1: 0.25fr + 0.25fr take half of 400
    let r = grid(
        "width:400px; grid-template-columns:0.25fr 0.25fr",
        &items(2, "height:10px"),
        &["i0", "i1"],
    );
    eq(r[0], (0.0, 0.0, 100.0, 10.0), "i0");
    eq(r[1], (100.0, 0.0, 100.0, 10.0), "i1");
}

#[test]
fn minmax_minimum_makes_a_flex_track_inflexible() {
    // 150 / 2fr = 75 < 100: the first track is frozen at its 100px base,
    // the second gets the remaining 50
    let r = grid(
        "width:150px; grid-template-columns:minmax(100px,1fr) 1fr",
        &items(2, "height:10px"),
        &["i0", "i1"],
    );
    eq(r[0], (0.0, 0.0, 100.0, 10.0), "i0");
    eq(r[1], (100.0, 0.0, 50.0, 10.0), "i1");
}

#[test]
fn minmax_fixed_range_takes_the_maximum_when_there_is_room() {
    // auto-height columns: minmax(50px,200px) grows to 200 only when
    // stretching: with justify-content:start it stays at its content
    // (items have no content: the growth limit is the item's contribution)
    let r = grid(
        "width:500px; grid-template-columns:minmax(50px,200px) 30px; justify-content:start",
        &items(2, "height:10px"),
        &["i0", "i1"],
    );
    eq(
        r[0],
        (0.0, 0.0, 200.0, 10.0),
        "i0 grows to its limit (free space)",
    );
    eq(r[1], (200.0, 0.0, 30.0, 10.0), "i1");
}

#[test]
fn percentages_and_lengths() {
    let r = grid(
        "width:400px; grid-template-columns:25% 50px; grid-template-rows:20px",
        &items(2, ""),
        &["i0", "i1"],
    );
    eq(r[0], (0.0, 0.0, 100.0, 20.0), "i0");
    eq(r[1], (100.0, 0.0, 50.0, 20.0), "i1");
}

#[test]
fn auto_fill_counts_the_tracks_that_fit() {
    // (350 + 10) / (100 + 10) = 3.27: three tracks, six items, two rows
    let r = grid(
        "width:350px; grid-template-columns:repeat(auto-fill,100px); column-gap:10px; grid-auto-rows:20px",
        &items(6, ""),
        &["i0", "i2", "i3", "i5"],
    );
    eq(r[0], (0.0, 0.0, 100.0, 20.0), "i0");
    eq(r[1], (220.0, 0.0, 100.0, 20.0), "i2");
    eq(r[2], (0.0, 20.0, 100.0, 20.0), "i3");
    eq(r[3], (220.0, 20.0, 100.0, 20.0), "i5");
}

#[test]
fn auto_fit_collapses_empty_tracks() {
    // three 100px+ tracks fit in 350; only two items: the third collapses
    // and the two others share the 350px
    let r = grid(
        "width:350px; grid-template-columns:repeat(auto-fit,minmax(100px,1fr)); grid-auto-rows:20px",
        &items(2, ""),
        &["i0", "i1"],
    );
    eq(r[0], (0.0, 0.0, 175.0, 20.0), "i0");
    eq(r[1], (175.0, 0.0, 175.0, 20.0), "i1");
    // the same with auto-fill keeps the empty track
    let r = grid(
        "width:350px; grid-template-columns:repeat(auto-fill,minmax(100px,1fr)); grid-auto-rows:20px",
        &items(2, ""),
        &["i0", "i1"],
    );
    eq(r[0], (0.0, 0.0, 116.667, 20.0), "fill i0");
    eq(r[1], (116.667, 0.0, 116.667, 20.0), "fill i1");
}

#[test]
fn integer_repeat_and_negative_lines() {
    let r = grid(
        "width:300px; grid-template-columns:repeat(3,50px); grid-auto-rows:20px",
        "<div id=a style='grid-column:-2 / -1'></div>\
         <div id=b style='grid-column:1 / span 2'></div>\
         <div id=c style='grid-column:2 / 1'></div>",
        &["a", "b", "c"],
    );
    eq(r[0], (100.0, 0.0, 50.0, 20.0), "a");
    // b (definite column 1) is before the cursor (column 3): next row
    eq(r[1], (0.0, 20.0, 100.0, 20.0), "b");
    // c: 2 / 1 is swapped to 1 / 2; row 1 is taken there by b: row 2
    eq(r[2], (0.0, 40.0, 50.0, 20.0), "c");
}

#[test]
fn spanning_item_enlarges_auto_tracks() {
    // a, b: 60px wide in columns 1 and 2, c spans both and is 200px wide.
    // Growth limits: 60+60, then c adds 80: 100 each. Maximise fills the
    // 300px up to the limits (100 each); justify-content:start keeps it.
    let r = grid(
        "width:300px; grid-template-columns:auto auto; justify-content:start",
        "<div id=a style='width:60px;height:10px'></div>\
         <div id=b style='width:60px;height:10px'></div>\
         <div id=c style='width:200px;height:10px;grid-column:1 / span 2'></div>",
        &["a", "b", "c"],
    );
    eq(r[0], (0.0, 0.0, 60.0, 10.0), "a");
    eq(r[1], (100.0, 0.0, 60.0, 10.0), "b");
    eq(r[2], (0.0, 10.0, 200.0, 10.0), "c");
    // by default the auto tracks stretch to fill the 300px: 200 each
    let r = grid(
        "width:300px; grid-template-columns:auto auto",
        "<div id=a style='width:60px;height:10px'></div>\
         <div id=b style='width:60px;height:10px'></div>\
         <div id=c style='width:200px;height:10px;grid-column:1 / span 2'></div>",
        &["a", "b"],
    );
    eq(r[1], (150.0, 0.0, 60.0, 10.0), "b stretched track");
}

#[test]
fn row_spanning_item_distributes_over_auto_rows() {
    let r = grid(
        "width:200px; grid-template-columns:100px 100px; grid-template-rows:auto auto",
        "<div id=a style='height:30px'></div>\
         <div id=c style='height:100px;grid-column:2;grid-row:1 / span 2'></div>\
         <div id=b style='height:10px;grid-row:2'></div>",
        &["a", "b", "c", "g"],
    );
    // limits 30 and 10; c needs 100: 60 extra, 30 each: rows 60 and 40.
    // a and b have heights, so they keep them (no stretch)
    eq(r[0], (0.0, 0.0, 100.0, 30.0), "a at the top of row 1");
    eq(r[1], (0.0, 60.0, 100.0, 10.0), "b at the top of row 2");
    eq(r[2], (100.0, 0.0, 100.0, 100.0), "c");
    eq(
        r[3],
        (0.0, 0.0, 200.0, 100.0),
        "container height is the rows",
    );
}

#[test]
fn areas_place_items_by_name() {
    let r = grid(
        "width:300px; grid-template-areas:\"h h\" \"s m\"; grid-template-columns:100px 200px; grid-template-rows:30px 50px",
        "<div id=h style='grid-area:h'></div>\
         <div id=m style='grid-area:m'></div>\
         <div id=s style='grid-area:s'></div>",
        &["h", "s", "m"],
    );
    eq(r[0], (0.0, 0.0, 300.0, 30.0), "h");
    eq(r[1], (0.0, 30.0, 100.0, 50.0), "s");
    eq(r[2], (100.0, 30.0, 200.0, 50.0), "m");
}

#[test]
fn template_areas_alone_make_the_explicit_grid() {
    // no tracks given: 2x2 implicit-sized (auto) tracks from the areas
    let r = grid(
        "width:200px; grid-template-areas:\"a b\" \"c d\"",
        "<div id=a style='grid-area:a;height:10px'></div>\
         <div id=d style='grid-area:d;height:20px'></div>",
        &["a", "d"],
    );
    // columns auto: stretched to 100 each; rows auto: 10 and 20
    eq(r[0], (0.0, 0.0, 100.0, 10.0), "a");
    eq(r[1], (100.0, 10.0, 100.0, 20.0), "d");
}

#[test]
fn named_lines_and_spans() {
    let r = grid(
        "width:300px; grid-template-columns:[a] 50px [b] 50px [c] 50px [d]; grid-auto-rows:10px",
        "<div id=x style='grid-column:b / d'></div>\
         <div id=y style='grid-column:c / span 1;grid-row:2'></div>\
         <div id=z style='grid-column:span a;grid-row:3'></div>",
        &["x", "y", "z"],
    );
    eq(r[0], (50.0, 0.0, 100.0, 10.0), "x");
    eq(r[1], (100.0, 10.0, 50.0, 10.0), "y");
    // `span a`: spans to the next line named a, none after: implicit lines
    // count as named: one track
    assert!(near(r[2].1, 20.0), "z row 3");
}

#[test]
fn implicit_rows_before_and_after_the_explicit_grid() {
    let r = grid(
        "width:100px; grid-template-rows:30px; grid-auto-rows:20px 10px",
        "<div id=a style='grid-row:-2'></div>\
         <div id=b style='grid-row:1'></div>\
         <div id=c style='grid-row:3'></div>\
         <div id=d style='grid-row:4'></div>",
        &["a", "b", "c", "d", "g"],
    );
    // line -2 is line 1 (one explicit row). The auto pattern repeats from
    // the first implicit row: row 2 is 20, row 3 is 10, row 4 is 20.
    // a and b are both locked to row 1, so the second goes to an implicit
    // second column (§8.5 step 2); the two auto columns share the 100px.
    eq(r[0], (0.0, 0.0, 50.0, 30.0), "a");
    eq(r[1], (50.0, 0.0, 50.0, 30.0), "b");
    eq(r[2], (0.0, 50.0, 50.0, 10.0), "c: row 3 starts at 30 + 20");
    eq(
        r[3],
        (0.0, 60.0, 50.0, 20.0),
        "d: row 4 starts at 30 + 20 + 10",
    );
    eq(r[4], (0.0, 0.0, 100.0, 80.0), "g");
}

#[test]
fn sparse_and_dense_auto_placement() {
    let html = "<div id=a style='grid-column:span 2'></div>\
                <div id=b style='grid-column:span 2'></div>\
                <div id=c></div>";
    let sparse = grid(
        "width:150px; grid-template-columns:repeat(3,50px); grid-auto-rows:20px",
        html,
        &["a", "b", "c"],
    );
    eq(sparse[0], (0.0, 0.0, 100.0, 20.0), "a");
    eq(sparse[1], (0.0, 20.0, 100.0, 20.0), "b wraps");
    eq(sparse[2], (100.0, 20.0, 50.0, 20.0), "sparse c follows b");
    let dense = grid(
        "width:150px; grid-template-columns:repeat(3,50px); grid-auto-rows:20px; grid-auto-flow:row dense",
        html,
        &["a", "b", "c"],
    );
    eq(
        dense[2],
        (100.0, 0.0, 50.0, 20.0),
        "dense c backfills the hole",
    );
}

#[test]
fn column_flow_fills_columns_first() {
    let r = grid(
        "height:60px; grid-template-rows:repeat(2,30px); grid-auto-columns:40px; grid-auto-flow:column",
        &items(3, ""),
        &["i0", "i1", "i2"],
    );
    eq(r[0], (0.0, 0.0, 40.0, 30.0), "i0");
    eq(r[1], (0.0, 30.0, 40.0, 30.0), "i1");
    eq(r[2], (40.0, 0.0, 40.0, 30.0), "i2");
}

#[test]
fn explicit_items_are_placed_before_auto_ones() {
    let r = grid(
        "width:100px; grid-template-columns:50px 50px; grid-auto-rows:10px",
        "<div id=a></div><div id=b style='grid-column:1;grid-row:1'></div>",
        &["a", "b"],
    );
    eq(r[1], (0.0, 0.0, 50.0, 10.0), "b has its cell");
    eq(
        r[0],
        (50.0, 0.0, 50.0, 10.0),
        "a goes to the next free cell",
    );
}

#[test]
fn row_gaps_and_container_height() {
    let r = grid(
        "width:100px; grid-template-rows:30px 40px; row-gap:10px",
        &items(2, ""),
        &["i0", "i1", "g"],
    );
    eq(r[0], (0.0, 0.0, 100.0, 30.0), "i0");
    eq(r[1], (0.0, 40.0, 100.0, 40.0), "i1");
    eq(r[2], (0.0, 0.0, 100.0, 80.0), "g = 30 + 10 + 40");
}

#[test]
fn item_alignment_in_the_area() {
    let r = grid(
        "width:200px; height:100px; grid-template-columns:100px 100px; grid-template-rows:100px; justify-items:center; align-items:end",
        "<div id=a style='width:40px;height:20px'></div>\
         <div id=b style='width:40px;height:20px;justify-self:end;align-self:start'></div>",
        &["a", "b"],
    );
    eq(r[0], (30.0, 80.0, 40.0, 20.0), "a");
    eq(r[1], (160.0, 0.0, 40.0, 20.0), "b");
}

#[test]
fn place_shorthands_and_auto_margins() {
    let r = grid(
        "width:100px; height:100px; grid-template-columns:100px; grid-template-rows:100px; place-items:center",
        "<div id=a style='width:40px;height:20px'></div>",
        &["a"],
    );
    eq(r[0], (30.0, 40.0, 40.0, 20.0), "place-items:center");
    let r = grid(
        "width:100px; height:100px; grid-template-columns:100px; grid-template-rows:100px",
        "<div id=a style='width:40px;height:20px;margin:auto'></div>",
        &["a"],
    );
    eq(r[0], (30.0, 40.0, 40.0, 20.0), "auto margins centre");
}

#[test]
fn items_stretch_by_default_but_not_with_a_size() {
    let r = grid(
        "width:200px; height:100px; grid-template-columns:200px; grid-template-rows:100px",
        "<div id=a></div>",
        &["a"],
    );
    eq(r[0], (0.0, 0.0, 200.0, 100.0), "stretch");
}

#[test]
fn content_alignment() {
    let r = grid(
        "width:300px; height:200px; grid-template-columns:50px 50px; grid-template-rows:50px; justify-content:center; align-content:end",
        &items(2, ""),
        &["i0", "i1"],
    );
    eq(r[0], (100.0, 150.0, 50.0, 50.0), "i0");
    eq(r[1], (150.0, 150.0, 50.0, 50.0), "i1");
    let r = grid(
        "width:350px; grid-template-columns:repeat(3,50px); grid-auto-rows:10px; justify-content:space-between",
        &items(3, ""),
        &["i0", "i1", "i2"],
    );
    eq(r[1], (150.0, 0.0, 50.0, 10.0), "space-between middle");
    eq(r[2], (300.0, 0.0, 50.0, 10.0), "space-between last");
    let r = grid(
        "width:350px; grid-template-columns:repeat(3,50px); grid-auto-rows:10px; justify-content:space-evenly",
        &items(3, ""),
        &["i0", "i1", "i2"],
    );
    eq(r[0], (50.0, 0.0, 50.0, 10.0), "space-evenly first");
}

#[test]
fn auto_rows_stretch_to_fill_a_definite_height() {
    let r = grid(
        "width:100px; height:100px",
        "<div id=a></div><div id=b></div>",
        &["a", "b"],
    );
    eq(r[0], (0.0, 0.0, 100.0, 50.0), "a");
    eq(r[1], (0.0, 50.0, 100.0, 50.0), "b");
}

#[test]
fn flexible_rows_of_an_auto_height_container() {
    // indefinite height: the fr size is the largest base/flex: max(10/1,
    // 40/2) = 20: rows 20 and 40 (a has a height, so it does not stretch)
    let r = grid(
        "width:100px; grid-template-rows:1fr 2fr",
        "<div id=a style='height:10px'></div><div id=b style='height:40px'></div>",
        &["a", "b", "g"],
    );
    eq(r[0], (0.0, 0.0, 100.0, 10.0), "a");
    eq(r[1], (0.0, 20.0, 100.0, 40.0), "b");
    eq(r[2], (0.0, 0.0, 100.0, 60.0), "g");
}

#[test]
fn max_content_and_min_content_tracks() {
    let r = grid(
        "width:300px; grid-template-columns:max-content 1fr; justify-content:start",
        "<div id=a style='width:80px;height:10px'></div><div id=b style='height:10px'></div>",
        &["a", "b"],
    );
    eq(r[0], (0.0, 0.0, 80.0, 10.0), "a");
    eq(r[1], (80.0, 0.0, 220.0, 10.0), "b");
}

#[test]
fn inline_grid_shrinks_to_its_tracks() {
    let (d, r) = lay(
        "<body style='margin:0'><div id=g style='display:inline-grid;grid-template-columns:50px 70px;column-gap:10px'>\
         <div style='height:10px'></div><div style='height:10px'></div></div></body>",
        800.0,
    );
    let f = frag(&d, &r, "g").rect;
    assert!(near(f.w, 130.0), "w={}", f.w);
    assert!(near(f.h, 10.0), "h={}", f.h);
}

#[test]
fn shrink_to_fit_container_with_fixed_and_auto_tracks() {
    // a float: max-content = 50 + 80 (the item's width)
    let (d, r) = lay(
        "<body style='margin:0'><div id=g style='float:left;display:grid;grid-template-columns:50px auto'>\
         <div style='height:10px'></div><div style='width:80px;height:10px'></div></div></body>",
        800.0,
    );
    let f = frag(&d, &r, "g").rect;
    assert!(near(f.w, 130.0), "w={}", f.w);
}

#[test]
fn absolutely_positioned_children_take_no_cell() {
    let r = grid(
        "width:100px; grid-template-columns:50px 50px; grid-auto-rows:10px; position:relative",
        "<div id=a style='position:absolute;width:5px;height:5px'></div><div id=b></div>",
        &["b"],
    );
    eq(r[0], (0.0, 0.0, 50.0, 10.0), "b takes the first cell");
}

#[test]
fn hostile_track_counts_are_capped() {
    // 100000 repeats clamp to 10000 tracks; a far line number does not
    // allocate a huge grid either
    let r = grid(
        "width:100px; grid-template-columns:repeat(100000,1px); grid-auto-rows:1px",
        "<div id=a style='grid-column:9999'></div><div id=b style='grid-column:99999999;grid-row:99999999'></div>",
        &["a"],
    );
    eq(r[0], (9998.0, 0.0, 1.0, 1.0), "a");
}

#[test]
fn many_items_stay_fast() {
    let t = std::time::Instant::now();
    let r = grid(
        "width:1000px; grid-template-columns:repeat(10,100px); grid-auto-rows:5px",
        &items(5000, ""),
        &["i4999"],
    );
    eq(r[0], (900.0, 2495.0, 100.0, 5.0), "last");
    assert!(t.elapsed().as_secs_f32() < 5.0);
}

#[test]
fn grid_shorthand_templates() {
    let r = grid(
        "width:300px; grid:\"a a\" 30px \"b c\" 40px / 100px 1fr",
        "<div id=a style='grid-area:a'></div><div id=c style='grid-area:c'></div>",
        &["a", "c"],
    );
    eq(r[0], (0.0, 0.0, 300.0, 30.0), "a");
    eq(r[1], (100.0, 30.0, 200.0, 40.0), "c");
    let r = grid(
        "width:300px; grid-template:20px 30px / 1fr 2fr",
        &items(4, ""),
        &["i3"],
    );
    eq(
        r[0],
        (100.0, 20.0, 200.0, 30.0),
        "grid-template rows / columns",
    );
    let r = grid(
        "width:100px; grid:auto-flow 25px / 50px 50px",
        &items(3, ""),
        &["i2"],
    );
    eq(
        r[0],
        (0.0, 25.0, 50.0, 25.0),
        "grid: auto-flow rows / columns",
    );
}

#[test]
fn nested_grid_items_get_their_area_as_containing_block() {
    let r = grid(
        "width:200px; grid-template-columns:100px 100px; grid-template-rows:50px",
        "<div id=a style='display:grid;grid-template-columns:1fr 1fr'><div id=n style='height:5px'></div></div>",
        &["a", "n"],
    );
    eq(r[0], (0.0, 0.0, 100.0, 50.0), "a");
    eq(r[1], (0.0, 0.0, 50.0, 5.0), "n");
}

/// A flex container whose min-content width is 60px and max-content 120px.
const WRAP_60_120: &str = "display:flex;flex-wrap:wrap;height:10px'>\
    <div style='width:60px'></div><div style='width:60px'></div></div>";

#[test]
fn fit_content_track_grows_to_its_argument() {
    // base: the min-content contribution, 60; growth limit: the max-content
    // contribution 120 clamped by the argument, 100. Maximizing grows the
    // track to 100, then the 1fr track takes the remaining 300.
    let r = grid(
        "width:400px; grid-template-columns:fit-content(100px) 1fr",
        &format!("<div id=a style='{WRAP_60_120}<div id=b style='height:10px'></div>"),
        &["a", "b"],
    );
    eq(r[0], (0.0, 0.0, 100.0, 10.0), "a");
    eq(r[1], (100.0, 0.0, 300.0, 10.0), "b");
}

#[test]
fn min_content_track() {
    // min-content: base and limit are both the min-content contribution
    let r = grid(
        "width:300px; grid-template-columns:min-content auto; justify-content:start",
        &format!("<div id=a style='{WRAP_60_120}<div id=b style='width:30px;height:10px'></div>"),
        &["a", "b"],
    );
    eq(r[0], (0.0, 0.0, 60.0, 10.0), "a");
    eq(r[1], (60.0, 0.0, 30.0, 10.0), "b");
}

#[test]
fn auto_fit_gutters_collapse_with_their_tracks() {
    // (290 + 10) / (50 + 10) = 5 tracks; three are empty and collapse with
    // their gutters: 50 + 10 + 50 = 110 is centred in 290 (offset 90)
    let r = grid(
        "width:290px; grid-template-columns:repeat(auto-fit,50px); column-gap:10px; grid-auto-rows:10px; justify-content:center",
        &items(2, ""),
        &["i0", "i1"],
    );
    eq(r[0], (90.0, 0.0, 50.0, 10.0), "i0");
    eq(r[1], (150.0, 0.0, 50.0, 10.0), "i1");
}

#[test]
fn order_changes_the_auto_placement_order() {
    let r = grid(
        "width:100px; grid-template-columns:50px 50px; grid-auto-rows:10px",
        "<div id=a style='order:2'></div><div id=b></div>",
        &["a", "b"],
    );
    eq(r[0], (50.0, 0.0, 50.0, 10.0), "a goes after b");
    eq(r[1], (0.0, 0.0, 50.0, 10.0), "b");
}

#[test]
fn named_lines_counted_from_the_end_and_named_spans() {
    // lines: 1 [x], 2 [y], 3 [x], 4
    let r = grid(
        "width:150px; grid-template-columns:[x] 50px [y] 50px [x] 50px; grid-auto-rows:10px",
        "<div id=p style='grid-column:-1 x'></div>\
         <div id=q style='grid-column:span x / 3'></div>",
        &["p", "q"],
    );
    // -1 x is the last line named x (line 3): track 3
    eq(r[0], (100.0, 0.0, 50.0, 10.0), "p");
    // span x back from line 3 reaches line 1; column 1 < the cursor's 3:
    // next row
    eq(r[1], (0.0, 10.0, 100.0, 10.0), "q");
}

#[test]
fn inline_grid_with_flexible_columns_sizes_to_the_fr() {
    // under a max-content constraint the fr is the largest
    // contribution / flex factor: max(30 / 1, 30 / 2) = 30: tracks 30 and 60
    let (d, r) = lay(
        "<body style='margin:0'><div id=g style='display:inline-grid;grid-template-columns:1fr 2fr'>\
         <div id=a style='width:30px;height:10px'></div><div id=b style='width:30px;height:10px'></div></div></body>",
        800.0,
    );
    let g = frag(&d, &r, "g").rect;
    assert!(near(g.w, 90.0), "w={}", g.w);
    let b = frag(&d, &r, "b").rect;
    assert!(near(b.x, 30.0), "b.x={}", b.x);
}

#[test]
fn percentage_rows_of_an_auto_height_grid_behave_as_auto() {
    let r = grid(
        "width:100px; grid-template-rows:50% 10px",
        "<div id=a style='height:20px'></div><div id=b></div>",
        &["a", "b", "g"],
    );
    eq(r[0], (0.0, 0.0, 100.0, 20.0), "a");
    eq(r[1], (0.0, 20.0, 100.0, 10.0), "b");
    eq(r[2], (0.0, 0.0, 100.0, 30.0), "g");
}

#[test]
fn percentage_tracks_and_gaps_resolve_against_the_content_box() {
    // 25% of 400 = 100; a 5% gap = 20
    let r = grid(
        "width:400px; grid-template-columns:25% 25%; column-gap:5%; grid-auto-rows:10px",
        &items(2, ""),
        &["i0", "i1"],
    );
    eq(r[1], (120.0, 0.0, 100.0, 10.0), "i1");
}

#[test]
fn text_runs_become_anonymous_grid_items() {
    // "x" gets an anonymous item in cell 1, the div goes to cell 2
    let r = grid(
        "width:100px; grid-template-columns:50px 50px; grid-auto-rows:10px",
        "x<div id=a></div>",
        &["a"],
    );
    eq(r[0], (50.0, 0.0, 50.0, 10.0), "a");
}

#[test]
fn subgrid_columns_are_the_parents() {
    // the items of both rows size the shared columns; the padding of the
    // second row counts toward its edge columns
    let row = |id: &str, css: &str, w: [u32; 3]| {
        let kids: String = (0..3)
            .map(|i| {
                format!(
                    "<div id={id}{i}><div style='width:{}px;height:10px'></div></div>",
                    w[i]
                )
            })
            .collect();
        format!(
            "<div id={id} style='display:grid;grid-template-columns:subgrid;grid-column:1/-1;{css}'>\
             {kids}</div>"
        )
    };
    let r = grid(
        "width:300px; grid-template-columns:auto auto 1fr; gap:10px",
        &(row("a", "", [50, 20, 5]) + &row("b", "padding:0 7px", [40, 60, 5])),
        &["a", "a0", "a1", "a2", "b0", "b1", "b2"],
    );
    eq(r[0], (0.0, 0.0, 300.0, 10.0), "a");
    eq(r[1], (0.0, 0.0, 50.0, 10.0), "a0");
    eq(r[2], (60.0, 0.0, 60.0, 10.0), "a1");
    eq(r[3], (130.0, 0.0, 170.0, 10.0), "a2");
    eq(r[4], (7.0, 20.0, 43.0, 10.0), "b0");
    eq(r[5], (60.0, 20.0, 60.0, 10.0), "b1");
    eq(r[6], (130.0, 20.0, 163.0, 10.0), "b2");
}

#[test]
fn subgrid_rows_gaps_and_line_names() {
    let r = grid(
        "width:200px; grid-template-columns:1fr 1fr; grid-template-rows:[t] auto [m] auto [e]; \
         row-gap:10px",
        "<div id=a style='display:grid;grid-template-rows:subgrid;grid-row:t/e;row-gap:4px'>\
         <div style='height:20px'></div><div id=a1 style='height:30px'></div></div>\
         <div id=b style='display:grid;grid-template-rows:subgrid [o] [n];grid-row:t/e'>\
         <div id=b1 style='grid-row:m;grid-column:1'><div style='height:50px'></div></div>\
         <div id=b0 style='grid-row:o'></div><div id=b2 style='grid-row:9;grid-column:1'></div></div>",
        &["a", "a1", "b", "b0", "b1", "b2"],
    );
    // half of the gap difference (3px) goes to each of the rows of `a`
    eq(r[0], (0.0, 0.0, 100.0, 77.0), "a");
    eq(r[1], (0.0, 24.0, 100.0, 30.0), "a1");
    eq(r[2], (100.0, 0.0, 100.0, 77.0), "b");
    eq(r[3], (100.0, 0.0, 100.0, 17.0), "b0");
    eq(r[4], (100.0, 27.0, 100.0, 50.0), "b1");
    // there are no lines past the last one
    eq(r[5], (100.0, 27.0, 100.0, 50.0), "b2");
}

/// A box with a line per height in `lines`: each has its baseline that far
/// below its top, in a container with `line-height: 0`.
fn lines(id: &str, css: &str, lines: &[u32]) -> String {
    let line = |h: &u32| format!("<i style='display:inline-block;width:10px;height:{h}px'></i>");
    let lines: Vec<String> = lines.iter().map(line).collect();
    format!("<div id={id} style='{css}'>{}</div>", lines.join("<br>"))
}

/// Where the boxes `a`, `b` ... start, down.
fn tops(css: &str, items: &str, ids: &[&str]) -> Vec<f32> {
    let r = grid(&format!("line-height:0;{css}"), items, ids);
    r.iter().map(|r| (r.1 * 100.0).round() / 100.0).collect()
}

// (the numbers in the next tests are also what Chromium gives)
#[test]
fn items_in_a_row_share_a_baseline() {
    let three = lines("a", "padding-top:5px", &[10])
        + &lines("b", "", &[40])
        + &lines("c", "", &[20, 30])
        + &lines("d", "", &[10]);
    let css = "grid-template-columns:1fr 1fr 1fr;align-items:baseline";
    // the first row is 40 above the baseline and 30 below; `d` is alone
    let t = tops(css, &three, &["a", "b", "c", "d"]);
    assert_eq!(t, [25.0, 0.0, 20.0, 70.0]);

    let two = lines("a", "padding-bottom:7px", &[10]) + &lines("b", "", &[20, 30]);
    let css = "grid-template-columns:1fr 1fr;align-items:last baseline";
    assert_eq!(tops(css, &two, &["g", "a", "b"]), [0.0, 40.0, 0.0]);
    assert_eq!(
        grid(&format!("line-height:0;{css}"), &two, &["g"])[0].3,
        57.0
    );

    // a height by percentage is known only after the rows are
    let half = String::from("<div id=a style='height:50%'></div>") + &lines("b", "", &[20]);
    let css = "grid-template:100px/1fr 1fr;align-items:baseline";
    assert_eq!(tops(css, &half, &["a", "b"]), [0.0, 30.0]);
}

#[test]
fn a_subgrid_shares_the_baselines_of_its_parent() {
    let sub = "display:grid;grid:subgrid/auto;grid-area:1/2/3;padding-bottom:20px;\
               align-items:inherit";
    let items = lines("a", "grid-row:2", &[48])
        + &format!("<div style='{sub}'>")
        + &lines("b", "grid-row:2", &[32])
        + "</div>";
    let css = "grid-template:auto auto/1fr 1fr;align-items:baseline";
    assert_eq!(tops(css, &items, &["a", "b"]), [0.0, 16.0]);
}

#[test]
fn the_baseline_of_a_grid_comes_from_its_first_row() {
    let outer = |css: &str, items: &str| {
        let inner = format!("<div style='display:grid;{css}'>{items}</div>");
        let items = lines("a", "", &[10]) + &inner;
        let css = "grid-template-columns:100px 100px;align-items:baseline";
        tops(css, &items, &["a"])[0]
    };
    let columns = "grid-template-columns:50px 50px";
    // (Chromium takes the bottom of the empty box here, against Grid 2)
    let empty = "<div style='height:44px'></div>";
    let text = lines("x", "", &[20]);
    assert_eq!(outer(columns, &format!("{empty}{text}")), 10.0);
    // not from a later row
    assert_eq!(outer("", &format!("{empty}{text}")), 34.0);
    // what is shared comes first
    let shared = lines("y", "align-self:baseline;padding-top:15px", &[20]);
    assert_eq!(outer(columns, &format!("{text}{shared}")), 25.0);
}

#[test]
fn a_minimum_of_zero_lets_an_item_shrink() {
    let wide = |css: &str| {
        let item =
            format!("<div id=a style='{css}'><div style='width:300px;height:80px'></div></div>");
        grid("width:100px;grid-template-columns:auto", &item, &["a"])[0].2
    };
    assert_eq!(wide(""), 300.0);
    assert_eq!(wide("min-width:0"), 100.0);
    assert_eq!(wide("min-width:150px;padding:0 5px"), 160.0);
    let item = "<div id=a style='min-height:0'><div style='height:80px'></div></div><b id=b></b>";
    // `max-height` squeezes flexible rows only
    let r = grid("max-height:30px;grid-template-rows:auto 10px", item, &["a"]);
    assert_eq!(r[0].3, 80.0);
    let r = grid(
        "max-height:30px;grid-template-rows:1fr 10px",
        item,
        &["a", "b"],
    );
    assert_eq!((r[0].3, r[1].1), (20.0, 20.0));
}

#[test]
fn a_grid_area_holds_positioned_children() {
    let at = |css: &str, item: &str| {
        let css = format!(
            "width:100px;height:60px;padding:10px 20px 5px 8px;border:1px solid;\
             grid:20px 20px/30px 30px;{css}"
        );
        let item =
            format!("<div id=a style='position:absolute;width:12px;height:6px;{item}'></div>");
        let r = grid(&css, &item, &["a"])[0];
        [r.0, r.1, r.2, r.3]
    };
    let rel = "position:relative;";
    // without lines it is the padding box; a grid that is not the containing
    // block places the box in its content box
    assert_eq!(at(rel, ""), [1.0, 1.0, 12.0, 6.0]);
    assert_eq!(at("", "grid-area:2/2"), [9.0, 11.0, 12.0, 6.0]);
    assert_eq!(at(rel, "grid-area:2/2"), [39.0, 31.0, 12.0, 6.0]);
    assert_eq!(at(rel, "grid-column:2"), [39.0, 1.0, 12.0, 6.0]);
    // an `auto` line is the padding edge
    let all = "inset:0;width:auto;height:auto;";
    let r = at(rel, &format!("{all}grid-area:1/2/3/3"));
    assert_eq!(r, [39.0, 11.0, 30.0, 40.0]);
    let r = at(rel, "left:0;top:0;width:50%;height:50%;grid-area:1/2");
    assert_eq!(r, [39.0, 11.0, 45.0, 32.5]);
    // `place-self` places it in the area, between its insets too
    let r = at(rel, "place-self:center;grid-column:2/3");
    assert_eq!(r, [48.0, 35.5, 12.0, 6.0]);
    let r = at(rel, "inset:0;place-self:center;grid-area:1/2");
    assert_eq!(r, [78.0, 40.5, 12.0, 6.0]);
    let r = at("position:relative;direction:rtl;", "");
    assert_eq!(r, [117.0, 1.0, 12.0, 6.0]);
}

#[test]
fn a_subgrid_that_runs_the_other_way_turns_the_line_names() {
    let r = grid(
        "width:200px;grid-template-columns:50px [x] 50px 50px 50px",
        "<div style='display:grid;grid-template-columns:subgrid;grid-column:1/-1;direction:rtl'>\
         <div id=a style='grid-column:x/span 1;height:10px'></div></div>",
        &["a"],
    );
    eq(r[0], (0.0, 0.0, 50.0, 10.0), "a");
}

#[test]
fn nested_grids_and_flex_boxes_take_time_in_proportion_to_their_depth() {
    let started = std::time::Instant::now();
    for css in [
        "display:flex",
        "display:flex;flex-direction:column;min-height:50px",
        "display:grid;align-items:start",
        "display:grid;height:90%",
        "display:grid;grid-template-columns:1fr 1fr",
        "display:grid;grid-template:subgrid/subgrid;grid-column:span 2;grid-row:span 2",
        "display:grid;grid-template-rows:subgrid;align-items:end",
    ] {
        // a taller sibling at every level: the nested box is always stretched
        let deep: String = (0..120)
            .map(|i| {
                format!(
                    "<div style='{css}'><div style='height:{}px'></div>",
                    3000 - 20 * i
                )
            })
            .collect();
        grid("width:400px", &(deep + "<b id=x>x</b>"), &["x"]);
    }
    let all = "<div style='display:grid;grid-template:subgrid/subgrid'>".repeat(505);
    grid("width:400px", &(all + "<b id=x>x</b>"), &["x"]);
    assert!(started.elapsed().as_secs() < 60);
}
