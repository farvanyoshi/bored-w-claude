//! Before shaping: marks in the order that fonts expect, and characters
//! composed or taken apart into what the font has glyphs for. This is
//! HarfBuzz's way, since fonts are tested with it.

use crate::syllable::sort_by_place;
use crate::ttf::Font;
use crate::unicode::{self, is_mark, mark_order};

/// Longer runs of marks stay as they are: sorting them takes too long.
const MAX_MARKS: usize = 32;

/// A character on its way to the font: byte offset, character, glyph.
pub(crate) type Char = (u32, char, u16);

/// `None` when `text` is fine as it is. With `apart`, characters are taken
/// apart even if the font has them (and then composed again): scripts whose
/// vowel signs have several parts need it.
pub(crate) fn normalize(
    font: &Font,
    text: &[Char],
    apart: bool,
    decompose: &dyn Fn(char) -> Option<(char, Option<char>)>,
    compose: &dyn Fn(char, char) -> Option<char>,
) -> Option<Vec<Char>> {
    let plain = |t: &Char| t.1 < '\u{300}' || !is_mark(t.1);
    if !apart && text.iter().all(|t| t.2 != 0 && plain(t)) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() + 8);
    let mut any_marks = false;
    for (i, t) in text.iter().enumerate() {
        // a letter that marks follow is taken apart, to be put together
        // with them
        let simple = (i == 0 || plain(t)) && text.get(i + 1).is_none_or(plain);
        any_marks |= !simple;
        let alone = simple && !apart;
        if alone && t.2 != 0 || !take_apart(font, t.0, t.1, alone, decompose, &mut out) {
            let gid = match t {
                // a hyphen that does not break
                (_, '\u{2011}', 0) => font.glyph_index('\u{2010}'),
                t => t.2,
            };
            out.push((t.0, t.1, gid));
        }
    }
    if !any_marks {
        return Some(out);
    }
    let mut i = 0;
    while i < out.len() {
        // (text that runs the wrong way can put a mark after another letter)
        let sorts = |t: &&Char| t.0 == out[i].0 && mark_order(t.1) != 0;
        let n = out[i..].iter().take_while(sorts).count();
        if (2..=MAX_MARKS).contains(&n) {
            sort_by_place(&mut out[i..i + n], |t| mark_order(t.1));
        }
        i += n.max(1);
    }
    let mut len = 0;
    let mut starter = 0;
    for i in 0..out.len() {
        let t = out[i];
        if len > 0 && is_mark(t.1) && t.0 == out[starter].0 {
            let next = len - 1 == starter || mark_order(out[len - 1].1) < mark_order(t.1);
            if let Some(c) = compose(out[starter].1, t.1).filter(|_| next) {
                let gid = font.glyph_index(c);
                if gid != 0 {
                    (out[starter].1, out[starter].2) = (c, gid);
                    continue;
                }
            }
        }
        out[len] = t;
        if mark_order(t.1) == 0 {
            starter = len;
        }
        len += 1;
    }
    out.truncate(len);
    Some(out)
}

/// Add the parts of `c`, if the font has them: as few as will do with
/// `shortest`.
fn take_apart(
    font: &Font,
    at: u32,
    c: char,
    shortest: bool,
    decompose: &dyn Fn(char) -> Option<(char, Option<char>)>,
    out: &mut Vec<Char>,
) -> bool {
    let Some((a, b)) = decompose(c) else {
        return false;
    };
    let b = b.map(|b| (at, b, font.glyph_index(b)));
    if b.is_some_and(|b| b.2 == 0) {
        return false;
    }
    let gid = font.glyph_index(a);
    if !(shortest && gid != 0) && take_apart(font, at, a, shortest, decompose, out) {
        out.extend(b);
        return true;
    }
    if gid != 0 {
        out.push((at, a, gid));
        out.extend(b);
    }
    gid != 0
}

/// Does the font have what `c` is made of?
pub(crate) fn has_parts(font: &Font, c: char) -> bool {
    c >= '\u{C0}' && take_apart(font, 0, c, true, &unicode::decompose, &mut Vec::new())
}
