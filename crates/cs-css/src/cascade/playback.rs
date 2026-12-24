//! Animations and transitions playing: the engine keeps time and says how
//! far each one has come, the cascade computes what the element looks like
//! then. Until [`Cascade::set_playing`], animations are shown at rest.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use cs_dom::{Document, NodeId};

use super::{rank, Cascade, Compiled, Hit};
use crate::effects::{self, Easing};
use crate::interpolate::{interpolate, props_of, Prop};
use crate::parser::{to_css, Declaration, Keyframes};
use crate::selector::PseudoElement;
use crate::style::ComputedStyle;
use crate::values::UnitCtx;

/// Keyframes kept of one animation.
const MAX_FRAMES: usize = 256;

/// An element or one of its pseudo-elements.
pub type Target = (NodeId, Option<PseudoElement>);

/// One keyframe.
pub struct Keyframe {
    pub offset: f32,
    decls: Vec<Declaration>,
    /// The easing from here to the next keyframe, when not the animation's.
    easing: Option<Easing>,
    /// The smooth properties it sets.
    props: Vec<Prop>,
}

/// The keyframes of one animation, ordered by offset.
pub struct Frames {
    frames: Vec<Keyframe>,
    /// Every smooth property one of them sets.
    props: Vec<Prop>,
}

/// A declaration of a keyframe that is no property of the element.
fn is_timing(name: &str) -> bool {
    let name = effects::unprefixed(name);
    effects::handles_motion(name) || name == "composite"
}

impl Frames {
    /// From (offset, declarations, easing) in any order; keyframes with the
    /// same offset merge, the later declarations winning.
    pub fn new<'a>(
        frames: impl IntoIterator<Item = (f32, &'a [Declaration], Option<Easing>)>,
    ) -> Frames {
        let mut all: Vec<_> = frames
            .into_iter()
            .filter(|f| (0.0..=1.0).contains(&f.0))
            .take(MAX_FRAMES)
            .collect();
        all.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut out: Vec<Keyframe> = Vec::with_capacity(all.len());
        for (offset, decls, easing) in all {
            let mut easing = easing;
            for d in decls {
                if effects::unprefixed(&d.name) == "animation-timing-function" {
                    easing = Easing::from_css(to_css(&d.value).trim()).or(easing);
                }
            }
            let decls = decls.iter().filter(|d| !is_timing(&d.name)).cloned();
            match out.last_mut() {
                Some(last) if last.offset == offset => {
                    last.decls.extend(decls);
                    last.easing = easing.or(last.easing.take());
                }
                _ => out.push(Keyframe {
                    offset,
                    decls: decls.collect(),
                    easing,
                    props: Vec::new(),
                }),
            }
        }
        let mut props = Vec::new();
        for f in &mut out {
            for d in &f.decls {
                for &p in props_of(&d.name) {
                    if !f.props.contains(&p) {
                        f.props.push(p);
                    }
                    if !props.contains(&p) {
                        props.push(p);
                    }
                }
            }
        }
        Frames { frames: out, props }
    }

    fn from_rule(k: &Keyframes) -> Frames {
        Frames::new(k.frames.iter().map(|(o, d)| (*o, d.as_slice(), None)))
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Does a keyframe set `p`?
    pub fn animates(&self, p: Prop) -> bool {
        self.props.contains(&p)
    }

    /// The smooth properties the keyframes set.
    pub fn props(&self) -> &[Prop] {
        &self.props
    }
}

/// An animation at one moment.
#[derive(Clone)]
pub struct Sample {
    pub frames: Arc<Frames>,
    /// Where in the keyframes (0..1; easing can overshoot).
    pub progress: f32,
    /// The easing between keyframes that name none.
    pub easing: Easing,
}

/// A transition of one property at one moment.
#[derive(Clone)]
pub struct Transit {
    pub prop: Prop,
    /// The style it started from.
    pub from: Arc<ComputedStyle>,
    /// How far towards the element's own style, after easing.
    pub progress: f32,
}

/// What animations and transitions do to an element now.
#[derive(Clone, Default)]
pub struct Effects {
    /// Lowest first.
    pub samples: Vec<Sample>,
    pub transitions: Vec<Transit>,
}

impl Effects {
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty() && self.transitions.is_empty()
    }

    fn same(&self, o: &Effects) -> bool {
        self.samples.len() == o.samples.len()
            && self.transitions.len() == o.transitions.len()
            && self.samples.iter().zip(&o.samples).all(|(a, b)| {
                Arc::ptr_eq(&a.frames, &b.frames)
                    && a.progress == b.progress
                    && a.easing == b.easing
            })
            && self.transitions.iter().zip(&o.transitions).all(|(a, b)| {
                a.prop == b.prop && a.progress == b.progress && Arc::ptr_eq(&a.from, &b.from)
            })
    }
}

/// The cascade's side of playback.
#[derive(Default)]
pub(super) struct Playback {
    pub(super) on: bool,
    pub(super) effects: HashMap<Target, Effects>,
    /// Without its transitions, the style of each element that has some.
    pub(super) targets: HashMap<Target, Arc<ComputedStyle>>,
    /// Elements whose effects changed since the last pass.
    pub(super) touched: HashSet<NodeId>,
    /// Keyframes made from the rules when first asked for, by the rule's
    /// address (which the `Arc` keeps its own).
    pub(super) frames: HashMap<usize, (Arc<Keyframes>, Arc<Frames>)>,
}

impl Playback {
    pub(super) fn has(&self, n: NodeId) -> bool {
        !self.effects.is_empty()
            && [
                None,
                Some(PseudoElement::Before),
                Some(PseudoElement::After),
            ]
            .iter()
            .any(|p| self.effects.contains_key(&(n, *p)))
    }
}

impl Cascade {
    /// Animations play as [`Cascade::set_effects`] says, instead of being
    /// shown at rest.
    pub fn set_playing(&mut self, on: bool) {
        if self.play.on != on {
            self.play.on = on;
            self.shared.clear();
        }
    }

    /// Set what plays on `target` (nothing: empty `effects`).
    pub fn set_effects(&mut self, target: Target, effects: Effects) {
        let old = self.play.effects.get(&target);
        let same = match old {
            Some(o) => o.same(&effects),
            None => effects.is_empty(),
        };
        if same {
            return;
        }
        if effects.transitions.is_empty() {
            self.play.targets.remove(&target);
        }
        if effects.is_empty() {
            self.play.effects.remove(&target);
        } else {
            self.play.effects.insert(target, effects);
        }
        self.play.touched.insert(target.0);
    }

    /// Did effects change since styles were computed?
    pub fn effects_changed(&self) -> bool {
        !self.play.touched.is_empty()
    }

    /// The style `target` is transitioning to.
    pub fn transition_target(&self, target: Target) -> Option<&Arc<ComputedStyle>> {
        self.play.targets.get(&target)
    }

    /// The `@keyframes` called `name` for `el`, as of the last computed
    /// styles of `doc`.
    pub fn keyframes(&mut self, doc: &Document, el: NodeId, name: &str) -> Option<Arc<Frames>> {
        let (_, compiled) = self.compiled.as_ref()?;
        let trees = self.shadows.keyframe_trees(doc, el);
        let k = compiled.find_keyframes(trees, name)?;
        let key = Arc::as_ptr(k) as usize;
        if let Some((_, f)) = self.play.frames.get(&key) {
            return Some(f.clone());
        }
        // forget those of sheets that are gone
        if self.play.frames.len() >= 64 {
            self.play.frames.retain(|_, (k, _)| Arc::strong_count(k) > 1);
        }
        let f = Arc::new(Frames::from_rule(k));
        self.play.frames.insert(key, (k.clone(), f.clone()));
        Some(f)
    }
}

impl Compiled {
    /// Apply `fx` to `style`, which the declarations `hits` give. Returns
    /// the style without the transitions, if there are some.
    pub(super) fn play(
        &self,
        style: &mut ComputedStyle,
        parent: &ComputedStyle,
        hits: &[Hit],
        base: &UnitCtx,
        fx: &Effects,
    ) -> Option<ComputedStyle> {
        if !fx.samples.is_empty() {
            // discrete values pile up in the hits; the smooth ones are set
            // on what those give
            let mut hits: Vec<Hit> = hits.to_vec();
            let mut under = style.clone();
            for s in &fx.samples {
                self.sample(&mut under, &mut hits, parent, base, s);
            }
            *style = under;
        }
        if fx.transitions.is_empty() {
            return None;
        }
        let target = style.clone();
        for t in &fx.transitions {
            interpolate(style, &t.from, &target, t.prop, t.progress);
        }
        Some(target)
    }

    fn sample<'a>(
        &self,
        style: &mut ComputedStyle,
        hits: &mut Vec<Hit<'a>>,
        parent: &ComputedStyle,
        base: &UnitCtx,
        s: &'a Sample,
    ) {
        let frames = &s.frames.frames;
        if frames.is_empty() {
            return;
        }
        let p = s.progress;
        fn with<'a>(
            hits: &[Hit<'a>],
            decls: impl Iterator<Item = &'a Declaration>,
        ) -> Vec<Hit<'a>> {
            let at = hits.partition_point(|h| h.rank <= rank::ANIMATION);
            let mut all = hits.to_vec();
            all.splice(
                at..at,
                decls.map(|decl| Hit {
                    rank: rank::ANIMATION,
                    context: 0,
                    layer: 0,
                    specificity: (0, 0, 0),
                    proximity: 0,
                    order: 0,
                    decl,
                }),
            );
            all
        }
        // Discrete values come from the nearer of the two keyframes around
        // `p` that set them.
        let discrete = |d: &&Declaration| props_of(&d.name).is_empty();
        let mut chosen: Vec<&'a Declaration> = Vec::new();
        if frames.iter().any(|f| f.decls.iter().any(|d| discrete(&d))) {
            let mut names: Vec<&str> = Vec::new();
            for f in frames {
                for d in f.decls.iter().filter(discrete) {
                    if !names.contains(&d.name.as_str()) {
                        names.push(&d.name);
                    }
                }
            }
            for name in names {
                let sets = |f: &&Keyframe| f.decls.iter().any(|d| d.name == name);
                let lo = frames.iter().filter(sets).rfind(|f| f.offset <= p);
                let hi = frames.iter().filter(sets).find(|f| f.offset > p);
                let (off0, off1) = (lo.map_or(0.0, |f| f.offset), hi.map_or(1.0, |f| f.offset));
                let near_end = off1 <= off0 || (p - off0) / (off1 - off0) >= 0.5;
                let from = if near_end {
                    hi.or(lo.filter(|_| off1 <= off0))
                } else {
                    lo
                };
                if let Some(f) = from {
                    chosen.extend(f.decls.iter().filter(|d| d.name == name));
                }
            }
        }
        if !chosen.is_empty() {
            *hits = with(hits, chosen.iter().copied());
            let mut next = ComputedStyle::inherit_from(parent);
            self.apply_decls(&mut next, parent, hits, base);
            // what earlier animations set stays unless this one says more
            *style = next;
        }
        let under = style.clone();
        let mut values: Vec<Option<ComputedStyle>> = vec![None; frames.len()];
        for &prop in s.frames.props() {
            // the pair of keyframes around `p` that set `prop`; an end that
            // none sets is the element's own value
            let has = |i: &usize| frames[*i].props.contains(&prop);
            let lo = (0..frames.len())
                .filter(has)
                .rfind(|&i| frames[i].offset <= p && frames[i].offset < 1.0)
                .or_else(|| {
                    (0..frames.len())
                        .filter(has)
                        .find(|&i| frames[i].offset == 0.0)
                });
            let off0 = lo.map_or(0.0, |i| frames[i].offset);
            let hi = (0..frames.len()).filter(has).find(|&i| {
                frames[i].offset > off0 && (frames[i].offset > p || frames[i].offset == 1.0)
            });
            let off1 = hi.map_or(1.0, |i| frames[i].offset);
            for i in [lo, hi].into_iter().flatten() {
                if values[i].is_none() {
                    let mut v = ComputedStyle::inherit_from(parent);
                    let all = with(hits, frames[i].decls.iter());
                    self.apply_decls(&mut v, parent, &all, base);
                    values[i] = Some(v);
                }
            }
            let from = lo.and_then(|i| values[i].as_ref()).unwrap_or(&under);
            let to = hi.and_then(|i| values[i].as_ref()).unwrap_or(&under);
            let local = if off1 > off0 {
                (p - off0) / (off1 - off0)
            } else {
                1.0
            };
            let easing = lo
                .and_then(|i| frames[i].easing.as_ref())
                .unwrap_or(&s.easing);
            // an overshoot of the whole animation carries through the end
            // segments
            let t = if (0.0..=1.0).contains(&local) {
                easing.apply(local)
            } else {
                local
            };
            interpolate(style, from, to, prop, t);
        }
    }
}
