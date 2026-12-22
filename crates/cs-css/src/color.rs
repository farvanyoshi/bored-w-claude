//! CSS Color 4 and 5: `rgb()`, `hsl()`, `hwb()`, `lab()`, `lch()`,
//! `oklab()`, `oklch()`, `color()`, `color-mix()`, relative colours and
//! `light-dark()`. Every colour ends up as 8-bit sRGB (channels outside
//! the gamut are clipped, as Chromium does).

use crate::parser::{split_commas, Cv};
use crate::tokenizer::Token;
use crate::values::{
    hex_color, named_color, parse_angle, parse_number, significant, CColor, Color,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Space {
    Srgb,
    SrgbLinear,
    Hsl,
    Hwb,
    Lab,
    Lch,
    Oklab,
    Oklch,
    DisplayP3,
    A98,
    ProPhoto,
    Rec2020,
    XyzD50,
    XyzD65,
}

/// A colour in any space; NaN stands for `none`. Ranges: sRGB-like 0..1,
/// hue in degrees, HSL/HWB percentages 0..100, Lab lightness 0..100, Oklab
/// lightness 0..1.
#[derive(Clone, Copy, Debug)]
struct Abs {
    space: Space,
    c: [f32; 3],
    a: f32,
}

type M3 = [[f32; 3]; 3];

fn mul(m: &M3, v: [f32; 3]) -> [f32; 3] {
    [0, 1, 2].map(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
}

// linear RGB to XYZ (D65, ProPhoto: D50) and back
const SRGB_XYZ: M3 = [
    [0.412_390_8, 0.357_584_33, 0.180_480_8],
    [0.212_639, 0.715_168_65, 0.072_192_32],
    [0.019_330_82, 0.119_194_78, 0.950_532_14],
];
const XYZ_SRGB: M3 = [
    [3.240_97, -1.537_383_2, -0.498_610_76],
    [-0.969_243_65, 1.875_967_5, 0.041_555_06],
    [0.055_630_08, -0.203_976_96, 1.056_971_5],
];
const P3_XYZ: M3 = [
    [0.486_570_95, 0.265_667_7, 0.198_217_29],
    [0.228_974_56, 0.691_738_5, 0.079_286_91],
    [0.0, 0.045_113_38, 1.043_944_4],
];
const XYZ_P3: M3 = [
    [2.493_497, -0.931_383_6, -0.402_710_78],
    [-0.829_489, 1.762_664, 0.023_624_69],
    [0.035_845_83, -0.076_172_39, 0.956_884_5],
];
const A98_XYZ: M3 = [
    [0.576_669_04, 0.185_558_24, 0.188_228_65],
    [0.297_344_98, 0.627_363_57, 0.075_291_46],
    [0.027_031_36, 0.070_688_85, 0.991_337_54],
];
const XYZ_A98: M3 = [
    [2.041_587_9, -0.565_007, -0.344_731_35],
    [-0.969_243_65, 1.875_967_5, 0.041_555_06],
    [0.013_444_28, -0.118_362_39, 1.015_175],
];
const REC2020_XYZ: M3 = [
    [0.636_958, 0.144_616_9, 0.168_880_98],
    [0.262_700_2, 0.677_998_07, 0.059_301_72],
    [0.0, 0.028_072_69, 1.060_985],
];
const XYZ_REC2020: M3 = [
    [1.716_651_2, -0.355_670_78, -0.253_366_3],
    [-0.666_684_4, 1.616_481_2, 0.015_768_55],
    [0.017_639_86, -0.042_770_61, 0.942_103_1],
];
const PROPHOTO_XYZ50: M3 = [
    [0.797_760_5, 0.135_185_84, 0.031_349_35],
    [0.288_071_13, 0.711_843_2, 0.000_085_65],
    [0.0, 0.0, 0.825_104_6],
];
const XYZ50_PROPHOTO: M3 = [
    [1.345_798_9, -0.255_580_1, -0.051_106_29],
    [-0.544_622_5, 1.508_232_7, 0.020_536_03],
    [0.0, 0.0, 1.211_967_5],
];
const D50_D65: M3 = [
    [0.955_473_4, -0.023_098_54, 0.063_259_31],
    [-0.028_369_71, 1.009_995_5, 0.021_041_4],
    [0.012_314_01, -0.020_507_7, 1.330_366],
];
const D65_D50: M3 = [
    [1.047_929_8, 0.022_946_79, -0.050_192_23],
    [0.029_627_82, 0.990_434_5, -0.017_073_83],
    [-0.009_243_06, 0.015_055_19, 0.751_874_3],
];
// linear sRGB to Oklab's cone response, that to Oklab, and back
const SRGB_LMS: M3 = [
    [0.412_221_46, 0.536_332_55, 0.051_445_995],
    [0.211_903_5, 0.680_699_5, 0.107_396_96],
    [0.088_302_46, 0.281_718_85, 0.629_978_7],
];
const LMS_SRGB: M3 = [
    [4.076_741_7, -3.307_711_6, 0.230_969_94],
    [-1.268_438, 2.609_757_4, -0.341_319_38],
    [-0.004_196_086, -0.703_418_6, 1.707_614_7],
];
const LMS_OKLAB: M3 = [
    [0.210_454_26, 0.793_617_8, -0.004_072_047],
    [1.977_998_5, -2.428_592_2, 0.450_593_7],
    [0.025_904_037, 0.782_771_77, -0.808_675_77],
];
const OKLAB_LMS: M3 = [
    [1.0, 0.396_337_78, 0.215_803_76],
    [1.0, -0.105_561_346, -0.063_854_17],
    [1.0, -0.089_484_18, -1.291_485_5],
];

const D50: [f32; 3] = [0.964_295_7, 1.0, 0.825_104_6];
const KAPPA: f32 = 24389.0 / 27.0;
const EPSILON: f32 = 216.0 / 24389.0;

fn srgb_decode(v: f32) -> f32 {
    let a = v.abs();
    v.signum()
        * if a <= 0.04045 {
            a / 12.92
        } else {
            ((a + 0.055) / 1.055).powf(2.4)
        }
}

fn srgb_encode(v: f32) -> f32 {
    let a = v.abs();
    v.signum()
        * if a <= 0.003_130_8 {
            a * 12.92
        } else {
            1.055 * a.powf(1.0 / 2.4) - 0.055
        }
}

fn power(v: f32, e: f32) -> f32 {
    v.signum() * v.abs().powf(e)
}

/// The transfer function of an RGB space (`decode`: to linear light).
fn transfer(s: Space, v: f32, decode: bool) -> f32 {
    const A: f32 = 1.099_296_8;
    const B: f32 = 0.018_053_97;
    match (s, decode) {
        (Space::A98, true) => power(v, 563.0 / 256.0),
        (Space::A98, false) => power(v, 256.0 / 563.0),
        (Space::ProPhoto, true) if v.abs() <= 16.0 / 512.0 => v / 16.0,
        (Space::ProPhoto, true) => power(v, 1.8),
        (Space::ProPhoto, false) if v.abs() < 1.0 / 512.0 => v * 16.0,
        (Space::ProPhoto, false) => power(v, 1.0 / 1.8),
        (Space::Rec2020, true) if v.abs() < B * 4.5 => v / 4.5,
        (Space::Rec2020, true) => v.signum() * ((v.abs() + A - 1.0) / A).powf(1.0 / 0.45),
        (Space::Rec2020, false) if v.abs() <= B => v * 4.5,
        (Space::Rec2020, false) => v.signum() * (A * v.abs().powf(0.45) - (A - 1.0)),
        (_, true) => srgb_decode(v),
        (_, false) => srgb_encode(v),
    }
}

fn hsl_to_srgb([h, s, l]: [f32; 3]) -> [f32; 3] {
    let (h, s, l) = (h.rem_euclid(360.0) / 30.0, s / 100.0, l / 100.0);
    let a = s * l.min(1.0 - l);
    [0.0, 8.0, 4.0].map(|n| {
        let k = (n + h) % 12.0;
        l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    })
}

fn hwb_to_srgb([h, w, b]: [f32; 3]) -> [f32; 3] {
    let (w, b) = (w / 100.0, b / 100.0);
    if w + b >= 1.0 {
        return [w / (w + b); 3];
    }
    hsl_to_srgb([h, 100.0, 50.0]).map(|c| c * (1.0 - w - b) + w)
}

fn srgb_hue([r, g, b]: [f32; 3]) -> (f32, f32, f32) {
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, max, min)
}

fn srgb_to_hsl(c: [f32; 3]) -> [f32; 3] {
    let (h, max, min) = srgb_hue(c);
    let l = (max + min) / 2.0;
    let s = if l == 0.0 || l == 1.0 {
        0.0
    } else {
        (max - l) / l.min(1.0 - l)
    };
    [h, s * 100.0, l * 100.0]
}

fn to_polar([l, a, b]: [f32; 3]) -> [f32; 3] {
    [l, a.hypot(b), b.atan2(a).to_degrees().rem_euclid(360.0)]
}

fn from_polar([l, c, h]: [f32; 3]) -> [f32; 3] {
    let h = h.to_radians();
    [l, c * h.cos(), c * h.sin()]
}

fn lab_to_xyz50([l, a, b]: [f32; 3]) -> [f32; 3] {
    let fy = (l + 16.0) / 116.0;
    let (fx, fz) = (fy + a / 500.0, fy - b / 200.0);
    let cube = |f: f32| {
        if f.powi(3) > EPSILON {
            f.powi(3)
        } else {
            (116.0 * f - 16.0) / KAPPA
        }
    };
    let y = if l > KAPPA * EPSILON {
        fy.powi(3)
    } else {
        l / KAPPA
    };
    [cube(fx) * D50[0], y, cube(fz) * D50[2]]
}

fn xyz50_to_lab(c: [f32; 3]) -> [f32; 3] {
    let f = [0, 1, 2].map(|i| {
        let v = c[i] / D50[i];
        if v > EPSILON {
            v.cbrt()
        } else {
            (KAPPA * v + 16.0) / 116.0
        }
    });
    [
        116.0 * f[1] - 16.0,
        500.0 * (f[0] - f[1]),
        200.0 * (f[1] - f[2]),
    ]
}

impl Space {
    fn parse(s: &str) -> Option<Space> {
        Some(match s {
            "srgb" => Space::Srgb,
            "srgb-linear" => Space::SrgbLinear,
            "hsl" => Space::Hsl,
            "hwb" => Space::Hwb,
            "lab" => Space::Lab,
            "lch" => Space::Lch,
            "oklab" => Space::Oklab,
            "oklch" => Space::Oklch,
            "display-p3" => Space::DisplayP3,
            "a98-rgb" => Space::A98,
            "prophoto-rgb" => Space::ProPhoto,
            "rec2020" => Space::Rec2020,
            "xyz-d50" => Space::XyzD50,
            "xyz" | "xyz-d65" => Space::XyzD65,
            _ => return None,
        })
    }

    /// Which channel is the hue.
    fn hue(self) -> Option<usize> {
        match self {
            Space::Hsl | Space::Hwb => Some(0),
            Space::Lch | Space::Oklch => Some(2),
            _ => None,
        }
    }

    /// The channel names of relative colours.
    fn channels(self) -> [&'static str; 3] {
        match self {
            Space::Hsl => ["h", "s", "l"],
            Space::Hwb => ["h", "w", "b"],
            Space::Lab | Space::Oklab => ["l", "a", "b"],
            Space::Lch | Space::Oklch => ["l", "c", "h"],
            Space::XyzD50 | Space::XyzD65 => ["x", "y", "z"],
            _ => ["r", "g", "b"],
        }
    }

    /// What 100% is for each channel.
    fn full(self) -> [f32; 3] {
        match self {
            Space::Hsl | Space::Hwb => [1.0, 100.0, 100.0],
            Space::Lab => [100.0, 125.0, 125.0],
            Space::Lch => [100.0, 150.0, 1.0],
            Space::Oklab => [1.0, 0.4, 0.4],
            Space::Oklch => [1.0, 0.4, 1.0],
            _ => [1.0; 3],
        }
    }

    /// Channel kinds: which channels two spaces share, for carrying `none`
    /// over (reds, lightness, chroma, hue, ...).
    fn kinds(self) -> [u8; 3] {
        match self {
            Space::Hsl => [6, 5, 4],
            Space::Hwb => [6, 10, 11],
            Space::Lab | Space::Oklab => [4, 7, 8],
            Space::Lch | Space::Oklch => [4, 5, 6],
            _ => [1, 2, 3],
        }
    }
}

impl Abs {
    fn from_color(c: Color) -> Abs {
        Abs {
            space: Space::Srgb,
            c: [c.r, c.g, c.b].map(|v| v as f32 / 255.0),
            a: c.a as f32 / 255.0,
        }
    }

    /// Linear-light sRGB (out-of-gamut values allowed).
    fn linear(self) -> [f32; 3] {
        let c = self.c.map(|v| if v.is_nan() { 0.0 } else { v });
        let rgb = |s: Space| c.map(|v| transfer(s, v, true));
        let xyz = match self.space {
            Space::Srgb => return rgb(Space::Srgb),
            Space::SrgbLinear => return c,
            Space::Hsl => return hsl_to_srgb(c).map(srgb_decode),
            Space::Hwb => return hwb_to_srgb(c).map(srgb_decode),
            Space::Oklab | Space::Oklch => {
                let lab = if self.space == Space::Oklch {
                    from_polar(c)
                } else {
                    c
                };
                return mul(&LMS_SRGB, mul(&OKLAB_LMS, lab).map(|v| v.powi(3)));
            }
            Space::Lab => mul(&D50_D65, lab_to_xyz50(c)),
            Space::Lch => mul(&D50_D65, lab_to_xyz50(from_polar(c))),
            Space::DisplayP3 => mul(&P3_XYZ, rgb(Space::Srgb)),
            Space::A98 => mul(&A98_XYZ, rgb(Space::A98)),
            Space::Rec2020 => mul(&REC2020_XYZ, rgb(Space::Rec2020)),
            Space::ProPhoto => mul(&D50_D65, mul(&PROPHOTO_XYZ50, rgb(Space::ProPhoto))),
            Space::XyzD50 => mul(&D50_D65, c),
            Space::XyzD65 => c,
        };
        mul(&XYZ_SRGB, xyz)
    }

    /// Convert to `to`. A missing channel stays missing in a channel of the
    /// same kind, and the hue of a grey is missing (Color 4, section 12.2).
    fn convert(self, to: Space) -> Abs {
        if self.space == to {
            return self;
        }
        let lin = self.linear();
        let xyz = || mul(&SRGB_XYZ, lin);
        let oklab = || mul(&LMS_OKLAB, mul(&SRGB_LMS, lin).map(f32::cbrt));
        let lab = || xyz50_to_lab(mul(&D65_D50, xyz()));
        let enc = |m: &M3, v, s| mul(m, v).map(|x| transfer(s, x, false));
        let srgb = || lin.map(srgb_encode);
        let mut c = match to {
            Space::Srgb => srgb(),
            Space::SrgbLinear => lin,
            Space::Hsl => srgb_to_hsl(srgb()),
            Space::Hwb => {
                let (h, max, min) = srgb_hue(srgb());
                [h, min * 100.0, (1.0 - max) * 100.0]
            }
            Space::Lab => lab(),
            Space::Lch => to_polar(lab()),
            Space::Oklab => oklab(),
            Space::Oklch => to_polar(oklab()),
            Space::DisplayP3 => enc(&XYZ_P3, xyz(), Space::Srgb),
            Space::A98 => enc(&XYZ_A98, xyz(), Space::A98),
            Space::Rec2020 => enc(&XYZ_REC2020, xyz(), Space::Rec2020),
            Space::ProPhoto => enc(&XYZ50_PROPHOTO, mul(&D65_D50, xyz()), Space::ProPhoto),
            Space::XyzD50 => mul(&D65_D50, xyz()),
            Space::XyzD65 => xyz(),
        };
        let grey = match to {
            Space::Hsl => c[1] < 0.1,
            Space::Hwb => c[1] + c[2] > 99.9,
            Space::Lch => c[1] < 0.15,
            Space::Oklch => c[1] < 0.000_4,
            _ => false,
        };
        if let (true, Some(h)) = (grey, to.hue()) {
            c[h] = f32::NAN;
        }
        for (i, k) in self.space.kinds().iter().enumerate() {
            if self.c[i].is_nan() {
                if let Some(j) = to.kinds().iter().position(|x| x == k) {
                    c[j] = f32::NAN;
                }
            }
        }
        Abs {
            space: to,
            c,
            a: self.a,
        }
    }

    fn to_color(self) -> Color {
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        // sRGB forms skip the round trip through linear light
        let [r, g, b] = match self.space {
            Space::Srgb => self.c,
            Space::Hsl => hsl_to_srgb(self.c.map(zero)),
            Space::Hwb => hwb_to_srgb(self.c.map(zero)),
            _ => self.linear().map(srgb_encode),
        }
        .map(byte);
        Color {
            r,
            g,
            b,
            a: byte(self.a),
        }
    }
}

/// `none` is 0 when a colour is shown.
fn zero(v: f32) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v
    }
}

fn is_none(cv: &Cv) -> bool {
    cv.ident().is_some_and(|s| s.eq_ignore_ascii_case("none"))
}

/// A channel: a number, a percentage of `full`, or `none`.
fn channel(cv: &Cv, full: f32) -> Option<f32> {
    match cv {
        Cv::Tok(Token::Percentage(p)) => Some(*p as f32 / 100.0 * full),
        _ if is_none(cv) => Some(f32::NAN),
        _ => parse_number(cv).or_else(|| percentage(cv).map(|p| p / 100.0 * full)),
    }
}

/// A percentage, also from a math function (`calc(50% + 10%)`).
fn percentage(cv: &Cv) -> Option<f32> {
    match cv {
        Cv::Tok(Token::Percentage(p)) => Some(*p as f32),
        Cv::Func(..) => {
            // a calculation on percentages alone is linear in its basis
            let l = crate::values::parse_lp(cv, &Default::default())?;
            (l.is_pct() && l.resolve(0.0) == 0.0).then(|| l.resolve(100.0))
        }
        _ => None,
    }
}

fn hue(cv: &Cv) -> Option<f32> {
    if is_none(cv) {
        return Some(f32::NAN);
    }
    parse_angle(cv).or_else(|| parse_number(cv))
}

fn is_delim(cv: &Cv, c: char) -> bool {
    matches!(cv, Cv::Tok(Token::Delim(d)) if *d == c)
}

/// Replace the channel names of a relative colour by their values.
fn bind(cvs: &[Cv], names: &[(&str, f32)]) -> Vec<Cv> {
    cvs.iter()
        .map(|cv| match cv {
            Cv::Tok(Token::Ident(i)) => {
                match names.iter().find(|(n, _)| i.eq_ignore_ascii_case(n)) {
                    Some((_, v)) => Cv::Tok(Token::Number(zero(*v) as f64, false)),
                    None => cv.clone(),
                }
            }
            Cv::Func(f, a) => Cv::Func(f.clone(), bind(a, names)),
            Cv::Block(c, a) => Cv::Block(*c, bind(a, names)),
            _ => cv.clone(),
        })
        .collect()
}

/// `rgb()`, `hsl()`, `lab()`, `color()`, ... with their arguments.
fn function(f: &str, args: &[Cv]) -> Option<Abs> {
    let fixed = match f {
        "rgb" | "rgba" => Some(Space::Srgb),
        "hsl" | "hsla" => Some(Space::Hsl),
        "color" => None,
        _ => Some(
            Space::parse(f).filter(|_| matches!(f, "hwb" | "lab" | "lch" | "oklab" | "oklch"))?,
        ),
    };
    let is_rgb = fixed == Some(Space::Srgb);
    let mut args: Vec<Cv> = args.iter().filter(|c| !c.is_ws()).cloned().collect();
    // `from <color>`
    let mut origin = None;
    if args
        .first()
        .and_then(Cv::ident)
        .is_some_and(|s| s.eq_ignore_ascii_case("from"))
    {
        origin = Some(parse_abs(args.get(1)?)?);
        args.drain(..2);
    }
    let space = match fixed {
        Some(s) => s,
        None => {
            let s = Space::parse(&args.first()?.ident()?.to_ascii_lowercase())?;
            if s.hue().is_some() || matches!(s, Space::Lab | Space::Oklab) {
                return None;
            }
            args.remove(0);
            s
        }
    };
    let relative = origin.is_some();
    let mut alpha_default = 1.0;
    if let Some(o) = origin {
        let o = o.convert(space);
        let k = if is_rgb { 255.0 } else { 1.0 };
        let n = space.channels();
        args = bind(
            &args,
            &[
                (n[0], o.c[0] * k),
                (n[1], o.c[1] * k),
                (n[2], o.c[2] * k),
                ("alpha", o.a),
            ],
        );
        alpha_default = o.a;
    }
    // legacy commas (rgb and hsl only) or spaces with `/ alpha`
    let commas = args.iter().any(|c| matches!(c, Cv::Tok(Token::Comma)));
    let (ch, alpha): (Vec<&Cv>, Option<&Cv>) = if commas {
        if relative || !matches!(space, Space::Srgb | Space::Hsl) || fixed.is_none() {
            return None;
        }
        let parts: Vec<&[Cv]> = args.split(|c| matches!(c, Cv::Tok(Token::Comma))).collect();
        let v: Vec<&Cv> = parts
            .iter()
            .map(|p| (p.len() == 1).then(|| &p[0]))
            .collect::<Option<_>>()?;
        if v.iter().any(|c| is_none(c)) {
            return None;
        }
        match v.len() {
            3 => (v, None),
            4 => (v[..3].to_vec(), Some(v[3])),
            _ => return None,
        }
    } else {
        match args.iter().position(|c| is_delim(c, '/')) {
            Some(3) if args.len() == 5 => (args[..3].iter().collect(), Some(&args[4])),
            None if args.len() == 3 => (args.iter().collect(), None),
            _ => return None,
        }
    };
    let full = space.full();
    let mut c = [0.0; 3];
    for i in 0..3 {
        c[i] = if space.hue() == Some(i) {
            hue(ch[i])?
        } else if is_rgb {
            channel(ch[i], 255.0)? / 255.0
        } else {
            channel(ch[i], full[i])?
        };
        if c[i].is_infinite() {
            c[i] = c[i].clamp(-1e6, 1e6);
        }
    }
    match space {
        // legacy spaces are clamped to their range, the others only where
        // the value has no meaning
        Space::Srgb if is_rgb && !relative => c = c.map(|v| keep_nan(v, |v| v.clamp(0.0, 1.0))),
        Space::Hsl => c[1] = keep_nan(c[1], |v| v.max(0.0)),
        Space::Lab | Space::Lch => c[0] = keep_nan(c[0], |v| v.clamp(0.0, 100.0)),
        Space::Oklab | Space::Oklch => c[0] = keep_nan(c[0], |v| v.clamp(0.0, 1.0)),
        _ => {}
    }
    if matches!(space, Space::Lch | Space::Oklch) {
        c[1] = keep_nan(c[1], |v| v.max(0.0));
    }
    let a = match alpha {
        Some(v) => zero(channel(v, 1.0)?).clamp(0.0, 1.0),
        None => alpha_default,
    };
    Some(Abs { space, c, a })
}

fn keep_nan(v: f32, f: impl Fn(f32) -> f32) -> f32 {
    if v.is_nan() {
        v
    } else {
        f(v)
    }
}

/// `color-mix([in <space> [<hue> hue]?,]? <color> <percentage>?, ...)`.
fn color_mix(args: &[Cv]) -> Option<Abs> {
    let mut parts = split_commas(args);
    let (mut space, mut arc) = (Space::Oklab, "shorter".to_string());
    let head: Vec<String> = significant(parts.first()?)
        .iter()
        .map(|c| c.ident().unwrap_or("").to_ascii_lowercase())
        .collect();
    if head.first().map(String::as_str) == Some("in") {
        space = Space::parse(head.get(1)?)?;
        match &head[2..] {
            [] => {}
            [a, h] if h == "hue" && space.hue().is_some() => arc = a.clone(),
            _ => return None,
        }
        parts.remove(0);
    }
    if !matches!(
        arc.as_str(),
        "shorter" | "longer" | "increasing" | "decreasing"
    ) {
        return None;
    }
    let [p, q] = parts.as_slice() else {
        return None;
    };
    let side = |p: &[Cv]| -> Option<(Abs, Option<f32>)> {
        let v = significant(p);
        match v.as_slice() {
            [c] => Some((parse_abs(c)?, None)),
            [a, b] => {
                let (c, pct) = match percentage(a) {
                    Some(n) => (b, n),
                    None => (a, percentage(b)?),
                };
                (0.0..=100.0)
                    .contains(&pct)
                    .then_some((parse_abs(c)?, Some(pct / 100.0)))
            }
            _ => None,
        }
    };
    let ((a, pa), (b, pb)) = (side(p)?, side(q)?);
    let (wa, wb) = match (pa, pb) {
        (None, None) => (0.5, 0.5),
        (Some(x), None) => (x, 1.0 - x),
        (None, Some(y)) => (1.0 - y, y),
        (Some(x), Some(y)) => (x, y),
    };
    let total: f32 = wa + wb;
    if total == 0.0 {
        return Some(Abs {
            space,
            c: [0.0; 3],
            a: 0.0,
        });
    }
    let mut m = interpolate(a.convert(space), b.convert(space), wb / total, &arc);
    m.a *= total.min(1.0);
    Some(m)
}

/// Mix two colours of the same space with premultiplied alpha; `t` is the
/// share of `b`.
fn interpolate(mut a: Abs, mut b: Abs, t: f32, arc: &str) -> Abs {
    for i in 0..3 {
        if a.c[i].is_nan() {
            a.c[i] = b.c[i];
        } else if b.c[i].is_nan() {
            b.c[i] = a.c[i];
        }
    }
    let alpha = a.a + (b.a - a.a) * t;
    let mut c = [0.0; 3];
    for (i, out) in c.iter_mut().enumerate() {
        let (x, y) = (a.c[i], b.c[i]);
        *out = if a.space.hue() == Some(i) {
            let d = (y - x).rem_euclid(360.0);
            let d = match arc {
                "shorter" if d > 180.0 => d - 360.0,
                "longer" if d > 0.0 && d < 180.0 => d - 360.0,
                "decreasing" if d > 0.0 => d - 360.0,
                _ => d,
            };
            x + d * t
        } else if alpha == 0.0 {
            x + (y - x) * t
        } else {
            (x * a.a * (1.0 - t) + y * b.a * t) / alpha
        };
    }
    Abs {
        space: a.space,
        c,
        a: alpha,
    }
}

/// Any colour but `currentcolor`, keeping its colour space.
fn parse_abs(cv: &Cv) -> Option<Abs> {
    match cv {
        Cv::Func(f, args) if f == "color-mix" => color_mix(args),
        Cv::Func(f, _) if f == "light-dark" => match parse_color(cv)? {
            CColor::Rgba(c) => Some(Abs::from_color(c)),
            // (see `bind_current`)
            CColor::Current => Some(Abs::from_color(Color::BLACK)),
        },
        Cv::Func(f, args) => function(f, args),
        _ => match parse_color(cv)? {
            CColor::Rgba(c) => Some(Abs::from_color(c)),
            CColor::Current => Some(Abs::from_color(Color::BLACK)),
        },
    }
}

/// Parse a colour value. `currentcolor` inside a colour function counts as
/// black: the cascade replaces it first (see [`bind_current`]).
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
        Cv::Func(f, args) if f == "light-dark" => {
            // light-dark(<light>, <dark>): we render the light scheme
            let parts = split_commas(args);
            let [light, dark] = parts.as_slice() else {
                return None;
            };
            let one = |p: &[Cv]| match significant(p).as_slice() {
                [c] => parse_color(c),
                _ => None,
            };
            one(dark)?;
            one(light)
        }
        Cv::Func(..) => parse_abs(cv).map(|c| CColor::Rgba(c.to_color())),
        _ => None,
    }
}

fn is_current(cv: &Cv) -> bool {
    cv.ident()
        .is_some_and(|s| s.eq_ignore_ascii_case("currentcolor"))
}

/// Does a function in `cvs` use `currentcolor` (`color-mix(in srgb,
/// currentcolor 50%, transparent)`)?
pub fn uses_current(cvs: &[Cv]) -> bool {
    fn inside(cvs: &[Cv]) -> bool {
        cvs.iter().any(|c| match c {
            Cv::Func(_, a) | Cv::Block(_, a) => inside(a),
            c => is_current(c),
        })
    }
    cvs.iter().any(|c| matches!(c, Cv::Func(_, a) if inside(a)))
}

/// Replace `currentcolor` inside functions by `color`; on its own it stays
/// a keyword, which is inherited as one.
pub fn bind_current(cvs: &[Cv], color: Color) -> Vec<Cv> {
    fn inside(cvs: &[Cv], hex: &str) -> Vec<Cv> {
        cvs.iter()
            .map(|c| match c {
                Cv::Func(f, a) => Cv::Func(f.clone(), inside(a, hex)),
                Cv::Block(b, a) => Cv::Block(*b, inside(a, hex)),
                c if is_current(c) => Cv::Tok(Token::Hash(hex.to_string(), false)),
                c => c.clone(),
            })
            .collect()
    }
    let Color { r, g, b, a } = color;
    let hex = format!("{r:02x}{g:02x}{b:02x}{a:02x}");
    cvs.iter()
        .map(|c| match c {
            Cv::Func(f, a) => Cv::Func(f.clone(), inside(a, &hex)),
            c => c.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values;

    fn hex(s: &str) -> String {
        match parse_color(&parse_component_values(s)[0]) {
            Some(CColor::Rgba(c)) if c.a == 255 => format!("{:02x}{:02x}{:02x}", c.r, c.g, c.b),
            Some(CColor::Rgba(c)) => format!("{:02x}{:02x}{:02x}{:02x}", c.r, c.g, c.b, c.a),
            Some(CColor::Current) => "current".into(),
            None => "invalid".into(),
        }
    }

    /// What Chromium 159 paints (one step per channel may differ: rounding;
    /// translucent colours read back from a canvas are less exact).
    #[test]
    fn colours_match_chromium() {
        let mut bad = Vec::new();
        for (css, want) in [
            ("rgb(10, 20, 30)", "0a141e"),
            ("rgb(10 20 30 / 50%)", "0a141e80"),
            ("rgb(10% 20% 30%)", "1a334d"),
            ("rgb(300 -5 calc(100 + 28))", "ff0080"),
            ("rgb(none 255 0)", "00ff00"),
            ("rgb(1 2 3 / none)", "01020300"),
            ("hsl(120, 100%, 50%)", "00ff00"),
            ("hsl(0.5turn 50% 40% / 0.25)", "33999940"),
            ("hsl(200 50 40)", "337799"),
            ("hwb(120 20% 30%)", "33b333"),
            ("hwb(40 80% 60%)", "929292"),
            ("lab(50% 40 -60)", "8c5edf"),
            ("lab(75 -100% 50%)", "00e529"),
            ("lch(60% 80 40)", "f85839"),
            ("lch(29.2345% 44.2 27)", "7d2329"),
            ("oklab(0.6 0.1 -0.1)", "9f63ba"),
            ("oklab(40.101% 0.1147 0.0453)", "7d2329"),
            ("oklch(0.7 0.15 200)", "00b9c3"),
            ("oklch(62.3% 0.214 259.815)", "2b7fff"),
            ("oklch(97.7% .013 236.62)", "f0f9ff"),
            ("oklch(0.9 0.4 150)", "00ff00"),
            ("oklch(50% none 40)", "636363"),
            ("color(srgb 1 0.5 0)", "ff8000"),
            ("color(srgb-linear 0.2 0.4 0.6)", "7caacb"),
            ("color(display-p3 0.3 0.7 0.4)", "00b55d"),
            ("color(display-p3 1 0 0)", "ff0000"),
            ("color(a98-rgb 0.4 0.6 0.2)", "439a22"),
            ("color(prophoto-rgb 0.4 0.3 0.6)", "7757b2"),
            ("color(rec2020 0.3 0.6 0.5)", "00a989"),
            ("color(xyz 0.3 0.4 0.2)", "8bb66b"),
            ("color(xyz-d50 0.3 0.4 0.2 / 80%)", "7ab880cc"),
            ("color-mix(in srgb, red, blue)", "800080"),
            ("color-mix(in srgb, red 25%, blue)", "4000bf"),
            ("color-mix(in srgb, red 20%, blue 20%)", "80008066"),
            ("color-mix(in oklab, red, blue)", "8c53a2"),
            ("color-mix(in oklab, white 30%, black)", "2e2e2e"),
            ("color-mix(in oklch, red, blue)", "ba00c2"),
            ("color-mix(in oklch longer hue, red, blue)", "009300"),
            ("color-mix(in hsl, red, lime)", "ffff00"),
            ("color-mix(in hsl decreasing hue, red, lime)", "0000ff"),
            (
                "color-mix(in hwb increasing hue, blue, yellow 70%)",
                "ff1900",
            ),
            ("color-mix(in lch, white, blue)", "af89ff"),
            ("color-mix(in lab, #123456 80%, orange)", "4e4951"),
            ("color-mix(in xyz, red, lime)", "bcbc00"),
            ("color-mix(in srgb, red 50%, transparent)", "ff000080"),
            ("color-mix(in oklab, #0000ff80, #ff000040)", "654dc260"),
            (
                "color-mix(in oklab, 25% oklch(0.7 0.15 200), hsl(20 90% 50%))",
                "cf7e54",
            ),
            ("rgb(from #336699 r g b / 0.5)", "34669980"),
            ("rgb(from #336699 calc(r * 2) 0 b)", "660099"),
            ("hsl(from teal calc(h + 60) s l)", "000080"),
            ("oklch(from #336699 calc(l + 0.2) c h)", "6ea3da"),
            (
                "oklch(from red l calc(c / 2) calc(h + 90) / alpha)",
                "80932b",
            ),
            ("lab(from orange l a 0)", "eaa7bb"),
            ("color(from teal srgb r 0 b)", "000080"),
            ("hwb(from teal h 0 b)", "008080"),
            (
                "color(from rgb(1 2 3 / 40%) display-p3 1 0 0 / alpha)",
                "ff000066",
            ),
            ("rgb(1, 2)", "invalid"),
            ("rgb(1 2 3 4)", "invalid"),
            ("rgb(1 2 3, 4)", "invalid"),
            ("rgb(none, 1, 2)", "invalid"),
            ("lab(50%, 1, 2)", "invalid"),
            ("color(hsl 1 2 3)", "invalid"),
            ("color(1 2 3)", "invalid"),
            ("color-mix(red, blue)", "8c53a2"),
            ("color-mix(in srgb, red)", "invalid"),
            ("color-mix(in srgb, red 0%, blue 0%)", "00000000"),
            ("color-mix(in srgb, red -5%, blue)", "invalid"),
            ("color-mix(in srgb shorter hue, red, blue)", "invalid"),
            ("light-dark(red)", "invalid"),
            ("light-dark(red, blue)", "ff0000"),
        ] {
            let got = hex(css);
            let bytes = |s: &str| -> Option<Vec<i32>> {
                (s != "invalid").then(|| {
                    (0..s.len() / 2)
                        .map(|i| i32::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
                        .collect()
                })
            };
            let ok = match (bytes(&got), bytes(want)) {
                (Some(g), Some(w)) if g.len() == w.len() => {
                    g.iter().zip(&w).all(|(a, b)| (a - b).abs() <= 1)
                }
                (g, w) => g == w,
            };
            if !ok {
                bad.push(format!("{css}: {got}, Chromium {want}"));
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[test]
    fn currentcolor_in_functions() {
        let v = parse_component_values("currentcolor color-mix(in srgb, currentColor 50%, white)");
        assert!(uses_current(&v));
        assert!(!uses_current(&v[..1]));
        let b = bind_current(&v, Color::rgb(255, 0, 0));
        assert_eq!(parse_color(&b[0]), Some(CColor::Current), "alone it stays");
        assert_eq!(
            parse_color(&b[2]),
            Some(CColor::Rgba(Color::rgb(255, 128, 128)))
        );
    }
}
