//! Quirks mode: how pages without a (modern) doctype are styled, after the
//! Quirks Mode Standard and Chromium's quirks.css.

use crate::parser::{Cv, Declaration};
use crate::tokenizer::Token;

/// Added to the user-agent stylesheet. Tables do not inherit the font or
/// the alignment (but the font family is inherited).
pub const UA_CSS: &str = r#"
table { font-size: medium; font-weight: normal; font-style: normal; font-variant: normal;
    line-height: normal; white-space: normal; text-align: start; }
img[align=left i] { margin-right: 3px; }
img[align=right i] { margin-left: 3px; }
input:not([type=image i]), textarea { box-sizing: border-box; }
form { margin-bottom: 1em; }
"#;

/// Properties whose lengths may lack a unit (Quirks §3.2).
const LENGTHS: &[&str] = &[
    "background-position",
    "border-spacing",
    "border-top-width",
    "border-right-width",
    "border-bottom-width",
    "border-left-width",
    "border-width",
    "bottom",
    "clip",
    "font-size",
    "height",
    "left",
    "letter-spacing",
    "margin",
    "margin-right",
    "margin-left",
    "margin-top",
    "margin-bottom",
    "max-height",
    "max-width",
    "min-height",
    "min-width",
    "padding",
    "padding-top",
    "padding-bottom",
    "padding-left",
    "padding-right",
    "right",
    "text-indent",
    "top",
    "vertical-align",
    "width",
    "word-spacing",
];

/// Properties whose colours may lack the `#` (Quirks §3.1).
const COLORS: &[&str] = &[
    "background-color",
    "border-color",
    "border-top-color",
    "border-right-color",
    "border-bottom-color",
    "border-left-color",
    "color",
];

/// Give the declarations' unitless lengths a unit and their colours a `#`.
pub fn fix(decls: &mut [Declaration]) {
    for d in decls {
        let name = d.name.as_str();
        if LENGTHS.contains(&name) {
            for v in &mut d.value {
                if let Cv::Tok(Token::Number(n, _)) = v {
                    *v = Cv::Tok(Token::Dimension(*n, "px".into()));
                }
            }
        } else if COLORS.contains(&name) {
            for v in &mut d.value {
                if let Some(hex) = hashless(v) {
                    *v = Cv::Tok(Token::Hash(hex, false));
                }
            }
        }
    }
}

/// The colour `v` stands for without its `#`: a name, or a number the
/// leading zeros of which are lost.
fn hashless(v: &Cv) -> Option<String> {
    let digits = match v {
        Cv::Tok(Token::Ident(s)) => s.clone(),
        Cv::Tok(Token::Number(n, true)) if *n >= 0.0 => format!("{n:06}"),
        Cv::Tok(Token::Dimension(n, unit)) if *n >= 0.0 && n.fract() == 0.0 => {
            let zeros = 6usize.saturating_sub(unit.len());
            format!("{n:0zeros$}{unit}")
        }
        _ => return None,
    };
    let hex = digits.bytes().all(|b| b.is_ascii_hexdigit());
    (matches!(digits.len(), 3 | 6) && hex).then_some(digits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_inline_style;

    #[test]
    fn colors_and_lengths_are_fixed() {
        let fixed = |css: &str| {
            let mut d = parse_inline_style(css);
            fix(&mut d);
            d.remove(0).value
        };
        for (css, want) in [
            ("color: ff6600", Some("ff6600")),
            ("color: 000080", Some("000080")),
            ("color: 0a", Some("00000a")),
            ("color: 12ab34", Some("12ab34")),
            ("background-color: abc", Some("abc")),
            ("color: red", None),
            ("color: 1.5", None),
            ("background: ff6600", None),
        ] {
            let got = fixed(css).into_iter().find_map(|v| match v {
                Cv::Tok(Token::Hash(h, _)) => Some(h),
                _ => None,
            });
            assert_eq!(got.as_deref(), want, "{css}");
        }
        let px = Cv::Tok(Token::Dimension(10.0, "px".into()));
        assert!(fixed("width: 10").contains(&px));
        assert!(fixed("margin: 0 10").contains(&px));
        assert!(!fixed("line-height: 10").contains(&px));
        assert!(!fixed("flex: 10").contains(&px));
    }
}
