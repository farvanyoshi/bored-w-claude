//! The scripts of India: their syllables, and the order in which fonts
//! expect the letters of one. A syllable has one main consonant (the base);
//! vowel signs, and the consonants that lost their vowel, take their places
//! around it. This follows the OpenType specification for these scripts, and
//! HarfBuzz where that is silent.

use std::sync::OnceLock;

use crate::normalize::Char;
use crate::otl::{Glyph, Layout, Step, Tag, GLOBAL, LIGATED, MULTIPLIED, SUBSTITUTED};
use crate::syllable::Grammar;
use crate::ttf::Font;
use crate::ucd;
use crate::unicode::{is_ignorable, is_mark, look_up};

/// Letters of the grammar; [`ucd::INDIC`] has what each character is.
const CONSONANT: u8 = b'C';
const RA: u8 = b'R';
const VOWEL: u8 = b'V';
const NUKTA: u8 = b'N';
const HALANT: u8 = b'H';
const ZWNJ: u8 = b'Z';
const ZWJ: u8 = b'J';
const SIGN: u8 = b'M';
/// A vowel sign that may follow a syllable modifier.
const LATE_SIGN: u8 = b'm';
const MODIFIER: u8 = b'S';
const TONE: u8 = b'A';
const PLACEHOLDER: u8 = b'P';
const CIRCLE: u8 = b'D';
const REPHA: u8 = b'r';
const MEDIAL: u8 = b'c';
const SYMBOL: u8 = b'Y';
const STACKER: u8 = b'K';

/// Letters that can be the base. (No syllable has both a vowel and one of
/// the others, so vowels count too.)
const BASES: &[u8] = &[CONSONANT, STACKER, RA, MEDIAL, VOWEL, PLACEHOLDER, CIRCLE];
const JOINERS: &[u8] = &[ZWJ, ZWNJ];
const SIGNS: &[u8] = &[SIGN, LATE_SIGN];

/// Places in a syllable, in order.
mod place {
    pub const START: u8 = 0;
    pub const REPH: u8 = 1;
    pub const LEFT_SIGN: u8 = 2;
    pub const BEFORE_BASE: u8 = 3;
    pub const BASE: u8 = 4;
    pub const AFTER_MAIN: u8 = 5;
    pub const BEFORE_BELOW: u8 = 7;
    pub const BELOW: u8 = 8;
    pub const AFTER_BELOW: u8 = 9;
    pub const BEFORE_POST: u8 = 10;
    pub const POST: u8 = 11;
    pub const AFTER_POST: u8 = 12;
    pub const MODIFIER: u8 = 13;
    pub const END: u8 = 14;
}

// Kinds of syllables: the rules of the grammar.
const STANDS_ALONE: usize = 2;
const BROKEN: usize = 5;

fn grammar() -> &'static Grammar {
    static GRAMMAR: OnceLock<Grammar> = OnceLock::new();
    GRAMMAR.get_or_init(|| {
        let nuktas = "(NN?)?";
        let letter = format!("(C|R)J?{nuktas}");
        let halant = "((J|Z)?H(JN?)?)";
        let signs = "((J|Z)*(M|(S|s)?m)N?H?)*";
        let end = "((J|Z)?(S|s)(S|s)?Z?)?A*";
        let tail = format!("({halant}{letter})*c?({halant}|HZ|{signs}){end}");
        Grammar::new(&[
            format!("(r|K)?{letter}{tail}"),
            format!("(RH|r)?V{nuktas}(J|{tail})"),
            format!("((r|K)?P|(RH|r)?D){nuktas}{tail}"),
            format!("YN?{end}"),
            "s".into(),
            format!("(RH|r)?{nuktas}{tail}"),
            ".".into(),
        ])
    })
}

/// How a syllable that starts with ra and halant shows that.
#[derive(Clone, Copy, PartialEq)]
enum Reph {
    Implicit,
    /// Only with a joiner after them.
    Explicit,
    /// It is a character of its own.
    Letter,
}

struct Script {
    code: Tag,
    /// The tag of its fonts, since the specification of 2005.
    tag: Tag,
    halant: char,
    /// Where reph goes.
    reph_place: u8,
    reph: Reph,
    /// Do consonants before the base take their form below too?
    below_before_base: bool,
}

const fn script(
    code: &Tag,
    tag: &Tag,
    halant: char,
    reph_place: u8,
    reph: Reph,
    below_before_base: bool,
) -> Script {
    Script {
        code: *code,
        tag: *tag,
        halant,
        reph_place,
        reph,
        below_before_base,
    }
}

#[rustfmt::skip]
static SCRIPTS: [Script; 9] = [
    script(b"deva", b"dev2", '\u{94D}', place::BEFORE_POST, Reph::Implicit, true),
    script(b"beng", b"bng2", '\u{9CD}', place::AFTER_BELOW, Reph::Implicit, true),
    script(b"guru", b"gur2", '\u{A4D}', place::BEFORE_BELOW, Reph::Implicit, true),
    script(b"gujr", b"gjr2", '\u{ACD}', place::BEFORE_POST, Reph::Implicit, true),
    script(b"orya", b"ory2", '\u{B4D}', place::AFTER_MAIN, Reph::Implicit, true),
    script(b"taml", b"tml2", '\u{BCD}', place::AFTER_POST, Reph::Implicit, true),
    script(b"telu", b"tel2", '\u{C4D}', place::AFTER_POST, Reph::Explicit, false),
    script(b"knda", b"knd2", '\u{CCD}', place::AFTER_POST, Reph::Implicit, false),
    script(b"mlym", b"mlm2", '\u{D4D}', place::AFTER_MAIN, Reph::Letter, true),
];

/// The tag of fonts for `code`, if it is one of these scripts.
pub(crate) fn new_tag(code: &Tag) -> Option<Tag> {
    SCRIPTS.iter().find(|s| s.code == *code).map(|s| s.tag)
}

// Mask bits of features that only some letters get.
const RPHF: u32 = 1 << 5;
const PREF: u32 = 1 << 6;
const BLWF: u32 = 1 << 7;
const ABVF: u32 = 1 << 8;
const HALF: u32 = 1 << 9;
const PSTF: u32 = 1 << 10;
const INIT: u32 = 1 << 11;

/// The stage that `locl` and `ccmp` are in; syllables are found before it.
pub(crate) const FIRST_STAGE: usize = 2;
/// The stage after the features that make forms of letters, each of which
/// has a stage of its own.
pub(crate) const LAST_STAGE: usize = FIRST_STAGE + 12;

/// The features of these scripts, and who gets them.
#[rustfmt::skip]
pub(crate) const FEATURES: [(&Tag, u32); 17] = [
    (b"nukt", GLOBAL), (b"akhn", GLOBAL), (b"rphf", RPHF), (b"rkrf", GLOBAL), (b"pref", PREF),
    (b"blwf", BLWF), (b"abvf", ABVF), (b"half", HALF), (b"pstf", PSTF), (b"vatu", GLOBAL),
    (b"cjct", GLOBAL),
    (b"init", INIT), (b"pres", GLOBAL), (b"abvs", GLOBAL), (b"blws", GLOBAL), (b"psts", GLOBAL),
    (b"haln", GLOBAL),
];

/// The stage of feature `i`.
pub(crate) fn stage(i: usize) -> usize {
    (FIRST_STAGE + 1 + i).min(LAST_STAGE)
}

/// Vowel letters with a vowel sign that would make them look like another
/// one: a dotted circle keeps them apart.
#[rustfmt::skip]
const LOOKALIKES: &[(char, &str)] = &[
    ('\u{905}', "\u{93A}\u{93B}\u{93E}\u{945}\u{946}\u{949}\u{94A}\u{94B}\u{94C}\u{94F}\u{956}\u{957}"),
    ('\u{906}', "\u{93A}\u{945}\u{946}\u{947}\u{948}"),
    ('\u{909}', "\u{941}"),
    ('\u{90F}', "\u{945}\u{946}\u{947}"),
    ('\u{985}', "\u{9BE}"), ('\u{98B}', "\u{9C3}"), ('\u{98C}', "\u{9E2}"),
    ('\u{A05}', "\u{A3E}\u{A48}\u{A4C}"),
    ('\u{A72}', "\u{A3F}\u{A40}\u{A47}"),
    ('\u{A73}', "\u{A41}\u{A42}\u{A4B}"),
    ('\u{A85}', "\u{ABE}\u{AC5}\u{AC7}\u{AC8}\u{AC9}\u{ACB}\u{ACC}"), ('\u{AC5}', "\u{ABE}"),
    ('\u{B05}', "\u{B3E}"), ('\u{B0F}', "\u{B57}"), ('\u{B13}', "\u{B57}"),
    ('\u{B85}', "\u{BC2}"),
    ('\u{C12}', "\u{C4C}\u{C55}"), ('\u{C3F}', "\u{C55}"), ('\u{C46}', "\u{C55}"),
    ('\u{C4A}', "\u{C55}"),
    ('\u{C89}', "\u{CBE}"), ('\u{C8B}', "\u{CBE}"), ('\u{C92}', "\u{CCC}"),
    ('\u{D07}', "\u{D57}"), ('\u{D09}', "\u{D57}"), ('\u{D0E}', "\u{D46}"),
    ('\u{D12}', "\u{D3E}\u{D57}"),
];

/// Put dotted circles where a sign would change a vowel into another one.
pub(crate) fn part_lookalikes(font: &Font, text: &[Char]) -> Option<Vec<Char>> {
    let bad = |i: usize| {
        let (a, b) = (text[i].1, text.get(i + 1)?.1);
        let short_i = || {
            text.get(i.checked_sub(1)?)
                .map(|t| t.1 == '\u{930}' && a == '\u{94D}')
        };
        let hidden = (LOOKALIKES.iter()).any(|(v, signs)| *v == a && signs.contains(b));
        (hidden || b == '\u{907}' && short_i() == Some(true)).then_some(())
    };
    let any = (0..text.len()).any(|i| bad(i).is_some());
    any.then(|| {
        let mut out = Vec::with_capacity(text.len() + 4);
        for (i, t) in text.iter().enumerate() {
            out.push(*t);
            if bad(i).is_some() {
                out.push((text[i + 1].0, CIRCLE_CHAR, font.glyph_index(CIRCLE_CHAR)));
            }
        }
        out
    })
}

const CIRCLE_CHAR: char = '\u{25CC}';

/// Letters that fonts want whole, though Unicode can take them apart.
pub(crate) fn stays_whole(c: char) -> bool {
    matches!(c, '\u{931}' | '\u{9DC}' | '\u{9DD}' | '\u{B94}')
}

/// The character that `a` and `b` make: not the vowel signs that were just
/// taken apart.
pub(crate) fn compose(a: char, b: char) -> Option<char> {
    match (a, b) {
        ('\u{9AF}', '\u{9BC}') => Some('\u{9DF}'),
        _ if is_mark(a) => None,
        _ => crate::unicode::compose(a, b),
    }
}

/// How one font shapes one of these scripts.
pub(crate) struct Indic {
    script: &'static Script,
    /// The font follows the first specification, where the halant comes
    /// after the consonant that changes.
    old: bool,
    /// The mask bits whose features the font has.
    present: u32,
}

/// What the font would do, and the work left to find out.
pub(crate) struct Ask<'a> {
    pub font: &'a Font,
    pub layout: Option<&'a Layout>,
    pub stages: &'a [Vec<Step>],
    pub ops: &'a mut usize,
}

impl Ask<'_> {
    /// Would the feature of `bit` change these glyphs?
    fn changes(&mut self, tag: &Tag, gids: &[u16], in_context: bool) -> bool {
        let i = FEATURES.iter().position(|f| f.0 == tag);
        let (Some(layout), Some(i)) = (self.layout, i) else {
            return false;
        };
        let steps = self.stages.get(stage(i)).map_or(&[][..], |s| s);
        let d = self.font.bytes();
        steps
            .iter()
            .any(|s| layout.would_change(d, s.lookup, gids, in_context, self.ops))
    }
}

fn is(g: &Glyph, kinds: &[u8]) -> bool {
    // a ligature is no longer what its first letter was
    g.props & LIGATED == 0 && kinds.contains(&g.cat)
}

/// Is `g` a ligature that was not split again?
fn ligated(g: &Glyph) -> bool {
    g.props & (LIGATED | MULTIPLIED) == LIGATED
}

/// Make glyphs that changed places one unit of text.
fn merge_clusters(buf: &mut [Glyph], start: usize, end: usize) {
    let end = end.min(buf.len());
    if start + 1 >= end {
        return;
    }
    let cluster = buf[start..end].iter().map(|g| g.cluster).min().unwrap_or(0);
    let (first, last) = (buf[start].cluster, buf[end - 1].cluster);
    let before = buf[..start]
        .iter()
        .rev()
        .take_while(|g| g.cluster == first)
        .count();
    let after = buf[end..].iter().take_while(|g| g.cluster == last).count();
    for g in &mut buf[start - before..end + after] {
        g.cluster = cluster;
    }
}

/// Where each syllable starts, and the end.
fn bounds(buf: &[Glyph]) -> Vec<usize> {
    let mut out: Vec<usize> = (0..buf.len())
        .filter(|&i| i == 0 || buf[i].syllable != buf[i - 1].syllable)
        .collect();
    out.push(buf.len());
    out
}

impl Indic {
    pub fn new(code: &Tag, chosen: Option<Tag>, has: impl Fn(&Tag) -> bool) -> Option<Indic> {
        let script = SCRIPTS.iter().find(|s| s.code == *code)?;
        // a font that does not know the script gets no special treatment
        if chosen.is_some_and(|t| [*b"DFLT", *b"dflt", *b"latn"].contains(&t)) {
            return None;
        }
        let bits = FEATURES
            .iter()
            .filter(|(tag, bit)| *bit != GLOBAL && has(tag));
        Some(Indic {
            script,
            old: chosen != Some(script.tag),
            present: bits.map(|f| f.1).sum(),
        })
    }

    /// What there is to do before the substitutions of `stage`.
    pub fn before(&self, stage: usize, buf: &mut Vec<Glyph>, ask: &mut Ask) {
        const REORDER: usize = FIRST_STAGE + 1;
        match stage {
            FIRST_STAGE => self.find_syllables(buf),
            REORDER => self.reorder(buf, ask),
            LAST_STAGE => {
                let halant = ask.font.glyph_index(self.script.halant);
                for b in bounds(buf).windows(2) {
                    self.finish(buf, b[0], b[1], halant);
                }
            }
            _ => {}
        }
    }

    fn find_syllables(&self, buf: &mut [Glyph]) {
        for g in buf.iter_mut() {
            g.cat = look_up(ucd::INDIC, g.ch).max(b'.');
            g.pos = match g.cat {
                SIGN | LATE_SIGN => look_up(ucd::VOWEL_PLACES, g.ch),
                _ if g.ch == '\u{B01}' => place::BEFORE_BELOW,
                MODIFIER | b's' | TONE | SYMBOL => place::MODIFIER,
                c if BASES.contains(&c) => place::BASE,
                _ => place::END,
            };
        }
        let (mut at, mut serial) = (0, 1);
        while at < buf.len() {
            let kinds = buf[at..].iter().map(|g| g.cat);
            let (len, rule) = grammar().longest(kinds).unwrap_or((1, BROKEN + 1));
            for g in &mut buf[at..at + len] {
                g.syllable = serial << 4 | rule as u8;
            }
            serial = if serial == 15 { 1 } else { serial + 1 };
            at += len;
        }
    }

    /// Put the letters in the order that the font's features expect.
    fn reorder(&self, buf: &mut Vec<Glyph>, ask: &mut Ask) {
        let halant = ask.font.glyph_index(self.script.halant);
        if halant != 0 {
            for g in buf.iter_mut().filter(|g| g.pos == place::BASE) {
                g.pos = self.consonant_place(g.gid, halant, ask);
            }
        }
        self.complete(buf, ask.font);
        for b in bounds(buf).windows(2) {
            let rule = (buf[b[0]].syllable & 15) as usize;
            if rule <= STANDS_ALONE || rule == BROKEN {
                self.reorder_syllable(buf, b[0], b[1], ask);
            }
        }
    }

    /// Where consonant `gid` goes after a halant, by what the font has.
    fn consonant_place(&self, gid: u16, halant: u16, ask: &mut Ask) -> u8 {
        // some fonts for the new specification keep the old order
        let pairs = [[halant, gid], [gid, halant]];
        let mut has = |tag: &Tag| pairs.iter().any(|p| ask.changes(tag, p, self.in_context()));
        if has(b"blwf") || has(b"vatu") {
            place::BELOW
        } else if has(b"pstf") || has(b"pref") {
            place::POST
        } else {
            place::BASE
        }
    }

    /// Do rules that look at the letters around count for that?
    fn in_context(&self) -> bool {
        self.old || self.script.code == *b"mlym"
    }

    /// Give syllables without a base a dotted circle.
    fn complete(&self, buf: &mut Vec<Glyph>, font: &Font) {
        let broken = |g: &Glyph| (g.syllable & 15) as usize == BROKEN;
        let gid = font.glyph_index(CIRCLE_CHAR);
        if gid == 0 || !buf.iter().any(broken) {
            return;
        }
        let mut out = Vec::with_capacity(buf.len() + 8);
        for syllable in buf.chunk_by(|a, b| a.syllable == b.syllable) {
            let mut rest = syllable;
            if broken(&syllable[0]) {
                let n = syllable.iter().take_while(|g| g.cat == REPHA).count();
                out.extend_from_slice(&syllable[..n]);
                rest = &syllable[n..];
                out.push(Glyph {
                    gid,
                    ch: CIRCLE_CHAR,
                    cat: CIRCLE,
                    pos: place::END,
                    props: crate::otl::BASE,
                    mark_class: 0,
                    kind: 0,
                    ..rest.first().copied().unwrap_or(syllable[0])
                });
            }
            out.extend_from_slice(rest);
        }
        *buf = out;
    }

    /// The base of a syllable, and does it have a reph?
    fn find_base(&self, buf: &[Glyph], start: usize, end: usize, ask: &mut Ask) -> (usize, bool) {
        let (mut base, mut has_reph, mut limit) = (end, false, start);
        let explicit = self.script.reph == Reph::Explicit;
        let third = buf.get(start + 2).filter(|_| start + 3 <= end);
        let may_have = third.is_some_and(|g| match self.script.reph {
            Reph::Implicit => !is(g, JOINERS),
            Reph::Explicit => g.cat == ZWJ,
            Reph::Letter => false,
        });
        if self.present & RPHF != 0 && may_have {
            let gids = [0, 1, 2].map(|i| buf[start + i].gid);
            let context = self.in_context();
            if ask.changes(b"rphf", &gids[..2], context)
                || explicit && ask.changes(b"rphf", &gids, context)
            {
                (limit, has_reph) = (start + 2, true);
            }
        } else if self.script.reph == Reph::Letter && buf[start].cat == REPHA {
            (limit, has_reph) = (start + 1, true);
        }
        if has_reph {
            limit += buf[limit..end]
                .iter()
                .take_while(|g| is(g, JOINERS))
                .count();
            base = start;
        }
        let mut seen_below = false;
        let mut i = end;
        loop {
            i -= 1;
            let g = &buf[i];
            if is(g, BASES) {
                base = i;
                match g.pos {
                    place::BELOW => seen_below = true,
                    place::POST if !seen_below => {}
                    _ => break,
                }
            } else if start < i && g.cat == ZWJ && buf[i - 1].cat == HALANT {
                // asks for a half form: what is before is not the base
                break;
            }
            if i <= limit {
                break;
            }
        }
        // ra has to be the base if there is nothing else
        (base, has_reph && !(base == start && limit - base <= 2))
    }

    fn reorder_syllable(&self, buf: &mut [Glyph], start: usize, end: usize, ask: &mut Ask) {
        let is_kannada = self.script.code == *b"knda";
        if is_kannada && start + 3 <= end {
            let s = &buf[start..start + 3];
            if is(&s[0], &[RA]) && is(&s[1], &[HALANT]) && is(&s[2], &[ZWJ]) {
                merge_clusters(buf, start + 1, start + 3);
                buf.swap(start + 1, start + 2);
            }
        }
        let (mut base, has_reph) = self.find_base(buf, start, end, ask);

        for g in &mut buf[start..base] {
            g.pos = g.pos.min(place::BEFORE_BASE);
        }
        if base < end {
            buf[base].pos = place::BASE;
        }
        if has_reph {
            buf[start].pos = place::REPH;
        }
        if self.old {
            // the first halant after the base goes after the last consonant
            if let Some(i) = (base + 1..end).find(|&i| buf[i].cat == HALANT) {
                let last = (i + 1..end)
                    .rev()
                    .find(|&j| is(&buf[j], BASES) || is_kannada && buf[j].cat == HALANT);
                if let Some(j) = last.filter(|&j| buf[j].cat != HALANT) {
                    buf[i..=j].rotate_left(1);
                }
            }
        }
        place_marks(&mut buf[start..end]);
        // consonants after the base own what is between them and the letter
        // before
        let mut last = base;
        for i in base + 1..end {
            if is(&buf[i], BASES) {
                let pos = buf[i].pos;
                for g in buf[last + 1..i]
                    .iter_mut()
                    .filter(|g| g.pos < place::MODIFIER)
                {
                    g.pos = pos;
                }
                last = i;
            } else if SIGNS.contains(&buf[i].cat) {
                last = i;
            }
        }
        base = self.sort(buf, start, end);

        let mut add = |range: std::ops::Range<usize>, bits: u32| {
            for g in &mut buf[range] {
                g.mask |= bits & self.present;
            }
        };
        let below = !self.old && self.script.below_before_base;
        add(start..base, HALF | if below { BLWF } else { 0 });
        add((base + 1).min(end)..end, BLWF | ABVF | PSTF);
        for g in buf[start..end]
            .iter_mut()
            .take_while(|g| g.pos == place::REPH)
        {
            g.mask |= RPHF & self.present;
        }
        if self.old && self.script.code == *b"deva" {
            // ra below half forms
            for i in start..base.saturating_sub(1) {
                let joined = i + 2 != base && buf[i + 2].cat == ZWJ;
                if buf[i].cat == RA && buf[i + 1].cat == HALANT && !joined {
                    buf[i].mask |= BLWF & self.present;
                    buf[i + 1].mask |= BLWF & self.present;
                }
            }
        }
        if self.present & PREF != 0 && base + 2 < end {
            // a halant and ra that go before the base
            let context = self.in_context();
            let pair = (base + 1..end - 1)
                .find(|&i| ask.changes(b"pref", &[buf[i].gid, buf[i + 1].gid], context));
            if let Some(i) = pair {
                buf[i].mask |= PREF;
                buf[i + 1].mask |= PREF;
            }
        }
        // a non-joiner takes half forms away
        let mut from = start;
        for i in start..end {
            if i > start && is(&buf[i], &[ZWNJ]) {
                for g in &mut buf[from..i] {
                    g.mask &= !HALF;
                }
            }
            if is(&buf[i], BASES) {
                from = i;
            }
        }
    }

    /// Sort a syllable by place; gives its base.
    fn sort(&self, buf: &mut [Glyph], start: usize, end: usize) -> usize {
        let mut order: Vec<usize> = (start..end).collect();
        order.sort_by_key(|&i| buf[i].pos);
        let sorted: Vec<Glyph> = order.iter().map(|&i| buf[i]).collect();
        buf[start..end].copy_from_slice(&sorted);
        let base = (start..end)
            .find(|&i| buf[i].pos == place::BASE)
            .unwrap_or(end);
        // the last of several signs on the left is the leftmost, each with
        // what belongs to it
        let mut left = (start..base).filter(|&i| buf[i].pos == place::LEFT_SIGN);
        if let Some((first, last)) = left.next().and_then(|a| Some((a, left.last()?))) {
            buf[first..=last].reverse();
            let mut from = first;
            for i in first..=last {
                if SIGNS.contains(&buf[i].cat) {
                    buf[from..=i].reverse();
                    from = i + 1;
                }
            }
        }
        // letters after the base that changed places are one unit
        if self.old {
            merge_clusters(buf, base, end);
        } else {
            let mut seen = vec![false; end - start];
            for i in base..end {
                let (mut j, mut low, mut high) = (i, i, i);
                while !std::mem::replace(&mut seen[j - start], true) {
                    (low, high) = (low.min(j), high.max(j));
                    j = order[j - start];
                }
                merge_clusters(buf, low.max(base), high + 1);
            }
        }
        base
    }

    /// With the forms of the letters made, put those in place that depend
    /// on them.
    fn finish(&self, buf: &mut [Glyph], start: usize, end: usize, halant: u16) {
        for g in &mut buf[start..end] {
            let both = LIGATED | MULTIPLIED;
            if halant != 0 && g.gid == halant && g.props & both == both {
                g.cat = HALANT;
                g.props &= !both;
            }
        }
        let has_halves = ![*b"mlym", *b"taml"].contains(&self.script.code);
        let pref = self.present & PREF;
        let (mut base, moves) = self.find_base_again(buf, start, end);
        if start + 1 < end && start < base {
            self.place_left_signs(buf, start, end, &mut base, has_halves);
        }
        if start + 1 < end
            && buf[start].pos == place::REPH
            && (buf[start].cat == REPHA) != ligated(&buf[start])
        {
            let to = self.reph_target(&buf[..end], start, base);
            merge_clusters(buf, start, to + 1);
            buf[start..=to].rotate_left(1);
            if start < base && base <= to {
                base -= 1;
            }
        }
        // a ra that goes before the base
        let found = (base + 1..end).find(|&i| moves && buf[i].mask & pref != 0);
        if let Some(i) = found.filter(|&i| ligated(&buf[i])) {
            let mut to = base;
            let stop = |g: &Glyph| is(g, SIGNS) || is(g, &[HALANT]);
            while has_halves && to > start && !stop(&buf[to - 1]) {
                to -= 1;
            }
            if to > start && is(&buf[to - 1], &[HALANT]) && is(&buf[to], JOINERS) {
                to += 1;
            }
            merge_clusters(buf, to, i + 1);
            buf[to..=i].rotate_right(1);
        }
        if buf[start].pos == place::LEFT_SIGN {
            let in_word = |g: &Glyph| g.ch.is_alphabetic() || is_mark(g.ch) || is_ignorable(g.ch);
            if start == 0 || !in_word(&buf[start - 1]) {
                buf[start].mask |= INIT & self.present;
            }
        }
    }

    /// The base after the features of the basic forms, and whether a ra
    /// may still move before it.
    fn find_base_again(&self, buf: &mut [Glyph], start: usize, end: usize) -> (usize, bool) {
        let mut moves = self.present & PREF != 0;
        let found = (start..end).find(|&i| buf[i].pos >= place::BASE);
        let mut base = found.unwrap_or(end);
        if found.is_some() {
            let pref = (base + 1..end).find(|&i| moves && buf[i].mask & PREF != 0);
            if let Some(i) = pref {
                if buf[i].props & SUBSTITUTED == 0 || !ligated(&buf[i]) {
                    // it did not change: it is the base
                    let halants = buf[i..end].iter().take_while(|g| is(g, &[HALANT]));
                    base = i + halants.count();
                    moves = false;
                    if let Some(g) = buf[..end].get_mut(base) {
                        g.pos = place::BASE;
                    }
                }
            }
        }
        if base < end {
            if self.script.code == *b"mlym" {
                // letters that found no form below count as bases
                let mut i = base + 1;
                let skip = |i: &mut usize, buf: &[Glyph]| {
                    *i += buf[*i..end].iter().take_while(|g| is(g, JOINERS)).count();
                };
                while i < end {
                    skip(&mut i, buf);
                    if i == end || !is(&buf[i], &[HALANT]) {
                        break;
                    }
                    i += 1;
                    skip(&mut i, buf);
                    if i < end && is(&buf[i], BASES) && buf[i].pos == place::BELOW {
                        base = i;
                        buf[i].pos = place::BASE;
                    }
                    i += 1;
                }
            }
            if start < base && buf[base].pos > place::BASE {
                base -= 1;
            }
        }
        if base == end && start < base && is(&buf[base - 1], &[ZWJ]) {
            base -= 1;
        }
        while base < end && start < base && is(&buf[base], &[NUKTA, HALANT]) {
            base -= 1;
        }
        (base, moves)
    }

    /// Signs on the left go next to the base: after a halant that still
    /// shows.
    fn place_left_signs(
        &self,
        buf: &mut [Glyph],
        start: usize,
        end: usize,
        base: &mut usize,
        has_halves: bool,
    ) {
        let mut to = if *base == end {
            (*base - 1).max(start + 1) - 1
        } else {
            *base - 1
        };
        if has_halves {
            loop {
                let stop = |g: &Glyph| is(g, SIGNS) || is(g, &[HALANT]);
                while to > start && !stop(&buf[to]) {
                    to -= 1;
                }
                if !is(&buf[to], &[HALANT]) || buf[to].pos == place::LEFT_SIGN {
                    to = start;
                } else if to > start && to + 1 < end && buf[to + 1].cat == ZWJ {
                    to -= 1;
                    continue;
                }
                break;
            }
        }
        if start < to && buf[to].pos != place::LEFT_SIGN {
            for i in (start..to).rev() {
                if i < to && buf[i].pos == place::LEFT_SIGN {
                    if i < *base && *base <= to {
                        *base -= 1;
                    }
                    buf[i..=to].rotate_left(1);
                    merge_clusters(buf, to, end.min(*base + 1));
                    to -= 1;
                }
            }
        } else if let Some(i) = (start..*base).find(|&i| buf[i].pos == place::LEFT_SIGN) {
            merge_clusters(buf, i, end.min(*base + 1));
        }
    }

    /// Where the reph at `start` goes.
    fn reph_target(&self, buf: &[Glyph], start: usize, base: usize) -> usize {
        let end = buf.len();
        // after a halant that still shows
        if let Some(i) = (start + 1..base).find(|&i| is(&buf[i], &[HALANT])) {
            let joined = i + 1 < base && is(&buf[i + 1], JOINERS);
            return i + joined as usize;
        }
        if base < end {
            let until = |stop: &dyn Fn(u8) -> bool| {
                let rest = buf[base + 1..].iter();
                base + rest.take_while(|g| !stop(g.pos)).count()
            };
            match self.script.reph_place {
                place::AFTER_MAIN => return until(&|p| p > place::AFTER_MAIN),
                place::AFTER_BELOW => {
                    let after = [place::POST, place::AFTER_POST, place::MODIFIER];
                    return until(&|p| after.contains(&p));
                }
                _ => {}
            }
        }
        let modifiers = buf[start + 1..].iter().rev();
        let mut to = end - 1 - modifiers.take_while(|g| g.pos == place::MODIFIER).count();
        if is(&buf[to], &[HALANT]) {
            // before the halant of a vowel sign
            let mut i = base + 1;
            while i < to {
                to -= SIGNS.contains(&buf[i].cat) as usize;
                i += 1;
            }
        }
        to
    }
}

/// Marks go with the letter before them.
fn place_marks(syllable: &mut [Glyph]) {
    let mut last = place::START;
    for i in 0..syllable.len() {
        let (before, rest) = syllable.split_at_mut(i);
        let g = &mut rest[0];
        if [ZWJ, ZWNJ, NUKTA, MEDIAL, HALANT].contains(&g.cat) {
            g.pos = last;
            if g.cat == HALANT && last == place::LEFT_SIGN {
                // but a halant does not go left with a vowel sign
                let other = before.iter().rev().find(|b| b.pos != place::LEFT_SIGN);
                g.pos = other.map_or(last, |b| b.pos);
            }
        } else if g.pos != place::MODIFIER {
            if let Some(b) = before.last_mut() {
                if g.cat == LATE_SIGN && b.cat == MODIFIER {
                    b.pos = g.pos;
                }
            }
            last = g.pos;
        }
    }
}
