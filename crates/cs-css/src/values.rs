//! CSS value types and parsers: lengths/percentages with `calc()`,
//! colors (named, hex, rgb(), hsl(), hwb()), numbers and keywords.

use std::sync::Arc;

use crate::parser::Cv;
use crate::tokenizer::Token;

/// A color with straight alpha.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const BLACK: Color = Color {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
    };
    pub const WHITE: Color = Color {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
    };
    pub const TRANSPARENT: Color = Color {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };
    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color { r, g, b, a: 255 }
    }
    pub fn is_transparent(&self) -> bool {
        self.a == 0
    }
}

/// A color that may be `currentcolor` (resolved after the cascade).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CColor {
    Current,
    Rgba(Color),
}

/// calc() expression with absolute lengths already resolved to px.
#[derive(Clone, Debug, PartialEq)]
pub enum Calc {
    Px(f32),
    Pct(f32),
    Num(f32),
    Add(Box<Calc>, Box<Calc>),
    Sub(Box<Calc>, Box<Calc>),
    Mul(Box<Calc>, Box<Calc>),
    Div(Box<Calc>, Box<Calc>),
    Min(Vec<Calc>),
    Max(Vec<Calc>),
    Clamp(Box<Calc>, Box<Calc>, Box<Calc>),
}

impl Calc {
    pub fn eval(&self, basis: f32) -> f32 {
        match self {
            Calc::Px(v) | Calc::Num(v) => *v,
            Calc::Pct(p) => p * basis / 100.0,
            Calc::Add(a, b) => a.eval(basis) + b.eval(basis),
            Calc::Sub(a, b) => a.eval(basis) - b.eval(basis),
            Calc::Mul(a, b) => a.eval(basis) * b.eval(basis),
            Calc::Div(a, b) => {
                let d = b.eval(basis);
                if d == 0.0 {
                    0.0
                } else {
                    a.eval(basis) / d
                }
            }
            Calc::Min(v) => v
                .iter()
                .map(|c| c.eval(basis))
                .fold(f32::INFINITY, f32::min),
            Calc::Max(v) => v
                .iter()
                .map(|c| c.eval(basis))
                .fold(f32::NEG_INFINITY, f32::max),
            Calc::Clamp(lo, v, hi) => v.eval(basis).min(hi.eval(basis)).max(lo.eval(basis)),
        }
    }
    fn has_pct(&self) -> bool {
        match self {
            Calc::Pct(_) => true,
            Calc::Px(_) | Calc::Num(_) => false,
            Calc::Add(a, b) | Calc::Sub(a, b) | Calc::Mul(a, b) | Calc::Div(a, b) => {
                a.has_pct() || b.has_pct()
            }
            Calc::Min(v) | Calc::Max(v) => v.iter().any(|c| c.has_pct()),
            Calc::Clamp(a, b, c) => a.has_pct() || b.has_pct() || c.has_pct(),
        }
    }
}

/// A computed length-percentage.
#[derive(Clone, Debug, PartialEq)]
pub enum Lp {
    Px(f32),
    Pct(f32),
    Calc(Arc<Calc>),
}

impl Default for Lp {
    fn default() -> Self {
        Lp::Px(0.0)
    }
}

/// The largest magnitude of a computed length, in px. Chromium's layout
/// units saturate at about ±2^25 px (33,554,431.98), and CSS Values 4
/// clamps an infinite `calc()` result to the largest finite value. Every
/// length is clamped to this, so no inf or NaN reaches layout (or the
/// geometry scripts read back).
pub const MAX_PX: f32 = 33_554_432.0;

/// Clamp a computed length to ±[`MAX_PX`]. NaN (say
/// `calc(1e400px - 1e400px)`) becomes 0, as CSS Values 4 says for a
/// top-level calculation.
pub fn clamp_px(v: f32) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(-MAX_PX, MAX_PX)
    }
}

impl Lp {
    pub const ZERO: Lp = Lp::Px(0.0);
    /// Resolve against the percentage basis (clamped, see [`clamp_px`]).
    pub fn resolve(&self, basis: f32) -> f32 {
        clamp_px(match self {
            Lp::Px(v) => *v,
            Lp::Pct(p) => p * basis / 100.0,
            Lp::Calc(c) => c.eval(basis),
        })
    }
    /// The value if it does not depend on a percentage basis.
    pub fn fixed(&self) -> Option<f32> {
        match self {
            Lp::Px(v) => Some(clamp_px(*v)),
            Lp::Pct(_) => None,
            Lp::Calc(c) => {
                if c.has_pct() {
                    None
                } else {
                    Some(clamp_px(c.eval(0.0)))
                }
            }
        }
    }
    pub fn is_pct(&self) -> bool {
        self.fixed().is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub enum LpAuto {
    #[default]
    Auto,
    Lp(Lp),
}

impl LpAuto {
    pub fn is_auto(&self) -> bool {
        matches!(self, LpAuto::Auto)
    }
    pub fn resolve(&self, basis: f32) -> Option<f32> {
        match self {
            LpAuto::Auto => None,
            LpAuto::Lp(l) => Some(l.resolve(basis)),
        }
    }
    /// Resolve when the basis may be unknown (percentages then act as auto).
    pub fn resolve_opt(&self, basis: Option<f32>) -> Option<f32> {
        match self {
            LpAuto::Auto => None,
            LpAuto::Lp(l) => match basis {
                Some(b) => Some(l.resolve(b)),
                None => l.fixed(),
            },
        }
    }
}

/// Context for converting relative units to px.
#[derive(Clone, Copy, Debug)]
pub struct UnitCtx {
    pub font_size: f32,
    pub root_font_size: f32,
    pub vw: f32,
    pub vh: f32,
    /// The font's x-height as a share of the font size (what `ex` is).
    pub x_height: f32,
}

/// `ex` when the font is unknown.
pub const DEFAULT_X_HEIGHT: f32 = 0.5;

type XHeightFn = dyn Fn(&[String], u16, bool) -> f32 + Send + Sync;

static X_HEIGHT: std::sync::RwLock<Option<Arc<XHeightFn>>> = std::sync::RwLock::new(None);

/// Register how to look up a font's x-height (share of the font size) for a
/// family list, weight and italic flag. The engine that owns the fonts calls
/// this once; without it `ex` is half an em.
pub fn set_x_height_provider(f: impl Fn(&[String], u16, bool) -> f32 + Send + Sync + 'static) {
    if let Ok(mut g) = X_HEIGHT.write() {
        *g = Some(Arc::new(f));
    }
}

/// The x-height ratio for a font, or the default.
pub fn x_height_ratio(families: &[String], weight: u16, italic: bool) -> f32 {
    let f = X_HEIGHT.read().ok().and_then(|g| g.clone());
    match f {
        Some(f) => {
            let r = f(families, weight, italic);
            if r.is_finite() && r > 0.0 {
                r
            } else {
                DEFAULT_X_HEIGHT
            }
        }
        None => DEFAULT_X_HEIGHT,
    }
}

pub fn unit_to_px(v: f32, unit: &str, u: &UnitCtx) -> Option<f32> {
    Some(match unit {
        "px" => v,
        "em" => v * u.font_size,
        "rem" => v * u.root_font_size,
        "ex" => v * u.font_size * u.x_height,
        "cap" => v * u.font_size * 0.5,
        "ch" | "ic" => v * u.font_size * 0.55,
        "lh" => v * u.font_size * 1.2,
        "rlh" => v * u.root_font_size * 1.2,
        "pt" => v * 96.0 / 72.0,
        "pc" => v * 16.0,
        "in" => v * 96.0,
        "cm" => v * 96.0 / 2.54,
        "mm" => v * 96.0 / 25.4,
        "q" => v * 96.0 / 101.6,
        "vw" | "svw" | "lvw" | "dvw" | "cqw" | "cqi" => v * u.vw / 100.0,
        "vh" | "svh" | "lvh" | "dvh" | "cqh" | "cqb" => v * u.vh / 100.0,
        "vmin" | "svmin" | "lvmin" | "dvmin" | "cqmin" => v * u.vw.min(u.vh) / 100.0,
        "vmax" | "svmax" | "lvmax" | "dvmax" | "cqmax" => v * u.vw.max(u.vh) / 100.0,
        _ => return None,
    })
}

/// Meaningful component values (no whitespace).
pub fn significant(cvs: &[Cv]) -> Vec<&Cv> {
    cvs.iter().filter(|c| !c.is_ws()).collect()
}

fn calc_parse(cvs: &[Cv], u: &UnitCtx) -> Option<Calc> {
    let items = significant(cvs);
    let mut pos = 0;
    let r = calc_sum(&items, &mut pos, u)?;
    if pos != items.len() {
        return None;
    }
    Some(r)
}

fn calc_sum(items: &[&Cv], pos: &mut usize, u: &UnitCtx) -> Option<Calc> {
    let mut left = calc_product(items, pos, u)?;
    while *pos < items.len() {
        match items[*pos] {
            Cv::Tok(Token::Delim('+')) => {
                *pos += 1;
                let r = calc_product(items, pos, u)?;
                left = Calc::Add(Box::new(left), Box::new(r));
            }
            Cv::Tok(Token::Delim('-')) => {
                *pos += 1;
                let r = calc_product(items, pos, u)?;
                left = Calc::Sub(Box::new(left), Box::new(r));
            }
            // "a -b" tokenized as a negative number: treat as subtraction
            Cv::Tok(Token::Dimension(v, _))
            | Cv::Tok(Token::Number(v, _))
            | Cv::Tok(Token::Percentage(v))
                if *v < 0.0 =>
            {
                let r = calc_product(items, pos, u)?;
                left = Calc::Add(Box::new(left), Box::new(r));
            }
            _ => break,
        }
    }
    Some(left)
}

fn calc_product(items: &[&Cv], pos: &mut usize, u: &UnitCtx) -> Option<Calc> {
    let mut left = calc_value(items, pos, u)?;
    while *pos < items.len() {
        match items[*pos] {
            Cv::Tok(Token::Delim('*')) => {
                *pos += 1;
                let r = calc_value(items, pos, u)?;
                left = Calc::Mul(Box::new(left), Box::new(r));
            }
            Cv::Tok(Token::Delim('/')) => {
                *pos += 1;
                let r = calc_value(items, pos, u)?;
                left = Calc::Div(Box::new(left), Box::new(r));
            }
            _ => break,
        }
    }
    Some(left)
}

fn calc_value(items: &[&Cv], pos: &mut usize, u: &UnitCtx) -> Option<Calc> {
    let it = *items.get(*pos)?;
    *pos += 1;
    Some(match it {
        Cv::Tok(Token::Number(v, _)) => Calc::Num(*v as f32),
        Cv::Tok(Token::Percentage(v)) => Calc::Pct(*v as f32),
        Cv::Tok(Token::Dimension(v, unit)) => Calc::Px(unit_to_px(*v as f32, unit, u)?),
        Cv::Block('(', inner) => calc_parse(inner, u)?,
        Cv::Func(f, args) => calc_function(f, args, u)?,
        Cv::Tok(Token::Ident(i)) if i.eq_ignore_ascii_case("pi") => Calc::Num(std::f32::consts::PI),
        _ => return None,
    })
}

fn calc_function(f: &str, args: &[Cv], u: &UnitCtx) -> Option<Calc> {
    match f {
        "calc" | "-webkit-calc" | "-moz-calc" => calc_parse(args, u),
        "min" | "max" => {
            let list: Option<Vec<Calc>> = crate::parser::split_commas(args)
                .iter()
                .map(|a| calc_parse(a, u))
                .collect();
            let list = list?;
            Some(if f == "min" {
                Calc::Min(list)
            } else {
                Calc::Max(list)
            })
        }
        "clamp" => {
            let p = crate::parser::split_commas(args);
            if p.len() != 3 {
                return None;
            }
            Some(Calc::Clamp(
                Box::new(calc_parse(&p[0], u)?),
                Box::new(calc_parse(&p[1], u)?),
                Box::new(calc_parse(&p[2], u)?),
            ))
        }
        _ => None,
    }
}

/// Parse a single length-percentage component value (lengths clamped, see
/// [`clamp_px`]).
pub fn parse_lp(cv: &Cv, u: &UnitCtx) -> Option<Lp> {
    match cv {
        Cv::Tok(Token::Dimension(v, unit)) => {
            Some(Lp::Px(clamp_px(unit_to_px(*v as f32, unit, u)?)))
        }
        Cv::Tok(Token::Percentage(p)) => Some(Lp::Pct(*p as f32)),
        Cv::Tok(Token::Number(v, _)) if *v == 0.0 => Some(Lp::Px(0.0)),
        Cv::Func(f, args)
            if matches!(
                f.as_str(),
                "calc" | "-webkit-calc" | "min" | "max" | "clamp"
            ) =>
        {
            let c = calc_function(f, args, u)?;
            if c.has_pct() {
                Some(Lp::Calc(Arc::new(c)))
            } else {
                Some(Lp::Px(clamp_px(c.eval(0.0))))
            }
        }
        _ => None,
    }
}

/// A length-percentage for a property that allows no negative values
/// (`padding`, `width`, `line-height`, `gap`, ...): a negative literal
/// makes the declaration invalid, while a `calc()` result is clamped to 0
/// when used (CSS Values 4, "Range Checking").
pub fn parse_lp_nonneg(cv: &Cv, u: &UnitCtx) -> Option<Lp> {
    if let Cv::Tok(Token::Dimension(v, _) | Token::Percentage(v) | Token::Number(v, _)) = cv {
        if *v < 0.0 {
            return None;
        }
    }
    Some(match parse_lp(cv, u)? {
        Lp::Px(v) => Lp::Px(v.max(0.0)),
        Lp::Pct(p) => Lp::Pct(p),
        Lp::Calc(c) => Lp::Calc(Arc::new(Calc::Max(vec![(*c).clone(), Calc::Px(0.0)]))),
    })
}

fn is_auto(cv: &Cv) -> bool {
    cv.ident()
        .map(|s| s.eq_ignore_ascii_case("auto"))
        .unwrap_or(false)
}

pub fn parse_lp_auto(cv: &Cv, u: &UnitCtx) -> Option<LpAuto> {
    if is_auto(cv) {
        return Some(LpAuto::Auto);
    }
    parse_lp(cv, u).map(LpAuto::Lp)
}

/// [`parse_lp_auto`] for a property that allows no negative values.
pub fn parse_lp_auto_nonneg(cv: &Cv, u: &UnitCtx) -> Option<LpAuto> {
    if is_auto(cv) {
        return Some(LpAuto::Auto);
    }
    parse_lp_nonneg(cv, u).map(LpAuto::Lp)
}

pub fn parse_number(cv: &Cv) -> Option<f32> {
    match cv {
        Cv::Tok(Token::Number(v, _)) => Some(*v as f32),
        Cv::Func(f, args) if f == "calc" => calc_parse(
            args,
            &UnitCtx {
                font_size: 16.0,
                root_font_size: 16.0,
                vw: 0.0,
                vh: 0.0,
                x_height: DEFAULT_X_HEIGHT,
            },
        )
        .map(|c| c.eval(0.0)),
        _ => None,
    }
}

// ------------------------------------------------------------------ colors

static NAMED: &[(&str, u32)] = &[
    ("aliceblue", 0xf0f8ff),
    ("antiquewhite", 0xfaebd7),
    ("aqua", 0x00ffff),
    ("aquamarine", 0x7fffd4),
    ("azure", 0xf0ffff),
    ("beige", 0xf5f5dc),
    ("bisque", 0xffe4c4),
    ("black", 0x000000),
    ("blanchedalmond", 0xffebcd),
    ("blue", 0x0000ff),
    ("blueviolet", 0x8a2be2),
    ("brown", 0xa52a2a),
    ("burlywood", 0xdeb887),
    ("cadetblue", 0x5f9ea0),
    ("chartreuse", 0x7fff00),
    ("chocolate", 0xd2691e),
    ("coral", 0xff7f50),
    ("cornflowerblue", 0x6495ed),
    ("cornsilk", 0xfff8dc),
    ("crimson", 0xdc143c),
    ("cyan", 0x00ffff),
    ("darkblue", 0x00008b),
    ("darkcyan", 0x008b8b),
    ("darkgoldenrod", 0xb8860b),
    ("darkgray", 0xa9a9a9),
    ("darkgreen", 0x006400),
    ("darkgrey", 0xa9a9a9),
    ("darkkhaki", 0xbdb76b),
    ("darkmagenta", 0x8b008b),
    ("darkolivegreen", 0x556b2f),
    ("darkorange", 0xff8c00),
    ("darkorchid", 0x9932cc),
    ("darkred", 0x8b0000),
    ("darksalmon", 0xe9967a),
    ("darkseagreen", 0x8fbc8f),
    ("darkslateblue", 0x483d8b),
    ("darkslategray", 0x2f4f4f),
    ("darkslategrey", 0x2f4f4f),
    ("darkturquoise", 0x00ced1),
    ("darkviolet", 0x9400d3),
    ("deeppink", 0xff1493),
    ("deepskyblue", 0x00bfff),
    ("dimgray", 0x696969),
    ("dimgrey", 0x696969),
    ("dodgerblue", 0x1e90ff),
    ("firebrick", 0xb22222),
    ("floralwhite", 0xfffaf0),
    ("forestgreen", 0x228b22),
    ("fuchsia", 0xff00ff),
    ("gainsboro", 0xdcdcdc),
    ("ghostwhite", 0xf8f8ff),
    ("gold", 0xffd700),
    ("goldenrod", 0xdaa520),
    ("gray", 0x808080),
    ("green", 0x008000),
    ("greenyellow", 0xadff2f),
    ("grey", 0x808080),
    ("honeydew", 0xf0fff0),
    ("hotpink", 0xff69b4),
    ("indianred", 0xcd5c5c),
    ("indigo", 0x4b0082),
    ("ivory", 0xfffff0),
    ("khaki", 0xf0e68c),
    ("lavender", 0xe6e6fa),
    ("lavenderblush", 0xfff0f5),
    ("lawngreen", 0x7cfc00),
    ("lemonchiffon", 0xfffacd),
    ("lightblue", 0xadd8e6),
    ("lightcoral", 0xf08080),
    ("lightcyan", 0xe0ffff),
    ("lightgoldenrodyellow", 0xfafad2),
    ("lightgray", 0xd3d3d3),
    ("lightgreen", 0x90ee90),
    ("lightgrey", 0xd3d3d3),
    ("lightpink", 0xffb6c1),
    ("lightsalmon", 0xffa07a),
    ("lightseagreen", 0x20b2aa),
    ("lightskyblue", 0x87cefa),
    ("lightslategray", 0x778899),
    ("lightslategrey", 0x778899),
    ("lightsteelblue", 0xb0c4de),
    ("lightyellow", 0xffffe0),
    ("lime", 0x00ff00),
    ("limegreen", 0x32cd32),
    ("linen", 0xfaf0e6),
    ("magenta", 0xff00ff),
    ("maroon", 0x800000),
    ("mediumaquamarine", 0x66cdaa),
    ("mediumblue", 0x0000cd),
    ("mediumorchid", 0xba55d3),
    ("mediumpurple", 0x9370db),
    ("mediumseagreen", 0x3cb371),
    ("mediumslateblue", 0x7b68ee),
    ("mediumspringgreen", 0x00fa9a),
    ("mediumturquoise", 0x48d1cc),
    ("mediumvioletred", 0xc71585),
    ("midnightblue", 0x191970),
    ("mintcream", 0xf5fffa),
    ("mistyrose", 0xffe4e1),
    ("moccasin", 0xffe4b5),
    ("navajowhite", 0xffdead),
    ("navy", 0x000080),
    ("oldlace", 0xfdf5e6),
    ("olive", 0x808000),
    ("olivedrab", 0x6b8e23),
    ("orange", 0xffa500),
    ("orangered", 0xff4500),
    ("orchid", 0xda70d6),
    ("palegoldenrod", 0xeee8aa),
    ("palegreen", 0x98fb98),
    ("paleturquoise", 0xafeeee),
    ("palevioletred", 0xdb7093),
    ("papayawhip", 0xffefd5),
    ("peachpuff", 0xffdab9),
    ("peru", 0xcd853f),
    ("pink", 0xffc0cb),
    ("plum", 0xdda0dd),
    ("powderblue", 0xb0e0e6),
    ("purple", 0x800080),
    ("rebeccapurple", 0x663399),
    ("red", 0xff0000),
    ("rosybrown", 0xbc8f8f),
    ("royalblue", 0x4169e1),
    ("saddlebrown", 0x8b4513),
    ("salmon", 0xfa8072),
    ("sandybrown", 0xf4a460),
    ("seagreen", 0x2e8b57),
    ("seashell", 0xfff5ee),
    ("sienna", 0xa0522d),
    ("silver", 0xc0c0c0),
    ("skyblue", 0x87ceeb),
    ("slateblue", 0x6a5acd),
    ("slategray", 0x708090),
    ("slategrey", 0x708090),
    ("snow", 0xfffafa),
    ("springgreen", 0x00ff7f),
    ("steelblue", 0x4682b4),
    ("tan", 0xd2b48c),
    ("teal", 0x008080),
    ("thistle", 0xd8bfd8),
    ("tomato", 0xff6347),
    ("turquoise", 0x40e0d0),
    ("violet", 0xee82ee),
    ("wheat", 0xf5deb3),
    ("white", 0xffffff),
    ("whitesmoke", 0xf5f5f5),
    ("yellow", 0xffff00),
    ("yellowgreen", 0x9acd32),
    // CSS system colors (light scheme)
    ("canvas", 0xffffff),
    ("canvastext", 0x000000),
    ("linktext", 0x0000ee),
    ("visitedtext", 0x551a8b),
    ("activetext", 0xff0000),
    ("buttonface", 0xefefef),
    ("buttontext", 0x000000),
    ("buttonborder", 0x767676),
    ("field", 0xffffff),
    ("fieldtext", 0x000000),
    ("highlight", 0x3390ff),
    ("highlighttext", 0xffffff),
    ("graytext", 0x6d6d6d),
    ("mark", 0xffff00),
    ("marktext", 0x000000),
    ("accentcolor", 0x1a73e8),
    ("accentcolortext", 0xffffff),
    ("selecteditem", 0x3390ff),
    ("selecteditemtext", 0xffffff),
    // deprecated system colors (CSS Color 4 section 6.2: still valid, each
    // an alias of a modern one), with Chromium's light-scheme values
    // (CEF 156); the UA sheet's fieldset border uses threedface
    ("activeborder", 0x000000),
    ("activecaption", 0xffffff),
    ("appworkspace", 0xffffff),
    ("background", 0xffffff),
    ("buttonhighlight", 0xefefef),
    ("buttonshadow", 0xefefef),
    ("captiontext", 0x000000),
    ("inactiveborder", 0x000000),
    ("inactivecaption", 0xffffff),
    ("inactivecaptiontext", 0x808080),
    ("infobackground", 0xffffff),
    ("infotext", 0x000000),
    ("menu", 0xffffff),
    ("menutext", 0x000000),
    ("scrollbar", 0xffffff),
    ("threeddarkshadow", 0x000000),
    ("threedface", 0xefefef),
    ("threedhighlight", 0x000000),
    ("threedlightshadow", 0x000000),
    ("threedshadow", 0x000000),
    ("window", 0xffffff),
    ("windowframe", 0x000000),
    ("windowtext", 0x000000),
];

pub fn named_color(name: &str) -> Option<Color> {
    let n = name.to_ascii_lowercase();
    NAMED
        .iter()
        .find(|(k, _)| *k == n)
        .map(|&(_, v)| Color::rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

fn hex_color(h: &str) -> Option<Color> {
    let d: Vec<u8> = h
        .chars()
        .map(|c| c.to_digit(16).map(|v| v as u8))
        .collect::<Option<Vec<u8>>>()?;
    Some(match d.len() {
        3 => Color {
            r: d[0] * 17,
            g: d[1] * 17,
            b: d[2] * 17,
            a: 255,
        },
        4 => Color {
            r: d[0] * 17,
            g: d[1] * 17,
            b: d[2] * 17,
            a: d[3] * 17,
        },
        6 => Color {
            r: d[0] * 16 + d[1],
            g: d[2] * 16 + d[3],
            b: d[4] * 16 + d[5],
            a: 255,
        },
        8 => Color {
            r: d[0] * 16 + d[1],
            g: d[2] * 16 + d[3],
            b: d[4] * 16 + d[5],
            a: d[6] * 16 + d[7],
        },
        _ => return None,
    })
}

/// Legacy HTML color attribute parsing (`<font color>`, `bgcolor`).
pub fn parse_legacy_color(s: &str) -> Option<Color> {
    let s = s.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("transparent") {
        return None;
    }
    if let Some(c) = named_color(s) {
        return Some(c);
    }
    let h = s.trim_start_matches('#');
    if h.len() == 3 || h.len() == 6 {
        if let Some(c) = hex_color(h) {
            return Some(c);
        }
    }
    // the "legacy colour value" algorithm, simplified
    let clean: String = h
        .chars()
        .map(|c| if c.is_ascii_hexdigit() { c } else { '0' })
        .collect();
    let mut clean = clean;
    while clean.is_empty() || clean.len() % 3 != 0 {
        clean.push('0');
    }
    let len = clean.len() / 3;
    let comp = |i: usize| {
        let part = &clean[i * len..(i + 1) * len];
        let part = if part.len() > 2 {
            &part[part.len() - 2..]
        } else {
            part
        };
        u8::from_str_radix(&format!("{:0<2}", part), 16).unwrap_or(0)
    };
    Some(Color::rgb(comp(0), comp(1), comp(2)))
}

fn channel(cv: &Cv, max: f32) -> Option<f32> {
    match cv {
        Cv::Tok(Token::Number(v, _)) => Some((*v as f32).clamp(0.0, max)),
        Cv::Tok(Token::Percentage(p)) => Some((*p as f32 / 100.0 * max).clamp(0.0, max)),
        Cv::Tok(Token::Ident(i)) if i.eq_ignore_ascii_case("none") => Some(0.0),
        Cv::Func(f, a) if f == "calc" => parse_number(&Cv::Func(f.clone(), a.clone())),
        _ => None,
    }
}

fn alpha(cv: &Cv) -> Option<u8> {
    match cv {
        Cv::Tok(Token::Number(v, _)) => Some(((*v as f32).clamp(0.0, 1.0) * 255.0).round() as u8),
        Cv::Tok(Token::Percentage(p)) => {
            Some(((*p as f32 / 100.0).clamp(0.0, 1.0) * 255.0).round() as u8)
        }
        _ => Some(255),
    }
}

fn hue(cv: &Cv) -> Option<f32> {
    match cv {
        Cv::Tok(Token::Number(v, _)) => Some(*v as f32),
        Cv::Tok(Token::Dimension(v, u)) => Some(match u.as_str() {
            "deg" => *v as f32,
            "rad" => (*v as f32).to_degrees(),
            "grad" => *v as f32 * 0.9,
            "turn" => *v as f32 * 360.0,
            _ => return None,
        }),
        Cv::Tok(Token::Ident(i)) if i.eq_ignore_ascii_case("none") => Some(0.0),
        _ => None,
    }
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (u8, u8, u8) {
    let h = h.rem_euclid(360.0) / 360.0;
    let f = |n: f32| {
        let k = (n + h * 12.0) % 12.0;
        let a = s * l.min(1.0 - l);
        l - a * (-1.0f32).max((k - 3.0).min(9.0 - k).min(1.0))
    };
    (
        (f(0.0) * 255.0).round() as u8,
        (f(8.0) * 255.0).round() as u8,
        (f(4.0) * 255.0).round() as u8,
    )
}

/// Function arguments split into channel values (commas or spaces, with
/// an optional `/ alpha`).
fn color_args(args: &[Cv]) -> Vec<&Cv> {
    args.iter()
        .filter(|c| !c.is_ws() && !matches!(c, Cv::Tok(Token::Comma) | Cv::Tok(Token::Delim('/'))))
        .collect()
}

/// Parse a color value.
pub fn parse_color(cv: &Cv) -> Option<CColor> {
    match cv {
        Cv::Tok(Token::Ident(i)) => {
            let l = i.to_ascii_lowercase();
            match l.as_str() {
                "currentcolor" => Some(CColor::Current),
                "transparent" => Some(CColor::Rgba(Color::TRANSPARENT)),
                _ => named_color(&l).map(CColor::Rgba),
            }
        }
        Cv::Tok(Token::Hash(h, _)) => hex_color(h).map(CColor::Rgba),
        Cv::Func(f, args) if f.eq_ignore_ascii_case("light-dark") => {
            // light-dark(<light>, <dark>): we render the light scheme
            let parts = crate::parser::split_commas(args);
            let first = parts.first()?;
            let s = significant(first);
            parse_color(s.first()?)
        }
        Cv::Func(f, args) => {
            let a = color_args(args);
            match f.as_str() {
                "rgb" | "rgba" if a.len() >= 3 => Some(CColor::Rgba(Color {
                    r: channel(a[0], 255.0)?.round() as u8,
                    g: channel(a[1], 255.0)?.round() as u8,
                    b: channel(a[2], 255.0)?.round() as u8,
                    a: a.get(3).map(|c| alpha(c)).unwrap_or(Some(255))?,
                })),
                "hsl" | "hsla" if a.len() >= 3 => {
                    let h = hue(a[0])?;
                    let s = channel(a[1], 100.0)? / 100.0;
                    let l = channel(a[2], 100.0)? / 100.0;
                    let (r, g, b) = hsl_to_rgb(h, s, l);
                    Some(CColor::Rgba(Color {
                        r,
                        g,
                        b,
                        a: a.get(3).map(|c| alpha(c)).unwrap_or(Some(255))?,
                    }))
                }
                "hwb" if a.len() >= 3 => {
                    let h = hue(a[0])?;
                    let w = channel(a[1], 100.0)? / 100.0;
                    let bl = channel(a[2], 100.0)? / 100.0;
                    let (r, g, b) = hsl_to_rgb(h, 1.0, 0.5);
                    let mix = |c: u8| {
                        (((c as f32 / 255.0) * (1.0 - w - bl) + w).clamp(0.0, 1.0) * 255.0).round()
                            as u8
                    };
                    Some(CColor::Rgba(Color {
                        r: mix(r),
                        g: mix(g),
                        b: mix(b),
                        a: a.get(3).map(|c| alpha(c)).unwrap_or(Some(255))?,
                    }))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values;

    fn color(s: &str) -> Color {
        match parse_color(&parse_component_values(s)[0]) {
            Some(CColor::Rgba(c)) => c,
            other => panic!("{s}: {other:?}"),
        }
    }

    #[test]
    fn light_dark_picks_light() {
        let cvs = crate::parser::parse_inline_style("color: light-dark(#eee, #222)");
        let c = parse_color(significant(&cvs[0].value)[0]);
        assert_eq!(c, Some(CColor::Rgba(Color::rgb(0xee, 0xee, 0xee))));
    }

    #[test]
    fn colors() {
        assert_eq!(color("#f00"), Color::rgb(255, 0, 0));
        assert_eq!(color("#00ff0080").a, 128);
        assert_eq!(color("rgb(10, 20, 30)"), Color::rgb(10, 20, 30));
        assert_eq!(color("rgb(10 20 30 / 50%)").a, 128);
        assert_eq!(color("hsl(120, 100%, 50%)"), Color::rgb(0, 255, 0));
        assert_eq!(color("RebeccaPurple"), Color::rgb(0x66, 0x33, 0x99));
        assert_eq!(parse_legacy_color("ff6600"), Some(Color::rgb(255, 102, 0)));
        assert_eq!(parse_legacy_color("#f60"), Some(Color::rgb(255, 102, 0)));
    }

    #[test]
    fn lengths_and_calc() {
        let u = UnitCtx {
            font_size: 20.0,
            root_font_size: 16.0,
            vw: 1000.0,
            vh: 800.0,
            x_height: DEFAULT_X_HEIGHT,
        };
        let lp = |s: &str| parse_lp(&parse_component_values(s)[0], &u).unwrap();
        assert_eq!(lp("2em"), Lp::Px(40.0));
        assert_eq!(lp("1.5rem"), Lp::Px(24.0));
        assert_eq!(lp("10vw"), Lp::Px(100.0));
        assert_eq!(lp("50%").resolve(300.0), 150.0);
        assert_eq!(lp("calc(100% - 2em)").resolve(500.0), 460.0);
        assert_eq!(lp("calc(10px + 2 * 5px)"), Lp::Px(20.0));
        assert_eq!(lp("min(100%, 600px)").resolve(1000.0), 600.0);
        assert_eq!(lp("clamp(1rem, 2.5vw, 2rem)"), Lp::Px(25.0));
    }
}

#[cfg(test)]
mod ex_tests {
    use super::*;

    #[test]
    fn ex_uses_the_x_height_of_the_font() {
        let u = UnitCtx {
            font_size: 16.0,
            root_font_size: 16.0,
            vw: 0.0,
            vh: 0.0,
            x_height: 0.546875,
        };
        assert_eq!(unit_to_px(20.0, "ex", &u), Some(175.0));
        assert_eq!(unit_to_px(2.0, "em", &u), Some(32.0));
        assert_eq!(x_height_ratio(&[], 400, false), DEFAULT_X_HEIGHT);
    }
}
