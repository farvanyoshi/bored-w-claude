//! Media queries (Media Queries Level 4 subset) and `@supports`.

use crate::parser::{split_commas, Cv};
use crate::tokenizer::Token;
use crate::values::{parse_lp, parse_number, significant, UnitCtx};

/// The environment media queries are evaluated against.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MediaContext {
    /// Viewport size in CSS px.
    pub width: f32,
    pub height: f32,
    /// Device pixels per CSS px.
    pub dpr: f32,
    pub dark: bool,
}

impl Default for MediaContext {
    fn default() -> Self {
        MediaContext {
            width: 1024.0,
            height: 768.0,
            dpr: 1.0,
            dark: false,
        }
    }
}

/// What a condition is evaluated against: the viewport for `@media`, the
/// container box for `@container`.
struct Env<'a> {
    ctx: &'a MediaContext,
    units: UnitCtx,
    /// Set for a container query: `style()` answers.
    style: Option<&'a dyn Fn(&[Cv]) -> bool>,
}

impl Env<'_> {
    fn length(&self, cv: &Cv) -> Option<f32> {
        match cv {
            Cv::Tok(Token::Number(v, _)) => Some(*v as f32),
            _ => parse_lp(cv, &self.units)?.fixed(),
        }
    }
}

fn resolution(cv: &Cv) -> Option<f32> {
    match cv {
        Cv::Tok(Token::Dimension(v, unit)) => match unit.as_str() {
            "dppx" | "x" => Some(*v as f32),
            "dpi" => Some(*v as f32 / 96.0),
            "dpcm" => Some(*v as f32 * 2.54 / 96.0),
            _ => None,
        },
        _ => parse_number(cv),
    }
}

fn ratio(items: &[&Cv]) -> Option<f32> {
    let nums: Vec<f32> = items.iter().filter_map(|c| parse_number(c)).collect();
    match nums.as_slice() {
        [a, b] if *b != 0.0 => Some(a / b),
        [a] => Some(*a),
        _ => None,
    }
}

fn feature_value(name: &str, env: &Env) -> Option<f32> {
    let ctx = env.ctx;
    Some(match name {
        "width" | "inline-size" => ctx.width,
        "height" | "block-size" => ctx.height,
        "aspect-ratio" => ctx.width / ctx.height.max(1.0),
        // the rest is about the device, not a container
        _ if env.style.is_some() => return None,
        "device-width" => ctx.width,
        "device-height" => ctx.height,
        "device-aspect-ratio" => ctx.width / ctx.height.max(1.0),
        "resolution" | "device-pixel-ratio" | "-webkit-device-pixel-ratio" => ctx.dpr,
        "color" => 8.0,
        "monochrome" | "grid" => 0.0,
        _ => return None,
    })
}

/// `None` is "unknown" (an unknown feature or a bad value), which is false
/// also when it is negated.
fn compare(name: &str, value: &[&Cv], env: &Env, op: &str) -> Option<bool> {
    let actual = feature_value(name, env)?;
    let w = if name.contains("resolution") || name.contains("pixel-ratio") {
        resolution(value.first()?)
    } else if name.contains("aspect-ratio") {
        ratio(value)
    } else {
        env.length(value.first()?)
    }?;
    Some(match op {
        "min" | ">=" => actual >= w,
        "max" | "<=" => actual <= w,
        ">" => actual > w,
        "<" => actual < w,
        _ => (actual - w).abs() < 0.01,
    })
}

/// Evaluate one `( ... )` media feature.
fn eval_feature(inner: &[Cv], env: &Env) -> Option<bool> {
    let items = significant(inner);
    // nested condition: ((a) or (b)), (not (x)), (style(--a))
    let nested = match items.first()? {
        Cv::Block('(', _) => true,
        Cv::Func(f, _) => f == "style" && env.style.is_some(),
        c => c.ident().is_some_and(|s| s.eq_ignore_ascii_case("not")),
    };
    if nested {
        return eval_condition(inner, env);
    }
    // range syntax: (width >= 600px), (400px <= width <= 700px)
    let is_op = |c: &Cv| matches!(c, Cv::Tok(Token::Delim('<' | '>' | '=')));
    if items.iter().any(|c| is_op(c)) {
        // collapse into (name, op, value) comparisons
        let mut parts: Vec<Vec<&Cv>> = vec![Vec::new()];
        let mut opstrs: Vec<String> = Vec::new();
        let mut i = 0;
        while i < items.len() {
            if let Cv::Tok(Token::Delim(c @ ('<' | '>' | '='))) = items[i] {
                let mut op = c.to_string();
                if let Some(Cv::Tok(Token::Delim('='))) = items.get(i + 1) {
                    if *c != '=' {
                        op.push('=');
                        i += 1;
                    }
                }
                opstrs.push(op);
                parts.push(Vec::new());
            } else {
                parts.last_mut().unwrap().push(items[i]);
            }
            i += 1;
        }
        let flip = |op: &str| {
            match op {
                "<" => ">",
                ">" => "<",
                "<=" => ">=",
                ">=" => "<=",
                o => o,
            }
            .to_string()
        };
        let mut ok = true;
        for (k, op) in opstrs.iter().enumerate() {
            let (l, r) = (&parts[k], &parts[k + 1]);
            if let Some(n) = l.first().and_then(|c| c.ident()) {
                ok &= compare(&n.to_ascii_lowercase(), r, env, op)?;
            } else {
                let n = r.first().and_then(|c| c.ident())?;
                ok &= compare(&n.to_ascii_lowercase(), l, env, &flip(op))?;
            }
        }
        return Some(ok);
    }
    let name = items.first()?.ident()?.to_ascii_lowercase();
    let colon = items
        .iter()
        .position(|c| matches!(c, Cv::Tok(Token::Colon)));
    let value: Vec<&Cv> = colon.map(|c| items[c + 1..].to_vec()).unwrap_or_default();
    let vkw = value
        .first()
        .and_then(|c| c.ident())
        .map(|s| s.to_ascii_lowercase());
    let is = |k: &str| Some(vkw.as_deref() == Some(k));
    let ctx = env.ctx;
    if name == "orientation" {
        return is(if ctx.width >= ctx.height {
            "landscape"
        } else {
            "portrait"
        });
    }
    if env.style.is_none() {
        match name.as_str() {
            "prefers-color-scheme" => return is(if ctx.dark { "dark" } else { "light" }),
            "prefers-reduced-motion" => {
                return Some(colon.is_none() || vkw.as_deref() == Some("reduce"))
            }
            "prefers-contrast" => return is("no-preference"),
            "prefers-reduced-transparency"
            | "prefers-reduced-data"
            | "forced-colors"
            | "inverted-colors" => {
                return Some(matches!(vkw.as_deref(), Some("no-preference" | "none")))
            }
            "hover" | "any-hover" => {
                return Some(colon.is_none() || vkw.as_deref() == Some("hover"))
            }
            "pointer" | "any-pointer" => {
                return Some(colon.is_none() || vkw.as_deref() == Some("fine"))
            }
            "scripting" => return is("none"),
            "update" => return is("fast"),
            "display-mode" => return is("browser"),
            "color-gamut" => return is("srgb"),
            "dynamic-range" | "video-dynamic-range" => return is("standard"),
            _ => {}
        }
    }
    if colon.is_none() {
        return feature_value(&name, env).map(|v| v != 0.0);
    }
    let bare = name.strip_prefix("-webkit-").unwrap_or(&name);
    if let Some(n) = bare.strip_prefix("min-") {
        compare(n, &value, env, "min")
    } else if let Some(n) = bare.strip_prefix("max-") {
        compare(n, &value, env, "max")
    } else {
        compare(&name, &value, env, "=")
    }
}

/// `<media-condition>`: features joined with and/or, possibly negated
/// (three-valued logic: `None` is unknown).
fn eval_condition(cvs: &[Cv], env: &Env) -> Option<bool> {
    let items = significant(cvs);
    let mut negate = false;
    let mut result: Option<Option<bool>> = None;
    let mut op = "and".to_string();
    for it in items {
        let mut v = match it {
            Cv::Tok(Token::Ident(k)) => match k.to_ascii_lowercase().as_str() {
                "not" => {
                    negate = true;
                    continue;
                }
                "and" | "or" => {
                    op = k.to_ascii_lowercase();
                    continue;
                }
                _ => return None,
            },
            Cv::Block('(', inner) => eval_feature(inner, env),
            Cv::Func(f, args) if f == "style" => env.style.map(|s| s(args)),
            _ => return None,
        };
        // an unknown feature makes a whole container query unknown
        if v.is_none() && env.style.is_some() {
            return None;
        }
        if std::mem::take(&mut negate) {
            v = v.map(|v| !v);
        }
        result = Some(match (result, v) {
            (None, v) => v,
            (Some(Some(true)), Some(true)) => Some(true),
            (Some(a), b) if op == "or" => {
                if a == Some(true) || b == Some(true) {
                    Some(true)
                } else {
                    a.and(b)
                }
            }
            (Some(a), b) => {
                if a == Some(false) || b == Some(false) {
                    Some(false)
                } else {
                    a.and(b)
                }
            }
        });
    }
    result?
}

/// Evaluate a media query list (empty = all).
pub fn evaluate(query: &[Cv], ctx: &MediaContext) -> bool {
    if significant(query).is_empty() {
        return true;
    }
    // lengths are relative to the initial font size and the viewport
    let env = Env {
        ctx,
        units: UnitCtx {
            vw: ctx.width,
            vh: ctx.height,
            ..Default::default()
        },
        style: None,
    };
    split_commas(query).iter().any(|q| eval_query(q, &env))
}

/// Evaluate a container condition for a container with a content box of
/// `size`; `units` are the container's, `style` answers `style(...)`.
pub fn evaluate_container(
    query: &[Cv],
    size: (f32, f32),
    units: UnitCtx,
    style: &dyn Fn(&[Cv]) -> bool,
) -> bool {
    let env = Env {
        ctx: &MediaContext {
            width: size.0,
            height: size.1,
            dpr: 1.0,
            dark: false,
        },
        units,
        style: Some(style),
    };
    eval_condition(query, &env) == Some(true)
}

/// The axes a container query asks about: (inline size, block size).
pub fn container_axes(query: &[Cv]) -> (bool, bool) {
    let (mut inline, mut block) = (false, false);
    for c in query {
        match c {
            Cv::Tok(Token::Ident(k)) => {
                let k = k.to_ascii_lowercase();
                let n = k
                    .strip_prefix("min-")
                    .or(k.strip_prefix("max-"))
                    .unwrap_or(&k);
                inline |= matches!(n, "width" | "inline-size" | "aspect-ratio" | "orientation");
                block |= matches!(n, "height" | "block-size" | "aspect-ratio" | "orientation");
            }
            Cv::Block(_, a) => {
                let (i, b) = container_axes(a);
                inline |= i;
                block |= b;
            }
            _ => {}
        }
    }
    (inline, block)
}

/// Does a container query look at the container's style?
pub fn queries_style(query: &[Cv]) -> bool {
    query.iter().any(|c| match c {
        Cv::Func(name, _) => name.eq_ignore_ascii_case("style"),
        Cv::Block(_, a) => queries_style(a),
        Cv::Tok(_) => false,
    })
}

fn eval_query(q: &[Cv], env: &Env) -> bool {
    let items = significant(q);
    if items.is_empty() {
        return false;
    }
    let mut i = 0;
    let mut negate = false;
    // `not screen` negates the query; `not (feature)` is a condition
    let typed = matches!(items.get(1), Some(Cv::Tok(Token::Ident(_))));
    if let Some(k) = items[0].ident() {
        match k.to_ascii_lowercase().as_str() {
            "not" if typed => {
                negate = true;
                i = 1;
            }
            "only" => i = 1,
            _ => {}
        }
    }
    let mut type_ok = true;
    if let Some(Cv::Tok(Token::Ident(t))) = items.get(i) {
        let t = t.to_ascii_lowercase();
        if t != "and" && t != "not" {
            type_ok = matches!(t.as_str(), "all" | "screen");
            i += 1;
            if items
                .get(i)
                .and_then(|c| c.ident())
                .is_some_and(|s| s.eq_ignore_ascii_case("and"))
            {
                i += 1;
            }
        }
    }
    let rest: Vec<Cv> = items[i..].iter().map(|c| (*c).clone()).collect();
    let cond = if rest.is_empty() {
        Some(true)
    } else {
        eval_condition(&rest, env)
    };
    match cond {
        _ if !type_ok => negate,
        Some(c) => c != negate,
        None => false,
    }
}

/// Evaluate an `@supports` condition using a property-acceptance oracle.
pub fn supports(cond: &[Cv], accepts: &dyn Fn(&str, &[Cv]) -> bool) -> bool {
    let items = significant(cond);
    let mut negate = false;
    let mut result: Option<bool> = None;
    let mut op = "and".to_string();
    for it in items {
        match it {
            Cv::Tok(Token::Ident(k)) => match k.to_ascii_lowercase().as_str() {
                "not" => negate = true,
                "and" | "or" => op = k.to_ascii_lowercase(),
                _ => return false,
            },
            Cv::Block('(', inner) => {
                let s = significant(inner);
                let mut v = if s
                    .first()
                    .map(|c| {
                        matches!(c, Cv::Block('(', _))
                            || c.ident()
                                .map(|k| k.eq_ignore_ascii_case("not"))
                                .unwrap_or(false)
                    })
                    .unwrap_or(false)
                {
                    supports(inner, accepts)
                } else if let Some(colon) = inner
                    .iter()
                    .position(|c| matches!(c, Cv::Tok(Token::Colon)))
                {
                    let name = inner[..colon]
                        .iter()
                        .find_map(|c| c.ident())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    accepts(&name, &inner[colon + 1..])
                } else {
                    false
                };
                if negate {
                    v = !v;
                    negate = false;
                }
                result = Some(match result {
                    None => v,
                    Some(r) => {
                        if op == "or" {
                            r || v
                        } else {
                            r && v
                        }
                    }
                });
            }
            Cv::Func(f, args) if f == "selector" => {
                let v = crate::selector::parse_selector_list(args).is_some() != negate;
                negate = false;
                result = Some(
                    result
                        .map(|r| if op == "or" { r || v } else { r && v })
                        .unwrap_or(v),
                );
            }
            _ => return false,
        }
    }
    result.unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values;

    fn m(q: &str, w: f32) -> bool {
        evaluate(
            &parse_component_values(q),
            &MediaContext {
                width: w,
                height: 800.0,
                dpr: 2.0,
                dark: false,
            },
        )
    }

    #[test]
    fn queries() {
        assert!(m("screen", 500.0));
        assert!(!m("print", 500.0));
        assert!(m("(max-width: 600px)", 500.0));
        assert!(!m("(max-width: 600px)", 700.0));
        assert!(m("screen and (min-width: 40em)", 700.0));
        assert!(m("(width >= 600px)", 700.0));
        assert!(m("(400px <= width <= 700px)", 500.0));
        assert!(!m("(400px <= width <= 700px)", 900.0));
        assert!(m("not print", 500.0));
        assert!(m("print, (max-width: 600px)", 500.0));
        assert!(m("(prefers-color-scheme: light)", 500.0));
        assert!(m(
            "(-webkit-min-device-pixel-ratio: 2), (min-resolution: 192dpi)",
            500.0
        ));
        assert!(m("only screen and (orientation: portrait)", 500.0));
        assert!(m("(not (hover: none))", 500.0));
        assert!(m("(min-width: calc(400px + 1em))", 500.0));
        assert!(!m("not (foo: bar)", 500.0), "unknown stays unknown");
        assert!(!m("not all and (foo: bar)", 500.0));
        assert!(m("(foo: bar) or (min-width: 1px)", 500.0));
        assert!(m("not (max-width: 100px)", 500.0));
    }
}
