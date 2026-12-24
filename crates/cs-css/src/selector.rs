//! Selectors Level 4 (the commonly used subset): parsing, specificity and
//! right-to-left matching against the DOM.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashSet;

use cs_dom::{Document, Namespace, NodeId};

use crate::parser::{split_commas, to_css, Cv};
use crate::tokenizer::Token;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Combinator {
    Descendant,
    Child,
    NextSibling,
    SubsequentSibling,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttrOp {
    Exists,
    Equals,
    Includes,
    DashMatch,
    Prefix,
    Suffix,
    Substring,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AttrSel {
    pub name: String,
    pub op: AttrOp,
    pub value: String,
    pub case_insensitive: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PseudoElement {
    Before,
    After,
    Marker,
    Placeholder,
    Selection,
    FirstLine,
    FirstLetter,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PseudoClass {
    Root,
    /// The scoping root ([`ElementState::scope`]), or the document element.
    Scope,
    Empty,
    FirstChild,
    LastChild,
    OnlyChild,
    FirstOfType,
    LastOfType,
    OnlyOfType,
    NthChild(i32, i32, Option<Vec<Selector>>),
    NthLastChild(i32, i32, Option<Vec<Selector>>),
    NthOfType(i32, i32),
    NthLastOfType(i32, i32),
    Not(Vec<Selector>),
    Is(Vec<Selector>),
    Where(Vec<Selector>),
    /// `:has()`: relative selectors, each a leading combinator and a
    /// selector matched against the candidates it reaches.
    Has(Vec<(Combinator, Selector)>),
    Link,
    Visited,
    Hover,
    Active,
    Focus,
    FocusWithin,
    FocusVisible,
    Checked,
    Disabled,
    Enabled,
    Required,
    Optional,
    ReadOnly,
    ReadWrite,
    PlaceholderShown,
    Target,
    Lang(String),
    Defined,
    /// What constraint validation says of controls, forms and field sets
    /// ([`cs_dom::forms`]).
    Valid,
    Invalid,
    UserValid,
    UserInvalid,
    InRange,
    OutOfRange,
    /// The button Enter presses, and what was checked or selected at first.
    Default,
    /// Valid but unsupported (e.g. `:dir()`): never matches.
    Never,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Compound {
    /// None = universal.
    pub tag: Option<String>,
    pub id: Option<String>,
    pub classes: Vec<String>,
    pub attrs: Vec<AttrSel>,
    pub pseudos: Vec<PseudoClass>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Selector {
    /// Right-to-left: (compound, combinator relating it to the next one).
    pub parts: Vec<(Compound, Combinator)>,
    pub specificity: (u32, u32, u32),
    pub pseudo_element: Option<PseudoElement>,
}

impl Selector {
    /// The rightmost compound (used for rule bucketing).
    pub fn key(&self) -> &Compound {
        &self.parts[0].0
    }
}

/// Parse a selector list. Returns None if any selector is invalid (the
/// whole rule is then dropped, as the spec requires).
pub fn parse_selector_list(cvs: &[Cv]) -> Option<Vec<Selector>> {
    let mut out = Vec::new();
    for part in split_commas(cvs) {
        if part.is_empty() {
            return None;
        }
        out.push(parse_selector(&part)?);
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Parse the selectors of a rule in `@scope`: one that starts with a
/// combinator or has neither `:scope` nor `&` is relative to the scoping
/// root (Cascade 6, section 2.5.1).
pub fn parse_scoped_list(cvs: &[Cv]) -> Option<Vec<Selector>> {
    fn names_scope(cvs: &[Cv]) -> bool {
        cvs.iter().enumerate().any(|(i, c)| match c {
            Cv::Tok(Token::Delim('&')) => true,
            Cv::Tok(Token::Ident(s)) => {
                i > 0 && cvs[i - 1] == Cv::Tok(Token::Colon) && s.eq_ignore_ascii_case("scope")
            }
            Cv::Func(_, a) => names_scope(a),
            _ => false,
        })
    }
    split_commas(cvs)
        .into_iter()
        .map(|p| {
            let relative = matches!(p.first()?, Cv::Tok(Token::Delim('>' | '+' | '~')));
            if !relative && names_scope(&p) {
                return parse_selector(&p);
            }
            let mut full = vec![Cv::Tok(Token::Delim('&')), Cv::Tok(Token::Whitespace)];
            full.extend(p);
            parse_selector(&full)
        })
        .collect()
}

/// Forgiving list (used by :is/:where): invalid entries are skipped.
fn parse_forgiving(cvs: &[Cv]) -> Vec<Selector> {
    split_commas(cvs)
        .iter()
        .filter_map(|p| {
            if p.is_empty() {
                None
            } else {
                parse_selector(p)
            }
        })
        .collect()
}

/// The argument of `:has()`: selectors that may start with a combinator
/// (a descendant one when it doesn't). Any invalid entry invalidates all.
fn parse_relative_list(cvs: &[Cv]) -> Option<Vec<(Combinator, Selector)>> {
    let mut out = Vec::new();
    for part in split_commas(cvs) {
        let mut rest: &[Cv] = &part;
        while rest.first().is_some_and(|c| c.is_ws()) {
            rest = &rest[1..];
        }
        let lead = match rest.first() {
            Some(Cv::Tok(Token::Delim('>'))) => Combinator::Child,
            Some(Cv::Tok(Token::Delim('+'))) => Combinator::NextSibling,
            Some(Cv::Tok(Token::Delim('~'))) => Combinator::SubsequentSibling,
            _ => Combinator::Descendant,
        };
        if lead != Combinator::Descendant {
            rest = &rest[1..];
        }
        let sel = parse_selector(rest)?;
        // no pseudo-elements, and no :has() inside :has()
        if sel.pseudo_element.is_some() || sel.parts.iter().any(|(c, _)| has_nested_has(c)) {
            return None;
        }
        out.push((lead, sel));
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn has_nested_has(c: &Compound) -> bool {
    fn deep(l: &[Selector]) -> bool {
        l.iter()
            .any(|s| s.parts.iter().any(|(c, _)| has_nested_has(c)))
    }
    c.pseudos.iter().any(|p| match p {
        PseudoClass::Has(_) => true,
        PseudoClass::Not(l) | PseudoClass::Is(l) | PseudoClass::Where(l) => deep(l),
        PseudoClass::NthChild(_, _, Some(l)) | PseudoClass::NthLastChild(_, _, Some(l)) => deep(l),
        _ => false,
    })
}

fn parse_nth(cvs: &[Cv]) -> Option<(i32, i32)> {
    let s: String = to_css(cvs)
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    match s.as_str() {
        "odd" => return Some((2, 1)),
        "even" => return Some((2, 0)),
        _ => {}
    }
    if let Some(npos) = s.find('n') {
        let a_str = &s[..npos];
        let a = match a_str {
            "" | "+" => 1,
            "-" => -1,
            x => x.parse().ok()?,
        };
        let b_str = &s[npos + 1..];
        let b = if b_str.is_empty() {
            0
        } else {
            b_str.trim_start_matches('+').parse().ok()?
        };
        Some((a, b))
    } else {
        Some((0, s.trim_start_matches('+').parse().ok()?))
    }
}

fn split_of(cvs: &[Cv]) -> (Vec<Cv>, Option<Vec<Cv>>) {
    match cvs.iter().position(|c| {
        c.ident()
            .map(|s| s.eq_ignore_ascii_case("of"))
            .unwrap_or(false)
    }) {
        Some(i) => (cvs[..i].to_vec(), Some(cvs[i + 1..].to_vec())),
        None => (cvs.to_vec(), None),
    }
}

fn max_spec(list: &[Selector]) -> (u32, u32, u32) {
    list.iter()
        .map(|s| s.specificity)
        .max()
        .unwrap_or((0, 0, 0))
}

fn add(a: (u32, u32, u32), b: (u32, u32, u32)) -> (u32, u32, u32) {
    (a.0 + b.0, a.1 + b.1, a.2 + b.2)
}

pub fn parse_selector(cvs: &[Cv]) -> Option<Selector> {
    let mut compounds: Vec<(Compound, Combinator)> = Vec::new(); // left-to-right, combinator to the left
    let mut cur = Compound::default();
    let mut cur_empty = true;
    let mut pending_comb: Option<Combinator> = None;
    let mut spec = (0u32, 0u32, 0u32);
    let mut pseudo_element = None;
    let mut i = 0;
    let push_compound =
        |compounds: &mut Vec<(Compound, Combinator)>, cur: &mut Compound, comb: Combinator| {
            compounds.push((std::mem::take(cur), comb));
        };
    let mut comb_for_cur = Combinator::Descendant;
    while i < cvs.len() {
        let cv = &cvs[i];
        match cv {
            Cv::Tok(Token::Whitespace) => {
                if !cur_empty && pending_comb.is_none() {
                    pending_comb = Some(Combinator::Descendant);
                }
                i += 1;
                continue;
            }
            Cv::Tok(Token::Delim(c @ ('>' | '+' | '~'))) => {
                if cur_empty && compounds.is_empty() {
                    return None; // leading combinator (relative selectors unsupported)
                }
                pending_comb = Some(match c {
                    '>' => Combinator::Child,
                    '+' => Combinator::NextSibling,
                    _ => Combinator::SubsequentSibling,
                });
                i += 1;
                continue;
            }
            _ => {}
        }
        // a simple selector: if a combinator is pending, close the compound
        if let Some(comb) = pending_comb.take() {
            if cur_empty {
                return None;
            }
            push_compound(&mut compounds, &mut cur, comb_for_cur);
            comb_for_cur = comb;
            cur_empty = true;
        }
        if pseudo_element.is_some() {
            // only pseudo-classes like :hover may follow a pseudo-element; ignore them
            if !matches!(cv, Cv::Tok(Token::Colon)) {
                return None;
            }
        }
        match cv {
            Cv::Tok(Token::Ident(name)) => {
                // namespace prefix "ns|name"
                if matches!(cvs.get(i + 1), Some(Cv::Tok(Token::Delim('|')))) {
                    i += 2;
                    continue;
                }
                cur.tag = Some(name.to_ascii_lowercase());
                spec.2 += 1;
                cur_empty = false;
                i += 1;
            }
            Cv::Tok(Token::Delim('*')) => {
                if matches!(cvs.get(i + 1), Some(Cv::Tok(Token::Delim('|')))) {
                    i += 2;
                    continue;
                }
                cur_empty = false;
                i += 1;
            }
            Cv::Tok(Token::Delim('|')) => {
                i += 1;
            }
            Cv::Tok(Token::Hash(id, _)) => {
                cur.id = Some(id.clone());
                spec.0 += 1;
                cur_empty = false;
                i += 1;
            }
            Cv::Tok(Token::Delim('.')) => {
                match cvs.get(i + 1) {
                    Some(Cv::Tok(Token::Ident(c))) => cur.classes.push(c.clone()),
                    _ => return None,
                }
                spec.1 += 1;
                cur_empty = false;
                i += 2;
            }
            Cv::Tok(Token::Delim('&')) => {
                // outside nesting `&` is `:where(:scope)`
                cur.pseudos.push(PseudoClass::Scope);
                cur_empty = false;
                i += 1;
            }
            Cv::Block('[', inner) => {
                cur.attrs.push(parse_attr(inner)?);
                spec.1 += 1;
                cur_empty = false;
                i += 1;
            }
            Cv::Tok(Token::Colon) => {
                let double = matches!(cvs.get(i + 1), Some(Cv::Tok(Token::Colon)));
                let j = if double { i + 2 } else { i + 1 };
                match cvs.get(j) {
                    Some(Cv::Tok(Token::Ident(name))) => {
                        let n = name.to_ascii_lowercase();
                        let pe = match n.as_str() {
                            "before" => Some(PseudoElement::Before),
                            "after" => Some(PseudoElement::After),
                            "first-line" => Some(PseudoElement::FirstLine),
                            "first-letter" => Some(PseudoElement::FirstLetter),
                            "marker" if double => Some(PseudoElement::Marker),
                            "placeholder" if double => Some(PseudoElement::Placeholder),
                            "selection" if double => Some(PseudoElement::Selection),
                            _ => None,
                        };
                        if let Some(pe) = pe {
                            pseudo_element = Some(pe);
                            spec.2 += 1;
                        } else if double {
                            return None; // unknown pseudo-element
                        } else if pseudo_element.is_some() {
                            // :hover after ::before etc. — ignore
                        } else {
                            let pc = match n.as_str() {
                                "root" => PseudoClass::Root,
                                "empty" => PseudoClass::Empty,
                                "first-child" => PseudoClass::FirstChild,
                                "last-child" => PseudoClass::LastChild,
                                "only-child" => PseudoClass::OnlyChild,
                                "first-of-type" => PseudoClass::FirstOfType,
                                "last-of-type" => PseudoClass::LastOfType,
                                "only-of-type" => PseudoClass::OnlyOfType,
                                "link" | "any-link" => PseudoClass::Link,
                                "visited" => PseudoClass::Visited,
                                "hover" => PseudoClass::Hover,
                                "active" => PseudoClass::Active,
                                "focus" => PseudoClass::Focus,
                                "focus-within" => PseudoClass::FocusWithin,
                                "focus-visible" => PseudoClass::FocusVisible,
                                "checked" => PseudoClass::Checked,
                                "disabled" => PseudoClass::Disabled,
                                "enabled" => PseudoClass::Enabled,
                                "required" => PseudoClass::Required,
                                "optional" => PseudoClass::Optional,
                                "read-only" => PseudoClass::ReadOnly,
                                "read-write" => PseudoClass::ReadWrite,
                                "placeholder-shown" => PseudoClass::PlaceholderShown,
                                "valid" => PseudoClass::Valid,
                                "invalid" => PseudoClass::Invalid,
                                "user-valid" => PseudoClass::UserValid,
                                "user-invalid" => PseudoClass::UserInvalid,
                                "in-range" => PseudoClass::InRange,
                                "out-of-range" => PseudoClass::OutOfRange,
                                "default" => PseudoClass::Default,
                                "target" => PseudoClass::Target,
                                "defined" => PseudoClass::Defined,
                                "scope" => PseudoClass::Scope,
                                "indeterminate" | "autofill" | "playing" | "paused"
                                | "fullscreen" | "modal" | "popover-open" => PseudoClass::Never,
                                _ => return None,
                            };
                            spec.1 += 1;
                            cur.pseudos.push(pc);
                        }
                        cur_empty = false;
                        i = j + 1;
                    }
                    Some(Cv::Func(name, args)) => {
                        let n = name.to_ascii_lowercase();
                        if double {
                            // ::part(), ::slotted(), ::highlight() ...
                            return None;
                        }
                        let pc = match n.as_str() {
                            "not" => {
                                let list = parse_selector_list(args)?;
                                spec = add(spec, max_spec(&list));
                                PseudoClass::Not(list)
                            }
                            "is" | "matches" | "-webkit-any" | "-moz-any" => {
                                let list = parse_forgiving(args);
                                spec = add(spec, max_spec(&list));
                                PseudoClass::Is(list)
                            }
                            "where" => PseudoClass::Where(parse_forgiving(args)),
                            "has" => {
                                let list = parse_relative_list(args)?;
                                let sels: Vec<Selector> =
                                    list.iter().map(|(_, s)| s.clone()).collect();
                                spec = add(spec, max_spec(&sels));
                                PseudoClass::Has(list)
                            }
                            "nth-child" | "nth-last-child" => {
                                let (ab, of) = split_of(args);
                                let (a, b) = parse_nth(&ab)?;
                                let of = match of {
                                    Some(s) => {
                                        let l = parse_selector_list(&s)?;
                                        spec = add(spec, max_spec(&l));
                                        Some(l)
                                    }
                                    None => None,
                                };
                                spec.1 += 1;
                                if n == "nth-child" {
                                    PseudoClass::NthChild(a, b, of)
                                } else {
                                    PseudoClass::NthLastChild(a, b, of)
                                }
                            }
                            "nth-of-type" => {
                                let (a, b) = parse_nth(args)?;
                                spec.1 += 1;
                                PseudoClass::NthOfType(a, b)
                            }
                            "nth-last-of-type" => {
                                let (a, b) = parse_nth(args)?;
                                spec.1 += 1;
                                PseudoClass::NthLastOfType(a, b)
                            }
                            "lang" => {
                                spec.1 += 1;
                                PseudoClass::Lang(
                                    to_css(args).trim().trim_matches('"').to_ascii_lowercase(),
                                )
                            }
                            "dir" | "state" | "host" | "host-context" => {
                                spec.1 += 1;
                                PseudoClass::Never
                            }
                            _ => return None,
                        };
                        cur.pseudos.push(pc);
                        cur_empty = false;
                        i = j + 1;
                    }
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
    if cur_empty {
        return None;
    }
    compounds.push((cur, comb_for_cur));
    // convert to right-to-left with "combinator to the left" semantics
    let n = compounds.len();
    let mut parts = Vec::with_capacity(n);
    for k in (0..n).rev() {
        let comb = if k > 0 {
            compounds[k].1
        } else {
            Combinator::Descendant
        };
        parts.push((compounds[k].0.clone(), comb));
    }
    Some(Selector {
        parts,
        specificity: spec,
        pseudo_element,
    })
}

fn parse_attr(cvs: &[Cv]) -> Option<AttrSel> {
    let toks: Vec<&Cv> = cvs.iter().filter(|c| !c.is_ws()).collect();
    let mut i = 0;
    // optional namespace prefix
    if toks.len() > 2 && matches!(toks[1], Cv::Tok(Token::Delim('|'))) {
        i = 2;
    }
    let name = match toks.get(i)? {
        Cv::Tok(Token::Ident(n)) => n.to_ascii_lowercase(),
        _ => return None,
    };
    i += 1;
    if i >= toks.len() {
        return Some(AttrSel {
            name,
            op: AttrOp::Exists,
            value: String::new(),
            case_insensitive: false,
        });
    }
    let op = match toks[i] {
        Cv::Tok(Token::Delim('=')) => {
            i += 1;
            AttrOp::Equals
        }
        Cv::Tok(Token::Delim(c @ ('~' | '|' | '^' | '$' | '*'))) => {
            if !matches!(toks.get(i + 1), Some(Cv::Tok(Token::Delim('=')))) {
                return None;
            }
            i += 2;
            match c {
                '~' => AttrOp::Includes,
                '|' => AttrOp::DashMatch,
                '^' => AttrOp::Prefix,
                '$' => AttrOp::Suffix,
                _ => AttrOp::Substring,
            }
        }
        _ => return None,
    };
    let value = match toks.get(i)? {
        Cv::Tok(Token::Ident(v)) | Cv::Tok(Token::Str(v)) => v.clone(),
        Cv::Tok(Token::Number(n, _)) => format!("{n}"),
        _ => return None,
    };
    i += 1;
    let ci = toks
        .get(i)
        .and_then(|c| c.ident())
        .map(|f| f.eq_ignore_ascii_case("i"))
        .unwrap_or(false);
    Some(AttrSel {
        name,
        op,
        value,
        case_insensitive: ci,
    })
}

/// Dynamic element state for :hover, :focus, ...
#[derive(Clone, Debug, Default)]
pub struct ElementState {
    /// The hovered element and its ancestors.
    pub hover: HashSet<NodeId>,
    pub active: HashSet<NodeId>,
    pub focus: Option<NodeId>,
    /// The focused element and its ancestors.
    pub focus_within: HashSet<NodeId>,
    pub target: Option<NodeId>,
    /// What `:scope` matches: the root of an `@scope` rule, or the element a
    /// script queries from. The document element when unset.
    pub scope: Cell<Option<NodeId>>,
}

fn prev_element(doc: &Document, n: NodeId) -> Option<NodeId> {
    let mut cur = doc.node(n).prev_sibling;
    while let Some(c) = cur {
        if doc.is_element(c) {
            return Some(c);
        }
        cur = doc.node(c).prev_sibling;
    }
    None
}

fn next_element(doc: &Document, n: NodeId) -> Option<NodeId> {
    let mut cur = doc.node(n).next_sibling;
    while let Some(c) = cur {
        if doc.is_element(c) {
            return Some(c);
        }
        cur = doc.node(c).next_sibling;
    }
    None
}

fn parent_element(doc: &Document, n: NodeId) -> Option<NodeId> {
    doc.parent(n).filter(|&p| doc.is_element(p))
}

fn nth_matches(a: i32, b: i32, index: i32) -> bool {
    if a == 0 {
        index == b
    } else {
        let d = index - b;
        d % a == 0 && d / a >= 0
    }
}

/// How many nodes `:has()` may visit in one pass (a style pass or a
/// script's query). `:has()` can be quadratic in the tree; past this it
/// stops matching, deterministically.
pub const HAS_BUDGET: u64 = 2_000_000;

thread_local! {
    static HAS_LEFT: std::cell::Cell<u64> = const { std::cell::Cell::new(HAS_BUDGET) };
}

/// Start a new pass: `:has()` gets its full budget again.
pub fn reset_has_budget() {
    HAS_LEFT.with(|b| b.set(HAS_BUDGET));
}

/// Spend one node visit; false when the budget is gone.
fn spend_has() -> bool {
    HAS_LEFT.with(|b| {
        let n = b.get();
        b.set(n.saturating_sub(1));
        n > 0
    })
}

pub fn matches(sel: &Selector, doc: &Document, el: NodeId, st: &ElementState) -> bool {
    match_from(&sel.parts, 0, doc, el, st, None)
}

/// Does `el` have, per `lead`, an element that `sel` (relative to `el`)
/// matches? The candidates are the descendants for `>` and the plain
/// descendant form, and the following siblings with their descendants
/// for `+` and `~` (the anchor check in `match_from` does the rest).
fn has_match(
    lead: Combinator,
    sel: &Selector,
    doc: &Document,
    el: NodeId,
    st: &ElementState,
) -> bool {
    let anchor = Some((el, lead));
    let try_subtree = |root: NodeId| {
        for c in doc.descendants(root) {
            if !spend_has() {
                return false;
            }
            if doc.is_element(c) && match_from(&sel.parts, 0, doc, c, st, anchor) {
                return true;
            }
        }
        false
    };
    match lead {
        Combinator::Descendant | Combinator::Child => doc.children(el).any(try_subtree),
        Combinator::NextSibling | Combinator::SubsequentSibling => {
            let mut cur = next_element(doc, el);
            while let Some(s) = cur {
                if HAS_LEFT.with(|b| b.get()) == 0 {
                    return false;
                }
                if try_subtree(s) {
                    return true;
                }
                // `+ a + b` reaches past the next sibling, so all are tried
                cur = next_element(doc, s);
            }
            false
        }
    }
}

/// Does one of the arguments of a `:has()` of `el` match? `None`: finding out
/// takes too long.
pub(crate) fn has_any(
    list: &[(Combinator, Selector)],
    doc: &Document,
    el: NodeId,
    st: &ElementState,
) -> Option<bool> {
    let found = list
        .iter()
        .any(|(lead, s)| has_match(*lead, s, doc, el, st));
    (HAS_LEFT.with(|b| b.get()) > 0).then_some(found)
}

pub fn matches_any(list: &[Selector], doc: &Document, el: NodeId, st: &ElementState) -> bool {
    list.iter().any(|s| matches(s, doc, el, st))
}

fn match_from(
    parts: &[(Compound, Combinator)],
    idx: usize,
    doc: &Document,
    el: NodeId,
    st: &ElementState,
    anchor: Option<(NodeId, Combinator)>,
) -> bool {
    let (compound, comb) = &parts[idx];
    if !match_compound(compound, doc, el, st) {
        return false;
    }
    if idx + 1 == parts.len() {
        // the leftmost compound of a relative selector must stand in
        // the leading combinator's relation to the `:has()` subject
        return match anchor {
            None => true,
            Some((a, Combinator::Descendant)) => doc.ancestors(el).any(|x| x == a),
            Some((a, Combinator::Child)) => doc.parent(el) == Some(a),
            Some((a, Combinator::NextSibling)) => prev_element(doc, el) == Some(a),
            Some((a, Combinator::SubsequentSibling)) => {
                let mut cur = prev_element(doc, el);
                while let Some(p) = cur {
                    if p == a {
                        return true;
                    }
                    cur = prev_element(doc, p);
                }
                false
            }
        };
    }
    match comb {
        Combinator::Descendant => {
            let mut cur = parent_element(doc, el);
            while let Some(p) = cur {
                if match_from(parts, idx + 1, doc, p, st, anchor) {
                    return true;
                }
                cur = parent_element(doc, p);
            }
            false
        }
        Combinator::Child => parent_element(doc, el)
            .map(|p| match_from(parts, idx + 1, doc, p, st, anchor))
            .unwrap_or(false),
        Combinator::NextSibling => prev_element(doc, el)
            .map(|p| match_from(parts, idx + 1, doc, p, st, anchor))
            .unwrap_or(false),
        Combinator::SubsequentSibling => {
            let mut cur = prev_element(doc, el);
            while let Some(p) = cur {
                if match_from(parts, idx + 1, doc, p, st, anchor) {
                    return true;
                }
                cur = prev_element(doc, p);
            }
            false
        }
    }
}

/// Can `:enabled` or `:disabled` speak of `el`?
fn can_be_disabled(doc: &Document, el: NodeId) -> bool {
    matches!(
        doc.tag(el),
        Some("input" | "button" | "select" | "textarea" | "option" | "optgroup" | "fieldset")
    ) || doc.form.associated.contains_key(&el)
}

/// Can `el` be `required`?
fn is_field(doc: &Document, el: NodeId) -> bool {
    matches!(doc.tag(el), Some("input" | "select" | "textarea"))
}

/// `:read-write`: a text the user can change.
fn writable(doc: &Document, el: NodeId) -> bool {
    matches!(doc.tag(el), Some("input" | "textarea"))
        && doc.attr(el, "readonly").is_none()
        && !doc.is_disabled(el)
}

pub(crate) fn match_compound(c: &Compound, doc: &Document, el: NodeId, st: &ElementState) -> bool {
    let Some(e) = doc.element(el) else {
        return false;
    };
    if let Some(t) = &c.tag {
        let ok = if e.ns == Namespace::Html {
            e.name == *t
        } else {
            e.name.eq_ignore_ascii_case(t)
        };
        if !ok {
            return false;
        }
    }
    if let Some(id) = &c.id {
        let same = |have: &str| have == id || (doc.quirks && have.eq_ignore_ascii_case(id));
        if !e.id().is_some_and(same) {
            return false;
        }
    }
    for cls in &c.classes {
        let folded = || doc.quirks && e.classes.iter().any(|c| c.eq_ignore_ascii_case(cls));
        if !e.has_class(cls) && !folded() {
            return false;
        }
    }
    for a in &c.attrs {
        let Some(v) = e.attr(&a.name) else {
            return false;
        };
        let ci = a.case_insensitive || a.name == "type";
        let (mut v, mut want) = (Cow::from(v), Cow::from(&a.value));
        if ci && a.op != AttrOp::Exists {
            v = v.to_ascii_lowercase().into();
            want = want.to_ascii_lowercase().into();
        }
        let (v, want) = (&*v, &*want);
        let ok = match a.op {
            AttrOp::Exists => true,
            AttrOp::Equals => v == want,
            AttrOp::Includes => v.split_ascii_whitespace().any(|w| w == want),
            AttrOp::DashMatch => v
                .strip_prefix(want)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('-')),
            AttrOp::Prefix => !want.is_empty() && v.starts_with(want),
            AttrOp::Suffix => !want.is_empty() && v.ends_with(want),
            AttrOp::Substring => !want.is_empty() && v.contains(want),
        };
        if !ok {
            return false;
        }
    }
    for p in &c.pseudos {
        let ok = match p {
            PseudoClass::Root => doc.parent(el) == Some(doc.root()),
            PseudoClass::Scope => match st.scope.get() {
                Some(s) => s == el,
                None => doc.parent(el) == Some(doc.root()),
            },
            PseudoClass::Empty => doc.is_empty(el),
            PseudoClass::FirstChild => prev_element(doc, el).is_none(),
            PseudoClass::LastChild => next_element(doc, el).is_none(),
            PseudoClass::OnlyChild => {
                prev_element(doc, el).is_none() && next_element(doc, el).is_none()
            }
            PseudoClass::FirstOfType
            | PseudoClass::LastOfType
            | PseudoClass::OnlyOfType
            | PseudoClass::NthOfType(..)
            | PseudoClass::NthLastOfType(..) => {
                let name = &e.name;
                let same = |n: NodeId| doc.tag(n) == Some(name.as_str());
                let before =
                    || std::iter::successors(prev_element(doc, el), |&n| prev_element(doc, n));
                let after =
                    || std::iter::successors(next_element(doc, el), |&n| next_element(doc, n));
                match p {
                    PseudoClass::FirstOfType => !before().any(same),
                    PseudoClass::LastOfType => !after().any(same),
                    PseudoClass::OnlyOfType => !before().any(same) && !after().any(same),
                    PseudoClass::NthOfType(a, b) => {
                        nth_matches(*a, *b, before().filter(|&n| same(n)).count() as i32 + 1)
                    }
                    PseudoClass::NthLastOfType(a, b) => {
                        nth_matches(*a, *b, after().filter(|&n| same(n)).count() as i32 + 1)
                    }
                    _ => unreachable!(),
                }
            }
            PseudoClass::NthChild(a, b, of) | PseudoClass::NthLastChild(a, b, of) => {
                if let Some(list) = of {
                    if !matches_any(list, doc, el, st) {
                        return false;
                    }
                }
                let counts = |n: NodeId| {
                    of.as_ref()
                        .map(|l| matches_any(l, doc, n, st))
                        .unwrap_or(true)
                };
                let last = matches!(p, PseudoClass::NthLastChild(..));
                let mut idx = 1;
                let mut cur = if last {
                    next_element(doc, el)
                } else {
                    prev_element(doc, el)
                };
                while let Some(s) = cur {
                    if counts(s) {
                        idx += 1;
                    }
                    cur = if last {
                        next_element(doc, s)
                    } else {
                        prev_element(doc, s)
                    };
                }
                nth_matches(*a, *b, idx)
            }
            PseudoClass::Not(list) => !matches_any(list, doc, el, st),
            PseudoClass::Is(list) | PseudoClass::Where(list) => matches_any(list, doc, el, st),
            PseudoClass::Has(list) => list
                .iter()
                .any(|(lead, sel)| has_match(*lead, sel, doc, el, st)),
            PseudoClass::Link => {
                matches!(e.name.as_str(), "a" | "area") && e.attr("href").is_some()
            }
            PseudoClass::Visited => false,
            PseudoClass::Hover => st.hover.contains(&el),
            PseudoClass::Active => st.active.contains(&el),
            PseudoClass::Focus | PseudoClass::FocusVisible => st.focus == Some(el),
            PseudoClass::FocusWithin => st.focus_within.contains(&el),
            PseudoClass::Checked => match e.name.as_str() {
                "input" => matches!(doc.input_type(el), "checkbox" | "radio") && doc.is_checked(el),
                "option" => doc
                    .ancestors(el)
                    .find(|&a| doc.is(a, "select"))
                    .map_or(e.attr("selected").is_some(), |sel| {
                        doc.selected_options(sel).contains(&el)
                    }),
                _ => false,
            },
            PseudoClass::Disabled => doc.is_disabled(el),
            PseudoClass::Enabled => can_be_disabled(doc, el) && !doc.is_disabled(el),
            PseudoClass::Required => is_field(doc, el) && e.attr("required").is_some(),
            PseudoClass::Optional => is_field(doc, el) && e.attr("required").is_none(),
            PseudoClass::ReadOnly => !writable(doc, el),
            PseudoClass::ReadWrite => writable(doc, el),
            PseudoClass::PlaceholderShown => {
                matches!(e.name.as_str(), "input" | "textarea")
                    && e.attr("placeholder").is_some()
                    && doc.raw_value(el).is_empty()
            }
            PseudoClass::Valid => doc.validity_of(el) == Some(true),
            PseudoClass::Invalid => doc.validity_of(el) == Some(false),
            PseudoClass::UserValid => {
                doc.form.touched.contains(&el) && doc.validity_of(el) == Some(true)
            }
            PseudoClass::UserInvalid => {
                doc.form.touched.contains(&el) && doc.validity_of(el) == Some(false)
            }
            PseudoClass::InRange => doc.in_range(el) == Some(true),
            PseudoClass::OutOfRange => doc.in_range(el) == Some(false),
            PseudoClass::Default => match e.name.as_str() {
                "option" => e.attr("selected").is_some(),
                "input" if matches!(doc.input_type(el), "checkbox" | "radio") => {
                    e.attr("checked").is_some()
                }
                _ => {
                    doc.is_submit_button(el)
                        && doc
                            .form_owner(el)
                            .is_some_and(|f| doc.default_button(f) == Some(el))
                }
            },
            PseudoClass::Target => st.target == Some(el),
            PseudoClass::Lang(l) => {
                let mut cur = Some(el);
                let mut lang = None;
                while let Some(n) = cur {
                    if let Some(v) = doc.attr(n, "lang") {
                        lang = Some(v.to_ascii_lowercase());
                        break;
                    }
                    cur = doc.parent(n);
                }
                lang.map(|v| v == *l || v.starts_with(&format!("{l}-")))
                    .unwrap_or(false)
            }
            PseudoClass::Defined => doc.is_defined(el),
            PseudoClass::Never => false,
        };
        if !ok {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values;

    fn sel(s: &str) -> Vec<Selector> {
        parse_selector_list(&parse_component_values(s)).unwrap_or_else(|| panic!("parse {s}"))
    }

    fn html_doc(html: &str) -> Document {
        cs_html::parse_document(html, false)
    }

    fn find(doc: &Document, s: &str) -> Vec<String> {
        let list = sel(s);
        let st = ElementState::default();
        doc.descendants(doc.root())
            .filter(|&n| doc.is_element(n) && matches_any(&list, doc, n, &st))
            .map(|n| {
                doc.attr(n, "id")
                    .map(String::from)
                    .unwrap_or_else(|| doc.tag(n).unwrap().to_string())
            })
            .collect()
    }

    #[test]
    fn has_relative_selectors() {
        let d = html_doc(
            "<div id=a><p id=p1><b id=b1>x</b></p><span id=s1></span><p id=p2></p></div>\
             <div id=c><i id=i1></i></div><div id=e></div>",
        );
        assert_eq!(find(&d, "div:has(b)"), ["a"]);
        assert_eq!(find(&d, ":has(> b)"), ["p1"]);
        assert_eq!(find(&d, "div:has(> b)"), Vec::<String>::new());
        assert_eq!(find(&d, "div:has(> p > b)"), ["a"]);
        assert_eq!(find(&d, "p:has(+ span)"), ["p1"]);
        assert_eq!(find(&d, "p:has(~ p)"), ["p1"]);
        assert_eq!(find(&d, "p:has(~ span)"), ["p1"]);
        assert_eq!(find(&d, "body:has(#i1, #nope)"), ["body"]);
        assert_eq!(find(&d, "div:not(:has(*))"), ["e"]);
        assert_eq!(find(&d, "div:has(p b)"), ["a"]);
        assert_eq!(find(&d, "p:has(+ span + p)"), ["p1"]);
        // a descendant of a following sibling counts for `+`/`~`
        assert_eq!(find(&d, "#p1:has(+ span)"), ["p1"]);
        assert_eq!(find(&d, "#c:has(~ #e)"), ["c"]);
        // specificity is that of the most specific argument
        assert_eq!(sel("a:has(#x, .y)")[0].specificity, (1, 0, 1));
        // invalid arguments invalidate the whole selector
        assert!(parse_selector_list(&parse_component_values(":has()")).is_none());
        assert!(parse_selector_list(&parse_component_values(":has(a, )")).is_none());
        assert!(parse_selector_list(&parse_component_values(":has(a::before)")).is_none());
    }

    #[test]
    fn has_is_bounded_and_not_nested() {
        assert!(parse_selector_list(&parse_component_values("a:has(b:has(c))")).is_none());
        assert!(parse_selector_list(&parse_component_values("a:has(:not(:has(c)))")).is_none());
        let html = "<ul>".to_string() + &"<li>x</li>".repeat(50_000) + "</ul>";
        let d = html_doc(&html);
        let list = sel("li:has(~ .nomatch)");
        let st = ElementState::default();
        reset_has_budget();
        let start = std::time::Instant::now();
        let n = d
            .descendants(d.root())
            .filter(|&n| d.is_element(n) && matches_any(&list, &d, n, &st))
            .count();
        assert_eq!(n, 0);
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        // spent: it stops matching, even where it would match
        reset_has_budget();
        let d = html_doc("<p id=a><b></b></p>");
        let list = sel("p:has(b)");
        let p = d.get_element_by_id("a").unwrap();
        assert!(matches_any(&list, &d, p, &st));
        HAS_LEFT.with(|b| b.set(0));
        assert!(!matches_any(&list, &d, p, &st));
        reset_has_budget();
        assert!(matches_any(&list, &d, p, &st));
    }

    #[test]
    fn specificity() {
        assert_eq!(sel("a")[0].specificity, (0, 0, 1));
        assert_eq!(sel("#x .y > a:hover")[0].specificity, (1, 2, 1));
        assert_eq!(
            sel("ul li:nth-child(2n+1)::before")[0].specificity,
            (0, 1, 3)
        );
        assert_eq!(sel(":not(#a, .b) p")[0].specificity, (1, 0, 1));
        assert_eq!(sel(":where(#a) p")[0].specificity, (0, 0, 1));
        assert!(parse_selector_list(&parse_component_values("a::-webkit-scrollbar")).is_none());
        assert!(parse_selector_list(&parse_component_values("> a")).is_none());
        assert_eq!(parse_nth(&parse_component_values("-n + 3")), Some((-1, 3)));
        assert_eq!(parse_nth(&parse_component_values("odd")), Some((2, 1)));
        assert_eq!(parse_nth(&parse_component_values("5")), Some((0, 5)));
    }
}
