//! Random SVG: documents of shapes, paths and groups whose numbers are
//! chosen to hurt (zero, negative, tiny, huge, not a number, percentages,
//! units), with transforms, viewBoxes and paint properties, gradients,
//! clip paths, `use` and `symbol` (cycles included), dashes and text.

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
    if rng.chance(1, 8) {
        a.push_str(&format!(" id='{}'", ["a", "b", "s", "u"][rng.below(4)]));
    }
    a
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
