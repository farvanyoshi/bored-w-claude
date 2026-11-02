//! A backtracking regular-expression engine for ECMAScript patterns.
//!
//! The pattern is parsed into a [`Node`] tree, compiled to a small
//! instruction set and run by a backtracking matcher. The matcher keeps its
//! choice points on an explicit stack (no recursion per character, so long
//! inputs can't overflow the Rust stack) and has a step budget against
//! catastrophic backtracking. Input is UTF-16; with the `u`/`v` flags
//! surrogate pairs match as one code point.
//!
//! Supported: alternation, greedy and lazy quantifiers, capturing,
//! non-capturing and named groups, backreferences, lookahead and
//! lookbehind, classes with escapes and ranges, `\b \B ^ $`, the
//! `d g i m s u v y` flags, `\p{…}` for common properties and scripts
//! (approximated with Rust's character predicates), and the Annex B web
//! compatibility syntax (`\c`, legacy octal, `{` and `]` as literals…).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// Parsed flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    pub has_indices: bool,
    pub global: bool,
    pub ignore_case: bool,
    pub multiline: bool,
    pub dot_all: bool,
    pub unicode: bool,
    pub unicode_sets: bool,
    pub sticky: bool,
}

impl Flags {
    /// Parse a flags string; None if it has an unknown or repeated flag.
    pub fn parse(s: &[u16]) -> Option<Flags> {
        let mut f = Flags::default();
        for &c in s {
            let slot = match char::from_u32(c as u32)? {
                'd' => &mut f.has_indices,
                'g' => &mut f.global,
                'i' => &mut f.ignore_case,
                'm' => &mut f.multiline,
                's' => &mut f.dot_all,
                'u' => &mut f.unicode,
                'v' => &mut f.unicode_sets,
                'y' => &mut f.sticky,
                _ => return None,
            };
            if *slot {
                return None;
            }
            *slot = true;
        }
        if f.unicode && f.unicode_sets {
            return None;
        }
        Some(f)
    }

    /// Code points instead of code units.
    pub fn full_unicode(&self) -> bool {
        self.unicode || self.unicode_sets
    }

    /// Canonical flags string ("dgimsuvy" order).
    pub fn to_string_canonical(&self) -> String {
        let mut s = String::new();
        for (on, c) in [
            (self.has_indices, 'd'),
            (self.global, 'g'),
            (self.ignore_case, 'i'),
            (self.multiline, 'm'),
            (self.dot_all, 's'),
            (self.unicode, 'u'),
            (self.unicode_sets, 'v'),
            (self.sticky, 'y'),
        ] {
            if on {
                s.push(c);
            }
        }
        s
    }
}

// ------------------------------------------------------------------ sets

/// A set of code points as sorted, non-overlapping inclusive ranges.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CharSet {
    ranges: Vec<(u32, u32)>,
}

impl CharSet {
    fn add(&mut self, lo: u32, hi: u32) {
        self.ranges.push((lo, hi));
    }
    fn add_set(&mut self, o: &CharSet) {
        self.ranges.extend_from_slice(&o.ranges);
    }
    fn normalize(&mut self) {
        self.ranges.sort_unstable();
        let mut out: Vec<(u32, u32)> = Vec::with_capacity(self.ranges.len());
        for &(lo, hi) in &self.ranges {
            if let Some(last) = out.last_mut() {
                if lo <= last.1.saturating_add(1) {
                    last.1 = last.1.max(hi);
                    continue;
                }
            }
            out.push((lo, hi));
        }
        self.ranges = out;
    }
    fn complement(&self, max: u32) -> CharSet {
        let mut s = self.clone();
        s.normalize();
        let mut out = CharSet::default();
        let mut next = 0u32;
        for &(lo, hi) in &s.ranges {
            if lo > max {
                break;
            }
            if lo > next {
                out.add(next, lo - 1);
            }
            next = hi.saturating_add(1);
        }
        if next <= max {
            out.add(next, max);
        }
        out
    }
    pub fn contains(&self, c: u32) -> bool {
        let r = &self.ranges;
        let (mut lo, mut hi) = (0usize, r.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if c < r[mid].0 {
                hi = mid;
            } else if c > r[mid].1 {
                lo = mid + 1;
            } else {
                return true;
            }
        }
        false
    }
    fn digits() -> CharSet {
        CharSet {
            ranges: vec![(0x30, 0x39)],
        }
    }
    fn word(fold_extra: bool) -> CharSet {
        let mut s = CharSet {
            ranges: vec![(0x30, 0x39), (0x41, 0x5a), (0x5f, 0x5f), (0x61, 0x7a)],
        };
        if fold_extra {
            // with /iu, ſ and K (Kelvin) fold into the word characters
            s.add(0x17f, 0x17f);
            s.add(0x212a, 0x212a);
            s.normalize();
        }
        s
    }
    fn space() -> CharSet {
        let mut s = CharSet::default();
        for (a, b) in [
            (0x09, 0x0d),
            (0x20, 0x20),
            (0xa0, 0xa0),
            (0x1680, 0x1680),
            (0x2000, 0x200a),
            (0x2028, 0x2029),
            (0x202f, 0x202f),
            (0x205f, 0x205f),
            (0x3000, 0x3000),
            (0xfeff, 0xfeff),
        ] {
            s.add(a, b);
        }
        s
    }
}

// ------------------------------------------------------------------ AST

#[derive(Debug, Clone)]
enum Node {
    Empty,
    Char(u32),
    Dot,
    Class(CharSet, bool),
    Seq(Vec<Node>),
    Alt(Vec<Node>),
    Group(Box<Node>, u32),
    Repeat {
        node: Box<Node>,
        min: u32,
        max: u32,
        greedy: bool,
        caps: (u32, u32),
    },
    Bol,
    Eol,
    WordB(bool),
    Look {
        node: Box<Node>,
        ahead: bool,
        negate: bool,
    },
    BackRef(u32),
    NamedRef(String),
}

const INF: u32 = u32::MAX;

struct Parser<'a> {
    p: &'a [u32],
    i: usize,
    u: bool,
    v: bool,
    ignore_case: bool,
    ncaps: u32,
    total_caps: u32,
    named: bool,
    names: Vec<(String, u32)>,
}

type PResult<T> = Result<T, String>;

fn is_syntax_char(c: u32) -> bool {
    matches!(
        char::from_u32(c),
        Some(
            '^' | '$'
                | '\\'
                | '.'
                | '*'
                | '+'
                | '?'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '|'
                | '/'
        )
    )
}

fn is_id_start(c: u32) -> bool {
    char::from_u32(c)
        .map(|ch| ch == '$' || ch == '_' || ch.is_alphabetic())
        .unwrap_or(false)
}

fn is_id_part(c: u32) -> bool {
    char::from_u32(c)
        .map(|ch| {
            ch == '$' || ch == '_' || ch == '\u{200c}' || ch == '\u{200d}' || ch.is_alphanumeric()
        })
        .unwrap_or(false)
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u32> {
        self.p.get(self.i).copied()
    }
    fn peek_at(&self, k: usize) -> Option<u32> {
        self.p.get(self.i + k).copied()
    }
    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c as u32) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn is(&self, c: char) -> bool {
        self.peek() == Some(c as u32)
    }
    fn max_char(&self) -> u32 {
        if self.u {
            0x10ffff
        } else {
            0xffff
        }
    }

    /// Count capturing groups and see whether named groups exist (needed
    /// before parsing: `\2` and `\k<x>` may refer forward).
    fn prescan(&mut self) {
        let mut i = 0;
        let mut in_class = false;
        let p = self.p;
        while i < p.len() {
            let c = p[i];
            if c == '\\' as u32 {
                i += 2;
                continue;
            }
            if in_class {
                if c == ']' as u32 {
                    in_class = false;
                }
            } else if c == '[' as u32 {
                in_class = true;
            } else if c == '(' as u32 {
                if p.get(i + 1) == Some(&('?' as u32)) {
                    if p.get(i + 2) == Some(&('<' as u32))
                        && !matches!(
                            p.get(i + 3).and_then(|&x| char::from_u32(x)),
                            Some('=' | '!')
                        )
                    {
                        self.total_caps += 1;
                        self.named = true;
                    }
                } else {
                    self.total_caps += 1;
                }
            }
            i += 1;
        }
    }

    fn disjunction(&mut self) -> PResult<Node> {
        if !crate::stack::ok() {
            return Err(crate::stack::MESSAGE.into());
        }
        let mut alts = vec![self.alternative()?];
        while self.eat('|') {
            alts.push(self.alternative()?);
        }
        Ok(if alts.len() == 1 {
            alts.pop().unwrap()
        } else {
            Node::Alt(alts)
        })
    }

    fn alternative(&mut self) -> PResult<Node> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' as u32 || c == ')' as u32 {
                break;
            }
            if let Some(t) = self.term()? {
                items.push(t);
            }
        }
        Ok(match items.len() {
            0 => Node::Empty,
            1 => items.pop().unwrap(),
            _ => Node::Seq(items),
        })
    }

    fn term(&mut self) -> PResult<Option<Node>> {
        let c = self.peek().unwrap();
        let start_caps = self.ncaps;
        let ch = char::from_u32(c).unwrap_or('\u{fffd}');
        // assertions
        match ch {
            '^' => {
                self.i += 1;
                return Ok(Some(Node::Bol));
            }
            '$' => {
                self.i += 1;
                return Ok(Some(Node::Eol));
            }
            '\\' if matches!(self.peek_at(1), Some(0x62 | 0x42)) => {
                let b = self.peek_at(1) == Some(0x62);
                self.i += 2;
                return Ok(Some(Node::WordB(b)));
            }
            '(' if self.peek_at(1) == Some('?' as u32) => {
                let (ahead, negate, len) = match (
                    self.peek_at(2).and_then(char::from_u32),
                    self.peek_at(3).and_then(char::from_u32),
                ) {
                    (Some('='), _) => (true, false, 3),
                    (Some('!'), _) => (true, true, 3),
                    (Some('<'), Some('=')) => (false, false, 4),
                    (Some('<'), Some('!')) => (false, true, 4),
                    _ => (true, false, 0),
                };
                if len > 0 {
                    self.i += len;
                    let inner = self.disjunction()?;
                    if !self.eat(')') {
                        return Err("Unterminated group".into());
                    }
                    let look = Node::Look {
                        node: Box::new(inner),
                        ahead,
                        negate,
                    };
                    // Annex B: lookaheads may be quantified without /u
                    if ahead && !self.u && self.at_quantifier() {
                        return self.quantified(look, start_caps).map(Some);
                    }
                    return Ok(Some(look));
                }
            }
            _ => {}
        }
        let atom = self.atom()?;
        self.quantified(atom, start_caps).map(Some)
    }

    fn at_quantifier(&self) -> bool {
        match self.peek().and_then(char::from_u32) {
            Some('*' | '+' | '?') => true,
            Some('{') => self.try_brace(self.i).is_some(),
            _ => false,
        }
    }

    /// `{n}`, `{n,}` or `{n,m}` at index i: (min, max, index after).
    fn try_brace(&self, mut i: usize) -> Option<(u32, u32, usize)> {
        let p = self.p;
        if p.get(i) != Some(&('{' as u32)) {
            return None;
        }
        i += 1;
        let num = |i: &mut usize| -> Option<u32> {
            let s = *i;
            let mut v: u64 = 0;
            while let Some(&d) = p.get(*i) {
                if !(0x30..=0x39).contains(&d) {
                    break;
                }
                v = (v * 10 + (d - 0x30) as u64).min(INF as u64);
                *i += 1;
            }
            (*i > s).then_some(v as u32)
        };
        let min = num(&mut i)?;
        let max = if p.get(i) == Some(&(',' as u32)) {
            i += 1;
            num(&mut i).unwrap_or(INF)
        } else {
            min
        };
        if p.get(i) != Some(&('}' as u32)) {
            return None;
        }
        Some((min, max, i + 1))
    }

    fn quantified(&mut self, atom: Node, start_caps: u32) -> PResult<Node> {
        let (min, max) = match self.peek().and_then(char::from_u32) {
            Some('*') => {
                self.i += 1;
                (0, INF)
            }
            Some('+') => {
                self.i += 1;
                (1, INF)
            }
            Some('?') => {
                self.i += 1;
                (0, 1)
            }
            Some('{') => match self.try_brace(self.i) {
                Some((a, b, next)) => {
                    self.i = next;
                    if a > b {
                        return Err("numbers out of order in {} quantifier".into());
                    }
                    (a, b)
                }
                None => {
                    if self.u {
                        return Err("Incomplete quantifier".into());
                    }
                    return Ok(atom);
                }
            },
            _ => return Ok(atom),
        };
        let greedy = !self.eat('?');
        if matches!(atom, Node::Bol | Node::Eol | Node::WordB(_))
            || matches!(atom, Node::Look { ahead: false, .. })
        {
            return Err("Nothing to repeat".into());
        }
        Ok(Node::Repeat {
            node: Box::new(atom),
            min,
            max,
            greedy,
            caps: (start_caps, self.ncaps),
        })
    }

    fn group_name(&mut self) -> PResult<String> {
        let mut name = String::new();
        loop {
            let Some(c) = self.peek() else {
                return Err("Invalid capture group name".into());
            };
            self.i += 1;
            if c == '>' as u32 {
                break;
            }
            let c = if c == '\\' as u32 {
                if !self.eat('u') {
                    return Err("Invalid capture group name".into());
                }
                self.unicode_escape_body(true)?
                    .ok_or("Invalid Unicode escape")?
            } else {
                self.surrogate_pair(c)
            };
            let ok = if name.is_empty() {
                is_id_start(c)
            } else {
                is_id_part(c)
            };
            if !ok {
                return Err("Invalid capture group name".into());
            }
            name.push(char::from_u32(c).ok_or("Invalid capture group name")?);
        }
        if name.is_empty() {
            return Err("Invalid capture group name".into());
        }
        Ok(name)
    }

    /// Combine a high surrogate in the pattern with a following low one.
    fn surrogate_pair(&mut self, c: u32) -> u32 {
        if (0xd800..0xdc00).contains(&c) {
            if let Some(lo) = self.peek() {
                if (0xdc00..0xe000).contains(&lo) {
                    self.i += 1;
                    return 0x10000 + ((c - 0xd800) << 10) + (lo - 0xdc00);
                }
            }
        }
        c
    }

    fn atom(&mut self) -> PResult<Node> {
        let c = self.peek().unwrap();
        let ch = char::from_u32(c).unwrap_or('\u{fffd}');
        match ch {
            '.' => {
                self.i += 1;
                Ok(Node::Dot)
            }
            '(' => {
                self.i += 1;
                if self.eat('?') {
                    if self.eat(':') {
                        let inner = self.disjunction()?;
                        if !self.eat(')') {
                            return Err("Unterminated group".into());
                        }
                        return Ok(inner);
                    }
                    if self.eat('<') {
                        let name = self.group_name()?;
                        if self.names.iter().any(|(n, _)| *n == name) {
                            return Err("Duplicate capture group name".into());
                        }
                        self.ncaps += 1;
                        let idx = self.ncaps;
                        self.names.push((name, idx));
                        let inner = self.disjunction()?;
                        if !self.eat(')') {
                            return Err("Unterminated group".into());
                        }
                        return Ok(Node::Group(Box::new(inner), idx));
                    }
                    return Err("Invalid group".into());
                }
                self.ncaps += 1;
                let idx = self.ncaps;
                let inner = self.disjunction()?;
                if !self.eat(')') {
                    return Err("Unterminated group".into());
                }
                Ok(Node::Group(Box::new(inner), idx))
            }
            ')' => Err("Unmatched ')'".into()),
            '[' => {
                self.i += 1;
                self.class()
            }
            '*' | '+' | '?' => Err("Nothing to repeat".into()),
            '{' => {
                if self.u || self.try_brace(self.i).is_some() {
                    return Err(if self.u {
                        "Lone quantifier brackets".into()
                    } else {
                        "Nothing to repeat".into()
                    });
                }
                self.i += 1;
                Ok(Node::Char(c))
            }
            '}' | ']' if self.u => Err("Lone quantifier brackets".into()),
            '\\' => {
                self.i += 1;
                self.atom_escape()
            }
            _ => {
                self.i += 1;
                let c = if self.u { self.surrogate_pair(c) } else { c };
                Ok(Node::Char(c))
            }
        }
    }

    fn hex(&mut self, n: usize) -> Option<u32> {
        let mut v = 0;
        for k in 0..n {
            let d = char::from_u32(self.peek_at(k)?)?.to_digit(16)?;
            v = v * 16 + d;
        }
        self.i += n;
        Some(v)
    }

    /// After `\u`: XXXX, {X…} (unicode mode) and surrogate pairs.
    fn unicode_escape_body(&mut self, unicode: bool) -> PResult<Option<u32>> {
        if unicode && self.is('{') {
            let save = self.i;
            self.i += 1;
            let mut v: u32 = 0;
            let mut n = 0;
            while let Some(d) = self
                .peek()
                .and_then(char::from_u32)
                .and_then(|c| c.to_digit(16))
            {
                v = v.saturating_mul(16).saturating_add(d);
                n += 1;
                self.i += 1;
            }
            if n == 0 || !self.eat('}') || v > 0x10ffff {
                self.i = save;
                return Err("Invalid Unicode escape".into());
            }
            return Ok(Some(v));
        }
        let Some(v) = self.hex(4) else {
            return Ok(None);
        };
        if unicode
            && (0xd800..0xdc00).contains(&v)
            && self.peek() == Some('\\' as u32)
            && self.peek_at(1) == Some('u' as u32)
        {
            let save = self.i;
            self.i += 2;
            match self.hex(4) {
                Some(lo) if (0xdc00..0xe000).contains(&lo) => {
                    return Ok(Some(0x10000 + ((v - 0xd800) << 10) + (lo - 0xdc00)))
                }
                _ => self.i = save,
            }
        }
        Ok(Some(v))
    }

    /// CharacterEscape shared by atoms and classes (after the backslash).
    /// Returns None when the escape is not a character escape.
    fn char_escape(&mut self, in_class: bool) -> PResult<Option<u32>> {
        let Some(c) = self.peek() else {
            return Err("\\ at end of pattern".into());
        };
        let ch = char::from_u32(c).unwrap_or('\u{fffd}');
        let v = match ch {
            't' => 9,
            'n' => 10,
            'v' => 11,
            'f' => 12,
            'r' => 13,
            'c' => {
                match self.peek_at(1).and_then(char::from_u32) {
                    Some(l) if l.is_ascii_alphabetic() => {
                        self.i += 2;
                        return Ok(Some(l as u32 % 32));
                    }
                    Some(l) if in_class && !self.u && (l.is_ascii_digit() || l == '_') => {
                        self.i += 2;
                        return Ok(Some(l as u32 % 32));
                    }
                    _ => {
                        if self.u {
                            return Err("Invalid unicode escape".into());
                        }
                        // Annex B: "\c" is a literal backslash; 'c' is read next
                        return Ok(Some('\\' as u32));
                    }
                }
            }
            '0' if !self.peek_at(1).is_some_and(|d| (0x30..=0x39).contains(&d)) => 0,
            '0'..='7' if !self.u => {
                // legacy octal (in atoms only when it can't be a backreference)
                let mut v = 0u32;
                let mut n = 0;
                while n < 3 {
                    match self
                        .peek_at(n)
                        .and_then(char::from_u32)
                        .and_then(|c| c.to_digit(8))
                    {
                        Some(d) if v * 8 + d <= 0o377 => {
                            v = v * 8 + d;
                            n += 1;
                        }
                        _ => break,
                    }
                }
                self.i += n;
                return Ok(Some(v));
            }
            'x' => {
                self.i += 1;
                return match self.hex(2) {
                    Some(v) => Ok(Some(v)),
                    None if self.u => Err("Invalid escape".into()),
                    None => Ok(Some('x' as u32)),
                };
            }
            'u' => {
                self.i += 1;
                return match self.unicode_escape_body(self.u)? {
                    Some(v) => Ok(Some(v)),
                    None if self.u => Err("Invalid Unicode escape".into()),
                    None => Ok(Some('u' as u32)),
                };
            }
            '-' if self.u && in_class => '-' as u32,
            _ if is_syntax_char(c) => c,
            _ => {
                if self.u {
                    return Err("Invalid escape".into());
                }
                if ch == 'k' && self.named {
                    return Err("Invalid named reference".into());
                }
                // identity escape
                self.i += 1;
                return Ok(Some(self.surrogate_pair(c)));
            }
        };
        self.i += 1;
        Ok(Some(v))
    }

    /// `\d \D \w \W \s \S \p{…} \P{…}` (after the backslash).
    fn class_escape(&mut self) -> PResult<Option<CharSet>> {
        let Some(c) = self.peek().and_then(char::from_u32) else {
            return Ok(None);
        };
        let max = self.max_char();
        let set = match c {
            'd' => CharSet::digits(),
            'D' => CharSet::digits().complement(max),
            'w' => CharSet::word(self.u && self.ignore_case),
            'W' => CharSet::word(self.u && self.ignore_case).complement(max),
            's' => CharSet::space(),
            'S' => CharSet::space().complement(max),
            'p' | 'P' if self.u => {
                self.i += 1;
                if !self.eat('{') {
                    return Err("Invalid property name".into());
                }
                let mut name = String::new();
                while let Some(x) = self.peek() {
                    self.i += 1;
                    if x == '}' as u32 {
                        break;
                    }
                    name.push(char::from_u32(x).unwrap_or('?'));
                }
                let set =
                    property_set(&name).ok_or_else(|| format!("Invalid property name {name}"))?;
                return Ok(Some(if c == 'P' { set.complement(max) } else { set }));
            }
            _ => return Ok(None),
        };
        self.i += 1;
        Ok(Some(set))
    }

    fn atom_escape(&mut self) -> PResult<Node> {
        let Some(c) = self.peek() else {
            return Err("\\ at end of pattern".into());
        };
        let ch = char::from_u32(c).unwrap_or('\u{fffd}');
        // backreferences
        if ch.is_ascii_digit() && ch != '0' {
            let save = self.i;
            let mut v: u32 = 0;
            while let Some(d) = self
                .peek()
                .and_then(char::from_u32)
                .and_then(|c| c.to_digit(10))
            {
                v = v.saturating_mul(10).saturating_add(d);
                self.i += 1;
            }
            if v <= self.total_caps {
                return Ok(Node::BackRef(v));
            }
            if self.u {
                return Err("Invalid escape".into());
            }
            self.i = save;
            if ch == '8' || ch == '9' {
                self.i += 1;
                return Ok(Node::Char(c));
            }
            return Ok(Node::Char(self.char_escape(false)?.unwrap()));
        }
        if ch == 'k' && (self.u || self.named) {
            self.i += 1;
            if !self.eat('<') {
                return Err("Invalid named reference".into());
            }
            let name = self.group_name()?;
            return Ok(Node::NamedRef(name));
        }
        if let Some(set) = self.class_escape()? {
            return Ok(Node::Class(set, false));
        }
        match self.char_escape(false)? {
            Some(v) => Ok(Node::Char(v)),
            None => Err("Invalid escape".into()),
        }
    }

    /// One class atom: a character or a set (escapes like `\d`).
    fn class_atom(&mut self) -> PResult<Result<u32, CharSet>> {
        let Some(c) = self.peek() else {
            return Err("Unterminated character class".into());
        };
        if c == '\\' as u32 {
            self.i += 1;
            if self.eat('b') {
                return Ok(Ok(8));
            }
            if self.v && self.is('q') && self.peek_at(1) == Some('{' as u32) {
                // \q{…} string alternatives: single characters only
                self.i += 2;
                let mut set = CharSet::default();
                while let Some(x) = self.peek() {
                    self.i += 1;
                    if x == '}' as u32 {
                        break;
                    }
                    if x != '|' as u32 {
                        set.add(x, x);
                    }
                }
                return Ok(Err(set));
            }
            if let Some(set) = self.class_escape()? {
                return Ok(Err(set));
            }
            return match self.char_escape(true)? {
                Some(v) => Ok(Ok(v)),
                None => Err("Invalid class escape".into()),
            };
        }
        self.i += 1;
        if self.v && c == '[' as u32 {
            // nested class (unicodeSets): union only
            let (set, neg) = self.class_body()?;
            return Ok(Err(if neg {
                set.complement(self.max_char())
            } else {
                set
            }));
        }
        Ok(Ok(if self.u { self.surrogate_pair(c) } else { c }))
    }

    /// Body of `[...]` after the `[`: (set, negated).
    fn class_body(&mut self) -> PResult<(CharSet, bool)> {
        if !crate::stack::ok() {
            return Err(crate::stack::MESSAGE.into());
        }
        let negated = self.eat('^');
        let mut set = CharSet::default();
        loop {
            match self.peek() {
                None => return Err("Unterminated character class".into()),
                Some(0x5d) => {
                    self.i += 1;
                    break;
                }
                _ => {}
            }
            if self.v
                && ((self.is('-') && self.peek_at(1) == Some('-' as u32))
                    || (self.is('&') && self.peek_at(1) == Some('&' as u32)))
            {
                // set subtraction / intersection with a following operand
                let sub = self.is('-');
                self.i += 2;
                let rhs = match self.class_atom()? {
                    Ok(c) => CharSet {
                        ranges: vec![(c, c)],
                    },
                    Err(s) => s,
                };
                set.normalize();
                set = if sub {
                    set_difference(&set, &rhs, self.max_char())
                } else {
                    set_intersection(&set, &rhs, self.max_char())
                };
                continue;
            }
            let a = self.class_atom()?;
            if self.is('-') && self.peek_at(1).is_some_and(|x| x != ']' as u32) {
                self.i += 1;
                let b = self.class_atom()?;
                match (a, b) {
                    (Ok(lo), Ok(hi)) => {
                        if lo > hi {
                            return Err("Range out of order in character class".into());
                        }
                        set.add(lo, hi);
                    }
                    (a, b) => {
                        if self.u {
                            return Err("Invalid character class".into());
                        }
                        // Annex B: [\d-x] is \d, '-' and 'x'
                        for x in [a, b] {
                            match x {
                                Ok(c) => set.add(c, c),
                                Err(s) => set.add_set(&s),
                            }
                        }
                        set.add('-' as u32, '-' as u32);
                    }
                }
                continue;
            }
            match a {
                Ok(c) => set.add(c, c),
                Err(s) => set.add_set(&s),
            }
        }
        set.normalize();
        Ok((set, negated))
    }

    fn class(&mut self) -> PResult<Node> {
        let (set, negated) = self.class_body()?;
        Ok(Node::Class(set, negated))
    }
}

fn set_difference(a: &CharSet, b: &CharSet, max: u32) -> CharSet {
    let nb = b.complement(max);
    set_intersection(a, &nb, max)
}

fn set_intersection(a: &CharSet, b: &CharSet, _max: u32) -> CharSet {
    let mut b = b.clone();
    b.normalize();
    let mut out = CharSet::default();
    for &(alo, ahi) in &a.ranges {
        for &(blo, bhi) in &b.ranges {
            let lo = alo.max(blo);
            let hi = ahi.min(bhi);
            if lo <= hi {
                out.add(lo, hi);
            }
        }
    }
    out.normalize();
    out
}

// ------------------------------------------------------------------ properties

thread_local! {
    static PROPS: RefCell<HashMap<String, Rc<CharSet>>> = RefCell::new(HashMap::new());
}

fn script_ranges(name: &str) -> Option<&'static [(u32, u32)]> {
    Some(match name {
        "Latin" | "Latn" => &[
            (0x41, 0x5a),
            (0x61, 0x7a),
            (0xaa, 0xaa),
            (0xba, 0xba),
            (0xc0, 0xd6),
            (0xd8, 0xf6),
            (0xf8, 0x2b8),
            (0x2e0, 0x2e4),
            (0x1d00, 0x1d25),
            (0x1d2c, 0x1d5c),
            (0x1d62, 0x1d65),
            (0x1d6b, 0x1d77),
            (0x1d79, 0x1dbe),
            (0x1e00, 0x1eff),
            (0x2071, 0x2071),
            (0x207f, 0x207f),
            (0x2090, 0x209c),
            (0x212a, 0x212b),
            (0x2132, 0x2132),
            (0x214e, 0x214e),
            (0x2160, 0x2188),
            (0x2c60, 0x2c7f),
            (0xa722, 0xa787),
            (0xa78b, 0xa7ff),
            (0xab30, 0xab64),
            (0xfb00, 0xfb06),
            (0xff21, 0xff3a),
            (0xff41, 0xff5a),
        ],
        "Greek" | "Grek" => &[
            (0x370, 0x373),
            (0x375, 0x377),
            (0x37a, 0x37d),
            (0x37f, 0x37f),
            (0x384, 0x384),
            (0x386, 0x386),
            (0x388, 0x3e1),
            (0x3f0, 0x3ff),
            (0x1d26, 0x1d2a),
            (0x1f00, 0x1ffe),
            (0x2126, 0x2126),
        ],
        "Cyrillic" | "Cyrl" => &[
            (0x400, 0x52f),
            (0x1c80, 0x1c88),
            (0x1d2b, 0x1d2b),
            (0x2de0, 0x2dff),
            (0xa640, 0xa69f),
        ],
        "Armenian" | "Armn" => &[
            (0x531, 0x556),
            (0x559, 0x58a),
            (0x58d, 0x58f),
            (0xfb13, 0xfb17),
        ],
        "Hebrew" | "Hebr" => &[
            (0x591, 0x5c7),
            (0x5d0, 0x5ea),
            (0x5ef, 0x5f4),
            (0xfb1d, 0xfb4f),
        ],
        "Arabic" | "Arab" => &[
            (0x600, 0x604),
            (0x606, 0x60b),
            (0x60d, 0x61a),
            (0x61c, 0x61e),
            (0x620, 0x63f),
            (0x641, 0x64a),
            (0x656, 0x66f),
            (0x671, 0x6dc),
            (0x6de, 0x6ff),
            (0x750, 0x77f),
            (0x8a0, 0x8ff),
            (0xfb50, 0xfdff),
            (0xfe70, 0xfefc),
        ],
        "Devanagari" | "Deva" => &[(0x900, 0x97f), (0xa8e0, 0xa8ff)],
        "Thai" => &[(0xe01, 0xe3a), (0xe40, 0xe5b)],
        "Hangul" | "Hang" => &[
            (0x1100, 0x11ff),
            (0x3131, 0x318e),
            (0xa960, 0xa97f),
            (0xac00, 0xd7a3),
            (0xd7b0, 0xd7ff),
            (0xffa0, 0xffdc),
        ],
        "Hiragana" | "Hira" => &[(0x3041, 0x3096), (0x309d, 0x309f), (0x1b001, 0x1b11f)],
        "Katakana" | "Kana" => &[
            (0x30a1, 0x30fa),
            (0x30fd, 0x30ff),
            (0x31f0, 0x31ff),
            (0x32d0, 0x32fe),
            (0x3300, 0x3357),
            (0xff66, 0xff6f),
            (0xff71, 0xff9d),
        ],
        "Han" | "Hani" => &[
            (0x2e80, 0x2e99),
            (0x2e9b, 0x2ef3),
            (0x2f00, 0x2fd5),
            (0x3005, 0x3005),
            (0x3007, 0x3007),
            (0x3021, 0x3029),
            (0x3038, 0x303b),
            (0x3400, 0x4dbf),
            (0x4e00, 0x9fff),
            (0xf900, 0xfa6d),
            (0xfa70, 0xfad9),
            (0x20000, 0x2a6df),
            (0x2a700, 0x2ebe0),
            (0x2f800, 0x2fa1f),
            (0x30000, 0x3134a),
        ],
        _ => return None,
    })
}

const EMOJI: &[(u32, u32)] = &[
    (0x23, 0x23),
    (0x2a, 0x2a),
    (0x30, 0x39),
    (0xa9, 0xa9),
    (0xae, 0xae),
    (0x203c, 0x203c),
    (0x2049, 0x2049),
    (0x2122, 0x2122),
    (0x2139, 0x2139),
    (0x2194, 0x21aa),
    (0x231a, 0x23ff),
    (0x24c2, 0x24c2),
    (0x25aa, 0x25fe),
    (0x2600, 0x27bf),
    (0x2934, 0x2935),
    (0x2b05, 0x2b55),
    (0x3030, 0x3030),
    (0x303d, 0x303d),
    (0x3297, 0x3299),
    (0x1f000, 0x1faff),
];
const EMOJI_PRESENTATION: &[(u32, u32)] = &[
    (0x231a, 0x231b),
    (0x23e9, 0x23ec),
    (0x23f0, 0x23f0),
    (0x23f3, 0x23f3),
    (0x25fd, 0x25fe),
    (0x2614, 0x2615),
    (0x2648, 0x2653),
    (0x267f, 0x267f),
    (0x2693, 0x2693),
    (0x26a1, 0x26a1),
    (0x26aa, 0x26ab),
    (0x26bd, 0x26be),
    (0x26c4, 0x26c5),
    (0x26ce, 0x26ce),
    (0x26d4, 0x26d4),
    (0x26ea, 0x26ea),
    (0x26f2, 0x26f5),
    (0x26fa, 0x26fd),
    (0x2705, 0x2705),
    (0x270a, 0x270b),
    (0x2728, 0x2728),
    (0x274c, 0x274e),
    (0x2753, 0x2757),
    (0x2795, 0x2797),
    (0x27b0, 0x27bf),
    (0x2b1b, 0x2b1c),
    (0x2b50, 0x2b55),
    (0x1f004, 0x1f004),
    (0x1f0cf, 0x1f0cf),
    (0x1f18e, 0x1f19a),
    (0x1f1e6, 0x1f1ff),
    (0x1f201, 0x1f251),
    (0x1f300, 0x1f64f),
    (0x1f680, 0x1f6ff),
    (0x1f7e0, 0x1f7f0),
    (0x1f90c, 0x1f9ff),
    (0x1fa70, 0x1faff),
];

/// A Unicode property as a set (computed once per thread).
fn property_set(name: &str) -> Option<CharSet> {
    if let Some(s) = PROPS.with(|p| p.borrow().get(name).cloned()) {
        return Some((*s).clone());
    }
    let (key, value) = match name.split_once('=') {
        Some((k, v)) => (k, Some(v)),
        None => (name, None),
    };
    let mut set = CharSet::default();
    let from_pred = |set: &mut CharSet, f: &dyn Fn(char) -> bool| {
        let mut start: Option<u32> = None;
        for cp in 0..=0x10ffffu32 {
            let hit = char::from_u32(cp).map(f).unwrap_or(false);
            match (hit, start) {
                (true, None) => start = Some(cp),
                (false, Some(s)) => {
                    set.add(s, cp - 1);
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = start {
            set.add(s, 0x10ffff);
        }
    };
    match (key, value) {
        ("Script" | "sc" | "Script_Extensions" | "scx", Some(v)) => {
            for &(a, b) in script_ranges(v)? {
                set.add(a, b);
            }
        }
        ("General_Category" | "gc", Some(v)) | (v, None) => {
            let pred: Box<dyn Fn(char) -> bool> = match v {
                "L" | "Letter" => {
                    Box::new(|c: char| c.is_alphabetic() && !c.is_numeric() && !is_mark(c))
                }
                "Alphabetic" | "Alpha" => Box::new(|c: char| c.is_alphabetic()),
                "Lu" | "Uppercase_Letter" | "Uppercase" | "Upper" => {
                    Box::new(|c: char| c.is_uppercase())
                }
                "Ll" | "Lowercase_Letter" | "Lowercase" | "Lower" => {
                    Box::new(|c: char| c.is_lowercase())
                }
                "Lt" | "Titlecase_Letter" => Box::new(
                    |c: char| matches!(c, '\u{1c5}' | '\u{1c8}' | '\u{1cb}' | '\u{1f2}' | '\u{1f88}'..='\u{1f8f}' | '\u{1f98}'..='\u{1f9f}' | '\u{1fa8}'..='\u{1faf}' | '\u{1fbc}' | '\u{1fcc}' | '\u{1ffc}'),
                ),
                "N" | "Number" => Box::new(|c: char| c.is_numeric()),
                "Nd" | "Decimal_Number" | "digit" => {
                    Box::new(|c: char| c.is_numeric() && is_decimal_digit(c))
                }
                "M" | "Mark" | "Combining_Mark" => Box::new(is_mark),
                "Mn" | "Nonspacing_Mark" => Box::new(is_mark),
                "P" | "Punctuation" | "punct" => Box::new(is_punctuation),
                "S" | "Symbol" => Box::new(|c: char| is_symbol(c)),
                "Sm" | "Math_Symbol" => Box::new(
                    |c: char| matches!(c, '+' | '<' | '=' | '>' | '|' | '~' | '¬' | '±' | '×' | '÷' | '\u{2200}'..='\u{22ff}' | '\u{27c0}'..='\u{27ef}' | '\u{2980}'..='\u{2aff}'),
                ),
                "Sc" | "Currency_Symbol" => {
                    Box::new(|c: char| matches!(c, '$' | '¢'..='¥' | '\u{20a0}'..='\u{20c0}'))
                }
                "Z" | "Separator" => Box::new(|c: char| c.is_whitespace() && !c.is_control()),
                "Zs" | "Space_Separator" => Box::new(|c: char| {
                    matches!(
                        c,
                        ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
                            ..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
                    )
                }),
                "White_Space" | "space" => Box::new(|c: char| c.is_whitespace()),
                "C" | "Other" | "Cc" | "Control" | "cntrl" => Box::new(|c: char| c.is_control()),
                "Any" => Box::new(|_| true),
                "ASCII" => Box::new(|c: char| c.is_ascii()),
                "ASCII_Hex_Digit" | "AHex" | "Hex_Digit" | "Hex" => {
                    Box::new(|c: char| c.is_ascii_hexdigit())
                }
                "Ideographic" | "Ideo" => Box::new(
                    |c: char| matches!(c as u32, 0x3006 | 0x3007 | 0x3021..=0x3029 | 0x3038..=0x303a | 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff | 0x20000..=0x3134f),
                ),
                "Emoji" | "Extended_Pictographic" | "ExtPict" => {
                    for &(a, b) in EMOJI {
                        set.add(a, b);
                    }
                    set.normalize();
                    PROPS.with(|p| {
                        p.borrow_mut()
                            .insert(name.to_string(), Rc::new(set.clone()))
                    });
                    return Some(set);
                }
                "Emoji_Presentation" | "EPres" => {
                    for &(a, b) in EMOJI_PRESENTATION {
                        set.add(a, b);
                    }
                    set.normalize();
                    PROPS.with(|p| {
                        p.borrow_mut()
                            .insert(name.to_string(), Rc::new(set.clone()))
                    });
                    return Some(set);
                }
                _ => {
                    // Script names may also appear bare in \p{…} with Script_Extensions only via key; be lenient
                    let r = script_ranges(v)?;
                    for &(a, b) in r {
                        set.add(a, b);
                    }
                    set.normalize();
                    PROPS.with(|p| {
                        p.borrow_mut()
                            .insert(name.to_string(), Rc::new(set.clone()))
                    });
                    return Some(set);
                }
            };
            from_pred(&mut set, &*pred);
        }
        _ => return None,
    }
    set.normalize();
    PROPS.with(|p| {
        p.borrow_mut()
            .insert(name.to_string(), Rc::new(set.clone()))
    });
    Some(set)
}

fn is_mark(c: char) -> bool {
    matches!(c as u32, 0x300..=0x36f | 0x483..=0x489 | 0x591..=0x5bd | 0x610..=0x61a | 0x64b..=0x65f | 0x900..=0x903 | 0x93a..=0x94f | 0x1ab0..=0x1aff | 0x1dc0..=0x1dff | 0x20d0..=0x20ff | 0xfe00..=0xfe0f | 0xfe20..=0xfe2f | 0xe0100..=0xe01ef)
}

fn is_decimal_digit(c: char) -> bool {
    let cp = c as u32;
    // the Nd blocks are runs of ten starting at a code point ending in 0 (hex) or 6
    c.is_ascii_digit()
        || matches!(cp, 0x660..=0x669 | 0x6f0..=0x6f9 | 0x7c0..=0x7c9 | 0x966..=0x96f | 0x9e6..=0x9ef | 0xa66..=0xa6f | 0xae6..=0xaef | 0xb66..=0xb6f | 0xbe6..=0xbef | 0xc66..=0xc6f | 0xce6..=0xcef | 0xd66..=0xd6f | 0xe50..=0xe59 | 0xed0..=0xed9 | 0xf20..=0xf29 | 0x1040..=0x1049 | 0x17e0..=0x17e9 | 0x1810..=0x1819 | 0xff10..=0xff19 | 0x1d7ce..=0x1d7ff)
}

fn is_punctuation(c: char) -> bool {
    c.is_ascii_punctuation() && !matches!(c, '$' | '+' | '<' | '=' | '>' | '^' | '`' | '|' | '~')
        || matches!(c as u32, 0xa1 | 0xa7 | 0xab | 0xb6 | 0xb7 | 0xbb | 0xbf | 0x37e | 0x387 | 0x55a..=0x55f | 0x589 | 0x5be | 0x5c0 | 0x5c3 | 0x5c6 | 0x5f3 | 0x5f4 | 0x60c | 0x60d | 0x61b | 0x61f | 0x66a..=0x66d | 0x2010..=0x2027 | 0x2030..=0x2043 | 0x2045..=0x2051 | 0x2053..=0x205e | 0x3001..=0x3003 | 0x3008..=0x3011 | 0x3014..=0x301f | 0xfe10..=0xfe19 | 0xfe30..=0xfe52 | 0xff01..=0xff03 | 0xff05..=0xff0a | 0xff0c..=0xff0f | 0xff1a | 0xff1b | 0xff1f | 0xff20 | 0xff3b..=0xff3d | 0xff3f | 0xff5b | 0xff5d)
}

fn is_symbol(c: char) -> bool {
    matches!(c, '$' | '+' | '<' | '=' | '>' | '^' | '`' | '|' | '~' | '¢'..='©' | '¬' | '®'..='±' | '´' | '¸' | '×' | '÷')
        || matches!(c as u32, 0x2044 | 0x2052 | 0x20a0..=0x20c0 | 0x2100..=0x214f | 0x2190..=0x23ff | 0x2500..=0x27bf | 0x2900..=0x2bff | 0x1f000..=0x1faff)
}

// ------------------------------------------------------------------ program

#[derive(Debug, Clone, Copy)]
enum Inst {
    Char(u32),
    CharFold(u32),
    Any,
    AnyNoNl,
    Class(u32),
    Bol,
    Eol,
    BolM,
    EolM,
    WordB(bool),
    /// Continue at .0; on failure resume at .1.
    Split(u32, u32),
    Jmp(u32),
    Save(u32),
    /// Clear capture slots [a, b).
    Reset(u32, u32),
    /// regs[r] = pos (for the empty-iteration check).
    Mark(u32),
    /// Fail when an iteration consumed nothing.
    Progress(u32),
    BackRef(u32),
    Look(u32),
    Match,
}

#[derive(Debug)]
struct Sub {
    insts: Vec<Inst>,
    backward: bool,
    negate: bool,
}

#[derive(Debug)]
struct ClassInst {
    set: CharSet,
    negated: bool,
}

/// A compiled regular expression.
#[derive(Debug)]
pub struct Regex {
    subs: Vec<Sub>,
    classes: Vec<ClassInst>,
    nregs: usize,
    /// Capturing groups including group 0.
    pub ncaps: usize,
    /// Named groups in order of appearance: (name, group index).
    pub names: Vec<(String, u32)>,
    pub flags: Flags,
    /// The match must begin with this code unit (fast scan).
    first: Option<u16>,
    /// Starts with `^` (non-multiline): only position 0 can match.
    anchored: bool,
}

const MAX_INSTS: usize = 2_000_000;

struct Compiler<'a> {
    flags: Flags,
    subs: Vec<Sub>,
    classes: Vec<ClassInst>,
    nregs: u32,
    names: &'a [(String, u32)],
    size: usize,
}

fn can_be_empty(n: &Node) -> bool {
    match n {
        Node::Empty
        | Node::Bol
        | Node::Eol
        | Node::WordB(_)
        | Node::Look { .. }
        | Node::BackRef(_)
        | Node::NamedRef(_) => true,
        Node::Char(_) | Node::Dot | Node::Class(..) => false,
        Node::Seq(v) => v.iter().all(can_be_empty),
        Node::Alt(v) => v.iter().any(can_be_empty),
        Node::Group(x, _) => can_be_empty(x),
        Node::Repeat { node, min, .. } => *min == 0 || can_be_empty(node),
    }
}

impl<'a> Compiler<'a> {
    fn new_sub(&mut self, backward: bool, negate: bool) -> usize {
        self.subs.push(Sub {
            insts: Vec::new(),
            backward,
            negate,
        });
        self.subs.len() - 1
    }

    fn emit(&mut self, s: usize, i: Inst) -> PResult<u32> {
        self.size += 1;
        if self.size > MAX_INSTS {
            return Err("Regular expression too large".into());
        }
        self.subs[s].insts.push(i);
        Ok(self.subs[s].insts.len() as u32 - 1)
    }

    fn here(&self, s: usize) -> u32 {
        self.subs[s].insts.len() as u32
    }

    fn patch(&mut self, s: usize, at: u32, target: u32, second: bool) {
        match &mut self.subs[s].insts[at as usize] {
            Inst::Split(a, b) => {
                if second {
                    *b = target
                } else {
                    *a = target
                }
            }
            Inst::Jmp(a) => *a = target,
            _ => unreachable!(),
        }
    }

    fn fold(&self, c: u32) -> u32 {
        fold(c, self.flags.full_unicode())
    }

    fn node(&mut self, s: usize, n: &Node) -> PResult<()> {
        if !crate::stack::ok() {
            return Err(crate::stack::MESSAGE.into());
        }
        let backward = self.subs[s].backward;
        match n {
            Node::Empty => {}
            Node::Char(c) => {
                let i = if self.flags.ignore_case {
                    Inst::CharFold(self.fold(*c))
                } else {
                    Inst::Char(*c)
                };
                // a lone astral char without /u matches its two code units
                if !self.flags.full_unicode() && *c > 0xffff {
                    let hi = 0xd800 + ((c - 0x10000) >> 10);
                    let lo = 0xdc00 + ((c - 0x10000) & 0x3ff);
                    let (a, b) = if backward { (lo, hi) } else { (hi, lo) };
                    self.emit(s, Inst::Char(a))?;
                    self.emit(s, Inst::Char(b))?;
                } else {
                    self.emit(s, i)?;
                }
            }
            Node::Dot => {
                self.emit(
                    s,
                    if self.flags.dot_all {
                        Inst::Any
                    } else {
                        Inst::AnyNoNl
                    },
                )?;
            }
            Node::Class(set, neg) => {
                self.classes.push(ClassInst {
                    set: set.clone(),
                    negated: *neg,
                });
                let idx = self.classes.len() as u32 - 1;
                self.emit(s, Inst::Class(idx))?;
            }
            Node::Seq(v) => {
                if backward {
                    for x in v.iter().rev() {
                        self.node(s, x)?;
                    }
                } else {
                    for x in v {
                        self.node(s, x)?;
                    }
                }
            }
            Node::Alt(v) => {
                let mut ends = Vec::new();
                for (k, x) in v.iter().enumerate() {
                    if k + 1 < v.len() {
                        let sp = self.emit(s, Inst::Split(0, 0))?;
                        let body = self.here(s);
                        self.patch(s, sp, body, false);
                        self.node(s, x)?;
                        ends.push(self.emit(s, Inst::Jmp(0))?);
                        let next = self.here(s);
                        self.patch(s, sp, next, true);
                    } else {
                        self.node(s, x)?;
                    }
                }
                let end = self.here(s);
                for e in ends {
                    self.patch(s, e, end, false);
                }
            }
            Node::Group(x, idx) => {
                let (open, close) = (2 * idx, 2 * idx + 1);
                let (first, second) = if backward {
                    (close, open)
                } else {
                    (open, close)
                };
                self.emit(s, Inst::Save(first))?;
                self.node(s, x)?;
                self.emit(s, Inst::Save(second))?;
            }
            Node::Repeat {
                node,
                min,
                max,
                greedy,
                caps,
            } => {
                let reset = caps.0 < caps.1;
                let empty = can_be_empty(node);
                let body = |c: &mut Self, check: bool| -> PResult<()> {
                    let reg = if check {
                        let r = c.nregs;
                        c.nregs += 1;
                        c.emit(s, Inst::Mark(r))?;
                        Some(r)
                    } else {
                        None
                    };
                    if reset {
                        c.emit(s, Inst::Reset(2 * (caps.0 + 1), 2 * (caps.1 + 1)))?;
                    }
                    c.node(s, node)?;
                    if let Some(r) = reg {
                        c.emit(s, Inst::Progress(r))?;
                    }
                    Ok(())
                };
                let fixed = (*min).min(if *max == INF { *min } else { *max });
                if fixed as usize > MAX_INSTS {
                    return Err("Regular expression too large".into());
                }
                for _ in 0..fixed {
                    body(self, false)?;
                }
                if *max == INF {
                    // L1: split(L2, L3); L2: body; jmp L1; L3:
                    let l1 = self.emit(s, Inst::Split(0, 0))?;
                    let l2 = self.here(s);
                    body(self, empty)?;
                    self.emit(s, Inst::Jmp(l1))?;
                    let l3 = self.here(s);
                    if *greedy {
                        self.patch(s, l1, l2, false);
                        self.patch(s, l1, l3, true);
                    } else {
                        self.patch(s, l1, l3, false);
                        self.patch(s, l1, l2, true);
                    }
                } else {
                    let optional = max - fixed;
                    if optional as usize > MAX_INSTS {
                        return Err("Regular expression too large".into());
                    }
                    let mut splits = Vec::new();
                    for _ in 0..optional {
                        let sp = self.emit(s, Inst::Split(0, 0))?;
                        let b = self.here(s);
                        splits.push((sp, b));
                        body(self, empty)?;
                    }
                    let end = self.here(s);
                    for (sp, b) in splits {
                        if *greedy {
                            self.patch(s, sp, b, false);
                            self.patch(s, sp, end, true);
                        } else {
                            self.patch(s, sp, end, false);
                            self.patch(s, sp, b, true);
                        }
                    }
                }
            }
            Node::Bol => {
                self.emit(
                    s,
                    if self.flags.multiline {
                        Inst::BolM
                    } else {
                        Inst::Bol
                    },
                )?;
            }
            Node::Eol => {
                self.emit(
                    s,
                    if self.flags.multiline {
                        Inst::EolM
                    } else {
                        Inst::Eol
                    },
                )?;
            }
            Node::WordB(b) => {
                self.emit(s, Inst::WordB(*b))?;
            }
            Node::Look {
                node,
                ahead,
                negate,
            } => {
                let sub = self.new_sub(!*ahead, *negate);
                self.node(sub, node)?;
                self.emit(sub, Inst::Match)?;
                self.emit(s, Inst::Look(sub as u32))?;
            }
            Node::BackRef(n) => {
                self.emit(s, Inst::BackRef(*n))?;
            }
            Node::NamedRef(name) => {
                let Some(&(_, idx)) = self.names.iter().find(|(n, _)| n == name) else {
                    return Err("Invalid named capture referenced".into());
                };
                self.emit(s, Inst::BackRef(idx))?;
            }
        }
        Ok(())
    }
}

/// Case-insensitive canonical form of a character.
pub fn fold(c: u32, unicode: bool) -> u32 {
    if c < 128 {
        let b = c as u8;
        return if unicode {
            b.to_ascii_lowercase() as u32
        } else {
            b.to_ascii_uppercase() as u32
        };
    }
    let Some(ch) = char::from_u32(c) else {
        return c;
    };
    if unicode {
        // simple case folding, approximated by lowercasing
        let mut l = ch.to_lowercase();
        match (l.next(), l.next()) {
            (Some(x), None) => x as u32,
            _ => c,
        }
    } else {
        // Canonicalize (non-unicode): toUppercase, unless that leaves the
        // BMP, maps to several characters or maps non-ASCII to ASCII
        let mut u = ch.to_uppercase();
        match (u.next(), u.next()) {
            (Some(x), None) if (x as u32) <= 0xffff && (x as u32) >= 128 => x as u32,
            _ => c,
        }
    }
}

fn first_unit(n: &Node, ignore_case: bool) -> Option<u16> {
    match n {
        Node::Char(c) if !ignore_case && *c <= 0xffff && !(0xd800..0xe000).contains(c) => {
            Some(*c as u16)
        }
        Node::Seq(v) => v.first().and_then(|x| first_unit(x, ignore_case)),
        Node::Group(x, _) => first_unit(x, ignore_case),
        Node::Repeat { node, min, .. } if *min > 0 => first_unit(node, ignore_case),
        _ => None,
    }
}

fn starts_anchored(n: &Node) -> bool {
    match n {
        Node::Bol => true,
        Node::Seq(v) => v.first().is_some_and(starts_anchored),
        Node::Group(x, _) => starts_anchored(x),
        Node::Alt(v) => v.iter().all(starts_anchored),
        _ => false,
    }
}

impl Regex {
    /// Compile `pattern` (UTF-16) with `flags`. Errors are SyntaxError
    /// messages.
    pub fn new(pattern: &[u16], flags: Flags) -> Result<Regex, String> {
        let _entry = crate::stack::Entry::new();
        let u = flags.full_unicode();
        let chars: Vec<u32> = pattern.iter().map(|&x| x as u32).collect();
        let mut p = Parser {
            p: &chars,
            i: 0,
            u,
            v: flags.unicode_sets,
            ignore_case: flags.ignore_case,
            ncaps: 0,
            total_caps: 0,
            named: false,
            names: Vec::new(),
        };
        p.prescan();
        if flags.unicode_sets || flags.unicode {
            p.named = p.named || u;
        }
        let tree = p.disjunction()?;
        if p.i < chars.len() {
            return Err(if chars[p.i] == ')' as u32 {
                "Unmatched ')'".into()
            } else {
                "Unexpected character".into()
            });
        }
        let names = std::mem::take(&mut p.names);
        let ncaps = p.ncaps as usize + 1;
        let mut c = Compiler {
            flags,
            subs: Vec::new(),
            classes: Vec::new(),
            nregs: 0,
            names: &names,
            size: 0,
        };
        let main = c.new_sub(false, false);
        c.node(main, &tree)?;
        c.emit(main, Inst::Match)?;
        let first = first_unit(&tree, flags.ignore_case);
        let anchored = !flags.multiline && starts_anchored(&tree);
        Ok(Regex {
            subs: c.subs,
            classes: c.classes,
            nregs: c.nregs as usize,
            ncaps,
            names,
            flags,
            first,
            anchored,
        })
    }

    /// Match at `start` (sticky) or search from `start`. Returns the
    /// capture positions: `caps[2*i]..caps[2*i+1]` for group i, `None`
    /// when unmatched. Err when the step budget runs out.
    pub fn exec(
        &self,
        input: &[u16],
        start: usize,
    ) -> Result<Option<Vec<Option<(usize, usize)>>>, Exhausted> {
        let mut m = Matcher {
            re: self,
            input,
            steps: 0,
            unicode: self.flags.full_unicode(),
            pool: Vec::new(),
        };
        let mut caps = vec![UNSET; self.ncaps * 2];
        let mut regs = vec![UNSET; self.nregs];
        let mut s = start;
        loop {
            if s > input.len() {
                return Ok(None);
            }
            if self.anchored && s > 0 && !self.flags.sticky {
                return Ok(None);
            }
            if !self.flags.sticky {
                if let Some(f) = self.first {
                    match input[s..].iter().position(|&x| x == f) {
                        Some(k) => s += k,
                        None => return Ok(None),
                    }
                }
            }
            caps.iter_mut().for_each(|c| *c = UNSET);
            if let Some(end) = m.run(0, s, &mut caps, &mut regs)? {
                caps[0] = s;
                caps[1] = end;
                let out = (0..self.ncaps)
                    .map(|i| {
                        let (a, b) = (caps[2 * i], caps[2 * i + 1]);
                        (a != UNSET && b != UNSET).then_some((a.min(b), a.max(b)))
                    })
                    .collect();
                return Ok(Some(out));
            }
            if self.flags.sticky {
                return Ok(None);
            }
            s = advance(input, s, m.unicode);
        }
    }
}

/// AdvanceStringIndex.
pub fn advance(input: &[u16], i: usize, unicode: bool) -> usize {
    if unicode
        && i + 1 < input.len()
        && (0xd800..0xdc00).contains(&input[i])
        && (0xdc00..0xe000).contains(&input[i + 1])
    {
        i + 2
    } else {
        i + 1
    }
}

/// The matcher ran out of steps (catastrophic backtracking).
#[derive(Debug)]
pub struct Exhausted;

const UNSET: usize = usize::MAX;
const STEP_LIMIT: u64 = 50_000_000;

enum Bt {
    Alt(u32, usize),
    Cap(u32, usize),
    Reg(u32, usize),
}

struct Matcher<'a> {
    re: &'a Regex,
    input: &'a [u16],
    steps: u64,
    unicode: bool,
    /// Backtrack stacks reused across attempts and lookarounds.
    pool: Vec<Vec<Bt>>,
}

fn is_line_term(c: u16) -> bool {
    matches!(c, 0x0a | 0x0d | 0x2028 | 0x2029)
}

impl<'a> Matcher<'a> {
    #[inline]
    fn next(&self, pos: usize, backward: bool) -> Option<(u32, usize)> {
        let s = self.input;
        if backward {
            if pos == 0 {
                return None;
            }
            let u = s[pos - 1];
            if self.unicode
                && (0xdc00..0xe000).contains(&u)
                && pos >= 2
                && (0xd800..0xdc00).contains(&s[pos - 2])
            {
                let c = 0x10000 + (((s[pos - 2] as u32) - 0xd800) << 10) + (u as u32 - 0xdc00);
                return Some((c, pos - 2));
            }
            Some((u as u32, pos - 1))
        } else {
            let u = *s.get(pos)?;
            if self.unicode
                && (0xd800..0xdc00).contains(&u)
                && pos + 1 < s.len()
                && (0xdc00..0xe000).contains(&s[pos + 1])
            {
                let c = 0x10000 + (((u as u32) - 0xd800) << 10) + (s[pos + 1] as u32 - 0xdc00);
                return Some((c, pos + 2));
            }
            Some((u as u32, pos + 1))
        }
    }

    fn is_word(&self, pos: usize) -> bool {
        let Some(&c) = self.input.get(pos) else {
            return false;
        };
        let c = c as u32;
        matches!(c, 0x30..=0x39 | 0x41..=0x5a | 0x5f | 0x61..=0x7a)
            || (self.re.flags.ignore_case && self.unicode && (c == 0x17f || c == 0x212a))
    }

    fn class_match(&self, ci: &ClassInst, c: u32) -> bool {
        let mut hit = ci.set.contains(c);
        if !hit && self.re.flags.ignore_case {
            if let Some(ch) = char::from_u32(c) {
                let f = fold(c, self.unicode);
                hit = ci.set.contains(f)
                    || {
                        let mut lo = ch.to_lowercase();
                        let mut up = ch.to_uppercase();
                        matches!((lo.next(), lo.next()), (Some(x), None) if ci.set.contains(x as u32))
                            || matches!((up.next(), up.next()), (Some(x), None) if ci.set.contains(x as u32))
                    };
            }
        }
        hit != ci.negated
    }

    /// Run sub-program `si` at `pos`. Some(end) on success (captures in
    /// `caps` updated), None on failure (captures restored).
    fn run(
        &mut self,
        si: usize,
        pos: usize,
        caps: &mut [usize],
        regs: &mut [usize],
    ) -> Result<Option<usize>, Exhausted> {
        let mut stack = self.pool.pop().unwrap_or_default();
        let r = self.run_with(si, pos, caps, regs, &mut stack);
        stack.clear();
        self.pool.push(stack);
        r
    }

    fn run_with(
        &mut self,
        si: usize,
        pos: usize,
        caps: &mut [usize],
        regs: &mut [usize],
        stack: &mut Vec<Bt>,
    ) -> Result<Option<usize>, Exhausted> {
        let sub = &self.re.subs[si];
        let insts = &sub.insts;
        let backward = sub.backward;
        let fold_u = self.unicode;
        let mut pc: usize = 0;
        let mut pos = pos;
        loop {
            self.steps += 1;
            if self.steps > STEP_LIMIT {
                return Err(Exhausted);
            }
            let ok = match insts[pc] {
                Inst::Char(c) => match self.next(pos, backward) {
                    Some((x, np)) if x == c => {
                        pos = np;
                        true
                    }
                    _ => false,
                },
                Inst::CharFold(c) => match self.next(pos, backward) {
                    Some((x, np)) if x == c || fold(x, fold_u) == c => {
                        pos = np;
                        true
                    }
                    _ => false,
                },
                Inst::Any => match self.next(pos, backward) {
                    Some((_, np)) => {
                        pos = np;
                        true
                    }
                    None => false,
                },
                Inst::AnyNoNl => match self.next(pos, backward) {
                    Some((x, np)) if !(x <= 0xffff && is_line_term(x as u16)) => {
                        pos = np;
                        true
                    }
                    _ => false,
                },
                Inst::Class(ci) => match self.next(pos, backward) {
                    Some((x, np)) if self.class_match(&self.re.classes[ci as usize], x) => {
                        pos = np;
                        true
                    }
                    _ => false,
                },
                Inst::Bol => pos == 0,
                Inst::Eol => pos == self.input.len(),
                Inst::BolM => pos == 0 || is_line_term(self.input[pos - 1]),
                Inst::EolM => pos == self.input.len() || is_line_term(self.input[pos]),
                Inst::WordB(want) => {
                    let a = pos > 0 && self.is_word(pos - 1);
                    let b = self.is_word(pos);
                    (a != b) == want
                }
                Inst::Split(a, b) => {
                    stack.push(Bt::Alt(b, pos));
                    pc = a as usize;
                    continue;
                }
                Inst::Jmp(a) => {
                    pc = a as usize;
                    continue;
                }
                Inst::Save(slot) => {
                    stack.push(Bt::Cap(slot, caps[slot as usize]));
                    caps[slot as usize] = pos;
                    true
                }
                Inst::Reset(a, b) => {
                    for slot in a..b.min(caps.len() as u32) {
                        if caps[slot as usize] != UNSET {
                            stack.push(Bt::Cap(slot, caps[slot as usize]));
                            caps[slot as usize] = UNSET;
                        }
                    }
                    true
                }
                Inst::Mark(r) => {
                    stack.push(Bt::Reg(r, regs[r as usize]));
                    regs[r as usize] = pos;
                    true
                }
                Inst::Progress(r) => regs[r as usize] != pos,
                Inst::BackRef(n) => {
                    let (a, b) = (caps[2 * n as usize], caps[2 * n as usize + 1]);
                    if a == UNSET || b == UNSET {
                        true
                    } else {
                        let (a, b) = (a.min(b), a.max(b));
                        let len = b - a;
                        let inp = self.input;
                        let range = if backward {
                            pos.checked_sub(len).map(|st| (st, pos))
                        } else {
                            (pos + len <= inp.len()).then_some((pos, pos + len))
                        };
                        match range {
                            Some((st, en)) => {
                                let eq = if self.re.flags.ignore_case {
                                    inp[a..b].iter().zip(&inp[st..en]).all(|(&x, &y)| {
                                        x == y || fold(x as u32, fold_u) == fold(y as u32, fold_u)
                                    })
                                } else {
                                    inp[a..b] == inp[st..en]
                                };
                                if eq {
                                    pos = if backward { st } else { en };
                                }
                                eq
                            }
                            None => false,
                        }
                    }
                }
                Inst::Look(li) => {
                    let negate = self.re.subs[li as usize].negate;
                    let snapshot: Vec<usize> = caps.to_vec();
                    let r = self.run(li as usize, pos, caps, regs)?;
                    match (r.is_some(), negate) {
                        (true, false) => {
                            for (i, old) in snapshot.iter().enumerate() {
                                if caps[i] != *old {
                                    stack.push(Bt::Cap(i as u32, *old));
                                }
                            }
                            true
                        }
                        (true, true) => {
                            caps.copy_from_slice(&snapshot);
                            false
                        }
                        (false, false) => false,
                        (false, true) => true,
                    }
                }
                Inst::Match => return Ok(Some(pos)),
            };
            if ok {
                pc += 1;
                continue;
            }
            // backtrack
            loop {
                match stack.pop() {
                    None => return Ok(None),
                    Some(Bt::Cap(slot, old)) => caps[slot as usize] = old,
                    Some(Bt::Reg(r, old)) => regs[r as usize] = old,
                    Some(Bt::Alt(npc, npos)) => {
                        pc = npc as usize;
                        pos = npos;
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn find(p: &str, f: &str, s: &str) -> Option<Vec<Option<String>>> {
        let re = Regex::new(&u(p), Flags::parse(&u(f)).unwrap())
            .unwrap_or_else(|e| panic!("/{p}/{f}: {e}"));
        let input = u(s);
        re.exec(&input, 0).unwrap().map(|caps| {
            caps.into_iter()
                .map(|c| c.map(|(a, b)| String::from_utf16_lossy(&input[a..b])))
                .collect()
        })
    }

    fn m(p: &str, s: &str) -> Option<String> {
        find(p, "", s).map(|v| v[0].clone().unwrap())
    }

    #[test]
    fn basics() {
        assert_eq!(m("abc", "xxabcxx").as_deref(), Some("abc"));
        assert_eq!(m("a|b|c", "zzc").as_deref(), Some("c"));
        assert_eq!(m("a*", "aaab").as_deref(), Some("aaa"));
        assert_eq!(m("a*?b", "aaab").as_deref(), Some("aaab"));
        assert_eq!(m("a+?", "aaa").as_deref(), Some("a"));
        assert_eq!(m("a{2,3}", "aaaa").as_deref(), Some("aaa"));
        assert_eq!(m("a{2,}", "aaaaa").as_deref(), Some("aaaaa"));
        assert_eq!(m("a{2}", "a"), None);
        assert_eq!(m("^b", "ab"), None);
        assert_eq!(m("b$", "ab").as_deref(), Some("b"));
        assert_eq!(m("\\bfoo\\b", "a foo b").as_deref(), Some("foo"));
        assert_eq!(m("[a-c]+", "xxabcabd").as_deref(), Some("abcab"));
        assert_eq!(m("[^a-c]+", "abcxyz").as_deref(), Some("xyz"));
        assert_eq!(m("\\d+\\.\\d*", "v12.5x").as_deref(), Some("12.5"));
        assert_eq!(m(".+", "ab\ncd").as_deref(), Some("ab"));
        assert_eq!(m("x{", "x{").as_deref(), Some("x{"));
        assert_eq!(m("]", "]").as_deref(), Some("]"));
    }

    #[test]
    fn groups_and_backrefs() {
        assert_eq!(
            find("(a)(b)?", "", "ac"),
            Some(vec![Some("a".into()), Some("a".into()), None])
        );
        assert_eq!(
            find("(?:(a)|b)+", "", "ab"),
            Some(vec![Some("ab".into()), None])
        );
        assert_eq!(
            find("(\\w)\\1", "", "abccd").unwrap()[0].as_deref(),
            Some("cc")
        );
        assert_eq!(
            find("(?<y>\\d{4})-\\k<y>", "", "2020-2020").unwrap()[1].as_deref(),
            Some("2020")
        );
        assert_eq!(
            find("(a*)*b", "", "aab").unwrap()[0].as_deref(),
            Some("aab")
        );
        assert_eq!(
            find("(a*)+", "", "b").unwrap(),
            vec![Some("".into()), Some("".into())]
        );
        assert_eq!(
            find("(z)((a+)?(b+)?(c))*", "", "zaacbbbcac").unwrap(),
            vec![
                Some("zaacbbbcac".into()),
                Some("z".into()),
                Some("ac".into()),
                Some("a".into()),
                None,
                Some("c".into())
            ]
        );
    }

    #[test]
    fn lookaround() {
        assert_eq!(m("a(?=b)", "acab").as_deref(), Some("a"));
        assert_eq!(m("a(?!b)", "abac").as_deref(), Some("a"));
        assert_eq!(m("(?<=\\$)\\d+", "cost $42").as_deref(), Some("42"));
        assert_eq!(m("(?<!\\$)\\b\\d+", "$4 7").as_deref(), Some("7"));
        assert_eq!(
            find("(?=(a+))", "", "baaabac").unwrap()[1].as_deref(),
            Some("aaa")
        );
        assert_eq!(
            find("(?<=(\\d+)(\\d+))$", "", "1053").unwrap()[1..],
            [Some("1".into()), Some("053".into())]
        );
    }

    #[test]
    fn flags() {
        assert_eq!(
            find("ABC", "i", "xabcx").unwrap()[0].as_deref(),
            Some("abc")
        );
        assert_eq!(
            find("[a-z]+", "i", "XYZ").unwrap()[0].as_deref(),
            Some("XYZ")
        );
        assert_eq!(find("^b", "m", "a\nb").unwrap()[0].as_deref(), Some("b"));
        assert_eq!(
            find("a.b", "s", "a\nb").unwrap()[0].as_deref(),
            Some("a\nb")
        );
        assert_eq!(find("^.$", "u", "😀").unwrap()[0].as_deref(), Some("😀"));
        assert_eq!(find("^.$", "", "😀"), None);
        assert_eq!(
            find("\\u{1F600}", "u", "x😀").unwrap()[0].as_deref(),
            Some("😀")
        );
        assert_eq!(
            find("\\p{Lu}+", "u", "abCDe").unwrap()[0].as_deref(),
            Some("CD")
        );
        assert_eq!(
            find("\\p{Script=Greek}", "u", "aβc").unwrap()[0].as_deref(),
            Some("β")
        );
        assert_eq!(
            find("[😀-😂]", "u", "😁").unwrap()[0].as_deref(),
            Some("😁")
        );
    }

    #[test]
    fn errors() {
        for (p, f) in [
            ("(", ""),
            ("a)", ""),
            ("[b-a]", ""),
            ("*", ""),
            ("a{2,1}", ""),
            ("\\k<x>(?<y>.)", ""),
            ("\\u{110000}", "u"),
            ("\\c", "u"),
            ("(?<a>.)(?<a>.)", ""),
        ] {
            assert!(
                Regex::new(&u(p), Flags::parse(&u(f)).unwrap()).is_err(),
                "/{p}/{f} should fail"
            );
        }
        assert!(Flags::parse(&u("gg")).is_none());
        assert!(Flags::parse(&u("x")).is_none());
    }

    #[test]
    fn annex_b() {
        assert_eq!(m("\\c", "\\c").as_deref(), Some("\\c"));
        assert_eq!(m("\\8", "8").as_deref(), Some("8"));
        assert_eq!(m("\\101", "A").as_deref(), Some("A"));
        assert_eq!(m("[\\d-z]+", "1-z").as_deref(), Some("1-z"));
        assert_eq!(m("\\k", "k").as_deref(), Some("k"));
        assert_eq!(m("a{,2}", "a{,2}").as_deref(), Some("a{,2}"));
    }

    #[test]
    fn catastrophic_backtracking_is_bounded() {
        let re = Regex::new(&u("(a+)+$"), Flags::default()).unwrap();
        let s = u(&("a".repeat(40) + "b"));
        assert!(re.exec(&s, 0).is_err());
    }
}
