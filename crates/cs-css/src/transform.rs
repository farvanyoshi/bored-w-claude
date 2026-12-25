//! CSS 2D transforms: the affine matrix, the `transform` function list and
//! the parsers for `transform`, `transform-origin`, `translate`, `rotate`
//! and `scale`. 3D functions are reduced to their 2D projection (no
//! perspective): `translate3d(x, y, z)` is `translate(x, y)`,
//! `rotateX(a)` is `scaleY(cos a)`, `matrix3d` keeps its 2D part, and
//! `perspective()` is ignored.

use crate::parser::Cv;
use crate::tokenizer::Token;
use crate::values::{parse_lp, Lp, UnitCtx};

/// An affine matrix: `x' = a*x + c*y + e`, `y' = b*x + d*y + f`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub e: f32,
    pub f: f32,
}

/// Matrix entries beyond this magnitude are treated as degenerate: the
/// element is not painted (and no geometry is derived from the matrix).
pub const MAX_ENTRY: f32 = 1.0e7;

impl Mat {
    pub const IDENTITY: Mat = Mat {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    pub fn translate(x: f32, y: f32) -> Mat {
        Mat {
            e: x,
            f: y,
            ..Mat::IDENTITY
        }
    }
    pub fn scale(x: f32, y: f32) -> Mat {
        Mat {
            a: x,
            d: y,
            ..Mat::IDENTITY
        }
    }
    /// Rotation by `r` radians, clockwise on screen (y points down).
    pub fn rotate(r: f32) -> Mat {
        let (s, c) = (r % std::f32::consts::TAU).sin_cos();
        Mat {
            a: c,
            b: s,
            c: -s,
            d: c,
            e: 0.0,
            f: 0.0,
        }
    }
    pub fn skew(ax: f32, ay: f32) -> Mat {
        Mat {
            c: ax.tan(),
            b: ay.tan(),
            ..Mat::IDENTITY
        }
    }

    /// `self * o`: apply `o` first, then `self`.
    pub fn mul(&self, o: &Mat) -> Mat {
        Mat {
            a: self.a * o.a + self.c * o.b,
            b: self.b * o.a + self.d * o.b,
            c: self.a * o.c + self.c * o.d,
            d: self.b * o.c + self.d * o.d,
            e: self.a * o.e + self.c * o.f + self.e,
            f: self.b * o.e + self.d * o.f + self.f,
        }
    }

    pub fn apply(&self, x: f32, y: f32) -> (f32, f32) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    pub fn det(&self) -> f32 {
        self.a * self.d - self.b * self.c
    }

    pub fn is_identity(&self) -> bool {
        *self == Mat::IDENTITY
    }

    /// Only a translation (a linear part of exactly the identity).
    pub fn is_translation(&self) -> bool {
        self.a == 1.0 && self.b == 0.0 && self.c == 0.0 && self.d == 1.0
    }

    /// Finite, bounded and invertible.
    pub fn is_usable(&self) -> bool {
        let v = [self.a, self.b, self.c, self.d, self.e, self.f];
        v.iter().all(|x| x.is_finite() && x.abs() <= MAX_ENTRY)
            && self.det().is_finite()
            && self.det().abs() > 1.0e-9
    }

    pub fn inverse(&self) -> Option<Mat> {
        let det = self.det();
        if !det.is_finite() || det.abs() < 1.0e-12 {
            return None;
        }
        let id = 1.0 / det;
        let a = self.d * id;
        let b = -self.b * id;
        let c = -self.c * id;
        let d = self.a * id;
        let m = Mat {
            a,
            b,
            c,
            d,
            e: -(a * self.e + c * self.f),
            f: -(b * self.e + d * self.f),
        };
        let v = [m.a, m.b, m.c, m.d, m.e, m.f];
        v.iter().all(|x| x.is_finite()).then_some(m)
    }

    /// Axis-aligned bounds `(x0, y0, x1, y1)` of the rectangle's image.
    pub fn bounds(&self, x: f32, y: f32, w: f32, h: f32) -> (f32, f32, f32, f32) {
        let pts = [
            self.apply(x, y),
            self.apply(x + w, y),
            self.apply(x, y + h),
            self.apply(x + w, y + h),
        ];
        let mut r = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for (px, py) in pts {
            r.0 = r.0.min(px);
            r.1 = r.1.min(py);
            r.2 = r.2.max(px);
            r.3 = r.3.max(py);
        }
        r
    }
}

/// One function of a `transform` list, with lengths still unresolved.
#[derive(Clone, Debug, PartialEq)]
pub enum TfOp {
    Translate(Lp, Lp),
    Scale(f32, f32),
    /// Radians.
    Rotate(f32),
    /// Radians.
    Skew(f32, f32),
    Matrix(Mat),
}

impl TfOp {
    pub fn matrix(&self, w: f32, h: f32) -> Mat {
        match self {
            TfOp::Translate(x, y) => Mat::translate(x.resolve(w), y.resolve(h)),
            TfOp::Scale(x, y) => Mat::scale(*x, *y),
            TfOp::Rotate(r) => Mat::rotate(*r),
            TfOp::Skew(a, b) => Mat::skew(*a, *b),
            TfOp::Matrix(m) => *m,
        }
    }
}

/// The transform-related properties of one element.
#[derive(Clone, Debug, PartialEq)]
pub struct TransformStyle {
    pub list: Vec<TfOp>,
    pub origin: (Lp, Lp),
    pub translate: Option<(Lp, Lp)>,
    pub rotate: Option<f32>,
    pub scale: Option<(f32, f32)>,
}

impl Default for TransformStyle {
    fn default() -> Self {
        TransformStyle {
            list: Vec::new(),
            origin: (Lp::Pct(50.0), Lp::Pct(50.0)),
            translate: None,
            rotate: None,
            scale: None,
        }
    }
}

impl TransformStyle {
    /// Does any of the properties apply a transform? (This is what makes a
    /// stacking context and a containing block.)
    pub fn is_set(&self) -> bool {
        !self.list.is_empty()
            || self.translate.is_some()
            || self.rotate.is_some()
            || self.scale.is_some()
    }

    /// The matrix mapping the border box's local coordinates (origin at its
    /// top left, size `w` x `h`) to the parent's: translate to the origin,
    /// `translate`, `rotate`, `scale`, then the `transform` list, and back.
    pub fn matrix(&self, w: f32, h: f32) -> Option<Mat> {
        if !self.is_set() {
            return None;
        }
        let ox = self.origin.0.resolve(w);
        let oy = self.origin.1.resolve(h);
        let mut m = Mat::translate(ox, oy);
        if let Some((x, y)) = &self.translate {
            m = m.mul(&Mat::translate(x.resolve(w), y.resolve(h)));
        }
        if let Some(r) = self.rotate {
            m = m.mul(&Mat::rotate(r));
        }
        if let Some((x, y)) = self.scale {
            m = m.mul(&Mat::scale(x, y));
        }
        for op in &self.list {
            m = m.mul(&op.matrix(w, h));
        }
        Some(m.mul(&Mat::translate(-ox, -oy)))
    }
}

fn angle(cv: &Cv) -> Option<f32> {
    let v = match cv {
        Cv::Tok(Token::Dimension(v, unit)) => {
            let v = *v;
            match unit.to_ascii_lowercase().as_str() {
                "deg" => v.to_radians(),
                "rad" => v,
                "grad" => v * std::f64::consts::PI / 200.0,
                "turn" => v * std::f64::consts::TAU,
                _ => return None,
            }
        }
        Cv::Tok(Token::Number(v, _)) if *v == 0.0 => 0.0,
        _ => crate::values::parse_angle(cv)?.to_radians() as f64,
    };
    let v = v as f32;
    // whole turns are kept (`rotate(0)` to `rotate(360deg)` turns once when
    // animated); a huge angle is only its remainder, so sin/cos stay exact
    let v = if v.abs() > 1000.0 * std::f32::consts::TAU {
        v % std::f32::consts::TAU
    } else {
        v
    };
    v.is_finite().then_some(v)
}

fn num(cv: &Cv) -> Option<f32> {
    match cv {
        Cv::Tok(Token::Number(v, _)) => Some(*v as f32).filter(|v| v.is_finite()),
        Cv::Tok(Token::Percentage(p)) => Some(*p as f32 / 100.0),
        _ => plain_num(cv),
    }
}

fn plain_num(cv: &Cv) -> Option<f32> {
    match cv {
        Cv::Tok(Token::Number(v, _)) => Some(*v as f32).filter(|v| v.is_finite()),
        _ => crate::values::parse_number(cv),
    }
}

/// Arguments of a function split at commas, whitespace dropped.
fn args(a: &[Cv]) -> Vec<Vec<&Cv>> {
    let mut out: Vec<Vec<&Cv>> = vec![Vec::new()];
    for c in a {
        match c {
            Cv::Tok(Token::Comma) => out.push(Vec::new()),
            c if c.is_ws() => {}
            c => out.last_mut().unwrap().push(c),
        }
    }
    out
}

fn one<'a>(a: &[Vec<&'a Cv>]) -> Option<Vec<&'a Cv>> {
    a.iter()
        .map(|p| if p.len() == 1 { Some(p[0]) } else { None })
        .collect()
}

fn op(name: &str, a: &[Cv], u: &UnitCtx) -> Option<Option<TfOp>> {
    let args = args(a);
    let v = one(&args)?;
    let lp = |i: usize| parse_lp(v[i], u);
    let n = v.len();
    let r = match (name.to_ascii_lowercase().as_str(), n) {
        ("translate", 1) => Some(TfOp::Translate(lp(0)?, Lp::ZERO)),
        ("translate", 2) => Some(TfOp::Translate(lp(0)?, lp(1)?)),
        ("translatex", 1) => Some(TfOp::Translate(lp(0)?, Lp::ZERO)),
        ("translatey", 1) => Some(TfOp::Translate(Lp::ZERO, lp(0)?)),
        ("translatez", 1) => {
            lp(0)?;
            None
        }
        ("translate3d", 3) => {
            lp(2)?;
            Some(TfOp::Translate(lp(0)?, lp(1)?))
        }
        ("scale", 1) => {
            let s = num(v[0])?;
            Some(TfOp::Scale(s, s))
        }
        ("scale", 2) => Some(TfOp::Scale(num(v[0])?, num(v[1])?)),
        ("scalex", 1) => Some(TfOp::Scale(num(v[0])?, 1.0)),
        ("scaley", 1) => Some(TfOp::Scale(1.0, num(v[0])?)),
        ("scalez", 1) => {
            num(v[0])?;
            None
        }
        ("scale3d", 3) => {
            num(v[2])?;
            Some(TfOp::Scale(num(v[0])?, num(v[1])?))
        }
        ("rotate" | "rotatez", 1) => Some(TfOp::Rotate(angle(v[0])?)),
        ("rotatex", 1) => Some(TfOp::Scale(1.0, angle(v[0])?.cos())),
        ("rotatey", 1) => Some(TfOp::Scale(angle(v[0])?.cos(), 1.0)),
        ("rotate3d", 4) => {
            let (x, y, z) = (plain_num(v[0])?, plain_num(v[1])?, plain_num(v[2])?);
            let a = angle(v[3])?;
            if x == 0.0 && y == 0.0 && z != 0.0 {
                Some(TfOp::Rotate(if z > 0.0 { a } else { -a }))
            } else {
                None
            }
        }
        ("skew", 1) => Some(TfOp::Skew(angle(v[0])?, 0.0)),
        ("skew", 2) => Some(TfOp::Skew(angle(v[0])?, angle(v[1])?)),
        ("skewx", 1) => Some(TfOp::Skew(angle(v[0])?, 0.0)),
        ("skewy", 1) => Some(TfOp::Skew(0.0, angle(v[0])?)),
        ("matrix", 6) => {
            let m: Vec<f32> = v.iter().map(|c| plain_num(c)).collect::<Option<_>>()?;
            Some(TfOp::Matrix(Mat {
                a: m[0],
                b: m[1],
                c: m[2],
                d: m[3],
                e: m[4],
                f: m[5],
            }))
        }
        ("matrix3d", 16) => {
            let m: Vec<f32> = v.iter().map(|c| plain_num(c)).collect::<Option<_>>()?;
            Some(TfOp::Matrix(Mat {
                a: m[0],
                b: m[1],
                c: m[4],
                d: m[5],
                e: m[12],
                f: m[13],
            }))
        }
        ("perspective", 1) => None,
        _ => return None,
    };
    Some(r)
}

/// Parse a `transform` value: `none` or a list of functions. `None` if
/// invalid.
pub fn parse_transform(items: &[&Cv], u: &UnitCtx) -> Option<Vec<TfOp>> {
    if items.len() == 1
        && items[0]
            .ident()
            .is_some_and(|k| k.eq_ignore_ascii_case("none"))
    {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    for c in items {
        let Cv::Func(name, a) = c else { return None };
        if let Some(o) = op(name, a, u)? {
            out.push(o);
        }
        if out.len() > 64 {
            return None;
        }
    }
    Some(out)
}

pub fn parse_translate(items: &[&Cv], u: &UnitCtx) -> Option<Option<(Lp, Lp)>> {
    if items.len() == 1
        && items[0]
            .ident()
            .is_some_and(|k| k.eq_ignore_ascii_case("none"))
    {
        return Some(None);
    }
    match items.len() {
        1 => Some(Some((parse_lp(items[0], u)?, Lp::ZERO))),
        2 | 3 => {
            if let Some(z) = items.get(2) {
                parse_lp(z, u)?;
            }
            Some(Some((parse_lp(items[0], u)?, parse_lp(items[1], u)?)))
        }
        _ => None,
    }
}

pub fn parse_scale(items: &[&Cv]) -> Option<Option<(f32, f32)>> {
    if items.len() == 1
        && items[0]
            .ident()
            .is_some_and(|k| k.eq_ignore_ascii_case("none"))
    {
        return Some(None);
    }
    match items.len() {
        1 => {
            let s = num(items[0])?;
            Some(Some((s, s)))
        }
        2 | 3 => {
            if let Some(z) = items.get(2) {
                num(z)?;
            }
            Some(Some((num(items[0])?, num(items[1])?)))
        }
        _ => None,
    }
}

/// `rotate`: `none | <angle> | z <angle> | 0 0 1 <angle>`; rotation about
/// another axis has no 2D effect here and is dropped.
pub fn parse_rotate(items: &[&Cv]) -> Option<Option<f32>> {
    let kw = |c: &Cv| c.ident().map(|s| s.to_ascii_lowercase());
    if items.len() == 1 && kw(items[0]).as_deref() == Some("none") {
        return Some(None);
    }
    match items.len() {
        1 => Some(Some(angle(items[0])?)),
        2 => {
            let k = kw(items[0])?;
            let a = angle(items[1])?;
            match k.as_str() {
                "z" => Some(Some(a)),
                "x" | "y" => Some(None),
                _ => None,
            }
        }
        4 => {
            let (x, y, z) = (
                plain_num(items[0])?,
                plain_num(items[1])?,
                plain_num(items[2])?,
            );
            let a = angle(items[3])?;
            if x == 0.0 && y == 0.0 && z != 0.0 {
                Some(Some(if z > 0.0 { a } else { -a }))
            } else {
                Some(None)
            }
        }
        _ => None,
    }
}

/// `transform-origin`: one to three of keywords, lengths and percentages
/// (the z offset is checked and dropped).
pub fn parse_origin(items: &[&Cv], u: &UnitCtx) -> Option<(Lp, Lp)> {
    if items.is_empty() || items.len() > 3 {
        return None;
    }
    if items.len() == 3 {
        parse_lp(items[2], u)?;
    }
    // (value, axis the keyword fixes, is a keyword)
    let comp = |cv: &Cv| -> Option<(Lp, Option<bool>, bool)> {
        match cv.ident().map(|s| s.to_ascii_lowercase()).as_deref() {
            Some("left") => Some((Lp::Pct(0.0), Some(true), true)),
            Some("right") => Some((Lp::Pct(100.0), Some(true), true)),
            Some("top") => Some((Lp::Pct(0.0), Some(false), true)),
            Some("bottom") => Some((Lp::Pct(100.0), Some(false), true)),
            Some("center") => Some((Lp::Pct(50.0), None, true)),
            Some(_) => None,
            None => parse_lp(cv, u).map(|l| (l, None, false)),
        }
    };
    let a = comp(items[0])?;
    if items.len() == 1 {
        return Some(if a.1 == Some(false) {
            (Lp::Pct(50.0), a.0)
        } else {
            (a.0, Lp::Pct(50.0))
        });
    }
    let b = comp(items[1])?;
    if a.1 == Some(false) || b.1 == Some(true) {
        // swapped order: both must be keywords, one per axis
        if !a.2 || !b.2 || a.1 == Some(true) || b.1 == Some(false) {
            return None;
        }
        Some((b.0, a.0))
    } else {
        Some((a.0, b.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::ComputedStyle;

    fn u() -> UnitCtx {
        UnitCtx {
            font_size: 16.0,
            root_font_size: 16.0,
            vw: 800.0,
            vh: 600.0,
            x_height: 0.5,
            ..Default::default()
        }
    }

    fn style(decls: &[(&str, &str)]) -> ComputedStyle {
        let parent = ComputedStyle::default();
        let mut s = ComputedStyle::default();
        for (n, v) in decls {
            let cv = crate::parser::parse_component_values(v);
            assert!(s.apply(n, &cv, &parent, &u()), "{n}: {v} rejected");
        }
        s
    }

    fn rejected(n: &str, v: &str) -> bool {
        let cv = crate::parser::parse_component_values(v);
        !ComputedStyle::default().apply(n, &cv, &ComputedStyle::default(), &u())
    }

    fn near(a: (f32, f32), b: (f32, f32)) {
        assert!(
            (a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3,
            "{a:?} != {b:?}"
        );
    }

    fn m(decls: &[(&str, &str)], w: f32, h: f32) -> Mat {
        style(decls).transform.matrix(w, h).unwrap()
    }

    #[test]
    fn translate_family() {
        near(
            m(&[("transform", "translate(10px, 20px)")], 100.0, 50.0).apply(0.0, 0.0),
            (10.0, 20.0),
        );
        near(
            m(&[("transform", "translate(10px)")], 100.0, 50.0).apply(0.0, 0.0),
            (10.0, 0.0),
        );
        near(
            m(&[("transform", "translateX(5px)")], 100.0, 50.0).apply(0.0, 0.0),
            (5.0, 0.0),
        );
        near(
            m(&[("transform", "translateY(-5px)")], 100.0, 50.0).apply(0.0, 0.0),
            (0.0, -5.0),
        );
        // percentages are of the border box
        near(
            m(&[("transform", "translate(50%, 100%)")], 100.0, 40.0).apply(0.0, 0.0),
            (50.0, 40.0),
        );
        near(
            m(&[("transform", "translate3d(1px, 2px, 3px)")], 10.0, 10.0).apply(0.0, 0.0),
            (1.0, 2.0),
        );
    }

    #[test]
    fn scale_family() {
        // the default origin is the centre
        near(
            m(&[("transform", "scale(2)")], 20.0, 10.0).apply(0.0, 0.0),
            (-10.0, -5.0),
        );
        near(
            m(&[("transform", "scale(2, 3)")], 20.0, 10.0).apply(20.0, 10.0),
            (30.0, 20.0),
        );
        near(
            m(&[("transform", "scaleX(2)")], 20.0, 10.0).apply(20.0, 10.0),
            (30.0, 10.0),
        );
        near(
            m(&[("transform", "scaleY(0.5)")], 20.0, 10.0).apply(20.0, 10.0),
            (20.0, 7.5),
        );
        near(
            m(&[("transform", "scale(150%)")], 20.0, 10.0).apply(10.0, 5.0),
            (10.0, 5.0),
        );
    }

    #[test]
    fn rotate_units() {
        for v in ["90deg", "0.25turn", "100grad", "1.5707963rad"] {
            let mm = m(
                &[
                    ("transform", &format!("rotate({v})")),
                    ("transform-origin", "0 0"),
                ],
                20.0,
                10.0,
            );
            near(mm.apply(10.0, 0.0), (0.0, 10.0));
        }
    }

    #[test]
    fn rotate_90_about_the_centre_swaps_the_box() {
        let mm = m(&[("transform", "rotate(90deg)")], 20.0, 10.0);
        let (x0, y0, x1, y1) = mm.bounds(0.0, 0.0, 20.0, 10.0);
        near((x0, y0), (5.0, -5.0));
        near((x1, y1), (15.0, 15.0));
    }

    #[test]
    fn skew_and_matrix() {
        let mm = m(
            &[("transform", "skewX(45deg)"), ("transform-origin", "0 0")],
            10.0,
            10.0,
        );
        near(mm.apply(0.0, 10.0), (10.0, 10.0));
        let mm = m(
            &[("transform", "skewY(45deg)"), ("transform-origin", "0 0")],
            10.0,
            10.0,
        );
        near(mm.apply(10.0, 0.0), (10.0, 10.0));
        let mm = m(
            &[("transform", "skew(45deg, 0)"), ("transform-origin", "0 0")],
            10.0,
            10.0,
        );
        near(mm.apply(0.0, 10.0), (10.0, 10.0));
        let mm = m(
            &[
                ("transform", "matrix(1, 0, 0, 1, 7, 9)"),
                ("transform-origin", "0 0"),
            ],
            10.0,
            10.0,
        );
        near(mm.apply(1.0, 1.0), (8.0, 10.0));
        let mm = m(
            &[("transform", "matrix3d(1,0,0,0, 0,1,0,0, 0,0,1,0, 4,5,6,1)")],
            10.0,
            10.0,
        );
        near(mm.apply(0.0, 0.0), (4.0, 5.0));
    }

    #[test]
    fn composition_applies_right_to_left() {
        // translate then scale: scale first, then the translation
        let mm = m(
            &[
                ("transform", "translate(10px, 0) scale(2)"),
                ("transform-origin", "0 0"),
            ],
            10.0,
            10.0,
        );
        near(mm.apply(1.0, 1.0), (12.0, 2.0));
        let mm = m(
            &[
                ("transform", "scale(2) translate(10px, 0)"),
                ("transform-origin", "0 0"),
            ],
            10.0,
            10.0,
        );
        near(mm.apply(1.0, 1.0), (22.0, 2.0));
    }

    #[test]
    fn origin_forms() {
        let o = |v: &str| style(&[("transform-origin", v)]).transform.origin;
        assert_eq!(o("left top"), (Lp::Pct(0.0), Lp::Pct(0.0)));
        assert_eq!(o("top left"), (Lp::Pct(0.0), Lp::Pct(0.0)));
        assert_eq!(o("right"), (Lp::Pct(100.0), Lp::Pct(50.0)));
        assert_eq!(o("bottom"), (Lp::Pct(50.0), Lp::Pct(100.0)));
        assert_eq!(o("10px 20%"), (Lp::Px(10.0), Lp::Pct(20.0)));
        assert_eq!(o("center 5px"), (Lp::Pct(50.0), Lp::Px(5.0)));
        assert_eq!(o("10px 20px 30px"), (Lp::Px(10.0), Lp::Px(20.0)));
        assert!(rejected("transform-origin", "10px left"));
        assert!(rejected("transform-origin", "top bottom"));
        let mm = m(
            &[
                ("transform", "rotate(180deg)"),
                ("transform-origin", "100% 0"),
            ],
            20.0,
            10.0,
        );
        near(mm.apply(0.0, 0.0), (40.0, 0.0));
        let mm = m(
            &[("transform", "scale(2)"), ("transform-origin", "10px 10px")],
            20.0,
            20.0,
        );
        near(mm.apply(10.0, 10.0), (10.0, 10.0));
        near(mm.apply(20.0, 10.0), (30.0, 10.0));
    }

    #[test]
    fn individual_properties_compose_in_order() {
        // translate, rotate, scale, then transform
        let mm = m(
            &[
                ("translate", "10px 20px"),
                ("scale", "2"),
                ("transform-origin", "0 0"),
            ],
            10.0,
            10.0,
        );
        near(mm.apply(1.0, 1.0), (12.0, 22.0));
        let mm = m(
            &[("rotate", "90deg"), ("transform-origin", "0 0")],
            10.0,
            10.0,
        );
        near(mm.apply(1.0, 0.0), (0.0, 1.0));
        let mm = m(
            &[
                ("rotate", "90deg"),
                ("transform", "translate(10px, 0)"),
                ("transform-origin", "0 0"),
            ],
            10.0,
            10.0,
        );
        near(mm.apply(0.0, 0.0), (0.0, 10.0));
        let s = style(&[("scale", "none"), ("rotate", "none"), ("translate", "none")]);
        assert!(!s.transform.is_set());
    }

    #[test]
    fn invalid_values_are_rejected() {
        assert!(rejected("transform", "rotate(90)"));
        assert!(rejected("transform", "rotate(90px)"));
        assert!(rejected("transform", "translate()"));
        assert!(rejected("transform", "scale(a)"));
        assert!(rejected("transform", "foo(1)"));
        assert!(rejected("transform", "translate(1px) 3"));
        assert!(rejected("transform", "matrix(1,2,3)"));
        assert!(rejected("scale", "1px"));
        assert!(!rejected("transform", "rotate(0)"));
        assert!(!rejected("transform", "none"));
    }

    #[test]
    fn three_d_functions_project_to_2d() {
        let mm = m(
            &[("transform", "rotateX(60deg)"), ("transform-origin", "0 0")],
            10.0,
            10.0,
        );
        near(mm.apply(10.0, 10.0), (10.0, 5.0));
        assert!(
            !style(&[("transform", "perspective(100px) translateZ(5px)")])
                .transform
                .is_set()
        );
        let mm = m(
            &[
                ("transform", "rotate3d(0, 0, 1, 90deg)"),
                ("transform-origin", "0 0"),
            ],
            10.0,
            10.0,
        );
        near(mm.apply(1.0, 0.0), (0.0, 1.0));
    }

    #[test]
    fn degenerate_matrices_are_unusable() {
        assert!(!m(&[("transform", "scale(0)")], 10.0, 10.0).is_usable());
        assert!(!m(&[("transform", "matrix(1e30, 0, 0, 1, 0, 0)")], 10.0, 10.0).is_usable());
        assert!(!m(&[("transform", "scale(1e30)")], 10.0, 10.0).is_usable());
        assert!(m(&[("transform", "rotate(1e30deg)")], 10.0, 10.0).is_usable());
        assert!(m(&[("transform", "scale(2)")], 10.0, 10.0)
            .inverse()
            .is_some());
        assert!(m(&[("transform", "scale(0)")], 10.0, 10.0)
            .inverse()
            .is_none());
    }

    #[test]
    fn inherit_initial_and_not_inherited() {
        let p = ComputedStyle {
            transform: style(&[("transform", "scale(2)")]).transform,
            ..Default::default()
        };
        let child = ComputedStyle::inherit_from(&p);
        assert!(!child.transform.is_set());
        let mut c = ComputedStyle::default();
        let cv = crate::parser::parse_component_values("inherit");
        assert!(c.apply("transform", &cv, &p, &u()));
        assert!(c.transform.is_set());
        let cv = crate::parser::parse_component_values("initial");
        assert!(c.apply("transform", &cv, &p, &u()));
        assert!(!c.transform.is_set());
    }
}
