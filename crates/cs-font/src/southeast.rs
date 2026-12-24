//! Khmer and Burmese syllables, and the order in which fonts expect their
//! letters: what is written before the base goes there. This follows the
//! OpenType specifications for these scripts, and HarfBuzz.

use std::sync::OnceLock;

use crate::otl::{Glyph, Tag, GLOBAL};
use crate::shape::{global, Request};
use crate::syllable::{self, bounds, merge_clusters, rule, Ask, Grammar, Shaper, FIRST_STAGE};
use crate::unicode::decompose;

const RA: u8 = b'R';
/// Puts the consonant after it below.
const STACKER: u8 = b'H';
const LEFT_SIGN: u8 = b'l';
const NOTHING: u8 = 0;

// The second rule of both grammars is a syllable without a base, and the
// third is anything else.
const BROKEN: usize = 1;

// Mask bits of features that only some letters get.
const PREF: u32 = 1 << 5;
const FORMS: u32 = 1 << 6;
const CFAR: u32 = 1 << 7;

pub(crate) struct Khmer {
    /// The font has `cfar`.
    marks_after_ra: bool,
}

impl Khmer {
    pub fn new(has: impl Fn(&Tag) -> bool) -> Khmer {
        Khmer {
            marks_after_ra: has(b"cfar"),
        }
    }

    fn grammar() -> &'static Grammar {
        static GRAMMAR: OnceLock<Grammar> = OnceLock::new();
        GRAMMAR.get_or_init(|| {
            let marks = "((J|Z)*x)*";
            let letter = "(C|R|V)";
            let signs = format!("l?{marks}b?{marks}((J|Z)?a)?{marks}p?");
            let tail = format!("{marks}{signs}{marks}(H{letter})?y*");
            let shifted = format!("{letter}((J|Z)?o)?");
            let rest = format!("o?(H{shifted})*(H|{tail})");
            Grammar::new(&[format!("({shifted}|P|D){rest}"), rest, ".".into()])
        })
    }

    fn reorder(&self, buf: &mut [Glyph], start: usize, end: usize) {
        for g in &mut buf[start + 1..end] {
            g.mask |= FORMS;
        }
        let mut stacked = 0;
        for i in start + 1..end {
            if buf[i].cat == STACKER && stacked <= 2 && i + 1 < end {
                stacked += 1;
                if buf[i + 1].cat == RA {
                    // a ra below is written before the base
                    buf[i].mask |= PREF;
                    buf[i + 1].mask |= PREF;
                    merge_clusters(buf, start, i + 2);
                    buf[start..i + 2].rotate_right(2);
                    if self.marks_after_ra {
                        for g in &mut buf[i + 2..end] {
                            g.mask |= CFAR;
                        }
                    }
                    stacked = 2;
                }
            } else if buf[i].cat == LEFT_SIGN {
                merge_clusters(buf, start, i + 1);
                buf[start..=i].rotate_right(1);
            }
        }
    }
}

impl Shaper for Khmer {
    fn requests(&self) -> Vec<Request> {
        let first = [
            (b"locl", GLOBAL),
            (b"ccmp", GLOBAL),
            (b"pref", PREF),
            (b"blwf", FORMS),
            (b"abvf", FORMS),
            (b"pstf", FORMS),
            (b"cfar", CFAR),
        ];
        let first = first.map(|(tag, mask)| Request {
            mask,
            manual_zwj: mask != GLOBAL,
            manual_zwnj: mask != GLOBAL,
            per_syllable: true,
            ..global(tag, FIRST_STAGE)
        });
        let last = [b"pres", b"abvs", b"blws", b"psts"].map(|tag| Request {
            manual_zwj: true,
            manual_zwnj: true,
            ..global(tag, FIRST_STAGE + 1)
        });
        first.into_iter().chain(last).collect()
    }

    fn before(&self, stage: usize, buf: &mut Vec<Glyph>, ask: &mut Ask) {
        if stage == FIRST_STAGE {
            syllable::find(Khmer::grammar(), buf);
            syllable::complete(buf, ask.font, BROKEN, NOTHING, b'D');
            for (start, end) in bounds(buf) {
                if rule(&buf[start]) <= BROKEN {
                    self.reorder(buf, start, end);
                }
            }
        }
    }

    fn decompose(&self, c: char) -> Option<(char, Option<char>)> {
        match c {
            // vowel signs with a part on the left; fonts draw only the rest
            '\u{17BE}'..='\u{17C0}' | '\u{17C4}' | '\u{17C5}' => Some(('\u{17C1}', Some(c))),
            _ => decompose(c),
        }
    }
}

pub(crate) struct Myanmar;

const SYLLABLE_FEATURES: [&Tag; 4] = [b"rphf", b"pref", b"blwf", b"pstf"];

/// Places in a Burmese syllable, in order.
mod place {
    pub const LEFT_SIGN: u8 = 0;
    pub const BEFORE_BASE: u8 = 1;
    pub const BASE: u8 = 2;
    pub const AFTER_BASE: u8 = 3;
    pub const BEFORE_BELOW: u8 = 4;
    pub const BELOW: u8 = 5;
    pub const AFTER_BELOW: u8 = 6;
}

impl Myanmar {
    fn grammar() -> &'static Grammar {
        static GRAMMAR: OnceLock<Grammar> = OnceLock::new();
        GRAMMAR.get_or_init(|| {
            let medials = "i?t?e?((wh?n?|hn?|n)t?)?";
            let vowels = "(lv?)*a*b*A*(Nt?)?";
            let after = "(ph?n?t*a*A*(Nt?)?)*";
            let tones = "(S|s|TA*N?t?)*";
            let end = format!("t*{medials}{vowels}{after}{tones}(J|Z)?");
            let tail = format!("(H(C|R|V)v?)*(H|{end})");
            Grammar::new(&[
                format!("(RtH|K)?(C|R|V|P|D)v?{tail}"),
                // joiners and the like stand alone
                format!("(RtH)?v?{tail}"),
                ".".into(),
            ])
        })
    }

    fn reorder(buf: &mut [Glyph], start: usize, end: usize) {
        let kinds = |i: usize| buf.get(i).filter(|_| i < end).map_or(0, |g| g.cat);
        let kinzi = [RA, b't', STACKER];
        let kinzi = if [0, 1, 2].map(|i| kinds(start + i)) == kinzi {
            start + 3
        } else {
            start
        };
        let is_base = |g: &Glyph| b"CKRVPD".contains(&g.cat);
        let base = (kinzi..end).find(|&i| is_base(&buf[i])).unwrap_or(start);
        let mut now = place::AFTER_BASE;
        for i in start..end {
            let before = buf[i.saturating_sub(1)].pos;
            let g = &mut buf[i];
            g.pos = match (g.cat, now) {
                _ if i < kinzi => place::AFTER_BASE,
                _ if i < base => place::BEFORE_BASE,
                _ if i == base.max(kinzi) => place::BASE,
                (b'e', _) => place::BEFORE_BASE,
                (LEFT_SIGN, _) => place::LEFT_SIGN,
                (b'v', _) => before,
                (b'b', place::AFTER_BASE | place::BELOW) => {
                    now = place::BELOW;
                    now
                }
                (b'A', place::BELOW) => place::BEFORE_BELOW,
                (_, place::BELOW) => {
                    now = place::AFTER_BELOW;
                    now
                }
                _ => now,
            };
        }
        for i in start + 1..end {
            let to = start + buf[start..i].partition_point(|g| g.pos <= buf[i].pos);
            if to < i {
                merge_clusters(buf, to, i + 1);
                buf[to..=i].rotate_right(1);
            }
        }
        let left = buf[start..end].partition_point(|g| g.pos == place::LEFT_SIGN);
        if left > 1 {
            syllable::flip_left_signs(&mut buf[start..start + left], |g| g.cat == LEFT_SIGN);
        }
    }
}

impl Shaper for Myanmar {
    fn requests(&self) -> Vec<Request> {
        let first = [b"locl", b"ccmp"].map(|tag| Request {
            per_syllable: true,
            ..global(tag, FIRST_STAGE)
        });
        let forms = SYLLABLE_FEATURES
            .iter()
            .enumerate()
            .map(|(i, tag)| Request {
                manual_zwj: true,
                per_syllable: true,
                ..global(tag, FIRST_STAGE + 1 + i)
            });
        let last = [b"pres", b"abvs", b"blws", b"psts"].map(|tag| Request {
            manual_zwj: true,
            ..global(tag, FIRST_STAGE + 1 + SYLLABLE_FEATURES.len())
        });
        first.into_iter().chain(forms).chain(last).collect()
    }

    fn before(&self, stage: usize, buf: &mut Vec<Glyph>, ask: &mut Ask) {
        const REORDER: usize = FIRST_STAGE + 1;
        match stage {
            FIRST_STAGE => syllable::find(Myanmar::grammar(), buf),
            REORDER => {
                syllable::complete(buf, ask.font, BROKEN, NOTHING, b'D');
                for (start, end) in bounds(buf) {
                    if rule(&buf[start]) <= BROKEN {
                        Myanmar::reorder(buf, start, end);
                    }
                }
            }
            _ => {}
        }
    }

    fn compose(&self, a: char, b: char) -> Option<char> {
        crate::unicode::compose(a, b)
    }

    fn wide_marks(&self) -> bool {
        false
    }

    fn has_liga(&self) -> bool {
        true
    }
}
