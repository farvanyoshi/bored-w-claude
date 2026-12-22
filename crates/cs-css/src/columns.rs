//! CSS Multi-column Layout 1 values and the column part of CSS
//! Fragmentation (`break-before`, `break-after`, `break-inside`).

use crate::parser::Cv;
use crate::style::{border_style, border_width, BorderStyle};
use crate::tokenizer::Token;
use crate::values::{parse_color, parse_lp_nonneg, CColor, UnitCtx};

/// Most columns a page can ask for.
pub const MAX_COLUMNS: u32 = 1_000;

/// The multi-column properties. One shared record
/// (`ComputedStyle::columns`), because most elements set none of them.
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnStyle {
    /// `column-count` (`None` is `auto`).
    pub count: Option<u32>,
    /// `column-width` in px (`None` is `auto`).
    pub width: Option<f32>,
    /// `column-fill: auto` (fill in order instead of balancing).
    pub fill_auto: bool,
    /// `column-span: all`.
    pub span_all: bool,
    pub rule_width: f32,
    pub rule_style: BorderStyle,
    pub rule_color: CColor,
    /// `break-before` / `break-after` force a column break.
    pub break_before: bool,
    pub break_after: bool,
    /// `break-inside: avoid` (or `avoid-column`).
    pub avoid_inside: bool,
}

pub static COLUMNS_INITIAL: ColumnStyle = ColumnStyle {
    count: None,
    width: None,
    fill_auto: false,
    span_all: false,
    rule_width: 3.0,
    rule_style: BorderStyle::None,
    rule_color: CColor::Current,
    break_before: false,
    break_after: false,
    avoid_inside: false,
};

impl ColumnStyle {
    /// Does the element establish a multi-column container?
    pub fn is_container(&self) -> bool {
        self.count.is_some() || self.width.is_some()
    }

    /// The number of columns and their width in a container `avail` px wide
    /// (Multi-column 1, section 3.4).
    pub fn used(&self, avail: f32, gap: f32) -> (u32, f32) {
        let fit = |w: f32| (((avail + gap) / (w + gap).max(1.0)).floor() as u32).max(1);
        let n = match (self.count, self.width) {
            (Some(c), Some(w)) => c.min(fit(w)),
            (Some(c), None) => c,
            (None, Some(w)) => fit(w),
            (None, None) => 1,
        }
        .min(MAX_COLUMNS);
        (n, ((avail - gap * (n - 1) as f32) / n as f32).max(0.0))
    }

    /// The width of the rule: 0 when its style draws nothing.
    pub fn rule_px(&self) -> f32 {
        if self.rule_style.visible() {
            self.rule_width
        } else {
            0.0
        }
    }
}

fn is(cv: &Cv, k: &str) -> bool {
    cv.ident().is_some_and(|s| s.eq_ignore_ascii_case(k))
}

fn count(cv: &Cv) -> Option<u32> {
    match cv {
        Cv::Tok(Token::Number(v, true)) if *v >= 1.0 => Some((*v as u32).min(MAX_COLUMNS)),
        _ => None,
    }
}

fn width(cv: &Cv, u: &UnitCtx) -> Option<f32> {
    // a length: neither a bare 0 nor a percentage
    match cv {
        Cv::Tok(Token::Number(..)) => None,
        _ => parse_lp_nonneg(cv, u)?.fixed(),
    }
}

fn is_break(k: &str) -> Option<bool> {
    match k {
        "column" | "always" | "all" => Some(true),
        "auto" | "avoid" | "avoid-column" | "avoid-page" | "avoid-region" | "page" | "left"
        | "right" | "recto" | "verso" | "region" => Some(false),
        _ => None,
    }
}

/// Is `name` one of this module's properties?
pub fn handles(name: &str) -> bool {
    matches!(
        name,
        "columns"
            | "column-count"
            | "column-width"
            | "column-fill"
            | "column-span"
            | "column-rule"
            | "column-rule-width"
            | "column-rule-style"
            | "column-rule-color"
            | "break-before"
            | "break-after"
            | "break-inside"
    )
}

/// Apply one declaration; `None` if the value is invalid.
pub fn apply(c: &mut ColumnStyle, name: &str, items: &[&Cv], u: &UnitCtx) -> Option<()> {
    let first = *items.first()?;
    if items.len() > 1 && !matches!(name, "columns" | "column-rule") {
        return None;
    }
    let k = first.ident().map(|s| s.to_ascii_lowercase());
    let k = k.as_deref().unwrap_or("");
    match name {
        "column-count" => {
            c.count = match k {
                "auto" => None,
                _ => Some(count(first)?),
            }
        }
        "column-width" => {
            c.width = match k {
                "auto" => None,
                _ => Some(width(first, u)?),
            }
        }
        "columns" => {
            let (mut n, mut w) = (None, None);
            for it in items {
                if let Some(v) = count(it) {
                    if n.replace(v).is_some() {
                        return None;
                    }
                } else if !is(it, "auto") && w.replace(width(it, u)?).is_some() {
                    return None;
                }
            }
            if items.len() > 2 {
                return None;
            }
            (c.count, c.width) = (n, w);
        }
        "column-fill" => {
            c.fill_auto = match k {
                "auto" => true,
                "balance" | "balance-all" => false,
                _ => return None,
            }
        }
        "column-span" => {
            c.span_all = match k {
                "all" => true,
                "none" => false,
                _ => return None,
            }
        }
        "column-rule-width" => c.rule_width = border_width(first, u)?,
        "column-rule-style" => c.rule_style = border_style(k)?,
        "column-rule-color" => c.rule_color = parse_color(first)?,
        "column-rule" => {
            let (mut w, mut s, mut col) = (None, None, None);
            for it in items {
                let dup = if let Some(v) = it
                    .ident()
                    .and_then(|s| border_style(&s.to_ascii_lowercase()))
                {
                    s.replace(v).is_some()
                } else if let Some(v) = border_width(it, u) {
                    w.replace(v).is_some()
                } else {
                    col.replace(parse_color(it)?).is_some()
                };
                if dup {
                    return None;
                }
            }
            c.rule_width = w.unwrap_or(3.0);
            c.rule_style = s.unwrap_or(BorderStyle::None);
            c.rule_color = col.unwrap_or(CColor::Current);
        }
        "break-before" => c.break_before = is_break(k)?,
        "break-after" => c.break_after = is_break(k)?,
        "break-inside" => {
            c.avoid_inside = match k {
                "avoid" | "avoid-column" => true,
                "auto" | "avoid-page" | "avoid-region" => false,
                _ => return None,
            }
        }
        _ => return None,
    }
    Some(())
}

/// Copy one property (or every longhand of a shorthand).
pub fn copy(d: &mut ColumnStyle, name: &str, s: &ColumnStyle) {
    match name {
        "column-count" => d.count = s.count,
        "column-width" => d.width = s.width,
        "columns" => (d.count, d.width) = (s.count, s.width),
        "column-fill" => d.fill_auto = s.fill_auto,
        "column-span" => d.span_all = s.span_all,
        "column-rule-width" => d.rule_width = s.rule_width,
        "column-rule-style" => d.rule_style = s.rule_style,
        "column-rule-color" => d.rule_color = s.rule_color,
        "column-rule" => {
            d.rule_width = s.rule_width;
            d.rule_style = s.rule_style;
            d.rule_color = s.rule_color;
        }
        "break-before" => d.break_before = s.break_before,
        "break-after" => d.break_after = s.break_after,
        "break-inside" => d.avoid_inside = s.avoid_inside,
        _ => {}
    }
}
