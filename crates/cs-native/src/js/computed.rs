//! `getComputedStyle`: computed (and, where CSSOM asks for it, used) values
//! as CSS text.

use cs_css::effects::{Easing, Filter, StepPosition, TransitionProperty};
use cs_css::grid::{Breadth, GridLine, TrackList, TrackSize};
use cs_css::style::*;
use cs_css::values::{CColor, Calc};
use cs_css::{Color, ComputedStyle, Lp, LpAuto};
use cs_dom::NodeId;
use cs_layout::Fragment;

use crate::page::Page;

/// `NoWrap` → `no-wrap`.
fn kebab(v: impl std::fmt::Debug) -> String {
    let d = format!("{v:?}");
    let mut out = String::new();
    for (i, ch) in d.chars().enumerate() {
        if ch.is_ascii_uppercase() && i > 0 {
            out.push('-');
        }
        out.push(ch.to_ascii_lowercase());
    }
    out
}

fn alignment(v: impl std::fmt::Debug) -> String {
    let v = kebab(v);
    match v.split_once('-') {
        Some((how @ ("safe" | "last"), v)) => format!("{how} {v}"),
        _ => v,
    }
}

/// A number with at most six significant digits, as browsers write them.
pub(super) fn num(v: f32) -> String {
    let v = f64::from(v);
    if v == 0.0 || !v.is_finite() {
        return "0".into();
    }
    let whole = v.abs().log10().floor() as i32 + 1;
    let digits = (6 - whole).clamp(0, 6) as usize;
    let s = format!("{v:.digits$}");
    let s = match s.contains('.') {
        true => s.trim_end_matches('0').trim_end_matches('.'),
        false => &s,
    };
    if s == "-0" { "0" } else { s }.into()
}

fn px(v: f32) -> String {
    num(v) + "px"
}

fn rgb(c: Color) -> String {
    if c.a == 255 {
        format!("rgb({}, {}, {})", c.r, c.g, c.b)
    } else {
        let a = (c.a as f32 / 255.0 * 1000.0).round() / 1000.0;
        format!("rgba({}, {}, {}, {a})", c.r, c.g, c.b)
    }
}

fn ccolor(c: &CColor, cur: Color) -> String {
    match c {
        CColor::Current => rgb(cur),
        CColor::Rgba(c) => rgb(*c),
    }
}

/// `a, b, c` or, with another `sep`, the like.
fn join<T>(v: impl IntoIterator<Item = T>, sep: &str, f: impl Fn(T) -> String) -> String {
    v.into_iter().map(f).collect::<Vec<_>>().join(sep)
}

/// A sum of a percentage and a length, if `c` is one.
fn linear(c: &Calc) -> Option<(f32, f32)> {
    let (at0, at100, at300) = (c.eval(0.0), c.eval(100.0), c.eval(300.0));
    let pct = at100 - at0;
    ((at0 + 3.0 * pct - at300).abs() < 0.01 + at300.abs() * 1e-4).then_some((pct, at0))
}

/// `c` inside of a math function.
fn term(c: &Calc) -> String {
    let two = |a: &Calc, op: &str, b: &Calc| format!("({} {op} {})", term(a), term(b));
    let list = |v: &[Calc]| v.iter().map(term).collect::<Vec<_>>().join(", ");
    match c {
        Calc::Px(v) => px(*v),
        Calc::Pct(v) => num(*v) + "%",
        Calc::Num(v) => num(*v),
        Calc::Add(a, b) => two(a, "+", b),
        Calc::Sub(a, b) => two(a, "-", b),
        Calc::Mul(a, b) => two(a, "*", b),
        Calc::Div(a, b) => two(a, "/", b),
        Calc::Min(v) => format!("min({})", list(v)),
        Calc::Max(v) => format!("max({})", list(v)),
        Calc::Clamp(a, b, c) => format!("clamp({}, {}, {})", term(a), term(b), term(c)),
        Calc::Fn(f, v) => format!("{}({})", kebab(f), list(v)),
    }
}

fn lp(v: &Lp) -> String {
    let c = match v {
        Lp::Px(p) => return px(*p),
        Lp::Pct(p) => return num(*p) + "%",
        Lp::Calc(c) => &**c,
    };
    // `calc()` where a length can't be negative is kept with that limit
    let c = match c {
        Calc::Max(v) => match &v[..] {
            [c, Calc::Px(0.0)] => c,
            _ => c,
        },
        c => c,
    };
    match linear(c) {
        Some((0.0, l)) => px(l),
        Some((pct, 0.0)) => num(pct) + "%",
        Some((pct, l)) => {
            let sign = if l < 0.0 { '-' } else { '+' };
            format!("calc({}% {sign} {})", num(pct), px(l.abs()))
        }
        None => match term(c) {
            s if s.starts_with('(') => "calc".to_string() + &s,
            s => s,
        },
    }
}

fn lp_auto(v: &LpAuto) -> String {
    match v {
        LpAuto::Auto => "auto".into(),
        LpAuto::Lp(l) => lp(l),
    }
}

fn pair(a: String, b: String) -> String {
    if a == b {
        a
    } else {
        a + " " + &b
    }
}

/// Four sides, as short as `margin` may be written.
fn sides(v: [String; 4]) -> String {
    let [t, r, b, l] = v;
    if l != r {
        return [t, r, b, l].join(" ");
    }
    if t != b {
        return [t, r, b].join(" ");
    }
    pair(t, r)
}

fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn secs(v: f32) -> String {
    num(v) + "s"
}

fn easing(e: &Easing) -> String {
    match e {
        Easing::CubicBezier(a, b, c, d) => match (a, b, c, d) {
            (0.25, 0.1, 0.25, 1.0) => "ease".into(),
            (0.42, 0.0, 1.0, 1.0) => "ease-in".into(),
            (0.0, 0.0, 0.58, 1.0) => "ease-out".into(),
            (0.42, 0.0, 0.58, 1.0) => "ease-in-out".into(),
            _ => format!("cubic-bezier({})", join([a, b, c, d], ", ", |v| num(*v))),
        },
        Easing::Steps(n, StepPosition::JumpEnd) => format!("steps({n})"),
        Easing::Steps(n, StepPosition::JumpStart) => format!("steps({n}, start)"),
        Easing::Steps(n, p) => format!("steps({n}, {})", kebab(p)),
        Easing::Linear(p) if p.len() == 2 && p[0] == (0.0, 0.0) && p[1] == (1.0, 1.0) => {
            "linear".into()
        }
        Easing::Linear(p) => format!(
            "linear({})",
            join(p, ", ", |(x, y)| format!("{} {}%", num(*y), num(x * 100.0)))
        ),
    }
}

fn shadow(s: &BoxShadow, cur: Color, spread: bool) -> String {
    let mut out = format!(
        "{} {} {} {}",
        ccolor(&s.color, cur),
        px(s.x),
        px(s.y),
        px(s.blur)
    );
    if spread {
        out += &format!(" {}", px(s.spread));
    }
    if s.inset {
        out += " inset";
    }
    out
}

fn stops(v: &Stops, turn: bool) -> String {
    join(v, ", ", |(c, at)| match at {
        None => rgb(*c),
        Some(StopPos::Frac(f)) if turn => format!("{} {}deg", rgb(*c), num(f * 360.0)),
        Some(StopPos::Frac(f)) => format!("{} {}%", rgb(*c), num(f * 100.0)),
        Some(StopPos::Px(p)) => format!("{} {}", rgb(*c), px(*p)),
    })
}

fn image(v: &BgImage, page: &Page) -> String {
    let gradient = |repeating: bool, kind: &str, head: String, stops: String| {
        let r = if repeating { "repeating-" } else { "" };
        let sep = if head.is_empty() { "" } else { ", " };
        format!("{r}{kind}-gradient({head}{sep}{stops})")
    };
    let at = |p: &(Lp, Lp)| match p {
        (Lp::Pct(50.0), Lp::Pct(50.0)) => String::new(),
        (x, y) => format!("at {} {}", lp(x), lp(y)),
    };
    let words = |v: [String; 3]| {
        let v: Vec<String> = v.into_iter().filter(|s| !s.is_empty()).collect();
        v.join(" ")
    };
    match v {
        BgImage::None => "none".into(),
        BgImage::Url(u) => {
            let full = page.base.join(u).map(|u| u.to_string());
            format!("url({})", quoted(&full.unwrap_or_else(|_| u.clone())))
        }
        BgImage::Linear(g) => {
            let head = match g.corner {
                Some((x, y)) => format!(
                    "to {} {}",
                    if y < 0.0 { "top" } else { "bottom" },
                    if x < 0.0 { "left" } else { "right" }
                ),
                None if g.angle == 180.0 => String::new(),
                None => num(g.angle) + "deg",
            };
            gradient(g.repeating, "linear", head, stops(&g.stops, false))
        }
        BgImage::Radial(g) => {
            let size = match &g.size {
                RadialSize::FarthestCorner => String::new(),
                RadialSize::Explicit(a, _) if g.circle => lp(a),
                RadialSize::Explicit(a, b) => lp(a) + " " + &lp(b),
                s => kebab(s),
            };
            let explicit = matches!(g.size, RadialSize::Explicit(..));
            let shape = if g.circle && !explicit { "circle" } else { "" };
            let head = words([shape.into(), size, at(&g.at)]);
            gradient(g.repeating, "radial", head, stops(&g.stops, false))
        }
        BgImage::Conic(g) => {
            let from = match g.from {
                0.0 => String::new(),
                a => format!("from {}deg", num(a)),
            };
            let head = words([from, at(&g.at), String::new()]);
            gradient(g.repeating, "conic", head, stops(&g.stops, true))
        }
    }
}

fn filters(v: &[Filter], cur: Color) -> String {
    if v.is_empty() {
        return "none".into();
    }
    join(v, " ", |f| match f {
        Filter::Blur(v) => format!("blur({})", px(*v)),
        Filter::Brightness(v) => format!("brightness({})", num(*v)),
        Filter::Contrast(v) => format!("contrast({})", num(*v)),
        Filter::Grayscale(v) => format!("grayscale({})", num(*v)),
        Filter::HueRotate(v) => format!("hue-rotate({}deg)", num(*v)),
        Filter::Invert(v) => format!("invert({})", num(*v)),
        Filter::Opacity(v) => format!("opacity({})", num(*v)),
        Filter::Saturate(v) => format!("saturate({})", num(*v)),
        Filter::Sepia(v) => format!("sepia({})", num(*v)),
        Filter::DropShadow(s) => format!("drop-shadow({})", shadow(s, cur, false)),
        Filter::Url(id) => format!("url({})", quoted(&format!("#{id}"))),
    })
}

fn breadth(b: &Breadth) -> String {
    match b {
        Breadth::Lp(l) => lp(l),
        Breadth::Fr(f) => num(*f) + "fr",
        Breadth::FitContent(l) => format!("fit-content({})", lp(l)),
        b => kebab(b),
    }
}

fn track(t: &TrackSize) -> String {
    match (&t.min, &t.max) {
        (a, b) if a == b => breadth(a),
        (Breadth::Auto, b @ (Breadth::Fr(_) | Breadth::FitContent(_))) => breadth(b),
        (a, b) => format!("minmax({}, {})", breadth(a), breadth(b)),
    }
}

fn tracks(v: &Option<std::sync::Arc<Vec<TrackSize>>>) -> String {
    v.as_ref()
        .map_or("auto".into(), |v| join(v.iter(), " ", track))
}

/// Tracks with the names of the lines around them (which may be fewer).
fn with_names(tracks: impl Iterator<Item = String>, names: &[Vec<String>]) -> String {
    let mut out = Vec::new();
    let line = |i: usize, out: &mut Vec<String>| {
        if let Some(n) = names.get(i).filter(|n| !n.is_empty()) {
            out.push(format!("[{}]", n.join(" ")));
        }
    };
    let mut n = 0;
    for t in tracks {
        line(n, &mut out);
        out.push(t);
        n += 1;
    }
    line(n, &mut out);
    out.join(" ")
}

/// A `grid-template-*` that no box gives sizes to.
fn template(v: Option<&TrackList>) -> String {
    let Some(l) = v else { return "none".into() };
    if let Some(s) = &l.subgrid {
        let all = |v: &[Vec<String>]| join(v, " ", |n| format!("[{}]", n.join(" ")));
        let mut parts = vec!["subgrid".to_string()];
        let (head, tail) = match &s.auto {
            Some((at, _)) => s.names.split_at(*at),
            None => (&s.names[..], &[][..]),
        };
        parts.push(all(head));
        if let Some((_, rep)) = &s.auto {
            parts.push(format!("repeat(auto-fill, {})", all(rep)));
        }
        parts.push(all(tail));
        parts.retain(|p| !p.is_empty());
        return parts.join(" ");
    }
    let Some(a) = &l.auto else {
        return with_names(l.tracks.iter().map(track), &l.names);
    };
    let named = |n: &[String]| match n {
        [] => String::new(),
        n => format!("[{}]", n.join(" ")),
    };
    let names = |r: std::ops::Range<usize>| -> Vec<Vec<String>> {
        r.map(|i| match i == a.at {
            true => Vec::new(), // see `before` and `after`
            false => l.names.get(i).cloned().unwrap_or_default(),
        })
        .collect()
    };
    let parts = [
        with_names(l.tracks[..a.at].iter().map(track), &names(0..a.at + 1)),
        named(&a.before),
        format!(
            "repeat({}, {})",
            if a.fit { "auto-fit" } else { "auto-fill" },
            with_names(a.tracks.iter().map(track), &a.names)
        ),
        named(&a.after),
        with_names(
            l.tracks[a.at..].iter().map(track),
            &names(a.at..l.tracks.len() + 1),
        ),
    ];
    let parts: Vec<&str> = parts
        .iter()
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .collect();
    parts.join(" ")
}

fn grid_line(l: &GridLine) -> String {
    let with = |n: String, name: &Option<String>| match name {
        Some(name) => format!("{n} {name}"),
        None => n,
    };
    match l {
        GridLine::Auto => "auto".into(),
        GridLine::Name(n) => n.clone(),
        GridLine::Line { n, name } => with(n.to_string(), name),
        GridLine::Span {
            n: 1,
            name: Some(n),
        } => format!("span {n}"),
        GridLine::Span { n, name } => format!("span {}", with(n.to_string(), name)),
    }
}

/// `a / b / …` without what the shorthand fills in by itself.
fn grid_lines(v: &[&GridLine]) -> String {
    let mut n = v.len();
    // the end repeats a name given for the start, and is else `auto`
    while n > 1 {
        let start = if n > 2 { v[n - 3] } else { v[0] };
        let filled = match start {
            GridLine::Name(_) => v[n - 1] == start,
            _ => *v[n - 1] == GridLine::Auto,
        };
        if !filled {
            break;
        }
        n -= 1;
    }
    join(&v[..n], " / ", |l| grid_line(l))
}

/// What a value is read from.
pub(super) struct Source<'a> {
    pub page: &'a Page,
    pub cs: &'a ComputedStyle,
    pub node: NodeId,
    /// The element's box, when `needs_layout` asked for one and it has one.
    pub frag: Option<&'a Fragment>,
    /// The size of the viewport.
    pub view: (f32, f32),
}

/// Does the value of `prop` depend on the layout?
pub(super) fn needs_layout(cs: &ComputedStyle, prop: &str) -> bool {
    let unsure = |l: &LpAuto| !matches!(l, LpAuto::Lp(Lp::Px(_)));
    match prop {
        "width" | "height" | "inline-size" | "block-size" | "transform-origin" => true,
        "transform" => !cs.transform.list.is_empty(),
        "grid" | "grid-template" | "grid-template-columns" | "grid-template-rows" => {
            matches!(cs.display, Display::Grid | Display::InlineGrid)
        }
        "top" | "right" | "bottom" | "left" | "inset" => {
            cs.position != Position::Static && cs.inset.iter().any(unsure)
        }
        p if p.starts_with("margin") => cs.margin.iter().any(unsure),
        p if p.starts_with("padding") => cs.padding.iter().any(|l| !matches!(l, Lp::Px(_))),
        _ => false,
    }
}

const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];

impl Source<'_> {
    /// The box of the nearest ancestor with one that `ok` accepts: its
    /// border box, borders and padding.
    fn outer(&self, ok: impl Fn(&ComputedStyle) -> bool) -> Option<&Fragment> {
        let p = self.page;
        let styles = p.styles.as_ref()?;
        let mut at = p.doc.flat_parent(self.node);
        while let Some(n) = at {
            if styles.get(n).is_some_and(|s| ok(s)) {
                if let Some(f) = p.known_box(n) {
                    return Some(f);
                }
            }
            at = p.doc.flat_parent(n);
        }
        None
    }

    /// The content box (or for absolute boxes the padding box) that
    /// percentages refer to: x, y, width, height.
    fn containing(&self) -> Option<[f32; 4]> {
        let abs = match self.cs.position {
            Position::Fixed => {
                let (w, h) = self.view;
                return Some([0.0, 0.0, w, h]);
            }
            p => p == Position::Absolute,
        };
        let f = self.outer(|s| !abs || s.position != Position::Static || s.transform.is_set())?;
        let (b, r) = (f.border, f.rect);
        let p = if abs { [0.0; 4] } else { f.padding };
        Some([
            r.x + b[3] + p[3],
            r.y + b[0] + p[0],
            r.w - b[1] - b[3] - p[1] - p[3],
            r.h - b[0] - b[2] - p[0] - p[2],
        ])
    }

    fn margin(&self, i: usize) -> String {
        let v = &self.cs.margin[i];
        let Some(f) = self.frag else {
            return lp_auto(v);
        };
        match v {
            LpAuto::Lp(Lp::Px(p)) => px(*p),
            LpAuto::Lp(l) => self
                .containing()
                .map_or_else(|| lp(l), |c| px(l.resolve(c[2]))),
            LpAuto::Auto => {
                let Some([x, y, w, h]) = self.containing() else {
                    return "0px".into();
                };
                let r = f.rect;
                let room = match i {
                    1 => x + w - r.x - r.w,
                    3 => r.x - x,
                    // only flex items and absolute boxes get any
                    _ if self.in_flow() => 0.0,
                    0 => r.y - y,
                    _ => y + h - r.y - r.h,
                };
                px(room.max(0.0))
            }
        }
    }

    /// Is the box a block among blocks?
    fn in_flow(&self) -> bool {
        let p = self.page;
        let parent = p.doc.flat_parent(self.node);
        let parent = parent.and_then(|n| p.styles.as_ref()?.get(n));
        !matches!(self.cs.position, Position::Absolute | Position::Fixed)
            && !parent.is_some_and(|s| {
                use Display::*;
                matches!(s.display, Flex | InlineFlex | Grid | InlineGrid)
            })
    }

    fn padding(&self, i: usize) -> String {
        match (&self.cs.padding[i], self.frag) {
            (Lp::Px(p), _) => px(*p),
            (_, Some(f)) => px(f.padding[i]),
            (l, None) => lp(l),
        }
    }

    fn inset(&self, i: usize) -> String {
        let cs = self.cs;
        let own = match &cs.inset[i] {
            LpAuto::Lp(Lp::Px(p)) => return px(*p),
            LpAuto::Lp(l) => Some(l),
            LpAuto::Auto => None,
        };
        let (Some(f), Some([x, y, w, h])) = (
            self.frag.filter(|_| cs.position != Position::Static),
            self.containing(),
        ) else {
            return lp_auto(&cs.inset[i]);
        };
        let along = if i % 2 == 1 { w } else { h };
        if let Some(l) = own {
            return px(l.resolve(along));
        }
        if matches!(cs.position, Position::Relative) {
            // the opposite side moves it
            return match &cs.inset[(i + 2) % 4] {
                LpAuto::Lp(l) => px(-l.resolve(along)),
                LpAuto::Auto => "0px".into(),
            };
        }
        if cs.position == Position::Sticky {
            return "auto".into();
        }
        let m = |i: usize| match &cs.margin[i] {
            LpAuto::Lp(l) => l.resolve(w),
            LpAuto::Auto => 0.0,
        };
        let r = f.rect;
        px(match i {
            0 => r.y - y - m(0),
            1 => x + w - r.x - r.w - m(1),
            2 => y + h - r.y - r.h - m(2),
            _ => r.x - x - m(3),
        })
    }

    fn size(&self, height: bool) -> String {
        let cs = self.cs;
        let Some(f) = self.frag else {
            return lp_auto(if height { &cs.height } else { &cs.width });
        };
        let (full, a, b) = if height {
            (f.rect.h, 0, 2)
        } else {
            (f.rect.w, 3, 1)
        };
        let v = if cs.border_box {
            full
        } else {
            full - f.border[a] - f.border[b] - f.padding[a] - f.padding[b]
        };
        px(v.max(0.0))
    }

    /// `min-width` and `min-height`: `auto` only means something to flex and
    /// grid items.
    fn min_size(&self, v: &LpAuto, kw: Option<SizeKw>) -> String {
        match (kw, v) {
            (Some(k), _) => kebab(k),
            (_, LpAuto::Auto) if self.frag.is_none() && self.in_flow() => "0px".into(),
            (_, v) => lp_auto(v),
        }
    }

    fn grid_template(&self, rows: bool) -> String {
        let g = self.cs.grid.as_deref();
        let list = g.and_then(|g| {
            if rows {
                g.template_rows.as_deref()
            } else {
                g.template_columns.as_deref()
            }
        });
        let used = self.frag.and_then(|f| f.grid.as_deref());
        match (used, list) {
            // (what a subgrid's tracks measure is not said)
            (_, Some(l)) if l.subgrid.is_some() => template(list),
            (Some(u), _) => {
                let (sizes, first) = &u[rows as usize];
                if sizes.is_empty() {
                    return "none".into();
                }
                // Missing: the names of lines around repeated tracks.
                let plain = list.filter(|l| l.auto.is_none());
                let mut names = vec![Vec::new(); *first];
                names.extend(plain.map(|l| l.names.clone()).unwrap_or_default());
                with_names(sizes.iter().map(|v| px(*v)), &names)
            }
            (None, _) => template(list),
        }
    }

    fn border_side(&self, i: usize) -> String {
        ["width", "style", "color"]
            .map(|p| self.get(&format!("border-{}-{p}", SIDES[i])))
            .join(" ")
    }

    /// The value of `prop`; "" for one that is not known.
    pub fn get(&self, prop: &str) -> String {
        let cs = self.cs;
        let g = cs.grid.as_deref().unwrap_or(&cs_css::grid::GRID_INITIAL);
        let c = cs
            .columns
            .as_deref()
            .unwrap_or(&cs_css::columns::COLUMNS_INITIAL);
        let side = |pre: &str, post: &str| -> Option<usize> {
            let s = prop.strip_prefix(pre)?.strip_suffix(post)?;
            let s = match s {
                "block-start" => "top",
                "block-end" => "bottom",
                "inline-start" => SIDES[cs.start()],
                "inline-end" => SIDES[cs.end()],
                s => s,
            };
            SIDES.iter().position(|x| *x == s)
        };
        let two = |a: &str, b: &str| pair(self.get(a), self.get(b));
        let spaced = |v: &[&str]| join(v, " ", |p| self.get(p));
        let or_auto = |v: Option<String>| v.unwrap_or_else(|| "auto".into());
        let on = |b: bool, yes: &str, no: &str| if b { yes } else { no }.to_string();
        let position = |p: &(Lp, Lp)| lp(&p.0) + " " + &lp(&p.1);
        let bg_box = |b: BgBox| kebab(b) + "-box";
        let id = |v: &Option<std::sync::Arc<str>>| match v {
            Some(id) => format!("url({})", quoted(&format!("#{id}"))),
            None => "none".into(),
        };
        let svg = |p: &SvgPaint| match p {
            SvgPaint::None => "none".into(),
            SvgPaint::Current => rgb(cs.color),
            SvgPaint::Color(c) => rgb(*c),
            SvgPaint::Url(u) => format!("url({})", quoted(&format!("#{}", u.id))),
        };
        let motion = |part: &dyn Fn(&cs_css::effects::Motion) -> Vec<String>, initial: &str| {
            let v = cs.motion.as_deref().map(part).unwrap_or_default();
            if v.is_empty() {
                initial.to_string()
            } else {
                v.join(", ")
            }
        };
        match prop {
            "display" => match cs.display {
                _ if cs.webkit_box && cs.line_clamp.is_none() => on(
                    cs.display.is_inline_level(),
                    "-webkit-inline-box",
                    "-webkit-box",
                ),
                Display::BlockMath => "block math".into(),
                d => kebab(d),
            },
            "position" => kebab(cs.position),
            "float" => kebab(cs.float),
            "clear" => kebab(cs.clear),
            "visibility" => on(cs.visible, "visible", "hidden"),
            "opacity" => num(cs.opacity),
            "color" => rgb(cs.color),
            "z-index" => or_auto(cs.z_index.map(|z| z.to_string())),
            "overflow" => two("overflow-x", "overflow-y"),
            "overflow-x" => kebab(cs.overflow_x),
            "overflow-y" => kebab(cs.overflow_y),
            "cursor" => or_auto(Some(cs.cursor.clone()).filter(|c| !c.is_empty())),
            "user-select" | "-webkit-user-select" => kebab(cs.user_select),
            "pointer-events" => on(cs.pointer_events, "auto", "none"),
            "box-sizing" => on(cs.border_box, "border-box", "content-box"),
            "appearance" => on(cs.appearance, "auto", "none"),
            "object-fit" => kebab(cs.object_fit),
            "object-position" => position(&cs.object_position),
            "aspect-ratio" => or_auto(cs.aspect_ratio.map(|r| num(r) + " / 1")),
            "isolation" => on(cs.isolate, "isolate", "auto"),
            "mix-blend-mode" => cs.mix_blend_mode.name().into(),
            "direction" => on(cs.rtl, "rtl", "ltr"),
            "unicode-bidi" => match cs.unicode_bidi {
                cs_css::direction::UnicodeBidi::Override => "bidi-override".into(),
                b => kebab(b),
            },

            // backgrounds
            "background-color" => ccolor(&cs.background_color, cs.color),
            "background-image" => image(&cs.background_image, self.page),
            "background-repeat" => match cs.background_repeat {
                BgRepeat::RepeatX => "repeat-x".into(),
                BgRepeat::RepeatY => "repeat-y".into(),
                r => kebab(r),
            },
            "background-position" => position(&cs.background_position),
            "background-position-x" => lp(&cs.background_position.0),
            "background-position-y" => lp(&cs.background_position.1),
            "background-size" => match &cs.background_size {
                BgSize::Explicit(w, LpAuto::Auto) => lp_auto(w),
                BgSize::Explicit(w, h) => lp_auto(w) + " " + &lp_auto(h),
                s => kebab(s),
            },
            "background-clip" => bg_box(cs.background_clip),
            "background-origin" => bg_box(cs.background_origin),
            "background-attachment" => "scroll".into(),
            "background" => {
                spaced(&[
                    "background-color",
                    "background-image",
                    "background-repeat",
                    "background-attachment",
                    "background-position",
                ]) + " / "
                    + &spaced(&["background-size", "background-origin", "background-clip"])
            }

            // text
            "font-size" => px(cs.font_size),
            "font-family" => join(cs.font_family.iter(), ", ", |f| {
                if f.contains(' ') {
                    quoted(f)
                } else {
                    f.clone()
                }
            }),
            "font-weight" => cs.font_weight.to_string(),
            "font-style" => on(cs.italic, "italic", "normal"),
            "font-variant" => on(cs.small_caps, "small-caps", "normal"),
            "font-stretch" => "100%".into(),
            "font" => {
                let mut out = String::new();
                for (p, initial) in [
                    ("font-style", "normal"),
                    ("font-variant", "normal"),
                    ("font-weight", "400"),
                ] {
                    let v = self.get(p);
                    if v != initial {
                        out += &(v + " ");
                    }
                }
                out += &px(cs.font_size);
                if cs.line_height != LineHeight::Normal {
                    out += &(" / ".to_string() + &self.get("line-height"));
                }
                out + " " + &self.get("font-family")
            }
            "line-height" => match cs.line_height {
                LineHeight::Normal => "normal".into(),
                LineHeight::Number(n) => px(n * cs.font_size),
                LineHeight::Px(p) => px(p),
            },
            "text-align" => match (cs.align_logical, cs.text_align) {
                (Some(end), _) => on(end, "end", "start"),
                (_, TextAlign::WebkitLeft | TextAlign::WebkitRight | TextAlign::WebkitCenter) => {
                    "-".to_string() + &kebab(cs.text_align)
                }
                (_, a) => kebab(a),
            },
            "white-space" => kebab(cs.white_space),
            "text-transform" => kebab(cs.text_transform),
            "text-indent" => lp(&cs.text_indent),
            "text-overflow" => on(cs.text_overflow_ellipsis, "ellipsis", "clip"),
            "text-shadow" if cs.text_shadow.is_empty() => "none".into(),
            "text-shadow" => join(cs.text_shadow.iter(), ", ", |s| {
                let c = ccolor(&s.color, cs.color);
                format!("{c} {} {} {}", px(s.x), px(s.y), px(s.blur))
            }),
            "text-decoration-line" => {
                let d = &cs.text_decoration;
                let v = [
                    (d.underline, "underline"),
                    (d.overline, "overline"),
                    (d.line_through, "line-through"),
                ];
                let v: Vec<&str> = v.iter().filter(|v| v.0).map(|v| v.1).collect();
                if v.is_empty() {
                    "none".into()
                } else {
                    v.join(" ")
                }
            }
            "text-decoration-style" => kebab(cs.text_decoration.style),
            "text-decoration-color" => ccolor(&cs.text_decoration.color, cs.color),
            "text-decoration-thickness" => or_auto(cs.text_decoration.thickness.as_ref().map(lp)),
            "text-decoration" => {
                let mut out = self.get("text-decoration-line");
                if cs.text_decoration.style != DecoStyle::Solid {
                    out += &(" ".to_string() + &kebab(cs.text_decoration.style));
                }
                if cs.text_decoration.color != CColor::Current {
                    out += &(" ".to_string() + &self.get("text-decoration-color"));
                }
                out
            }
            "letter-spacing" if cs.letter_spacing == 0.0 => "normal".into(),
            "letter-spacing" => px(cs.letter_spacing),
            "word-spacing" => px(cs.word_spacing),
            "word-break" => kebab(cs.breaking.words),
            "overflow-wrap" | "word-wrap" => kebab(cs.breaking.overflow),
            "hyphens" => on(cs.breaking.no_hyphens, "none", "manual"),
            "baseline-source" => match cs.last_baseline {
                None => "auto",
                Some(last) => ["first", "last"][usize::from(last)],
            }
            .into(),
            "vertical-align" => match &cs.vertical_align {
                VerticalAlign::Length(l) => lp(l),
                v => kebab(v),
            },
            "list-style-type" => match &cs.list_style_type {
                ListStyleType::Str(s) => quoted(s),
                t => kebab(t),
            },
            "list-style-position" => on(cs.list_style_inside, "inside", "outside"),
            "writing-mode" => "horizontal-tb".into(),

            // boxes
            "width" | "inline-size" => self.size(false),
            "height" | "block-size" => self.size(true),
            "min-width" | "min-inline-size" => self.min_size(&cs.min_width, cs.width_kw.min),
            "min-height" | "min-block-size" => self.min_size(&cs.min_height, None),
            "max-width" | "max-inline-size" => match (cs.width_kw.max, &cs.max_width) {
                (Some(k), _) => kebab(k),
                (_, Some(l)) => lp(l),
                _ => "none".into(),
            },
            "max-height" | "max-block-size" => cs.max_height.as_ref().map_or("none".into(), lp),
            "top" | "right" | "bottom" | "left" => self.inset(side("", "").unwrap_or(0)),
            "inset" => sides([0, 1, 2, 3].map(|i| self.inset(i))),
            "margin" => sides([0, 1, 2, 3].map(|i| self.margin(i))),
            "padding" => sides([0, 1, 2, 3].map(|i| self.padding(i))),
            "margin-block" => two("margin-top", "margin-bottom"),
            "margin-inline" => two("margin-inline-start", "margin-inline-end"),
            "padding-block" => two("padding-top", "padding-bottom"),
            "padding-inline" => two("padding-inline-start", "padding-inline-end"),
            "border-width" => sides(cs.border_width.map(px)),
            "border-style" => sides(cs.border_style.map(kebab)),
            "border-color" => sides([0, 1, 2, 3].map(|i| ccolor(&cs.border_color[i], cs.color))),
            "border" => {
                let all = [0, 1, 2, 3].map(|i| self.border_side(i));
                if all.iter().all(|s| *s == all[0]) {
                    all[0].clone()
                } else {
                    String::new()
                }
            }
            "border-collapse" => on(cs.border_collapse, "collapse", "separate"),
            "border-spacing" => format!("{} {}", px(cs.border_spacing.0), px(cs.border_spacing.1)),
            "border-radius" => {
                let x = sides([0, 1, 2, 3].map(|i| lp(&cs.border_radius[i])));
                let y = sides([0, 1, 2, 3].map(|i| lp(&cs.border_radius_y[i])));
                if x == y {
                    x
                } else {
                    x + " / " + &y
                }
            }
            "border-top-left-radius"
            | "border-top-right-radius"
            | "border-bottom-right-radius"
            | "border-bottom-left-radius" => {
                let i = match (prop.contains("top"), prop.contains("left")) {
                    (true, true) => 0,
                    (true, false) => 1,
                    (false, false) => 2,
                    (false, true) => 3,
                };
                pair(lp(&cs.border_radius[i]), lp(&cs.border_radius_y[i]))
            }
            "box-shadow" if cs.box_shadow.is_empty() => "none".into(),
            "box-shadow" => join(cs.box_shadow.iter(), ", ", |s| shadow(s, cs.color, true)),
            "outline-width" => px(if cs.outline_style.visible() {
                cs.outline_width
            } else {
                0.0
            }),
            "outline-style" => kebab(cs.outline_style),
            "outline-color" => ccolor(&cs.outline_color, cs.color),
            "outline-offset" => px(cs.outline_offset),
            "outline" => spaced(&["outline-color", "outline-style", "outline-width"]),
            "table-layout" => on(cs.table_layout_fixed, "fixed", "auto"),
            "caption-side" => on(cs.caption_bottom, "bottom", "top"),

            // flex and grid
            "flex-direction" => kebab(cs.flex_direction),
            "flex-wrap" => match cs.flex_wrap {
                FlexWrap::NoWrap => "nowrap".into(),
                w => kebab(w),
            },
            "flex-flow" => match (cs.flex_direction, cs.flex_wrap) {
                (d, FlexWrap::NoWrap) => kebab(d),
                (FlexDirection::Row, w) => kebab(w),
                (d, w) => kebab(d) + " " + &kebab(w),
            },
            "flex-grow" => num(cs.flex_grow),
            "flex-shrink" => num(cs.flex_shrink),
            "flex-basis" => lp_auto(&cs.flex_basis),
            "flex" => spaced(&["flex-grow", "flex-shrink", "flex-basis"]),
            "order" => cs.order.to_string(),
            "justify-content" => alignment(cs.justify_content),
            "align-content" => alignment(cs.align_content),
            "align-items" => alignment(cs.align_items),
            "align-self" => alignment(cs.align_self),
            "justify-items" => alignment(cs.justify_items),
            "justify-self" => alignment(cs.justify_self),
            "place-content" => two("align-content", "justify-content"),
            "place-items" => two("align-items", "justify-items"),
            "place-self" => two("align-self", "justify-self"),
            "row-gap" if cs.row_gap_normal => "normal".into(),
            "row-gap" => lp(&cs.row_gap),
            "column-gap" if cs.column_gap_normal => "normal".into(),
            "column-gap" => lp(&cs.column_gap),
            "gap" | "grid-gap" => two("row-gap", "column-gap"),
            "grid-template-columns" => self.grid_template(false),
            "grid-template-rows" => self.grid_template(true),
            "grid-template-areas" => match &g.areas {
                None => "none".into(),
                Some(a) => join(0..a.rows, " ", |r| {
                    let cell = |c: usize| {
                        let at = |v: &&(usize, usize, usize, usize)| {
                            (v.0..v.1).contains(&r) && (v.2..v.3).contains(&c)
                        };
                        let named = a.areas.iter().find(|(_, v)| at(v));
                        named.map_or(".".to_string(), |(n, _)| n.clone())
                    };
                    quoted(&join(0..a.cols, " ", cell))
                }),
            },
            "grid-template" => {
                let (rows, cols) = (self.grid_template(true), self.grid_template(false));
                match (rows == cols && rows == "none", g.areas.is_some()) {
                    (_, true) => String::new(),
                    (true, _) => "none".into(),
                    _ => format!("{rows} / {cols}"),
                }
            }
            "grid-auto-columns" => tracks(&g.auto_columns),
            "grid-auto-rows" => tracks(&g.auto_rows),
            "grid-auto-flow" => match (g.flow_column, g.dense) {
                (false, false) => "row".into(),
                (true, false) => "column".into(),
                (false, true) => "dense".into(),
                (true, true) => "column dense".into(),
            },
            "grid-row-start" => grid_line(&g.row_start),
            "grid-row-end" => grid_line(&g.row_end),
            "grid-column-start" => grid_line(&g.column_start),
            "grid-column-end" => grid_line(&g.column_end),
            "grid-row" => grid_lines(&[&g.row_start, &g.row_end]),
            "grid-column" => grid_lines(&[&g.column_start, &g.column_end]),
            "grid-area" => grid_lines(&[&g.row_start, &g.column_start, &g.row_end, &g.column_end]),
            "column-count" => or_auto(c.count.map(|n| n.to_string())),
            "column-width" => or_auto(c.width.map(px)),
            "columns" => match (c.width, c.count) {
                (Some(w), None) => px(w),
                (w, n) => pair(or_auto(w.map(px)), or_auto(n.map(|n| n.to_string()))),
            },
            "column-fill" => on(c.fill_auto, "auto", "balance"),
            "column-span" => on(c.span_all, "all", "none"),
            "column-rule-width" => px(if c.rule_style.visible() {
                c.rule_width
            } else {
                0.0
            }),
            "column-rule-style" => kebab(c.rule_style),
            "column-rule-color" => ccolor(&c.rule_color, cs.color),
            "break-before" => on(c.break_before, "column", "auto"),
            "break-after" => on(c.break_after, "column", "auto"),
            "break-inside" => on(c.avoid_inside, "avoid", "auto"),
            "container-type" => kebab(cs.container_type),
            "container-name" => match &cs.container_names {
                Some(names) => names.join(" "),
                None => "none".into(),
            },

            // effects
            "transform" if cs.transform.list.is_empty() => "none".into(),
            "transform" => {
                let (w, h) = self.frag.map_or((0.0, 0.0), |f| (f.rect.w, f.rect.h));
                let m = cs.transform.list.iter();
                let m = m.fold(cs_css::transform::Mat::IDENTITY, |m, op| {
                    m.mul(&op.matrix(w, h))
                });
                format!(
                    "matrix({})",
                    join([m.a, m.b, m.c, m.d, m.e, m.f], ", ", num)
                )
            }
            "transform-origin" => {
                let o = &cs.transform.origin;
                match self.frag {
                    Some(f) => px(o.0.resolve(f.rect.w)) + " " + &px(o.1.resolve(f.rect.h)),
                    None => position(o),
                }
            }
            "translate" => match &cs.transform.translate {
                None => "none".into(),
                Some((x, Lp::Px(0.0))) => lp(x),
                Some(p) => position(p),
            },
            "rotate" => cs
                .transform
                .rotate
                .map_or("none".into(), |r| num(r.to_degrees()) + "deg"),
            "scale" => cs
                .transform
                .scale
                .map_or("none".into(), |(x, y)| pair(num(x), num(y))),
            "filter" => filters(&cs.filter, cs.color),
            "backdrop-filter" => filters(&cs.backdrop_filter, cs.color),
            "clip-path" if cs.clip_path.is_some() => id(&cs.clip_path),
            "clip-path" if cs.clip_shape.is_none() => "none".into(),
            "fill" => svg(&cs.fill),
            "stroke" => svg(&cs.stroke),
            "stroke-width" => px(cs.stroke_width),

            // motion
            "transition-property" => motion(
                &|m| {
                    m.t_properties
                        .iter()
                        .map(|p| match p {
                            TransitionProperty::Name(n) => n.to_string(),
                            p => kebab(p),
                        })
                        .collect()
                },
                "all",
            ),
            "transition-duration" => {
                motion(&|m| m.t_durations.iter().map(|v| secs(*v)).collect(), "0s")
            }
            "transition-delay" => motion(&|m| m.t_delays.iter().map(|v| secs(*v)).collect(), "0s"),
            "transition-timing-function" => {
                motion(&|m| m.t_easings.iter().map(easing).collect(), "ease")
            }
            "transition" => motion(
                &|m| {
                    m.transitions()
                        .iter()
                        .map(|t| {
                            let mut out = match &t.property {
                                TransitionProperty::Name(n) => n.to_string(),
                                p => kebab(p),
                            };
                            let e = easing(&t.easing);
                            if t.duration != 0.0 || t.delay != 0.0 {
                                out += &format!(" {}", secs(t.duration));
                            }
                            if e != "ease" {
                                out += &format!(" {e}");
                            }
                            if t.delay != 0.0 {
                                out += &format!(" {}", secs(t.delay));
                            }
                            out
                        })
                        .collect()
                },
                "all",
            ),
            "animation-name" => motion(
                &|m| {
                    m.names
                        .iter()
                        .map(|n| n.as_deref().unwrap_or("none").to_string())
                        .collect()
                },
                "none",
            ),
            "animation-duration" => {
                motion(&|m| m.durations.iter().map(|v| secs(*v)).collect(), "0s")
            }
            "animation-delay" => motion(&|m| m.delays.iter().map(|v| secs(*v)).collect(), "0s"),
            "animation-timing-function" => {
                motion(&|m| m.easings.iter().map(easing).collect(), "ease")
            }
            "animation-iteration-count" => motion(
                &|m| {
                    let count = |v: &f32| match v.is_finite() {
                        true => num(*v),
                        false => "infinite".into(),
                    };
                    m.iterations.iter().map(count).collect()
                },
                "1",
            ),
            "animation-direction" => {
                motion(&|m| m.directions.iter().map(kebab).collect(), "normal")
            }
            "animation-fill-mode" => motion(&|m| m.fills.iter().map(kebab).collect(), "none"),
            "animation-play-state" => motion(
                &|m| {
                    m.paused
                        .iter()
                        .map(|p| on(*p, "paused", "running"))
                        .collect()
                },
                "running",
            ),

            p if p.starts_with("--") => cs
                .custom
                .get(p)
                .map(|v| cs_css::parser::to_css(v).trim().to_string())
                .unwrap_or_default(),
            _ => {
                if let Some(i) = side("margin-", "") {
                    self.margin(i)
                } else if let Some(i) = side("padding-", "") {
                    self.padding(i)
                } else if let Some(i) = side("inset-", "") {
                    self.inset(i)
                } else if let Some(i) = side("border-", "-width") {
                    px(cs.border_width[i])
                } else if let Some(i) = side("border-", "-color") {
                    ccolor(&cs.border_color[i], cs.color)
                } else if let Some(i) = side("border-", "-style") {
                    kebab(cs.border_style[i])
                } else if let Some(i) = side("border-", "") {
                    self.border_side(i)
                } else {
                    String::new()
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        for (v, s) in [
            (0.0, "0"),
            (-0.0, "0"),
            (100.0 / 3.0, "33.3333"),
            (0.1, "0.1"),
            (1234567.0, "1234567"),
            (-12.5, "-12.5"),
            (1e-9, "0"),
        ] {
            assert_eq!(num(v), s);
        }
    }
}
