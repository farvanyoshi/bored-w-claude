//! CSS parsing (Syntax Level 3 §5): component values, rules, at-rules and
//! declaration lists. Also handles CSS nesting (nested style rules inside
//! a declaration block) by flattening them with `&` substitution.

use std::sync::{Arc, OnceLock};

use crate::cascade::RuleSelector;
use crate::tokenizer::{tokenize, Token};

/// A component value: a token, a function with its arguments, or a
/// simple block (`(`, `[` or `{`).
#[derive(Clone, Debug, PartialEq)]
pub enum Cv {
    Tok(Token),
    Func(String, Vec<Cv>),
    Block(char, Vec<Cv>),
}

/// Lets two `Arc`s of the same custom properties compare by address, not entry
/// by entry. No CSS number is NaN.
impl Eq for Cv {}

impl Cv {
    pub fn is_ws(&self) -> bool {
        matches!(self, Cv::Tok(Token::Whitespace))
    }
    pub fn ident(&self) -> Option<&str> {
        match self {
            Cv::Tok(Token::Ident(s)) => Some(s),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Declaration {
    /// Lower-case property name (custom properties keep their case).
    pub name: String,
    pub value: Vec<Cv>,
    pub important: bool,
}

/// The selectors of a style rule, once they were needed: rules that are
/// compiled again share them.
#[derive(Clone, Debug, Default)]
pub struct ParsedOnce(pub(crate) OnceLock<Arc<[RuleSelector]>>);

impl PartialEq for ParsedOnce {
    // (they follow from the prelude)
    fn eq(&self, _: &ParsedOnce) -> bool {
        true
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Rule {
    Style {
        prelude: Vec<Cv>,
        decls: Arc<Vec<Declaration>>,
        selectors: ParsedOnce,
    },
    Media {
        query: Vec<Cv>,
        rules: Vec<Rule>,
    },
    Supports {
        condition: Vec<Cv>,
        rules: Vec<Rule>,
    },
    Import {
        url: String,
        media: Vec<Cv>,
        /// `layer` (an inner `None`) or `layer(name)`.
        layer: Option<Option<LayerName>>,
        /// `supports(...)`.
        supports: Option<Vec<Cv>>,
    },
    /// `@layer a, b.c;`
    LayerOrder(Vec<LayerName>),
    /// `@layer name? { ... }`
    Layer {
        name: Option<LayerName>,
        rules: Vec<Rule>,
    },
    /// `@container name? (condition) { ... }`
    Container {
        name: Option<String>,
        query: Vec<Cv>,
        rules: Vec<Rule>,
    },
    /// `@scope (start)? (to (end))? { ... }`
    Scope {
        start: Option<Vec<Cv>>,
        end: Option<Vec<Cv>>,
        rules: Vec<Rule>,
    },
    Keyframes(Keyframes),
    /// `@property`: a registered custom property.
    Property {
        name: String,
        inherits: bool,
        initial: Option<Vec<Cv>>,
    },
    /// Ignored (@font-face, @page, @starting-style, unknown).
    Other,
}

/// The parts of a (nested) layer name: `a.b`.
pub type LayerName = Vec<String>;

/// `@keyframes`: declarations by offset (0..1), in source order (a frame
/// with several offsets is listed once for each).
#[derive(Clone, Debug, PartialEq)]
pub struct Keyframes {
    pub name: String,
    pub frames: Vec<(f32, Arc<Vec<Declaration>>)>,
}

/// Deepest nesting of blocks and functions that is kept. Everything that
/// walks the component values afterwards recurses along this tree (and so
/// does dropping it), so the limit bounds their stack use too. Real style
/// sheets nest a handful of levels.
pub const MAX_NESTING: usize = 128;

fn consume_cvs(toks: &[Token], i: &mut usize, stop: Option<Token>, depth: usize) -> Vec<Cv> {
    let mut out = Vec::new();
    while *i < toks.len() {
        let t = &toks[*i];
        if Some(t) == stop.as_ref() {
            *i += 1;
            return out;
        }
        out.push(consume_cv(toks, i, depth));
    }
    out
}

/// The contents of a block or function whose opening token was just read.
/// Past [`MAX_NESTING`] the contents are skipped and the block is empty.
fn consume_nested(toks: &[Token], i: &mut usize, close: Token, depth: usize) -> Vec<Cv> {
    if depth < MAX_NESTING {
        return consume_cvs(toks, i, Some(close), depth + 1);
    }
    let mut open = 1usize;
    while *i < toks.len() && open > 0 {
        match &toks[*i] {
            Token::LParen | Token::LBracket | Token::LBrace | Token::Function(_) => open += 1,
            Token::RParen | Token::RBracket | Token::RBrace => open -= 1,
            _ => {}
        }
        *i += 1;
    }
    Vec::new()
}

fn consume_cv(toks: &[Token], i: &mut usize, depth: usize) -> Cv {
    let t = toks[*i].clone();
    *i += 1;
    match t {
        Token::LParen => Cv::Block('(', consume_nested(toks, i, Token::RParen, depth)),
        Token::LBracket => Cv::Block('[', consume_nested(toks, i, Token::RBracket, depth)),
        Token::LBrace => Cv::Block('{', consume_nested(toks, i, Token::RBrace, depth)),
        Token::Function(name) => Cv::Func(name, consume_nested(toks, i, Token::RParen, depth)),
        other => Cv::Tok(other),
    }
}

/// Parse text into component values.
pub fn parse_component_values(s: &str) -> Vec<Cv> {
    let toks = tokenize(s);
    let mut i = 0;
    consume_cvs(&toks, &mut i, None, 0)
}

/// Parse a stylesheet.
pub fn parse_stylesheet(css: &str) -> Vec<Rule> {
    let cvs = parse_component_values(css);
    parse_rule_list(&cvs, true)
}

fn parse_rule_list(cvs: &[Cv], top: bool) -> Vec<Rule> {
    let mut rules = Vec::new();
    let mut i = 0;
    while i < cvs.len() {
        match &cvs[i] {
            Cv::Tok(Token::Whitespace) => i += 1,
            Cv::Tok(Token::Cdo | Token::Cdc) if top => i += 1,
            Cv::Tok(Token::AtKeyword(name)) => {
                let name = name.clone();
                i += 1;
                let mut prelude = Vec::new();
                let mut block = None;
                while i < cvs.len() {
                    match &cvs[i] {
                        Cv::Tok(Token::Semicolon) => {
                            i += 1;
                            break;
                        }
                        Cv::Block('{', b) => {
                            // borrowed: cloning the block at every level of nesting
                            // is quadratic in the nesting depth
                            block = Some(b.as_slice());
                            i += 1;
                            break;
                        }
                        cv => {
                            prelude.push(cv.clone());
                            i += 1;
                        }
                    }
                }
                rules.push(at_rule(&name, prelude, block));
            }
            _ => {
                let mut prelude = Vec::new();
                let mut block = None;
                while i < cvs.len() {
                    match &cvs[i] {
                        Cv::Block('{', b) => {
                            // borrowed: cloning the block at every level of nesting
                            // is quadratic in the nesting depth
                            block = Some(b.as_slice());
                            i += 1;
                            break;
                        }
                        cv => {
                            prelude.push(cv.clone());
                            i += 1;
                        }
                    }
                }
                if let Some(b) = block {
                    let (decls, nested) = parse_block_contents(b);
                    rules.push(Rule::Style {
                        prelude: trim(prelude.clone()),
                        decls: Arc::new(decls),
                        selectors: ParsedOnce::default(),
                    });
                    for n in nested {
                        rules.extend(flatten_nested(&prelude, n));
                    }
                }
            }
        }
    }
    rules
}

fn trim(mut v: Vec<Cv>) -> Vec<Cv> {
    while v.first().map(|c| c.is_ws()).unwrap_or(false) {
        v.remove(0);
    }
    while v.last().map(|c| c.is_ws()).unwrap_or(false) {
        v.pop();
    }
    v
}

/// `a.b.c` from component values without white space inside.
fn layer_name(cvs: &[Cv]) -> Option<LayerName> {
    let mut out = Vec::new();
    for (i, c) in cvs.iter().enumerate() {
        match c {
            Cv::Tok(Token::Ident(s)) if i % 2 == 0 => {
                let l = s.to_ascii_lowercase();
                if matches!(
                    l.as_str(),
                    "initial" | "inherit" | "unset" | "revert" | "revert-layer"
                ) {
                    return None;
                }
                out.push(s.clone());
            }
            Cv::Tok(Token::Delim('.')) if i % 2 == 1 => {}
            _ => return None,
        }
    }
    (cvs.len() % 2 == 1).then_some(out)
}

/// A conditional or grouping at-rule with its (parsed) contents; `None`
/// for one that is unknown or invalid.
fn group_rule(name: &str, prelude: Vec<Cv>, rules: Vec<Rule>) -> Option<Rule> {
    Some(match name {
        "media" => Rule::Media {
            query: prelude,
            rules,
        },
        "supports" => Rule::Supports {
            condition: prelude,
            rules,
        },
        "layer" => Rule::Layer {
            name: match prelude.as_slice() {
                [] => None,
                p => Some(layer_name(p)?),
            },
            rules,
        },
        "container" => {
            let is_op = |s: &str| {
                ["not", "and", "or"]
                    .iter()
                    .any(|k| s.eq_ignore_ascii_case(k))
            };
            let (name, query) = match prelude.first() {
                Some(Cv::Tok(Token::Ident(n))) if !is_op(n) => {
                    (Some(n.clone()), trim(prelude[1..].to_vec()))
                }
                _ => (None, prelude),
            };
            if name.is_none() && query.is_empty() {
                return None;
            }
            Rule::Container { name, query, rules }
        }
        "scope" => {
            let items: Vec<&Cv> = prelude.iter().filter(|c| !c.is_ws()).collect();
            let is_to = |c: &Cv| c.ident().is_some_and(|s| s.eq_ignore_ascii_case("to"));
            let (start, end) = match items.as_slice() {
                [] => (None, None),
                [Cv::Block('(', a)] => (Some(a), None),
                [t, Cv::Block('(', b)] if is_to(t) => (None, Some(b)),
                [Cv::Block('(', a), t, Cv::Block('(', b)] if is_to(t) => (Some(a), Some(b)),
                _ => return None,
            };
            Rule::Scope {
                start: start.cloned(),
                end: end.cloned(),
                rules,
            }
        }
        _ => return None,
    })
}

fn keyframes(prelude: &[Cv], b: &[Cv]) -> Option<Keyframes> {
    let name = match prelude {
        [Cv::Tok(Token::Str(s))] => s.clone(),
        [Cv::Tok(Token::Ident(s))] if !s.eq_ignore_ascii_case("none") => s.clone(),
        _ => return None,
    };
    let mut frames = Vec::new();
    for rule in parse_rule_list(b, false) {
        let Rule::Style { prelude, decls, .. } = rule else {
            continue;
        };
        let offsets: Option<Vec<f32>> = split_commas(&prelude)
            .iter()
            .map(|p| match p.as_slice() {
                [Cv::Tok(Token::Percentage(v))] if (0.0..=100.0).contains(v) => {
                    Some(*v as f32 / 100.0)
                }
                [Cv::Tok(Token::Ident(k))] if k.eq_ignore_ascii_case("from") => Some(0.0),
                [Cv::Tok(Token::Ident(k))] if k.eq_ignore_ascii_case("to") => Some(1.0),
                _ => None,
            })
            .collect();
        // an invalid selector drops the frame, `!important` the declaration
        let mut decls = Arc::unwrap_or_clone(decls);
        decls.retain(|d| !d.important);
        let decls = Arc::new(decls);
        for o in offsets.unwrap_or_default() {
            frames.push((o, decls.clone()));
        }
    }
    Some(Keyframes { name, frames })
}

/// `@property`: all descriptors are required, except that the initial value
/// may be missing with the universal syntax.
fn property_rule(prelude: &[Cv], b: &[Cv]) -> Option<Rule> {
    let [Cv::Tok(Token::Ident(name))] = prelude else {
        return None;
    };
    let (decls, _) = parse_block_contents(b);
    let get = |n: &str| decls.iter().rev().find(|d| d.name == n).map(|d| &d.value);
    let inherits = match get("inherits")?.as_slice() {
        [Cv::Tok(Token::Ident(k))] if k.eq_ignore_ascii_case("true") => true,
        [Cv::Tok(Token::Ident(k))] if k.eq_ignore_ascii_case("false") => false,
        _ => return None,
    };
    let universal = match get("syntax")?.as_slice() {
        [Cv::Tok(Token::Str(s))] => s.trim() == "*",
        _ => return None,
    };
    let initial = get("initial-value").cloned();
    if !name.starts_with("--") || (initial.is_none() && !universal) {
        return None;
    }
    Some(Rule::Property {
        name: name.clone(),
        inherits,
        initial,
    })
}

fn at_rule(name: &str, prelude: Vec<Cv>, block: Option<&[Cv]>) -> Rule {
    let prelude = trim(prelude);
    match (name, block) {
        ("media" | "supports" | "layer" | "container", Some(b)) => {
            group_rule(name, prelude, parse_rule_list(b, false)).unwrap_or(Rule::Other)
        }
        ("scope", Some(b)) => {
            // declarations may stand in the block: they are for the root
            let (decls, nested) = parse_block_contents(b);
            let mut rules = vec![amp_rule(decls)];
            rules.extend(nested);
            group_rule(name, prelude, rules).unwrap_or(Rule::Other)
        }
        ("layer", None) => split_commas(&prelude)
            .iter()
            .map(|p| layer_name(p))
            .collect::<Option<_>>()
            .map_or(Rule::Other, Rule::LayerOrder),
        ("keyframes" | "-webkit-keyframes" | "-moz-keyframes", Some(b)) => {
            keyframes(&prelude, b).map_or(Rule::Other, Rule::Keyframes)
        }
        ("property", Some(b)) => property_rule(&prelude, b).unwrap_or(Rule::Other),
        ("import", None) => {
            let mut it = prelude.into_iter();
            let url = match it.next() {
                Some(Cv::Tok(Token::Url(u))) | Some(Cv::Tok(Token::Str(u))) => u,
                Some(Cv::Func(f, args)) if f == "url" => args
                    .into_iter()
                    .find_map(|a| {
                        if let Cv::Tok(Token::Str(s)) = a {
                            Some(s)
                        } else {
                            None
                        }
                    })
                    .unwrap_or_default(),
                _ => return Rule::Other,
            };
            let mut rest = trim(it.collect());
            let mut layer = None;
            let mut supports = None;
            match rest.first() {
                Some(Cv::Tok(Token::Ident(k))) if k.eq_ignore_ascii_case("layer") => {
                    layer = Some(None);
                }
                Some(Cv::Func(f, a)) if f == "layer" => match layer_name(&trim(a.clone())) {
                    Some(n) => layer = Some(Some(n)),
                    None => return Rule::Other,
                },
                _ => {}
            }
            if layer.is_some() {
                rest = trim(rest.split_off(1));
            }
            if let Some(Cv::Func(f, a)) = rest.first() {
                if f == "supports" {
                    supports = Some(a.clone());
                    rest = trim(rest.split_off(1));
                }
            }
            Rule::Import {
                url,
                media: rest,
                layer,
                supports,
            }
        }
        _ => Rule::Other,
    }
}

/// Split a `{...}` block into declarations and nested rules.
pub fn parse_block_contents(cvs: &[Cv]) -> (Vec<Declaration>, Vec<Rule>) {
    let mut decls = Vec::new();
    let mut nested = Vec::new();
    let mut i = 0;
    while i < cvs.len() {
        match &cvs[i] {
            Cv::Tok(Token::Whitespace | Token::Semicolon) => i += 1,
            Cv::Tok(Token::AtKeyword(name)) => {
                let name = name.clone();
                i += 1;
                let mut prelude = Vec::new();
                let mut block = None;
                while i < cvs.len() {
                    match &cvs[i] {
                        Cv::Tok(Token::Semicolon) => {
                            i += 1;
                            break;
                        }
                        Cv::Block('{', b) => {
                            // borrowed: cloning the block at every level of nesting
                            // is quadratic in the nesting depth
                            block = Some(b.as_slice());
                            i += 1;
                            break;
                        }
                        cv => {
                            prelude.push(cv.clone());
                            i += 1;
                        }
                    }
                }
                // nested @media inside a style rule: its contents are declarations
                if let Some(b) = block {
                    let (d, n) = parse_block_contents(b);
                    let mut inner = vec![amp_rule(d)];
                    inner.extend(n);
                    nested.extend(group_rule(&name, trim(prelude), inner));
                }
            }
            Cv::Tok(Token::Ident(_)) if !looks_like_nested_rule(&cvs[i..]) => {
                // declaration: name ws* ':' value until ';'
                let start = i;
                let mut end = i;
                while end < cvs.len() && cvs[end] != Cv::Tok(Token::Semicolon) {
                    end += 1;
                }
                if let Some(d) = parse_declaration(&cvs[start..end]) {
                    // a declaration after a nested rule stays after it
                    match nested.last_mut() {
                        None => decls.push(d),
                        Some(Rule::Style { prelude, decls, .. }) if is_amp(prelude) => {
                            Arc::make_mut(decls).push(d);
                        }
                        Some(_) => nested.push(amp_rule(vec![d])),
                    }
                }
                i = end + 1;
            }
            _ => {
                // nested rule: prelude until a {} block
                let mut prelude = Vec::new();
                let mut block = None;
                while i < cvs.len() {
                    match &cvs[i] {
                        Cv::Block('{', b) => {
                            // borrowed: cloning the block at every level of nesting
                            // is quadratic in the nesting depth
                            block = Some(b.as_slice());
                            i += 1;
                            break;
                        }
                        Cv::Tok(Token::Semicolon) => {
                            i += 1;
                            break;
                        }
                        cv => {
                            prelude.push(cv.clone());
                            i += 1;
                        }
                    }
                }
                if let Some(b) = block {
                    let (d, n) = parse_block_contents(b);
                    let pre = trim(prelude);
                    nested.push(Rule::Style {
                        prelude: pre.clone(),
                        decls: Arc::new(d),
                        selectors: ParsedOnce::default(),
                    });
                    for r in n {
                        nested.extend(flatten_nested(&pre, r));
                    }
                }
            }
        }
    }
    (decls, nested)
}

/// `& { decls }`: declarations for the parent rule's elements.
fn amp_rule(decls: Vec<Declaration>) -> Rule {
    Rule::Style {
        prelude: vec![Cv::Tok(Token::Delim('&'))],
        decls: Arc::new(decls),
        selectors: ParsedOnce::default(),
    }
}

fn is_amp(prelude: &[Cv]) -> bool {
    matches!(prelude, [Cv::Tok(Token::Delim('&'))])
}

/// An identifier starts a nested rule (e.g. `div { ... }` or
/// `a:hover { ... }` inside a rule) if a `{}` block comes before any `;`:
/// declaration values don't contain top-level blocks in practice.
fn looks_like_nested_rule(cvs: &[Cv]) -> bool {
    for cv in cvs {
        match cv {
            Cv::Tok(Token::Semicolon) => return false,
            Cv::Block('{', _) => return true,
            _ => {}
        }
    }
    false
}

/// Turn a nested rule into top-level rules by substituting `&` with the
/// parent selector (or prefixing it with a descendant combinator).
fn flatten_nested(parent: &[Cv], rule: Rule) -> Vec<Rule> {
    match rule {
        // the parent's own elements (pseudo-elements too)
        Rule::Style { prelude, decls, .. } if is_amp(&prelude) => vec![Rule::Style {
            prelude: trim(parent.to_vec()),
            decls,
            selectors: ParsedOnce::default(),
        }],
        Rule::Style { prelude, decls, .. } => {
            let parent = trim(parent.to_vec());
            let parent_is = vec![Cv::Tok(Token::Colon), Cv::Func("is".into(), parent.clone())];
            let mut out = Vec::new();
            for part in split_commas(&prelude) {
                let sel = if has_amp(&part) {
                    replace_amp(&part, &parent)
                } else {
                    let mut sel = parent_is.clone();
                    sel.push(Cv::Tok(Token::Whitespace));
                    sel.extend(part);
                    sel
                };
                if !out.is_empty() {
                    out.push(Cv::Tok(Token::Comma));
                }
                out.extend(sel);
            }
            vec![Rule::Style {
                prelude: out,
                decls,
                selectors: ParsedOnce::default(),
            }]
        }
        Rule::Media { query, rules } => vec![Rule::Media {
            query,
            rules: flatten_all(parent, rules),
        }],
        Rule::Supports { condition, rules } => vec![Rule::Supports {
            condition,
            rules: flatten_all(parent, rules),
        }],
        Rule::Layer { name, rules } => vec![Rule::Layer {
            name,
            rules: flatten_all(parent, rules),
        }],
        Rule::Container { name, query, rules } => vec![Rule::Container {
            name,
            query,
            rules: flatten_all(parent, rules),
        }],
        // inside a scope `&` is the scoping root; the prelude is relative to
        // the parent rule
        Rule::Scope { start, end, rules } => vec![Rule::Scope {
            start: start.map(|s| replace_amp(&s, &trim(parent.to_vec()))),
            end,
            rules,
        }],
        other => vec![other],
    }
}

fn flatten_all(parent: &[Cv], rules: Vec<Rule>) -> Vec<Rule> {
    rules
        .into_iter()
        .flat_map(|r| flatten_nested(parent, r))
        .collect()
}

/// Replace `&` (at any depth) by `:is(parent)`.
fn replace_amp(cvs: &[Cv], parent: &[Cv]) -> Vec<Cv> {
    let mut out = Vec::new();
    for c in cvs {
        match c {
            Cv::Tok(Token::Delim('&')) => {
                out.push(Cv::Tok(Token::Colon));
                out.push(Cv::Func("is".into(), parent.to_vec()));
            }
            Cv::Func(f, a) => out.push(Cv::Func(f.clone(), replace_amp(a, parent))),
            c => out.push(c.clone()),
        }
    }
    out
}

fn has_amp(cvs: &[Cv]) -> bool {
    cvs.iter().any(|c| match c {
        Cv::Tok(Token::Delim('&')) => true,
        Cv::Func(_, a) => has_amp(a),
        _ => false,
    })
}

/// Split component values on top-level commas (trimming each part).
pub fn split_commas(cvs: &[Cv]) -> Vec<Vec<Cv>> {
    let mut parts = vec![Vec::new()];
    for c in cvs {
        if matches!(c, Cv::Tok(Token::Comma)) {
            parts.push(Vec::new());
        } else {
            parts.last_mut().unwrap().push(c.clone());
        }
    }
    parts.into_iter().map(trim).collect()
}

fn parse_declaration(cvs: &[Cv]) -> Option<Declaration> {
    let mut it = cvs.iter().filter(|c| !c.is_ws());
    let name = match it.next()? {
        Cv::Tok(Token::Ident(n)) => n.clone(),
        _ => return None,
    };
    let colon = cvs
        .iter()
        .position(|c| matches!(c, Cv::Tok(Token::Colon)))?;
    let mut value: Vec<Cv> = cvs[colon + 1..].to_vec();
    // !important
    let mut important = false;
    let non_ws: Vec<usize> = value
        .iter()
        .enumerate()
        .filter(|(_, c)| !c.is_ws())
        .map(|(i, _)| i)
        .collect();
    if non_ws.len() >= 2 {
        let (a, b) = (non_ws[non_ws.len() - 2], non_ws[non_ws.len() - 1]);
        if matches!(&value[a], Cv::Tok(Token::Delim('!')))
            && value[b]
                .ident()
                .map(|s| s.eq_ignore_ascii_case("important"))
                .unwrap_or(false)
        {
            important = true;
            value.truncate(a);
        }
    }
    let custom = name.starts_with("--");
    Some(Declaration {
        name: if custom {
            name
        } else {
            name.to_ascii_lowercase()
        },
        value: trim(value),
        important,
    })
}

/// Parse a `style="..."` attribute.
pub fn parse_inline_style(s: &str) -> Vec<Declaration> {
    parse_block_contents(&parse_component_values(s)).0
}

/// Serialize component values back to text (for var() fallbacks, debugging).
pub fn to_css(cvs: &[Cv]) -> String {
    let mut s = String::new();
    for c in cvs {
        match c {
            Cv::Tok(t) => s.push_str(&token_text(t)),
            Cv::Func(n, a) => {
                s.push_str(n);
                s.push('(');
                s.push_str(&to_css(a));
                s.push(')');
            }
            Cv::Block(o, a) => {
                s.push(*o);
                s.push_str(&to_css(a));
                s.push(match o {
                    '(' => ')',
                    '[' => ']',
                    _ => '}',
                });
            }
        }
    }
    s
}

fn token_text(t: &Token) -> String {
    match t {
        Token::Ident(s) => s.clone(),
        Token::Function(s) => format!("{s}("),
        Token::AtKeyword(s) => format!("@{s}"),
        Token::Hash(s, _) => format!("#{s}"),
        Token::Str(s) => format!("\"{}\"", s.replace('"', "\\\"")),
        Token::Url(s) => format!("url({s})"),
        Token::BadString | Token::BadUrl => String::new(),
        Token::Delim(c) => c.to_string(),
        Token::Number(v, _) => fmt_num(*v),
        Token::Percentage(v) => format!("{}%", fmt_num(*v)),
        Token::Dimension(v, u) => format!("{}{u}", fmt_num(*v)),
        Token::Whitespace => " ".into(),
        Token::Cdo => "<!--".into(),
        Token::Cdc => "-->".into(),
        Token::Colon => ":".into(),
        Token::Semicolon => ";".into(),
        Token::Comma => ",".into(),
        Token::LBracket => "[".into(),
        Token::RBracket => "]".into(),
        Token::LParen => "(".into(),
        Token::RParen => ")".into(),
        Token::LBrace => "{".into(),
        Token::RBrace => "}".into(),
    }
}

fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deep_nesting_is_bounded() {
        fn depth(cvs: &[Cv]) -> usize {
            cvs.iter()
                .map(|c| match c {
                    Cv::Block(_, b) | Cv::Func(_, b) => 1 + depth(b),
                    Cv::Tok(_) => 0,
                })
                .max()
                .unwrap_or(0)
        }
        // 300,000 levels of each kind of nesting: no stack overflow, linear
        // time and memory, and the rule after the pile is still read
        let n = 300_000;
        let start = std::time::Instant::now();
        for (open, close) in [
            ("@media screen{", "}"),
            ("a{b:c(", ")}"),
            ("x[", "]"),
            ("(", ")"),
        ] {
            let css = open.repeat(n) + "p{color:red}" + &close.repeat(n) + " q{color:blue}";
            assert!(depth(&parse_component_values(&css)) <= MAX_NESTING + 1);
            let rules = parse_stylesheet(&css);
            assert!(!rules.is_empty(), "{open}");
        }
        // unclosed
        let rules = parse_stylesheet(&"@media screen{".repeat(n));
        assert_eq!(rules.len(), 1);
        assert!(start.elapsed() < std::time::Duration::from_secs(20));
        // ordinary nesting is untouched
        let css = "@media screen{".repeat(20) + "p{color:red}" + &"}".repeat(20);
        assert_eq!(depth(&parse_component_values(&css)), 21);
    }

    #[test]
    fn rules_and_declarations() {
        let r = parse_stylesheet(
            "@import url(a.css) screen; p, a:hover { color: red !important; margin : 0 auto } @media (max-width: 600px) { .x { display: none } } @font-face { src: x } div { color: blue; & > span { color: green } .k & { x: 1 } }",
        );
        assert!(matches!(&r[0], Rule::Import { url, .. } if url == "a.css"));
        match &r[1] {
            Rule::Style { decls, .. } => {
                assert_eq!(decls.len(), 2);
                assert!(decls[0].important);
                assert_eq!(decls[1].name, "margin");
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(&r[2], Rule::Media { rules, .. } if rules.len() == 1));
        assert!(matches!(&r[3], Rule::Other));
        // nested rules were flattened after their parent
        assert_eq!(r.len(), 7);
        if let Rule::Style { prelude, .. } = &r[5] {
            assert_eq!(to_css(prelude), ":is(div) > span");
        }
        if let Rule::Style { prelude, .. } = &r[6] {
            assert_eq!(to_css(prelude), ".k :is(div)");
        }
        let d = parse_inline_style("color: red; font-weight:bold;; --x: 1px 2px");
        assert_eq!(d.len(), 3);
        assert_eq!(d[2].name, "--x");
    }
}
