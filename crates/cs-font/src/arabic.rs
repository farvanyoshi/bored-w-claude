//! Scripts whose letters join, as Arabic and Syriac: which form each letter
//! takes, for fonts with features for them, for fonts with only the old
//! presentation forms, and for terminals.

use std::borrow::Cow;

use crate::ttf::Font;
use crate::unicode::{self, is_mark};
use crate::{bidi, ucd};

/// The features for the forms of letters, by the numbers in [`TABLE`].
pub(crate) const FEATURES: [&[u8; 4]; 7] = [
    b"isol", b"fina", b"fin2", b"fin3", b"medi", b"med2", b"init",
];
pub(crate) const ISOL: u8 = 0;
pub(crate) const FINA: u8 = 1;
const FIN2: u8 = 2;
const FIN3: u8 = 3;
pub(crate) const MEDI: u8 = 4;
const MED2: u8 = 5;
pub(crate) const INIT: u8 = 6;
/// Letters of other scripts have no form.
pub(crate) const NONE: u8 = 7;

/// What happens at a letter: the form the letter before it takes now, its
/// own, and the next state. The rows are states (0 and 1: the letter before
/// does not join on; 2: it does, and stands alone; 3: it does, and is
/// joined; 4 to 6: Syriac's alaph, dalath and rish), the columns kinds of
/// letters: none, joining the next, the previous, both, alaph, dalath.
#[rustfmt::skip]
const TABLE: [[(u8, u8, u8); 6]; 7] = [
    [(NONE, NONE, 0), (NONE, ISOL, 2), (NONE, ISOL, 1), (NONE, ISOL, 2), (NONE, ISOL, 1), (NONE, ISOL, 6)],
    [(NONE, NONE, 0), (NONE, ISOL, 2), (NONE, ISOL, 1), (NONE, ISOL, 2), (NONE, FIN2, 5), (NONE, ISOL, 6)],
    [(NONE, NONE, 0), (NONE, ISOL, 2), (INIT, FINA, 1), (INIT, FINA, 3), (INIT, FINA, 4), (INIT, FINA, 6)],
    [(NONE, NONE, 0), (NONE, ISOL, 2), (MEDI, FINA, 1), (MEDI, FINA, 3), (MEDI, FINA, 4), (MEDI, FINA, 6)],
    [(NONE, NONE, 0), (NONE, ISOL, 2), (MED2, ISOL, 1), (MED2, ISOL, 2), (MED2, FIN2, 5), (MED2, ISOL, 6)],
    [(NONE, NONE, 0), (NONE, ISOL, 2), (ISOL, ISOL, 1), (ISOL, ISOL, 2), (ISOL, FIN2, 5), (ISOL, ISOL, 6)],
    [(NONE, NONE, 0), (NONE, ISOL, 2), (NONE, ISOL, 1), (NONE, ISOL, 2), (NONE, FIN3, 5), (NONE, ISOL, 6)],
];

/// Is `script` one whose letters join?
pub(crate) fn joins(script: &[u8; 4]) -> bool {
    [
        b"arab", b"syrc", b"mong", b"nkoo", b"phag", b"mand", b"mani", b"phlp", b"adlm", b"rohg",
        b"sogd", b"chrs", b"ougr",
    ]
    .contains(&script)
}

/// Does this script run from right to left?
pub(crate) fn is_rtl(script: &[u8; 4]) -> bool {
    [
        b"adlm", b"arab", b"armi", b"avst", b"chrs", b"cprt", b"elym", b"gara", b"hatr", b"hebr",
        b"hung", b"khar", b"lydi", b"mand", b"mani", b"mend", b"merc", b"mero", b"narb", b"nbat",
        b"nkoo", b"orkh", b"ougr", b"palm", b"phli", b"phlp", b"phnx", b"prti", b"rohg", b"samr",
        b"sarb", b"sidt", b"sogd", b"sogo", b"syrc", b"thaa", b"todr", b"yezi",
    ]
    .contains(&script)
}

/// The form of each character: an index in [`FEATURES`], or [`NONE`].
pub(crate) fn forms(text: impl Iterator<Item = char> + Clone) -> Vec<u8> {
    let mut out = Vec::new();
    let (mut state, mut last) = (0, None);
    for (i, c) in text.clone().enumerate() {
        out.push(NONE);
        let column = match unicode::look_up(ucd::JOINING, c) {
            5 => continue, // marks: letters join over them
            0 => 0,
            1 => 2,
            2 => 1,
            3 | 4 => 3,
            6 => 4,
            _ => 5,
        };
        let (before, own, next) = TABLE[state][column];
        if let Some(last) = last.filter(|_| before != NONE) {
            out[last] = before;
        }
        out[i] = own;
        (state, last) = (next as usize, Some(i));
    }
    // Mongolian variation selectors have the form of their letter
    for (i, c) in text.enumerate().skip(1) {
        if matches!(c, '\u{180B}'..='\u{180D}' | '\u{180F}') {
            out[i] = out[i - 1];
        }
    }
    out
}

/// The presentation form of a letter, or of lam with the alef after it.
fn presentation(c: char, alef: Option<char>, form: u8) -> Option<char> {
    let key = [
        u16::try_from(c as u32).ok()?,
        alef.map_or(Some(0), |a| u16::try_from(a as u32).ok())?,
    ];
    let at = ucd::ARABIC_FORMS.binary_search_by_key(&key, |f| f.0).ok()?;
    let k = match form {
        ISOL => 0,
        FINA => 1,
        INIT => 2,
        MEDI => 3,
        _ => return None,
    };
    let c = ucd::ARABIC_FORMS[at].1[k];
    char::from_u32(c as u32).filter(|_| c != 0)
}

/// The form of lam-alef, given lam's.
fn ligature_form(lam: u8) -> u8 {
    if lam == MEDI {
        FINA
    } else {
        ISOL
    }
}

/// Use presentation forms, for a font without features for them.
pub(crate) fn use_presentation_forms(
    font: &Font,
    text: &mut Vec<crate::normalize::Char>,
    forms: &[u8],
) {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let t = text[i];
        let glyph = |c: Option<char>| c.map(|c| (c, font.glyph_index(c))).filter(|g| g.1 != 0);
        let next = text.get(i + 1).map(|n| n.1);
        let pair = next.and_then(|n| glyph(presentation(t.1, Some(n), ligature_form(forms[i]))));
        let one = || glyph(presentation(t.1, None, forms[i]));
        match pair.filter(|_| matches!(forms[i], INIT | MEDI)) {
            Some((c, gid)) => {
                out.push((t.0, c, gid));
                i += 1;
            }
            None => out.push(one().map_or(t, |(c, gid)| (t.0, c, gid))),
        }
        i += 1;
    }
    *text = out;
}

/// Is this an alef that makes one letter with the lam before it?
pub(crate) fn joins_lam(before: Option<char>, c: char) -> bool {
    before == Some('\u{644}') && matches!(c, '\u{622}' | '\u{623}' | '\u{625}' | '\u{627}')
}

/// A line of text of any direction as [`left_to_right`] gives it.
pub fn visual_line(text: &str, rtl: bool) -> Cow<'_, str> {
    if !rtl && !bidi::is_needed(text) {
        return text.into();
    }
    let (_, runs) = bidi::levels(text, Some(rtl));
    let levels: Vec<u8> = runs.iter().map(|r| r.1).collect();
    let mut out = String::with_capacity(text.len());
    for i in bidi::order(&levels) {
        let part = &text[runs[i].0..runs.get(i + 1).map_or(text.len(), |r| r.0)];
        match levels[i] % 2 {
            1 => out.push_str(&left_to_right(part)),
            _ => out.push_str(part),
        }
    }
    out.into()
}

/// A right-to-left text as a terminal without a clue should show it from
/// left to right: characters in that order (marks after their letters),
/// letters in their joined forms, brackets turned round.
pub fn left_to_right(text: &str) -> String {
    let forms = forms(text.chars());
    let mut out: Vec<String> = Vec::new();
    let mut chars = text.chars().zip(forms).peekable();
    while let Some((c, form)) = chars.next() {
        if (is_mark(c) || c == '\u{200D}') && !out.is_empty() {
            out.last_mut().unwrap().push(c);
            continue;
        }
        let pair = (chars.peek().filter(|_| matches!(form, INIT | MEDI)))
            .and_then(|n| presentation(c, Some(n.0), ligature_form(form)));
        if pair.is_some() {
            chars.next();
        }
        let c = pair
            .or_else(|| presentation(c, None, form))
            .unwrap_or_else(|| bidi::mirror(c));
        out.push(c.into());
    }
    out.reverse();
    out.concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_take_the_form_their_place_asks_for() {
        let names = |s: &str| -> Vec<&str> {
            let name = |f: u8| {
                FEATURES
                    .get(f as usize)
                    .map_or("-", |t| std::str::from_utf8(*t).unwrap())
            };
            forms(s.chars()).into_iter().map(name).collect()
        };
        assert_eq!(names("سلام"), ["init", "medi", "fina", "isol"]);
        assert_eq!(names("بَب ب"), ["init", "-", "fina", "-", "isol"]);
        // joiners make and break joins
        assert_eq!(names("ب\u{200D} ب\u{200C}ب").len(), 6);
        assert_eq!(names("ب\u{200D}")[0], "init");
        assert_eq!(names("ب\u{200C}ب"), ["isol", "-", "isol"]);
    }

    #[test]
    fn terminals_get_text_from_left_to_right() {
        assert_eq!(left_to_right("שלום (א)"), "(א) םולש");
        assert_eq!(left_to_right("سلام"), "\u{FEE1}\u{FEFC}\u{FEB3}");
        assert_eq!(left_to_right("בָּא"), "אבָּ");
        assert_eq!(visual_line("a שלום 12 (b)", false), "a 12 םולש (b)");
        assert_eq!(visual_line("שלום a!", true), "!a םולש");
    }
}
