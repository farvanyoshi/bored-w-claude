//! What a document's mutations can do to its styles, given its rules: which
//! elements [`Cascade::update`](crate::Cascade::update) has to look at.

use std::collections::{HashMap, HashSet};

use cs_dom::{Change, Changes, Document, ElementData, NodeId, ROOT};

use crate::cascade::name_hash;
use crate::direction;
use crate::selector::{
    has_any, match_compound, Combinator, Compound, ElementState, PseudoClass, Selector,
};

/// How far a change of an element reaches beyond the element itself.
const DESCENDANTS: u8 = 1;
/// The following siblings and what is in them.
const SIBLINGS: u8 = 2;
/// To the elements with a `:has()` that looks for the element.
const HAS: u8 = 4;

/// Most answers of `:has()` that are remembered.
const MAX_KNOWN: usize = 256;

/// A compound with a `:has()`.
#[derive(Clone)]
struct HasAt {
    /// Without its pseudo-classes.
    compound: Compound,
    list: Vec<(Combinator, Selector)>,
    /// How far a change of the answer reaches.
    reach: u8,
    /// It looks at the following siblings: `:has(+ p)`.
    siblings: bool,
}

/// The parts of the rules' selectors that matter to elements other than the
/// one that has them.
#[derive(Clone, Default)]
pub(crate) struct Features {
    /// By class, id, attribute or `:pseudo-class`: how far it reaches.
    reach: HashMap<u32, u8>,
    /// Selectors depend on an element's place among its siblings:
    /// `li:first-child`, `h1 + p`.
    places: bool,
    /// The compounds that do so for a descendant: the `li` of
    /// `li:first-child a`.
    place_above: Vec<Compound>,
    /// What an element has that a `:has()` looks for, and which of `has_at`
    /// those are.
    has: HashMap<u32, Vec<usize>>,
    /// Those that look for something that `has` can't tell.
    has_any: Vec<usize>,
    /// Those that see a class, id, attribute or `:pseudo-class`.
    has_names: HashMap<u32, Vec<usize>>,
    /// Selectors see what form controls hold (`:invalid`), so a change of
    /// that is a change of styles.
    pub state: bool,
    /// What a `:has()` sees can be outside of its element (and the
    /// siblings): `:has(:not(.a .b))`.
    has_far: bool,
    has_at: Vec<HasAt>,
    /// The answers that the styles are made with, by element and place in
    /// `has_at`, of some whose change reaches beyond the element.
    known: HashMap<(NodeId, usize), bool>,
}

impl Features {
    /// Also see what the rules behind `other` see.
    pub fn merge(&mut self, other: &Features) {
        for (&k, &v) in &other.reach {
            *self.reach.entry(k).or_default() |= v;
        }
        self.places |= other.places;
        for c in &other.place_above {
            if !self.place_above.contains(c) {
                self.place_above.push(c.clone());
            }
        }
        self.has_far |= other.has_far;
        // the `:has()`s go by their place, so theirs follow ours
        let first = self.has_at.len();
        let moved = |v: &[usize]| v.iter().map(|i| i + first).collect::<Vec<_>>();
        for (&k, v) in &other.has {
            self.has.entry(k).or_default().extend(moved(v));
        }
        for (&k, v) in &other.has_names {
            self.has_names.entry(k).or_default().extend(moved(v));
        }
        self.has_any.extend(moved(&other.has_any));
        self.has_at.extend(other.has_at.iter().cloned());
    }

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
            let seen = nested && i == 0 && reach & HAS == 0;
            if !seen && (by_sibling || depends_on_place(c)) {
                self.places = true;
                if reach & HAS != 0 {
                    self.has_any.push(self.has_at.len() - 1);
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
            reach = reach & HAS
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
                    self.has_far |= reach & HAS != 0 && l.iter().any(|s| s.parts.len() > 1);
                    l.iter().for_each(|s| self.selector(s, reach, true));
                    &[]
                }
                PseudoClass::NthChild(_, _, Some(l)) | PseudoClass::NthLastChild(_, _, Some(l)) => {
                    // counts siblings on either side
                    self.has_far |= reach & HAS != 0;
                    l.iter()
                        .for_each(|s| self.selector(s, reach | SIBLINGS, true));
                    &[]
                }
                PseudoClass::Has(l) => {
                    self.has_far |= reach & HAS != 0;
                    self.has_at.push(HasAt {
                        compound: Compound {
                            pseudos: Vec::new(),
                            ..c.clone()
                        },
                        list: l.clone(),
                        reach,
                        siblings: l.iter().any(|(lead, _)| is_sibling(*lead)),
                    });
                    let i = self.has_at.len() - 1;
                    for (lead, s) in l {
                        self.selector(s, HAS, true);
                        match main_name(s.key()) {
                            Some(h) if !is_sibling(*lead) => self.has.entry(h).or_default().push(i),
                            _ => self.has_any.push(i),
                        }
                    }
                    &[]
                }
                PseudoClass::Host(Some(l)) => {
                    l.iter().for_each(|s| self.selector(s, reach, true));
                    &[]
                }
                PseudoClass::HostContext(l) => {
                    // about elements around the host, so around all in it
                    l.iter()
                        .for_each(|s| self.selector(s, reach | DESCENDANTS, true));
                    &[]
                }
                PseudoClass::Scope | PseudoClass::Lang(_) if reach & HAS != 0 => {
                    self.has_far = true;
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
        let name = name_hash(kind, name);
        *self.reach.entry(name).or_default() |= reach;
        if reach & HAS != 0 {
            let has = self.has_names.entry(name).or_default();
            has.push(self.has_at.len() - 1);
        }
    }

    /// How far a change of `name` reaches; adds the `:has()`s that see it to
    /// `ask`.
    fn reach(&self, kind: char, name: &str, ask: &mut HashSet<usize>) -> u8 {
        let name = name_hash(kind, name);
        let reach = self.reach.get(&name).copied().unwrap_or_default();
        if reach & HAS != 0 {
            ask.extend(self.has_names.get(&name).into_iter().flatten());
        }
        reach
    }

    fn sees_empty(&self) -> bool {
        self.reach.contains_key(&name_hash(':', "empty"))
    }

    /// Add the `:has()`s that look for `e` to `ask`.
    fn sought(&self, e: &ElementData, ask: &mut HashSet<usize>) {
        let classes = e.classes.iter().map(|c| name_hash('.', c));
        let id = e.id().map(|i| name_hash('#', i));
        for name in classes.chain(id).chain([name_hash('<', &e.name)]) {
            ask.extend(self.has.get(&name).into_iter().flatten());
        }
    }

    /// The elements whose styles `changes` can change. `Err`: any, and why.
    pub fn stale(
        &mut self,
        doc: &Document,
        changes: &Changes,
        state: &ElementState,
    ) -> Result<Stale, &'static str> {
        if changes.overflow {
            return Err("many changes");
        }
        let mut out = Stale::default();
        let mut parents = HashSet::new();
        let mut ask = HashSet::new();
        self.forget_moved(doc, changes);
        let mut from = None;
        for c in &changes.list {
            // the text that says which way an element runs
            let at = match c {
                Change::Attr { node, name, .. } if name == "dir" => doc.parent(*node),
                Change::Text { parent, .. } | Change::Child { parent, .. } => Some(*parent),
                _ => None,
            };
            if let Some(at) = at.filter(|_| from != at) {
                from = Some(at);
                if let Some(n) = direction::depends_on_text(doc, at) {
                    out.mark(doc, n, DESCENDANTS)?;
                }
            }
            match c {
                Change::Attr { node, name, old } => {
                    let n = *node;
                    let Some(e) = doc.element(n) else { continue };
                    if doc.has_shadows() {
                        // what is slotted where, and what is which part
                        match name.as_str() {
                            "slot" => out.reslot(doc, doc.parent(n)),
                            "name" if e.name == "slot" => {
                                let root = doc.containing_shadow_root(n);
                                out.reslot(doc, root.and_then(|r| doc.shadow_host(r)));
                            }
                            "part" | "exportparts" => out.mark(doc, n, DESCENDANTS)?,
                            _ => {}
                        }
                    }
                    let mut reach = 0;
                    match name.as_str() {
                        "class" => {
                            let old = old.as_deref().unwrap_or("");
                            let was = || old.split_ascii_whitespace();
                            let lost = was().filter(|c| !e.has_class(c));
                            let new = e.classes.iter().map(String::as_str);
                            for c in lost.chain(new.filter(|c| !was().any(|o| o == *c))) {
                                reach |= self.reach('.', c, &mut ask);
                            }
                        }
                        "id" => {
                            for id in old.as_deref().into_iter().chain(e.id()) {
                                reach |= self.reach('#', id, &mut ask);
                            }
                        }
                        // hints for the cells
                        "cellpadding" | "border" if e.name == "table" => reach = DESCENDANTS,
                        _ => {}
                    }
                    reach |= self.reach('[', name, &mut ask);
                    out.mark(doc, n, reach)?;
                }
                Change::Defined(n) => out.mark(doc, *n, self.reach(':', "defined", &mut ask))?,
                Change::Text { parent, empties } => {
                    out.slots(doc, *parent);
                    let empties = *empties && self.sees_empty();
                    // a hint for `<mi>` looks at its text
                    if empties || doc.tag(*parent) == Some("mi") {
                        out.mark(doc, *parent, self.reach(':', "empty", &mut ask))?;
                    }
                }
                Change::Shadow(host) => out.reslot(doc, Some(*host)),
                Change::Child { parent, child } => {
                    // a slot's fallback shows or hides
                    out.slots(doc, *parent);
                    if *parent == ROOT {
                        return Err("a new root");
                    }
                    if !doc.is_element(*child) {
                        continue;
                    }
                    ask.extend(&self.has_any);
                    if !self.has.is_empty() {
                        let inside = doc.descendants(*child).filter_map(|n| doc.element(n));
                        inside.for_each(|e| self.sought(e, &mut ask));
                    }
                    out.moved.push(*child);
                    if doc.is_connected(*child) {
                        out.deep.insert(*child);
                    }
                    if self.sees_empty() {
                        out.mark(doc, *parent, self.reach(':', "empty", &mut ask))?;
                    }
                    if self.places && doc.is_connected(*parent) {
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
        if !ask.is_empty() {
            self.ask_again(&ask, doc, changes, state, &mut out)?;
        }
        for n in out.own.iter().chain(&out.deep) {
            for a in doc.flat_ancestors(*n) {
                if !out.above.insert(a) {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Forget what is known of elements that came, went or moved.
    fn forget_moved(&mut self, doc: &Document, changes: &Changes) {
        if self.known.is_empty() {
            return;
        }
        let moved: HashSet<NodeId> = changes
            .list
            .iter()
            .filter_map(|c| match c {
                Change::Child { child, .. } => Some(*child),
                _ => None,
            })
            .collect();
        if !moved.is_empty() {
            let gone =
                |n: NodeId| moved.contains(&n) || doc.ancestors(n).any(|a| moved.contains(&a));
            self.known.retain(|(n, _), _| !gone(*n));
        }
    }

    /// Mark what those of `which` `:has()`s reach that have another answer
    /// now. They are of an ancestor of a change, or of a sibling before one.
    fn ask_again(
        &mut self,
        which: &HashSet<usize>,
        doc: &Document,
        changes: &Changes,
        state: &ElementState,
        out: &mut Stale,
    ) -> Result<(), &'static str> {
        if self.has_far {
            return Err("a :has() that sees far");
        }
        // Where an element was is known only to the changes that moved it or
        // what it was in, so each of them counts.
        let mut around = HashSet::new();
        for c in &changes.list {
            let from = match c {
                Change::Attr { node: n, .. } | Change::Defined(n) => doc.parent(*n),
                Change::Text { parent, .. } => doc.parent(*parent),
                Change::Child { parent, .. } => Some(*parent),
                // (`:has()` does not look into shadow trees)
                Change::Shadow(_) => None,
            };
            let Some(from) = from.filter(|n| doc.is_connected(*n)) else {
                continue;
            };
            for a in std::iter::once(from).chain(doc.ancestors(from)) {
                if !around.insert(a) {
                    break;
                }
            }
        }
        let Features { has_at, known, .. } = self;
        for &i in which {
            let h = &has_at[i];
            let mut ask = |n: NodeId| -> Result<(), &'static str> {
                if !match_compound(&h.compound, doc, n, state) {
                    return Ok(());
                }
                if h.reach != 0 {
                    let now =
                        has_any(&h.list, doc, n, state).ok_or("much to look at for :has()")?;
                    let room = known.len() < MAX_KNOWN;
                    let before = match known.get_mut(&(n, i)) {
                        Some(k) => Some(std::mem::replace(k, now)),
                        None if room => known.insert((n, i), now),
                        None => None,
                    };
                    if before == Some(now) {
                        return Ok(());
                    }
                }
                out.mark(doc, n, h.reach)
            };
            for a in &around {
                ask(*a)?;
                if h.siblings {
                    doc.element_children(*a).try_for_each(&mut ask)?;
                }
            }
        }
        Ok(())
    }

    /// Every style was computed anew: with these answers.
    pub fn refresh(&mut self, doc: &Document, state: &ElementState) {
        let Features { has_at, known, .. } = self;
        known.retain(|(n, i), k| {
            let now = doc
                .is_connected(*n)
                .then(|| has_any(&has_at[*i].list, doc, *n, state));
            now.flatten().map(|now| *k = now).is_some()
        });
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
    /// The slots of `host`'s shadow tree may show other nodes now.
    fn reslot(&mut self, doc: &Document, host: Option<NodeId>) {
        if let Some(h) = host.filter(|&h| doc.shadow_root(h).is_some() && doc.is_connected(h)) {
            // some of what had a style may not be rendered any more
            self.moved.push(h);
            self.deep.insert(h);
        }
    }

    /// The children of `parent` changed: if it is a shadow host, look into
    /// its slots for elements that have no style yet.
    fn slots(&mut self, doc: &Document, parent: NodeId) {
        for &slot in doc.slots_of(parent) {
            if !doc.assigned_nodes(slot).is_empty() {
                // the fallback is not rendered
                self.moved.extend(doc.children(slot));
            }
            for a in std::iter::once(slot).chain(doc.flat_ancestors(slot)) {
                if !self.above.insert(a) {
                    break;
                }
            }
        }
    }

    /// `n` changed, which reaches so far.
    fn mark(&mut self, doc: &Document, n: NodeId, reach: u8) -> Result<(), &'static str> {
        if !doc.is_connected(n) {
            return Ok(());
        }
        match doc.parent(n) {
            Some(ROOT) if reach & SIBLINGS != 0 => return Err("siblings of the root"),
            // the walk goes by the host, not by its shadow root
            Some(p) if reach & SIBLINGS != 0 => self.deep.insert(doc.shadow_host(p).unwrap_or(p)),
            _ if reach & DESCENDANTS != 0 => self.deep.insert(n),
            _ => self.own.insert(n),
        };
        Ok(())
    }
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
