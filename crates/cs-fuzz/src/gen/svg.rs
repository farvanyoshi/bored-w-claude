//! Random SVG: documents of shapes, paths and groups whose numbers are
//! chosen to hurt (zero, negative, tiny, huge, not a number, percentages,
//! units), with transforms, viewBoxes and paint properties, gradients,
//! clip paths, `use` and `symbol` (cycles included), dashes and text;
//! patterns (templates, units, nesting, cycles), masks (units, regions,
//! `mask-type`, self-references), markers (units, `orient`, viewBoxes,
//! overflow, self-references), group opacity and `<image>`.

use crate::rng::Rng;

const NUMS: &[&str] = &[
    "0",
    "1",
    "-1",
    "0.5",
    ".5",
    "-.5",
    "2",
    "10",
    "20",
    "50",
    "100",
    "300",
    "1e2",
    "1e-3",
    "1E+1",
    "1e308",
    "-1e308",
    "1e-308",
    "9999999999999999999999999",
    "1e400",
    "-0",
    "0.000001",
    "65536",
    "2147483648",
    "nan",
    "inf",
    "-inf",
    "1.5.5",
    "-1-2",
    "50%",
    "-10%",
    "1em",
    "2px",
    "1.5mm",
    "3in",
    "10foo",
    "",
    "+",
    "-",
    ".",
    "e5",
];

fn num(rng: &mut Rng) -> String {
    match rng.below(4) {
        0 => rng.pick(NUMS).to_string(),
        1 => format!("{}", rng.range(0, 200) as i32 - 50),
        2 => format!("{}.{}", rng.range(0, 99), rng.range(0, 99)),
        _ => ["1", "5", "10", "25", "40"][rng.below(5)].to_string(),
    }
}

fn sep(rng: &mut Rng) -> &'static str {
    ["", " ", " ", ",", ", ", "\n", "  ,  "][rng.below(7)]
}

pub fn path_data(rng: &mut Rng) -> String {
    const CMDS: &[u8] = b"MmLlHhVvCcSsQqTtAaZz";
    let mut d = String::new();
    if rng.chance(15, 16) {
        d.push_str(if rng.chance(1, 4) { "m" } else { "M" });
        d.push_str(&format!("{} {}", num(rng), num(rng)));
    }
    for _ in 0..rng.range(1, 12) {
        let c = CMDS[rng.below(CMDS.len())];
        d.push(c as char);
        let n = match c.to_ascii_uppercase() {
            b'M' | b'L' | b'T' => 2,
            b'H' | b'V' => 1,
            b'C' => 6,
            b'S' | b'Q' => 4,
            b'A' => 7,
            _ => 0,
        };
        // repeats: implicit commands
        for _ in 0..rng.range(1, 3) {
            for i in 0..n {
                if c.eq_ignore_ascii_case(&b'A') && (i == 3 || i == 4) {
                    // flags, sometimes packed with the next number
                    d.push_str(["0", "1", "2", "10"][rng.below(4)]);
                    if rng.chance(1, 2) {
                        continue;
                    }
                } else {
                    d.push_str(&num(rng));
                }
                d.push_str(sep(rng));
                if i + 1 < n && sep(rng).is_empty() {
                    d.push(' ');
                }
            }
            if n == 0 {
                break;
            }
        }
    }
    d
}

fn transform(rng: &mut Rng) -> String {
    let mut t = String::new();
    for _ in 0..rng.range(1, 4) {
        let f = match rng.below(7) {
            0 => format!("translate({} {})", num(rng), num(rng)),
            1 => format!("scale({})", num(rng)),
            2 => format!("scale({},{})", num(rng), num(rng)),
            3 => format!("rotate({} {} {})", num(rng), num(rng), num(rng)),
            4 => format!("skewX({})", num(rng)),
            5 => format!("skewY({})", num(rng)),
            _ => format!(
                "matrix({} {} {} {} {} {})",
                num(rng),
                num(rng),
                num(rng),
                num(rng),
                num(rng),
                num(rng)
            ),
        };
        t.push_str(&f);
        t.push(' ');
    }
    t
}

fn paint(rng: &mut Rng) -> String {
    let mut a = String::new();
    let colors = [
        "red",
        "none",
        "currentColor",
        "#0f0",
        "rgba(0,0,255,.5)",
        "url(#g)",
        "url(#g) blue",
        "url(#lg)",
        "url(#rg)",
        "url(#t1) red",
        "url(#c)",
        "url(#p)",
        "url(#p) green",
        "url(#pt)",
        "url(#pp) blue",
        "url(#k)",
        "transparent",
        "bogus",
        "inherit",
    ];
    if rng.chance(1, 2) {
        a.push_str(&format!(" fill='{}'", rng.pick(&colors)));
    }
    if rng.chance(1, 2) {
        a.push_str(&format!(" stroke='{}'", rng.pick(&colors)));
    }
    if rng.chance(1, 3) {
        a.push_str(&format!(" stroke-width='{}'", num(rng)));
    }
    if rng.chance(1, 4) {
        a.push_str(&format!(" fill-opacity='{}'", num(rng)));
    }
    if rng.chance(1, 4) {
        a.push_str(&format!(" opacity='{}'", num(rng)));
    }
    if rng.chance(1, 4) {
        a.push_str(&format!(
            " fill-rule='{}'",
            ["evenodd", "nonzero", "x"][rng.below(3)]
        ));
    }
    if rng.chance(1, 4) {
        a.push_str(&format!(
            " stroke-linejoin='{}' stroke-linecap='{}' stroke-miterlimit='{}'",
            ["miter", "round", "bevel", "arcs"][rng.below(4)],
            ["butt", "round", "square"][rng.below(3)],
            num(rng)
        ));
    }
    if rng.chance(1, 8) {
        a.push_str(&format!(
            " style='fill:{};stroke-width:{}px;stroke:{}'",
            rng.pick(&colors),
            num(rng),
            rng.pick(&colors)
        ));
    }
    if rng.chance(1, 3) {
        a.push_str(&format!(" transform='{}'", transform(rng)));
    }
    if rng.chance(1, 5) {
        let d: Vec<String> = (0..rng.range(0, 5)).map(|_| num(rng)).collect();
        a.push_str(&format!(
            " stroke-dasharray='{}' stroke-dashoffset='{}'",
            d.join(sep(rng)),
            num(rng)
        ));
    }
    if rng.chance(1, 6) {
        a.push_str(&format!(
            " clip-path='url(#{})'",
            ["c", "cb", "cc", "g", "missing"][rng.below(5)]
        ));
    }
    if rng.chance(1, 6) {
        a.push_str(&format!(
            " mask='url(#{})'",
            ["k", "ka", "kk", "missing", "c", "p"][rng.below(6)]
        ));
    }
    if rng.chance(1, 6) {
        let m = ["m", "mm", "missing", "k", "none"];
        a.push_str(&match rng.below(3) {
            0 => format!(" marker-start='url(#{})'", rng.pick(&m)),
            1 => format!(
                " marker-mid='url(#{})' marker-end='url(#{})'",
                rng.pick(&m),
                rng.pick(&m)
            ),
            _ => format!(" style='marker: url(#{})'", rng.pick(&m)),
        });
    }
    if rng.chance(1, 8) {
        a.push_str(&format!(" id='{}'", ["a", "b", "s", "u"][rng.below(4)]));
    }
    a
}

/// Patterns, masks and markers: units, templates, nesting and cycles.
fn resources(rng: &mut Rng) -> String {
    let units = |rng: &mut Rng| ["userSpaceOnUse", "objectBoundingBox", "x"][rng.below(3)];
    let mut s = String::new();
    s.push_str(&format!(
        "<pattern id='p' x='{}' y='{}' width='{}' height='{}' patternUnits='{}' \
         patternContentUnits='{}' viewBox='{} {} {} {}' preserveAspectRatio='{}' \
         patternTransform='{}'>{}{}</pattern>",
        num(rng),
        num(rng),
        num(rng),
        num(rng),
        units(rng),
        units(rng),
        num(rng),
        num(rng),
        num(rng),
        num(rng),
        ["none", "xMidYMid slice", "xMaxYMin meet"][rng.below(3)],
        transform(rng),
        shape(rng),
        if rng.chance(1, 3) {
            "<circle r='3' fill='url(#pp)'></circle>"
        } else {
            ""
        }
    ));
    s.push_str(&format!(
        "<pattern id='pt' href='#{}' width='{}' height='{}'></pattern>",
        ["p", "pt", "pp", "lg"][rng.below(4)],
        num(rng),
        num(rng)
    ));
    s.push_str(
        "<pattern id='pp' xlink:href='#pp' width='10' height='10' patternUnits='userSpaceOnUse'>\
         <rect width='5' height='5' fill='url(#p)'></rect></pattern>",
    );
    s.push_str(&format!(
        "<mask id='k' x='{}' y='{}' width='{}' height='{}' maskUnits='{}' \
         maskContentUnits='{}'>{}<g opacity='{}'>{}{}</g></mask>",
        num(rng),
        num(rng),
        num(rng),
        num(rng),
        units(rng),
        units(rng),
        shape(rng),
        num(rng),
        shape(rng),
        shape(rng)
    ));
    s.push_str(&format!(
        "<mask id='ka' style='mask-type: {}'>{}</mask>",
        ["alpha", "luminance", "x"][rng.below(3)],
        shape(rng)
    ));
    s.push_str(
        "<mask id='kk' mask='url(#kk)'><rect width='9' height='9' fill='white' \
         mask='url(#kk)'></rect></mask>",
    );
    s.push_str(&format!(
        "<marker id='m' markerUnits='{}' orient='{}' refX='{}' refY='{}' markerWidth='{}' \
         markerHeight='{}' viewBox='{} {} {} {}' overflow='{}'>{}</marker>",
        ["strokeWidth", "userSpaceOnUse", "x"][rng.below(3)],
        ["auto", "auto-start-reverse", "45", "-1e308", "junk"][rng.below(5)],
        num(rng),
        num(rng),
        num(rng),
        num(rng),
        num(rng),
        num(rng),
        num(rng),
        num(rng),
        ["visible", "hidden", "auto"][rng.below(3)],
        shape(rng)
    ));
    s.push_str(
        "<marker id='mm'><path d='M0 0 L5 5 L0 5' marker-mid='url(#mm)' \
         marker-end='url(#m)'></path></marker>",
    );
    s
}

/// An `<image>` (layout only: nothing is fetched).
fn image(rng: &mut Rng) -> String {
    format!(
        "<image {}='{}' x='{}' y='{}' width='{}' height='{}' preserveAspectRatio='{}' \
         style='image-rendering: {}'{}></image>",
        ["href", "xlink:href"][rng.below(2)],
        ["a.png", "", "#a", "data:image/png;base64,AAAA"][rng.below(4)],
        num(rng),
        num(rng),
        ["auto", "10", "0", "-5", "50%"][rng.below(5)],
        num(rng),
        ["none", "xMidYMid meet", "xMinYMax slice", "junk"][rng.below(4)],
        ["pixelated", "auto", "crisp-edges"][rng.below(3)],
        paint(rng)
    )
}

fn stops(rng: &mut Rng) -> String {
    let mut s = String::new();
    for _ in 0..rng.range(0, 4) {
        s.push_str(&format!(
            "<stop offset='{}' stop-color='{}' stop-opacity='{}'></stop>",
            num(rng),
            ["red", "blue", "currentColor", "bogus", "#0f08"][rng.below(5)],
            num(rng)
        ));
    }
    s
}

/// Paint servers and clip paths (with templates, nesting and cycles).
fn defs(rng: &mut Rng) -> String {
    let units = |rng: &mut Rng| ["userSpaceOnUse", "objectBoundingBox", "x"][rng.below(3)];
    let spread = |rng: &mut Rng| ["pad", "reflect", "repeat"][rng.below(3)];
    let mut s = String::from("<defs>");
    s.push_str(&format!(
        "<linearGradient id='lg' x1='{}' y1='{}' x2='{}' y2='{}' gradientUnits='{}' \
         spreadMethod='{}' gradientTransform='{}' href='#{}'>{}</linearGradient>",
        num(rng),
        num(rng),
        num(rng),
        num(rng),
        units(rng),
        spread(rng),
        transform(rng),
        ["t1", "rg", "lg"][rng.below(3)],
        stops(rng)
    ));
    s.push_str(&format!(
        "<radialGradient id='rg' cx='{}' cy='{}' r='{}' fx='{}' fy='{}' gradientUnits='{}' \
         spreadMethod='{}' xlink:href='#lg'>{}</radialGradient>",
        num(rng),
        num(rng),
        num(rng),
        num(rng),
        num(rng),
        units(rng),
        spread(rng),
        stops(rng)
    ));
    s.push_str(&format!(
        "<linearGradient id='t1' href='#t1'>{}</linearGradient>",
        stops(rng)
    ));
    s.push_str(&format!(
        "<clipPath id='c' clipPathUnits='{}' transform='{}' clip-path='url(#{})'>{}{}</clipPath>",
        units(rng),
        transform(rng),
        ["cb", "c", "none"][rng.below(3)],
        shape(rng),
        if rng.chance(1, 3) {
            "<text x='5' y='20' font-size='20'>Clip</text>"
        } else {
            ""
        }
    ));
    s.push_str(&format!(
        "<clipPath id='cb' clipPathUnits='objectBoundingBox'>{}<use href='#a'></use></clipPath>",
        shape(rng)
    ));
    s.push_str(
        "<clipPath id='cc' clip-path='url(#cc)'><rect width='5' height='5'></rect></clipPath>",
    );
    s.push_str(&format!(
        "<symbol id='s' viewBox='{} {} {} {}' preserveAspectRatio='xMaxYMin slice'>{}</symbol>",
        num(rng),
        num(rng),
        num(rng),
        num(rng),
        shape(rng)
    ));
    if rng.chance(2, 3) {
        s.push_str(&resources(rng));
    }
    s.push_str("</defs>");
    s
}

fn text(rng: &mut Rng) -> String {
    let words = [
        "Hello",
        "  spaced  out ",
        "",
        "\u{5d0}\u{5d1}",
        "a&amp;b",
        "x\ny",
    ];
    let mut s = format!(
        "<text x='{}' y='{}' dx='{} {}' font-size='{}' text-anchor='{}' letter-spacing='{}'{}>{}",
        num(rng),
        num(rng),
        num(rng),
        num(rng),
        num(rng),
        ["start", "middle", "end"][rng.below(3)],
        num(rng),
        paint(rng),
        words[rng.below(words.len())]
    );
    if rng.chance(1, 2) {
        s.push_str(&format!(
            "<tspan x='{} {} {}' dy='{}'{}>{}</tspan>",
            num(rng),
            num(rng),
            num(rng),
            num(rng),
            paint(rng),
            words[rng.below(words.len())]
        ));
    }
    s.push_str("</text>");
    s
}

fn use_el(rng: &mut Rng) -> String {
    format!(
        "<use href='#{}' x='{}' y='{}' width='{}' height='{}'{}></use>",
        ["a", "b", "s", "u", "lg", "missing", ""][rng.below(7)],
        num(rng),
        num(rng),
        num(rng),
        num(rng),
        paint(rng)
    )
}

fn shape(rng: &mut Rng) -> String {
    let p = paint(rng);
    match rng.below(8) {
        0 => format!(
            "<rect x='{}' y='{}' width='{}' height='{}' rx='{}' ry='{}'{p}></rect>",
            num(rng),
            num(rng),
            num(rng),
            num(rng),
            num(rng),
            num(rng)
        ),
        1 => format!(
            "<circle cx='{}' cy='{}' r='{}'{p}></circle>",
            num(rng),
            num(rng),
            num(rng)
        ),
        2 => format!(
            "<ellipse cx='{}' cy='{}' rx='{}' ry='{}'{p}></ellipse>",
            num(rng),
            num(rng),
            num(rng),
            num(rng)
        ),
        3 => format!(
            "<line x1='{}' y1='{}' x2='{}' y2='{}'{p}></line>",
            num(rng),
            num(rng),
            num(rng),
            num(rng)
        ),
        4 | 5 => {
            let tag = if rng.chance(1, 2) {
                "polyline"
            } else {
                "polygon"
            };
            let pts: Vec<String> = (0..rng.range(0, 8)).map(|_| num(rng)).collect();
            format!("<{tag} points='{}'{p}></{tag}>", pts.join(" "))
        }
        _ => format!("<path d='{}'{p}></path>", path_data(rng)),
    }
}

fn group(rng: &mut Rng, depth: usize) -> String {
    let mut s = String::new();
    for _ in 0..rng.range(1, 5) {
        match rng.below(8) {
            0 if depth > 0 => {
                s.push_str(&format!("<g{}>", paint(rng)));
                s.push_str(&group(rng, depth - 1));
                s.push_str("</g>");
            }
            1 if depth > 0 => {
                s.push_str(&format!(
                    "<svg x='{}' y='{}' width='{}' height='{}' viewBox='{} {} {} {}'>",
                    num(rng),
                    num(rng),
                    num(rng),
                    num(rng),
                    num(rng),
                    num(rng),
                    num(rng),
                    num(rng)
                ));
                s.push_str(&group(rng, depth - 1));
                s.push_str("</svg>");
            }
            2 => s.push_str("<defs><rect width='5' height='5'></rect></defs>"),
            3 => s.push_str(&text(rng)),
            4 => s.push_str(&use_el(rng)),
            6 if rng.chance(1, 2) => s.push_str(&image(rng)),
            5 if depth > 0 => {
                s.push_str(&format!("<g id='u'{}>", paint(rng)));
                s.push_str(&group(rng, depth - 1));
                s.push_str(&use_el(rng));
                s.push_str("</g>");
            }
            _ => s.push_str(&shape(rng)),
        }
    }
    s
}

/// A whole `<svg>`, in an HTML page.
pub fn document(rng: &mut Rng) -> String {
    let mut s = String::from("<!DOCTYPE html>");
    if rng.chance(1, 4) {
        s.push_str(
            "<style>svg { color: green } circle, rect { fill: currentColor; stroke-width: 3 } \
             path:nth-child(2n) { fill-rule: evenodd; stroke: black } g > * { opacity: .5 }</style>",
        );
    }
    s.push_str("<body style='margin:0'>");
    for _ in 0..rng.range(1, 2) {
        let mut attrs = String::new();
        if rng.chance(2, 3) {
            attrs.push_str(&format!(" width='{}'", num(rng)));
        }
        if rng.chance(2, 3) {
            attrs.push_str(&format!(" height='{}'", num(rng)));
        }
        if rng.chance(2, 3) {
            attrs.push_str(&format!(
                " viewBox='{}{}{}{}{}{}{}'",
                num(rng),
                sep(rng),
                num(rng),
                sep(rng),
                num(rng),
                sep(rng),
                num(rng)
            ));
        }
        if rng.chance(1, 3) {
            attrs.push_str(&format!(
                " preserveAspectRatio='{}'",
                [
                    "none",
                    "xMinYMin",
                    "xMaxYMax slice",
                    "xMidYMid meet",
                    "defer xMinYMid",
                    "junk"
                ][rng.below(6)]
            ));
        }
        if rng.chance(1, 4) {
            attrs.push_str(" style='overflow:visible;width:50%'");
        }
        attrs.push_str(&paint(rng));
        let d = if rng.chance(1, 2) {
            defs(rng)
        } else {
            String::new()
        };
        s.push_str(&format!(
            "<svg xmlns='http://www.w3.org/2000/svg'{attrs}>{d}{}</svg>",
            group(rng, 3)
        ));
    }
    s
}
