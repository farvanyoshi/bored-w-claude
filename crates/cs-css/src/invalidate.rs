//! What a document's mutations can do to its styles, given its rules: which
//! elements [`Cascade::update`](crate::Cascade::update) has to look at.

use std::collections::{HashMap, HashSet};

use cs_dom::{Change, Changes, Document, ElementData, NodeId, ROOT};

use crate::cascade::name_hash;
use crate::direction;
use crate::selector::{
    has_any, matches, AttrSel, Combinator, Compound, ElementState, PseudoClass, Selector,
};

/// How far a change of an element reaches beyond the element itself.
const DESCENDANTS: u8 = 1;
/// The following siblings and what is in them.
const SIBLINGS: u8 = 2;
/// To the elements with a `:has()` that looks for the element.
const HAS: u8 = 4;

/// Most answers of `:has()` that are remembered.
const MAX_KNOWN: usize = 256;
/// Most selectors of one attribute that are asked what a change means to
/// them.
const MAX_ATTRS: usize = 64;
/// The same for the compounds with `:hover`, `:focus`, ...
const MAX_STATES: usize = 1024;

/// A compound with a `:has()`.
#[derive(Clone)]
struct HasAt {
    /// What an element with it matches (see [`without_pseudos`]).
    place: Vec<Selector>,
    list: Vec<(Combinator, Selector)>,
    /// How far a change of the answer reaches.
    reach: u8,
    /// It looks at the following siblings: `:has(+ p)`.
    siblings: bool,
}

/// The first compound of `parts` without its pseudo-classes, and those to
/// its left up to one that has any: matches at least what `parts` does.
fn without_pseudos(parts: &[(Compound, Combinator)]) -> Selector {
    let mut n = 1;
    while n < parts.len()
        && parts[n].0.pseudos.is_empty()
        && !matches!(parts[n - 1].1, Combinator::Slot | Combinator::Part)
    {
        n += 1;
    }
    let bare = |(c, left): &(Compound, Combinator)| {
        let pseudos = Vec::new();
        (
            Compound {
                pseudos,
                ..c.clone()
            },
            *left,
        )
    };
    Selector {
        parts: parts.iter().take(n).map(bare).collect(),
        specificity: (0, 0, 0),
        pseudo_element: None,
    }
}

/// The first compound of `parts` and what is above it, without what depends
/// on the element's place or state: matches at least what `parts` does, and
/// whatever changes that is noticed on its own.
fn lasting(parts: &[(Compound, Combinator)]) -> Selector {
    let bare = |c: &Compound| Compound {
        pseudos: c.pseudos.iter().filter_map(either).collect(),
        ..c.clone()
    };
    let mut kept = vec![(bare(&parts[0].0), parts[0].1)];
    for (i, (c, left)) in parts.iter().enumerate().skip(1) {
        let above = matches!(parts[i - 1].1, Combinator::Descendant | Combinator::Child);
        if !above || c.pseudos.iter().any(about_host) {
            break;
        }
        kept.push((bare(c), *left));
    }
    Selector {
        parts: kept,
        specificity: (0, 0, 0),
        pseudo_element: None,
    }
}

/// What is [`lasting`] of `:is()`.
fn either(p: &PseudoClass) -> Option<PseudoClass> {
    match p {
        PseudoClass::Is(l) | PseudoClass::Where(l) => Some(PseudoClass::Is(
            l.iter().map(|s| lasting(&s.parts)).collect(),
        )),
        _ => None,
    }
}

/// Can what matches it be outside of the tree of the rule?
fn about_host(p: &PseudoClass) -> bool {
    match p {
        PseudoClass::Host(_) | PseudoClass::HostContext(_) | PseudoClass::Scope => true,
        PseudoClass::Is(l) | PseudoClass::Where(l) | PseudoClass::Not(l) => l
            .iter()
            .flat_map(|s| &s.parts)
            .any(|(c, _)| c.pseudos.iter().any(about_host)),
        _ => false,
    }
}

/// A compound and those to its left.
struct Parts<'a> {
    list: &'a [(Compound, Combinator)],
    /// For the argument of a pseudo-class: what else is asked of the
    /// element.
    outer: Option<&'a Parts<'a>>,
}

/// An attribute selector.
#[derive(Clone, PartialEq)]
struct AttrAt {
    sel: AttrSel,
    /// The place in `has_at` of the `:has()` it is in.
    has: Option<usize>,
}

/// A compound with a pseudo-class of [`ElementState`].
#[derive(Clone)]
struct StateAt {
    /// What an element with it matches (see [`lasting`]).
    place: Selector,
    reach: u8,
    /// The place in `has_at` of the `:has()` it is in.
    has: Option<usize>,
}

/// The parts of the rules' selectors that matter to elements other than the
/// one that has them.
#[derive(Clone, Default)]
pub(crate) struct Features {
    /// By class, id, attribute or `:pseudo-class`: how far it reaches.
    reach: HashMap<u32, u8>,
    /// By attribute, the selectors that look at its value, and how far a
    /// change of their answer reaches. `reach` has it when they are many.
    attrs: HashMap<u32, Vec<(AttrAt, u8)>>,
    /// By `:hover`, `:focus` and the like, the compounds with it. `reach` has
    /// it when they are many.
    states: HashMap<u32, Vec<StateAt>>,
    /// Selectors depend on an element's place among its siblings:
    /// `li:first-child`, `h1 + p`.
    places: bool,
    /// How far they look ahead for that.
    ahead: Ahead,
    /// The compounds that do so for a descendant: the `li` of
    /// `li:first-child a` (see [`lasting`]).
    place_above: Vec<(Selector, Ahead)>,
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
        let first = self.has_at.len();
        for (&k, v) in &other.attrs {
            for (at, r) in v {
                let mut at = at.clone();
                at.has = at.has.map(|i| i + first);
                self.attr(k, at, *r);
            }
        }
        for (&k, v) in &other.states {
            for at in v {
                let mut at = at.clone();
                at.has = at.has.map(|i| i + first);
                self.state_at(k, at);
            }
        }
        self.places |= other.places;
        self.ahead = self.ahead.max(other.ahead);
        for c in &other.place_above {
            if !self.place_above.contains(c) {
                self.place_above.push(c.clone());
            }
        }
        self.has_far |= other.has_far;
        // the `:has()`s go by their place, so theirs follow ours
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
        self.selector(s, 0, false, None);
    }

    /// `s` says where an `@scope` starts or ends.
    pub fn add_scope(&mut self, s: &Selector) {
        self.selector(s, DESCENDANTS, false, None);
    }

    /// `reach`: how far a change of what `s` matches reaches. `nested`: `s`
    /// is the argument of a pseudo-class, of an element that matches `outer`.
    fn selector(&mut self, s: &Selector, mut reach: u8, nested: bool, outer: Option<&Parts>) {
        for (i, (c, left)) in s.parts.iter().enumerate() {
            let by_sibling = i + 1 < s.parts.len() && is_sibling(*left);
            let parts = Parts {
                list: &s.parts[i..],
                outer: outer.filter(|_| i == 0),
            };
            self.compound(&parts, reach);
            // the element that a nested selector is about is up to the
            // compound around it
            let seen = nested && i == 0 && reach & HAS == 0;
            if !seen && (by_sibling || depends_on_place(c)) {
                let ahead = looks_ahead(&s.parts[i..]);
                self.places = true;
                self.ahead = self.ahead.max(ahead);
                if reach & HAS != 0 {
                    self.has_any.push(self.has_at.len() - 1);
                } else if nested || reach & DESCENDANTS != 0 {
                    let at = (lasting(&s.parts[i..]), ahead);
                    if !self.place_above.contains(&at) {
                        self.place_above.push(at);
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

    /// The first of `parts`.
    fn compound(&mut self, parts: &Parts, reach: u8) {
        let c = &parts.list[0].0;
        for cl in &c.classes {
            self.reaches('.', cl, reach);
        }
        if let Some(id) = &c.id {
            self.reaches('#', id, reach);
        }
        for a in &c.attrs {
            let at = AttrAt {
                sel: a.clone(),
                has: (reach & HAS != 0).then(|| self.has_at.len() - 1),
            };
            self.attr(name_hash('[', &a.name), at, reach);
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
                    l.iter()
                        .for_each(|s| self.selector(s, reach, true, Some(parts)));
                    &[]
                }
                PseudoClass::NthChild(_, _, Some(l)) | PseudoClass::NthLastChild(_, _, Some(l)) => {
                    // counts siblings on either side
                    self.has_far |= reach & HAS != 0;
                    l.iter()
                        .for_each(|s| self.selector(s, reach | SIBLINGS, true, None));
                    &[]
                }
                PseudoClass::Has(l) => {
                    self.has_far |= reach & HAS != 0;
                    self.has_at.push(HasAt {
                        place: std::iter::successors(Some(parts), |p| p.outer)
                            .map(|p| without_pseudos(p.list))
                            .filter(|s| s.parts.len() > 1 || *s.key() != Compound::default())
                            .collect(),
                        list: l.clone(),
                        reach,
                        siblings: l.iter().any(|(lead, _)| is_sibling(*lead)),
                    });
                    let i = self.has_at.len() - 1;
                    for (lead, s) in l {
                        self.selector(s, HAS, true, None);
                        match main_name(s.key()) {
                            Some(h) if !is_sibling(*lead) => self.has.entry(h).or_default().push(i),
                            _ => self.has_any.push(i),
                        }
                    }
                    &[]
                }
                PseudoClass::Host(Some(l)) => {
                    l.iter().for_each(|s| self.selector(s, reach, true, None));
                    &[]
                }
                PseudoClass::HostContext(l) => {
                    // about elements around the host, so around all in it
                    l.iter()
                        .for_each(|s| self.selector(s, reach | DESCENDANTS, true, None));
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
                PseudoClass::Hover
                | PseudoClass::Active
                | PseudoClass::Focus
                | PseudoClass::FocusVisible
                | PseudoClass::FocusWithin
                | PseudoClass::Target => {
                    let name = match p {
                        PseudoClass::Hover => "hover",
                        PseudoClass::Active => "active",
                        PseudoClass::FocusWithin => "focus-within",
                        PseudoClass::Target => "target",
                        _ => "focus",
                    };
                    let at = StateAt {
                        place: lasting(parts.list),
                        reach,
                        has: (reach & HAS != 0).then(|| self.has_at.len() - 1),
                    };
                    self.state_at(name_hash(':', name), at);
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

    fn attr(&mut self, name: u32, at: AttrAt, reach: u8) {
        let list = self.attrs.entry(name).or_default();
        if let Some((_, r)) = list.iter_mut().find(|(a, _)| *a == at) {
            *r |= reach;
        } else if list.len() < MAX_ATTRS {
            list.push((at, reach));
        } else {
            *self.reach.entry(name).or_default() |= reach;
            self.has_names.entry(name).or_default().extend(at.has);
        }
    }

    fn state_at(&mut self, name: u32, at: StateAt) {
        let list = self.states.entry(name).or_default();
        if list.len() < MAX_STATES {
            list.push(at);
        } else {
            *self.reach.entry(name).or_default() |= at.reach;
            self.has_names.entry(name).or_default().extend(at.has);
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

    /// [`Self::reach`] of the attribute `name`, whose value changed.
    fn reach_of_attr(
        &self,
        name: &str,
        (old, new): (Option<&str>, Option<&str>),
        ask: &mut HashSet<usize>,
    ) -> u8 {
        let mut reach = self.reach('[', name, ask);
        for (at, r) in self.attrs.get(&name_hash('[', name)).into_iter().flatten() {
            if at.sel.matches(old) != at.sel.matches(new) {
                reach |= r;
                ask.extend(at.has);
            }
        }
        reach
    }

    /// How far it reaches that `n` matches the pseudo-class `name` or no
    /// longer does. `None`: no rule can tell.
    fn reach_of_state(
        &self,
        doc: &Document,
        n: NodeId,
        name: &str,
        state: &ElementState,
        ask: &mut HashSet<usize>,
    ) -> Option<u8> {
        let hash = name_hash(':', name);
        let many = self.reach.contains_key(&hash);
        let mut reach = many.then(|| self.reach(':', name, ask));
        for at in self.states.get(&hash).into_iter().flatten() {
            if matches(&at.place, doc, n, state) {
                *reach.get_or_insert(0) |= at.reach;
                ask.extend(at.has);
            }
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

    /// The elements whose styles `changes` can change, and that `state` is no
    /// longer `old`. `Err`: any, and why.
    pub fn stale(
        &mut self,
        doc: &Document,
        changes: &Changes,
        old: &ElementState,
        state: &ElementState,
    ) -> Result<Stale, &'static str> {
        if changes.overflow {
            return Err("many changes");
        }
        let mut out = Stale::default();
        let mut parents = HashSet::new();
        // is it, or was it, `:empty`? No if an element in it stayed
        let moved: HashSet<NodeId> = match self.sees_empty() {
            true => changes.list.iter().filter_map(child_of).collect(),
            false => HashSet::new(),
        };
        let mut asked = HashMap::new();
        let mut empties = |n: NodeId| -> bool {
            let stays = |k: NodeId| doc.is_element(k) && !moved.contains(&k);
            *asked
                .entry(n)
                .or_insert_with(|| !doc.children(n).any(stays))
        };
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
                    let values = (old.as_deref(), e.attr(name));
                    reach |= self.reach_of_attr(name, values, &mut ask);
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
                Change::Child { parent, child, .. } => {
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
                    if self.sees_empty() && empties(*parent) {
                        out.mark(doc, *parent, self.reach(':', "empty", &mut ask))?;
                    }
                    if self.places && doc.is_connected(*parent) {
                        parents.insert(*parent);
                    }
                }
            }
        }
        for p in parents {
            // those before the first that came only see it if they look ahead
            let kids: Vec<NodeId> = doc.element_children(p).collect();
            let first = first_new(&kids, p, changes);
            for (i, &k) in kids.iter().enumerate() {
                let sees = match i {
                    _ if i >= first => Ahead::No,
                    _ if i + 1 == first => Ahead::Last,
                    _ => Ahead::Far,
                };
                if self.ahead < sees {
                    continue;
                }
                let above = |(s, a): &(Selector, Ahead)| *a >= sees && matches(s, doc, k, state);
                if self.place_above.iter().any(above) {
                    out.deep.insert(k);
                } else {
                    out.own.insert(k);
                }
            }
        }
        let since = state.since(old);
        for &(n, name) in &since {
            if let Some(reach) = self.reach_of_state(doc, n, name, state, &mut ask) {
                out.mark(doc, n, reach)?;
            }
        }
        if !ask.is_empty() {
            let since: Vec<NodeId> = since.iter().map(|(n, _)| *n).collect();
            self.ask_again(&ask, doc, changes, &since, state, &mut out)?;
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
        let moved: HashSet<NodeId> = changes.list.iter().filter_map(child_of).collect();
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
        since: &[NodeId],
        state: &ElementState,
        out: &mut Stale,
    ) -> Result<(), &'static str> {
        if self.has_far {
            return Err("a :has() that sees far");
        }
        // Where an element was is known only to the changes that moved it or
        // what it was in, so each of them counts.
        let mut around = HashSet::new();
        let changed = changes.list.iter().map(|c| match c {
            Change::Attr { node: n, .. } | Change::Defined(n) => doc.parent(*n),
            Change::Text { parent, .. } => doc.parent(*parent),
            Change::Child { parent, .. } => Some(*parent),
            // (`:has()` does not look into shadow trees)
            Change::Shadow(_) => None,
        });
        for from in changed.chain(since.iter().map(|n| doc.parent(*n))) {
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
                // (what is to its left marks what it reaches when it changes)
                if !h.place.iter().all(|s| matches(s, doc, n, state)) {
                    known.remove(&(n, i));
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

/// How many of `kids`, the elements in `parent`, are before all that came or
/// went.
fn first_new(kids: &[NodeId], parent: NodeId, changes: &Changes) -> usize {
    // how often each did, and if it was behind all others each time
    let mut new: HashMap<NodeId, (u32, bool)> = HashMap::new();
    for c in &changes.list {
        match c {
            Change::Child {
                parent: p,
                child,
                last,
            } if *p == parent => {
                let (times, ends) = new.entry(*child).or_insert((0, true));
                *times += 1;
                *ends &= last;
            }
            _ => {}
        }
    }
    let first = kids.iter().position(|k| new.contains_key(k));
    let there: HashSet<&NodeId> = kids.iter().collect();
    // where one was that went (and maybe came back) is known only of the last
    let known =
        |(k, (times, ends)): (&NodeId, &(u32, bool))| *ends || (*times == 1 && there.contains(k));
    match new.iter().all(known) {
        true => first.unwrap_or(kids.len()),
        false => 0,
    }
}

fn child_of(c: &Change) -> Option<NodeId> {
    match c {
        Change::Child { child, .. } => Some(*child),
        _ => None,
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

/// Which of the following siblings an element's style depends on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Ahead {
    #[default]
    No,
    /// Whether there is one: `:last-child`.
    Last,
    /// More of them: `:nth-last-child(2)`.
    Far,
}

/// How far the first compound of `parts` looks ahead, or a sibling before
/// it that it asks for.
fn looks_ahead(parts: &[(Compound, Combinator)]) -> Ahead {
    let args = |l: &[Selector]| l.iter().map(|s| looks_ahead(&s.parts)).max();
    let mut most = Ahead::No;
    for (c, left) in parts {
        for p in &c.pseudos {
            most = most.max(match p {
                PseudoClass::LastChild | PseudoClass::OnlyChild => Ahead::Last,
                PseudoClass::LastOfType
                | PseudoClass::OnlyOfType
                | PseudoClass::NthLastChild(..)
                | PseudoClass::NthLastOfType(..) => Ahead::Far,
                PseudoClass::Not(l) | PseudoClass::Is(l) | PseudoClass::Where(l) => {
                    args(l).unwrap_or_default()
                }
                // the ones it counts may look ahead
                PseudoClass::NthChild(_, _, Some(l)) if args(l) > Some(Ahead::No) => Ahead::Far,
                _ => Ahead::No,
            });
        }
        if !is_sibling(*left) {
            break;
        }
    }
    most
}

/// Something every element that `c` matches has.
fn main_name(c: &Compound) -> Option<u32> {
    let id = c.id.as_ref().map(|i| name_hash('#', i));
    let class = || c.classes.first().map(|c| name_hash('.', c));
    id.or_else(class)
        .or_else(|| c.tag.as_ref().map(|t| name_hash('<', t)))
}
