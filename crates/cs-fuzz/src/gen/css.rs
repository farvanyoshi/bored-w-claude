//! Random CSS: selectors of every kind, declarations from a table of real
//! properties and plausible values, at-rules, custom properties, var()
//! and calc().

use crate::rng::Rng;

const SIMPLE: &[&str] = &[
    "*",
    "p",
    "div",
    "span",
    "a",
    "li",
    "td",
    "table",
    "body",
    "html",
    "img",
    "input",
    "x-el",
    ".a",
    ".b",
    "#a",
    "#b",
    "[x]",
    "[x=\"1\"]",
    "[x~=a]",
    "[x|=a]",
    "[x^=a]",
    "[x$=a]",
    "[x*=a]",
    "[x=a i]",
    "[x=a s]",
    ":first-child",
    ":last-child",
    ":only-child",
    ":nth-child(2n+1)",
    ":nth-child(odd)",
    ":nth-child(-n+3)",
    ":nth-last-child(2)",
    ":nth-of-type(3n)",
    ":first-of-type",
    ":empty",
    ":root",
    ":hover",
    ":focus",
    ":active",
    ":checked",
    ":disabled",
    ":enabled",
    ":link",
    ":visited",
    ":target",
    ":lang(en)",
    ":not(p)",
    ":not(.a, #b)",
    ":is(p, div)",
    ":where(a)",
    ":has(> b)",
    ":has(+ p)",
    ":nth-child(2 of .a)",
    "::before",
    "::after",
    "::first-line",
    "::first-letter",
    "::marker",
    "::placeholder",
    "::selection",
    ":host",
    ":defined",
    ":is()",
    ":nth-child(n)",
    ":dir(rtl)",
    ":scope",
    "&",
    "*|p",
    "|p",
    "ns|p",
];

const COMB: &[&str] = &[" ", " > ", " + ", " ~ ", ">", "+"];

const PROPS: &[(&str, &[&str])] = &[
    (
        "display",
        &[
            "block",
            "inline",
            "inline-block",
            "flex",
            "inline-flex",
            "grid",
            "none",
            "table",
            "table-row",
            "table-cell",
            "list-item",
            "contents",
            "flow-root",
            "inline-table",
            "table-caption",
            "ruby",
            "-webkit-box",
        ],
    ),
    (
        "position",
        &["static", "relative", "absolute", "fixed", "sticky"],
    ),
    ("float", &["left", "right", "none", "inline-start"]),
    ("clear", &["both", "left", "none"]),
    (
        "width",
        &[
            "L",
            "auto",
            "min-content",
            "max-content",
            "fit-content",
            "fit-content(L)",
        ],
    ),
    ("height", &["L", "auto"]),
    ("min-width", &["L", "auto", "0"]),
    ("max-width", &["L", "none"]),
    ("min-height", &["L"]),
    ("max-height", &["L", "none"]),
    ("margin", &["L", "L L", "L L L L", "auto", "0 auto"]),
    ("padding", &["L", "L L L"]),
    ("margin-left", &["L", "auto"]),
    ("top", &["L", "auto"]),
    ("left", &["L"]),
    ("inset", &["L", "0"]),
    (
        "border",
        &[
            "L solid C",
            "thin dashed",
            "medium double C",
            "L ridge",
            "none",
            "L groove C",
            "L dotted",
            "L inset",
            "L outset",
        ],
    ),
    ("border-width", &["L", "thick"]),
    ("border-radius", &["L", "50%", "L / L"]),
    ("border-collapse", &["collapse", "separate"]),
    ("border-spacing", &["L", "L L"]),
    ("outline", &["L solid C"]),
    ("color", &["C"]),
    (
        "background",
        &[
            "C",
            "url(x.png)",
            "linear-gradient(C, C)",
            "radial-gradient(circle, C 10%, C)",
            "C url(x.png) no-repeat L L / cover",
            "none",
            "repeating-linear-gradient(45deg, C, C L)",
            "conic-gradient(C, C)",
        ],
    ),
    ("background-color", &["C"]),
    ("background-clip", &["content-box", "padding-box", "text"]),
    ("background-size", &["cover", "contain", "L L"]),
    ("opacity", &["0", "0.5", "1", "2", "-1"]),
    (
        "font",
        &[
            "L serif",
            "italic bold L/1.5 'A B', sans-serif",
            "small-caps L monospace",
            "caption",
            "L/L x",
        ],
    ),
    ("font-size", &["L", "larger", "xx-small", "0", "smaller"]),
    ("font-weight", &["bold", "100", "950", "lighter", "1001"]),
    (
        "font-family",
        &["serif", "'DejaVu Sans'", "monospace, x", "\"\""],
    ),
    ("font-style", &["italic", "oblique 10deg"]),
    ("line-height", &["L", "normal", "1.5", "0", "-1"]),
    ("letter-spacing", &["L", "normal"]),
    ("word-spacing", &["L"]),
    (
        "text-align",
        &[
            "left",
            "center",
            "right",
            "justify",
            "start",
            "end",
            "match-parent",
        ],
    ),
    ("text-indent", &["L", "-9999px"]),
    ("text-transform", &["uppercase", "capitalize", "full-width"]),
    (
        "text-decoration",
        &["underline", "line-through C wavy", "none"],
    ),
    ("text-overflow", &["ellipsis", "clip"]),
    (
        "white-space",
        &[
            "pre",
            "nowrap",
            "pre-wrap",
            "pre-line",
            "break-spaces",
            "normal",
        ],
    ),
    ("word-break", &["break-all", "keep-all"]),
    ("overflow-wrap", &["anywhere", "break-word"]),
    (
        "overflow",
        &[
            "hidden",
            "scroll",
            "auto",
            "visible",
            "clip",
            "hidden scroll",
        ],
    ),
    (
        "vertical-align",
        &[
            "top", "middle", "bottom", "baseline", "sub", "super", "L", "text-top",
        ],
    ),
    ("z-index", &["0", "-1", "99999", "auto", "2147483648"]),
    ("visibility", &["hidden", "collapse", "visible"]),
    (
        "content",
        &[
            "'x'",
            "\"\"",
            "counter(c)",
            "attr(x)",
            "none",
            "open-quote",
            "'\\'",
            "url(x.png)",
        ],
    ),
    ("counter-increment", &["c", "c 2", "none"]),
    ("counter-reset", &["c", "c -1"]),
    (
        "list-style",
        &[
            "none",
            "square inside",
            "decimal",
            "upper-roman",
            "'*'",
            "disc outside url(x.png)",
        ],
    ),
    (
        "list-style-type",
        &["lower-greek", "cjk-decimal", "georgian", "none"],
    ),
    ("flex", &["1", "0 0 auto", "1 1 L", "none", "auto"]),
    (
        "flex-direction",
        &["row", "column", "row-reverse", "column-reverse"],
    ),
    ("flex-wrap", &["wrap", "nowrap", "wrap-reverse"]),
    (
        "justify-content",
        &[
            "center",
            "space-between",
            "space-around",
            "flex-end",
            "stretch",
            "space-evenly",
        ],
    ),
    (
        "align-items",
        &["center", "stretch", "baseline", "flex-start", "flex-end"],
    ),
    ("align-self", &["auto", "center", "stretch"]),
    ("order", &["-1", "1", "999999"]),
    ("gap", &["L", "L L"]),
    (
        "grid-template-columns",
        &[
            "1fr 1fr",
            "repeat(3, L)",
            "repeat(auto-fill, minmax(L, 1fr))",
            "L auto",
            "subgrid",
            "none",
            "[a] L [b] 1fr",
        ],
    ),
    ("grid-template-rows", &["L", "auto 1fr"]),
    ("grid-column", &["1 / 3", "span 2", "-1", "a"]),
    ("grid-area", &["1 / 1 / 3 / 3", "a"]),
    ("grid-template-areas", &["'a b' 'c d'", "'a'"]),
    ("table-layout", &["fixed", "auto"]),
    ("caption-side", &["bottom", "top"]),
    ("empty-cells", &["hide"]),
    ("box-sizing", &["border-box", "content-box"]),
    (
        "transform",
        &[
            "rotate(45deg)",
            "scale(2)",
            "translate(L, L)",
            "matrix(1, 0, 0, 1, 0, 0)",
            "none",
            "skewX(10deg)",
        ],
    ),
    (
        "transition",
        &[
            "all 1s",
            "opacity 0s ease-in",
            "width 1s steps(3, jump-none) -1s",
        ],
    ),
    (
        "animation",
        &[
            "a 1s infinite",
            "none",
            "a 1s both, b 1s -0.5s paused",
            "a 0s 1e30 alternate forwards cubic-bezier(0, 9, 1, -9)",
        ],
    ),
    ("container", &["a / inline-size", "a b / size", "none"]),
    ("container-type", &["inline-size", "size", "normal"]),
    ("cursor", &["pointer", "default"]),
    ("direction", &["rtl", "ltr"]),
    ("unicode-bidi", &["bidi-override", "isolate"]),
    ("writing-mode", &["vertical-rl", "horizontal-tb"]),
    ("columns", &["2", "L 3"]),
    (
        "filter",
        &["blur(L)", "none", "drop-shadow(L L C) invert()"],
    ),
    ("box-shadow", &["L L C", "inset 0 0 L C", "none"]),
    ("text-shadow", &["L L L C"]),
    (
        "clip-path",
        &[
            "circle(50%)",
            "none",
            "inset(L round L)",
            "polygon(evenodd, L L, 0 0, L 1px) border-box",
        ],
    ),
    ("object-fit", &["cover", "contain"]),
    ("aspect-ratio", &["1", "16 / 9", "auto 1/1"]),
    ("quotes", &["'«' '»'", "none"]),
    ("tab-size", &["L", "8", "0"]),
    ("hyphens", &["auto"]),
    ("all", &["initial", "unset", "revert", "revert-layer"]),
    (
        "--x",
        &[
            "L",
            "C",
            "foo",
            "",
            "var(--y)",
            "var(--x)",
            "{ a }",
            "1px; color: red",
        ],
    ),
    ("--y", &["var(--x)", "L"]),
    ("-webkit-line-clamp", &["2"]),
    ("zoom", &["2", "50%"]),
    ("float", &["left"]),
];

const LENGTHS: &[&str] = &[
    "0",
    "1px",
    "10px",
    "-10px",
    "100px",
    "1e3px",
    "2em",
    "0.5em",
    "1ex",
    "3ch",
    "1rem",
    "50%",
    "100%",
    "-50%",
    "1vw",
    "100vh",
    "1vmin",
    "1in",
    "1cm",
    "1mm",
    "1pt",
    "1pc",
    "1q",
    "0.1px",
    "99999999px",
    "1e30px",
    "-1e30px",
    "calc(100% - 10px)",
    "calc(1px * 1e308 * 10)",
    "calc(1em + 50% / 3)",
    "calc((1px + 2px) * 3)",
    "calc(1px / 0)",
    "min(10px, 5%)",
    "max(1em, 2px)",
    "clamp(1px, 50%, 10px)",
    "round(up, 1em, 0px)",
    "mod(-5px, 1em)",
    "calc(1px * sin(1e30) + hypot(1px, 2em))",
    "calc(1px * pow(10, 400) - infinity * 1px)",
    "calc(1px * sign(50% - 1em))",
    "10cqw",
    "var(--x)",
    "var(--x, 10px)",
    "var(--nope)",
    "calc(var(--x) + 1px)",
    "env(safe-area-inset-top)",
    "1fr",
    "auto",
    "NaNpx",
    "1px 2px",
];

const COLORS: &[&str] = &[
    "red",
    "transparent",
    "currentcolor",
    "#fff",
    "#00ff0080",
    "#abcd",
    "#12",
    "rgb(1 2 3)",
    "rgba(255, 0, 0, 0.5)",
    "rgb(300, -1, 50%)",
    "hsl(120deg 50% 50%)",
    "hsla(0, 0%, 0%, .3)",
    "hwb(10 20% 30%)",
    "lab(50% 40 59)",
    "oklch(60% 0.15 50)",
    "color(srgb 1 0 0)",
    "color-mix(in srgb, red, blue)",
    "color-mix(in oklch longer hue, currentcolor 0%, C)",
    "oklch(from var(--x) calc(l * 2) c none)",
    "light-dark(red, color(xyz 1e30 -1 none))",
    "rebeccapurple",
    "Canvas",
    "inherit",
    "initial",
    "var(--x)",
    "rgb(from red r g b)",
    "#gggggg",
];

pub fn selector(rng: &mut Rng) -> String {
    let mut s = String::new();
    for i in 0..rng.range(1, 4) {
        if i > 0 {
            s.push_str(rng.pick(COMB));
        }
        for _ in 0..rng.range(1, 3) {
            s.push_str(rng.pick(SIMPLE));
        }
    }
    s
}

fn value(rng: &mut Rng, template: &str) -> String {
    let mut out = String::new();
    for (i, part) in template.split(' ').enumerate() {
        if i > 0 {
            out.push(' ');
        }
        // L and C, alone or inside a function like fit-content(L)
        let mut rest = part;
        while !rest.is_empty() {
            let at = rest.find(['L', 'C']);
            match at {
                Some(k)
                    if !rest[..k].ends_with(|c: char| c.is_ascii_alphabetic())
                        && !rest[k + 1..].starts_with(|c: char| c.is_ascii_alphabetic()) =>
                {
                    out.push_str(&rest[..k]);
                    out.push_str(if &rest[k..k + 1] == "L" {
                        rng.pick(LENGTHS)
                    } else {
                        rng.pick(COLORS)
                    });
                    rest = &rest[k + 1..];
                }
                Some(k) => {
                    out.push_str(&rest[..=k]);
                    rest = &rest[k + 1..];
                }
                None => {
                    out.push_str(rest);
                    rest = "";
                }
            }
        }
    }
    out
}

/// `prop: value; ...`, for a rule or a style attribute.
pub fn declarations(rng: &mut Rng) -> String {
    let mut out = String::new();
    for _ in 0..rng.range(1, 6) {
        let (p, vals) = *rng.pick(PROPS);
        let t = *rng.pick(vals);
        let v = value(rng, t);
        out.push_str(p);
        out.push_str(": ");
        out.push_str(&v);
        match rng.below(12) {
            0 => out.push_str(" !important"),
            1 => out.push_str(rng.pick(&[" inherit", " !ie", ";;", " }", " {", " /* c */", "\\"])),
            _ => {}
        }
        out.push_str("; ");
    }
    out
}

fn rule(rng: &mut Rng, out: &mut String, depth: usize) {
    match rng.below(14) {
        0 if depth > 0 => {
            out.push_str(rng.pick(&[
                "@media (min-width: 100px) { ",
                "@media screen and (max-width: 99999px), print { ",
                "@media not all and (orientation: portrait) { ",
                "@media (prefers-color-scheme: dark) { ",
                "@supports (display: grid) { ",
                "@supports not (x: y) { ",
                "@layer a { ",
                "@layer { ",
                "@container (width > 10px) { ",
                "@container a not (height < 10em) { ",
                "@container style(--x: 1) or (inline-size >= calc(1px + 1cqw)) { ",
                "@scope (.a) to (.b) { ",
                "@scope { ",
                "@media ( { ",
            ]));
            for _ in 0..rng.range(1, 3) {
                rule(rng, out, depth - 1);
            }
            out.push_str("} ");
        }
        1 => out.push_str(rng.pick(&[
            "@import url(x.css); ",
            "@import url(x.css) layer(a.b) supports(display: grid); ",
            "@layer b, a.c, a; ",
            "@charset \"utf-8\"; ",
            "@namespace svg url(http://www.w3.org/2000/svg); ",
            "@font-face { font-family: x; src: url(x.ttf); } ",
            "@keyframes a { from { opacity: 0 } 50% { opacity: .5 } to { opacity: 1 } } ",
            "@keyframes b { to { width: 100px; color: var(--x) } -1% { left: 0 } } ",
            "@page { margin: 1cm } ",
            "@unknown x { y } ",
            "@counter-style c { system: cyclic; symbols: '*'; } ",
            "@property --x { syntax: '<length>'; inherits: false; initial-value: 0px; } ",
        ])),
        2 => {
            // nesting
            out.push_str(&selector(rng));
            out.push_str(" { ");
            out.push_str(&declarations(rng));
            out.push_str("& > p { ");
            out.push_str(&declarations(rng));
            out.push_str("} } ");
        }
        _ => {
            out.push_str(&selector(rng));
            if rng.chance(1, 4) {
                out.push_str(", ");
                out.push_str(&selector(rng));
            }
            out.push_str(" { ");
            out.push_str(&declarations(rng));
            out.push_str("} ");
        }
    }
}

pub fn stylesheet(rng: &mut Rng) -> String {
    let mut out = String::new();
    for _ in 0..rng.range(1, 10) {
        rule(rng, &mut out, 2);
    }
    out
}
