//! Where lines may end: the Unicode line breaking algorithm (UAX #14), as
//! CSS changes it (`word-break`, `line-break`) and with Chromium's rules
//! for pairs of ASCII characters.
//!
//! Thai, Lao, Khmer and Burmese put no spaces between words. Without a
//! dictionary of them, a line may end where a written syllable starts.

use crate::{ucd, unicode};

/// `word-break`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Words {
    #[default]
    Normal,
    BreakAll,
    KeepAll,
}

/// `line-break`; `auto` is `Normal`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Strictness {
    Loose,
    #[default]
    Normal,
    Strict,
    Anywhere,
}

/// How the lines of some text may end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rules {
    /// Lines may end inside this text at all (`white-space`).
    pub wrap: bool,
    pub words: Words,
    pub strictness: Strictness,
    /// They may end at a soft hyphen.
    pub hyphens: bool,
    /// Follow Unicode's rules where Chromium has others.
    pub plain: bool,
}

impl Default for Rules {
    fn default() -> Rules {
        Rules {
            wrap: true,
            words: Words::Normal,
            strictness: Strictness::Normal,
            hyphens: true,
            plain: false,
        }
    }
}

/// The classes of UAX #14, numbered as in [`ucd::LINE_BREAK`]. `QI` and `QF`
/// are initial and final quotation marks, `IP` and `XP` unassigned pictographs that
/// are like `ID` and `AL`, `DC` the dotted circle.
#[allow(clippy::upper_case_acronyms)]
#[rustfmt::skip]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Class {
    AL, BK, CR, LF, NL, SP, ZW, ZWJ, CM, WJ, GL, CL, CP, EX, SY, IS, OP, QU, QI, QF, BA, HH, HY, NS,
    B2, CB, BB, HL, IN, NU, PR, PO, ID, IP, EB, EM, CJ, SA, JL, JV, JT, H2, H3, AK, AP, AS, DC, VF, VI, RI, XP,
}
use Class::*;

#[rustfmt::skip]
const CLASSES: [Class; 51] = [
    AL, BK, CR, LF, NL, SP, ZW, ZWJ, CM, WJ, GL, CL, CP, EX, SY, IS, OP, QU, QI, QF, BA, HH, HY, NS,
    B2, CB, BB, HL, IN, NU, PR, PO, ID, IP, EB, EM, CJ, SA, JL, JV, JT, H2, H3, AK, AP, AS, DC, VF, VI, RI, XP,
];

/// The class of `c`, and whether it is wide in East Asian text.
fn class(c: char) -> (Class, bool) {
    let v = unicode::look_up(ucd::LINE_BREAK, c);
    (CLASSES[v as usize & 63], v & 64 != 0)
}

/// A character with the combining marks that follow it.
#[derive(Clone, Copy)]
struct Unit {
    /// Offset of its end.
    end: usize,
    class: Class,
    /// Wide in East Asian text.
    wide: bool,
    first: char,
    /// The last one: `first` or a mark.
    last: char,
    /// It has a Burmese or Khmer mark that takes its vowel away.
    killed: bool,
    rules: Rules,
}

/// Finds the breaks of a paragraph that is given in parts.
#[derive(Default)]
pub struct Breaker {
    units: Vec<Unit>,
    at: usize,
}

impl Breaker {
    /// Add text.
    pub fn text(&mut self, text: &str, rules: Rules) {
        self.units.reserve(text.len().min(1 << 16));
        for c in text.chars() {
            self.at += c.len_utf8();
            let (mut class, mut wide) = class(c);
            if matches!(class, CM | ZWJ) {
                match self.units.last_mut() {
                    // LB9: marks go with what is before them
                    Some(u) if !matches!(u.class, BK | CR | LF | NL | SP | ZW) => {
                        u.end = self.at;
                        u.last = c;
                        u.killed |= matches!(c, '\u{1039}' | '\u{103A}' | '\u{17CB}'..='\u{17CD}');
                        continue;
                    }
                    // LB10
                    _ => {}
                }
            }
            class = match (class, rules.words, rules.strictness) {
                (CM | ZWJ, ..) => {
                    wide = false;
                    AL
                }
                (CJ, _, Strictness::Strict) => NS,
                (CJ, ..) => ID,
                (NS, _, Strictness::Loose)
                    if matches!(c, '々' | '〻' | 'ゝ' | 'ゞ' | 'ヽ' | 'ヾ') =>
                {
                    ID
                }
                (c, ..) => c,
            };
            class = match (class, rules.words) {
                (AL | HL | NU | SA | AK | AS | DC | HY, Words::BreakAll) => ID,
                (ID | JL | JV | JT | H2 | H3 | SA, Words::KeepAll) => AL,
                (c, _) => c,
            };
            self.units.push(Unit {
                end: self.at,
                class,
                wide,
                first: c,
                last: c,
                killed: false,
                rules,
            });
        }
    }

    /// Add something that is not text, `len` long, like an image. Lines may
    /// end around it if `wrap`.
    pub fn object(&mut self, len: usize, wrap: bool) {
        self.at += len;
        self.units.push(Unit {
            end: self.at,
            class: if wrap { CB } else { AL },
            wide: false,
            first: '\u{FFFC}',
            last: '\u{FFFC}',
            killed: false,
            rules: Rules {
                wrap,
                ..Rules::default()
            },
        });
    }

    /// The offsets where a line may end, the end of the text aside. Starts
    /// over.
    pub fn finish(&mut self) -> Vec<usize> {
        let units = std::mem::take(&mut self.units);
        self.at = 0;
        let mut state = State::default();
        let mut out = Vec::new();
        for i in 1..units.len() {
            state.pass(&units, i - 1);
            if (units[i - 1].rules.wrap || units[i].rules.wrap) && state.may_break(&units, i) {
                out.push(units[i - 1].end);
            }
        }
        out
    }
}

/// The breaks inside `text`.
pub fn breaks(text: &str, rules: Rules) -> Vec<usize> {
    let mut b = Breaker::default();
    b.text(text, rules);
    b.finish()
}

/// What the rules need to know of the units before a position.
#[derive(Default)]
struct State {
    /// The last unit that is not a space.
    solid: Option<usize>,
    /// Inside a number: digits, then separators.
    number: bool,
    /// Such a number, then a closing bracket.
    closed: bool,
    /// Regional indicators in a row.
    flags: usize,
    /// An opening quotation mark and spaces after it, where LB15a applies.
    quoted: bool,
}

impl State {
    /// Unit `i` is behind the position now.
    fn pass(&mut self, units: &[Unit], i: usize) {
        let c = units[i].class;
        self.closed = self.number && matches!(c, CL | CP);
        self.number = c == NU || self.number && matches!(c, SY | IS);
        self.flags = if c == RI { self.flags + 1 } else { 0 };
        if c != SP {
            self.solid = Some(i);
            let before = i.checked_sub(1).map(|i| units[i].class);
            self.quoted = c == QI
                && before.is_none_or(|b| {
                    matches!(b, BK | CR | LF | NL | OP | QU | QI | QF | GL | SP | ZW)
                });
        }
    }

    /// May a line end before unit `i`?
    fn may_break(&self, units: &[Unit], i: usize) -> bool {
        let (left, right) = (&units[i - 1], &units[i]);
        let (a, b) = (left.class, right.class);
        let before = i.checked_sub(2).map(|i| &units[i]);
        let next = units.get(i + 1);
        // LB4 to LB7
        match (a, b) {
            (CR, LF) => return false,
            (BK | CR | LF | NL, _) => return true,
            (_, BK | CR | LF | NL | SP | ZW) => return false,
            _ => {}
        }
        // LB8: after a zero width space and spaces
        let solid = self.solid.map(|i| units[i].class);
        if solid == Some(ZW) {
            return true;
        }
        if right.rules.strictness == Strictness::Anywhere && a != SP {
            return left.last != '\u{200D}';
        }
        if left.first == '\u{AD}' && !left.rules.hyphens {
            return false;
        }
        if !right.rules.plain {
            // as in Chromium: always after spaces, and around images
            if a == SP || (a == CB && b != GL) || (b == CB && a != GL) {
                return true;
            }
        }
        let ascii = |u: &Unit| ('!'..='~').contains(&u.first);
        let usual = !left.rules.plain && left.rules.words != Words::BreakAll;
        if usual && ascii(left) && ascii(right) {
            return ascii_break(before.map(|u| u.first), left.first, right.first);
        }
        !self.rules_forbid(units, i, solid, before, next)
    }

    /// LB8a to LB30b for the position before unit `i`: is a break there
    /// forbidden?
    fn rules_forbid(
        &self,
        units: &[Unit],
        i: usize,
        solid: Option<Class>,
        before: Option<&Unit>,
        next: Option<&Unit>,
    ) -> bool {
        let (left, right) = (&units[i - 1], &units[i]);
        let (a, b) = (left.class, right.class);
        let starts = |c: Option<&Unit>| {
            c.is_none_or(|u| matches!(u.class, BK | CR | LF | NL | SP | ZW | CB | GL))
        };
        let after = next.map(|u| u.class);
        if left.last == '\u{200D}' || a == WJ || b == WJ || a == GL {
            return true;
        }
        if b == GL && !matches!(a, SP | BA | HY | HH) {
            return true;
        }
        if matches!(b, CL | CP | EX | SY) || solid == Some(OP) || self.quoted {
            return true;
        }
        if b == QF
            && after.is_none_or(|c| {
                matches!(
                    c,
                    SP | GL | WJ | CL | QU | QI | QF | CP | EX | IS | SY | BK | CR | LF | NL | ZW
                )
            })
        {
            return true;
        }
        match (a, b) {
            // LB15c, LB15d
            (SP, IS) => return after != Some(NU),
            (_, IS) => return true,
            _ => {}
        }
        match (solid, b) {
            (Some(CL | CP), NS) | (Some(B2), B2) => return true,
            _ if a == SP => return false,
            _ => {}
        }
        // LB19, LB19a: quotation marks
        if matches!(b, QU | QF) || matches!(a, QU | QI) {
            return true;
        }
        if b == QI && (!left.wide || next.is_none_or(|n| !n.wide)) {
            return true;
        }
        if a == QF && (!right.wide || before.is_none_or(|u| !u.wide)) {
            return true;
        }
        if a == CB || b == CB {
            return false;
        }
        let letter = |c| matches!(c, AL | HL | DC | SA | XP);
        if matches!(a, HY | HH) && letter(b) && starts(before) {
            return true;
        }
        if matches!(b, BA | HH | HY | NS | IN) || a == BB {
            return true;
        }
        if matches!(a, HY | HH) && before.is_some_and(|u| u.class == HL) && b != HL {
            return true;
        }
        let cluster = |c| matches!(c, AK | DC | AS);
        let hangul = |c| matches!(c, JL | JV | JT | H2 | H3);
        match (a, b) {
            (SY, HL) | (PR, ID | IP | EB | EM) | (ID | IP | EB | EM, PO) => return true,
            _ if letter(a) && matches!(b, NU | PR | PO) => return true,
            _ if letter(b) && matches!(a, NU | PR | PO | IS) => return true,
            (SA, SA) => return !syllable(left, right),
            _ if letter(a) && letter(b) => return true,
            // LB25: numbers
            (_, PO | PR) if self.number || self.closed => return true,
            (PO | PR, OP) => {
                let third = units.get(i + 2).map(|u| u.class);
                if after == Some(NU) || after == Some(IS) && third == Some(NU) {
                    return true;
                }
            }
            (PO | PR | HY | IS, NU) => return true,
            (_, NU) if self.number => return true,
            // LB26, LB27: Korean syllable blocks
            (JL, JL | JV | H2 | H3) | (JV | H2, JV | JT) | (JT | H3, JT) => return true,
            (_, PO) if hangul(a) => return true,
            (PR, _) if hangul(b) => return true,
            // LB28a: Brahmic syllables
            (AP, _) if cluster(b) => return true,
            (_, VF | VI) if cluster(a) => return true,
            (VI, AK | DC) if before.is_some_and(|u| cluster(u.class)) => return true,
            _ if cluster(a) && cluster(b) && after == Some(VF) => return true,
            // LB30
            (_, OP) if (letter(a) || a == NU) && !right.wide => return true,
            (CP, _) if (letter(b) || b == NU) && !left.wide => return true,
            (RI, RI) => return self.flags % 2 == 1,
            (EB | IP | XP, EM) => return true,
            _ => {}
        }
        false
    }
}

/// Between two ASCII characters that are not spaces, Chromium does not
/// follow Unicode: a line may end after `-` and `?`, and before an opening
/// bracket that follows a symbol.
fn ascii_break(before: Option<char>, a: char, b: char) -> bool {
    match a {
        '-' if b.is_ascii_digit() => before.is_some_and(char::is_alphanumeric),
        '-' => !matches!(
            b,
            '!' | '$' | ')' | ',' | '.' | '/' | ':' | ';' | '?' | ']' | '}'
        ),
        '?' => !"!\"'),./:;?]}".contains(b),
        _ => {
            matches!(b, '(' | '<' | '[' | '{')
                && !a.is_ascii_alphanumeric()
                && !"$'(/<@[^_`{".contains(a)
        }
    }
}

/// In a script without spaces between words: does a syllable start at
/// `right`, after `left`?
fn syllable(left: &Unit, right: &Unit) -> bool {
    match (left.first, right.first) {
        // Thai and Lao: at a vowel written before its consonant, and after
        // what only ends syllables
        ('\u{E40}'..='\u{E44}' | '\u{EC0}'..='\u{EC4}', _) => false,
        (_, '\u{E40}'..='\u{E44}' | '\u{EC0}'..='\u{EC4}') => true,
        (a, '\u{E01}'..='\u{E2E}' | '\u{E81}'..='\u{EAE}') => {
            matches!(
                a,
                '\u{E30}' | '\u{E33}' | '\u{E46}' | '\u{EB0}' | '\u{EB3}' | '\u{EC6}'
            ) || matches!(left.last, '\u{E4C}' | '\u{ECC}')
        }
        (_, '\u{E00}'..='\u{EFF}') => false,
        // Burmese: at a letter with a vowel
        (_, '\u{1000}'..='\u{102A}' | '\u{103F}') => left.last != '\u{1039}' && !right.killed,
        (_, '\u{1000}'..='\u{109F}') => false,
        // Khmer: a letter without a mark mostly ends a syllable
        (_, '\u{1780}'..='\u{17B3}') => {
            left.last != '\u{17D2}' && right.last != right.first && !right.killed
        }
        (_, '\u{1780}'..='\u{17FF}') => false,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `LINE_BREAK_TEST` may name Unicode's whole LineBreakTest.txt.
    #[test]
    fn follows_unicode() {
        let cases = match std::env::var("LINE_BREAK_TEST") {
            Ok(path) => std::fs::read_to_string(path).unwrap(),
            Err(_) => include_str!("linebreak.txt").to_string(),
        };
        let rules = Rules {
            plain: true,
            strictness: Strictness::Strict,
            ..Rules::default()
        };
        let mut n = 0;
        for line in cases.lines() {
            let case = line.split('#').next().unwrap();
            let (mut text, mut want) = (String::new(), Vec::new());
            for word in case.split_whitespace() {
                match word {
                    "÷" => want.push(text.len()),
                    "×" => {}
                    hex => {
                        let c = u32::from_str_radix(hex, 16).unwrap();
                        text.push(char::from_u32(c).unwrap());
                    }
                }
            }
            want.pop();
            n += usize::from(!text.is_empty());
            assert_eq!(breaks(&text, rules), want, "{line}");
        }
        assert!(n > 1500, "{n}");
    }

    /// The breaks Chromium makes.
    #[test]
    fn follows_chromium() {
        let check = |want: &str, rules: Rules| {
            let text = want.replace('|', "");
            let mut got = text.clone();
            for b in breaks(&text, rules).into_iter().rev() {
                got.insert(b, '|');
            }
            assert_eq!(got, want);
        };
        let normal = Rules::default();
        let words = |words| Rules { words, ..normal };
        let strictness = |strictness| Rules {
            strictness,
            ..normal
        };
        for want in [
            "https://example.com/foo-|bar?|x=1&y=2 |12/25/2020 |(-1) |a–|b",
            "« |Bonjour |! |» |Qu’est-|ce |“quoted |text”",
            "日|本|語|の|テ|キ|ス|ト、|「引|用」|で|す。|ー々|っ|ゃ|100|円|50％|Ａ|―…！？",
            "中|文，|“引|号”|测|试；|《书|名》|100|元 |abc|中|文|def|—|破|折|号……|结|束",
            "한|국|어 |(괄|호) |“인|용”",
            "foo\u{ad}|bar |a\u{2060}b |x\u{200b}|y |a\u{a0}漢 |漢|字-|漢",
            "😀|👍🏽|👩\u{200d}💻|🇺🇸|🇫🇷|❤\u{fe0f} |a|😀|b",
            "שלום |(טקסט) |בית־|ספר |123 |हिन्दी |पाठ",
        ] {
            check(want, normal);
        }
        check("f|o|o|-|b|a|r |日|本。 |1,|2|3", words(Words::BreakAll));
        check(
            "日本語 |テキスト、|漢字。|한국어 |ab漢",
            words(Words::KeepAll),
        );
        check(
            "キャッ|シュー々ぁ〜|あ・|い",
            strictness(Strictness::Strict),
        );
        check(
            "キ|ャ|ッ|シ|ュ|ー|々|ぁ〜|あ・|い",
            strictness(Strictness::Loose),
        );
        check(
            "H|e|y|, |\"|y|o|u|\" |日|。",
            strictness(Strictness::Anywhere),
        );
        let none = Rules {
            hyphens: false,
            ..normal
        };
        check("foo\u{ad}bar |a", none);
    }

    /// Thai, Lao, Khmer and Burmese: only where a syllable starts.
    #[test]
    fn syllables() {
        for (text, ok) in [
            ("ภาษาไทย", "ภาษา|ไทย"),
            ("ភាសាខ្មែរ", "ភាសា|ខ្មែរ"),
            ("မြန်မာ", "မြန်|မာ"),
        ] {
            let got = breaks(text, Rules::default());
            assert!(got.contains(&ok.find('|').unwrap()), "{text} {got:?}");
            for b in got {
                let next = text[b..].chars().next().unwrap();
                assert!(!unicode::is_mark(next), "{text} {b}");
            }
        }
    }
}
