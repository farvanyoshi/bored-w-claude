//! All other scripts written in syllables, from Sinhala, Tibetan and Javanese
//! to Egyptian hieroglyphs. One grammar covers them: it is that of Microsoft's
//! universal shaping engine, read the way HarfBuzz does.

use std::sync::OnceLock;

use crate::normalize::Char;
use crate::otl::{Glyph, Tag, GLOBAL, LIGATED, SUBSTITUTED};
use crate::shape::{global, Request, FORMS};
use crate::syllable::{self, bounds, merge_clusters, rule, Ask, Grammar, Shaper, FIRST_STAGE};
use crate::ttf::Font;
use crate::unicode::{is_mark, look_up};
use crate::{arabic, ucd};

const BASE: u8 = b'B';
const REPHA: u8 = b'R';
/// Signs on the left; those of vowels, and those that modify them.
const LEFT_SIGNS: &[u8] = b"lL";
const HALANTS: &[u8] = b"HhI";
/// What follows the base and what is stacked on it.
const AFTER_BASE: &[u8] = b"fgFxyzmwMqabpltuTL";
/// Joiners and variation selectors: syllables are found without them.
const UNSEEN: u8 = b'J';
/// Characters that the table does not list.
const OTHER: u8 = b'o';

// Rules of the grammar; the first is that of ordinary syllables.
const ORDINARY: usize = 0;
const BROKEN: usize = 3;
const NUMBER: usize = 4;

/// Set for the letters that may become a repha: past the bits of `FORMS`.
const RPHF: u32 = 1 << 12;

const REPHA_STAGE: usize = FIRST_STAGE + 1;
const PREF_STAGE: usize = FIRST_STAGE + 2;
const BASIC_STAGE: usize = FIRST_STAGE + 3;
const FORMS_STAGE: usize = FIRST_STAGE + 4;
const LAST_STAGE: usize = FIRST_STAGE + 5;

#[rustfmt::skip]
const FEATURES: [(&Tag, usize); 18] = [
    (b"locl", FIRST_STAGE), (b"ccmp", FIRST_STAGE), (b"nukt", FIRST_STAGE), (b"akhn", FIRST_STAGE),
    (b"rphf", REPHA_STAGE), (b"pref", PREF_STAGE),
    (b"rkrf", BASIC_STAGE), (b"abvf", BASIC_STAGE), (b"blwf", BASIC_STAGE), (b"half", BASIC_STAGE),
    (b"pstf", BASIC_STAGE), (b"vatu", BASIC_STAGE), (b"cjct", BASIC_STAGE),
    (b"abvs", LAST_STAGE), (b"blws", LAST_STAGE), (b"haln", LAST_STAGE), (b"pres", LAST_STAGE),
    (b"psts", LAST_STAGE),
];

/// The scripts that are shaped this way, by their ISO 15924 codes.
const SCRIPTS: &str = "tibt mong sinh buhd hano tglg tagb limb tale bugi khar sylo tfng bali nkoo \
     phag cham kali lepc rjng saur sund egyp java kthi mtei lana tavt batk brah mand cakm plrd \
     shrd takr dupl gran khoj sind mahj mani modi hmng phlp sidd tirh ahom mult adlm bhks marc \
     newa gonm soyo zanb dogr gong rohg maka medf sogo sogd elym nand hmnp wcho chrs diak kits \
     yezi cpmn ougr tnsa toto vith kawi nagm gara gukh krai onao sunu todr tutg berf sidt tayo \
     tols";

/// Vowel letters with a sign that would make them look like another one.
#[rustfmt::skip]
const LOOKALIKES: &[(char, &str)] = &[
    ('\u{D85}', "\u{DCF}\u{DD0}\u{DD1}"), ('\u{D8B}', "\u{DDF}"), ('\u{D8D}', "\u{DD8}"),
    ('\u{D8F}', "\u{DDF}"), ('\u{D91}', "\u{DCA}\u{DD9}\u{DDA}\u{DDC}\u{DDD}\u{DDE}"),
    ('\u{D94}', "\u{DDF}"),
    ('\u{11005}', "\u{11038}"), ('\u{1100B}', "\u{1103E}"), ('\u{1100F}', "\u{11042}"),
    ('\u{11200}', "\u{1122C}\u{11231}\u{11233}"), ('\u{11206}', "\u{1122C}"),
    ('\u{1122C}', "\u{11230}\u{11231}"), ('\u{11240}', "\u{1122E}"),
    ('\u{112B0}', "\u{112E0}\u{112E5}\u{112E6}\u{112E7}\u{112E8}"),
    ('\u{11481}', "\u{114B0}"), ('\u{1148B}', "\u{114BA}"), ('\u{1148D}', "\u{114BA}"),
    ('\u{114AA}', "\u{114B5}\u{114B6}"),
    ('\u{11600}', "\u{11639}\u{1163A}"), ('\u{11601}', "\u{11639}\u{1163A}"),
    ('\u{11680}', "\u{116AD}\u{116B4}\u{116B5}"), ('\u{11686}', "\u{116B2}"),
];

pub(crate) struct Universal {
    /// Its letters join as Arabic ones do, so syllables do not.
    joins: bool,
}

impl Universal {
    pub fn new(script: &Tag) -> Option<Universal> {
        let known = SCRIPTS.split(' ').any(|s| s.as_bytes() == script);
        known.then(|| Universal {
            joins: arabic::joins(script),
        })
    }

    fn grammar() -> &'static Grammar {
        static GRAMMAR: OnceLock<Grammar> = OnceLock::new();
        GRAMMAR.get_or_init(|| {
            let start = "(R|C)?(B|G)";
            let modified = "c*d*(((H|h|I|K)B|S)c*d*)*";
            let vowels = "(l*a*b*p*|H)h?L*t*u*T*";
            let middle = format!("{modified}q?m?w?M?{vowels}(KB)*");
            let end = "f*g*F*(x*y*|z?)";
            // whole, ending in a stacker, or a symbol with what modifies it
            let letters = format!("{middle}({end}|K)|{modified}(I|k)");
            let tail = format!("({letters}|ss*r*|rr*)");
            let hieroglyph = "EW?D?]*";
            Grammar::new(&[
                format!("({start}({letters})|(o|G|[){tail})Z?"),
                format!("[*{hieroglyph}(j[*({hieroglyph})?)*Z?"),
                "z".into(),
                format!("R?({tail}|(nN)*n|nN(nN)*)Z?"),
                "N((nN)*n|(nN)*)Z?".into(),
                ".".into(),
            ])
        })
    }

    /// Find the syllables, and set which forms the letters may take.
    fn find(&self, buf: &mut [Glyph]) {
        let mut seen = Vec::with_capacity(buf.len());
        let mut next_is_mark = false;
        for (i, g) in buf.iter_mut().enumerate().rev() {
            g.cat = match look_up(ucd::UNIVERSAL, g.ch) {
                0 => OTHER,
                kind => kind,
            };
            // (a non-joiner before a mark does nothing here)
            if g.cat != UNSEEN {
                if g.cat != b'Z' || !next_is_mark {
                    seen.push(i);
                }
                next_is_mark = is_mark(g.ch);
            }
        }
        seen.reverse();
        syllable::find_among(Universal::grammar(), buf, &seen);
        for (start, end) in bounds(buf) {
            let n = if buf[start].cat == REPHA { 1 } else { 3 };
            for g in &mut buf[start..end.min(start + n)] {
                g.mask |= RPHF;
            }
        }
        if !self.joins {
            Universal::join(buf);
        }
    }

    /// Fonts can have other forms for syllables between others.
    fn join(buf: &mut [Glyph]) {
        const ALONE: u32 = FORMS << arabic::ISOL;
        const LAST: u32 = FORMS << arabic::FINA;
        const MIDDLE: u32 = FORMS << arabic::MEDI;
        const FIRST: u32 = FORMS << arabic::INIT;
        let mut before = None;
        for (start, end) in bounds(buf) {
            if ![ORDINARY, BROKEN, NUMBER].contains(&rule(&buf[start])) {
                before = None;
                continue;
            }
            let mut set = |from: usize, to: usize, form: u32| {
                for g in &mut buf[from..to] {
                    g.mask = g.mask & !(ALONE | LAST | MIDDLE | FIRST) | form;
                }
            };
            let form = match before {
                Some((from, form)) => {
                    set(from, start, if form == ALONE { FIRST } else { MIDDLE });
                    LAST
                }
                None => ALONE,
            };
            set(start, end, form);
            before = Some((start, form));
        }
    }

    fn reorder(buf: &mut [Glyph], start: usize, end: usize) {
        let is_halant = |g: &Glyph| HALANTS.contains(&g.cat) && g.props & LIGATED == 0;
        if buf[start].cat == REPHA {
            // a repha goes after the base, before all that follows it
            let follows = |g: &Glyph| AFTER_BASE.contains(&g.cat) || is_halant(g);
            let to = (start + 1..end).find(|&i| follows(&buf[i])).unwrap_or(end);
            merge_clusters(buf, start, to);
            buf[start..to].rotate_left(1);
        }
        let mut to = start;
        for i in start..end {
            if is_halant(&buf[i]) {
                to = i + 1;
            } else if LEFT_SIGNS.contains(&buf[i].cat) && buf[i].lig_comp == 0 && to < i {
                merge_clusters(buf, to, i + 1);
                buf[to..=i].rotate_right(1);
            }
        }
    }
}

/// What a feature changed is of this kind now.
fn mark_changed(buf: &mut [Glyph], mask: u32, kind: u8) {
    for (start, end) in bounds(buf) {
        let mut asked = buf[start..end]
            .iter_mut()
            .take_while(|g| g.mask & mask != 0);
        if let Some(g) = asked.find(|g| g.props & SUBSTITUTED != 0) {
            g.cat = kind;
        }
    }
}

impl Shaper for Universal {
    fn requests(&self) -> Vec<Request> {
        let named = FEATURES
            .iter()
            .enumerate()
            .map(|(i, &(tag, stage))| Request {
                mask: if stage == REPHA_STAGE { RPHF } else { GLOBAL },
                manual_zwj: i > 2,
                per_syllable: stage < FORMS_STAGE,
                ..global(tag, stage)
            });
        let forms = [arabic::ISOL, arabic::INIT, arabic::MEDI, arabic::FINA].map(|i| Request {
            mask: FORMS << i,
            ..global(arabic::FEATURES[i as usize], FORMS_STAGE)
        });
        named.chain(forms).collect()
    }

    fn before(&self, stage: usize, buf: &mut Vec<Glyph>, ask: &mut Ask) {
        match stage {
            FIRST_STAGE => self.find(buf),
            PREF_STAGE => mark_changed(buf, RPHF, REPHA),
            BASIC_STAGE => mark_changed(buf, GLOBAL, LEFT_SIGNS[0]),
            FORMS_STAGE => {
                syllable::complete(buf, ask.font, BROKEN, REPHA, BASE);
                for (start, end) in bounds(buf) {
                    if [ORDINARY, BROKEN].contains(&rule(&buf[start])) {
                        Universal::reorder(buf, start, end);
                    }
                }
            }
            _ => {}
        }
        if [REPHA_STAGE, PREF_STAGE].contains(&stage) {
            for g in buf {
                g.props &= !SUBSTITUTED;
            }
        }
    }

    fn prepare(&self, font: &Font, text: &[Char]) -> Option<Vec<Char>> {
        syllable::part(font, text, |i| {
            let next = text.get(i + 1).map(|t| t.1);
            (LOOKALIKES.iter())
                .any(|(v, signs)| *v == text[i].1 && next.is_some_and(|c| signs.contains(c)))
        })
    }

    fn wide_marks(&self) -> bool {
        false
    }

    fn has_liga(&self) -> bool {
        true
    }
}
