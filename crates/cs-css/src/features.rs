//! The font properties that turn OpenType features on and off (CSS Fonts 4
//! §6): `font-feature-settings`, `font-kerning`, `font-variant-ligatures`,
//! `font-variant-numeric` and what `font-variant` sets of them.

use crate::parser::Cv;
use crate::tokenizer::Token;

/// Features and their values; a later one wins.
pub type Features = Vec<([u8; 4], u16)>;

/// More settings than this are not kept.
const MAX_SETTINGS: usize = 64;

/// All of them are inherited.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FontFeatures {
    pub settings: Features,
    pub kerning: Features,
    pub ligatures: Features,
    pub numeric: Features,
}

impl FontFeatures {
    /// Take one property's value from `src`; false: none of ours.
    pub(crate) fn copy(&mut self, property: &str, src: &FontFeatures) -> bool {
        match property {
            "font-feature-settings" | "-webkit-font-feature-settings" => {
                self.settings = src.settings.clone()
            }
            "font-kerning" => self.kerning = src.kerning.clone(),
            "font-variant-ligatures" => self.ligatures = src.ligatures.clone(),
            "font-variant-numeric" => self.numeric = src.numeric.clone(),
            "font-variant" => {
                self.ligatures = src.ligatures.clone();
                self.numeric = src.numeric.clone();
            }
            _ => return false,
        }
        true
    }

    /// Parse a declaration; false: it is invalid.
    pub(crate) fn apply(&mut self, property: &str, value: &[Cv]) -> bool {
        if property.ends_with("font-feature-settings") {
            let Some(s) = settings(value) else {
                return false;
            };
            self.settings = s;
            return true;
        }
        let mut words = Vec::new();
        for v in value {
            match v {
                Cv::Tok(Token::Whitespace) => {}
                v => match v.ident() {
                    Some(i) => words.push(i.to_ascii_lowercase()),
                    None => return false,
                },
            }
        }
        if property == "font-kerning" {
            self.kerning = match words[..] {
                [ref w] if w == "none" => vec![(*b"kern", 0)],
                [ref w] if w == "auto" || w == "normal" => Vec::new(),
                _ => return false,
            };
            return true;
        }
        let shorthand = property == "font-variant";
        let (mut ligatures, mut numeric) = (Vec::new(), Vec::new());
        for w in &words {
            let known = match &**w {
                "normal" | "none" if words.len() > 1 => return false,
                "normal" => return self.set(property, Vec::new(), Vec::new()),
                "none" if property != "font-variant-numeric" => {
                    ligatures = [b"liga", b"clig", b"dlig", b"hlig", b"calt"]
                        .map(|t| (*t, 0))
                        .to_vec();
                    continue;
                }
                w => w,
            };
            let ligature = match known {
                "common-ligatures" => &[(*b"liga", 1), (*b"clig", 1)][..],
                "no-common-ligatures" => &[(*b"liga", 0), (*b"clig", 0)],
                "discretionary-ligatures" => &[(*b"dlig", 1)],
                "no-discretionary-ligatures" => &[(*b"dlig", 0)],
                "historical-ligatures" => &[(*b"hlig", 1)],
                "no-historical-ligatures" => &[(*b"hlig", 0)],
                "contextual" => &[(*b"calt", 1)],
                "no-contextual" => &[(*b"calt", 0)],
                _ => &[],
            };
            let number = match known {
                "lining-nums" => Some(*b"lnum"),
                "oldstyle-nums" => Some(*b"onum"),
                "proportional-nums" => Some(*b"pnum"),
                "tabular-nums" => Some(*b"tnum"),
                "diagonal-fractions" => Some(*b"frac"),
                "stacked-fractions" => Some(*b"afrc"),
                "ordinal" => Some(*b"ordn"),
                "slashed-zero" => Some(*b"zero"),
                _ => None,
            };
            match number {
                Some(n) if property != "font-variant-ligatures" => numeric.push((n, 1)),
                None if !ligature.is_empty() && property != "font-variant-numeric" => {
                    ligatures.extend(ligature)
                }
                // the shorthand's other values belong to other properties
                _ if shorthand => {}
                _ => return false,
            }
        }
        !words.is_empty() && self.set(property, ligatures, numeric)
    }

    fn set(&mut self, property: &str, ligatures: Features, numeric: Features) -> bool {
        if property != "font-variant-numeric" {
            self.ligatures = ligatures;
        }
        if property != "font-variant-ligatures" {
            self.numeric = numeric;
        }
        true
    }

    /// Everything to ask of the font; `spaced`: with letter spacing, which
    /// takes ligatures apart.
    pub fn all(&self, spaced: bool) -> Features {
        let apart: &[_] = if spaced {
            &[(*b"liga", 0), (*b"clig", 0)]
        } else {
            &[]
        };
        [
            apart,
            &self.kerning,
            &self.ligatures,
            &self.numeric,
            &self.settings,
        ]
        .concat()
    }
}

/// `normal`, or a list of quoted tags, each with `on`, `off` or a number.
fn settings(value: &[Cv]) -> Option<Features> {
    let mut out = Vec::new();
    for part in value.split(|v| matches!(v, Cv::Tok(Token::Comma))) {
        let words: Vec<&Cv> = part
            .iter()
            .filter(|v| !matches!(v, Cv::Tok(Token::Whitespace)))
            .collect();
        let (tag, n) = match words[..] {
            [v] if v.ident().is_some_and(|i| i.eq_ignore_ascii_case("normal")) => {
                return (out.is_empty()
                    && !value.iter().any(|v| matches!(v, Cv::Tok(Token::Comma))))
                .then_some(out);
            }
            [Cv::Tok(Token::Str(tag))] => (tag, 1),
            [Cv::Tok(Token::Str(tag)), Cv::Tok(Token::Number(n, _))] if *n >= 0.0 => {
                (tag, *n as u16)
            }
            [Cv::Tok(Token::Str(tag)), v] => match v.ident()?.to_ascii_lowercase().as_str() {
                "on" => (tag, 1),
                "off" => (tag, 0),
                _ => return None,
            },
            _ => return None,
        };
        let tag: [u8; 4] = tag.as_bytes().try_into().ok()?;
        if !tag.iter().all(|b| (0x20..0x7F).contains(b)) {
            return None;
        }
        if out.len() < MAX_SETTINGS {
            out.push((tag, n));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values;

    fn set(property: &str, value: &str) -> Option<FontFeatures> {
        let mut f = FontFeatures::default();
        f.apply(property, &parse_component_values(value))
            .then_some(f)
    }

    #[test]
    fn feature_settings() {
        let of = |v| set("font-feature-settings", v).map(|f| f.settings);
        assert_eq!(of("normal"), Some(vec![]));
        assert_eq!(of("'liga'"), Some(vec![(*b"liga", 1)]));
        let two = vec![(*b"liga", 0), (*b"salt", 3)];
        assert_eq!(of("\"liga\" off, \"salt\" 3"), Some(two));
        for bad in ["liga", "'lig'", "'liga' maybe", "'liga',", "", "'liga' -1"] {
            assert_eq!(of(bad), None, "{bad}");
        }
    }

    #[test]
    fn variants_and_spacing() {
        let f = set("font-variant-ligatures", "no-common-ligatures").unwrap();
        assert_eq!(f.all(false), [(*b"liga", 0), (*b"clig", 0)]);
        let f = set("font-variant", "tabular-nums small-caps").unwrap();
        assert_eq!(f.all(false), [(*b"tnum", 1)]);
        assert_eq!(f.all(true).len(), 3);
        assert_eq!(
            set("font-kerning", "none").unwrap().all(false),
            [(*b"kern", 0)]
        );
        assert!(set("font-variant-numeric", "contextual").is_none());
        assert!(set("font-kerning", "maybe").is_none());
    }
}
