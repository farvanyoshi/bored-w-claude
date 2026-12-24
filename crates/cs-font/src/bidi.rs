//! The Unicode bidirectional algorithm (UAX #9): which way each part of a
//! text runs, and the order that the parts of a line are shown in.

use crate::{ucd, unicode};

/// Classes of characters, numbered as in [`ucd::BIDI`].
#[rustfmt::skip]
#[allow(clippy::upper_case_acronyms)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Class {
    L, R, AL, EN, ES, ET, AN, CS, NSM, BN, B, S, WS, ON,
    LRE, LRO, RLE, RLO, PDF, LRI, RLI, FSI, PDI,
}
use Class::*;

#[rustfmt::skip]
const CLASSES: [Class; 23] = [
    L, R, AL, EN, ES, ET, AN, CS, NSM, BN, B, S, WS, ON,
    LRE, LRO, RLE, RLO, PDF, LRI, RLI, FSI, PDI,
];

/// The deepest level that embeddings may have.
const MAX_DEPTH: u8 = 125;
/// The most brackets that may be open at once.
const MAX_BRACKETS: usize = 63;

fn class(c: char) -> Class {
    match c {
        'a'..='z' | 'A'..='Z' => L,
        _ => CLASSES[unicode::look_up(ucd::BIDI, c) as usize],
    }
}

impl Class {
    fn opens_isolate(self) -> bool {
        matches!(self, LRI | RLI | FSI)
    }
    /// Ignored by most rules (X9).
    fn is_removed(self) -> bool {
        matches!(self, LRE | LRO | RLE | RLO | PDF | BN)
    }
    fn is_neutral(self) -> bool {
        matches!(self, B | S | WS | ON | LRI | RLI | FSI | PDI)
    }
    /// The direction that numbers and letters count as next to neutrals.
    fn strong(self) -> Option<Class> {
        match self {
            L => Some(L),
            R | AL | EN | AN => Some(R),
            _ => None,
        }
    }
}

fn direction(level: u8) -> Class {
    if level % 2 == 1 {
        R
    } else {
        L
    }
}

/// May `text` have anything that does not simply run from left to right?
pub fn is_needed(text: &str) -> bool {
    !text.is_ascii()
        && text.chars().any(|c| {
            c >= '\u{590}'
                && matches!(
                    class(c),
                    R | AL | AN | LRE | LRO | RLE | RLO | LRI | RLI | FSI
                )
        })
}

/// The mirror image of `c` (brackets, arrows, …), or `c`.
pub fn mirror(c: char) -> char {
    let at = ucd::MIRROR.binary_search_by_key(&(c as u32), |m| m.0);
    at.ok()
        .and_then(|i| char::from_u32(ucd::MIRROR[i].1))
        .unwrap_or(c)
}

/// The levels of a text: where each run starts (in bytes) and its level.
/// Odd levels run from right to left. `rtl` is the direction of the
/// paragraph, `None` to go by its first letter. Returns the level of the
/// (first) paragraph too.
pub fn levels(text: &str, rtl: Option<bool>) -> (u8, Vec<(usize, u8)>) {
    let mut runs: Vec<(usize, u8)> = Vec::new();
    let mut base = None;
    let mut at = 0;
    while at < text.len() {
        let mut classes = Vec::new();
        let mut end = text.len();
        for (i, c) in text[at..].char_indices() {
            classes.push(class(c));
            if classes.last() == Some(&B) {
                end = at + i + c.len_utf8();
                break;
            }
        }
        let part = &text[at..end];
        let (level, levels) = paragraph(part, &classes, rtl);
        base.get_or_insert(level);
        for ((i, _), &l) in part.char_indices().zip(&levels) {
            if runs.last().is_none_or(|r| r.1 != l) {
                runs.push((at + i, l));
            }
        }
        at = end;
    }
    (base.unwrap_or(u8::from(rtl == Some(true))), runs)
}

/// The order to show things in from left to right, given their levels (L2).
pub fn order(levels: &[u8]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..levels.len()).collect();
    let max = levels.iter().copied().max().unwrap_or(0);
    let Some(odd) = levels.iter().copied().filter(|l| l % 2 == 1).min() else {
        return order;
    };
    for level in (odd..=max).rev() {
        let mut i = 0;
        while i < order.len() {
            let n = (order[i..].iter())
                .take_while(|&&k| levels[k] >= level)
                .count();
            order[i..i + n].reverse();
            i += n + 1;
        }
    }
    order
}

const NONE: usize = usize::MAX;

/// For each character that opens an isolate, where it is closed (BD9).
fn match_isolates(classes: &[Class]) -> Vec<usize> {
    if !classes.iter().any(|c| c.opens_isolate()) {
        return Vec::new();
    }
    let mut close = vec![NONE; classes.len()];
    let mut open = Vec::new();
    for (i, c) in classes.iter().enumerate() {
        if c.opens_isolate() {
            open.push(i);
        } else if *c == PDI {
            if let Some(o) = open.pop() {
                close[o] = i;
            }
        }
    }
    close
}

/// The direction of the first letter outside isolates, up to `end` or, if
/// that is [`NONE`], to the PDI that closes nothing (P2, P3).
fn first_strong(classes: &[Class], close: &[usize], from: usize, end: usize) -> Option<bool> {
    let mut i = from;
    while i < end.min(classes.len()) {
        match classes[i] {
            L => return Some(false),
            R | AL => return Some(true),
            c if c.opens_isolate() => i = close[i],
            _ => {}
        }
        i = i.saturating_add(1);
    }
    None
}

/// The level of a paragraph and of each of its characters.
fn paragraph(text: &str, orig: &[Class], rtl: Option<bool>) -> (u8, Vec<u8>) {
    let close = match_isolates(orig);
    let rtl = rtl.or_else(|| first_strong(orig, &close, 0, NONE));
    let base = u8::from(rtl == Some(true));
    let mut classes = orig.to_vec();
    let mut levels = vec![base; orig.len()];

    // X1 to X8: explicit levels
    struct Open {
        level: u8,
        forced: Option<Class>,
        isolate: bool,
    }
    let mut stack = vec![Open {
        level: base,
        forced: None,
        isolate: false,
    }];
    let (mut lost_isolates, mut lost_embeddings, mut isolates) = (0usize, 0usize, 0usize);
    for i in 0..orig.len() {
        let c = orig[i];
        let top = &stack[stack.len() - 1];
        let (level, forced, isolate) = (top.level, top.forced, top.isolate);
        levels[i] = level;
        let mut embed = |rtl: bool, forced, isolate, lost: bool| {
            let next = if rtl {
                (level + 1) | 1
            } else {
                (level + 2) & !1
            };
            let fits = next <= MAX_DEPTH && !lost;
            if fits {
                stack.push(Open {
                    level: next,
                    forced,
                    isolate,
                });
            }
            fits
        };
        match c {
            RLE | LRE | RLO | LRO => {
                let rtl = matches!(c, RLE | RLO);
                let force = matches!(c, RLO | LRO).then_some(if rtl { R } else { L });
                let lost = lost_isolates > 0 || lost_embeddings > 0;
                if !embed(rtl, force, false, lost) && lost_isolates == 0 {
                    lost_embeddings += 1;
                }
            }
            RLI | LRI | FSI => {
                classes[i] = forced.unwrap_or(c);
                let lost = lost_isolates > 0 || lost_embeddings > 0;
                let rtl = match c {
                    FSI if lost || level >= MAX_DEPTH => false,
                    FSI => first_strong(orig, &close, i + 1, close[i]) == Some(true),
                    _ => c == RLI,
                };
                if embed(rtl, None, true, lost) {
                    isolates += 1;
                } else {
                    lost_isolates += 1;
                }
            }
            PDI => {
                if lost_isolates > 0 {
                    lost_isolates -= 1;
                } else if isolates > 0 {
                    lost_embeddings = 0;
                    while stack.pop().is_some_and(|o| !o.isolate) {}
                    isolates -= 1;
                }
                let top = &stack[stack.len() - 1];
                levels[i] = top.level;
                classes[i] = top.forced.unwrap_or(PDI);
            }
            PDF => {
                if lost_isolates > 0 {
                } else if lost_embeddings > 0 {
                    lost_embeddings -= 1;
                } else if !isolate && stack.len() > 1 {
                    stack.pop();
                }
            }
            B => levels[i] = base,
            BN => {}
            _ => classes[i] = forced.unwrap_or(c),
        }
    }

    // X10: runs of one level, joined over isolates into sequences
    let kept: Vec<usize> = (0..orig.len()).filter(|&i| !orig[i].is_removed()).collect();
    let mut runs: Vec<(usize, usize)> = Vec::new(); // in `kept`
    for k in 0..kept.len() {
        match runs.last_mut() {
            Some(r) if levels[kept[r.0]] == levels[kept[k]] => r.1 = k + 1,
            _ => runs.push((k, k + 1)),
        }
    }
    // the character that closes the isolate that the run ends by opening
    let closes = |run: (usize, usize)| {
        let last = kept[run.1 - 1];
        (orig[last].opens_isolate()).then(|| close[last])
    };
    let explicit = levels.clone();
    let mut done = vec![false; runs.len()];
    let mut chars: Vec<(usize, char)> = Vec::new();
    let mut seq: Vec<usize> = Vec::new();
    if orig.iter().any(|c| *c != L) {
        chars = text.char_indices().collect();
    }
    for first in 0..runs.len() {
        if done[first] {
            continue;
        }
        seq.clear();
        let level = explicit[kept[runs[first].0]];
        let mut run = first;
        let after = loop {
            done[run] = true;
            seq.extend(&kept[runs[run].0..runs[run].1]);
            match closes(runs[run]) {
                None => break kept.get(runs[run].1).map_or(base, |&i| explicit[i]),
                Some(NONE) => break base,
                Some(pdi) => {
                    let next = runs.partition_point(|r| kept[r.0] < pdi);
                    if runs.get(next).is_none_or(|r| kept[r.0] != pdi) || done[next] {
                        break base; // cannot be
                    }
                    run = next;
                }
            }
        };
        let before = match runs[first].0 {
            0 => base,
            k => explicit[kept[k - 1]],
        };
        let sos = direction(level.max(before));
        let eos = direction(level.max(after));
        if sos == L && eos == L && level % 2 == 0 && seq.iter().all(|&i| classes[i] == L) {
            continue;
        }
        resolve(&seq, &mut classes, orig, &chars, level, sos, eos);
        for &i in &seq {
            levels[i] += match (level % 2, classes[i]) {
                (0, R) => 1,
                (0, AN | EN) => 2,
                (1, L | AN | EN) => 1,
                _ => 0,
            };
        }
    }

    // L1: separators and the spaces before them, or at the end, go back
    let mut trailing = true;
    for i in (0..orig.len()).rev() {
        match orig[i] {
            B | S => trailing = true,
            WS | LRI | RLI | FSI | PDI => {}
            c if c.is_removed() => {}
            _ => trailing = false,
        }
        if trailing {
            levels[i] = base;
        }
    }
    // what the rules ignore goes with what is before it
    for i in 1..orig.len() {
        if orig[i].is_removed() {
            levels[i] = levels[i - 1];
        }
    }
    (base, levels)
}

/// Rules W1 to N2 for one isolating run sequence, the characters `seq`:
/// leaves only L, R, EN and AN.
fn resolve(
    seq: &[usize],
    classes: &mut [Class],
    orig: &[Class],
    chars: &[(usize, char)],
    level: u8,
    sos: Class,
    eos: Class,
) {
    let mut t: Vec<Class> = seq.iter().map(|&i| classes[i]).collect();
    let n = t.len();
    // W1 to W3
    let (mut prev, mut strong) = (sos, sos);
    for c in t.iter_mut() {
        if *c == NSM {
            *c = match prev {
                LRI | RLI | FSI | PDI => ON,
                p => p,
            };
        }
        prev = *c;
        match *c {
            L | R | AL => strong = *c,
            EN if strong == AL => *c = AN,
            _ => {}
        }
    }
    for c in t.iter_mut().filter(|c| **c == AL) {
        *c = R;
    }
    // W4
    for i in 1..n.saturating_sub(1) {
        let (a, b) = (t[i - 1], t[i + 1]);
        if a == b && (t[i] == CS && matches!(a, EN | AN) || t[i] == ES && a == EN) {
            t[i] = a;
        }
    }
    // W5 and W6
    let mut i = 0;
    while i < n {
        let len = t[i..].iter().take_while(|c| **c == ET).count();
        if len > 0 {
            let number = i > 0 && t[i - 1] == EN || t.get(i + len) == Some(&EN);
            t[i..i + len].fill(if number { EN } else { ON });
        }
        i += len.max(1);
    }
    let mut strong = sos;
    for c in t.iter_mut() {
        match *c {
            ES | CS => *c = ON,
            L | R => strong = *c,
            EN if strong == L => *c = L, // W7
            _ => {}
        }
    }
    brackets(seq, &mut t, orig, chars, direction(level), sos);
    // N1 and N2
    let mut i = 0;
    while i < n {
        let len = t[i..].iter().take_while(|c| c.is_neutral()).count();
        if len > 0 {
            let side = |c: Option<&Class>, edge| c.and_then(|c| c.strong()).unwrap_or(edge);
            let a = side(i.checked_sub(1).map(|i| &t[i]), sos);
            let b = side(t.get(i + len), eos);
            t[i..i + len].fill(if a == b { a } else { direction(level) });
        }
        i += len.max(1);
    }
    for (&i, c) in seq.iter().zip(t) {
        classes[i] = c;
    }
}

/// N0: a pair of brackets runs one way.
fn brackets(
    seq: &[usize],
    t: &mut [Class],
    orig: &[Class],
    chars: &[(usize, char)],
    embedding: Class,
    sos: Class,
) {
    let mut open: Vec<(u32, usize)> = Vec::new();
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for (k, &i) in seq.iter().enumerate() {
        if t[k] != ON || orig[i] != ON {
            continue;
        }
        // two pairs have two spellings each
        let spell = |c: char| match c as u32 {
            0x2329 => 0x3008,
            0x232A => 0x3009,
            c => c,
        };
        let c = chars[i].1;
        match unicode::look_up(ucd::BRACKETS, c) {
            1 if open.len() == MAX_BRACKETS => break,
            1 => open.push((spell(mirror(c)), k)),
            2 => {
                if let Some(at) = open.iter().rposition(|o| o.0 == spell(c)) {
                    pairs.push((open[at].1, k));
                    open.truncate(at);
                }
            }
            _ => {}
        }
    }
    pairs.sort_unstable();
    let (mut seen, mut before) = (0, sos);
    for (a, b) in pairs {
        while seen < a {
            before = t[seen].strong().unwrap_or(before);
            seen += 1;
        }
        let mut inside = t[a + 1..b].iter().filter_map(|c| c.strong()).peekable();
        if inside.peek().is_none() {
            continue;
        }
        let to = if inside.any(|c| c == embedding) || before == embedding {
            embedding
        } else {
            before
        };
        for k in [a, b] {
            t[k] = to;
            for (&i, c) in seq[k + 1..].iter().zip(&mut t[k + 1..]) {
                if orig[i] != NSM {
                    break;
                }
                *c = to;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cases(var: &str, sample: &str) -> String {
        std::env::var(var).map_or(sample.into(), |p| std::fs::read_to_string(p).unwrap())
    }

    /// Level of each character that has one, and the order they show in.
    fn check(text: &str, rtl: Option<bool>, levels_: &str, order_: &str) {
        let (_, runs) = levels(text, rtl);
        let mut shown = Vec::new();
        let mut got = Vec::new();
        for (k, (i, c)) in text.char_indices().enumerate() {
            let level = runs[runs.partition_point(|r| r.0 <= i) - 1].1;
            if class(c).is_removed() {
                got.push("x".to_string());
            } else {
                got.push(level.to_string());
                shown.push((k, level));
            }
        }
        assert_eq!(got.join(" "), levels_, "{text:?} {rtl:?}");
        let by: Vec<u8> = shown.iter().map(|s| s.1).collect();
        let order: Vec<String> = (order(&by).iter())
            .map(|&k| shown[k].0.to_string())
            .collect();
        assert_eq!(order.join(" "), order_, "{text:?} {rtl:?}");
    }

    /// `BIDI_CHARACTER_TEST` may name Unicode's whole BidiCharacterTest.txt.
    #[test]
    fn follows_unicode() {
        let mut n = 0;
        for line in cases("BIDI_CHARACTER_TEST", include_str!("bidi.txt")).lines() {
            let f: Vec<&str> = line.split(';').collect();
            if line.starts_with('#') || f.len() < 5 {
                continue;
            }
            let text: String = (f[0].split(' '))
                .map(|h| char::from_u32(u32::from_str_radix(h, 16).unwrap()).unwrap())
                .collect();
            let rtl = [Some(false), Some(true), None][f[1].parse::<usize>().unwrap()];
            check(&text, rtl, f[3], f[4]);
            assert_eq!(levels(&text, rtl).0.to_string(), f[2]);
            n += 1;
        }
        assert!(n > 500);
    }

    /// `BIDI_TEST` may name Unicode's BidiTest.txt, every short sequence of
    /// classes.
    #[test]
    fn follows_unicode_for_all_classes() {
        let Ok(path) = std::env::var("BIDI_TEST") else {
            return;
        };
        let sample = |name: &str| match name {
            "L" => 'a',
            "R" => 'א',
            "AL" => 'ا',
            "EN" => '1',
            "ES" => '+',
            "ET" => '$',
            "AN" => '\u{661}',
            "CS" => ',',
            "NSM" => '\u{300}',
            "BN" => '\u{AD}',
            "B" => '\u{2029}',
            "S" => '\t',
            "WS" => ' ',
            "ON" => '!',
            "LRE" => '\u{202A}',
            "LRO" => '\u{202D}',
            "RLE" => '\u{202B}',
            "RLO" => '\u{202E}',
            "PDF" => '\u{202C}',
            "LRI" => '\u{2066}',
            "RLI" => '\u{2067}',
            "FSI" => '\u{2068}',
            "PDI" => '\u{2069}',
            _ => panic!("{name}"),
        };
        let (mut want, mut order) = (String::new(), String::new());
        for line in std::fs::read_to_string(path).unwrap().lines() {
            if line.starts_with('#') {
                continue;
            } else if let Some(l) = line.strip_prefix("@Levels:") {
                want = l.trim().into();
            } else if let Some(l) = line.strip_prefix("@Reorder:") {
                order = l.trim().into();
            } else if let Some((names, sets)) = line.split_once(';') {
                let text: String = names.split_whitespace().map(sample).collect();
                let sets: u8 = sets.trim().parse().unwrap();
                for (bit, rtl) in [(1, None), (2, Some(false)), (4, Some(true))] {
                    if sets & bit != 0 {
                        check(&text, rtl, &want, &order);
                    }
                }
            }
        }
    }

    #[test]
    fn deep_and_unbalanced_texts_end() {
        for c in ["\u{2067}", "\u{2068}", "\u{202B}", "(", "\u{2068}א(", "א)a"] {
            for tail in ["", "\u{2069}", ")"] {
                let text = c.repeat(20_000) + &tail.repeat(20_000);
                let (_, runs) = levels(&text, None);
                assert!(runs.iter().all(|r| r.1 <= MAX_DEPTH + 1));
            }
        }
    }
}
