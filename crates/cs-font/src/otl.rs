//! OpenType layout: `GSUB`, `GPOS` and `GDEF`. Finds the lookups of a
//! script's features and applies them to a buffer of glyphs, the way
//! HarfBuzz does (fonts are made against its behaviour).
//!
//! Fonts are untrusted: every read is bounds-checked, and a buffer has an
//! operation budget and a length limit, so no table can loop or grow it
//! without end.

use std::ops::Range;

use crate::bytes::{i16_at, u16_at, u32_at};
use crate::variation;

pub(crate) type Tag = [u8; 4];

/// The longest sequence of glyphs one rule can match.
const MAX_CONTEXT: usize = 64;
/// How deep contextual lookups may call others.
const MAX_DEPTH: u32 = 12;
/// Subtables and coverage ranges looked at when a font's layout tables are
/// first read; what is past them is not used (or not sped up).
const MAX_SUBTABLES: usize = 1 << 16;
const MAX_DIGEST_WORK: usize = 1 << 20;

/// `Glyph::props`: the first three are also the lookup flags that skip
/// such glyphs.
pub(crate) const BASE: u8 = 2;
pub(crate) const LIGATURE: u8 = 4;
pub(crate) const MARK: u8 = 8;
/// Changed by a lookup.
pub(crate) const SUBSTITUTED: u8 = 16;
pub(crate) const LIGATED: u8 = 32;
pub(crate) const MULTIPLIED: u8 = 64;

/// `Glyph::kind`: what the character is.
pub(crate) const IGNORABLE: u8 = 1;
pub(crate) const ZWJ: u8 = 2;
pub(crate) const ZWNJ: u8 = 4;
/// Ignorable, but lookups must see it (Mongolian variation selectors, CGJ).
pub(crate) const HIDDEN: u8 = 8;

const RIGHT_TO_LEFT: u16 = 1;
const IGNORE_FLAGS: u16 = 0xE;
const USE_MARK_SET: u16 = 0x10;
const MARK_ATTACHMENT: u16 = 0xFF00;

/// The mask bit of features that apply to every glyph.
pub(crate) const GLOBAL: u32 = 1;

/// One glyph of the text being shaped.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Glyph {
    pub gid: u16,
    pub ch: char,
    /// Byte offset of the source text.
    pub cluster: u32,
    /// Which features apply.
    pub mask: u32,
    pub props: u8,
    pub mark_class: u8,
    pub kind: u8,
    /// The ligature it is, or (a mark) is on; and which component of it.
    pub lig_id: u8,
    pub lig_comp: u8,
    /// How many characters a ligature is made of (0: not one).
    pub lig_num: u8,
    pub syllable: u8,
    /// What it is in its syllable, and where it goes there.
    pub cat: u8,
    pub pos: u8,
}

impl Glyph {
    pub fn is_mark(&self) -> bool {
        self.props & MARK != 0
    }
    fn is_ligature(&self) -> bool {
        self.props & LIGATURE != 0
    }
    fn components(&self) -> u8 {
        if self.is_ligature() {
            self.lig_num.max(1)
        } else {
            1
        }
    }
}

/// A glyph's advance and offset in font units, y up.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Position {
    pub advance: i32,
    pub x: i32,
    pub y: i32,
    /// The glyph this one is attached to, relative to it (0: none).
    pub(crate) chain: i16,
    pub(crate) cursive: bool,
}

/// The font's layout tables, by their place in the file.
#[derive(Default)]
pub(crate) struct Tables {
    pub gsub: Option<Layout>,
    pub gpos: Option<Layout>,
    pub gdef: Gdef,
}

pub(crate) struct Layout {
    range: Range<usize>,
    lookups: Vec<Lookup>,
}

/// `GDEF`: offsets into the file (0: the font has none).
#[derive(Default)]
pub(crate) struct Gdef {
    range: Range<usize>,
    pub classes: usize,
    mark_classes: usize,
    mark_sets: usize,
    variations: usize,
}

struct Lookup {
    kind: u16,
    flags: u16,
    mark_set: u16,
    digest: Digest,
    subtables: Vec<Subtable>,
}

struct Subtable {
    /// Offset in the table; past extension subtables.
    at: usize,
    digest: Digest,
}

/// A small approximate set of glyph ids: says "no" quickly.
#[derive(Clone, Copy, Default)]
struct Digest([u64; 3]);

const DIGEST_SHIFTS: [u32; 3] = [4, 0, 9];

impl Digest {
    const ALL: Digest = Digest([!0; 3]);

    fn add(&mut self, a: u16, b: u16) {
        for (m, shift) in self.0.iter_mut().zip(DIGEST_SHIFTS) {
            let (a, b) = (a as u32 >> shift, b as u32 >> shift);
            *m |= if b.saturating_sub(a) >= 63 {
                !0
            } else {
                let (x, y) = (1u64 << (a & 63), 1u64 << (b & 63));
                // the bits from x to y, going round
                y.wrapping_add(y.wrapping_sub(x))
                    .wrapping_sub((y < x) as u64)
            };
        }
    }

    fn union(&mut self, o: &Digest) {
        for (a, b) in self.0.iter_mut().zip(o.0) {
            *a |= b;
        }
    }

    fn may_have(&self, g: u16) -> bool {
        (self.0.iter().zip(DIGEST_SHIFTS)).all(|(m, s)| m >> ((g as u32 >> s) & 63) & 1 != 0)
    }

    fn meets(&self, o: &Digest) -> bool {
        self.0.iter().zip(o.0).all(|(a, b)| a & b != 0)
    }
}

/// The index of `g` in the coverage table at `o`.
pub(crate) fn coverage(d: &[u8], o: usize, g: u16) -> Option<u16> {
    let format = u16_at(d, o)?;
    let (mut lo, mut hi) = (0, u16_at(d, o + 2)? as usize);
    while lo < hi {
        let mid = (lo + hi) / 2;
        let (start, end, index) = match format {
            1 => {
                let v = u16_at(d, o + 4 + 2 * mid)?;
                (v, v, mid as u16)
            }
            2 => {
                let r = o + 4 + 6 * mid;
                (u16_at(d, r)?, u16_at(d, r + 2)?, u16_at(d, r + 4)?)
            }
            _ => return None,
        };
        if g < start {
            hi = mid;
        } else if g > end {
            lo = mid + 1;
        } else {
            return Some(index.wrapping_add(g - start));
        }
    }
    None
}

fn coverage_digest(d: &[u8], o: usize, work: &mut usize) -> Option<Digest> {
    let mut digest = Digest::default();
    let n = u16_at(d, o + 2)? as usize;
    *work = match work.checked_sub(n) {
        Some(left) => left,
        None => return Some(Digest::ALL),
    };
    for i in 0..n {
        let (a, b) = match u16_at(d, o)? {
            1 => {
                let v = u16_at(d, o + 4 + 2 * i)?;
                (v, v)
            }
            _ => (u16_at(d, o + 4 + 6 * i)?, u16_at(d, o + 6 + 6 * i)?),
        };
        if a <= b {
            digest.add(a, b);
        }
    }
    Some(digest)
}

/// The class of `g` in the class definition table at `o` (0: not listed).
pub(crate) fn class(d: &[u8], o: usize, g: u16) -> u16 {
    let find = || match u16_at(d, o)? {
        1 => {
            let i = g.checked_sub(u16_at(d, o + 2)?)?;
            (i < u16_at(d, o + 4)?).then(|| u16_at(d, o + 6 + 2 * i as usize))?
        }
        2 => {
            let (mut lo, mut hi) = (0, u16_at(d, o + 2)? as usize);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let r = o + 4 + 6 * mid;
                if g < u16_at(d, r)? {
                    hi = mid;
                } else if g > u16_at(d, r + 2)? {
                    lo = mid + 1;
                } else {
                    return u16_at(d, r + 4);
                }
            }
            None
        }
        _ => None,
    };
    find().unwrap_or(0)
}

/// `base` plus the 16-bit offset stored at `o`; `None` for a null offset.
fn follow(d: &[u8], base: usize, o: usize) -> Option<usize> {
    match u16_at(d, o)? {
        0 => None,
        v => Some(base + v as usize),
    }
}

impl Tables {
    /// Read the tables' outlines; `find` gives the place of a table in `d`.
    pub fn read(d: &[u8], find: impl Fn(&Tag) -> Option<Range<usize>>) -> Tables {
        let mut work = MAX_DIGEST_WORK;
        Tables {
            gsub: find(b"GSUB").and_then(|r| Layout::read(d, r, 7, &mut work)),
            gpos: find(b"GPOS").and_then(|r| Layout::read(d, r, 9, &mut work)),
            gdef: find(b"GDEF")
                .and_then(|r| Gdef::read(d, r))
                .unwrap_or_default(),
        }
    }
}

impl Gdef {
    fn read(d: &[u8], range: Range<usize>) -> Option<Gdef> {
        let t = d.get(range.clone())?;
        let version = u32_at(t, 0)?;
        let at = |o| follow(t, 0, o).unwrap_or(0);
        Some(Gdef {
            classes: at(4),
            mark_classes: at(10),
            mark_sets: if version >= 0x10002 { at(12) } else { 0 },
            variations: if version >= 0x10003 {
                u32_at(t, 14)? as usize
            } else {
                0
            },
            range,
        })
    }

    /// The font's class for glyph `g`, and its mark attachment class.
    pub fn props(&self, d: &[u8], g: u16) -> (u8, u8) {
        let Some(t) = d.get(self.range.clone()) else {
            return (0, 0);
        };
        match class(t, self.classes, g) {
            1 => (BASE, 0),
            2 => (LIGATURE, 0),
            3 if self.mark_classes != 0 => (MARK, class(t, self.mark_classes, g) as u8),
            3 => (MARK, 0),
            _ => (0, 0),
        }
    }

    fn in_mark_set(&self, d: &[u8], set: u16, g: u16) -> bool {
        let o = self.mark_sets;
        let find = || {
            let t = d.get(self.range.clone())?;
            if o == 0 || set >= u16_at(t, o + 2)? {
                return None;
            }
            coverage(t, o + u32_at(t, o + 4 + 4 * set as usize)? as usize, g)
        };
        find().is_some()
    }

    /// How many regions the device table at `o` of `t` depends on.
    fn regions(&self, d: &[u8], t: &[u8], o: usize) -> Option<usize> {
        let store = d.get(self.range.clone())?.get(self.variations..)?;
        let data = u32_at(store, 8 + 4 * u16_at(t, o)? as usize)? as usize;
        Some(u16_at(store, data + 4)? as usize)
    }

    /// The change that a device table at `o` of `t` makes, in font units.
    fn delta(&self, d: &[u8], t: &[u8], o: usize, coords: &[f32]) -> Option<f32> {
        if coords.is_empty() || self.variations == 0 || u16_at(t, o + 4)? != 0x8000 {
            return None; // or a table for hinted sizes
        }
        let store = d.get(self.range.clone())?.get(self.variations..)?;
        let (outer, inner) = (u16_at(t, o)?, u16_at(t, o + 2)?);
        variation::item_delta(store, outer as usize, inner as usize, coords)
    }
}

impl Layout {
    fn read(d: &[u8], range: Range<usize>, extension: u16, work: &mut usize) -> Option<Layout> {
        let t = d.get(range.clone())?;
        let list = u16_at(t, 8)? as usize;
        let mut lookups = Vec::new();
        let mut left = MAX_SUBTABLES;
        for i in 0..u16_at(t, list)? as usize {
            let l = Lookup::read(t, list, i, extension, &mut left, work);
            lookups.push(l.unwrap_or(Lookup {
                kind: 0,
                flags: 0,
                mark_set: 0,
                digest: Digest::default(),
                subtables: Vec::new(),
            }));
            if left == 0 {
                break;
            }
        }
        Some(Layout { range, lookups })
    }

    /// The offset of the language system for the first of `scripts` that
    /// the font has (else its default script), and which one it was.
    pub fn find_script(&self, d: &[u8], scripts: &[Tag], lang: Option<Tag>) -> (usize, Tag) {
        let find = |script: &Tag| {
            let t = d.get(self.range.clone())?;
            let list = u16_at(t, 4)? as usize;
            let s = list + find_record(t, list, script)?;
            let lang = lang.and_then(|l| find_record(t, s + 2, &l));
            match lang {
                Some(o) => Some(s + o),
                None => follow(t, s, s),
            }
        };
        let found = |s: &Tag| find(s).map(|o| (o, *s));
        scripts
            .iter()
            .chain([b"DFLT", b"dflt", b"latn"])
            .find_map(found)
            .unwrap_or((0, *b"DFLT"))
    }

    /// Add to `out` the lookups of feature `tag` in the language system at
    /// `langsys`; false when it has none such. A `None` tag is the feature
    /// that is always on.
    pub fn feature(
        &self,
        d: &[u8],
        langsys: usize,
        tag: Option<&Tag>,
        coords: &[f32],
        out: &mut Vec<u16>,
    ) -> bool {
        let mut find = || {
            let t = d.get(self.range.clone())?;
            if langsys == 0 {
                return None;
            }
            let list = u16_at(t, 6)? as usize;
            let index = match tag {
                None => u16_at(t, langsys + 2).filter(|&i| i != 0xFFFF)?,
                Some(tag) => (0..u16_at(t, langsys + 4)? as usize).find_map(|i| {
                    let f = u16_at(t, langsys + 6 + 2 * i)?;
                    let rec = list + 2 + 6 * f as usize;
                    (t.get(rec..rec + 4)? == tag).then_some(f)
                })?,
            };
            if index >= u16_at(t, list)? {
                return None;
            }
            let feature = match self.varied_feature(t, index, coords) {
                Some(f) => f,
                None => follow(t, list, list + 2 + 6 * index as usize + 4)?,
            };
            for i in 0..u16_at(t, feature + 2)? as usize {
                let l = u16_at(t, feature + 4 + 2 * i)?;
                if (l as usize) < self.lookups.len() {
                    out.push(l);
                }
            }
            Some(())
        };
        find().is_some()
    }

    /// Would lookup `index` change exactly the glyphs `gids`? What script
    /// shapers ask to learn how a font treats a consonant.
    pub fn would_change(
        &self,
        d: &[u8],
        index: u16,
        gids: &[u16],
        in_context: bool,
        ops: &mut usize,
    ) -> bool {
        let (Some(t), Some(l)) = (d.get(self.range.clone()), self.lookups.get(index as usize))
        else {
            return false;
        };
        let Some(&first) = gids.first() else {
            return false;
        };
        l.subtables.iter().any(|s| {
            *ops = ops.saturating_sub(1);
            s.digest.may_have(first)
                && would_change(t, l.kind, s.at, gids, in_context, ops).unwrap_or(false)
        })
    }

    /// What replaces feature `index` at the place of `coords` in a
    /// variable font's design space.
    fn varied_feature(&self, t: &[u8], index: u16, coords: &[f32]) -> Option<usize> {
        if coords.is_empty() || u32_at(t, 0)? < 0x10001 {
            return None;
        }
        let v = match u32_at(t, 10)? as usize {
            0 => return None,
            v => v,
        };
        let holds = |set: usize| {
            for i in 0..u16_at(t, set)? as usize {
                let c = set + u32_at(t, set + 2 + 4 * i)? as usize;
                let at = coords.get(u16_at(t, c + 2)? as usize)?;
                let (lo, hi) = (i16_at(t, c + 4)? as f32, i16_at(t, c + 6)? as f32);
                if u16_at(t, c)? != 1 || !(lo..=hi).contains(&(at * 16384.0).round()) {
                    return None;
                }
            }
            Some(())
        };
        // the first set of conditions that hold wins
        let rec = (0..(u32_at(t, v + 4)? as usize).min(1 << 12))
            .map(|i| v + 8 + 8 * i)
            .find(|&rec| match u32_at(t, rec) {
                Some(0) => true,
                Some(set) => holds(v + set as usize).is_some(),
                None => false,
            })?;
        let sub = match u32_at(t, rec + 4)? as usize {
            0 => return None,
            o => v + o,
        };
        (0..u16_at(t, sub + 4)? as usize).find_map(|i| {
            let r = sub + 6 + 6 * i;
            (u16_at(t, r)? == index).then_some(sub + u32_at(t, r + 2)? as usize)
        })
    }
}

/// The offset stored for `tag` in the list of (tag, offset) records at `o`.
fn find_record(t: &[u8], o: usize, tag: &Tag) -> Option<usize> {
    (0..u16_at(t, o)? as usize).find_map(|i| {
        let rec = o + 2 + 6 * i;
        if t.get(rec..rec + 4)? != tag {
            return None;
        }
        u16_at(t, rec + 4).map(usize::from).filter(|&o| o != 0)
    })
}

impl Lookup {
    fn read(
        t: &[u8],
        list: usize,
        i: usize,
        extension: u16,
        left: &mut usize,
        work: &mut usize,
    ) -> Option<Lookup> {
        let o = follow(t, list, list + 2 + 2 * i)?;
        let mut kind = u16_at(t, o)?;
        let flags = u16_at(t, o + 2)?;
        let count = u16_at(t, o + 4)? as usize;
        let mut l = Lookup {
            kind: 0,
            flags,
            mark_set: u16_at(t, o + 6 + 2 * count).unwrap_or(0),
            digest: Digest::default(),
            subtables: Vec::new(),
        };
        for s in 0..count.min(*left) {
            let Some(mut at) = follow(t, o, o + 6 + 2 * s) else {
                continue;
            };
            let mut sub_kind = u16_at(t, o)?;
            if sub_kind == extension {
                let (Some(k), Some(far)) = (u16_at(t, at + 2), u32_at(t, at + 4)) else {
                    continue;
                };
                (sub_kind, at) = (k, at + far as usize);
            }
            if l.subtables.is_empty() {
                kind = sub_kind;
            } else if kind != sub_kind {
                continue;
            }
            // the first glyph's coverage is in the third format's list for
            // contextual lookups, else always second
            let chain = if extension == 7 { 6 } else { 8 };
            let cov = match u16_at(t, at) {
                Some(3) if kind == chain - 1 => follow(t, at, at + 6),
                Some(3) if kind == chain => {
                    u16_at(t, at + 2).and_then(|back| follow(t, at, at + 6 + 2 * back as usize))
                }
                _ => follow(t, at, at + 2),
            };
            let Some(digest) = cov.and_then(|c| coverage_digest(t, c, work)) else {
                continue;
            };
            l.digest.union(&digest);
            l.subtables.push(Subtable { at, digest });
        }
        *left -= count.min(*left);
        l.kind = kind;
        Some(l)
    }
}

/// A lookup to apply, and how.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Step {
    pub lookup: u16,
    pub mask: u32,
    /// The feature's value: which alternate to take.
    pub value: u16,
    /// Leave it to the font to handle ZWNJ and ZWJ.
    pub manual_zwnj: bool,
    pub manual_zwj: bool,
    /// Match inside one syllable only.
    pub per_syllable: bool,
}

/// What a rule wants of a glyph.
enum Match {
    Any,
    Glyph(u16),
    Class(usize, u16),
    Coverage(usize),
}

impl Match {
    fn accepts(&self, t: &[u8], g: u16) -> bool {
        match *self {
            Match::Any => true,
            Match::Glyph(v) => v == g,
            Match::Class(o, c) => class(t, o, g) == c,
            Match::Coverage(o) => coverage(t, o, g).is_some(),
        }
    }
}

/// What the 16-bit values in a rule's sequence are.
#[derive(Clone, Copy)]
enum Values {
    Glyphs,
    /// Of the class definition at this offset.
    Classes(usize),
    /// Offsets of coverage tables from here.
    Coverages(usize),
}

impl Values {
    fn at(self, t: &[u8], o: usize) -> Option<Match> {
        let v = u16_at(t, o)?;
        Some(match self {
            Values::Glyphs => Match::Glyph(v),
            Values::Classes(def) => Match::Class(def, v),
            Values::Coverages(base) => Match::Coverage(base + v as usize),
        })
    }
}

/// The rules of a contextual subtable that start with some glyph.
struct ContextRules {
    /// Offset of the rule set, or of the only rule in format 3.
    set: usize,
    count: usize,
    chained: bool,
    single: bool,
    back: Values,
    input: Values,
    look: Values,
}

/// Offsets and lengths of a rule's sequences. `input` leaves out the
/// first glyph but counts it.
struct Rule {
    back: (usize, usize),
    input: (usize, usize),
    look: (usize, usize),
    records: (usize, usize),
}

impl ContextRules {
    fn find(t: &[u8], o: usize, format: u16, chained: bool, g: u16) -> Option<ContextRules> {
        let mut r = ContextRules {
            set: 0,
            count: 1,
            chained,
            single: format == 3,
            back: Values::Glyphs,
            input: Values::Glyphs,
            look: Values::Glyphs,
        };
        match format {
            1 => {
                let i = coverage(t, o + u16_at(t, o + 2)? as usize, g)? as usize;
                r.set = follow(t, o, o + 6 + 2 * i)?;
                r.count = u16_at(t, r.set)? as usize;
            }
            2 => {
                coverage(t, o + u16_at(t, o + 2)? as usize, g)?;
                let def = |i: usize| Some(o + u16_at(t, o + 4 + 2 * i)? as usize);
                let (input, sets) = if chained {
                    r.back = Values::Classes(def(0)?);
                    r.look = Values::Classes(def(2)?);
                    (def(1)?, o + 10)
                } else {
                    (def(0)?, o + 6)
                };
                r.input = Values::Classes(input);
                let c = class(t, input, g);
                if c >= u16_at(t, sets)? {
                    return None;
                }
                r.set = follow(t, o, sets + 2 + 2 * c as usize)?;
                r.count = u16_at(t, r.set)? as usize;
            }
            3 => {
                let all = Values::Coverages(o);
                (r.back, r.input, r.look) = (all, all, all);
                r.set = o + 2;
                // the first glyph
                let first = if chained {
                    o + 6 + 2 * u16_at(t, o + 2)? as usize
                } else {
                    o + 6
                };
                coverage(t, o + u16_at(t, first)? as usize, g)?;
            }
            _ => return None,
        }
        Some(r)
    }

    fn rule(&self, t: &[u8], i: usize) -> Option<Rule> {
        let mut at = if self.single {
            self.set
        } else {
            follow(t, self.set, self.set + 2 + 2 * i)?
        };
        // format 3 lists the first glyph's coverage too
        let first = self.single as usize;
        let count = |at: &mut usize| {
            *at += 2;
            u16_at(t, *at - 2).map(usize::from)
        };
        let list = |at: &mut usize, n: usize| {
            let start = *at;
            *at += 2 * n;
            start
        };
        if !self.chained {
            let input = count(&mut at)?;
            let records = count(&mut at)?;
            let start = list(&mut at, (input + first).checked_sub(1)?);
            return Some(Rule {
                back: (0, 0),
                input: (start + 2 * first, input),
                look: (0, 0),
                records: (at, records),
            });
        }
        let n = count(&mut at)?;
        let back = (list(&mut at, n), n);
        let n = count(&mut at)?;
        let input = (list(&mut at, (n + first).checked_sub(1)?) + 2 * first, n);
        let n = count(&mut at)?;
        let look = (list(&mut at, n), n);
        let n = count(&mut at)?;
        Some(Rule {
            back,
            input,
            look,
            records: (at, n),
        })
    }
}

/// [`Layout::would_change`] for one subtable.
fn would_change(
    t: &[u8],
    kind: u16,
    o: usize,
    gids: &[u16],
    in_context: bool,
    ops: &mut usize,
) -> Option<bool> {
    let n = gids.len();
    let mut work = || {
        *ops = ops.saturating_sub(1);
        *ops > 0
    };
    let format = u16_at(t, o)?;
    let same = |m: &Match, g: u16| m.accepts(t, g);
    Some(match kind {
        1..=3 | 8 => n == 1 && coverage(t, o + u16_at(t, o + 2)? as usize, gids[0]).is_some(),
        4 => {
            let i = coverage(t, o + u16_at(t, o + 2)? as usize, gids[0])? as usize;
            let set = follow(t, o, o + 6 + 2 * i)?;
            (0..u16_at(t, set)? as usize)
                .take_while(|_| work())
                .any(|j| {
                    let fits = || {
                        let lig = follow(t, set, set + 2 + 2 * j)?;
                        let count = u16_at(t, lig + 2)? as usize;
                        let rest = |k: usize| u16_at(t, lig + 2 + 2 * k) == Some(gids[k]);
                        Some(count == n && (1..n).all(rest))
                    };
                    fits() == Some(true)
                })
        }
        5 | 6 if n <= MAX_CONTEXT => {
            let chained = kind == 6;
            let mut hit = false;
            let set = ContextRules::find(t, o, format, chained, gids[0])?;
            for i in (0..set.count).take_while(|_| work()) {
                let Some(r) = set.rule(t, i) else { continue };
                let bare = r.back.1 == 0 && r.look.1 == 0;
                hit |= r.input.1 == n
                    && (in_context || bare)
                    && (1..n).all(|k| {
                        let m = set.input.at(t, r.input.0 + 2 * (k - 1));
                        m.is_some_and(|m| same(&m, gids[k]))
                    });
            }
            hit
        }
        _ => false,
    })
}

/// Applies lookups to a buffer.
pub(crate) struct Applier<'a> {
    /// The font file, and the layout table within it.
    d: &'a [u8],
    t: &'a [u8],
    layout: &'a Layout,
    gdef: &'a Gdef,
    coords: &'a [f32],
    rtl: bool,
    pub buf: &'a mut Vec<Glyph>,
    /// Empty while substituting.
    pub pos: &'a mut Vec<Position>,
    /// Work left for this buffer.
    ops: &'a mut usize,
    max_len: usize,
    lig_id: u8,
    // the lookup at work
    flags: u16,
    mark_set: u16,
    step: Step,
    syllable: u8,
    depth: u32,
}

/// The work a buffer of `len` glyphs may take.
pub(crate) fn budget(len: usize) -> usize {
    (len * 1024).max(1 << 16)
}

impl<'a> Applier<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        d: &'a [u8],
        layout: &'a Layout,
        gdef: &'a Gdef,
        coords: &'a [f32],
        rtl: bool,
        buf: &'a mut Vec<Glyph>,
        pos: &'a mut Vec<Position>,
        ops: &'a mut usize,
    ) -> Applier<'a> {
        Applier {
            d,
            t: d.get(layout.range.clone()).unwrap_or_default(),
            layout,
            gdef,
            coords,
            rtl,
            max_len: (buf.len() * 64).max(1024),
            lig_id: buf.iter().map(|g| g.lig_id).max().unwrap_or(0),
            buf,
            pos,
            ops,
            flags: 0,
            mark_set: 0,
            step: Step {
                lookup: 0,
                mask: GLOBAL,
                value: 1,
                manual_zwnj: false,
                manual_zwj: false,
                per_syllable: false,
            },
            syllable: 0,
            depth: 0,
        }
    }

    pub fn run(&mut self, steps: &[Step]) {
        let digest = |buf: &[Glyph]| {
            let mut d = Digest::default();
            for g in buf {
                d.add(g.gid, g.gid);
            }
            d
        };
        let mut have = digest(self.buf);
        for s in steps {
            let Some(l) = self.layout.lookups.get(s.lookup as usize) else {
                continue;
            };
            if l.digest.meets(&have) && self.lookup(s, l) {
                have = digest(self.buf);
            }
        }
    }

    /// Apply one lookup to the whole buffer; false if it changed nothing.
    fn lookup(&mut self, s: &Step, l: &Lookup) -> bool {
        self.step = *s;
        self.flags = l.flags;
        self.mark_set = l.mark_set;
        let mut any = false;
        let fits = |a: &Self, i: usize| {
            let g = &a.buf[i];
            l.digest.may_have(g.gid) && g.mask & s.mask != 0 && !a.ignored(g)
        };
        if self.pos.is_empty() && l.kind == 8 {
            for i in (0..self.buf.len()).rev() {
                if fits(self, i) {
                    any |= self.apply(l, i).is_some();
                }
            }
            return any;
        }
        let mut i = 0;
        while i < self.buf.len() && *self.ops > 0 {
            let next = if fits(self, i) {
                self.apply(l, i)
            } else {
                None
            };
            any |= next.is_some();
            i = next.unwrap_or(i + 1);
        }
        any
    }

    /// Does the lookup at work skip such glyphs?
    fn ignored(&self, g: &Glyph) -> bool {
        if (g.props as u16) & self.flags & IGNORE_FLAGS != 0 {
            return true;
        }
        if !g.is_mark() {
            return false;
        }
        if self.flags & USE_MARK_SET != 0 {
            return !self.gdef.in_mark_set(self.d, self.mark_set, g.gid);
        }
        self.flags & MARK_ATTACHMENT != 0 && self.flags >> 8 != g.mark_class as u16
    }

    /// Whether glyph `i` is the one looked for; `None`: look further.
    fn step_to(&mut self, i: usize, context: bool, want: &Match) -> Option<bool> {
        if *self.ops == 0 {
            return Some(false);
        }
        *self.ops -= 1;
        let g = &self.buf[i];
        if self.ignored(g) {
            return None;
        }
        let positioning = !self.pos.is_empty();
        // joiners and other invisible characters do not get in the way
        let skip = g.kind & IGNORABLE != 0
            && (positioning || g.kind & HIDDEN == 0)
            && g.props & SUBSTITUTED == 0
            && (positioning || g.kind & ZWNJ == 0 || (context && !self.step.manual_zwnj))
            && (g.kind & ZWJ == 0 || context || !self.step.manual_zwj);
        let fits = (context || g.mask & self.step.mask != 0)
            && (self.syllable == 0 || g.syllable == self.syllable);
        match want {
            Match::Any if fits && !skip => Some(true),
            Match::Any if fits => None,
            _ if fits && want.accepts(self.t, g.gid) => Some(true),
            _ if skip => None,
            _ => Some(false),
        }
    }

    fn next(&mut self, i: usize, context: bool, want: &Match) -> Option<usize> {
        let mut j = i + 1;
        while j < self.buf.len() {
            match self.step_to(j, context, want) {
                Some(true) => return Some(j),
                Some(false) => return None,
                None => j += 1,
            }
        }
        None
    }

    fn prev(&mut self, i: usize, context: bool, want: &Match) -> Option<usize> {
        for j in (0..i).rev() {
            match self.step_to(j, context, want) {
                Some(true) => return Some(j),
                Some(false) => return None,
                None => {}
            }
        }
        None
    }

    /// Apply `l` at glyph `i`; returns where to go on.
    fn apply(&mut self, l: &Lookup, i: usize) -> Option<usize> {
        self.syllable = if self.step.per_syllable {
            self.buf[i].syllable
        } else {
            0
        };
        let g = self.buf[i].gid;
        for s in &l.subtables {
            if *self.ops == 0 {
                return None;
            }
            *self.ops -= 1;
            if !s.digest.may_have(g) {
                continue;
            }
            let done = if self.pos.is_empty() {
                self.substitute(l.kind, s.at, i, g)
            } else {
                self.position(l.kind, s.at, i, g)
            };
            if done.is_some() {
                return done;
            }
        }
        None
    }

    fn u16(&self, o: usize) -> Option<u16> {
        u16_at(self.t, o)
    }

    /// The index of `g` in the coverage table that a subtable names second.
    fn covered(&self, o: usize, g: u16) -> Option<usize> {
        coverage(self.t, o + self.u16(o + 2)? as usize, g).map(usize::from)
    }

    // ---- GSUB ----

    /// Put `gid` in the place of glyph `i`. `guess` is its class in a font
    /// that does not say.
    fn replace(&mut self, i: usize, gid: u16, guess: u8) {
        let g = &mut self.buf[i];
        g.gid = gid;
        g.props |= SUBSTITUTED;
        let kept = g.props & (SUBSTITUTED | LIGATED | MULTIPLIED);
        if self.gdef.classes != 0 {
            let (class, mark_class) = self.gdef.props(self.d, gid);
            g.props = kept | class;
            g.mark_class = mark_class;
        } else if guess != 0 {
            g.props = kept | guess;
        }
    }

    fn substitute(&mut self, kind: u16, o: usize, i: usize, g: u16) -> Option<usize> {
        let format = self.u16(o)?;
        match kind {
            1 => {
                let k = self.covered(o, g)?;
                let to = match format {
                    1 => g.wrapping_add(self.u16(o + 4)?),
                    2 if k < self.u16(o + 4)? as usize => self.u16(o + 6 + 2 * k)?,
                    _ => return None,
                };
                self.replace(i, to, 0);
                Some(i + 1)
            }
            2 => {
                let k = self.covered(o, g)?;
                let seq = follow(self.t, o, o + 6 + 2 * k)?;
                self.multiply(i, seq)
            }
            3 => {
                let k = self.covered(o, g)?;
                let set = follow(self.t, o, o + 6 + 2 * k)?;
                let n = self.step.value.checked_sub(1)?;
                if n >= self.u16(set)? {
                    return None;
                }
                let to = self.u16(set + 2 + 2 * n as usize)?;
                self.replace(i, to, 0);
                Some(i + 1)
            }
            4 => {
                let k = self.covered(o, g)?;
                let set = follow(self.t, o, o + 6 + 2 * k)?;
                self.ligate(i, set)
            }
            5 => self.context(o, i, g, false),
            6 => self.context(o, i, g, true),
            8 => self.reverse_chain(o, i, g),
            _ => None,
        }
    }

    /// One glyph becomes several, or none.
    fn multiply(&mut self, i: usize, seq: usize) -> Option<usize> {
        let n = self.u16(seq)? as usize;
        let to: Option<Vec<u16>> = (0..n).map(|k| self.u16(seq + 2 + 2 * k)).collect();
        let to = to?;
        match n {
            0 => {
                self.buf.remove(i);
                return Some(i);
            }
            1 => {
                self.replace(i, to[0], 0);
                return Some(i + 1);
            }
            _ if self.buf.len() + n > self.max_len => {
                *self.ops = 0;
                return None;
            }
            _ => {}
        }
        let from = self.buf[i];
        self.buf.splice(i..=i, std::iter::repeat_n(from, n));
        let guess = if from.is_ligature() { BASE } else { 0 };
        for (k, gid) in to.into_iter().enumerate() {
            let g = &mut self.buf[i + k];
            // a mark on a ligature stays with it
            if g.lig_id == 0 {
                g.lig_comp = k.min(255) as u8;
                g.lig_num = 0;
            }
            g.props |= MULTIPLIED;
            self.replace(i + k, gid, guess);
        }
        Some(i + n)
    }

    /// Find the ligature of the set at `set` that starts at glyph `i`.
    fn ligate(&mut self, i: usize, set: usize) -> Option<usize> {
        for k in 0..self.u16(set)? as usize {
            let Some(lig) = follow(self.t, set, set + 2 + 2 * k) else {
                continue;
            };
            let (gid, count) = (self.u16(lig)?, self.u16(lig + 2)? as usize);
            if count == 1 {
                self.replace(i, gid, 0);
                return Some(i + 1);
            }
            let Some(m) = self.match_input(i, (lig + 4, count), Values::Glyphs) else {
                continue;
            };
            self.make_ligature(&m, gid);
            return Some(m.at[0] + 1 + self.between(&m));
        }
        None
    }

    /// Glyphs (marks) skipped inside a match.
    fn between(&self, m: &Matched) -> usize {
        m.at[m.count - 1] - m.at[0] + 1 - m.count
    }

    /// Match the input of a rule from glyph `i` on; `(o, count)` is where
    /// the values after the first are, and the length with the first.
    fn match_input(&mut self, i: usize, (o, count): (usize, usize), v: Values) -> Option<Matched> {
        if count == 0 || count > MAX_CONTEXT || *self.ops == 0 {
            return None;
        }
        *self.ops -= 1;
        let mut m = Matched {
            at: [i; MAX_CONTEXT],
            count,
            components: self.buf[i].components() as usize,
        };
        let first = self.buf[i];
        let first_comp = if first.lig_num > 0 { 0 } else { first.lig_comp };
        let mut on_ignored_base = None;
        for k in 1..count {
            let want = v.at(self.t, o + 2 * (k - 1))?;
            let j = self.next(m.at[k - 1], false, &want)?;
            m.at[k] = j;
            let g = self.buf[j];
            let comp = if g.lig_num > 0 { 0 } else { g.lig_comp };
            if first.lig_id != 0 && first_comp != 0 {
                // on a component of a ligature: the rest must be too,
                // unless the ligature itself is ignored
                if (first.lig_id, first_comp) != (g.lig_id, comp) {
                    let ignored = *on_ignored_base.get_or_insert_with(|| {
                        let base = self.buf[..i]
                            .iter()
                            .rev()
                            .take_while(|b| b.lig_id == first.lig_id)
                            .find(|b| b.lig_num > 0 || b.lig_comp == 0);
                        base.is_some_and(|b| self.ignored(b))
                    });
                    if !ignored {
                        return None;
                    }
                }
            } else if g.lig_id != 0 && comp != 0 && g.lig_id != first.lig_id {
                return None;
            }
            m.components += g.components() as usize;
        }
        Some(m)
    }

    fn make_ligature(&mut self, m: &Matched, gid: u16) {
        let at = &m.at[..m.count];
        let start = at[0];
        let cluster = self.buf[start..=at[m.count - 1]]
            .iter()
            .map(|g| g.cluster)
            .min()
            .unwrap_or(0);
        let last_cluster = self.buf[at[m.count - 1]].cluster;
        let rest_are_marks = at[1..].iter().all(|&i| self.buf[i].is_mark());
        let first = self.buf[start];
        let of_marks = first.is_mark() && rest_are_marks;
        let is_ligature = !(of_marks || first.props & BASE != 0 && rest_are_marks);
        let mut id = 0;
        if is_ligature {
            self.lig_id = self.lig_id.wrapping_add(1).max(1);
            id = self.lig_id;
        }
        let mut last_id = first.lig_id;
        let mut last_n = first.components();
        let mut so_far = last_n;
        let g = &mut self.buf[start];
        if is_ligature {
            g.lig_id = id;
            g.lig_comp = 0;
            g.lig_num = m.components.min(255) as u8;
        }
        g.props = (g.props | LIGATED) & !MULTIPLIED;
        self.replace(start, gid, if is_ligature { LIGATURE } else { 0 });
        // marks between the components go on the right one
        let mut out = start + 1;
        let mut k = 1;
        for i in start + 1..=at[m.count - 1] {
            if k < m.count && at[k] == i {
                last_id = self.buf[i].lig_id;
                last_n = self.buf[i].components();
                so_far = so_far.saturating_add(last_n);
                k += 1;
                continue;
            }
            let mut g = self.buf[i];
            if is_ligature {
                let comp = if g.lig_comp == 0 { last_n } else { g.lig_comp };
                g.lig_id = id;
                g.lig_comp = so_far - last_n + comp.min(last_n);
                g.lig_num = 0;
            }
            self.buf[out] = g;
            out += 1;
        }
        self.buf.drain(out..=at[m.count - 1]);
        if !of_marks && last_id != 0 {
            for g in &mut self.buf[out..] {
                if g.lig_id != last_id || g.lig_comp == 0 {
                    break;
                }
                g.lig_id = id;
                g.lig_comp = so_far - last_n + g.lig_comp.min(last_n);
            }
        }
        // and what followed in the last one's cluster is in this one too
        let same = |g: &&Glyph| g.cluster == last_cluster;
        let end = out + self.buf[out..].iter().take_while(same).count();
        for g in &mut self.buf[start..end] {
            g.cluster = cluster;
        }
    }

    fn reverse_chain(&mut self, o: usize, i: usize, g: u16) -> Option<usize> {
        if self.depth > 0 {
            return None;
        }
        let k = self.covered(o, g)?;
        let back = self.u16(o + 4)? as usize;
        let look_at = o + 6 + 2 * back;
        let look = self.u16(look_at)? as usize;
        let subs = look_at + 2 + 2 * look;
        if k >= self.u16(subs)? as usize {
            return None;
        }
        let cov = Values::Coverages(o);
        self.match_back(i, (o + 6, back), cov)?;
        self.match_ahead(i, (look_at + 2, look), cov)?;
        let to = self.u16(subs + 2 + 2 * k)?;
        self.replace(i, to, 0);
        Some(i)
    }

    // ---- contexts ----

    fn match_back(&mut self, mut i: usize, (o, n): (usize, usize), v: Values) -> Option<()> {
        for k in 0..n {
            let want = v.at(self.t, o + 2 * k)?;
            i = self.prev(i, true, &want)?;
        }
        Some(())
    }

    fn match_ahead(&mut self, mut i: usize, (o, n): (usize, usize), v: Values) -> Option<()> {
        for k in 0..n {
            let want = v.at(self.t, o + 2 * k)?;
            i = self.next(i, true, &want)?;
        }
        Some(())
    }

    fn context(&mut self, o: usize, i: usize, g: u16, chained: bool) -> Option<usize> {
        let set = ContextRules::find(self.t, o, self.u16(o)?, chained, g)?;
        for k in 0..set.count {
            let Some(r) = set.rule(self.t, k) else {
                continue;
            };
            let Some(m) = self.match_input(i, r.input, set.input) else {
                if *self.ops == 0 {
                    return None;
                }
                continue;
            };
            let last = m.at[m.count - 1];
            if self.match_back(i, r.back, set.back).is_some()
                && self.match_ahead(last, r.look, set.look).is_some()
            {
                return Some(self.apply_records(m, r.records));
            }
        }
        None
    }

    /// Apply the lookups that a rule names to the glyphs it matched.
    fn apply_records(&mut self, mut m: Matched, (o, n): (usize, usize)) -> usize {
        let mut end = m.at[m.count - 1] + 1;
        let layout = self.layout;
        for k in 0..n {
            let (Some(at), Some(index)) = (self.u16(o + 4 * k), self.u16(o + 4 * k + 2)) else {
                break;
            };
            let at = at as usize;
            if at >= m.count || m.at[at] >= self.buf.len() {
                continue;
            }
            let Some(l) = layout.lookups.get(index as usize) else {
                continue;
            };
            let before = self.buf.len();
            if !self.nested(l, m.at[at]) || *self.ops == 0 {
                continue;
            }
            let mut delta = self.buf.len() as isize - before as isize;
            if delta == 0 {
                continue;
            }
            // the matched glyphs have moved
            let new_end = end as isize + delta;
            if new_end < m.at[at] as isize {
                delta += m.at[at] as isize - new_end;
                end = m.at[at];
            } else {
                end = new_end as usize;
            }
            let mut next = at + 1;
            if delta > 0 {
                if m.count + delta as usize > MAX_CONTEXT {
                    break;
                }
            } else {
                delta = delta.max(next as isize - m.count as isize);
                next = (next as isize - delta) as usize;
            }
            let to = (next as isize + delta) as usize;
            m.at.copy_within(next..m.count, to);
            let count = (m.count as isize + delta) as usize;
            for j in at + 1..to {
                m.at[j] = m.at[j - 1] + 1;
            }
            for j in to..count {
                m.at[j] = (m.at[j] as isize + delta).max(0) as usize;
            }
            m.count = count;
        }
        end.min(self.buf.len())
    }

    fn nested(&mut self, l: &Lookup, i: usize) -> bool {
        if self.depth >= MAX_DEPTH || *self.ops == 0 {
            return false;
        }
        let saved = (self.flags, self.mark_set, self.syllable);
        (self.flags, self.mark_set) = (l.flags, l.mark_set);
        self.depth += 1;
        let done = self.apply(l, i).is_some();
        self.depth -= 1;
        (self.flags, self.mark_set, self.syllable) = saved;
        done
    }

    // ---- GPOS ----

    fn position(&mut self, kind: u16, o: usize, i: usize, g: u16) -> Option<usize> {
        match kind {
            1 => {
                let k = self.covered(o, g)?;
                let format = self.u16(o + 4)?;
                let at = match self.u16(o)? {
                    1 => o + 6,
                    2 if k < self.u16(o + 6)? as usize => o + 8 + k * value_len(format),
                    _ => return None,
                };
                self.adjust(i, o, at, format);
                Some(i + 1)
            }
            2 => self.pair(o, i, g),
            3 => self.cursive(o, i, g),
            4 => {
                self.covered(o, g)?;
                let bases = o + self.u16(o + 4)? as usize;
                let base = self.mark_base(i, Some(bases))?;
                self.attach(o, i, base, None)
            }
            5 => {
                self.covered(o, g)?;
                let base = self.mark_base(i, None)?;
                let (lig, mark) = (&self.buf[base], &self.buf[i]);
                let same = lig.lig_id != 0 && lig.lig_id == mark.lig_id;
                let comp = if same && mark.lig_num == 0 {
                    mark.lig_comp
                } else {
                    0
                };
                self.attach(o, i, base, Some(comp))
            }
            6 => {
                self.covered(o, g)?;
                let flags = self.flags;
                self.flags &= !IGNORE_FLAGS;
                let j = self.prev(i, false, &Match::Any);
                self.flags = flags;
                let j = j?;
                let (a, b) = (self.buf[i], self.buf[j]);
                let comp = |g: &Glyph| if g.lig_num > 0 { 0 } else { g.lig_comp };
                let (ca, cb) = (comp(&a), comp(&b));
                let related = if a.lig_id == b.lig_id {
                    a.lig_id == 0 || ca == cb
                } else {
                    (a.lig_id != 0 && ca == 0) || (b.lig_id != 0 && cb == 0)
                };
                if !b.is_mark() || !related {
                    return None;
                }
                self.attach(o, i, j, None)
            }
            7 => self.context(o, i, g, false),
            8 => self.context(o, i, g, true),
            _ => None,
        }
    }

    /// The glyph that mark `i` stands on. With `bases` (a coverage table) it
    /// is one of those or the first of the glyphs that one was split into.
    fn mark_base(&mut self, i: usize, bases: Option<usize>) -> Option<usize> {
        for j in (0..i).rev() {
            *self.ops = self.ops.checked_sub(1)?;
            let g = &self.buf[j];
            let hidden = g.kind & IGNORABLE != 0
                && g.props & SUBSTITUTED == 0
                && (g.kind & ZWJ == 0 || !self.step.manual_zwj);
            if g.is_mark() || hidden {
                continue;
            }
            let first =
                bases.is_none() || g.props & MULTIPLIED == 0 || g.lig_comp == 0 || j == 0 || {
                    let p = &self.buf[j - 1];
                    p.is_mark()
                        || p.lig_id != g.lig_id
                        || p.lig_comp as u16 + 1 != g.lig_comp as u16
                };
            if first || bases.is_some_and(|o| coverage(self.t, o, g.gid).is_some()) {
                return Some(j);
            }
        }
        None
    }

    /// A number at `o` plus what the device table named at `device` (of
    /// the table at `base`) adds in a variable font.
    fn value(&mut self, o: usize, base: usize, device: Option<usize>) -> Option<i32> {
        let v = i16_at(self.t, o)? as i32;
        let varied = device
            .filter(|_| !self.coords.is_empty())
            .and_then(|at| follow(self.t, base, at))
            .and_then(|at| {
                // each region of the design space takes its time
                let work = self.gdef.regions(self.d, self.t, at).unwrap_or(0);
                *self.ops = self.ops.saturating_sub(work);
                if *self.ops == 0 {
                    return None;
                }
                self.gdef.delta(self.d, self.t, at, self.coords)
            });
        Some(v + varied.map_or(0, |d| d.round() as i32))
    }

    /// Apply the value record at `at` to glyph `i`.
    fn adjust(&mut self, i: usize, base: usize, at: usize, format: u16) {
        let mut o = at;
        let mut device = at + 2 * (format & 0xF).count_ones() as usize;
        for bit in 0..4 {
            let has_device = format & 0x10 << bit != 0;
            if format & 1 << bit != 0 {
                let v = self.value(o, base, has_device.then_some(device));
                let (v, p) = (v.unwrap_or(0), &mut self.pos[i]);
                match bit {
                    0 => p.x = p.x.saturating_add(v),
                    1 => p.y = p.y.saturating_add(v),
                    2 => p.advance = p.advance.saturating_add(v),
                    _ => {} // vertical text
                }
                o += 2;
            }
            device += 2 * has_device as usize;
        }
    }

    fn pair(&mut self, o: usize, i: usize, g: u16) -> Option<usize> {
        let k = self.covered(o, g)?;
        let j = self.next(i, false, &Match::Any)?;
        let second = self.buf[j].gid;
        let (f1, f2) = (self.u16(o + 4)?, self.u16(o + 6)?);
        let (l1, l2) = (value_len(f1), value_len(f2));
        let (base, at) = match self.u16(o)? {
            1 => {
                let set = follow(self.t, o, o + 10 + 2 * k)?;
                let (mut lo, mut hi) = (0, self.u16(set)? as usize);
                loop {
                    if lo >= hi {
                        return None;
                    }
                    let mid = (lo + hi) / 2;
                    let rec = set + 2 + mid * (2 + l1 + l2);
                    match second.cmp(&self.u16(rec)?) {
                        std::cmp::Ordering::Less => hi = mid,
                        std::cmp::Ordering::Greater => lo = mid + 1,
                        std::cmp::Ordering::Equal => break (set, rec + 2),
                    }
                }
            }
            2 => {
                let c1 = class(self.t, o + self.u16(o + 8)? as usize, g);
                let c2 = class(self.t, o + self.u16(o + 10)? as usize, second);
                let (n1, n2) = (self.u16(o + 12)?, self.u16(o + 14)?);
                if c1 >= n1 || c2 >= n2 {
                    return None;
                }
                let cell = c1 as usize * n2 as usize + c2 as usize;
                (o, o + 16 + cell * (l1 + l2))
            }
            _ => return None,
        };
        self.adjust(i, base, at, f1);
        self.adjust(j, base, at + l1, f2);
        Some(if f2 != 0 { j + 1 } else { j })
    }

    /// The point of the anchor table at `o`.
    fn anchor(&mut self, o: usize) -> Option<(i32, i32)> {
        let varies = self.u16(o)? == 3;
        Some((
            self.value(o + 2, o, varies.then_some(o + 6))?,
            self.value(o + 4, o, varies.then_some(o + 8))?,
        ))
    }

    /// Put mark `i` on glyph `base`; `comp` is the ligature's component it
    /// is on (0: the last) for a mark-to-ligature subtable.
    fn attach(&mut self, o: usize, i: usize, base: usize, comp: Option<u8>) -> Option<usize> {
        let k = self.covered(o, self.buf[i].gid)?;
        let b = coverage(self.t, o + self.u16(o + 4)? as usize, self.buf[base].gid)? as usize;
        let classes = self.u16(o + 6)? as usize;
        let marks = o + self.u16(o + 8)? as usize;
        let mut bases = o + self.u16(o + 10)? as usize;
        if k >= self.u16(marks)? as usize || b >= self.u16(bases)? as usize {
            return None;
        }
        let rec = marks + 2 + 4 * k;
        let class = self.u16(rec)? as usize;
        if class >= classes {
            return None;
        }
        let mark_anchor = marks + self.u16(rec + 2)? as usize;
        let mut row = b;
        if let Some(comp) = comp {
            bases = follow(self.t, bases, bases + 2 + 2 * b)?;
            let n = self.u16(bases)? as usize;
            row = match comp as usize {
                0 => n,
                c => c.min(n),
            }
            .checked_sub(1)?;
        }
        let base_anchor = follow(self.t, bases, bases + 2 + 2 * (row * classes + class))?;
        let (m, b) = (self.anchor(mark_anchor)?, self.anchor(base_anchor)?);
        let p = &mut self.pos[i];
        (p.x, p.y) = (b.0 - m.0, b.1 - m.1);
        p.chain = -i16::try_from(i - base).ok()?;
        p.cursive = false;
        Some(i + 1)
    }

    fn cursive(&mut self, o: usize, j: usize, g: u16) -> Option<usize> {
        let k = self.covered(o, g)?;
        let entry = follow(self.t, o, o + 6 + 4 * k)?;
        let i = self.prev(j, false, &Match::Any)?;
        let k = self.covered(o, self.buf[i].gid)?;
        let exit = follow(self.t, o, o + 6 + 4 * k + 2)?;
        let (exit, entry) = (self.anchor(exit)?, self.anchor(entry)?);
        if self.rtl {
            let d = exit.0 + self.pos[i].x;
            self.pos[i].advance -= d;
            self.pos[i].x -= d;
            self.pos[j].advance = entry.0 + self.pos[j].x;
        } else {
            self.pos[i].advance = exit.0 + self.pos[i].x;
            let d = entry.0 + self.pos[j].x;
            self.pos[j].advance -= d;
            self.pos[j].x -= d;
        }
        let (mut child, mut parent) = (i, j);
        let mut y = entry.1 - exit.1;
        if self.flags & RIGHT_TO_LEFT == 0 {
            (child, parent) = (parent, child);
            y = -y;
        }
        self.turn_chain(child, parent);
        let chain = i16::try_from(parent as isize - child as isize).ok()?;
        let p = &mut self.pos[child];
        (p.chain, p.cursive, p.y) = (chain, true, y);
        let p = &mut self.pos[parent];
        if p.cursive && p.chain == -chain {
            (p.chain, p.y) = (0, 0);
        }
        Some(j + 1)
    }

    /// `child` is to hang on another glyph: turn round the chain it is in.
    fn turn_chain(&mut self, mut child: usize, new_parent: usize) {
        let first = child;
        let (mut chain, mut y) = (self.pos[child].chain, self.pos[child].y);
        if chain == 0 || !self.pos[child].cursive {
            return;
        }
        self.pos[child].chain = 0;
        loop {
            let parent = (child as isize + chain as isize) as usize;
            if parent == new_parent || parent == first || *self.ops == 0 {
                return;
            }
            *self.ops -= 1;
            let Some(p) = self.pos.get_mut(parent) else {
                return;
            };
            let next = (p.chain, p.y, p.cursive);
            (p.chain, p.y, p.cursive) = (-chain, -y, true);
            if next.0 == 0 || !next.2 {
                return;
            }
            (child, chain, y) = (parent, next.0, next.1);
        }
    }
}

struct Matched {
    at: [usize; MAX_CONTEXT],
    count: usize,
    /// Characters in all the matched glyphs.
    components: usize,
}

fn value_len(format: u16) -> usize {
    2 * (format & 0xFF).count_ones() as usize
}

/// Move attached glyphs to the ones they are attached to.
pub(crate) fn finish(pos: &mut [Position], rtl: bool) {
    fn resolve(pos: &mut [Position], i: usize, rtl: bool, depth: u32) {
        let p = pos[i];
        if p.chain == 0 {
            return;
        }
        pos[i].chain = 0;
        let Some(j) = i.checked_add_signed(p.chain as isize) else {
            return;
        };
        if j >= pos.len() || depth > 200 {
            return;
        }
        resolve(pos, j, rtl, depth + 1);
        let to = pos[j];
        if p.cursive {
            pos[i].y = p.y.saturating_add(to.y);
            return;
        }
        let gap: i64 = if j > i {
            0
        } else if rtl {
            pos[j + 1..=i].iter().map(|p| p.advance as i64).sum()
        } else {
            -pos[j..i].iter().map(|p| p.advance as i64).sum::<i64>()
        };
        pos[i].x = (p.x as i64 + to.x as i64 + gap).clamp(-1 << 30, 1 << 30) as i32;
        pos[i].y = p.y.saturating_add(to.y);
    }
    for i in 0..pos.len() {
        resolve(pos, i, rtl, 0);
    }
}
