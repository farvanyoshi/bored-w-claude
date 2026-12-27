//! What the scripts have in common that are shaped by syllable. A grammar
//! says what syllables look like, as regular expressions over letters that
//! stand for kinds of characters ([`ucd::INDIC`]).

use crate::indic::Indic;
use crate::normalize::Char;
use crate::otl::{self, Glyph, Layout, Step, Tag};
use crate::shape::Request;
use crate::southeast::{Khmer, Myanmar};
use crate::ttf::Font;
use crate::ucd;
use crate::unicode::{self, look_up};
use crate::universal::Universal;
use cs_mem::LeanSort;

/// How the syllables of a script are shaped.
pub(crate) trait Shaper: Send + Sync {
    /// The features to apply, from [`FIRST_STAGE`] on.
    fn requests(&self) -> Vec<Request>;
    /// What there is to do before the substitutions of `stage`.
    fn before(&self, stage: usize, buf: &mut Vec<Glyph>, ask: &mut Ask);
    fn decompose(&self, c: char) -> Option<(char, Option<char>)> {
        unicode::decompose(c)
    }
    fn compose(&self, a: char, b: char) -> Option<char> {
        // not the vowel signs that were just taken apart
        let mark = unicode::is_mark(a);
        unicode::compose(a, b).filter(|_| !mark)
    }
    /// Characters to add before all else.
    fn prepare(&self, _: &Font, _: &[Char]) -> Option<Vec<Char>> {
        None
    }
    /// Does the font say itself how wide marks are?
    fn wide_marks(&self) -> bool {
        true
    }
    /// Does `liga` apply too?
    fn has_liga(&self) -> bool {
        false
    }
}

/// The stage that `locl` and `ccmp` are in.
pub(crate) const FIRST_STAGE: usize = 2;

/// The shaper for a script and the script tag that a font has for it.
/// `has` tells whether the font has a feature.
pub(crate) fn shaper(
    script: &Tag,
    chosen: Option<Tag>,
    has: impl Fn(&Tag) -> bool,
) -> Option<Box<dyn Shaper>> {
    // a font that does not know the script gets no special treatment
    let unknown = chosen.is_some_and(|t| [*b"DFLT", *b"dflt", *b"latn"].contains(&t));
    match script {
        b"khmr" => Some(Box::new(Khmer::new(has))),
        _ if unknown => None,
        b"mymr" => (chosen != Some(*b"mymr")).then(|| Box::new(Myanmar) as _),
        _ => match Universal::new(script) {
            Some(universal) => Some(Box::new(universal)),
            None => Some(Box::new(Indic::new(script, chosen, has)?)),
        },
    }
}

/// What a font would do, and the work left to find out.
pub(crate) struct Ask<'a> {
    pub font: &'a Font,
    pub layout: Option<&'a Layout>,
    pub stages: &'a [Vec<Step>],
    pub ops: &'a mut usize,
}

impl Ask<'_> {
    /// Would the lookups of `stage` change these glyphs?
    pub fn changes(&mut self, stage: usize, gids: &[u16], in_context: bool) -> bool {
        let (Some(layout), Some(steps)) = (self.layout, self.stages.get(stage)) else {
            return false;
        };
        let d = self.font.bytes();
        let mut would = |s: &Step| layout.would_change(d, s.lookup, gids, in_context, self.ops);
        steps.iter().any(&mut would)
    }
}

/// Set what each character is, and find the syllables.
pub(crate) fn find(grammar: &Grammar, buf: &mut [Glyph]) {
    for g in buf.iter_mut() {
        g.cat = look_up(ucd::INDIC, g.ch).max(OTHER);
    }
    find_among(grammar, buf, &(0..buf.len()).collect::<Vec<_>>());
}

/// The same with the kinds set, and for only some of the glyphs: the others
/// are in the syllable of the one before them.
pub(crate) fn find_among(grammar: &Grammar, buf: &mut [Glyph], seen: &[usize]) {
    let (mut at, mut serial) = (0, 1);
    while at < seen.len() {
        let kinds = seen[at..].iter().map(|&i| buf[i].cat);
        let (len, rule) = grammar.longest(kinds).unwrap_or((1, 15));
        let end = seen.get(at + len).copied().unwrap_or(buf.len());
        for g in &mut buf[seen[at]..end] {
            g.syllable = serial << 4 | rule as u8;
        }
        serial = if serial == 15 { 1 } else { serial + 1 };
        at += len;
    }
}

/// Which rule the syllable of `g` fits.
pub(crate) fn rule(g: &Glyph) -> usize {
    (g.syllable & 15) as usize
}

/// The start and end of each syllable.
pub(crate) fn bounds(buf: &[Glyph]) -> Vec<(usize, usize)> {
    let mut at = 0;
    let ends = buf.chunk_by(|a, b| a.syllable == b.syllable).map(|s| {
        at += s.len();
        (at - s.len(), at)
    });
    ends.collect()
}

/// Make glyphs that changed places one unit of text.
pub(crate) fn merge_clusters(buf: &mut [Glyph], start: usize, end: usize) {
    let end = end.min(buf.len());
    if start + 1 >= end {
        return;
    }
    let cluster = buf[start..end].iter().map(|g| g.cluster).min().unwrap_or(0);
    let (first, last) = (buf[start].cluster, buf[end - 1].cluster);
    let before = buf[..start].iter().rev();
    let before = before.take_while(|g| g.cluster == first).count();
    let after = buf[end..].iter().take_while(|g| g.cluster == last).count();
    for g in &mut buf[start - before..end + after] {
        g.cluster = cluster;
    }
}

/// Several signs on the left, in the order of the text: the last one is
/// leftmost, each with what belongs to it.
pub(crate) fn flip_left_signs(signs: &mut [Glyph], is_sign: impl Fn(&Glyph) -> bool) {
    signs.reverse();
    let mut from = 0;
    for i in 0..signs.len() {
        if is_sign(&signs[i]) {
            signs[from..=i].reverse();
            from = i + 1;
        }
    }
}

pub(crate) const CIRCLE: char = '\u{25CC}';

/// Put a dotted circle after each character `i` for which `bad(i)`: with the
/// next one it would look like something else.
pub(crate) fn part(font: &Font, text: &[Char], bad: impl Fn(usize) -> bool) -> Option<Vec<Char>> {
    if !(0..text.len()).any(&bad) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() + 4);
    for (i, t) in text.iter().enumerate() {
        out.push(*t);
        if bad(i) {
            out.push((text[i + 1].0, CIRCLE, font.glyph_index(CIRCLE)));
        }
    }
    Some(out)
}

/// Give syllables without a base (those that fit rule `broken`) a dotted
/// circle of kind `kind`, after a glyph of kind `after`.
pub(crate) fn complete(buf: &mut Vec<Glyph>, font: &Font, broken: usize, after: u8, kind: u8) {
    let gid = font.glyph_index(CIRCLE);
    if gid == 0 || !buf.iter().any(|g| rule(g) == broken) {
        return;
    }
    let mut out = Vec::with_capacity(buf.len() + 8);
    for syllable in buf.chunk_by(|a, b| a.syllable == b.syllable) {
        let mut rest = syllable;
        if rule(&syllable[0]) == broken {
            let n = syllable.iter().take_while(|g| g.cat == after).count();
            out.extend_from_slice(&syllable[..n]);
            rest = &syllable[n..];
            out.push(Glyph {
                gid,
                ch: CIRCLE,
                cat: kind,
                pos: u8::MAX,
                props: otl::BASE,
                mark_class: 0,
                kind: 0,
                ..*rest.first().unwrap_or(&syllable[0])
            });
        }
        out.extend_from_slice(rest);
    }
    *buf = out;
}

/// Sort by a small key, keeping the order of equals. (This way there is one
/// copy of the sorting code.)
pub(crate) fn sort_by_place<T: Copy>(items: &mut [T], key: impl Fn(&T) -> u8) -> Vec<usize> {
    let mut order: Vec<usize> = (items.iter().enumerate())
        .map(|(i, t)| (key(t) as usize) << 24 | i)
        .collect();
    order.lean_sort();
    let old = items.to_vec();
    for (to, from) in items.iter_mut().zip(&mut order) {
        *from &= 0xFF_FFFF;
        *to = old[*from];
    }
    order
}

/// Stands for any kind the grammar does not know.
const OTHER: u8 = b'.';

/// A grammar, ready to run: a table of states.
pub(crate) struct Grammar {
    /// The column of each kind.
    columns: [u8; 128],
    width: usize,
    /// Where each state leads (0: nowhere).
    next: Vec<u16>,
    /// Which rule each state completes, plus one.
    accepts: Vec<u8>,
}

/// A part of an expression: can it be empty, and where it starts and ends.
#[derive(Default)]
struct Part {
    empty: bool,
    first: Vec<usize>,
    last: Vec<usize>,
}

/// Turns expressions into places, one for each letter in them, and which
/// places may follow which.
struct Parser<'a> {
    text: &'a [u8],
    letters: Vec<u8>,
    follow: Vec<Vec<usize>>,
}

impl Parser<'_> {
    fn eat(&mut self, c: u8) -> bool {
        let found = self.text.first() == Some(&c);
        if found {
            self.text = &self.text[1..];
        }
        found
    }

    fn either(&mut self) -> Part {
        let mut p = self.sequence();
        while self.eat(b'|') {
            let q = self.sequence();
            p.empty |= q.empty;
            p.first.extend(q.first);
            p.last.extend(q.last);
        }
        p
    }

    fn link(&mut self, from: &[usize], to: &[usize]) {
        for &f in from {
            self.follow[f].extend(to);
        }
    }

    fn sequence(&mut self) -> Part {
        let mut p = Part {
            empty: true,
            ..Part::default()
        };
        while !matches!(self.text.first(), None | Some(b'|' | b')')) {
            let q = self.one();
            self.link(&p.last, &q.first);
            if p.empty {
                p.first.extend(&q.first);
            }
            if !q.empty {
                p.last.clear();
            }
            p.last.extend(q.last);
            p.empty &= q.empty;
        }
        p
    }

    fn one(&mut self) -> Part {
        let c = self.text[0];
        self.text = &self.text[1..];
        let mut p = if c == b'(' {
            let p = self.either();
            assert!(self.eat(b')'));
            p
        } else {
            let at = vec![self.letters.len()];
            self.letters.push(c);
            self.follow.push(Vec::new());
            Part {
                empty: false,
                first: at.clone(),
                last: at,
            }
        };
        if self.eat(b'*') {
            self.link(&p.last, &p.first);
            p.empty = true;
        } else if self.eat(b'?') {
            p.empty = true;
        }
        p
    }
}

impl Grammar {
    /// Each rule describes a kind of syllable; the first of those that fit
    /// the longest stretch wins. `.` is any character.
    pub fn new(rules: &[String]) -> Grammar {
        // the first place is before the text
        let mut p = Parser {
            text: &[],
            letters: vec![0],
            follow: vec![Vec::new()],
        };
        let mut ends = Vec::new();
        for (i, rule) in rules.iter().enumerate() {
            p.text = rule.as_bytes();
            let part = p.either();
            assert!(p.text.is_empty(), "{rule}");
            p.follow[0].extend(part.first);
            ends.extend(part.last.into_iter().map(|at| (at, i as u8 + 1)));
        }
        p.letters[0] = OTHER;
        let mut kinds = p.letters.clone();
        kinds.sort_unstable();
        kinds.dedup();
        let mut columns = [0; 128];
        columns.fill(kinds.iter().position(|&k| k == OTHER).unwrap_or(0) as u8);
        for (i, &k) in kinds.iter().enumerate() {
            columns[k as usize] = i as u8;
        }
        // a state is a set of places, those that the text read so far may
        // end at: none in the first state
        let mut states = vec![vec![], vec![0]];
        let (mut next, mut accepts) = (Vec::new(), Vec::new());
        let mut i = 0;
        while let Some(state) = states.get(i).cloned() {
            let done = |e: &&(usize, u8)| state.contains(&e.0);
            accepts.push(ends.iter().find(done).map_or(0, |e| e.1));
            let may_follow = |to: &usize| state.iter().any(|&at| p.follow[at].contains(to));
            let open: Vec<usize> = (0..p.letters.len()).filter(may_follow).collect();
            for &k in &kinds {
                let fits = |at: &usize| [k, OTHER].contains(&p.letters[*at]);
                let read: Vec<usize> = open.iter().copied().filter(fits).collect();
                let known = states.iter().position(|s| *s == read);
                next.push(known.unwrap_or(states.len()) as u16);
                if known.is_none() {
                    states.push(read);
                }
            }
            i += 1;
        }
        Grammar {
            columns,
            width: kinds.len(),
            next,
            accepts,
        }
    }

    /// The longest syllable that `kinds` starts with, and which rule it fits.
    pub fn longest(&self, kinds: impl Iterator<Item = u8>) -> Option<(usize, usize)> {
        let (mut state, mut found) = (1, None);
        for (i, k) in kinds.enumerate() {
            let column = self.columns[(k & 0x7F) as usize] as usize;
            state = self.next[state * self.width + column] as usize;
            if state == 0 {
                break;
            }
            if let Some(rule) = self.accepts[state].checked_sub(1) {
                found = Some((i + 1, rule as usize));
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_syllables() {
        let g = Grammar::new(&[
            "C(HC)*M?".into(),
            "(CH)?V".into(),
            "a|b*c".into(),
            ".".into(),
        ]);
        for (text, want) in [
            ("CHCHCMC", (6, 0)),
            ("CHV", (3, 1)),
            ("CHx", (1, 0)),
            ("bbbca", (4, 2)),
            ("bbba", (1, 3)),
            ("a", (1, 2)),
            ("?", (1, 3)),
        ] {
            assert_eq!(g.longest(text.bytes()), Some(want), "{text}");
        }
        assert_eq!(g.longest("".bytes()), None);
    }
}
