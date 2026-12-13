//! Deterministic inputs for the html, css and layout benchmarks.

use std::fmt::Write;

/// A small seeded generator (xorshift64*), the same on every machine.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11
    }

    /// A number in `0..n`.
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    pub fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

const WORDS: &[&str] = &[
    "the",
    "quick",
    "browser",
    "renders",
    "every",
    "page",
    "with",
    "care",
    "and",
    "patience",
    "while",
    "layout",
    "breaks",
    "long",
    "lines",
    "into",
    "boxes",
    "of",
    "text",
    "that",
    "wrap",
    "around",
    "floats",
    "inside",
    "nested",
    "containers",
    "without",
    "losing",
    "track",
    "of",
    "margins",
    "or",
    "padding",
];

/// `n` words separated by spaces.
pub fn words(rng: &mut Rng, n: usize) -> String {
    let mut s = String::new();
    for i in 0..n {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(rng.pick(WORDS));
    }
    s
}

/// `base` to `base + extra - 1` words.
pub fn some_words(rng: &mut Rng, base: usize, extra: usize) -> String {
    let n = base + rng.below(extra);
    words(rng, n)
}

const CLASSES: usize = 40;

/// A document of about `elements` elements: nested containers, paragraphs
/// with inline markup, lists, entities, comments and attributes of every
/// kind. Class names are `c0`..`c39`, ids `i<n>`, `data-k` takes `v0`..`v9`.
pub fn document(elements: usize, seed: u64) -> String {
    let mut rng = Rng::new(seed);
    let mut out = String::from("<!doctype html><html><head><title>bench</title></head><body>\n");
    let mut open: Vec<&str> = Vec::new();
    let mut n = 0;
    while n < elements {
        let r = rng.below(100);
        if r < 22 && open.len() < 14 {
            let tag = rng.pick(&["div", "section", "article", "blockquote", "main", "aside"]);
            let _ = write!(
                out,
                "<{tag} class=\"c{} c{}\" id=i{n} data-k=v{}>",
                rng.below(CLASSES),
                rng.below(CLASSES),
                rng.below(10)
            );
            open.push(tag);
            n += 1;
        } else if r < 40 && !open.is_empty() {
            let tag = open.pop().unwrap_or("div");
            let _ = writeln!(out, "</{tag}>");
        } else if r < 75 {
            let _ = write!(
                out,
                "<p class=c{}>{} &amp; {} <b>{}</b> <a href=\"/p/{n}?a=1&amp;b=2\" class=c{}>{}</a> &copy; &#8212; &lt;{}&gt;&nbsp;<em>{}</em></p>",
                rng.below(CLASSES),
                words(&mut rng, 4),
                words(&mut rng, 3),
                words(&mut rng, 2),
                rng.below(CLASSES),
                words(&mut rng, 2),
                words(&mut rng, 1),
                words(&mut rng, 2)
            );
            n += 4;
        } else if r < 90 {
            let _ = write!(out, "<ul class=c{}>", rng.below(CLASSES));
            for _ in 0..3 {
                let _ = write!(
                    out,
                    "<li class=c{}>{}<span>{}</span></li>",
                    rng.below(CLASSES),
                    words(&mut rng, 3),
                    words(&mut rng, 1)
                );
            }
            out.push_str("</ul>");
            n += 8;
        } else if r < 95 {
            let _ = write!(
                out,
                "<!-- note {n} --><br><hr class=c{}>",
                rng.below(CLASSES)
            );
            n += 2;
        } else {
            let _ = write!(
                out,
                "<table class=c{}><tr><td>{}<td>{}</table>",
                rng.below(CLASSES),
                words(&mut rng, 2),
                words(&mut rng, 2)
            );
            n += 4;
        }
    }
    while let Some(tag) = open.pop() {
        let _ = writeln!(out, "</{tag}>");
    }
    out.push_str("</body></html>\n");
    out
}

/// A stylesheet of `rules` rules over the vocabulary of [`document`]:
/// tags, classes, ids, compounds, descendant and child combinators,
/// siblings, attribute selectors, `:nth-child`, `:not`, pseudo-elements and
/// lists, with varied declarations.
pub fn stylesheet(rules: usize, seed: u64) -> String {
    let mut rng = Rng::new(seed);
    let mut out = String::new();
    for i in 0..rules {
        let c = |rng: &mut Rng| format!(".c{}", rng.below(CLASSES));
        let sel = match i % 14 {
            0 => rng
                .pick(&["p", "div", "section", "li", "a", "em", "b", "ul"])
                .to_string(),
            1 => c(&mut rng),
            2 => format!("#i{}", rng.below(2000)),
            3 => format!("{}{}", rng.pick(&["p", "div", "li", "a"]), c(&mut rng)),
            4 => format!("{} {}", c(&mut rng), rng.pick(&["p", "a", "li", "span"])),
            5 => format!("{} > {}", c(&mut rng), rng.pick(&["p", "ul", "div", "li"])),
            6 => format!("{} + {}", c(&mut rng), c(&mut rng)),
            7 => format!(
                "[data-k=\"v{}\"] {}",
                rng.below(10),
                rng.pick(&["p", "a", "b"])
            ),
            8 => format!("li:nth-child({}n+{})", 2 + rng.below(3), rng.below(3)),
            9 => format!("{}:not({})", rng.pick(&["p", "div", "a"]), c(&mut rng)),
            10 => format!("{}::before", c(&mut rng)),
            11 => format!(
                "{}, {}, {}",
                c(&mut rng),
                c(&mut rng),
                rng.pick(&["em", "b"])
            ),
            12 => format!("{} ~ {}", c(&mut rng), rng.pick(&["p", "ul"])),
            _ => format!("{} {} {}", c(&mut rng), c(&mut rng), rng.pick(&["p", "a"])),
        };
        let body = match rng.below(6) {
            0 => format!(
                "color: #{:06x}; margin: {}px",
                rng.below(0xFF_FFFF),
                rng.below(20)
            ),
            1 => format!(
                "padding: {}px {}px; background: rgb({}, {}, {})",
                rng.below(12),
                rng.below(12),
                rng.below(256),
                rng.below(256),
                rng.below(256)
            ),
            2 => format!(
                "font-size: {}px; font-weight: {}",
                10 + rng.below(14),
                100 * (1 + rng.below(9))
            ),
            3 => format!(
                "display: {}; width: calc(50% - {}px)",
                rng.pick(&["block", "inline-block", "flex", "inline"]),
                rng.below(40)
            ),
            4 => format!(
                "border: {}px solid #{:03x}; text-align: {}",
                rng.below(4),
                rng.below(0xFFF),
                rng.pick(&["left", "center", "right"])
            ),
            _ => format!("line-height: 1.{}; margin: 0 auto !important", rng.below(9)),
        };
        if i % 41 == 40 {
            let _ = writeln!(
                out,
                "@media (min-width: {}px) {{ {sel} {{ {body} }} }}",
                300 + rng.below(900)
            );
        } else {
            let _ = writeln!(out, "{sel} {{ {body} }}");
        }
    }
    out
}

/// A table of `rows` rows of 8 cells, some spanning columns, with a head.
pub fn table_page(rows: usize) -> String {
    let mut rng = Rng::new(11);
    let mut out = String::from(
        "<!doctype html><style>table{border-collapse:collapse;width:100%} td,th{padding:4px;border:1px solid #888} th{background:#ddd} .n{text-align:right} .w{width:30%}</style><table><thead><tr>",
    );
    for h in 0..8 {
        let _ = write!(out, "<th>Column {h}");
    }
    out.push_str("</thead><tbody>");
    for r in 0..rows {
        out.push_str("<tr>");
        let mut col = 0;
        while col < 8 {
            let span = if col < 6 && rng.below(9) == 0 { 2 } else { 1 };
            let class = if col == 7 {
                " class=n"
            } else if col == 1 {
                " class=w"
            } else {
                ""
            };
            let _ = write!(
                out,
                "<td{class} colspan={span}>{}{}",
                some_words(&mut rng, 1, 5),
                if rng.below(7) == 0 {
                    format!(" {r}")
                } else {
                    String::new()
                }
            );
            col += span;
        }
    }
    out.push_str("</tbody></table>");
    out
}

/// `depth` nested blocks, each with floats and a paragraph beside them.
pub fn nested_floats(depth: usize) -> String {
    let mut rng = Rng::new(23);
    let mut out = String::from(
        "<!doctype html><style>.b{padding:6px 10px;margin:4px 0;border-left:2px solid #99c} .l{float:left;width:60px;height:30px;margin:2px 8px 2px 0;background:#f99} .r{float:right;width:50px;height:40px;margin:2px 0 2px 8px;background:#9f9} .k{clear:both}</style>",
    );
    for d in 0..depth {
        let _ = write!(
            out,
            "<div class=b><div class=l></div><div class=r></div><p>{}</p>",
            words(&mut rng, 18)
        );
        if d % 5 == 4 {
            out.push_str("<div class=k>cleared</div>");
        }
    }
    for _ in 0..depth {
        out.push_str("</div>");
    }
    out
}

/// Flex rows and wrapping flex containers, and grid containers (laid out as
/// blocks by this engine today), with growing, shrinking and fixed items.
pub fn flex_grid_page(sections: usize) -> String {
    let mut rng = Rng::new(31);
    let mut out = String::from(
        "<!doctype html><style>.row{display:flex;gap:8px;margin:6px 0}.wrap{display:flex;flex-wrap:wrap;gap:4px}.col{display:flex;flex-direction:column;height:200px}.g{display:grid;grid-template-columns:1fr 2fr 1fr;gap:6px}.i{flex:1 1 80px;padding:4px;background:#cde}.f{flex:0 0 120px;background:#edc}.s{flex:2 1 0;min-width:0}.cell{padding:3px;background:#dec}</style>",
    );
    for s in 0..sections {
        match s % 4 {
            0 => {
                out.push_str("<div class=row>");
                for _ in 0..5 {
                    let class = rng.pick(&["i", "f", "i s"]);
                    let _ = write!(
                        out,
                        "<div class=\"{class}\">{}</div>",
                        some_words(&mut rng, 2, 8)
                    );
                }
                out.push_str("</div>");
            }
            1 => {
                out.push_str("<div class=wrap>");
                for _ in 0..14 {
                    let _ = write!(
                        out,
                        "<div class=i style=\"flex-basis:{}px\">{}</div>",
                        60 + rng.below(100),
                        some_words(&mut rng, 1, 4)
                    );
                }
                out.push_str("</div>");
            }
            2 => {
                out.push_str("<div class=col>");
                for _ in 0..4 {
                    let _ = write!(
                        out,
                        "<div class=i style=\"flex:{} 1 auto\">{}</div>",
                        1 + rng.below(3),
                        words(&mut rng, 3)
                    );
                }
                out.push_str("</div>");
            }
            _ => {
                out.push_str("<div class=g>");
                for _ in 0..9 {
                    let _ = write!(out, "<div class=cell>{}</div>", some_words(&mut rng, 1, 6));
                }
                out.push_str("</div>");
            }
        }
    }
    out
}

/// Long paragraphs with inline markup, aligned and justified.
pub fn text_page(paragraphs: usize) -> String {
    let mut rng = Rng::new(47);
    let mut out = String::from(
        "<!doctype html><style>p{margin:0 0 10px;line-height:1.4}.j{text-align:justify}.c{text-align:center}.n{white-space:nowrap}</style>",
    );
    for i in 0..paragraphs {
        let class = ["", "j", "c", "j"][i % 4];
        let _ = write!(out, "<p class=\"{class}\">");
        for _ in 0..6 {
            let _ = write!(
                out,
                "{} <b>{}</b> {} <em>{}</em> <a href=#x>{}</a> <span class=n>{}</span> ",
                words(&mut rng, 14),
                words(&mut rng, 2),
                words(&mut rng, 10),
                words(&mut rng, 3),
                words(&mut rng, 2),
                words(&mut rng, 2)
            );
        }
        out.push_str("</p>");
    }
    out
}
