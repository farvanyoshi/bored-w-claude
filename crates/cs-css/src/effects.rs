//! Values of animations, transitions, filters and clip-path shapes. They
//! are parsed and computed here; playing and painting them is up to the
//! engine.

use std::sync::Arc;

use crate::parser::{split_commas, Cv};
use crate::style::{bg_position, box4, parse_shadows, url_of, BgBox, BoxShadow};
use crate::tokenizer::Token;
use crate::values::{
    parse_angle, parse_integer, parse_lp, parse_lp_nonneg, parse_number, parse_time, significant,
    Calc, Lp, UnitCtx,
};

/// List entries kept of one property; the rest is dropped.
const MAX_LIST: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepPosition {
    JumpStart,
    JumpEnd,
    JumpNone,
    JumpBoth,
}

/// An easing function.
#[derive(Clone, Debug, PartialEq)]
pub enum Easing {
    CubicBezier(f32, f32, f32, f32),
    Steps(u32, StepPosition),
    /// `linear()`: (input, output) points.
    Linear(Vec<(f32, f32)>),
}

impl Easing {
    pub const EASE: Easing = Easing::CubicBezier(0.25, 0.1, 0.25, 1.0);

    /// An easing function written as CSS.
    pub fn from_css(css: &str) -> Option<Easing> {
        let v = crate::parser::parse_component_values(css);
        match significant(&v).as_slice() {
            [c] => Easing::parse(c),
            _ => None,
        }
    }

    /// The output progress for the input progress `x` (0..1).
    pub fn apply(&self, x: f32) -> f32 {
        match self {
            Easing::CubicBezier(x1, y1, x2, y2) => bezier(*x1, *y1, *x2, *y2, x),
            Easing::Steps(n, pos) => {
                let n = *n as f32;
                let (first, jumps) = match pos {
                    StepPosition::JumpStart => (1.0, n),
                    StepPosition::JumpEnd => (0.0, n),
                    StepPosition::JumpNone => (0.0, n - 1.0),
                    StepPosition::JumpBoth => (1.0, n + 1.0),
                };
                let step = (x * n).floor() + first;
                (step / jumps.max(1.0)).clamp(0.0, 1.0)
            }
            Easing::Linear(points) => {
                let n = points.len();
                if n < 2 {
                    return x;
                }
                // the segment around `x`; the end ones carry on outwards
                let i = points[1..n - 1].iter().take_while(|p| p.0 <= x).count();
                let ((x0, y0), (x1, y1)) = (points[i], points[i + 1]);
                if x1 > x0 {
                    y0 + (y1 - y0) * (x - x0) / (x1 - x0)
                } else {
                    y1
                }
            }
        }
    }

    fn parse(cv: &Cv) -> Option<Easing> {
        match cv {
            Cv::Tok(Token::Ident(k)) => Some(match k.to_ascii_lowercase().as_str() {
                "ease" => Easing::EASE,
                "linear" => Easing::Linear(vec![(0.0, 0.0), (1.0, 1.0)]),
                "ease-in" => Easing::CubicBezier(0.42, 0.0, 1.0, 1.0),
                "ease-out" => Easing::CubicBezier(0.0, 0.0, 0.58, 1.0),
                "ease-in-out" => Easing::CubicBezier(0.42, 0.0, 0.58, 1.0),
                "step-start" => Easing::Steps(1, StepPosition::JumpStart),
                "step-end" => Easing::Steps(1, StepPosition::JumpEnd),
                _ => return None,
            }),
            Cv::Func(f, args) => {
                let parts = split_commas(args);
                let one = |i: usize| match significant(parts.get(i)?).as_slice() {
                    [c] => Some((*c).clone()),
                    _ => None,
                };
                match f.as_str() {
                    "cubic-bezier" if parts.len() == 4 => {
                        let n = |i| parse_number(&one(i)?);
                        let (a, b, c, d) = (n(0)?, n(1)?, n(2)?, n(3)?);
                        let x = 0.0..=1.0;
                        (x.contains(&a) && x.contains(&c))
                            .then_some(Easing::CubicBezier(a, b, c, d))
                    }
                    "steps" if parts.len() <= 2 => {
                        let n = parse_integer(&one(0)?)?;
                        let pos = match kw(parts.get(1).and(one(1)).as_ref()) {
                            Some(k) => match k.as_str() {
                                "start" | "jump-start" => StepPosition::JumpStart,
                                "end" | "jump-end" => StepPosition::JumpEnd,
                                "jump-none" => StepPosition::JumpNone,
                                "jump-both" => StepPosition::JumpBoth,
                                _ => return None,
                            },
                            None if parts.len() == 1 => StepPosition::JumpEnd,
                            None => return None,
                        };
                        let min = 1 + (pos == StepPosition::JumpNone) as i32;
                        (n >= min).then_some(Easing::Steps(n as u32, pos))
                    }
                    "linear" => linear_easing(&parts),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

/// The y of the curve through (0,0), (x1,y1), (x2,y2), (1,1) at `x`.
fn bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    if x <= 0.0 || x >= 1.0 {
        return x.clamp(0.0, 1.0);
    }
    let at = |a: f32, b: f32, t: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    // x grows with t (x1 and x2 are within 0..1): bisect
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if at(x1, x2, mid) < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    at(y1, y2, (lo + hi) / 2.0)
}

/// `linear(<number> && <percentage>{0,2}, ...)`.
fn linear_easing(parts: &[Vec<Cv>]) -> Option<Easing> {
    let mut pts: Vec<(Option<f32>, f32)> = Vec::new();
    for p in parts.iter().take(MAX_LIST) {
        let (mut out, mut at) = (None, Vec::new());
        for c in significant(p) {
            match c {
                Cv::Tok(Token::Percentage(v)) => at.push(*v as f32 / 100.0),
                c => {
                    if out.replace(parse_number(c)?).is_some() {
                        return None;
                    }
                }
            }
        }
        let out = out?;
        match at.as_slice() {
            [] => pts.push((None, out)),
            [a] => pts.push((Some(*a), out)),
            [a, b] => pts.extend([(Some(*a), out), (Some(*b), out)]),
            _ => return None,
        }
    }
    if pts.len() < 2 {
        return None;
    }
    let n = pts.len();
    pts[0].0.get_or_insert(0.0);
    pts[n - 1].0.get_or_insert(1.0);
    // inputs never go back; missing ones are spread evenly
    let mut max = f32::NEG_INFINITY;
    for p in pts.iter_mut() {
        if let Some(v) = &mut p.0 {
            max = max.max(*v);
            *v = max;
        }
    }
    let mut i = 0;
    let mut out: Vec<(f32, f32)> = Vec::with_capacity(n);
    while i < n {
        if let Some(v) = pts[i].0 {
            out.push((v, pts[i].1));
            i += 1;
            continue;
        }
        let end = (i..n).find(|&j| pts[j].0.is_some())?;
        let (a, b) = (out.last()?.0, pts[end].0?);
        let gap = (b - a) / (end - i + 1) as f32;
        for (k, p) in pts[i..end].iter().enumerate() {
            out.push((a + gap * (k + 1) as f32, p.1));
        }
        i = end;
    }
    Some(Easing::Linear(out))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    #[default]
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FillMode {
    #[default]
    None,
    Forwards,
    Backwards,
    Both,
}

/// One entry of `animation` (times in seconds).
#[derive(Clone, Debug, PartialEq)]
pub struct Animation {
    pub name: Option<Arc<str>>,
    pub duration: f32,
    pub delay: f32,
    pub easing: Easing,
    /// Infinite for `infinite`.
    pub iterations: f32,
    pub direction: Direction,
    pub fill: FillMode,
    pub paused: bool,
}

impl Default for Animation {
    fn default() -> Self {
        Animation {
            name: None,
            duration: 0.0,
            delay: 0.0,
            easing: Easing::EASE,
            iterations: 1.0,
            direction: Direction::Normal,
            fill: FillMode::None,
            paused: false,
        }
    }
}

impl Animation {
    /// The position in the keyframes (0..1) the animation comes to rest at,
    /// or `None` when it leaves no effect behind. A paused one stays where
    /// it starts; an endless one is shown at the end of an iteration.
    pub fn resting_progress(&self) -> Option<f32> {
        let backwards = matches!(self.fill, FillMode::Backwards | FillMode::Both);
        let forwards = matches!(self.fill, FillMode::Forwards | FillMode::Both);
        let overall = if self.paused {
            if self.delay > 0.0 {
                return backwards.then(|| self.directed(0.0, 0.0));
            }
            let t = if self.duration > 0.0 {
                -self.delay / self.duration
            } else {
                f32::INFINITY
            };
            if t < self.iterations {
                return Some(self.directed(t.fract(), t.floor()));
            }
            self.iterations
        } else {
            self.iterations
        };
        if overall.is_infinite() {
            return Some(self.directed(1.0, 0.0));
        }
        if !forwards {
            return None;
        }
        // a whole number of iterations ends at the end of the last one
        if overall == 0.0 {
            return Some(self.directed(0.0, 0.0));
        }
        let whole = overall.fract() == 0.0;
        let n = if whole {
            overall - 1.0
        } else {
            overall.floor()
        };
        Some(self.directed(if whole { 1.0 } else { overall.fract() }, n))
    }

    fn directed(&self, p: f32, iteration: f32) -> f32 {
        let odd = iteration % 2.0 == 1.0;
        let back = match self.direction {
            Direction::Normal => false,
            Direction::Reverse => true,
            Direction::Alternate => odd,
            Direction::AlternateReverse => !odd,
        };
        if back {
            1.0 - p
        } else {
            p
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TransitionProperty {
    All,
    None,
    Name(Arc<str>),
}

/// One entry of `transition` (times in seconds).
#[derive(Clone, Debug, PartialEq)]
pub struct Transition {
    pub property: TransitionProperty,
    pub duration: f32,
    pub delay: f32,
    pub easing: Easing,
    pub allow_discrete: bool,
}

impl Default for Transition {
    fn default() -> Self {
        Transition {
            property: TransitionProperty::All,
            duration: 0.0,
            delay: 0.0,
            easing: Easing::EASE,
            allow_discrete: false,
        }
    }
}

/// The `animation-*` and `transition-*` longhand lists as given; a list
/// that is shorter than the names repeats. Empty lists are the initial
/// values. One shared record (`ComputedStyle::motion`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Motion {
    pub names: Vec<Option<Arc<str>>>,
    pub durations: Vec<f32>,
    pub delays: Vec<f32>,
    pub easings: Vec<Easing>,
    pub iterations: Vec<f32>,
    pub directions: Vec<Direction>,
    pub fills: Vec<FillMode>,
    pub paused: Vec<bool>,
    pub t_properties: Vec<TransitionProperty>,
    pub t_durations: Vec<f32>,
    pub t_delays: Vec<f32>,
    pub t_easings: Vec<Easing>,
    pub t_discrete: Vec<bool>,
}

fn cycle<T: Clone>(v: &[T], i: usize, initial: T) -> T {
    if v.is_empty() {
        initial
    } else {
        v[i % v.len()].clone()
    }
}

impl Motion {
    pub fn animations(&self) -> Vec<Animation> {
        let d = Animation::default();
        self.names
            .iter()
            .enumerate()
            .map(|(i, name)| Animation {
                name: name.clone(),
                duration: cycle(&self.durations, i, d.duration),
                delay: cycle(&self.delays, i, d.delay),
                easing: cycle(&self.easings, i, d.easing.clone()),
                iterations: cycle(&self.iterations, i, d.iterations),
                direction: cycle(&self.directions, i, d.direction),
                fill: cycle(&self.fills, i, d.fill),
                paused: cycle(&self.paused, i, d.paused),
            })
            .collect()
    }

    /// Is an animation named (other than `none`)?
    pub fn is_animated(&self) -> bool {
        self.names.iter().any(Option::is_some)
    }

    pub fn transitions(&self) -> Vec<Transition> {
        let d = Transition::default();
        let all = [TransitionProperty::All];
        let props = if self.t_properties.is_empty() {
            &all[..]
        } else {
            &self.t_properties
        };
        props
            .iter()
            .enumerate()
            .map(|(i, p)| Transition {
                property: p.clone(),
                duration: cycle(&self.t_durations, i, d.duration),
                delay: cycle(&self.t_delays, i, d.delay),
                easing: cycle(&self.t_easings, i, d.easing.clone()),
                allow_discrete: cycle(&self.t_discrete, i, d.allow_discrete),
            })
            .collect()
    }
}

fn kw(cv: Option<&Cv>) -> Option<String> {
    cv?.ident().map(|s| s.to_ascii_lowercase())
}

fn direction(k: &str) -> Option<Direction> {
    Some(match k {
        "normal" => Direction::Normal,
        "reverse" => Direction::Reverse,
        "alternate" => Direction::Alternate,
        "alternate-reverse" => Direction::AlternateReverse,
        _ => return None,
    })
}

fn fill_mode(k: &str) -> Option<FillMode> {
    Some(match k {
        "none" => FillMode::None,
        "forwards" => FillMode::Forwards,
        "backwards" => FillMode::Backwards,
        "both" => FillMode::Both,
        _ => return None,
    })
}

fn play_state(k: &str) -> Option<bool> {
    match k {
        "running" => Some(false),
        "paused" => Some(true),
        _ => None,
    }
}

fn iterations(cv: &Cv) -> Option<f32> {
    if kw(Some(cv)).as_deref() == Some("infinite") {
        return Some(f32::INFINITY);
    }
    parse_number(cv).filter(|v| *v >= 0.0)
}

fn duration(cv: &Cv) -> Option<f32> {
    parse_time(cv).filter(|v| *v >= 0.0)
}

fn is_wide(k: &str) -> bool {
    matches!(
        k,
        "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "default"
    )
}

/// `none`, an identifier or a string.
fn keyframes_name(cv: &Cv) -> Option<Option<Arc<str>>> {
    match cv {
        Cv::Tok(Token::Str(s)) => Some(Some(s.as_str().into())),
        Cv::Tok(Token::Ident(s)) => {
            let l = s.to_ascii_lowercase();
            if l == "none" {
                Some(None)
            } else {
                (!is_wide(&l)).then(|| Some(s.as_str().into()))
            }
        }
        _ => None,
    }
}

fn transition_property(cv: &Cv) -> Option<TransitionProperty> {
    let s = cv.ident()?;
    let l = s.to_ascii_lowercase();
    Some(match l.as_str() {
        "all" => TransitionProperty::All,
        "none" => TransitionProperty::None,
        _ if is_wide(&l) => return None,
        _ if s.starts_with("--") => TransitionProperty::Name(s.into()),
        _ => TransitionProperty::Name(l.as_str().into()),
    })
}

/// A comma-separated list of single component values.
fn list<T>(value: &[Cv], f: impl Fn(&Cv) -> Option<T>) -> Option<Vec<T>> {
    split_commas(value)
        .iter()
        .take(MAX_LIST)
        .map(|p| match significant(p).as_slice() {
            [c] => f(c),
            _ => None,
        })
        .collect()
}

fn animation(p: &[Cv]) -> Option<Animation> {
    let mut a = Animation::default();
    let (mut dur, mut delay, mut ease, mut iter) = (None, None, None, None);
    let (mut dir, mut fill, mut paused, mut name) = (None, None, None, None);
    for c in significant(p) {
        let k = kw(Some(c)).unwrap_or_default();
        if dur.is_none() && duration(c).is_some() {
            dur = duration(c);
        } else if delay.is_none() && parse_time(c).is_some() {
            // the first time, when it can't be a duration
            delay = parse_time(c);
        } else if ease.is_none() && Easing::parse(c).is_some() {
            ease = Easing::parse(c);
        } else if iter.is_none() && iterations(c).is_some() {
            iter = iterations(c);
        } else if dir.is_none() && direction(&k).is_some() {
            dir = direction(&k);
        } else if fill.is_none() && fill_mode(&k).is_some() {
            fill = fill_mode(&k);
        } else if paused.is_none() && play_state(&k).is_some() {
            paused = play_state(&k);
        } else if name.is_none() {
            name = Some(keyframes_name(c)?);
        } else {
            return None;
        }
    }
    a.name = name.flatten();
    a.duration = dur.unwrap_or(a.duration);
    a.delay = delay.unwrap_or(a.delay);
    a.easing = ease.unwrap_or(a.easing);
    a.iterations = iter.unwrap_or(a.iterations);
    a.direction = dir.unwrap_or_default();
    a.fill = fill.unwrap_or_default();
    a.paused = paused.unwrap_or_default();
    Some(a)
}

fn transition(p: &[Cv]) -> Option<Transition> {
    let mut t = Transition::default();
    let (mut dur, mut delay, mut ease, mut prop, mut discrete) = (None, None, None, None, None);
    for c in significant(p) {
        let k = kw(Some(c)).unwrap_or_default();
        if dur.is_none() && duration(c).is_some() {
            dur = duration(c);
        } else if delay.is_none() && parse_time(c).is_some() {
            // the first time, when it can't be a duration
            delay = parse_time(c);
        } else if ease.is_none() && Easing::parse(c).is_some() {
            ease = Easing::parse(c);
        } else if discrete.is_none() && matches!(k.as_str(), "allow-discrete" | "normal") {
            discrete = Some(k == "allow-discrete");
        } else if prop.is_none() {
            prop = Some(transition_property(c)?);
        } else {
            return None;
        }
    }
    t.property = prop.unwrap_or(t.property);
    t.duration = dur.unwrap_or(0.0);
    t.delay = delay.unwrap_or(0.0);
    t.easing = ease.unwrap_or(t.easing);
    t.allow_discrete = discrete.unwrap_or(false);
    Some(t)
}

/// Is `name` an animation or transition property?
pub fn handles_motion(name: &str) -> bool {
    matches!(
        name,
        "animation"
            | "animation-name"
            | "animation-duration"
            | "animation-delay"
            | "animation-timing-function"
            | "animation-iteration-count"
            | "animation-direction"
            | "animation-fill-mode"
            | "animation-play-state"
            | "transition"
            | "transition-property"
            | "transition-duration"
            | "transition-delay"
            | "transition-timing-function"
            | "transition-behavior"
    )
}

/// The property a `-webkit-` prefixed animation property stands for.
pub fn unprefixed(name: &str) -> &str {
    match name.strip_prefix("-webkit-") {
        Some(n) if handles_motion(n) || matches!(n, "filter" | "clip-path") => n,
        _ => name,
    }
}

/// Apply one declaration; `None` if the value is invalid.
pub fn apply_motion(m: &mut Motion, name: &str, value: &[Cv]) -> Option<()> {
    let k = |c: &Cv| kw(Some(c));
    match name {
        "animation" => {
            let v: Vec<Animation> = split_commas(value)
                .iter()
                .take(MAX_LIST)
                .map(|p| (!p.is_empty()).then(|| animation(p))?)
                .collect::<Option<_>>()?;
            m.names = v.iter().map(|a| a.name.clone()).collect();
            m.durations = v.iter().map(|a| a.duration).collect();
            m.delays = v.iter().map(|a| a.delay).collect();
            m.iterations = v.iter().map(|a| a.iterations).collect();
            m.directions = v.iter().map(|a| a.direction).collect();
            m.fills = v.iter().map(|a| a.fill).collect();
            m.paused = v.iter().map(|a| a.paused).collect();
            m.easings = v.into_iter().map(|a| a.easing).collect();
        }
        "animation-name" => m.names = list(value, keyframes_name)?,
        "animation-duration" => {
            m.durations = list(value, |c| {
                if k(c).as_deref() == Some("auto") {
                    return Some(0.0);
                }
                duration(c)
            })?
        }
        "animation-delay" => m.delays = list(value, parse_time)?,
        "animation-timing-function" => m.easings = list(value, Easing::parse)?,
        "animation-iteration-count" => m.iterations = list(value, iterations)?,
        "animation-direction" => m.directions = list(value, |c| direction(&k(c)?))?,
        "animation-fill-mode" => m.fills = list(value, |c| fill_mode(&k(c)?))?,
        "animation-play-state" => m.paused = list(value, |c| play_state(&k(c)?))?,
        "transition" => {
            let v: Vec<Transition> = split_commas(value)
                .iter()
                .take(MAX_LIST)
                .map(|p| (!p.is_empty()).then(|| transition(p))?)
                .collect::<Option<_>>()?;
            // `none` only stands alone
            if v.len() > 1 && v.iter().any(|t| t.property == TransitionProperty::None) {
                return None;
            }
            m.t_properties = v.iter().map(|t| t.property.clone()).collect();
            m.t_durations = v.iter().map(|t| t.duration).collect();
            m.t_delays = v.iter().map(|t| t.delay).collect();
            m.t_discrete = v.iter().map(|t| t.allow_discrete).collect();
            m.t_easings = v.into_iter().map(|t| t.easing).collect();
        }
        "transition-property" => {
            let v = list(value, transition_property)?;
            if v.len() > 1 && v.contains(&TransitionProperty::None) {
                return None;
            }
            m.t_properties = v;
        }
        "transition-duration" => m.t_durations = list(value, duration)?,
        "transition-delay" => m.t_delays = list(value, parse_time)?,
        "transition-timing-function" => m.t_easings = list(value, Easing::parse)?,
        "transition-behavior" => {
            m.t_discrete = list(value, |c| match k(c)?.as_str() {
                "normal" => Some(false),
                "allow-discrete" => Some(true),
                _ => None,
            })?
        }
        _ => return None,
    }
    Some(())
}

/// Copy one property (or every longhand of a shorthand).
pub fn copy_motion(d: &mut Motion, name: &str, s: &Motion) {
    let all_a = name == "animation";
    let all_t = name == "transition";
    macro_rules! copy {
        ($all:expr, $n:literal, $f:ident) => {
            if $all || name == $n {
                d.$f = s.$f.clone();
            }
        };
    }
    copy!(all_a, "animation-name", names);
    copy!(all_a, "animation-duration", durations);
    copy!(all_a, "animation-delay", delays);
    copy!(all_a, "animation-timing-function", easings);
    copy!(all_a, "animation-iteration-count", iterations);
    copy!(all_a, "animation-direction", directions);
    copy!(all_a, "animation-fill-mode", fills);
    copy!(all_a, "animation-play-state", paused);
    copy!(all_t, "transition-property", t_properties);
    copy!(all_t, "transition-duration", t_durations);
    copy!(all_t, "transition-delay", t_delays);
    copy!(all_t, "transition-timing-function", t_easings);
    copy!(all_t, "transition-behavior", t_discrete);
}

// ---------------------------------------------------------------- filters

/// One function of `filter` or `backdrop-filter`.
#[derive(Clone, Debug, PartialEq)]
pub enum Filter {
    /// The standard deviation in px.
    Blur(f32),
    Brightness(f32),
    Contrast(f32),
    Grayscale(f32),
    /// Degrees.
    HueRotate(f32),
    Invert(f32),
    Opacity(f32),
    Saturate(f32),
    Sepia(f32),
    /// `spread` is 0 and `inset` false.
    DropShadow(BoxShadow),
    /// `url(#id)`: an SVG filter.
    Url(Arc<str>),
}

/// `none` or a list of filter functions.
pub fn parse_filter(items: &[&Cv], u: &UnitCtx) -> Option<Vec<Filter>> {
    if let [c] = items {
        if kw(Some(c)).as_deref() == Some("none") {
            return Some(Vec::new());
        }
    }
    if items.len() > MAX_LIST {
        return None;
    }
    items.iter().map(|c| filter(c, u)).collect()
}

fn filter(cv: &Cv, u: &UnitCtx) -> Option<Filter> {
    if let Some(url) = url_of(cv) {
        return Some(Filter::Url(url.as_str().into()));
    }
    let Cv::Func(f, args) = cv else { return None };
    if f == "drop-shadow" {
        let mut v = parse_shadows(args, u, false)?;
        return (v.len() == 1).then(|| Filter::DropShadow(v.remove(0)));
    }
    let args = significant(args);
    let arg = match args.as_slice() {
        [] => None,
        [c] => Some(*c),
        _ => return None,
    };
    let amount = |initial: f32| {
        match arg {
            None => Some(initial),
            Some(Cv::Tok(Token::Percentage(p))) => Some(*p as f32 / 100.0),
            Some(c) => parse_number(c),
        }
        .filter(|v| *v >= 0.0)
    };
    Some(match f.as_str() {
        "blur" => Filter::Blur(match arg {
            Some(c) => parse_lp_nonneg(c, u)?.fixed()?,
            None => 0.0,
        }),
        "hue-rotate" => Filter::HueRotate(match arg {
            None | Some(Cv::Tok(Token::Number(_, _))) => match arg {
                Some(Cv::Tok(Token::Number(v, _))) if *v != 0.0 => return None,
                _ => 0.0,
            },
            Some(c) => parse_angle(c)?,
        }),
        "brightness" => Filter::Brightness(amount(1.0)?),
        "contrast" => Filter::Contrast(amount(1.0)?),
        "saturate" => Filter::Saturate(amount(1.0)?),
        "grayscale" => Filter::Grayscale(amount(1.0)?.min(1.0)),
        "invert" => Filter::Invert(amount(1.0)?.min(1.0)),
        "opacity" => Filter::Opacity(amount(1.0)?.min(1.0)),
        "sepia" => Filter::Sepia(amount(1.0)?.min(1.0)),
        _ => return None,
    })
}

// ------------------------------------------------------------- blend modes

/// The keywords of `mix-blend-mode` and `background-blend-mode`.
const BLEND_MODES: [&str; 18] = [
    "normal",
    "multiply",
    "screen",
    "overlay",
    "darken",
    "lighten",
    "color-dodge",
    "color-burn",
    "hard-light",
    "soft-light",
    "difference",
    "exclusion",
    "hue",
    "saturation",
    "color",
    "luminosity",
    "plus-darker",
    "plus-lighter",
];

/// A blend mode; the default is `normal`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlendMode(u8);

impl BlendMode {
    pub fn parse(keyword: &str) -> Option<BlendMode> {
        let i = BLEND_MODES.iter().position(|m| *m == keyword)?;
        // plus-darker is not supported
        (keyword != "plus-darker").then_some(BlendMode(i as u8))
    }

    pub fn name(self) -> &'static str {
        BLEND_MODES[self.0 as usize]
    }

    pub fn is_normal(self) -> bool {
        self.0 == 0
    }
}

// -------------------------------------------------------------- clip-path

/// The radius of a `circle()` or one axis of an `ellipse()`.
#[derive(Clone, Debug, PartialEq)]
pub enum ShapeRadius {
    ClosestSide,
    FarthestSide,
    Lp(Lp),
}

/// A basic shape; lengths are relative to the reference box.
#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    /// `inset()`, `rect()` and `xywh()`: top, right, bottom, left, and the
    /// corner radii as in `border-radius`.
    Inset {
        inset: [Lp; 4],
        radius: [Lp; 4],
        radius_y: [Lp; 4],
    },
    Circle {
        r: ShapeRadius,
        at: (Lp, Lp),
    },
    Ellipse {
        rx: ShapeRadius,
        ry: ShapeRadius,
        at: (Lp, Lp),
    },
    Polygon {
        evenodd: bool,
        points: Vec<(Lp, Lp)>,
    },
    /// SVG path data in px.
    Path {
        evenodd: bool,
        d: String,
    },
}

/// `clip-path` with a basic shape, a reference box or both.
#[derive(Clone, Debug, PartialEq)]
pub struct ClipShape {
    /// `None` clips to the reference box (with its rounded corners).
    pub shape: Option<Shape>,
    pub reference: BgBox,
}

/// Points kept of one `polygon()`.
const MAX_POINTS: usize = 10_000;

/// `clip-path` without `none` and `url()`.
pub fn parse_clip_shape(items: &[&Cv], u: &UnitCtx) -> Option<ClipShape> {
    let (mut shape, mut reference) = (None, None);
    for c in items {
        if let Some(k) = kw(Some(c)) {
            let b = match k.as_str() {
                "border-box" | "margin-box" | "stroke-box" | "view-box" => BgBox::Border,
                "padding-box" => BgBox::Padding,
                "content-box" | "fill-box" => BgBox::Content,
                _ => return None,
            };
            if reference.replace(b).is_some() {
                return None;
            }
        } else if shape.replace(parse_shape(c, u)?).is_some() {
            return None;
        }
    }
    (!items.is_empty()).then(|| ClipShape {
        shape,
        reference: reference.unwrap_or(BgBox::Border),
    })
}

/// The old `clip: rect(top, right, bottom, left)`, as the shape `rect()` of
/// `clip-path` gives. Commas are optional.
pub fn parse_legacy_clip(cv: &Cv, u: &UnitCtx) -> Option<ClipShape> {
    let Cv::Func(f, args) = cv else { return None };
    let mut items = significant(args);
    items.retain(|c| !matches!(c, Cv::Tok(Token::Comma)));
    if f != "rect" || items.len() != 4 {
        return None;
    }
    let edge = |i: usize, end: bool| -> Option<Lp> {
        if kw(Some(items[i])).as_deref() == Some("auto") {
            return Some(Lp::Pct(if end { 100.0 } else { 0.0 }));
        }
        parse_lp(items[i], u)
    };
    let inset = [
        edge(0, false)?,
        from_end(&edge(1, true)?, None),
        from_end(&edge(2, true)?, None),
        edge(3, false)?,
    ];
    Some(ClipShape {
        shape: Some(Shape::Inset {
            inset,
            radius: Default::default(),
            radius_y: Default::default(),
        }),
        reference: BgBox::Border,
    })
}

/// `100% - a - b`.
fn from_end(a: &Lp, b: Option<&Lp>) -> Lp {
    let calc = |l: &Lp| match l {
        Lp::Px(v) => Calc::Px(*v),
        Lp::Pct(v) => Calc::Pct(*v),
        Lp::Calc(c) => (**c).clone(),
    };
    let mut c = Calc::Sub(Box::new(Calc::Pct(100.0)), Box::new(calc(a)));
    if let Some(b) = b {
        c = Calc::Sub(Box::new(c), Box::new(calc(b)));
    }
    Lp::Calc(Arc::new(c))
}

type Radii = ([Lp; 4], [Lp; 4]);

fn round_part(items: &[&Cv], u: &UnitCtx) -> Option<Radii> {
    let side = |v: &[&Cv]| -> Option<[Lp; 4]> {
        let v: Option<Vec<Lp>> = v.iter().map(|c| parse_lp_nonneg(c, u)).collect();
        box4(v?)
    };
    match items
        .iter()
        .position(|c| matches!(c, Cv::Tok(Token::Delim('/'))))
    {
        Some(i) => Some((side(&items[..i])?, side(&items[i + 1..])?)),
        None => side(items).map(|x| (x.clone(), x)),
    }
}

fn parse_shape(cv: &Cv, u: &UnitCtx) -> Option<Shape> {
    let Cv::Func(f, args) = cv else { return None };
    let items = significant(args);
    let split = |word: &str| -> (Vec<&Cv>, Option<Vec<&Cv>>) {
        match items
            .iter()
            .position(|c| kw(Some(c)).as_deref() == Some(word))
        {
            Some(i) => (items[..i].to_vec(), Some(items[i + 1..].to_vec())),
            None => (items.clone(), None),
        }
    };
    match f.as_str() {
        "inset" | "rect" | "xywh" => {
            let (head, round) = split("round");
            let (radius, radius_y) = match round {
                Some(r) => round_part(&r, u)?,
                None => Default::default(),
            };
            let auto = |c: &Cv, end: bool| -> Option<Lp> {
                if kw(Some(c)).as_deref() == Some("auto") {
                    return Some(Lp::Pct(if end { 100.0 } else { 0.0 }));
                }
                parse_lp(c, u)
            };
            let inset = match (f.as_str(), head.as_slice()) {
                ("inset", v) => {
                    let v: Option<Vec<Lp>> = v.iter().map(|c| parse_lp(c, u)).collect();
                    box4(v?)?
                }
                ("rect", [t, r, b, l]) => [
                    auto(t, false)?,
                    from_end(&auto(r, true)?, None),
                    from_end(&auto(b, true)?, None),
                    auto(l, false)?,
                ],
                ("xywh", [x, y, w, h]) => {
                    let (x, y) = (parse_lp(x, u)?, parse_lp(y, u)?);
                    let (w, h) = (parse_lp_nonneg(w, u)?, parse_lp_nonneg(h, u)?);
                    [y.clone(), from_end(&x, Some(&w)), from_end(&y, Some(&h)), x]
                }
                _ => return None,
            };
            Some(Shape::Inset {
                inset,
                radius,
                radius_y,
            })
        }
        "circle" | "ellipse" => {
            let (head, at) = split("at");
            let at = match at {
                Some(p) => bg_position(&p, u)?,
                None => (Lp::Pct(50.0), Lp::Pct(50.0)),
            };
            let r = |c: &Cv| match kw(Some(c)).as_deref() {
                Some("closest-side") => Some(ShapeRadius::ClosestSide),
                Some("farthest-side") => Some(ShapeRadius::FarthestSide),
                _ => parse_lp_nonneg(c, u).map(ShapeRadius::Lp),
            };
            match (f.as_str(), head.as_slice()) {
                ("circle", []) => Some(Shape::Circle {
                    r: ShapeRadius::ClosestSide,
                    at,
                }),
                ("circle", [c]) => Some(Shape::Circle { r: r(c)?, at }),
                ("ellipse", []) => Some(Shape::Ellipse {
                    rx: ShapeRadius::ClosestSide,
                    ry: ShapeRadius::ClosestSide,
                    at,
                }),
                ("ellipse", [a, b]) => Some(Shape::Ellipse {
                    rx: r(a)?,
                    ry: r(b)?,
                    at,
                }),
                _ => None,
            }
        }
        "polygon" | "path" => {
            let mut parts = split_commas(args);
            let rule = match parts.first()?.as_slice() {
                [c] => kw(Some(c)),
                _ => None,
            };
            let evenodd = match rule.as_deref() {
                Some("evenodd") => true,
                Some("nonzero") | None => false,
                _ => return None,
            };
            if rule.is_some() {
                parts.remove(0);
            }
            if f == "path" {
                return match parts.as_slice() {
                    [p] => match p.as_slice() {
                        [Cv::Tok(Token::Str(d))] => Some(Shape::Path {
                            evenodd,
                            d: d.clone(),
                        }),
                        _ => None,
                    },
                    _ => None,
                };
            }
            let points: Vec<(Lp, Lp)> = parts
                .iter()
                .take(MAX_POINTS)
                .map(|p| match significant(p).as_slice() {
                    [x, y] => Some((parse_lp(x, u)?, parse_lp(y, u)?)),
                    _ => None,
                })
                .collect::<Option<_>>()?;
            (!points.is_empty()).then_some(Shape::Polygon { evenodd, points })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::{BoxShadow, ComputedStyle};
    use crate::values::CColor;

    fn style(css: &str) -> ComputedStyle {
        let mut s = ComputedStyle::default();
        for d in crate::parser::parse_inline_style(css) {
            s.apply(
                &d.name,
                &d.value,
                &ComputedStyle::default(),
                &UnitCtx::default(),
            );
        }
        s
    }

    #[test]
    fn animation_shorthand_and_longhands() {
        let s = style("animation: 2s ease-in 500ms infinite alternate both slide, \"b c\" 1s steps(3, jump-none)");
        let a = s.motion().animations();
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].name.as_deref(), Some("slide"));
        assert_eq!((a[0].duration, a[0].delay), (2.0, 0.5));
        assert_eq!(a[0].easing, Easing::CubicBezier(0.42, 0.0, 1.0, 1.0));
        assert!(a[0].iterations.is_infinite());
        assert_eq!(
            (a[0].direction, a[0].fill),
            (Direction::Alternate, FillMode::Both)
        );
        assert_eq!(a[1].name.as_deref(), Some("b c"));
        assert_eq!(a[1].easing, Easing::Steps(3, StepPosition::JumpNone));
        // lists repeat to the number of names
        let s = style(
            "animation-name: a, b, c; animation-duration: 1s, 2s; animation-play-state: paused",
        );
        let a = s.motion().animations();
        assert_eq!(
            a.iter().map(|a| a.duration).collect::<Vec<_>>(),
            [1.0, 2.0, 1.0]
        );
        assert!(a.iter().all(|a| a.paused));
        // a negative time can only be the delay
        let s = style("animation: a -1s");
        assert_eq!(s.motion().animations()[0].delay, -1.0);
        for bad in [
            "animation: 1s 2s 3s a",
            "animation: a b",
            "animation: -1s -1s a",
            "animation-duration: 1",
            "animation-iteration-count: -1",
            "animation-timing-function: cubic-bezier(2, 0, 0, 0)",
            "animation-timing-function: steps(0)",
            "animation-name: a b",
            "transition: none 1s, color 1s",
            "transition-duration: -1s",
        ] {
            assert_eq!(style(bad).motion, None, "{bad}");
        }
    }

    #[test]
    fn transitions() {
        let s = style("transition: opacity .3s, Transform 1s linear 2s allow-discrete");
        let t = s.motion().transitions();
        assert_eq!(t[0].property, TransitionProperty::Name("opacity".into()));
        assert_eq!((t[0].duration, &t[0].easing), (0.3, &Easing::EASE));
        assert_eq!(t[1].property, TransitionProperty::Name("transform".into()));
        assert!(t[1].allow_discrete && t[1].delay == 2.0);
        assert_eq!(style("").motion().transitions(), [Transition::default()]);
        let s = style("-webkit-transition: all 1s");
        assert_eq!(s.motion().transitions()[0].duration, 1.0);
    }

    #[test]
    fn linear_easing_fills_in_positions() {
        let s =
            style("animation-name: a; animation-timing-function: linear(0, 0.5, 0.2 60% 80%, 1)");
        assert_eq!(
            s.motion().animations()[0].easing,
            Easing::Linear(vec![
                (0.0, 0.0),
                (0.3, 0.5),
                (0.6, 0.2),
                (0.8, 0.2),
                (1.0, 1.0)
            ])
        );
    }

    #[test]
    fn where_animations_come_to_rest() {
        for (css, want) in [
            ("a 1s", None),
            ("a 1s forwards", Some(1.0)),
            ("a 1s both reverse", Some(0.0)),
            ("a 1s 2 alternate forwards", Some(0.0)),
            ("a 1s 3 alternate forwards", Some(1.0)),
            ("a 1s 2 alternate-reverse forwards", Some(1.0)),
            ("a 1s 2.25 forwards", Some(0.25)),
            ("a 1s 0 forwards", Some(0.0)),
            ("a 1s infinite", Some(1.0)),
            ("a 1s infinite reverse", Some(0.0)),
            ("a 4s paused", Some(0.0)),
            ("a 4s -1s paused", Some(0.25)),
            ("a 4s 1s paused", None),
            ("a 4s 1s paused backwards", Some(0.0)),
            ("a 4s -9s paused", None),
        ] {
            let s = style(&format!("animation: {css}"));
            assert_eq!(s.motion().animations()[0].resting_progress(), want, "{css}");
        }
    }

    #[test]
    fn filters() {
        let s = style(
            "filter: blur(2px) brightness(150%) grayscale(3) invert() hue-rotate(0.5turn) \
             drop-shadow(red 1px 2px 3px) url(#f); backdrop-filter: saturate(.5)",
        );
        let f = &s.filter;
        assert_eq!(
            f[..4],
            [
                Filter::Blur(2.0),
                Filter::Brightness(1.5),
                Filter::Grayscale(1.0),
                Filter::Invert(1.0)
            ]
        );
        assert_eq!(f[4], Filter::HueRotate(180.0));
        let red = CColor::Rgba(crate::Color::rgb(255, 0, 0));
        assert_eq!(
            f[5],
            Filter::DropShadow(BoxShadow {
                x: 1.0,
                y: 2.0,
                blur: 3.0,
                spread: 0.0,
                color: red,
                inset: false
            })
        );
        assert_eq!(f[6], Filter::Url("#f".into()));
        assert_eq!(s.backdrop_filter[..], [Filter::Saturate(0.5)]);
        for bad in [
            "blur(-1px)",
            "blur(10%)",
            "contrast(-1)",
            "sepia(1 1)",
            "hue-rotate(10)",
            "foo(1)",
            "none blur(1px)",
            "drop-shadow(1px 1px, 2px 2px)",
        ] {
            assert!(style(&format!("filter: {bad}")).filter.is_empty(), "{bad}");
        }
        assert!(style("filter: blur(1px); filter: none").filter.is_empty());
    }

    #[test]
    fn clip_shapes() {
        let clip = |v: &str| {
            style(&format!("clip-path: {v}"))
                .clip_shape
                .as_deref()
                .cloned()
        };
        let shape = |v: &str| {
            clip(v)
                .and_then(|c| c.shape)
                .unwrap_or_else(|| panic!("{v}"))
        };
        let Shape::Inset {
            inset,
            radius,
            radius_y,
        } = shape("inset(10% 5px round 4px / 2px)")
        else {
            panic!()
        };
        assert_eq!(
            inset,
            [Lp::Pct(10.0), Lp::Px(5.0), Lp::Pct(10.0), Lp::Px(5.0)]
        );
        assert_eq!((&radius[0], &radius_y[3]), (&Lp::Px(4.0), &Lp::Px(2.0)));
        let Shape::Inset { inset, .. } = shape("xywh(10px 20% 50px 30px)") else {
            panic!()
        };
        assert_eq!(inset.map(|l| l.resolve(100.0)), [20.0, 40.0, 50.0, 10.0]);
        let Shape::Inset { inset, .. } = shape("rect(5px 60px auto 10%)") else {
            panic!()
        };
        assert_eq!(inset.map(|l| l.resolve(100.0)), [5.0, 40.0, 0.0, 10.0]);
        assert_eq!(
            shape("circle()"),
            Shape::Circle {
                r: ShapeRadius::ClosestSide,
                at: (Lp::Pct(50.0), Lp::Pct(50.0))
            }
        );
        assert_eq!(
            shape("ellipse(1px farthest-side at left 20px)"),
            Shape::Ellipse {
                rx: ShapeRadius::Lp(Lp::Px(1.0)),
                ry: ShapeRadius::FarthestSide,
                at: (Lp::Pct(0.0), Lp::Px(20.0))
            }
        );
        assert_eq!(
            shape("polygon(evenodd, 0 0, 100% 1px)"),
            Shape::Polygon {
                evenodd: true,
                points: vec![(Lp::Px(0.0), Lp::Px(0.0)), (Lp::Pct(100.0), Lp::Px(1.0))]
            }
        );
        assert_eq!(
            shape("path('M0 0h9')"),
            Shape::Path {
                evenodd: false,
                d: "M0 0h9".into()
            }
        );
        assert_eq!(
            clip("content-box circle(2px)").unwrap().reference,
            BgBox::Content
        );
        assert_eq!(clip("padding-box").unwrap().shape, None);
        for bad in [
            "circle(-1px)",
            "circle(1px 2px)",
            "polygon()",
            "polygon(1px)",
            "inset()",
            "circle() circle()",
            "blob",
        ] {
            assert_eq!(clip(bad), None, "{bad}");
        }
        assert_eq!(
            style("clip-path: circle(); clip-path: none").clip_shape,
            None
        );
        assert_eq!(
            style("clip-path: circle(); clip-path: url(#a)").clip_shape,
            None
        );
    }
}
