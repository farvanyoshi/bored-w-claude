//! What shaping asks about characters.

use crate::ucd;

/// The value of `c` in a table of where runs of characters start, with their
/// value in the low byte (0: not listed).
pub(crate) fn look_up(table: &[u32], c: char) -> u8 {
    let i = table.partition_point(|&r| r >> 8 <= c as u32);
    i.checked_sub(1).map_or(0, |i| table[i] as u8)
}

/// A script, as an index into [`ucd::SCRIPTS`].
pub(crate) type Script = u8;
/// Common and inherited: characters of no script of their own.
pub(crate) const COMMON: Script = 0;
pub(crate) const INHERITED: Script = 1;
pub(crate) const LATIN: Script = 2;

pub(crate) fn script(c: char) -> Script {
    match c {
        'a'..='z' | 'A'..='Z' => LATIN,
        '\0'..='\x7F' => COMMON,
        _ => look_up(ucd::SCRIPT, c),
    }
}

pub(crate) fn is_mark(c: char) -> bool {
    c >= '\u{300}' && look_up(ucd::MARKS, c) != 0
}

pub(crate) fn is_nonspacing(c: char) -> bool {
    c >= '\u{300}' && look_up(ucd::MARKS, c) == 1
}

/// The canonical combining class, changed the way HarfBuzz does so that
/// marks sort into the order that fonts expect.
pub(crate) fn mark_order(c: char) -> u8 {
    match (c, look_up(ucd::CCC, c)) {
        ('\u{1A60}' | '\u{FC6}', _) => 254,
        ('\u{F39}', _) => 127,
        // Hebrew
        (_, n @ 10..=26) => [
            22, 15, 16, 17, 23, 18, 19, 20, 21, 14, 24, 12, 25, 13, 10, 11, 26,
        ][n as usize - 10],
        // Arabic: shadda first
        (_, n @ 27..=32) => n + 1,
        (_, 33) => 27,
        // Telugu length marks (before the halant), Thai sara u
        (_, 84) => 4,
        (_, 91) => 5,
        (_, 103) => 3,
        (_, 130) => 132,
        (_, 132) => 131,
        (_, n) => n,
    }
}

const HANGUL: u32 = 0xAC00;
const L: u32 = 0x1100;
const V: u32 = 0x1161;
const T: u32 = 0x11A7;

/// The one or two characters that `c` is canonically equivalent to.
pub(crate) fn decompose(c: char) -> Option<(char, Option<char>)> {
    let ch = |v| char::from_u32(v).unwrap_or_default();
    if let Some(s) = (c as u32).checked_sub(HANGUL).filter(|&s| s < 11172) {
        return Some(if s % 28 != 0 {
            (ch(HANGUL + s - s % 28), Some(ch(T + s % 28)))
        } else {
            (ch(L + s / 588), Some(ch(V + s % 588 / 28)))
        });
    }
    let i = ucd::DECOMPOSED.binary_search_by_key(&(c as u32), |d| d.0);
    let (_, a, b) = ucd::DECOMPOSED[i.ok()?];
    Some((ch(a), (b != 0).then(|| ch(b))))
}

/// The character that `a` and `b` make together.
pub(crate) fn compose(a: char, b: char) -> Option<char> {
    let (x, y) = (a as u32, b as u32);
    if (L..L + 19).contains(&x) && (V..V + 21).contains(&y) {
        return char::from_u32(HANGUL + ((x - L) * 21 + y - V) * 28);
    }
    if (HANGUL..HANGUL + 11172).contains(&x)
        && (x - HANGUL) % 28 == 0
        && (T + 1..T + 28).contains(&y)
    {
        return char::from_u32(x + y - T);
    }
    let entry = |i: &u16| ucd::DECOMPOSED[*i as usize];
    let i = ucd::COMPOSED.binary_search_by_key(&(x, y), |i| (entry(i).1, entry(i).2));
    char::from_u32(entry(&ucd::COMPOSED[i.ok()?]).0)
}

/// Characters that show nothing when the font does not say how to.
pub(crate) fn is_ignorable(c: char) -> bool {
    c == '\u{AD}'
        || c >= '\u{34F}'
            && matches!(c,
                '\u{34F}' | '\u{61C}' | '\u{17B4}'..='\u{17B5}' | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}'
                | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}' | '\u{FFF0}'..='\u{FFF8}'
                | '\u{1D173}'..='\u{1D17A}' | '\u{E0000}'..='\u{E0FFF}')
}

/// How `c` is shown: 0, not an emoji; 1, an emoji that is text by default;
/// 2, one that is a picture by default.
pub(crate) fn emoji(c: char) -> u8 {
    if matches!(c, '\u{B0}'..='\u{2010}' | '\u{3300}'..='\u{1F000}') {
        return 0;
    }
    look_up(ucd::EMOJI, c)
}

/// One of the pairs of letters that make a flag.
pub(crate) fn is_flag_letter(c: char) -> bool {
    matches!(c, '\u{1F1E6}'..='\u{1F1FF}')
}

const VS15: char = '\u{FE0E}';
const VS16: char = '\u{FE0F}';
const KEYCAP: char = '\u{20E3}';
const ZWJ: char = '\u{200D}';

/// How the character that `text` starts with asks to be shown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Presentation {
    Text,
    /// A picture, unless a font that was asked for by name has it as text.
    Emoji,
    /// A picture.
    Color,
}

pub(crate) fn presentation(text: &str) -> Presentation {
    let mut next = text.chars();
    let c = next.next().unwrap_or_default();
    let after = next.next().unwrap_or_default();
    if c < '\u{A9}' && !matches!(after, VS16 | KEYCAP) {
        return Presentation::Text;
    }
    let by_default = match emoji(c) {
        0 => return Presentation::Text,
        1 => Presentation::Text,
        _ => Presentation::Emoji,
    };
    match after {
        VS15 => Presentation::Text,
        VS16 | KEYCAP | '\u{1F3FB}'..='\u{1F3FF}' | '\u{E0020}'..='\u{E007F}' => {
            Presentation::Color
        }
        ZWJ if next.next().is_some_and(|c| emoji(c) != 0) => Presentation::Color,
        _ if is_flag_letter(c) && is_flag_letter(after) => Presentation::Color,
        _ => by_default,
    }
}

/// Does `c` belong to the character before it? (The second letter of a
/// flag does too, but that takes more than `prev` to know.)
pub(crate) fn continues(prev: Option<char>, c: char) -> bool {
    if c < '\u{300}' {
        return false;
    }
    is_mark(c)
        || matches!(c, '\u{200C}' | ZWJ | '\u{1F3FB}'..='\u{1F3FF}' | '\u{E0020}'..='\u{E007F}')
        || prev == Some(ZWJ) && emoji(c) != 0
}

#[cfg(test)]
mod tests {
    use super::Presentation::*;

    #[test]
    fn emoji_and_text() {
        for (text, want) in [
            ("a", Text),
            ("1", Text),
            ("1\u{FE0F}\u{20E3}", Color),
            ("❤", Text),
            ("❤\u{FE0F}", Color),
            ("😀", Emoji),
            ("😀\u{FE0E}", Text),
            ("👍🏽", Color),
            ("👩\u{200D}💻", Color),
            ("👩\u{200D}a", Emoji),
            ("🇺🇸", Color),
            ("🇺a", Emoji),
        ] {
            assert_eq!(super::presentation(text), want, "{text}");
        }
    }
}
