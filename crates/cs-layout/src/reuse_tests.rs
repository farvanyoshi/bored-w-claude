//! Laying out again after a change gives what a full layout does.

use std::collections::HashSet;

use cs_css::{Cascade, ElementState, MediaContext, StyleMap};
use cs_dom::{Change, Document, Namespace, NodeId, ROOT};

use crate::tests::db;
use crate::*;

const CSS: &str = "
.flex{display:flex} .col{flex-direction:column} .iflex{display:inline-flex} .wrap{flex-wrap:wrap}
.grid{display:grid;grid-template-columns:1fr auto 80px} .sub{display:grid;grid-template-columns:subgrid;grid-column:span 2}
.ib{display:inline-block} .none{display:none} .contents{display:contents} .block{display:block} .inline{display:inline}
.fl{float:left;width:60px} .fr{float:right} .clear{clear:both} .bfc{overflow:hidden} .scroll{overflow:auto;height:50px}
.rel{position:relative;top:3px} .abs{position:absolute;left:5px;bottom:2px} .stat{position:absolute;grid-area:1/2}
.fix{position:fixed;right:0} .sticky{position:sticky;top:4px} .tf{transform:translate(3px,4px)}
.m{margin:7px 3px 11px} .neg{margin-top:-6px} .p{padding:2px 5px} .b{border:1px solid red}
.w{width:120px} .pc{width:50%} .h{height:70px} .ph{height:40%} .mh{min-height:33px} .grow{flex:1}
.table{display:table} .row{display:table-row} .cell{display:table-cell} .coll{border-collapse:collapse}
.cols{columns:2} .clamp{overflow:hidden;-webkit-line-clamp:2;display:-webkit-box;-webkit-box-orient:vertical}
.nowrap{white-space:nowrap;overflow:hidden;text-overflow:ellipsis;width:90px}
.u{text-decoration:underline} .big{font-size:22px} .center{text-align:center} .li{display:list-item;margin-left:20px}
.min{width:min-content} .max{max-width:max-content} .fit{width:fit-content;min-width:min-content} .str{width:stretch}
.in{display:list-item;list-style:inside} .num{display:list-item;list-style:inside decimal} .full{height:100%}
.mid{text-align:-webkit-center} .end{text-align:-webkit-right}
.wrev{flex-wrap:wrap-reverse;align-items:last baseline} .base{align-items:baseline} .ctr{max-height:25px;align-content:center;place-items:center;justify-content:flex-end}
.q::before{content:'<<'} .qb::after{content:'end';display:block} .qa::before{content:'';position:absolute;top:0}
";

const CLASSES: &[&str] = &[
    "flex",
    "flex col",
    "iflex",
    "flex wrap",
    "flex wrev",
    "ctr",
    "grid",
    "grid rel base",
    "sub",
    "ib",
    "none",
    "contents",
    "block",
    "inline",
    "fl",
    "fr",
    "clear",
    "bfc",
    "scroll",
    "rel",
    "abs",
    "stat",
    "fix",
    "sticky",
    "tf",
    "m",
    "neg",
    "p",
    "b",
    "w",
    "pc",
    "h",
    "ph",
    "mh",
    "grow",
    "table",
    "row",
    "cell",
    "table coll",
    "cols",
    "clamp",
    "nowrap",
    "u",
    "big",
    "center",
    "li",
    "q",
    "qb",
    "qa",
    "min",
    "max",
    "fit",
    "str",
    "in",
    "num",
    "num",
    "full",
    "mid",
    "end",
];

const TAGS: &[&str] = &[
    "div", "div", "div", "p", "span", "span", "b", "a", "ul", "ol", "li", "li", "img", "br",
    "button", "input", "table", "tr", "td", "svg", "fieldset", "legend", "math",
];

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
    fn of<T: Copy>(&mut self, v: &[T]) -> T {
        v[self.below(v.len())]
    }
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.02 || a == b
}

/// The first difference between two fragments.
fn differ(a: &Fragment, b: &Fragment) -> Option<String> {
    let place = |f: &Fragment| {
        let baseline = match f.kind {
            FragKind::Text { baseline, .. } | FragKind::Marker { baseline, .. } => baseline,
            _ => 0.0,
        };
        [f.rect.x, f.rect.y, f.rect.w, f.rect.h, baseline]
    };
    let what = |f: &Fragment| {
        let text = match &f.kind {
            FragKind::Text { text, .. } | FragKind::Marker { text, .. } => text.as_str(),
            _ => "",
        };
        let flags = (f.clip, f.fixed, f.positioned, f.has_sticky, f.broken_icon);
        let kind = std::mem::discriminant(&f.kind);
        let edges = (f.border, f.padding, f.paint_border, f.paint_offset, f.caps);
        let reach = f.overflow_rect();
        let reach = [reach.x, reach.y, reach.w, reach.h].map(|v| v.round());
        format!(
            "{:?}",
            (f.node, kind, text, flags, edges, f.border_gap, reach)
        )
    };
    if let Some(d) = a
        .children
        .iter()
        .zip(&b.children)
        .find_map(|(a, b)| differ(a, b))
    {
        return Some(format!(
            "{:?} {} {:?} {:?} {:?}\n{d}",
            a.node,
            a.memo,
            a.reused,
            place(a),
            place(b)
        ));
    }
    let same = place(a).iter().zip(place(b)).all(|(a, b)| close(*a, b));
    if !same || what(a) != what(b) || a.children.len() != b.children.len() || a.style != b.style {
        let show = |f: &Fragment| {
            let kids: Vec<_> = f.children.iter().map(|c| (c.node, c.rect)).collect();
            format!("{:?} {} {} {kids:?}", place(f), what(f), f.style == a.style)
        };
        return Some(format!("{}\n{}", show(a), show(b)));
    }
    None
}

/// The elements whose styles are not the same.
fn restyled(doc: &Document, a: &StyleMap, b: &StyleMap) -> HashSet<NodeId> {
    let all = doc.descendants(ROOT);
    all.filter(|n| {
        a.get(*n) != b.get(*n)
            || a.before.get(n) != b.before.get(n)
            || a.after.get(n) != b.after.get(n)
    })
    .collect()
}

fn random_element(doc: &mut Document, r: &mut Rng) -> NodeId {
    let tag = r.of(TAGS);
    let ns = match tag {
        "svg" => Namespace::Svg,
        "math" => Namespace::MathMl,
        _ => Namespace::Html,
    };
    let n = doc.create_element(tag, ns, Vec::new());
    let class = format!("{} {}", r.of(CLASSES), r.of(&["", "m", "p", "b", "w"]));
    doc.set_attr(n, "class", if r.below(2) == 0 { &class } else { "" });
    if r.below(3) > 0 {
        let t =
            doc.create_text(r.of(&["one", "two words", " ", "a longer run of text that wraps"]));
        doc.append_child(n, t);
    }
    n
}

#[test]
fn again_is_like_a_full_layout() {
    let (mut fresh, mut all) = (0, 0);
    let rounds = std::env::var("ROUNDS").map_or(400, |v| v.parse().unwrap());
    let first = std::env::var("FIRST").map_or(1, |v| v.parse().unwrap());
    for seed in first..first + rounds {
        let mut r = Rng(0x9E37_79B9_7F4A_7C15 ^ (seed * 7919));
        let mut doc = cs_html::parse_document("<body><p>x</p></body>", false);
        doc.quirks = r.below(3) == 0;
        let mut cascade = Cascade::new();
        let ctx = MediaContext::default();
        cascade.add_author_sheet(CSS, &|u| u.to_string(), &ctx);
        let state = ElementState::default();
        let body = doc.body().unwrap();
        let mut nodes = vec![body];
        let grow = |doc: &mut Document, r: &mut Rng, nodes: &mut Vec<NodeId>| {
            let n = random_element(doc, r);
            let at = nodes[r.below(nodes.len())];
            let kids: Vec<NodeId> = doc.children(at).collect();
            let before = (!kids.is_empty() && r.below(3) == 0).then(|| r.of(&kids));
            doc.insert_before(at, n, before);
            nodes.push(n);
        };
        for _ in 0..4 + r.below(40) {
            grow(&mut doc, &mut r, &mut nodes);
        }
        let image = |n: NodeId| match n.index() % 3 {
            0 => ImageState::Loading,
            1 => ImageState::Broken,
            _ => ImageState::Loaded(40.0, 30.0),
        };
        let mut styles = cascade.compute(&doc, &ctx, &state);
        let full =
            |doc: &Document, styles: &StyleMap| layout(doc, styles, db(), &image, 400.0, 300.0);
        let mut old = full(&doc, &styles);
        let mut log = Vec::new();
        doc.take_changes();
        for step in 0..8 {
            for _ in 0..1 + r.below(2) {
                let n = nodes[r.below(nodes.len())];
                match r.below(8) {
                    0..=2 => grow(&mut doc, &mut r, &mut nodes),
                    3 if n != body => doc.detach(n),
                    4 if n != body => {
                        let to = nodes[r.below(nodes.len())];
                        let mut up = Some(to);
                        while up.is_some_and(|u| u != n) {
                            up = doc.parent(up.unwrap());
                        }
                        if up.is_none() {
                            doc.append_child(to, n);
                        }
                    }
                    5 => doc.set_text_content(n, r.of(&["", "x", "some new text for this one"])),
                    _ if n != body => {
                        let class = format!("{} {}", r.of(CLASSES), r.of(CLASSES));
                        doc.set_attr(n, "class", &class);
                    }
                    _ => {}
                }
            }
            old.set_page_scroll(0.0, r.of(&[0.0, 40.0]));
            let changes = doc.take_changes();
            let new = cascade.compute(&doc, &ctx, &state);
            let mut changed = restyled(&doc, &styles, &new);
            for c in &changes.list {
                if let Change::Child { parent, .. } | Change::Text { parent, .. } = c {
                    changed.insert(*parent);
                }
            }
            styles = new;
            log.push(format!("{changes:?}"));
            let want = full(&doc, &styles);
            stats::reset();
            let mut got = relayout(old, &changed, &doc, &styles, db(), &image, 400.0, 300.0);
            fresh += stats::fragments_made();
            want.walk(&mut |_| all += 1);
            got.set_page_scroll(0.0, 0.0);
            let diff = match (&got.root, &want.root) {
                (Some(a), Some(b)) => differ(a, b),
                _ => None,
            };
            if let Some(d) = diff {
                panic!(
                    "seed {seed} step {step}\n{d}\n{}\n{}",
                    log.join("\n"),
                    dump(&doc, body, 0)
                );
            }
            if !close(got.width, want.width) || !close(got.height, want.height) {
                let size = |l: &LayoutResult| (l.width, l.height);
                panic!(
                    "seed {seed} step {step}: {:?} {:?}\n{}",
                    size(&got),
                    size(&want),
                    dump(&doc, body, 0)
                );
            }
            old = got;
        }
    }
    assert!(fresh * 2 < all, "made {fresh} fragments for {all}");
}

fn dump(doc: &Document, n: NodeId, depth: usize) -> String {
    let e = doc.element(n);
    let name = e.map(|e| format!("{} .{}", e.name, e.classes.join(".")));
    let mut s = format!(
        "{:depth$}{} {}\n",
        "",
        n.index(),
        name.unwrap_or("text".into())
    );
    for c in doc.children(n) {
        s += &dump(doc, c, depth + 1);
    }
    s
}
