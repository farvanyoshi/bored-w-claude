//! CSS Values 4 math functions: `calc()`, `min()`, `max()`, `clamp()`,
//! `round()`, `mod()`, `rem()`, the trigonometric and exponential
//! functions, `abs()` and `sign()`, with type checking.

use crate::parser::{split_commas, Cv};
use crate::tokenizer::Token;
use crate::values::{unit_to_px, Calc, UnitCtx};

/// The functions that are not plain arithmetic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MathFn {
    RoundNearest,
    RoundUp,
    RoundDown,
    RoundToZero,
    Mod,
    Rem,
    Abs,
    Sign,
    Progress,
    Hypot,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Atan2,
    Pow,
    Sqrt,
    Log,
    Exp,
}

/// `round()` and friends with an infinite step (CSS Values 4, 10.4.1).
fn round(f: MathFn, a: f32, b: f32) -> f32 {
    if b == 0.0 || a.is_nan() || b.is_nan() || (a.is_infinite() && b.is_infinite()) {
        return f32::NAN;
    }
    if a.is_infinite() {
        return a;
    }
    if b.is_infinite() {
        return match f {
            MathFn::RoundUp if a > 0.0 => f32::INFINITY,
            MathFn::RoundDown if a < 0.0 => f32::NEG_INFINITY,
            _ => 0.0,
        };
    }
    let (b, q) = (b.abs(), a / b.abs());
    b * match f {
        MathFn::RoundUp => q.ceil(),
        MathFn::RoundDown => q.floor(),
        MathFn::RoundToZero => q.trunc(),
        // halfway cases go up
        _ => (q + 0.5).floor(),
    }
}

impl MathFn {
    /// Angles are in degrees.
    pub fn eval(self, v: &[f32]) -> f32 {
        let a = v.first().copied().unwrap_or(f32::NAN);
        let b = v.get(1).copied().unwrap_or(1.0);
        match self {
            MathFn::RoundNearest | MathFn::RoundUp | MathFn::RoundDown | MathFn::RoundToZero => {
                round(self, a, b)
            }
            MathFn::Mod if b.is_infinite() && a.is_finite() => {
                if a == 0.0 || (a < 0.0) == (b < 0.0) {
                    a
                } else {
                    f32::NAN
                }
            }
            MathFn::Mod => a - b * (a / b).floor(),
            MathFn::Rem => a % b,
            MathFn::Abs => a.abs(),
            MathFn::Sign if a == 0.0 || a.is_nan() => a,
            MathFn::Sign => a.signum(),
            MathFn::Progress => {
                let c = v.get(2).copied().unwrap_or(f32::NAN);
                ((a - b) / (c - b)).clamp(0.0, 1.0)
            }
            MathFn::Hypot => v.iter().map(|x| x * x).sum::<f32>().sqrt(),
            MathFn::Sin => (a as f64).to_radians().sin() as f32,
            MathFn::Cos => (a as f64).to_radians().cos() as f32,
            MathFn::Tan => (a as f64).to_radians().tan() as f32,
            MathFn::Asin => a.asin().to_degrees(),
            MathFn::Acos => a.acos().to_degrees(),
            MathFn::Atan => a.atan().to_degrees(),
            MathFn::Atan2 => a.atan2(b).to_degrees(),
            MathFn::Pow => a.powf(b),
            MathFn::Sqrt => a.sqrt(),
            MathFn::Log if v.len() == 2 => a.ln() / b.ln(),
            MathFn::Log => a.ln(),
            MathFn::Exp => a.exp(),
        }
    }
}

/// The type of a calculation: the powers of length (a percentage counts as
/// one), angle and time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ty {
    pub len: i8,
    pub angle: i8,
    pub time: i8,
}

impl Ty {
    pub const NUM: Ty = Ty {
        len: 0,
        angle: 0,
        time: 0,
    };
    pub const LEN: Ty = Ty { len: 1, ..Ty::NUM };
    pub const ANGLE: Ty = Ty {
        angle: 1,
        ..Ty::NUM
    };
    pub const TIME: Ty = Ty { time: 1, ..Ty::NUM };

    fn times(self, o: Ty, sign: i8) -> Option<Ty> {
        let f = |a: i8, b: i8| a.checked_add(b.checked_mul(sign)?);
        Some(Ty {
            len: f(self.len, o.len)?,
            angle: f(self.angle, o.angle)?,
            time: f(self.time, o.time)?,
        })
    }
}

type Typed = (Calc, Ty);

/// Is `f` a math function?
pub fn is_math(f: &str) -> bool {
    matches!(
        f,
        "calc"
            | "-webkit-calc"
            | "-moz-calc"
            | "min"
            | "max"
            | "clamp"
            | "round"
            | "mod"
            | "rem"
            | "abs"
            | "sign"
            | "progress"
            | "hypot"
            | "sin"
            | "cos"
            | "tan"
            | "asin"
            | "acos"
            | "atan"
            | "atan2"
            | "pow"
            | "sqrt"
            | "log"
            | "exp"
    )
}

/// An angle in degrees or a time in seconds.
pub fn other_unit(v: f64, unit: &str) -> Option<(f32, Ty)> {
    let (k, ty) = match unit {
        "deg" => (1.0, Ty::ANGLE),
        "grad" => (0.9, Ty::ANGLE),
        "rad" => (180.0 / std::f64::consts::PI, Ty::ANGLE),
        "turn" => (360.0, Ty::ANGLE),
        "s" => (1.0, Ty::TIME),
        "ms" => (0.001, Ty::TIME),
        _ => return None,
    };
    Some(((v * k) as f32, ty))
}

fn sum(cvs: &[Cv], u: &UnitCtx) -> Option<Typed> {
    let mut pos = 0;
    let mut left = product(cvs, &mut pos, u)?;
    while pos < cvs.len() {
        // `+` and `-` need white space on both sides
        let minus = match &cvs[pos] {
            Cv::Tok(Token::Delim('+')) => false,
            Cv::Tok(Token::Delim('-')) => true,
            _ => return None,
        };
        if !cvs[pos - 1].is_ws() || !cvs.get(pos + 1)?.is_ws() {
            return None;
        }
        pos += 1;
        let (r, ty) = product(cvs, &mut pos, u)?;
        if ty != left.1 {
            return None;
        }
        let (l, r) = (Box::new(left.0), Box::new(r));
        left.0 = fold(if minus {
            Calc::Sub(l, r)
        } else {
            Calc::Add(l, r)
        });
    }
    Some(left)
}

fn skip_ws(cvs: &[Cv], pos: &mut usize) {
    while cvs.get(*pos).is_some_and(Cv::is_ws) {
        *pos += 1;
    }
}

fn product(cvs: &[Cv], pos: &mut usize, u: &UnitCtx) -> Option<Typed> {
    skip_ws(cvs, pos);
    let mut left = value(cvs.get(*pos)?, u)?;
    *pos += 1;
    loop {
        skip_ws(cvs, pos);
        let div = match cvs.get(*pos) {
            Some(Cv::Tok(Token::Delim('*'))) => false,
            Some(Cv::Tok(Token::Delim('/'))) => true,
            _ => return Some(left),
        };
        *pos += 1;
        skip_ws(cvs, pos);
        let (r, ty) = value(cvs.get(*pos)?, u)?;
        *pos += 1;
        let (l, r) = (Box::new(left.0), Box::new(r));
        left = if div {
            (fold(Calc::Div(l, r)), left.1.times(ty, -1)?)
        } else {
            (fold(Calc::Mul(l, r)), left.1.times(ty, 1)?)
        };
    }
}

/// A calculation without percentages is its value.
fn fold(c: Calc) -> Calc {
    if c.has_pct() {
        c
    } else {
        Calc::Px(c.eval(0.0))
    }
}

fn value(cv: &Cv, u: &UnitCtx) -> Option<Typed> {
    Some(match cv {
        Cv::Tok(Token::Number(v, _)) => (Calc::Num(*v as f32), Ty::NUM),
        Cv::Tok(Token::Percentage(v)) => (Calc::Pct(*v as f32), Ty::LEN),
        Cv::Tok(Token::Dimension(v, unit)) => match other_unit(*v, unit) {
            Some((v, ty)) => (Calc::Num(v), ty),
            None => (Calc::Px(unit_to_px(*v as f32, unit, u)?), Ty::LEN),
        },
        Cv::Block('(', inner) => sum(inner, u)?,
        Cv::Func(f, args) => function(f, args, u)?,
        Cv::Tok(Token::Ident(i)) => {
            let v = match i.to_ascii_lowercase().as_str() {
                "pi" => std::f32::consts::PI,
                "e" => std::f32::consts::E,
                "infinity" => f32::INFINITY,
                "-infinity" => f32::NEG_INFINITY,
                "nan" => f32::NAN,
                _ => return None,
            };
            (Calc::Num(v), Ty::NUM)
        }
        _ => return None,
    })
}

/// Parse a math function into a calculation and its type.
pub fn function(f: &str, args: &[Cv], u: &UnitCtx) -> Option<Typed> {
    if matches!(f, "calc" | "-webkit-calc" | "-moz-calc") {
        return sum(args, u);
    }
    if !is_math(f) {
        return None;
    }
    let mut parts = split_commas(args);
    let op = match f {
        "min" | "max" | "clamp" => None,
        "round" => {
            let k = match parts.first()?.as_slice() {
                [Cv::Tok(Token::Ident(k))] => k.to_ascii_lowercase(),
                _ => String::new(),
            };
            let op = match k.as_str() {
                "nearest" => MathFn::RoundNearest,
                "up" => MathFn::RoundUp,
                "down" => MathFn::RoundDown,
                "to-zero" => MathFn::RoundToZero,
                _ => MathFn::RoundNearest,
            };
            if matches!(k.as_str(), "nearest" | "up" | "down" | "to-zero") {
                parts.remove(0);
            }
            Some(op)
        }
        "mod" => Some(MathFn::Mod),
        "rem" => Some(MathFn::Rem),
        "abs" => Some(MathFn::Abs),
        "sign" => Some(MathFn::Sign),
        "progress" => Some(MathFn::Progress),
        "hypot" => Some(MathFn::Hypot),
        "sin" => Some(MathFn::Sin),
        "cos" => Some(MathFn::Cos),
        "tan" => Some(MathFn::Tan),
        "asin" => Some(MathFn::Asin),
        "acos" => Some(MathFn::Acos),
        "atan" => Some(MathFn::Atan),
        "atan2" => Some(MathFn::Atan2),
        "pow" => Some(MathFn::Pow),
        "sqrt" => Some(MathFn::Sqrt),
        "log" => Some(MathFn::Log),
        _ => Some(MathFn::Exp),
    };
    // clamp(none, a, b) and clamp(a, b, none) leave a side open
    if f == "clamp" {
        for (i, open) in [(0, "-infinity"), (2, "infinity")] {
            if let Some([Cv::Tok(Token::Ident(k))]) = parts.get(i).map(Vec::as_slice) {
                if k.eq_ignore_ascii_case("none") {
                    parts[i] = vec![Cv::Tok(Token::Ident(open.into()))];
                }
            }
        }
    }
    let list: Vec<Typed> = parts.iter().map(|p| sum(p, u)).collect::<Option<_>>()?;
    let first = list.iter().map(|x| x.1).find(|t| *t != Ty::NUM);
    let first = first.unwrap_or(Ty::NUM);
    let infinite = |c: &Calc| matches!(c, Calc::Num(v) if v.is_infinite());
    let same = list
        .iter()
        .all(|x| x.1 == first || (f == "clamp" && infinite(&x.0)));
    let count = match f {
        "min" | "max" | "hypot" => !list.is_empty(),
        "clamp" | "progress" => list.len() == 3,
        "round" => list.len() == 2 || (list.len() == 1 && first == Ty::NUM),
        "mod" | "rem" | "atan2" | "pow" => list.len() == 2,
        "log" => matches!(list.len(), 1 | 2),
        _ => list.len() == 1,
    };
    if !same || !count {
        return None;
    }
    let ty = match f {
        "sign" | "progress" => Ty::NUM,
        "sin" | "cos" | "tan" if matches!(first, Ty::NUM | Ty::ANGLE) => Ty::NUM,
        "asin" | "acos" | "atan" if first == Ty::NUM => Ty::ANGLE,
        "atan2" => Ty::ANGLE,
        "pow" | "sqrt" | "log" | "exp" if first == Ty::NUM => Ty::NUM,
        "min" | "max" | "clamp" | "round" | "mod" | "rem" | "abs" | "hypot" => first,
        _ => return None,
    };
    // a plain number is in radians
    let radians = matches!(f, "sin" | "cos" | "tan") && first == Ty::NUM;
    let mut v: Vec<Calc> = list.into_iter().map(|x| x.0).collect();
    if radians {
        let k = Calc::Num(180.0 / std::f32::consts::PI);
        v = v
            .into_iter()
            .map(|c| Calc::Mul(Box::new(c), Box::new(k.clone())))
            .collect();
    }
    let c = match (op, f) {
        (Some(op), _) => Calc::Fn(op, v),
        (None, "min") => Calc::Min(v),
        (None, "max") => Calc::Max(v),
        _ => {
            let mut it = v.into_iter();
            Calc::Clamp(
                Box::new(it.next()?),
                Box::new(it.next()?),
                Box::new(it.next()?),
            )
        }
    };
    Some((fold(c), ty))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values;
    use crate::values::{parse_angle, parse_lp, parse_number, parse_time};

    fn cv(s: &str) -> Cv {
        parse_component_values(s).remove(0)
    }

    fn num(s: &str) -> Option<f32> {
        parse_number(&cv(s))
    }

    fn near(s: &str, want: f32) {
        let got = num(s).unwrap_or_else(|| panic!("{s} is invalid"));
        assert!((got - want).abs() < 1e-4, "{s} = {got}, not {want}");
    }

    #[test]
    fn numbers() {
        for (s, want) in [
            ("round(2.5)", 3.0),
            ("round(-2.5)", -2.0),
            ("round(up, 11, 5)", 15.0),
            ("round(down, -11, 5)", -15.0),
            ("round(to-zero, -11, 5)", -10.0),
            ("round(nearest, 13, 5)", 15.0),
            ("mod(-18, 5)", 2.0),
            ("rem(-18, 5)", -3.0),
            ("abs(-3)", 3.0),
            ("sign(-3px)", -1.0),
            ("sign(0)", 0.0),
            ("progress(5px, 0px, 10px)", 0.5),
            ("progress(9, 1, 5)", 1.0),
            ("hypot(3, 4)", 5.0),
            ("sin(30deg)", 0.5),
            ("cos(pi)", -1.0),
            ("tan(0.125turn)", 1.0),
            ("pow(2, 10)", 1024.0),
            ("sqrt(81)", 9.0),
            ("log(8, 2)", 3.0),
            ("log(e)", 1.0),
            ("exp(0)", 1.0),
            ("calc(10px / 4px)", 2.5),
            ("calc(2 * (3 + 4))", 14.0),
            ("clamp(1, 5, 3)", 3.0),
            ("clamp(none, 5, 3)", 3.0),
        ] {
            near(s, want);
        }
    }

    #[test]
    fn types_are_checked() {
        for bad in [
            "calc(1 + 2px)",
            "calc(1px+2px)",
            "calc(1px -2px)",
            "calc(1px * 2px)",
            "calc(2 / 1px)",
            "sin(1px)",
            "asin(1deg)",
            "pow(1px, 2)",
            "round(10px)",
            "round(10px, 5)",
            "mod(1)",
            "min()",
            "min(1px, 2)",
            "clamp(1, 2)",
            "calc()",
            "calc(1 2)",
        ] {
            let u = UnitCtx::default();
            assert_eq!(parse_lp(&cv(bad), &u), None, "{bad} as a length");
            assert_eq!(num(bad), None, "{bad} as a number");
        }
    }

    #[test]
    fn lengths_angles_and_times() {
        let u = UnitCtx::default();
        let lp = |s: &str| parse_lp(&cv(s), &u).unwrap().resolve(200.0);
        assert_eq!(lp("round(up, 33%, 10px)"), 70.0);
        assert_eq!(lp("calc(abs(-10px) + 50%)"), 110.0);
        assert_eq!(lp("mod(50%, 30px)"), 10.0);
        assert_eq!(lp("calc(100px * sin(30deg))"), 50.0);
        assert_eq!(lp("hypot(30px, 20%)"), 50.0);
        assert_eq!(lp("calc(1px / 0)"), crate::values::MAX_PX);
        assert_eq!(lp("calc(-1px / 0)"), -crate::values::MAX_PX);
        assert_eq!(lp("calc(0px / 0)"), 0.0, "NaN");
        assert_eq!(lp("calc(100% * infinity)"), crate::values::MAX_PX);
        assert_eq!(parse_angle(&cv("calc(1turn / 4)")), Some(90.0));
        assert!((parse_angle(&cv("atan2(1px, 1px)")).unwrap() - 45.0).abs() < 1e-3);
        assert!((parse_angle(&cv("asin(1)")).unwrap() - 90.0).abs() < 1e-3);
        assert_eq!(parse_time(&cv("calc(500ms + 1s)")), Some(1.5));
        assert_eq!(parse_time(&cv("calc(1s + 1px)")), None);
        assert_eq!(num("calc(1s / 500ms)"), Some(2.0));
        assert_eq!(num("calc(0 / 0)"), Some(0.0));
    }
}
