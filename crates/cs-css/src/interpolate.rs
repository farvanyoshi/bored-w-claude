//! The computed values between two styles, one property at a time: what
//! animations and transitions show. Properties without a [`Prop`] are
//! discrete (the engine switches them half way).

use std::sync::Arc;

use crate::effects::Filter;
use crate::grid::{Breadth, TrackList, TrackSize};
use crate::style::{BgSize, BoxShadow, ComputedStyle, LineHeight, SvgPaint, TextShadow};
use crate::transform::TfOp;
use crate::values::{CColor, Calc, Color, Lp, LpAuto};

/// A property that changes smoothly. The number is a side or corner
/// (top, right, bottom, left).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Prop {
    Opacity,
    Visibility,
    Color,
    BackgroundColor,
    BackgroundPosition,
    BackgroundSize,
    OutlineColor,
    OutlineWidth,
    OutlineOffset,
    TextDecorationColor,
    Transform,
    TransformOrigin,
    Translate,
    Rotate,
    Scale,
    Width,
    Height,
    MinWidth,
    MinHeight,
    MaxWidth,
    MaxHeight,
    Inset(u8),
    Margin(u8),
    Padding(u8),
    BorderWidth(u8),
    BorderColor(u8),
    BorderRadius(u8),
    FontSize,
    FontWeight,
    LineHeight,
    LetterSpacing,
    WordSpacing,
    TextIndent,
    RowGap,
    ColumnGap,
    FlexGrow,
    FlexShrink,
    FlexBasis,
    /// `grid-template-columns` and `-rows`.
    GridColumns,
    GridRows,
    Order,
    ZIndex,
    BoxShadow,
    TextShadow,
    Filter,
    BackdropFilter,
    ObjectPosition,
    Fill,
    FillOpacity,
    Stroke,
    StrokeOpacity,
    StrokeWidth,
    StrokeDashoffset,
    StrokeDasharray,
    StopColor,
    StopOpacity,
}

use Prop as P;

macro_rules! sides {
    ($v:ident) => {
        [P::$v(0), P::$v(1), P::$v(2), P::$v(3)]
    };
}

const INSET: [P; 4] = sides!(Inset);
const MARGIN: [P; 4] = sides!(Margin);
const PADDING: [P; 4] = sides!(Padding);
const BORDER_WIDTH: [P; 4] = sides!(BorderWidth);
const BORDER_COLOR: [P; 4] = sides!(BorderColor);
const RADIUS: [P; 4] = sides!(BorderRadius);
const BORDER: [P; 8] = [
    P::BorderWidth(0),
    P::BorderWidth(1),
    P::BorderWidth(2),
    P::BorderWidth(3),
    P::BorderColor(0),
    P::BorderColor(1),
    P::BorderColor(2),
    P::BorderColor(3),
];

impl Prop {
    /// Does a child that says nothing take this from its parent?
    pub fn inherited(self) -> bool {
        matches!(
            self,
            P::Visibility
                | P::Color
                | P::FontSize
                | P::FontWeight
                | P::LineHeight
                | P::LetterSpacing
                | P::WordSpacing
                | P::TextIndent
                | P::TextShadow
                | P::Fill
                | P::FillOpacity
                | P::Stroke
                | P::StrokeOpacity
                | P::StrokeWidth
                | P::StrokeDashoffset
                | P::StrokeDasharray
        )
    }

    /// Every property, for `transition: all`.
    pub fn all() -> impl Iterator<Item = Prop> {
        const ONE: [P; 48] = [
            P::Opacity,
            P::Visibility,
            P::Color,
            P::BackgroundColor,
            P::BackgroundPosition,
            P::BackgroundSize,
            P::OutlineColor,
            P::OutlineWidth,
            P::OutlineOffset,
            P::TextDecorationColor,
            P::Transform,
            P::TransformOrigin,
            P::Translate,
            P::Rotate,
            P::Scale,
            P::Width,
            P::Height,
            P::MinWidth,
            P::MinHeight,
            P::MaxWidth,
            P::MaxHeight,
            P::FontSize,
            P::FontWeight,
            P::LineHeight,
            P::LetterSpacing,
            P::WordSpacing,
            P::TextIndent,
            P::RowGap,
            P::ColumnGap,
            P::FlexGrow,
            P::FlexShrink,
            P::FlexBasis,
            P::GridColumns,
            P::GridRows,
            P::Order,
            P::ZIndex,
            P::BoxShadow,
            P::TextShadow,
            P::Filter,
            P::BackdropFilter,
            P::ObjectPosition,
            P::Fill,
            P::FillOpacity,
            P::Stroke,
            P::StrokeOpacity,
            P::StrokeWidth,
            P::StrokeDashoffset,
            P::StrokeDasharray,
        ];
        ONE.into_iter()
            .chain([P::StopColor, P::StopOpacity])
            .chain(INSET)
            .chain(MARGIN)
            .chain(PADDING)
            .chain(BORDER)
            .chain(RADIUS)
    }
}

/// The smooth properties that a declaration of `name` (lower case) sets;
/// empty for the discrete ones.
pub fn props_of(name: &str) -> &'static [Prop] {
    macro_rules! one {
        ($($v:tt)*) => {{
            const ONE: &[P] = &[$($v)*];
            ONE
        }};
    }
    let name = name.strip_prefix("-webkit-").unwrap_or(name);
    match name {
        "opacity" => one!(P::Opacity),
        "visibility" => one!(P::Visibility),
        "color" => one!(P::Color),
        "background-color" => one!(P::BackgroundColor),
        "background-position" => one!(P::BackgroundPosition),
        "background-size" => one!(P::BackgroundSize),
        "background" => {
            one!(P::BackgroundColor, P::BackgroundPosition, P::BackgroundSize)
        }
        "outline-color" => one!(P::OutlineColor),
        "outline-width" => one!(P::OutlineWidth),
        "outline-offset" => one!(P::OutlineOffset),
        "outline" => one!(P::OutlineColor, P::OutlineWidth),
        "text-decoration-color" | "text-decoration" => one!(P::TextDecorationColor),
        "transform" => one!(P::Transform),
        "transform-origin" => one!(P::TransformOrigin),
        "translate" => one!(P::Translate),
        "rotate" => one!(P::Rotate),
        "scale" => one!(P::Scale),
        "width" | "inline-size" => one!(P::Width),
        "height" | "block-size" => one!(P::Height),
        "min-width" | "min-inline-size" => one!(P::MinWidth),
        "min-height" | "min-block-size" => one!(P::MinHeight),
        "max-width" | "max-inline-size" => one!(P::MaxWidth),
        "max-height" | "max-block-size" => one!(P::MaxHeight),
        "top" | "inset-block-start" => one!(P::Inset(0)),
        "right" | "inset-inline-end" => one!(P::Inset(1)),
        "bottom" | "inset-block-end" => one!(P::Inset(2)),
        "left" | "inset-inline-start" => one!(P::Inset(3)),
        "inset" => &INSET,
        "inset-block" => one!(P::Inset(0), P::Inset(2)),
        "inset-inline" => one!(P::Inset(1), P::Inset(3)),
        "margin" => &MARGIN,
        "margin-top" | "margin-block-start" => one!(P::Margin(0)),
        "margin-right" | "margin-inline-end" => one!(P::Margin(1)),
        "margin-bottom" | "margin-block-end" => one!(P::Margin(2)),
        "margin-left" | "margin-inline-start" => one!(P::Margin(3)),
        "margin-block" => one!(P::Margin(0), P::Margin(2)),
        "margin-inline" => one!(P::Margin(1), P::Margin(3)),
        "padding" => &PADDING,
        "padding-top" | "padding-block-start" => one!(P::Padding(0)),
        "padding-right" | "padding-inline-end" => one!(P::Padding(1)),
        "padding-bottom" | "padding-block-end" => one!(P::Padding(2)),
        "padding-left" | "padding-inline-start" => one!(P::Padding(3)),
        "padding-block" => one!(P::Padding(0), P::Padding(2)),
        "padding-inline" => one!(P::Padding(1), P::Padding(3)),
        "border" => &BORDER,
        "border-width" => &BORDER_WIDTH,
        "border-color" => &BORDER_COLOR,
        "border-top" => one!(P::BorderWidth(0), P::BorderColor(0)),
        "border-right" => one!(P::BorderWidth(1), P::BorderColor(1)),
        "border-bottom" => one!(P::BorderWidth(2), P::BorderColor(2)),
        "border-left" => one!(P::BorderWidth(3), P::BorderColor(3)),
        "border-top-width" => one!(P::BorderWidth(0)),
        "border-right-width" => one!(P::BorderWidth(1)),
        "border-bottom-width" => one!(P::BorderWidth(2)),
        "border-left-width" => one!(P::BorderWidth(3)),
        "border-top-color" => one!(P::BorderColor(0)),
        "border-right-color" => one!(P::BorderColor(1)),
        "border-bottom-color" => one!(P::BorderColor(2)),
        "border-left-color" => one!(P::BorderColor(3)),
        "border-radius" => &RADIUS,
        "border-top-left-radius" => one!(P::BorderRadius(0)),
        "border-top-right-radius" => one!(P::BorderRadius(1)),
        "border-bottom-right-radius" => one!(P::BorderRadius(2)),
        "border-bottom-left-radius" => one!(P::BorderRadius(3)),
        "font-size" => one!(P::FontSize),
        "font-weight" => one!(P::FontWeight),
        "line-height" => one!(P::LineHeight),
        "font" => one!(P::FontSize, P::FontWeight, P::LineHeight),
        "letter-spacing" => one!(P::LetterSpacing),
        "word-spacing" => one!(P::WordSpacing),
        "text-indent" => one!(P::TextIndent),
        "gap" | "grid-gap" => one!(P::RowGap, P::ColumnGap),
        "row-gap" | "grid-row-gap" => one!(P::RowGap),
        "column-gap" | "grid-column-gap" => one!(P::ColumnGap),
        "flex-grow" => one!(P::FlexGrow),
        "flex-shrink" => one!(P::FlexShrink),
        "flex-basis" => one!(P::FlexBasis),
        "flex" => one!(P::FlexGrow, P::FlexShrink, P::FlexBasis),
        // (`grid-template` also sets the areas, which are discrete)
        "grid-template-columns" => one!(P::GridColumns),
        "grid-template-rows" => one!(P::GridRows),
        "order" => one!(P::Order),
        "z-index" => one!(P::ZIndex),
        "box-shadow" => one!(P::BoxShadow),
        "text-shadow" => one!(P::TextShadow),
        "filter" => one!(P::Filter),
        "backdrop-filter" => one!(P::BackdropFilter),
        "object-position" => one!(P::ObjectPosition),
        "fill" => one!(P::Fill),
        "fill-opacity" => one!(P::FillOpacity),
        "stroke" => one!(P::Stroke),
        "stroke-opacity" => one!(P::StrokeOpacity),
        "stroke-width" => one!(P::StrokeWidth),
        "stroke-dashoffset" => one!(P::StrokeDashoffset),
        "stroke-dasharray" => one!(P::StrokeDasharray),
        "stop-color" => one!(P::StopColor),
        "stop-opacity" => one!(P::StopOpacity),
        _ => &[],
    }
}

// not inlined: it is used all over, and the program's size has a budget
#[inline(never)]
fn mix(a: f32, b: f32, t: f32) -> f32 {
    let v = a + (b - a) * t;
    if v.is_finite() {
        v.clamp(-crate::values::MAX_PX, crate::values::MAX_PX)
    } else {
        b
    }
}

/// Premultiplied, as colours interpolate in sRGB.
fn color(a: Color, b: Color, t: f32) -> Color {
    let (aa, ba) = (a.a as f32 / 255.0, b.a as f32 / 255.0);
    let alpha = mix(aa, ba, t).clamp(0.0, 1.0);
    let channel = |x: u8, y: u8| {
        if alpha <= 0.0 {
            0
        } else {
            (mix(x as f32 * aa, y as f32 * ba, t) / alpha)
                .round()
                .clamp(0.0, 255.0) as u8
        }
    };
    Color {
        r: channel(a.r, b.r),
        g: channel(a.g, b.g),
        b: channel(a.b, b.b),
        a: (alpha * 255.0).round() as u8,
    }
}

/// `cur_a` and `cur_b` are the elements' `color`.
fn ccolor(a: CColor, cur_a: Color, b: CColor, cur_b: Color, t: f32) -> CColor {
    if a == CColor::Current && b == CColor::Current {
        return CColor::Current;
    }
    let used = |c: CColor, cur: Color| match c {
        CColor::Current => cur,
        CColor::Rgba(c) => c,
    };
    CColor::Rgba(color(used(a, cur_a), used(b, cur_b), t))
}

fn lp(a: &Lp, b: &Lp, t: f32) -> Lp {
    match (a, b) {
        _ if a == b => a.clone(),
        (Lp::Px(a), Lp::Px(b)) => Lp::Px(mix(*a, *b, t)),
        (Lp::Pct(a), Lp::Pct(b)) => Lp::Pct(mix(*a, *b, t)),
        (Lp::Px(z), Lp::Pct(p)) if *z == 0.0 => Lp::Pct(mix(0.0, *p, t)),
        (Lp::Pct(p), Lp::Px(z)) if *z == 0.0 => Lp::Pct(mix(*p, 0.0, t)),
        _ => {
            if let (Some((ax, ap, low)), Some((bx, bp, low2))) = (linear(a), linear(b)) {
                let (px, pct) = (mix(ax, bx, t), mix(ap, bp, t));
                let sum = Calc::Add(Box::new(Calc::Pct(pct)), Box::new(Calc::Px(px)));
                return Lp::Calc(Arc::new(if low || low2 {
                    Calc::Max(vec![sum, Calc::Px(0.0)])
                } else {
                    sum
                }));
            }
            // `min()` and the like stay as they are in a sum. A transition
            // restarted over and over would let that grow without end.
            let calc = |v: &Lp| match v {
                Lp::Px(v) => Calc::Px(*v),
                Lp::Pct(v) => Calc::Pct(*v),
                Lp::Calc(c) => (**c).clone(),
            };
            let (x, y) = (calc(a), calc(b));
            if x.size() + y.size() > 64 {
                return step(a, b, t);
            }
            let part = |c: Calc, w: f32| Box::new(Calc::Mul(Box::new(c), Box::new(Calc::Num(w))));
            Lp::Calc(Arc::new(Calc::Add(part(x, 1.0 - t), part(y, t))))
        }
    }
}

/// The pixels and percent that `v` is the sum of, if it is one, and whether
/// it is kept from being negative (as `width: calc()` is).
fn linear(v: &Lp) -> Option<(f32, f32, bool)> {
    let (c, low) = match v {
        Lp::Px(v) => return Some((*v, 0.0, false)),
        Lp::Pct(v) => return Some((0.0, *v, false)),
        Lp::Calc(c) => match &**c {
            Calc::Max(v) => match &v[..] {
                [c, Calc::Px(0.0)] => (c, true),
                _ => return None,
            },
            c => (c, false),
        },
    };
    c.linear().map(|(px, pct)| (px, pct, low))
}

/// The same for what can't be negative, which easing that overshoots asks for.
fn size(a: &Lp, b: &Lp, t: f32) -> Lp {
    match lp(a, b, t) {
        Lp::Px(v) => Lp::Px(v.max(0.0)),
        Lp::Pct(v) => Lp::Pct(v.max(0.0)),
        v => v,
    }
}

fn size_auto(a: &LpAuto, b: &LpAuto, t: f32) -> LpAuto {
    match (a, b) {
        (LpAuto::Lp(a), LpAuto::Lp(b)) => LpAuto::Lp(size(a, b, t)),
        _ => step(a, b, t),
    }
}

fn breadth(a: &Breadth, b: &Breadth, t: f32) -> Breadth {
    match (a, b) {
        (Breadth::Lp(a), Breadth::Lp(b)) => Breadth::Lp(size(a, b, t)),
        (Breadth::FitContent(a), Breadth::FitContent(b)) => Breadth::FitContent(size(a, b, t)),
        (Breadth::Fr(a), Breadth::Fr(b)) => Breadth::Fr(mix(*a, *b, t).max(0.0)),
        _ => step(a, b, t),
    }
}

type Tracks = Option<Arc<TrackList>>;

/// Do the lists have the same number of tracks, whatever the grid's size?
fn same_tracks(a: &Tracks, b: &Tracks) -> bool {
    let count = |l: &Tracks| {
        let l = l.as_ref()?;
        (l.auto.is_none() && l.subgrid.is_none()).then_some(l.tracks.len())
    };
    count(a).is_some() && count(a) == count(b)
}

/// Track by track, where both lists have the same number of them.
fn tracks(from: &Tracks, to: &Tracks, t: f32) -> Tracks {
    let (Some(a), Some(b)) = (from, to) else {
        return step(from, to, t);
    };
    if !same_tracks(from, to) {
        return step(from, to, t);
    }
    // the ends of two `minmax()` mix each on its own; anything else is one
    // value, with its other end implied
    let minmax = |t: &TrackSize| {
        t.min != t.max && !matches!(t.max, Breadth::Fr(_) | Breadth::FitContent(_))
            || !matches!(t.min, Breadth::Auto)
                && matches!(t.max, Breadth::Fr(_) | Breadth::FitContent(_))
    };
    let kind = std::mem::discriminant::<Breadth>;
    let mixed = a.tracks.iter().zip(&b.tracks).map(|(a, b)| {
        let same = kind(&a.min) == kind(&b.min) && kind(&a.max) == kind(&b.max);
        if !same && !(minmax(a) && minmax(b)) {
            return step(a, b, t);
        }
        TrackSize {
            min: breadth(&a.min, &b.min, t),
            max: breadth(&a.max, &b.max, t),
        }
    });
    Some(Arc::new(TrackList {
        tracks: mixed.collect(),
        ..TrackList::clone(if t < 0.5 { a } else { b })
    }))
}

fn step<T: Clone>(a: &T, b: &T, t: f32) -> T {
    if t < 0.5 {
        a.clone()
    } else {
        b.clone()
    }
}

fn lp_auto(a: &LpAuto, b: &LpAuto, t: f32) -> LpAuto {
    match (a, b) {
        (LpAuto::Lp(a), LpAuto::Lp(b)) => LpAuto::Lp(lp(a, b, t)),
        _ => step(a, b, t),
    }
}

fn opt_lp(a: &Option<Lp>, b: &Option<Lp>, t: f32) -> Option<Lp> {
    match (a, b) {
        (Some(a), Some(b)) => Some(size(a, b, t)),
        _ => step(a, b, t),
    }
}

fn pair(a: &(Lp, Lp), b: &(Lp, Lp), t: f32) -> (Lp, Lp) {
    (lp(&a.0, &b.0, t), lp(&a.1, &b.1, t))
}

/// The same function doing nothing.
fn identity(op: &TfOp) -> Option<TfOp> {
    Some(match op {
        TfOp::Translate(..) => TfOp::Translate(Lp::ZERO, Lp::ZERO),
        TfOp::Scale(..) => TfOp::Scale(1.0, 1.0),
        TfOp::Rotate(_) => TfOp::Rotate(0.0),
        TfOp::Skew(..) => TfOp::Skew(0.0, 0.0),
        TfOp::Matrix(_) => TfOp::Matrix(crate::transform::Mat::IDENTITY),
    })
}

/// Two `transform` lists, function by function; a shorter list is padded
/// with functions that do nothing. Lists of different kinds switch half way.
fn transforms(a: &[TfOp], b: &[TfOp], t: f32) -> Vec<TfOp> {
    let mut out = Vec::with_capacity(a.len().max(b.len()));
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).cloned().or_else(|| identity(&b[i]));
        let y = b.get(i).cloned().or_else(|| identity(&a[i]));
        out.push(match (x, y) {
            (Some(TfOp::Translate(ax, ay)), Some(TfOp::Translate(bx, by))) => {
                TfOp::Translate(lp(&ax, &bx, t), lp(&ay, &by, t))
            }
            (Some(TfOp::Scale(ax, ay)), Some(TfOp::Scale(bx, by))) => {
                TfOp::Scale(mix(ax, bx, t), mix(ay, by, t))
            }
            (Some(TfOp::Rotate(x)), Some(TfOp::Rotate(y))) => TfOp::Rotate(mix(x, y, t)),
            (Some(TfOp::Skew(ax, ay)), Some(TfOp::Skew(bx, by))) => {
                TfOp::Skew(mix(ax, bx, t), mix(ay, by, t))
            }
            (Some(TfOp::Matrix(x)), Some(TfOp::Matrix(y))) => {
                let mut m = x;
                m.a = mix(x.a, y.a, t);
                m.b = mix(x.b, y.b, t);
                m.c = mix(x.c, y.c, t);
                m.d = mix(x.d, y.d, t);
                m.e = mix(x.e, y.e, t);
                m.f = mix(x.f, y.f, t);
                TfOp::Matrix(m)
            }
            _ => return step(&a.to_vec(), &b.to_vec(), t),
        });
    }
    out
}

/// Box shadows and `drop-shadow()`, a shorter list padded with clear ones.
fn shadow(a: &BoxShadow, cur_a: Color, b: &BoxShadow, cur_b: Color, t: f32) -> BoxShadow {
    BoxShadow {
        x: mix(a.x, b.x, t),
        y: mix(a.y, b.y, t),
        blur: mix(a.blur, b.blur, t).max(0.0),
        spread: mix(a.spread, b.spread, t),
        color: ccolor(a.color, cur_a, b.color, cur_b, t),
        inset: a.inset,
    }
}

fn no_shadow(like: &BoxShadow) -> BoxShadow {
    BoxShadow {
        x: 0.0,
        y: 0.0,
        blur: 0.0,
        spread: 0.0,
        color: CColor::Rgba(Color::TRANSPARENT),
        inset: like.inset,
    }
}

fn box_shadows(
    a: &[BoxShadow],
    cur_a: Color,
    b: &[BoxShadow],
    cur_b: Color,
    t: f32,
) -> Vec<BoxShadow> {
    let n = a.len().max(b.len());
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let x = a.get(i).cloned().unwrap_or_else(|| no_shadow(&b[i]));
        let y = b.get(i).cloned().unwrap_or_else(|| no_shadow(&a[i]));
        if x.inset != y.inset {
            return step(&a.to_vec(), &b.to_vec(), t);
        }
        out.push(shadow(&x, cur_a, &y, cur_b, t));
    }
    out
}

fn text_shadows(
    a: &[TextShadow],
    cur_a: Color,
    b: &[TextShadow],
    cur_b: Color,
    t: f32,
) -> Vec<TextShadow> {
    let none = TextShadow {
        x: 0.0,
        y: 0.0,
        blur: 0.0,
        color: CColor::Rgba(Color::TRANSPARENT),
    };
    (0..a.len().max(b.len()))
        .map(|i| {
            let x = a.get(i).unwrap_or(&none);
            let y = b.get(i).unwrap_or(&none);
            TextShadow {
                x: mix(x.x, y.x, t),
                y: mix(x.y, y.y, t),
                blur: mix(x.blur, y.blur, t).max(0.0),
                color: ccolor(x.color, cur_a, y.color, cur_b, t),
            }
        })
        .collect()
}

/// The value of a filter function that changes nothing.
fn neutral(f: &Filter) -> Option<Filter> {
    Some(match f {
        Filter::Blur(_) => Filter::Blur(0.0),
        Filter::Brightness(_) => Filter::Brightness(1.0),
        Filter::Contrast(_) => Filter::Contrast(1.0),
        Filter::Grayscale(_) => Filter::Grayscale(0.0),
        Filter::HueRotate(_) => Filter::HueRotate(0.0),
        Filter::Invert(_) => Filter::Invert(0.0),
        Filter::Opacity(_) => Filter::Opacity(1.0),
        Filter::Saturate(_) => Filter::Saturate(1.0),
        Filter::Sepia(_) => Filter::Sepia(0.0),
        Filter::DropShadow(s) => Filter::DropShadow(no_shadow(s)),
        Filter::Url(_) => return None,
    })
}

fn filters(a: &[Filter], cur_a: Color, b: &[Filter], cur_b: Color, t: f32) -> Vec<Filter> {
    use Filter as F;
    let mut out = Vec::with_capacity(a.len().max(b.len()));
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).cloned().or_else(|| neutral(&b[i]));
        let y = b.get(i).cloned().or_else(|| neutral(&a[i]));
        let m = |x, y| mix(x, y, t).max(0.0);
        out.push(match (x, y) {
            (Some(F::Blur(x)), Some(F::Blur(y))) => F::Blur(m(x, y)),
            (Some(F::Brightness(x)), Some(F::Brightness(y))) => F::Brightness(m(x, y)),
            (Some(F::Contrast(x)), Some(F::Contrast(y))) => F::Contrast(m(x, y)),
            (Some(F::Grayscale(x)), Some(F::Grayscale(y))) => F::Grayscale(m(x, y)),
            (Some(F::HueRotate(x)), Some(F::HueRotate(y))) => F::HueRotate(mix(x, y, t)),
            (Some(F::Invert(x)), Some(F::Invert(y))) => F::Invert(m(x, y)),
            (Some(F::Opacity(x)), Some(F::Opacity(y))) => F::Opacity(m(x, y)),
            (Some(F::Saturate(x)), Some(F::Saturate(y))) => F::Saturate(m(x, y)),
            (Some(F::Sepia(x)), Some(F::Sepia(y))) => F::Sepia(m(x, y)),
            (Some(F::DropShadow(x)), Some(F::DropShadow(y))) => {
                F::DropShadow(shadow(&x, cur_a, &y, cur_b, t))
            }
            _ => return step(&a.to_vec(), &b.to_vec(), t),
        });
    }
    out
}

fn paint(a: &SvgPaint, cur_a: Color, b: &SvgPaint, cur_b: Color, t: f32) -> SvgPaint {
    let used = |p: &SvgPaint, cur: Color| match p {
        SvgPaint::Color(c) => Some(*c),
        SvgPaint::Current => Some(cur),
        _ => None,
    };
    match (used(a, cur_a), used(b, cur_b)) {
        (Some(x), Some(y)) if a != b => SvgPaint::Color(color(x, y, t)),
        _ => step(a, b, t),
    }
}

fn line_height(a: LineHeight, b: LineHeight, t: f32) -> LineHeight {
    match (a, b) {
        (LineHeight::Number(x), LineHeight::Number(y)) => LineHeight::Number(mix(x, y, t)),
        (LineHeight::Px(x), LineHeight::Px(y)) => LineHeight::Px(mix(x, y, t)),
        _ => step(&a, &b, t),
    }
}

/// Set property `prop` of `out` to the value `t` of the way from `a` to `b`
/// (`t` may overshoot 0..1: easing curves do).
pub fn interpolate(
    out: &mut ComputedStyle,
    a: &ComputedStyle,
    b: &ComputedStyle,
    prop: Prop,
    t: f32,
) {
    let (ca, cb) = (a.color, b.color);
    let num = |x: f32, y: f32| mix(x, y, t);
    let int = |x: i32, y: i32| mix(x as f32, y as f32, t).round() as i32;
    let unit = |x: f32, y: f32| mix(x, y, t).clamp(0.0, 1.0);
    let positive = |x: f32, y: f32| mix(x, y, t).max(0.0);
    macro_rules! set {
        ($($field:ident).+, $f:expr) => {
            out.$($field).+ = $f(&a.$($field).+, &b.$($field).+)
        };
    }
    match prop {
        P::Opacity => out.opacity = unit(a.opacity, b.opacity),
        // visible all the way between an end that is and one that isn't
        P::Visibility => {
            out.visible = if t <= 0.0 {
                a.visible
            } else if t >= 1.0 {
                b.visible
            } else {
                a.visible || b.visible
            }
        }
        P::Color => out.color = color(a.color, b.color, t),
        P::BackgroundColor => {
            out.background_color = ccolor(a.background_color, ca, b.background_color, cb, t)
        }
        P::BackgroundPosition => set!(background_position, |x, y| pair(x, y, t)),
        P::BackgroundSize => {
            out.background_size = match (&a.background_size, &b.background_size) {
                (BgSize::Explicit(w, h), BgSize::Explicit(x, y)) => {
                    BgSize::Explicit(size_auto(w, x, t), size_auto(h, y, t))
                }
                (x, y) => step(x, y, t),
            }
        }
        P::OutlineColor => out.outline_color = ccolor(a.outline_color, ca, b.outline_color, cb, t),
        P::OutlineWidth => out.outline_width = positive(a.outline_width, b.outline_width),
        P::OutlineOffset => out.outline_offset = num(a.outline_offset, b.outline_offset),
        P::TextDecorationColor => {
            let (x, y) = (a.text_decoration.color, b.text_decoration.color);
            out.text_decoration.color = ccolor(x, ca, y, cb, t)
        }
        P::Transform => set!(transform.list, |x: &Vec<TfOp>, y: &Vec<TfOp>| transforms(
            x, y, t
        )),
        P::TransformOrigin => set!(transform.origin, |x, y| pair(x, y, t)),
        P::Translate => {
            let zero = (Lp::ZERO, Lp::ZERO);
            let (x, y) = (&a.transform.translate, &b.transform.translate);
            out.transform.translate = (x.is_some() || y.is_some())
                .then(|| pair(x.as_ref().unwrap_or(&zero), y.as_ref().unwrap_or(&zero), t));
        }
        P::Rotate => {
            let (x, y) = (a.transform.rotate, b.transform.rotate);
            out.transform.rotate =
                (x.is_some() || y.is_some()).then(|| num(x.unwrap_or(0.0), y.unwrap_or(0.0)));
        }
        P::Scale => {
            let (x, y) = (a.transform.scale, b.transform.scale);
            out.transform.scale = (x.is_some() || y.is_some()).then(|| {
                let (x, y) = (x.unwrap_or((1.0, 1.0)), y.unwrap_or((1.0, 1.0)));
                (num(x.0, y.0), num(x.1, y.1))
            });
        }
        P::Width | P::MaxWidth | P::MinWidth => {
            // a sizing keyword on either end switches half way
            let keywords = a.width_kw != b.width_kw;
            if keywords {
                out.width_kw = step(&a.width_kw, &b.width_kw, t);
            }
            match prop {
                P::Width => set!(width, |x, y| if keywords {
                    step(x, y, t)
                } else {
                    size_auto(x, y, t)
                }),
                P::MinWidth => set!(min_width, |x, y| size_auto(x, y, t)),
                _ => set!(max_width, |x, y| opt_lp(x, y, t)),
            }
        }
        P::Height => set!(height, |x, y| size_auto(x, y, t)),
        P::MinHeight => set!(min_height, |x, y| size_auto(x, y, t)),
        P::MaxHeight => set!(max_height, |x, y| opt_lp(x, y, t)),
        P::Inset(i) => set!(inset, |x: &[LpAuto; 4], y: &[LpAuto; 4]| {
            let mut v = out.inset.clone();
            v[i as usize] = lp_auto(&x[i as usize], &y[i as usize], t);
            v
        }),
        P::Margin(i) => {
            let i = i as usize;
            out.margin[i] = lp_auto(&a.margin[i], &b.margin[i], t);
        }
        P::Padding(i) => {
            let i = i as usize;
            out.padding[i] = size(&a.padding[i], &b.padding[i], t);
        }
        P::BorderWidth(i) => {
            let i = i as usize;
            out.border_width[i] = positive(a.border_width[i], b.border_width[i]);
        }
        P::BorderColor(i) => {
            let i = i as usize;
            out.border_color[i] = ccolor(a.border_color[i], ca, b.border_color[i], cb, t);
        }
        P::BorderRadius(i) => {
            let i = i as usize;
            out.border_radius[i] = size(&a.border_radius[i], &b.border_radius[i], t);
            out.border_radius_y[i] = size(&a.border_radius_y[i], &b.border_radius_y[i], t);
        }
        P::FontSize => out.font_size = positive(a.font_size, b.font_size),
        P::FontWeight => {
            out.font_weight = num(a.font_weight as f32, b.font_weight as f32)
                .round()
                .clamp(1.0, 1000.0) as u16
        }
        P::LineHeight => out.line_height = line_height(a.line_height, b.line_height, t),
        P::LetterSpacing => out.letter_spacing = num(a.letter_spacing, b.letter_spacing),
        P::WordSpacing => out.word_spacing = num(a.word_spacing, b.word_spacing),
        P::TextIndent => set!(text_indent, |x, y| lp(x, y, t)),
        P::RowGap => {
            set!(row_gap, |x, y| size(x, y, t));
            out.row_gap_normal = a.row_gap_normal && b.row_gap_normal;
        }
        P::ColumnGap => {
            set!(column_gap, |x, y| size(x, y, t));
            out.column_gap_normal = a.column_gap_normal && b.column_gap_normal;
        }
        P::FlexGrow => out.flex_grow = positive(a.flex_grow, b.flex_grow),
        P::FlexShrink => out.flex_shrink = positive(a.flex_shrink, b.flex_shrink),
        P::FlexBasis => set!(flex_basis, |x, y| size_auto(x, y, t)),
        P::GridColumns => {
            let (x, y) = (a.grid_style(), b.grid_style());
            if x.template_columns != y.template_columns {
                out.grid_mut().template_columns =
                    tracks(&x.template_columns, &y.template_columns, t);
            }
        }
        P::GridRows => {
            let (x, y) = (a.grid_style(), b.grid_style());
            if x.template_rows != y.template_rows {
                out.grid_mut().template_rows = tracks(&x.template_rows, &y.template_rows, t);
            }
        }
        P::Order => out.order = int(a.order, b.order),
        P::ZIndex => {
            out.z_index = match (a.z_index, b.z_index) {
                (Some(x), Some(y)) => Some(int(x, y)),
                (x, y) => step(&x, &y, t),
            }
        }
        P::BoxShadow => {
            if a.box_shadow != b.box_shadow {
                out.box_shadow = Arc::new(box_shadows(&a.box_shadow, ca, &b.box_shadow, cb, t));
            } else {
                out.box_shadow = a.box_shadow.clone();
            }
        }
        P::TextShadow => {
            if a.text_shadow != b.text_shadow {
                out.text_shadow = Arc::new(text_shadows(&a.text_shadow, ca, &b.text_shadow, cb, t));
            } else {
                out.text_shadow = a.text_shadow.clone();
            }
        }
        P::Filter => {
            out.filter = if a.filter != b.filter {
                Arc::new(filters(&a.filter, ca, &b.filter, cb, t))
            } else {
                a.filter.clone()
            }
        }
        P::BackdropFilter => {
            out.backdrop_filter = if a.backdrop_filter != b.backdrop_filter {
                Arc::new(filters(&a.backdrop_filter, ca, &b.backdrop_filter, cb, t))
            } else {
                a.backdrop_filter.clone()
            }
        }
        P::ObjectPosition => set!(object_position, |x, y| pair(x, y, t)),
        P::Fill => out.fill = paint(&a.fill, ca, &b.fill, cb, t),
        P::FillOpacity => out.fill_opacity = unit(a.fill_opacity, b.fill_opacity),
        P::Stroke => out.stroke = paint(&a.stroke, ca, &b.stroke, cb, t),
        P::StrokeOpacity => out.stroke_opacity = unit(a.stroke_opacity, b.stroke_opacity),
        P::StrokeWidth => out.stroke_width = positive(a.stroke_width, b.stroke_width),
        P::StrokeDashoffset => {
            out.stroke_dashoffset = num(a.stroke_dashoffset, b.stroke_dashoffset)
        }
        P::StrokeDasharray => {
            out.stroke_dasharray = match (&a.stroke_dasharray, &b.stroke_dasharray) {
                // lists of different lengths repeat to a common one
                (Some(x), Some(y)) if x.len() * y.len() <= 1024 => {
                    let n = if x.len() % y.len().max(1) == 0 {
                        x.len()
                    } else if y.len() % x.len().max(1) == 0 {
                        y.len()
                    } else {
                        x.len() * y.len()
                    };
                    Some(
                        (0..n)
                            .map(|i| positive(x[i % x.len()], y[i % y.len()]))
                            .collect(),
                    )
                }
                (x, y) => step(x, y, t),
            }
        }
        P::StopColor => out.stop_color = ccolor(a.stop_color, ca, b.stop_color, cb, t),
        P::StopOpacity => out.stop_opacity = unit(a.stop_opacity, b.stop_opacity),
    }
}

/// Do `a` and `b` have different values of `prop`?
pub fn differs(a: &ComputedStyle, b: &ComputedStyle, prop: Prop) -> bool {
    match prop {
        P::Opacity => a.opacity != b.opacity,
        P::Visibility => a.visible != b.visible,
        P::Color => a.color != b.color,
        P::BackgroundColor => a.background_color != b.background_color,
        P::BackgroundPosition => a.background_position != b.background_position,
        P::BackgroundSize => a.background_size != b.background_size,
        P::OutlineColor => a.outline_color != b.outline_color,
        P::OutlineWidth => a.outline_width != b.outline_width,
        P::OutlineOffset => a.outline_offset != b.outline_offset,
        P::TextDecorationColor => a.text_decoration.color != b.text_decoration.color,
        P::Transform => a.transform.list != b.transform.list,
        P::TransformOrigin => a.transform.origin != b.transform.origin,
        P::Translate => a.transform.translate != b.transform.translate,
        P::Rotate => a.transform.rotate != b.transform.rotate,
        P::Scale => a.transform.scale != b.transform.scale,
        P::Width => a.width != b.width || a.width_kw.width != b.width_kw.width,
        P::Height => a.height != b.height,
        P::MinWidth => a.min_width != b.min_width || a.width_kw.min != b.width_kw.min,
        P::MinHeight => a.min_height != b.min_height,
        P::MaxWidth => a.max_width != b.max_width || a.width_kw.max != b.width_kw.max,
        P::MaxHeight => a.max_height != b.max_height,
        P::Inset(i) => a.inset[i as usize] != b.inset[i as usize],
        P::Margin(i) => a.margin[i as usize] != b.margin[i as usize],
        P::Padding(i) => a.padding[i as usize] != b.padding[i as usize],
        P::BorderWidth(i) => a.border_width[i as usize] != b.border_width[i as usize],
        P::BorderColor(i) => a.border_color[i as usize] != b.border_color[i as usize],
        P::BorderRadius(i) => {
            let i = i as usize;
            a.border_radius[i] != b.border_radius[i] || a.border_radius_y[i] != b.border_radius_y[i]
        }
        P::FontSize => a.font_size != b.font_size,
        P::FontWeight => a.font_weight != b.font_weight,
        P::LineHeight => a.line_height != b.line_height,
        P::LetterSpacing => a.letter_spacing != b.letter_spacing,
        P::WordSpacing => a.word_spacing != b.word_spacing,
        P::TextIndent => a.text_indent != b.text_indent,
        P::RowGap => a.row_gap != b.row_gap,
        P::ColumnGap => a.column_gap != b.column_gap,
        P::FlexGrow => a.flex_grow != b.flex_grow,
        P::FlexShrink => a.flex_shrink != b.flex_shrink,
        P::FlexBasis => a.flex_basis != b.flex_basis,
        P::GridColumns => a.grid_style().template_columns != b.grid_style().template_columns,
        P::GridRows => a.grid_style().template_rows != b.grid_style().template_rows,
        P::Order => a.order != b.order,
        P::ZIndex => a.z_index != b.z_index,
        P::BoxShadow => a.box_shadow != b.box_shadow,
        P::TextShadow => a.text_shadow != b.text_shadow,
        P::Filter => a.filter != b.filter,
        P::BackdropFilter => a.backdrop_filter != b.backdrop_filter,
        P::ObjectPosition => a.object_position != b.object_position,
        P::Fill => a.fill != b.fill,
        P::FillOpacity => a.fill_opacity != b.fill_opacity,
        P::Stroke => a.stroke != b.stroke,
        P::StrokeOpacity => a.stroke_opacity != b.stroke_opacity,
        P::StrokeWidth => a.stroke_width != b.stroke_width,
        P::StrokeDashoffset => a.stroke_dashoffset != b.stroke_dashoffset,
        P::StrokeDasharray => a.stroke_dasharray != b.stroke_dasharray,
        P::StopColor => a.stop_color != b.stop_color,
        P::StopOpacity => a.stop_opacity != b.stop_opacity,
    }
}

/// Is there anything between the values of `prop` in `a` and `b`, which
/// differ? If not (`auto` and a length, two keywords), a transition of it
/// does not start.
pub fn smooth(a: &ComputedStyle, b: &ComputedStyle, prop: Prop) -> bool {
    // Lists of different functions would mix as matrices, which is not done
    // here: half way is nearer to that than at once.
    if matches!(prop, P::Transform | P::Visibility) {
        return true;
    }
    // tracks that don't mix still switch half way, next to those that do
    let (x, y) = (a.grid_style(), b.grid_style());
    match prop {
        P::GridColumns => return same_tracks(&x.template_columns, &y.template_columns),
        P::GridRows => return same_tracks(&x.template_rows, &y.template_rows),
        _ => {}
    }
    // What only switches half way shows an end everywhere else. The mix of
    // two numbers that are close is an end after rounding too, but not well
    // outside of them.
    let mut v = a.clone();
    [(-1.0, a), (0.25, a), (2.0, b)]
        .into_iter()
        .any(|(t, end)| {
            interpolate(&mut v, a, b, prop, t);
            differs(&v, end, prop)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn styles(a: &str, b: &str) -> [ComputedStyle; 2] {
        let (root, u) = (ComputedStyle::default(), Default::default());
        [a, b].map(|css| {
            let mut s = root.clone();
            for d in crate::parser::parse_inline_style(css) {
                s.apply(&d.name, &d.value, &root, &u);
            }
            s
        })
    }

    fn is_smooth(a: &str, b: &str) -> bool {
        let [a, b] = styles(a, b);
        let mut all = Prop::all().filter(|&p| differs(&a, &b, p));
        all.next().is_some_and(|p| smooth(&a, &b, p))
    }

    #[test]
    fn values_with_nothing_between_them_are_not_smooth() {
        for (a, b) in [
            ("height: 0", "height: auto"),
            ("max-height: none", "max-height: 10px"),
            ("z-index: auto", "z-index: 5"),
            ("line-height: normal", "line-height: 2"),
            ("grid-template-rows: 0fr", "grid-template-rows: 0fr 1fr"),
            ("grid-template-rows: 0fr", "grid-template-rows: none"),
            ("box-shadow: 0 0 1px red", "box-shadow: inset 0 0 1px red"),
        ] {
            assert!(!is_smooth(a, b), "{a} {b}");
            assert!(!is_smooth(b, a), "{b} {a}");
        }
        for (a, b) in [
            ("height: 0", "height: 50%"),
            ("height: 0", "height: 0.5px"),
            ("z-index: 0", "z-index: 1"),
            ("order: 0", "order: 1"),
            ("color: #000000", "color: #000001"),
            ("opacity: 0", "opacity: 1"),
            ("visibility: hidden", "visibility: visible"),
            ("width: 100%", "width: calc(100% - 20px)"),
            ("width: 100%", "width: min(50%, 20px)"),
            ("grid-template-rows: 0fr", "grid-template-rows: 1fr"),
            ("grid-template-rows: 0fr", "grid-template-rows: auto"),
        ] {
            assert!(is_smooth(a, b), "{a} {b}");
            assert!(is_smooth(b, a), "{b} {a}");
        }
    }

    #[test]
    fn sums_stay_sums() {
        let [a, b] = styles("width: calc(100% - 20px)", "width: calc((50% + 10px) * 2)");
        let mut v = a.clone();
        interpolate(&mut v, &a, &b, P::Width, 0.5);
        let [want, _] = styles("width: calc(100% + 0px)", "");
        assert_eq!(v.width, want.width);
    }

    #[test]
    fn grid_tracks_mix_one_by_one() {
        let [a, b] = styles(
            "grid-template-columns: 10px 0fr minmax(10px, 1fr) auto",
            "grid-template-columns: 20px 1fr minmax(20px, 3fr) 9px",
        );
        let mut v = a.clone();
        interpolate(&mut v, &a, &b, P::GridColumns, 0.25);
        let [want, _] = styles(
            "grid-template-columns: 12.5px 0.25fr minmax(12.5px, 1.5fr) auto",
            "",
        );
        assert_eq!(v.grid_style(), want.grid_style());
    }
}
