//! What a document's mutations can do to its styles, given its rules: which
//! elements [`Cascade::update`](crate::Cascade::update) has to look at.

use std::collections::{HashMap, HashSet};

use cs_dom::{Change, Changes, Document, ElementData, NodeId, ROOT};

use crate::cascade::name_hash;
use crate::selector::{match_compound, Combinator, Compound, ElementState, PseudoClass, Selector};

/// How far a change of an element reaches beyond the element itself.
const DESCENDANTS: u8 = 1;
/// The following siblings and what is in them.
const SIBLINGS: u8 = 2;
/// Anything: the element is in the argument of a `:has()`.
const ALL: u8 = 4;

/// The parts of the rules' selectors that matter to elements other than the
/// one that has them.
#[derive(Default)]
pub(crate) struct Features {
    /// By class, id, attribute or `:pseudo-class`: how far it reaches.
    reach: HashMap<u32, u8>,
    /// Selectors depend on an element's place among its siblings:
    /// `li:first-child`, `h1 + p`.
    places: bool,
    /// The compounds that do so for a descendant: the `li` of
    /// `li:first-child a`.
    place_above: Vec<Compound>,
    /// What an element has that a `:has()` looks for.
    has: HashSet<u32>,
    /// A `:has()` looks for something that `has` can't tell.
    has_any: bool,
    /// Selectors see what form controls hold (`:invalid`), so a change of
    /// that is a change of styles.
    pub state: bool,
}

impl Features {
    pub fn add(&mut self, s: &Selector) {
        self.selector(s, 0, false);
    }

    /// `s` says where an `@scope` starts or ends.
    pub fn add_scope(&mut self, s: &Selector) {
        self.selector(s, DESCENDANTS, false);
    }

    /// `reach`: how far a change of what `s` matches reaches. `nested`: `s`
    /// is the argument of a pseudo-class.
    fn selector(&mut self, s: &Selector, mut reach: u8, nested: bool) {
        for (i, (c, left)) in s.parts.iter().enumerate() {
            let by_sibling = i + 1 < s.parts.len() && is_sibling(*left);
            self.compound(c, reach);
            // the element that a nested selector is about is up to the
            // compound around it
            let seen = nested && i == 0 && reach & ALL == 0;
            if !seen && (by_sibling || depends_on_place(c)) {
                self.places = true;
                if reach & ALL != 0 {
                    self.has_any = true;
                } else if nested || reach & DESCENDANTS != 0 {
                    let c = Compound {
                        pseudos: Vec::new(),
                        ..if nested {
                            Compound::default()
                        } else {
                            c.clone()
                        }
                    };
                    if !self.place_above.contains(&c) {
                        self.place_above.push(c);
                    }
                }
            }
            reach = reach & ALL
                | if is_sibling(*left) {
                    SIBLINGS
                } else {
                    DESCENDANTS
                };
        }
    }

    fn compound(&mut self, c: &Compound, reach: u8) {
        for cl in &c.classes {
            self.reaches('.', cl, reach);
        }
        if let Some(id) = &c.id {
            self.reaches('#', id, reach);
        }
        for a in &c.attrs {
            self.reaches('[', &a.name, reach);
        }
        for p in &c.pseudos {
            if matches!(
                p,
                PseudoClass::Valid
                    | PseudoClass::Invalid
                    | PseudoClass::UserValid
                    | PseudoClass::UserInvalid
                    | PseudoClass::InRange
                    | PseudoClass::OutOfRange
                    | PseudoClass::PlaceholderShown
            ) {
                self.state = true;
                self.reaches('[', cs_dom::forms::STATE, reach);
            }
            let attrs: &[&str] = match p {
                PseudoClass::Not(l) | PseudoClass::Is(l) | PseudoClass::Where(l) => {
                    l.iter().for_each(|s| self.selector(s, reach, true));
                    &[]
                }
                PseudoClass::NthChild(_, _, Some(l)) | PseudoClass::NthLastChild(_, _, Some(l)) => {
                    // counts siblings on either side
                    l.iter()
                        .for_each(|s| self.selector(s, reach | SIBLINGS, true));
                    &[]
                }
                PseudoClass::Has(l) => {
                    for (lead, s) in l {
                        self.selector(s, ALL, true);
                        self.has_any |= is_sibling(*lead);
                        match main_name(s.key()) {
                            Some(h) => {
                                self.has.insert(h);
                            }
                            None => self.has_any = true,
                        }
                    }
                    &[]
                }
                PseudoClass::Empty => {
                    self.reaches(':', "empty", reach);
                    &[]
                }
                PseudoClass::Defined => {
                    self.reaches(':', "defined", reach);
                    &["is"]
                }
                PseudoClass::Lang(_) => {
                    self.reaches('[', "lang", reach | DESCENDANTS);
                    &[]
                }
                PseudoClass::Link => &["href"],
                PseudoClass::Checked => &["checked", "selected"],
                // (a field set's reaches what is in it)
                PseudoClass::Disabled | PseudoClass::Enabled => {
                    self.reaches('[', "disabled", reach | DESCENDANTS);
                    &[]
                }
                PseudoClass::Valid
                | PseudoClass::Invalid
                | PseudoClass::UserValid
                | PseudoClass::UserInvalid
                | PseudoClass::InRange
                | PseudoClass::OutOfRange => &[
                    "disabled",
                    "max",
                    "maxlength",
                    "min",
                    "minlength",
                    "multiple",
                    "pattern",
                    "readonly",
                    "required",
                    "step",
                    "type",
                    "value",
                ],
                PseudoClass::Default => &["checked", "selected", "type"],
                PseudoClass::Required | PseudoClass::Optional => &["required"],
                PseudoClass::ReadOnly | PseudoClass::ReadWrite => &["readonly"],
                PseudoClass::PlaceholderShown => &["placeholder", "value"],
                _ => &[],
            };
            for a in attrs {
                self.reaches('[', a, reach);
            }
        }
    }

    fn reaches(&mut self, kind: char, name: &str, reach: u8) {
        *self.reach.entry(name_hash(kind, name)).or_default() |= reach;
    }

    fn reach(&self, kind: char, name: &str) -> u8 {
        self.reach
            .get(&name_hash(kind, name))
            .copied()
            .unwrap_or_default()
    }

    fn sees_empty(&self) -> bool {
        self.reach.contains_key(&name_hash(':', "empty"))
    }

    /// Does a `:has()` look for `e`?
    fn sought(&self, e: &ElementData) -> bool {
        self.has.contains(&name_hash('<', &e.name))
            || e.id()
                .is_some_and(|i| self.has.contains(&name_hash('#', i)))
            || e.classes
                .iter()
                .any(|c| self.has.contains(&name_hash('.', c)))
    }

    /// The elements whose styles `changes` can change. `Err`: any, and why.
    pub fn stale(
        &self,
        doc: &Document,
        changes: &Changes,
        state: &ElementState,
    ) -> Result<Stale, &'static str> {
        if changes.overflow {
            return Err("many changes");
        }
        let mut out = Stale::default();
        let mut parents = HashSet::new();
        for c in &changes.list {
            match c {
                Change::Attr { node, name, old } => {
                    let n = *node;
                    let Some(e) = doc.element(n) else { continue };
                    let mut reach = 0;
                    match name.as_str() {
                        "class" => {
                            let old = old.as_deref().unwrap_or("");
                            let was = || old.split_ascii_whitespace();
                            let lost = was().filter(|c| !e.has_class(c));
                            let new = e.classes.iter().map(String::as_str);
                            for c in lost.chain(new.filter(|c| !was().any(|o| o == *c))) {
                                reach |= self.reach('.', c);
                            }
                        }
                        "id" => {
                            for id in old.as_deref().into_iter().chain(e.id()) {
                                reach |= self.reach('#', id);
                            }
                        }
                        // hints for the cells
                        "cellpadding" | "border" if e.name == "table" => reach = DESCENDANTS,
                        _ => {}
                    }
                    reach |= self.reach('[', name);
                    out.mark(doc, n, reach)?;
                }
                Change::Defined(n) => out.mark(doc, *n, self.reach(':', "defined"))?,
                Change::Text { parent, empties } => {
                    let empties = *empties && self.sees_empty();
                    // a hint for `<mi>` looks at its text
                    if empties || doc.tag(*parent) == Some("mi") {
                        out.mark(doc, *parent, self.reach(':', "empty"))?;
                    }
                }
                Change::Child { parent, child } => {
                    if *parent == ROOT {
                        return Err("a new root");
                    }
                    if !doc.is_element(*child) {
                        continue;
                    }
                    let sought = || {
                        doc.descendants(*child)
                            .filter_map(|n| doc.element(n))
                            .any(|e| self.sought(e))
                    };
                    if self.has_any || (!self.has.is_empty() && sought()) {
                        return Err(":has() and new elements");
                    }
                    out.moved.push(*child);
                    if connected(doc, *child) {
                        out.deep.insert(*child);
                    }
                    if self.sees_empty() {
                        out.mark(doc, *parent, self.reach(':', "empty"))?;
                    }
                    if self.places && connected(doc, *parent) {
                        parents.insert(*parent);
                    }
                }
            }
        }
        for p in parents {
            for k in doc.element_children(p) {
                let above = |c: &Compound| match_compound(c, doc, k, state);
                if self.place_above.iter().any(above) {
                    out.deep.insert(k);
                } else {
                    out.own.insert(k);
                }
            }
        }
        for n in out.own.iter().chain(&out.deep) {
            for a in doc.ancestors(*n) {
                if !out.above.insert(a) {
                    break;
                }
            }
        }
        Ok(out)
    }
}

/// Elements to compute the style of.
#[derive(Default)]
pub(crate) struct Stale {
    /// Only the element.
    pub own: HashSet<NodeId>,
    /// The element and what is in it.
    pub deep: HashSet<NodeId>,
    /// The ancestors of those.
    pub above: HashSet<NodeId>,
    /// Elements that came, went or are elsewhere now.
    pub moved: Vec<NodeId>,
}

impl Stale {
    /// `n` changed, which reaches so far.
    fn mark(&mut self, doc: &Document, n: NodeId, reach: u8) -> Result<(), &'static str> {
        if reach & ALL != 0 {
            return Err(":has() and a changed attribute");
        }
        if !connected(doc, n) {
            return Ok(());
        }
        match doc.parent(n) {
            Some(ROOT) if reach & SIBLINGS != 0 => return Err("siblings of the root"),
            Some(p) if reach & SIBLINGS != 0 => self.deep.insert(p),
            _ if reach & DESCENDANTS != 0 => self.deep.insert(n),
            _ => self.own.insert(n),
        };
        Ok(())
    }
}

pub(crate) fn connected(doc: &Document, n: NodeId) -> bool {
    n == ROOT || doc.ancestors(n).any(|a| a == ROOT)
}

fn is_sibling(c: Combinator) -> bool {
    matches!(c, Combinator::NextSibling | Combinator::SubsequentSibling)
}

/// Does the compound itself look at the element's place among its siblings?
fn place(c: &Compound) -> bool {
    c.pseudos.iter().any(|p| {
        matches!(
            p,
            PseudoClass::FirstChild
                | PseudoClass::LastChild
                | PseudoClass::OnlyChild
                | PseudoClass::FirstOfType
                | PseudoClass::LastOfType
                | PseudoClass::OnlyOfType
                | PseudoClass::NthChild(..)
                | PseudoClass::NthLastChild(..)
                | PseudoClass::NthOfType(..)
                | PseudoClass::NthLastOfType(..)
        )
    })
}

/// [`place`], also in the arguments about the element: `:not(:first-child)`.
fn depends_on_place(c: &Compound) -> bool {
    place(c)
        || c.pseudos.iter().any(|p| match p {
            PseudoClass::Not(l) | PseudoClass::Is(l) | PseudoClass::Where(l) => l.iter().any(|s| {
                depends_on_place(s.key()) || (s.parts.len() > 1 && is_sibling(s.parts[0].1))
            }),
            _ => false,
        })
}

/// Something every element that `c` matches has.
fn main_name(c: &Compound) -> Option<u32> {
    let id = c.id.as_ref().map(|i| name_hash('#', i));
    let class = || c.classes.first().map(|c| name_hash('.', c));
    id.or_else(class)
        .or_else(|| c.tag.as_ref().map(|t| name_hash('<', t)))
}
