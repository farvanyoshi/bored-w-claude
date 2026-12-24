//! Finds syllables: a grammar says what they look like, as regular
//! expressions over letters that stand for kinds of characters.

use std::collections::{BTreeSet, HashMap};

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
    first: BTreeSet<usize>,
    last: BTreeSet<usize>,
}

/// Turns expressions into places, one for each letter in them, and which
/// places may follow which.
struct Parser<'a> {
    text: &'a [u8],
    letters: Vec<u8>,
    follow: Vec<BTreeSet<usize>>,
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

    fn link(&mut self, from: &BTreeSet<usize>, to: &BTreeSet<usize>) {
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
            let at = BTreeSet::from([self.letters.len()]);
            self.letters.push(c);
            self.follow.push(BTreeSet::new());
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
            follow: vec![BTreeSet::new()],
        };
        let mut ends = HashMap::new();
        for (i, rule) in rules.iter().enumerate() {
            p.text = rule.as_bytes();
            let part = p.either();
            assert!(p.text.is_empty(), "{rule}");
            p.follow[0].extend(part.first);
            ends.extend(part.last.into_iter().map(|at| (at, i as u8 + 1)));
        }
        let kinds: BTreeSet<u8> = (p.letters[1..].iter().copied()).chain([OTHER]).collect();
        let mut columns = [0; 128];
        columns.fill(kinds.iter().position(|&k| k == OTHER).unwrap_or(0) as u8);
        for (i, &k) in kinds.iter().enumerate() {
            columns[k as usize] = i as u8;
        }
        // a state is a set of places, those that the text read so far may
        // end at: none in the first state
        let mut states = vec![BTreeSet::new(), BTreeSet::from([0])];
        let (mut next, mut accepts) = (Vec::new(), Vec::new());
        let mut i = 0;
        while let Some(state) = states.get(i).cloned() {
            accepts.push(
                state
                    .iter()
                    .filter_map(|at| ends.get(at).copied())
                    .min()
                    .unwrap_or(0),
            );
            let may_follow = |to: &usize| state.iter().any(|&at| p.follow[at].contains(to));
            let open: Vec<usize> = (0..p.letters.len()).filter(may_follow).collect();
            for &k in &kinds {
                let fits = |at: &usize| [k, OTHER].contains(&p.letters[*at]);
                let read: BTreeSet<usize> = open.iter().copied().filter(fits).collect();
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
