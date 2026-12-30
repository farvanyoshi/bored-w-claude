//! A backtracking regular-expression engine for ECMAScript patterns.
//!
//! The pattern is parsed into a `Node` tree, compiled to a small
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
    /// MaybeSimpleCaseFolding: every member replaced by its simple case
    /// folding.
    fn fold_set(&self) -> CharSet {
        let mut base = self.clone();
        base.normalize();
        let mut remove = CharSet::default();
        let mut add = CharSet::default();
        for &(from, to) in crate::unicode_data::simple_case_folding() {
            if base.contains(from) {
                remove.add(from, from);
                add.add(to, to);
            }
        }
        remove.normalize();
        let mut out = set_difference(&base, &remove, 0x10ffff);
        out.add_set(&add);
        out.normalize();
        out
    }
    /// CharacterComplement in `v` mode: with `i`, only code points that
    /// are their own simple case folding count.
    fn v_complement(&self, ignore_case: bool) -> CharSet {
        let c = self.complement(0x10ffff);
        if !ignore_case {
            return c;
        }
        let mut keys = CharSet::default();
        for &(from, _) in crate::unicode_data::simple_case_folding() {
            keys.add(from, from);
        }
        keys.normalize();
        set_difference(&c, &keys, 0x10ffff)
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

/// Flag changes of a modifier group: `Some(on)` for each of `i`, `m`, `s`
/// it adds or removes.
#[derive(Debug, Clone, Copy, Default)]
struct Mods {
    i: Option<bool>,
    m: Option<bool>,
    s: Option<bool>,
}

#[derive(Debug, Clone)]
enum Node {
    Empty,
    Char(u32),
    Dot,
    Class(CharSet, bool),
    Seq(Vec<Node>),
    Alt(Vec<Node>),
    Group(Box<Node>, u32),
    /// `(?ims-ims:…)`: the inner node under changed flags.
    Mod(Box<Node>, Mods),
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
    /// A `v`-mode class that contains strings.
    Strs(Rc<VSet>),
}

/// The value of a `v`-mode class: single code points, and strings of
/// another length (the empty string included), longest first.
#[derive(Clone, Debug, Default)]
struct VSet {
    set: CharSet,
    strs: Vec<Vec<u32>>,
    /// Static MayContainStrings.
    ms: bool,
}

impl VSet {
    fn of(set: CharSet) -> VSet {
        VSet {
            set,
            ..VSet::default()
        }
    }
    fn add_string(&mut self, s: Vec<u32>) {
        if s.len() == 1 {
            self.set.add(s[0], s[0]);
        } else {
            self.strs.push(s);
        }
    }
    fn normalize(&mut self) {
        self.set.normalize();
        self.strs
            .sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        self.strs.dedup();
    }
    fn union(&mut self, o: &VSet) {
        self.set.add_set(&o.set);
        self.strs.extend(o.strs.iter().cloned());
        self.ms |= o.ms;
        self.normalize();
    }
    fn intersection(&self, o: &VSet) -> VSet {
        let mut r = VSet {
            set: set_intersection(&self.set, &o.set, 0x10ffff),
            strs: self
                .strs
                .iter()
                .filter(|s| o.strs.contains(s))
                .cloned()
                .collect(),
            ms: self.ms && o.ms,
        };
        r.normalize();
        r
    }
    fn difference(&self, o: &VSet) -> VSet {
        let mut r = VSet {
            set: set_difference(&self.set, &o.set, 0x10ffff),
            strs: self
                .strs
                .iter()
                .filter(|s| !o.strs.contains(s))
                .cloned()
                .collect(),
            ms: self.ms,
        };
        r.normalize();
        r
    }
}

/// An operand of a `v`-mode class: a character (a range may start there)
/// or a set.
enum VOp {
    Char(u32),
    Set(VSet),
}

/// Simple case folding of one code point.
pub fn simple_fold(c: u32) -> u32 {
    if c < 0x80 {
        return if (0x41..=0x5a).contains(&c) {
            c + 32
        } else {
            c
        };
    }
    let t = crate::unicode_data::simple_case_folding();
    match t.binary_search_by_key(&c, |&(a, _)| a) {
        Ok(i) => t[i].1,
        Err(_) => c,
    }
}

/// The strings of a property of strings (`\p{RGI_Emoji}`…).
fn string_property(name: &str) -> Option<Vec<Vec<u32>>> {
    let table = crate::unicode_data::string_properties();
    let parse = |text: &str| -> Vec<Vec<u32>> {
        text.split(' ')
            .map(|seq| {
                seq.split('.')
                    .map(|h| u32::from_str_radix(h, 16).unwrap_or(0))
                    .collect()
            })
            .collect()
    };
    if name == "RGI_Emoji" {
        let mut all = Vec::new();
        for (_, text) in table {
            all.extend(parse(text));
        }
        return Some(all);
    }
    table
        .iter()
        .find(|(n, _)| &**n == name)
        .map(|(_, text)| parse(text))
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

    /// After `(?` when a modifier follows: `ims` then optionally `-ims`, `:`.
    fn modifier_group(&mut self) -> PResult<Node> {
        let mut mods = Mods::default();
        let mut seen = [false; 3];
        let mut on = true;
        let mut any = false;
        loop {
            let Some(c) = self.peek().and_then(char::from_u32) else {
                return Err("Invalid group".into());
            };
            self.i += 1;
            let slot = match c {
                'i' => (&mut mods.i, 0),
                'm' => (&mut mods.m, 1),
                's' => (&mut mods.s, 2),
                '-' if on => {
                    on = false;
                    // the removal list is mandatory
                    if !any
                        && !matches!(self.peek().and_then(char::from_u32), Some('i' | 'm' | 's'))
                    {
                        return Err("Invalid group".into());
                    }
                    continue;
                }
                ':' => break,
                _ => return Err("Invalid group".into()),
            };
            if std::mem::replace(&mut seen[slot.1], true) {
                return Err("Repeated flag in regular expression modifiers".into());
            }
            *slot.0 = Some(on);
            any = true;
        }
        let old = self.ignore_case;
        if let Some(i) = mods.i {
            self.ignore_case = i;
        }
        let inner = self.disjunction();
        self.ignore_case = old;
        let inner = inner?;
        if !self.eat(')') {
            return Err("Unterminated group".into());
        }
        Ok(Node::Mod(Box::new(inner), mods))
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
                    if matches!(
                        self.peek().and_then(char::from_u32),
                        Some('i' | 'm' | 's' | '-')
                    ) {
                        return self.modifier_group();
                    }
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
                let name = self.property_name()?;
                let set =
                    property_set(&name).ok_or_else(|| format!("Invalid property name {name}"))?;
                return Ok(Some(if c == 'P' { set.complement(max) } else { set }));
            }
            _ => return Ok(None),
        };
        self.i += 1;
        Ok(Some(set))
    }

    /// At `p` or `P`: consume it and `{name}`, returning the name.
    fn property_name(&mut self) -> PResult<String> {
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
        Ok(name)
    }

    /// `\d \D \w \W \s \S \p{…} \P{…}` in `v` mode (after the backslash):
    /// folded for `i`, complements taken over the folded domain, and
    /// properties of strings allowed.
    fn v_class_escape(&mut self) -> PResult<Option<VSet>> {
        let Some(c) = self.peek().and_then(char::from_u32) else {
            return Ok(None);
        };
        let ic = self.ignore_case;
        let (set, neg) = match c {
            'd' | 'D' => (CharSet::digits(), c == 'D'),
            'w' | 'W' => (CharSet::word(ic), c == 'W'),
            's' | 'S' => (CharSet::space(), c == 'S'),
            'p' | 'P' => {
                let name = self.property_name()?;
                if let Some(strs) = string_property(&name) {
                    if c == 'P' {
                        return Err("Invalid property name".into());
                    }
                    let mut vs = VSet {
                        ms: true,
                        ..VSet::default()
                    };
                    for st in strs {
                        let st = if ic {
                            st.into_iter().map(simple_fold).collect()
                        } else {
                            st
                        };
                        vs.add_string(st);
                    }
                    vs.normalize();
                    return Ok(Some(vs));
                }
                let set =
                    property_set(&name).ok_or_else(|| format!("Invalid property name {name}"))?;
                return Ok(Some(self.v_finish_escape(set, c == 'P')));
            }
            _ => return Ok(None),
        };
        self.i += 1;
        Ok(Some(self.v_finish_escape(set, neg)))
    }

    fn v_finish_escape(&self, set: CharSet, neg: bool) -> VSet {
        let set = if self.ignore_case {
            set.fold_set()
        } else {
            set
        };
        VSet::of(if neg {
            set.v_complement(self.ignore_case)
        } else {
            set
        })
    }

    fn vset_node(&self, vs: VSet) -> Node {
        if vs.strs.is_empty() {
            Node::Class(vs.set, false)
        } else {
            Node::Strs(Rc::new(vs))
        }
    }

    /// A ClassSetCharacter.
    fn v_set_char(&mut self) -> PResult<u32> {
        let Some(c) = self.peek() else {
            return Err("Unterminated character class".into());
        };
        let ch = char::from_u32(c).unwrap_or('\u{fffd}');
        if ch == '\\' {
            self.i += 1;
            let Some(e) = self.peek() else {
                return Err("\\ at end of pattern".into());
            };
            let ech = char::from_u32(e).unwrap_or('\u{fffd}');
            if ech == 'b' {
                self.i += 1;
                return Ok(8);
            }
            if "&-!#%,:;<=>@`~".contains(ech) {
                self.i += 1;
                return Ok(e);
            }
            return self
                .char_escape(true)?
                .ok_or_else(|| "Invalid class escape".into());
        }
        if "()[]{}/-|".contains(ch) {
            return Err("Invalid character in character class".into());
        }
        if "&!#$%*+,.:;<=>?@^`~".contains(ch) && self.peek_at(1) == Some(c) {
            return Err("Invalid set operation in character class".into());
        }
        self.i += 1;
        Ok(self.surrogate_pair(c))
    }

    /// `\q{…}`, after the opening brace.
    fn v_string_disjunction(&mut self) -> PResult<VSet> {
        let mut out = VSet::default();
        let mut cur: Vec<u32> = Vec::new();
        loop {
            match self.peek() {
                None => return Err("Unterminated character class".into()),
                Some(x) if x == '}' as u32 || x == '|' as u32 => {
                    self.i += 1;
                    if cur.len() != 1 {
                        out.ms = true;
                    }
                    out.add_string(std::mem::take(&mut cur));
                    if x == '}' as u32 {
                        break;
                    }
                }
                _ => {
                    let c = self.v_set_char()?;
                    cur.push(if self.ignore_case { simple_fold(c) } else { c });
                }
            }
        }
        out.normalize();
        Ok(out)
    }

    fn v_operand(&mut self) -> PResult<VOp> {
        let Some(c) = self.peek() else {
            return Err("Unterminated character class".into());
        };
        if c == '[' as u32 {
            self.i += 1;
            return Ok(VOp::Set(self.v_class()?));
        }
        if c == '\\' as u32 {
            if self.peek_at(1) == Some('q' as u32) && self.peek_at(2) == Some('{' as u32) {
                self.i += 3;
                return Ok(VOp::Set(self.v_string_disjunction()?));
            }
            self.i += 1;
            if let Some(vs) = self.v_class_escape()? {
                return Ok(VOp::Set(vs));
            }
            self.i -= 1;
        }
        Ok(VOp::Char(self.v_set_char()?))
    }

    fn v_single(&self, op: VOp) -> VSet {
        match op {
            VOp::Set(s) => s,
            VOp::Char(c) => {
                let c = if self.ignore_case { simple_fold(c) } else { c };
                let mut s = CharSet::default();
                s.add(c, c);
                VSet::of(s)
            }
        }
    }

    fn v_at_operator(&self) -> Option<char> {
        match (
            self.peek().and_then(char::from_u32),
            self.peek_at(1).and_then(char::from_u32),
        ) {
            (Some('&'), Some('&')) => Some('&'),
            (Some('-'), Some('-')) => Some('-'),
            _ => None,
        }
    }

    /// After `[` in `v` mode, through the closing `]`.
    fn v_class(&mut self) -> PResult<VSet> {
        if !crate::stack::ok() {
            return Err(crate::stack::MESSAGE.into());
        }
        let negated = self.eat('^');
        let mut acc = self.v_contents()?;
        if negated {
            if acc.ms {
                return Err("Negated character class may contain strings".into());
            }
            acc = VSet::of(acc.set.v_complement(self.ignore_case));
        }
        Ok(acc)
    }

    fn v_contents(&mut self) -> PResult<VSet> {
        if self.eat(']') {
            return Ok(VSet::default());
        }
        let first = self.v_operand()?;
        if let Some(op) = self.v_at_operator() {
            let mut acc = self.v_single(first);
            loop {
                if self.eat(']') {
                    break;
                }
                if self.v_at_operator() != Some(op) {
                    return Err("Invalid set operation in character class".into());
                }
                self.i += 2;
                if op == '&' && self.is('&') {
                    return Err("Invalid set operation in character class".into());
                }
                let rhs = self.v_operand()?;
                let rhs = self.v_single(rhs);
                acc = if op == '&' {
                    acc.intersection(&rhs)
                } else {
                    acc.difference(&rhs)
                };
            }
            return Ok(acc);
        }
        let mut acc = VSet::default();
        let mut item = first;
        loop {
            match item {
                VOp::Char(a) if self.is('-') && self.peek_at(1) != Some('-' as u32) => {
                    self.i += 1;
                    let VOp::Char(b) = self.v_operand()? else {
                        return Err("Invalid character class".into());
                    };
                    if a > b {
                        return Err("Range out of order in character class".into());
                    }
                    let mut r = CharSet::default();
                    r.add(a, b);
                    let r = if self.ignore_case { r.fold_set() } else { r };
                    acc.set.add_set(&r);
                }
                other => {
                    let s = self.v_single(other);
                    acc.union(&s);
                }
            }
            if self.eat(']') {
                break;
            }
            if self.v_at_operator().is_some() {
                return Err("Invalid set operation in character class".into());
            }
            item = self.v_operand()?;
        }
        acc.normalize();
        Ok(acc)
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
        if self.v {
            if let Some(vs) = self.v_class_escape()? {
                return Ok(self.vset_node(vs));
            }
        } else if let Some(set) = self.class_escape()? {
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
            if let Some(set) = self.class_escape()? {
                return Ok(Err(set));
            }
            return match self.char_escape(true)? {
                Some(v) => Ok(Ok(v)),
                None => Err("Invalid class escape".into()),
            };
        }
        self.i += 1;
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
        if self.v {
            let vs = self.v_class()?;
            return Ok(self.vset_node(vs));
        }
        let (set, negated) = self.class_body()?;
        Ok(Node::Class(set, negated))
    }
}

fn set_difference(a: &CharSet, b: &CharSet, max: u32) -> CharSet {
    let nb = b.complement(max);
    set_intersection(a, &nb, max)
}

fn set_intersection(a: &CharSet, b: &CharSet, _max: u32) -> CharSet {
    let (mut a, mut b) = (a.clone(), b.clone());
    a.normalize();
    b.normalize();
    let mut out = CharSet::default();
    let (mut i, mut j) = (0, 0);
    while i < a.ranges.len() && j < b.ranges.len() {
        let (alo, ahi) = a.ranges[i];
        let (blo, bhi) = b.ranges[j];
        let (lo, hi) = (alo.max(blo), ahi.min(bhi));
        if lo <= hi {
            out.add(lo, hi);
        }
        if ahi < bhi {
            i += 1;
        } else {
            j += 1;
        }
    }
    out.normalize();
    out
}

// ------------------------------------------------------------------ properties

thread_local! {
    static PROPS: RefCell<HashMap<String, Rc<CharSet>>> = RefCell::new(HashMap::new());
}

/// The code points of `\p{name}`, where `name` is what stands between the
/// braces: a General_Category value or a binary property alone, or
/// `General_Category=`, `Script=` or `Script_Extensions=` (or their short
/// names) with a value. Names are matched exactly, as the specification
/// requires. The tables are generated: see `unicode_data.rs`.
fn property_set(name: &str) -> Option<CharSet> {
    use crate::unicode_data::{binary, general_category, script, script_extensions, Prop};
    if let Some(s) = PROPS.with(|p| p.borrow().get(name).cloned()) {
        return Some((*s).clone());
    }
    let find = |table: &'static [Prop], value: &str| {
        table
            .iter()
            .find(|p| p.names.iter().any(|n| &**n == value))
            .map(|p| &*p.ranges)
    };
    let ranges = match name.split_once('=') {
        Some(("General_Category" | "gc", v)) => find(general_category(), v)?,
        Some(("Script" | "sc", v)) => find(script(), v)?,
        Some(("Script_Extensions" | "scx", v)) => find(script_extensions(), v)?,
        Some(_) => return None,
        None => find(general_category(), name).or_else(|| find(binary(), name))?,
    };
    let mut set = CharSet::default();
    for &(lo, hi) in ranges {
        set.add(lo, hi);
    }
    set.normalize();
    PROPS.with(|p| {
        p.borrow_mut()
            .insert(name.to_string(), Rc::new(set.clone()))
    });
    Some(set)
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
    /// (want a boundary, ignore case)
    WordB(bool, bool),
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
    /// (group, ignore case)
    BackRef(u32, bool),
    Look(u32),
    /// A `v`-mode class with strings: index into `Regex::tries`.
    Strs(u32),
    Match,
}

/// The strings of a `v`-mode class as a trie, tried longest first.
#[derive(Debug)]
struct Trie {
    /// Per node: children sorted by code point, and whether a string ends.
    nodes: Vec<(Vec<(u32, u32)>, bool)>,
    /// One-code-point alternatives.
    singles: CharSet,
    /// The empty string is a member.
    empty: bool,
    ignore_case: bool,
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
    /// Unicode ignore-case: `set` is case folded; compare the folded input.
    exact: bool,
    ignore_case: bool,
}

/// A compiled regular expression.
#[derive(Debug)]
pub struct Regex {
    subs: Vec<Sub>,
    classes: Vec<ClassInst>,
    tries: Vec<Trie>,
    nregs: usize,
    /// Capturing groups including group 0.
    pub ncaps: usize,
    /// Named groups in order of appearance: (name, group index).
    pub names: Vec<(String, u32)>,
    pub flags: Flags,
    /// The match must begin with this code unit (fast scan).
    first: Option<u16>,
    /// The match must begin with an ASCII code unit in this 128-bit mask (fast scan).
    first_ascii: Option<[u64; 2]>,
    /// Starts with `^` (non-multiline): only position 0 can match.
    anchored: bool,
}

const MAX_INSTS: usize = 2_000_000;

struct Compiler<'a> {
    flags: Flags,
    subs: Vec<Sub>,
    classes: Vec<ClassInst>,
    tries: Vec<Trie>,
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
        Node::Strs(v) => v.strs.iter().any(|s| s.is_empty()),
        Node::Seq(v) => v.iter().all(can_be_empty),
        Node::Alt(v) => v.iter().any(can_be_empty),
        Node::Group(x, _) | Node::Mod(x, _) => can_be_empty(x),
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
            Node::Strs(vs) => {
                let mut nodes: Vec<(Vec<(u32, u32)>, bool)> = vec![(Vec::new(), false)];
                let mut edges: HashMap<(u32, u32), u32> = HashMap::new();
                let mut empty = false;
                for st in &vs.strs {
                    if st.is_empty() {
                        empty = true;
                        continue;
                    }
                    let mut at = 0u32;
                    let seq: Vec<u32> = if backward {
                        st.iter().rev().copied().collect()
                    } else {
                        st.clone()
                    };
                    for c in seq {
                        at = match edges.get(&(at, c)) {
                            Some(&n) => n,
                            None => {
                                nodes.push((Vec::new(), false));
                                let n = nodes.len() as u32 - 1;
                                edges.insert((at, c), n);
                                nodes[at as usize].0.push((c, n));
                                n
                            }
                        };
                    }
                    nodes[at as usize].1 = true;
                }
                for n in &mut nodes {
                    n.0.sort_unstable();
                }
                self.tries.push(Trie {
                    nodes,
                    singles: vs.set.clone(),
                    empty,
                    ignore_case: self.flags.ignore_case,
                });
                let idx = self.tries.len() as u32 - 1;
                self.emit(s, Inst::Strs(idx))?;
            }
            Node::Class(set, neg) => {
                let exact = self.flags.ignore_case && self.flags.full_unicode();
                let set = if exact && !self.flags.unicode_sets {
                    set.fold_set()
                } else {
                    set.clone()
                };
                self.classes.push(ClassInst {
                    set,
                    negated: *neg,
                    exact,
                    ignore_case: self.flags.ignore_case,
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
            Node::Mod(x, m) => {
                let old = self.flags;
                let f = &mut self.flags;
                f.ignore_case = m.i.unwrap_or(f.ignore_case);
                f.multiline = m.m.unwrap_or(f.multiline);
                f.dot_all = m.s.unwrap_or(f.dot_all);
                let r = self.node(s, x);
                self.flags = old;
                r?;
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
                self.emit(s, Inst::WordB(*b, self.flags.ignore_case))?;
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
                self.emit(s, Inst::BackRef(*n, self.flags.ignore_case))?;
            }
            Node::NamedRef(name) => {
                let Some(&(_, idx)) = self.names.iter().find(|(n, _)| n == name) else {
                    return Err("Invalid named capture referenced".into());
                };
                self.emit(s, Inst::BackRef(idx, self.flags.ignore_case))?;
            }
        }
        Ok(())
    }
}

/// Case-insensitive canonical form of a character.
pub fn fold(c: u32, unicode: bool) -> u32 {
    if unicode {
        return simple_fold(c);
    }
    if c < 128 {
        return (c as u8).to_ascii_uppercase() as u32;
    }
    let Some(ch) = char::from_u32(c) else {
        return c;
    };
    {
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

fn first_ascii_mask(n: &Node, ignore_case: bool) -> Option<[u64; 2]> {
    if ignore_case {
        return None;
    }
    match n {
        Node::Char(c) if *c < 128 => {
            let mut m = [0u64; 2];
            m[(*c >> 6) as usize] |= 1u64 << (*c & 63);
            Some(m)
        }
        Node::Class(set, false) if set.ranges.iter().all(|&(_, hi)| hi < 128) => {
            let mut m = [0u64; 2];
            for &(lo, hi) in &set.ranges {
                for c in lo..=hi {
                    m[(c >> 6) as usize] |= 1u64 << (c & 63);
                }
            }
            Some(m)
        }
        Node::Seq(v) => v.first().and_then(|x| first_ascii_mask(x, ignore_case)),
        Node::Group(x, _) => first_ascii_mask(x, ignore_case),
        Node::Repeat { node, min, .. } if *min > 0 => first_ascii_mask(node, ignore_case),
        Node::Alt(v) if !v.is_empty() => {
            let mut m = [0u64; 2];
            for x in v {
                let b = first_ascii_mask(x, ignore_case)?;
                m[0] |= b[0];
                m[1] |= b[1];
            }
            Some(m)
        }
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

/// Reusable working buffers for repeated [`Regex::exec_into`] calls.
#[derive(Default)]
pub struct Scratch {
    caps: Vec<usize>,
    regs: Vec<usize>,
    pool: Vec<Vec<Bt>>,
}

impl Scratch {
    pub fn caps(&self, ncaps: usize) -> Vec<Option<(usize, usize)>> {
        (0..ncaps).map(|i| self.cap(i)).collect()
    }
    pub fn cap(&self, i: usize) -> Option<(usize, usize)> {
        let (a, b) = (self.caps[2 * i], self.caps[2 * i + 1]);
        (a != UNSET && b != UNSET).then_some((a.min(b), a.max(b)))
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
            tries: Vec::new(),
            nregs: 0,
            names: &names,
            size: 0,
        };
        let main = c.new_sub(false, false);
        c.node(main, &tree)?;
        c.emit(main, Inst::Match)?;
        let first = first_unit(&tree, flags.ignore_case);
        let first_ascii = if first.is_some() {
            None
        } else {
            first_ascii_mask(&tree, flags.ignore_case)
        };
        let anchored = !flags.multiline && starts_anchored(&tree);
        Ok(Regex {
            subs: c.subs,
            classes: c.classes,
            tries: c.tries,
            nregs: c.nregs as usize,
            ncaps,
            names,
            flags,
            first,
            first_ascii,
            anchored,
        })
    }

    /// Match at `start` (sticky) or search from `start`, reusing `sc`.
    pub fn exec_into(
        &self,
        input: &[u16],
        start: usize,
        sc: &mut Scratch,
    ) -> Result<bool, Exhausted> {
        sc.caps.resize(self.ncaps * 2, UNSET);
        sc.regs.resize(self.nregs, UNSET);
        sc.regs.fill(UNSET);
        let mut m = Matcher {
            re: self,
            input,
            steps: 0,
            unicode: self.flags.full_unicode(),
            pool: std::mem::take(&mut sc.pool),
        };
        let mut s = start;
        let matched = loop {
            if s > input.len() {
                break false;
            }
            if self.anchored && s > 0 && !self.flags.sticky {
                break false;
            }
            if !self.flags.sticky {
                if let Some(f) = self.first {
                    match input[s..].iter().position(|&x| x == f) {
                        Some(k) => s += k,
                        None => break false,
                    }
                } else if let Some(mask) = self.first_ascii {
                    match input[s..]
                        .iter()
                        .position(|&x| x < 128 && (mask[(x >> 6) as usize] >> (x & 63)) & 1 != 0)
                    {
                        Some(k) => s += k,
                        None => break false,
                    }
                }
            }
            sc.caps.fill(UNSET);
            if let Some(end) = m.run(0, s, &mut sc.caps, &mut sc.regs)? {
                sc.caps[0] = s;
                sc.caps[1] = end;
                break true;
            }
            if self.flags.sticky {
                break false;
            }
            s = advance(input, s, m.unicode);
        };
        sc.pool = m.pool;
        Ok(matched)
    }

    /// Match at `start` (sticky) or search from `start`. Returns the
    /// capture positions: `caps[2*i]..caps[2*i+1]` for group i, `None`
    /// when unmatched. Err when the step budget runs out.
    pub fn exec(
        &self,
        input: &[u16],
        start: usize,
    ) -> Result<Option<Vec<Option<(usize, usize)>>>, Exhausted> {
        let mut sc = Scratch::default();
        if self.exec_into(input, start, &mut sc)? {
            Ok(Some(sc.caps(self.ncaps)))
        } else {
            Ok(None)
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

    fn is_word(&self, pos: usize, ic: bool) -> bool {
        let Some(&c) = self.input.get(pos) else {
            return false;
        };
        let c = c as u32;
        matches!(c, 0x30..=0x39 | 0x41..=0x5a | 0x5f | 0x61..=0x7a)
            || (ic && self.unicode && (c == 0x17f || c == 0x212a))
    }

    fn class_match(&self, ci: &ClassInst, c: u32) -> bool {
        if ci.exact {
            return ci.set.contains(simple_fold(c)) != ci.negated;
        }
        let mut hit = ci.set.contains(c);
        if !hit && ci.ignore_case {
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
                Inst::WordB(want, ic) => {
                    let a = pos > 0 && self.is_word(pos - 1, ic);
                    let b = self.is_word(pos, ic);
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
                Inst::BackRef(n, ic) => {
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
                                let eq = if ic {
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
                Inst::Strs(ti) => {
                    let t = &self.re.tries[ti as usize];
                    let ic = t.ignore_case;
                    // candidate ends, shortest first
                    let mut ends: Vec<usize> = Vec::new();
                    if t.empty {
                        ends.push(pos);
                    }
                    let (mut node, mut at, mut depth) = (0usize, pos, 0u32);
                    while let Some((c, np)) = self.next(at, backward) {
                        self.steps += 1;
                        let c = if ic { simple_fold(c) } else { c };
                        depth += 1;
                        if depth == 1 && t.singles.contains(c) {
                            ends.push(np);
                        }
                        let kids = &t.nodes[node].0;
                        match kids.binary_search_by_key(&c, |&(k, _)| k) {
                            Ok(i) => node = kids[i].1 as usize,
                            Err(_) => break,
                        }
                        if t.nodes[node].1 {
                            ends.push(np);
                        }
                        at = np;
                    }
                    match ends.pop() {
                        None => false,
                        Some(last) => {
                            for &e in &ends {
                                stack.push(Bt::Alt(pc as u32 + 1, e));
                            }
                            pos = last;
                            true
                        }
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
    fn modifiers() {
        assert_eq!(m("(?i:a)b", "Ab").as_deref(), Some("Ab"));
        assert_eq!(m("(?i:a)b", "AB"), None);
        assert_eq!(m("(?-i:a)b", "AB"), None);
        assert_eq!(
            find("(?-i:a)b", "i", "aB").unwrap()[0].as_deref(),
            Some("aB")
        );
        assert_eq!(find("(?s:.)", "", "\n").unwrap()[0].as_deref(), Some("\n"));
        assert_eq!(
            find("(?m:^b)", "", "a\nb").unwrap()[0].as_deref(),
            Some("b")
        );
        assert_eq!(m("(?m-s:^.$)", "x").as_deref(), Some("x"));
        assert_eq!(
            find("(a)(?i:\\1)", "", "aA").unwrap()[0].as_deref(),
            Some("aA")
        );
        assert!(find("(?:a)", "", "a").is_some());
        for bad in [
            "(?-:a)", "(?ii:a)", "(?i-i:a)", "(?x:a)", "(?i)", "(?i", "(?I:a)",
        ] {
            assert!(Regex::new(&u(bad), Flags::default()).is_err(), "{bad}");
        }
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

    fn mv(p: &str, f: &str, s: &str) -> Option<String> {
        find(p, f, s).map(|v| v[0].clone().unwrap())
    }

    fn bad(p: &str, f: &str) -> bool {
        Regex::new(&u(p), Flags::parse(&u(f)).unwrap()).is_err()
    }

    #[test]
    fn v_set_operations() {
        assert_eq!(mv("[\\w--[a-c]]+", "v", "abcdef").as_deref(), Some("def"));
        assert_eq!(mv("[\\w&&[a-c]]+", "v", "xabcx").as_deref(), Some("abc"));
        assert_eq!(mv("[[a-z]--[b-y]]+", "v", "abyz").as_deref(), Some("a"));
        assert_eq!(
            mv("[\\p{L}&&\\p{ASCII}]+", "v", "éabc").as_deref(),
            Some("abc")
        );
        assert_eq!(mv("[^[a-c]--b]+", "v", "bac").as_deref(), Some("b"));
        assert_eq!(mv("[[a-c][x-z]]+", "v", "-ayb-").as_deref(), Some("ayb"));
        assert!(bad("[a-c--b]+", "v"));
        assert_eq!(mv("[\\d--5]+", "v", "4567").as_deref(), Some("4"));
    }

    #[test]
    fn v_string_literals() {
        assert_eq!(mv("[\\q{abc|d|}x]", "v", "abc").as_deref(), Some("abc"));
        assert_eq!(
            mv("^[\\q{abc|ab|a}]+$", "v", "abcaba").as_deref(),
            Some("abcaba")
        );
        assert_eq!(mv("[\\q{abc|d}--\\q{d}]", "v", "d"), None);
        assert_eq!(
            mv("[\\q{abc|d}&&\\q{abc}]", "v", "xabc").as_deref(),
            Some("abc")
        );
        assert_eq!(mv("(?<=[\\q{ab}])c", "v", "abc").as_deref(), Some("c"));
        assert_eq!(mv("[\\q{}]", "v", "a").as_deref(), Some(""));
    }

    #[test]
    fn v_strings_properties() {
        assert!(mv("^\\p{RGI_Emoji}$", "v", "👨\u{200d}👩\u{200d}👧").is_some());
        assert!(mv("^\\p{Emoji_Keycap_Sequence}$", "v", "1\u{fe0f}\u{20e3}").is_some());
        assert!(mv("^\\p{RGI_Emoji_Flag_Sequence}$", "v", "🇨🇭").is_some());
        assert_eq!(mv("^\\p{RGI_Emoji_Flag_Sequence}$", "v", "🇨"), None);
        assert_eq!(mv("^[\\p{RGI_Emoji}--\\q{😀}]$", "v", "😀"), None);
        assert!(bad("\\p{RGI_Emoji}", "u"));
        assert!(bad("\\P{RGI_Emoji}", "v"));
        assert!(bad("[^\\p{RGI_Emoji}]", "v"));
        assert!(bad("[^\\q{ab}]", "v"));
        assert!(bad("[^[\\q{ab}]]", "v"));
        assert!(bad("[\\q{ab}--a]x[^\\q{ab}--a]", "v"));
        assert!(!bad("[^\\q{a|b}]", "v"));
    }

    #[test]
    fn v_syntax() {
        for p in [
            "[a&&&b]",
            "[a&&b--c]",
            "[ab&&c]",
            "[a-z&&b]",
            "[a--b&&c]",
            "[(]",
            "[)]",
            "[{]",
            "[}]",
            "[/]",
            "[-]",
            "[a-]",
            "[|]",
            "[a||b]",
            "[&&]",
            "[a&&]",
            "[--a]",
            "[!!]",
            "[##]",
            "[$$]",
            "[%%]",
            "[**]",
            "[++]",
            "[,,]",
            "[..]",
            "[::]",
            "[;;]",
            "[<<]",
            "[==]",
            "[>>]",
            "[??]",
            "[@@]",
            "[a^^]",
            "[``]",
            "[~~]",
            "[\\q]",
            "[\\q{a]",
            "[\\d-z]",
            "[a-\\d]",
            "\\q{a}",
            "[\\-a-]",
            "[[a]",
            "[b-a]",
            "[\\p{RGI_Emoji}-a]",
        ] {
            assert!(bad(p, "v"), "/{p}/v should fail");
        }
        for p in [
            "[\\&\\-\\!\\#\\%\\,\\:\\;\\<\\=\\>\\@\\`\\~]",
            "[a-z]",
            "[&]",
            "[!]",
            "[a&b]",
            "[\\(\\)\\[\\]\\{\\}\\/\\|\\\\]",
            "[\\q{a|b}]",
            "[]",
            "[^]",
            "[a&&b]",
            "[a--b]",
            "[[]]",
            "[\\b]",
            "[\\u{1F600}-\\u{1F64F}]",
        ] {
            assert!(!bad(p, "v"), "/{p}/v should parse");
        }
        assert_eq!(mv("[\\&\\-]+", "v", "x&-").as_deref(), Some("&-"));
        assert_eq!(mv("[^]", "v", "😀").as_deref(), Some("😀"));
        assert_eq!(mv("[]", "v", "a"), None);
    }

    #[test]
    fn v_case_folding() {
        assert_eq!(mv("[\\w--k]", "vi", "K"), None);
        assert_eq!(
            mv("[^\\P{Lowercase_Letter}]", "vi", "A").as_deref(),
            Some("A")
        );
        assert_eq!(mv("\\P{Lowercase_Letter}", "vi", "a"), None);
        assert_eq!(mv("[^\\P{Lowercase_Letter}]", "ui", "A"), None);
        assert_eq!(mv("[\\q{AbC}]", "vi", "aBc").as_deref(), Some("aBc"));
        assert_eq!(
            mv("[[a-z]&&k]", "vi", "\u{212a}").as_deref(),
            Some("\u{212a}")
        );
        assert_eq!(mv("\\W", "vi", "S"), None);
        assert_eq!(mv("[\\W]", "vi", "\u{17f}"), None);
        assert_eq!(mv("[^\\W]", "vi", "\u{17f}").as_deref(), Some("\u{17f}"));
        assert_eq!(mv("ǆ", "ui", "ǅ").as_deref(), Some("ǅ"));
    }

    #[test]
    fn catastrophic_backtracking_is_bounded() {
        let re = Regex::new(&u("(a+)+$"), Flags::default()).unwrap();
        let s = u(&("a".repeat(40) + "b"));
        assert!(re.exec(&s, 0).is_err());
    }
}
