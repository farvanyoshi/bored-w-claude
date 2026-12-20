//! SVG transforms: the `transform` attribute's list, the viewBox mapping
//! with `preserveAspectRatio`, and the affine matrix they all become.

/// An affine map: `x' = a x + c y + e`, `y' = b x + d y + f`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tf {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl Tf {
    pub const ID: Tf = Tf {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    pub fn translate(x: f64, y: f64) -> Tf {
        Tf {
            e: x,
            f: y,
            ..Tf::ID
        }
    }

    pub fn scale(x: f64, y: f64) -> Tf {
        Tf {
            a: x,
            d: y,
            ..Tf::ID
        }
    }

    pub fn rotate(deg: f64) -> Tf {
        let (s, c) = deg.to_radians().sin_cos();
        Tf {
            a: c,
            b: s,
            c: -s,
            d: c,
            e: 0.0,
            f: 0.0,
        }
    }

    /// `self` after `o`: applies `o` first.
    pub fn then_after(self, o: Tf) -> Tf {
        Tf {
            a: self.a * o.a + self.c * o.b,
            b: self.b * o.a + self.d * o.b,
            c: self.a * o.c + self.c * o.d,
            d: self.b * o.c + self.d * o.d,
            e: self.a * o.e + self.c * o.f + self.e,
            f: self.b * o.e + self.d * o.f + self.f,
        }
    }

    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    pub fn is_finite(&self) -> bool {
        [self.a, self.b, self.c, self.d, self.e, self.f]
            .iter()
            .all(|v| v.is_finite())
    }

    /// The largest factor by which the map stretches a length (a bound
    /// for deciding how finely to cut curves).
    pub fn max_scale(&self) -> f64 {
        (self.a.hypot(self.b)).max(self.c.hypot(self.d))
    }

    /// The inverse map; `None` when the map is singular or not finite.
    pub fn invert(&self) -> Option<Tf> {
        let det = self.a * self.d - self.b * self.c;
        if !(det.is_finite() && det.abs() > 1e-12) {
            return None;
        }
        let t = Tf {
            a: self.d / det,
            b: -self.b / det,
            c: -self.c / det,
            d: self.a / det,
            e: (self.c * self.f - self.d * self.e) / det,
            f: (self.b * self.e - self.a * self.f) / det,
        };
        t.is_finite().then_some(t)
    }

    /// The bounds of the image of the rectangle `(x0, y0, x1, y1)`.
    pub fn bounds_of(&self, r: (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
        let ps = [
            self.apply(r.0, r.1),
            self.apply(r.2, r.1),
            self.apply(r.2, r.3),
            self.apply(r.0, r.3),
        ];
        let mut b = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for (x, y) in ps {
            b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
        }
        b
    }
}

/// Parse a `transform` list. `None` for any error (the attribute is then
/// ignored, as in browsers), and for a result that isn't finite.
pub fn parse_transform(s: &str) -> Option<Tf> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut m = Tf::ID;
    let mut n_funcs = 0;
    loop {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b',') {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_alphabetic() {
            i += 1;
        }
        let name = &s[start..i];
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if name.is_empty() || b.get(i) != Some(&b'(') {
            return None;
        }
        i += 1;
        let close = s[i..].find(')')? + i;
        let args = parse_args(&s[i..close])?;
        i = close + 1;
        let t = match (name, args.as_slice()) {
            ("matrix", &[a, b, c, d, e, f]) => Tf { a, b, c, d, e, f },
            ("translate", &[x]) => Tf::translate(x, 0.0),
            ("translate", &[x, y]) => Tf::translate(x, y),
            ("scale", &[x]) => Tf::scale(x, x),
            ("scale", &[x, y]) => Tf::scale(x, y),
            ("rotate", &[a]) => Tf::rotate(a),
            ("rotate", &[a, x, y]) => Tf::translate(x, y)
                .then_after(Tf::rotate(a))
                .then_after(Tf::translate(-x, -y)),
            ("skewX", &[a]) => Tf {
                c: a.to_radians().tan(),
                ..Tf::ID
            },
            ("skewY", &[a]) => Tf {
                b: a.to_radians().tan(),
                ..Tf::ID
            },
            _ => return None,
        };
        m = m.then_after(t);
        n_funcs += 1;
        if n_funcs > 1000 {
            return None;
        }
    }
    m.is_finite().then_some(m)
}

/// Numbers separated by whitespace and/or commas.
fn parse_args(s: &str) -> Option<Vec<f64>> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b',') {
            i += 1;
        }
        if i >= b.len() {
            return Some(out);
        }
        let start = i;
        if matches!(b[i], b'+' | b'-') {
            i += 1;
        }
        let mut digits = 0;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
        if i < b.len() && b[i] == b'.' {
            i += 1;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
                digits += 1;
            }
        }
        if digits == 0 {
            return None;
        }
        if i < b.len() && matches!(b[i], b'e' | b'E') {
            let mut j = i + 1;
            if j < b.len() && matches!(b[j], b'+' | b'-') {
                j += 1;
            }
            if j < b.len() && b[j].is_ascii_digit() {
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
                i = j;
            }
        }
        let v: f64 = s[start..i].parse().ok()?;
        if !v.is_finite() || out.len() >= 6 {
            return None;
        }
        out.push(v);
    }
}

/// The map from a `viewBox` `(min_x, min_y, width, height)` to a viewport
/// of `w` by `h`, by `preserveAspectRatio` (`none`, or an alignment such
/// as `xMidYMid` with `meet` or `slice`; the default is `xMidYMid meet`).
pub fn viewbox_transform(vb: (f64, f64, f64, f64), par: &str, w: f64, h: f64) -> Tf {
    let (mx, my, vw, vh) = vb;
    let mut words = par.split_ascii_whitespace().peekable();
    if words.peek() == Some(&"defer") {
        words.next();
    }
    let align = words.next().unwrap_or("xMidYMid");
    let slice = words.next() == Some("slice");
    let (sx, sy) = (w / vw, h / vh);
    if align == "none" {
        return Tf::scale(sx, sy).then_after(Tf::translate(-mx, -my));
    }
    let k = if slice { sx.max(sy) } else { sx.min(sy) };
    let frac = |c: &str| match c {
        "Min" => Some(0.0),
        "Mid" => Some(0.5),
        "Max" => Some(1.0),
        _ => None,
    };
    let (fx, fy) = match (
        align.strip_prefix('x').and_then(|a| a.get(..3)),
        align.get(4..).and_then(|a| a.strip_prefix('Y')),
    ) {
        (Some(x), Some(y)) => (frac(x), frac(y)),
        _ => (None, None),
    };
    // an invalid alignment is the default
    let (fx, fy) = (fx.unwrap_or(0.5), fy.unwrap_or(0.5));
    Tf::translate((w - vw * k) * fx, (h - vh * k) * fy)
        .then_after(Tf::scale(k, k))
        .then_after(Tf::translate(-mx, -my))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: (f64, f64), b: (f64, f64)) -> bool {
        (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9
    }

    fn t(s: &str) -> Tf {
        parse_transform(s).unwrap_or_else(|| panic!("{s:?} did not parse"))
    }

    #[test]
    fn inverse() {
        // translate(10 20) scale(2 4): (1,1) -> (12,24) and back
        let m = t("translate(10 20) scale(2 4)");
        let i = m.invert().unwrap();
        assert_eq!(m.apply(1.0, 1.0), (12.0, 24.0));
        assert!(close(i.apply(12.0, 24.0), (1.0, 1.0)));
        // rotate(90) sends (1,0) to (0,1); the inverse sends it back
        let r = t("rotate(90)").invert().unwrap();
        assert!(close(r.apply(0.0, 1.0), (1.0, 0.0)));
        assert!(t("scale(0 1)").invert().is_none(), "singular");
    }

    #[test]
    fn each_function() {
        assert_eq!(t("translate(10 20)").apply(1.0, 1.0), (11.0, 21.0));
        assert_eq!(t("translate(10)").apply(1.0, 1.0), (11.0, 1.0));
        assert_eq!(t("translate(10,20)").apply(0.0, 0.0), (10.0, 20.0));
        assert_eq!(t("scale(2 3)").apply(1.0, 1.0), (2.0, 3.0));
        assert_eq!(t("scale(2)").apply(1.0, 1.0), (2.0, 2.0));
        assert!(close(t("rotate(90)").apply(1.0, 0.0), (0.0, 1.0)));
        assert!(close(t("rotate(90 10 10)").apply(11.0, 10.0), (10.0, 11.0)));
        assert!(close(t("rotate(90 10 10)").apply(10.0, 10.0), (10.0, 10.0)));
        assert!(close(t("skewX(45)").apply(0.0, 2.0), (2.0, 2.0)));
        assert!(close(t("skewY(45)").apply(3.0, 0.0), (3.0, 3.0)));
        assert_eq!(
            t("matrix(1 2 3 4 5 6)").apply(1.0, 1.0),
            (1.0 + 3.0 + 5.0, 2.0 + 4.0 + 6.0)
        );
        assert_eq!(t(""), Tf::ID);
        assert_eq!(t("  "), Tf::ID);
    }

    #[test]
    fn lists_apply_right_to_left() {
        // the last function acts on the point first
        assert_eq!(t("translate(10 0) scale(2)").apply(1.0, 1.0), (12.0, 2.0));
        assert_eq!(t("scale(2),translate(10 0)").apply(1.0, 1.0), (22.0, 2.0));
        assert!(close(
            t("translate(5 5) rotate(90) translate(1 0)").apply(0.0, 0.0),
            (5.0, 6.0)
        ));
    }

    #[test]
    fn number_formats_and_errors() {
        assert_eq!(t("translate(1e1,-.5)").apply(0.0, 0.0), (10.0, -0.5));
        assert_eq!(t("translate(1-2)").apply(0.0, 0.0), (1.0, -2.0));
        assert_eq!(t("translate( 1 , 2 )").apply(0.0, 0.0), (1.0, 2.0));
        assert_eq!(t("translate (3 4)").apply(0.0, 0.0), (3.0, 4.0));
        for bad in [
            "translate(1",
            "translate()",
            "translate(1 2 3)",
            "scale(1 2 3)",
            "rotate(1 2)",
            "matrix(1 2 3)",
            "foo(1)",
            "translate(a)",
            "translate(1e999)",
            "(1)",
            "translate(1) bogus",
            "translate(1)scale",
        ] {
            assert!(parse_transform(bad).is_none(), "{bad:?}");
        }
        // finite parts that overflow together are rejected
        assert!(parse_transform("scale(1e300) scale(1e300)").is_none());
    }

    #[test]
    fn bounds_of_a_rotated_rect_is_its_quad_bounds() {
        let b = t("rotate(45)").bounds_of((0.0, 0.0, 2.0, 2.0));
        let r = 2.0f64.sqrt();
        assert!((b.0 + r).abs() < 1e-9 && b.1.abs() < 1e-9);
        assert!((b.2 - r).abs() < 1e-9 && (b.3 - 2.0 * r).abs() < 1e-9);
    }

    #[test]
    fn viewbox_default_is_centred_meet() {
        // 100x50 box into 200x200: scale 2, centred vertically
        let m = viewbox_transform((0.0, 0.0, 100.0, 50.0), "", 200.0, 200.0);
        assert_eq!(m.apply(0.0, 0.0), (0.0, 50.0));
        assert_eq!(m.apply(100.0, 50.0), (200.0, 150.0));
        // the origin of the viewBox is subtracted
        let m = viewbox_transform((10.0, 20.0, 100.0, 100.0), "xMidYMid meet", 100.0, 100.0);
        assert_eq!(m.apply(10.0, 20.0), (0.0, 0.0));
    }

    #[test]
    fn viewbox_alignments() {
        let vb = (0.0, 0.0, 100.0, 50.0);
        let at = |par: &str| viewbox_transform(vb, par, 200.0, 200.0).apply(0.0, 0.0);
        assert_eq!(at("xMinYMin"), (0.0, 0.0));
        assert_eq!(at("xMinYMax meet"), (0.0, 100.0));
        assert_eq!(at("xMaxYMax"), (0.0, 100.0));
        assert_eq!(at("xMidYMin"), (0.0, 0.0));
        assert_eq!(at("defer xMidYMax"), (0.0, 100.0));
        assert_eq!(at("bogus"), (0.0, 50.0), "invalid is the default");
        // slice scales to cover: 200/50 = 4, so x is cropped, centred
        let m = viewbox_transform(vb, "xMidYMid slice", 200.0, 200.0);
        assert_eq!(m.apply(50.0, 25.0), (100.0, 100.0));
        assert_eq!(m.a, 4.0);
        // none stretches
        let m = viewbox_transform(vb, "none", 200.0, 200.0);
        assert_eq!((m.a, m.d), (2.0, 4.0));
        assert_eq!(m.apply(100.0, 50.0), (200.0, 200.0));
        let m = viewbox_transform(vb, "xMaxYMid", 200.0, 200.0);
        assert_eq!(m.apply(0.0, 0.0), (0.0, 50.0));
        let m = viewbox_transform((0.0, 0.0, 50.0, 100.0), "xMaxYMid", 200.0, 200.0);
        assert_eq!(m.apply(0.0, 0.0), (100.0, 0.0));
    }
}
