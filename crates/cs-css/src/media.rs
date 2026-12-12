//! Media queries (Media Queries Level 4 subset) and `@supports`.

use crate::parser::{split_commas, Cv};
use crate::tokenizer::Token;
use crate::values::{significant, unit_to_px, UnitCtx, DEFAULT_X_HEIGHT};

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

fn length(cv: &Cv) -> Option<f32> {
    let u = UnitCtx {
        font_size: 16.0,
        root_font_size: 16.0,
        vw: 0.0,
        vh: 0.0,
        x_height: DEFAULT_X_HEIGHT,
    };
    match cv {
        Cv::Tok(Token::Dimension(v, unit)) => unit_to_px(*v as f32, unit, &u),
        Cv::Tok(Token::Number(v, _)) => Some(*v as f32),
        _ => None,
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
        Cv::Tok(Token::Number(v, _)) => Some(*v as f32),
        _ => None,
    }
}

fn ratio(items: &[&Cv]) -> Option<f32> {
    let nums: Vec<f32> = items
        .iter()
        .filter_map(|c| {
            if let Cv::Tok(Token::Number(v, _)) = c {
                Some(*v as f32)
            } else {
                None
            }
        })
        .collect();
    match nums.as_slice() {
        [a, b] if *b != 0.0 => Some(a / b),
        [a] => Some(*a),
        _ => None,
    }
}

fn feature_value(name: &str, ctx: &MediaContext) -> Option<f32> {
    Some(match name {
        "width" | "device-width" | "inline-size" => ctx.width,
        "height" | "device-height" | "block-size" => ctx.height,
        "resolution" | "device-pixel-ratio" | "-webkit-device-pixel-ratio" => ctx.dpr,
        "aspect-ratio" | "device-aspect-ratio" => ctx.width / ctx.height.max(1.0),
        "color" => 8.0,
        "monochrome" | "grid" => 0.0,
        _ => return None,
    })
}

fn compare(name: &str, value: &[&Cv], ctx: &MediaContext, op: &str) -> bool {
    let Some(actual) = feature_value(name, ctx) else {
        return false;
    };
    let want = if name.contains("resolution") || name.contains("pixel-ratio") {
        value.first().and_then(|c| resolution(c))
    } else if name.contains("aspect-ratio") {
        ratio(value)
    } else {
        value.first().and_then(|c| length(c))
    };
    let Some(w) = want else { return false };
    match op {
        "min" | ">=" => actual >= w,
        "max" | "<=" => actual <= w,
        ">" => actual > w,
        "<" => actual < w,
        _ => (actual - w).abs() < 0.01,
    }
}

/// Evaluate one `( ... )` media feature.
fn eval_feature(inner: &[Cv], ctx: &MediaContext) -> bool {
    let items = significant(inner);
    // nested condition: ((a) or (b)), (not (x))
    if items
        .first()
        .map(|c| matches!(c, Cv::Block('(', _)))
        .unwrap_or(false)
        || items
            .first()
            .and_then(|c| c.ident())
            .map(|s| s.eq_ignore_ascii_case("not"))
            .unwrap_or(false)
    {
        return eval_condition(inner, ctx);
    }
    // range syntax: (width >= 600px), (400px <= width <= 700px)
    let ops: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, c)| matches!(c, Cv::Tok(Token::Delim('<' | '>' | '='))))
        .map(|(i, _)| i)
        .collect();
    if !ops.is_empty() {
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
                ok &= compare(&n.to_ascii_lowercase(), r, ctx, op);
            } else if let Some(n) = r.first().and_then(|c| c.ident()) {
                ok &= compare(&n.to_ascii_lowercase(), l, ctx, &flip(op));
            } else {
                return false;
            }
        }
        return ok;
    }
    let Some(name) = items
        .first()
        .and_then(|c| c.ident())
        .map(|s| s.to_ascii_lowercase())
    else {
        return false;
    };
    let colon = items
        .iter()
        .position(|c| matches!(c, Cv::Tok(Token::Colon)));
    let value: Vec<&Cv> = colon.map(|c| items[c + 1..].to_vec()).unwrap_or_default();
    let vkw = value
        .first()
        .and_then(|c| c.ident())
        .map(|s| s.to_ascii_lowercase());
    match name.as_str() {
        "prefers-color-scheme" => vkw.as_deref() == Some(if ctx.dark { "dark" } else { "light" }),
        "prefers-reduced-motion" => vkw.as_deref() == Some("reduce"),
        "prefers-contrast" => vkw.as_deref() == Some("no-preference"),
        "prefers-reduced-transparency"
        | "prefers-reduced-data"
        | "forced-colors"
        | "inverted-colors" => {
            matches!(vkw.as_deref(), Some("no-preference" | "none"))
        }
        "hover" | "any-hover" => colon.is_none() || vkw.as_deref() == Some("hover"),
        "pointer" | "any-pointer" => colon.is_none() || vkw.as_deref() == Some("fine"),
        "orientation" => {
            vkw.as_deref()
                == Some(if ctx.width >= ctx.height {
                    "landscape"
                } else {
                    "portrait"
                })
        }
        "scripting" => vkw.as_deref() == Some("none"),
        "update" => vkw.as_deref() == Some("fast"),
        "display-mode" => vkw.as_deref() == Some("browser"),
        "color-gamut" => vkw.as_deref() == Some("srgb"),
        "dynamic-range" | "video-dynamic-range" => vkw.as_deref() == Some("standard"),
        _ => {
            if colon.is_none() {
                return feature_value(&name, ctx).map(|v| v != 0.0).unwrap_or(false);
            }
            if let Some(n) = name.strip_prefix("min-") {
                compare(n, &value, ctx, "min")
            } else if let Some(n) = name.strip_prefix("max-") {
                compare(n, &value, ctx, "max")
            } else if let Some(n) = name.strip_prefix("-webkit-min-") {
                compare(n, &value, ctx, "min")
            } else if let Some(n) = name.strip_prefix("-webkit-max-") {
                compare(n, &value, ctx, "max")
            } else {
                compare(&name, &value, ctx, "=")
            }
        }
    }
}

/// `<media-condition>`: features joined with and/or, possibly negated.
fn eval_condition(cvs: &[Cv], ctx: &MediaContext) -> bool {
    let items = significant(cvs);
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
                let mut v = eval_feature(inner, ctx);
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
            _ => return false,
        }
    }
    result.unwrap_or(false)
}

/// Evaluate a media query list (empty = all).
pub fn evaluate(query: &[Cv], ctx: &MediaContext) -> bool {
    if significant(query).is_empty() {
        return true;
    }
    split_commas(query).iter().any(|q| eval_query(q, ctx))
}

fn eval_query(q: &[Cv], ctx: &MediaContext) -> bool {
    let items = significant(q);
    if items.is_empty() {
        return false;
    }
    let mut i = 0;
    let mut negate = false;
    if let Some(k) = items[0].ident() {
        match k.to_ascii_lowercase().as_str() {
            "not" => {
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
                .map(|s| s.eq_ignore_ascii_case("and"))
                .unwrap_or(false)
            {
                i += 1;
            }
        }
    }
    let rest: Vec<Cv> = items[i..].iter().map(|c| (*c).clone()).collect();
    let cond = if rest.is_empty() {
        true
    } else {
        eval_condition(&rest, ctx)
    };
    let r = type_ok && cond;
    if negate {
        !r
    } else {
        r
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
    }
}
