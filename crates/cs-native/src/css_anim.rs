//! CSS animations, transitions and `element.animate()`: when each runs, how
//! far it has come and which events that makes. The cascade computes what
//! the element then looks like ([`cs_css::cascade::Effects`]).
//!
//! * [`Motion::reconcile`] follows each style change: animations start and
//!   stop with `animation-name`, transitions start when a value changes.
//! * [`Motion::sample`] moves them to the clock's time. Only what is in view
//!   gets frames; the rest is brought up to date when it ends or shows.
//!   So a page with nothing moving in view asks for no wake-up.

use std::collections::HashMap;
use std::sync::Arc;

use cs_css::cascade::{Cascade, Effects, Frames, Sample, StyleMap, Target, Transit};
use cs_css::effects::{Animation as CssAnimation, Direction, Easing, FillMode, TransitionProperty};
use cs_css::interpolate::{differs, props_of, smooth, Prop};
use cs_css::selector::PseudoElement;
use cs_css::style::ComputedStyle;
use cs_dom::{Document, NodeId};

use crate::anim::FrameClock;

/// Milliseconds between frames: 30 a second, fewer when they are costly.
const FRAME_MS: u64 = 33;
const SLOWEST_MS: u64 = 250;
/// Elements with animations or transitions followed at once.
const MAX_ELEMENTS: usize = 4096;
/// `element.animate()` animations kept at once.
const MAX_SCRIPTED: usize = 2048;
/// Events waiting to be fired.
const MAX_EVENTS: usize = 1024;
/// A headless dump waits for animations that end within this.
const SETTLE_MS: f64 = 10_000.0;

/// An event for the page's scripts.
#[derive(Debug)]
pub(crate) enum Event {
    /// `animationstart`, `transitionend`, ...; `name` is the animation or
    /// the property.
    Css {
        node: NodeId,
        pseudo: Option<PseudoElement>,
        kind: &'static str,
        name: String,
        /// Seconds.
        elapsed: f64,
    },
    /// An `element.animate()` animation reached its end.
    Finished(u32),
}

/// The times of one animation (milliseconds).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Timing {
    pub delay: f64,
    pub duration: f64,
    pub iterations: f64,
    pub direction: Direction,
    pub fill: FillMode,
}

/// Where an animation is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Before,
    /// In this iteration.
    Active(u64),
    After,
}

impl Timing {
    fn of(a: &CssAnimation) -> Timing {
        Timing {
            delay: a.delay as f64 * 1000.0,
            duration: a.duration as f64 * 1000.0,
            iterations: a.iterations as f64,
            direction: a.direction,
            fill: a.fill,
        }
    }

    /// The length of all iterations.
    pub fn active(&self) -> f64 {
        if self.duration <= 0.0 || self.iterations <= 0.0 {
            0.0
        } else {
            self.duration * self.iterations
        }
    }

    /// The local time it ends at.
    pub fn end(&self) -> f64 {
        (self.delay + self.active()).max(0.0)
    }

    /// The phase at local time `t`, and where in the keyframes that is (none:
    /// it has no effect then).
    pub fn at(&self, t: f64) -> (Phase, Option<f32>) {
        let active = self.active();
        let (phase, overall) = if t < self.delay {
            let fill = matches!(self.fill, FillMode::Backwards | FillMode::Both);
            (Phase::Before, fill.then_some(0.0))
        } else if t >= self.delay + active {
            let fill = matches!(self.fill, FillMode::Forwards | FillMode::Both);
            (Phase::After, fill.then_some(self.iterations))
        } else {
            let overall = (t - self.delay) / self.duration;
            (Phase::Active(overall as u64), Some(overall))
        };
        let progress = overall.map(|overall| {
            let (mut iteration, mut p) = (overall.floor(), overall.fract());
            if overall.is_infinite() {
                (iteration, p) = (0.0, 1.0);
            } else if phase == Phase::After && p == 0.0 && overall > 0.0 {
                // a whole number of iterations ends at the end of the last
                (iteration, p) = (iteration - 1.0, 1.0);
            }
            let odd = iteration % 2.0 == 1.0;
            let back = match self.direction {
                Direction::Normal => false,
                Direction::Reverse => true,
                Direction::Alternate => odd,
                Direction::AlternateReverse => !odd,
            };
            (if back { 1.0 - p } else { p }) as f32
        });
        (phase, progress)
    }
}

/// An animation that `animation-name` started.
struct Running {
    name: Arc<str>,
    timing: Timing,
    easing: Easing,
    frames: Arc<Frames>,
    start: f64,
    /// Paused at this local time.
    held: Option<f64>,
    /// As last reported to scripts.
    phase: Option<Phase>,
}

impl Running {
    fn local(&self, now: f64) -> f64 {
        self.held.unwrap_or(now - self.start)
    }
}

struct Transition {
    prop: Prop,
    /// The property as `transition-property` or the event names it.
    name: &'static str,
    from: Arc<ComputedStyle>,
    start: f64,
    delay: f64,
    duration: f64,
    easing: Easing,
    started: bool,
}

#[derive(Default)]
struct Element {
    css: Vec<Running>,
    transitions: Vec<Transition>,
    /// The style without transitions, as last seen.
    target: Option<Arc<ComputedStyle>>,
    /// Something started, stopped or changed: apply it even out of view.
    fresh: bool,
}

/// An `element.animate()` animation.
pub(crate) struct Scripted {
    pub id: u32,
    pub target: Target,
    pub frames: Arc<Frames>,
    pub timing: Timing,
    /// The easing of a whole iteration.
    pub easing: Easing,
    /// Running since (`hold` is then none).
    start: f64,
    /// Paused or finished at this local time.
    hold: Option<f64>,
    pub rate: f64,
    pub paused: bool,
    /// Cancelled, or never played.
    pub idle: bool,
    /// The `finish` event has been queued.
    finished: bool,
    fresh: bool,
}

/// What `playState` says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlayState {
    Idle,
    Running,
    Paused,
    Finished,
}

impl Scripted {
    pub fn current(&self, now: f64) -> Option<f64> {
        if self.idle {
            return None;
        }
        Some(self.hold.unwrap_or_else(|| {
            let t = (now - self.start) * self.rate;
            if self.rate > 0.0 {
                t.min(self.timing.end())
            } else {
                t.max(0.0)
            }
        }))
    }

    fn at_end(&self, t: f64) -> bool {
        (self.rate > 0.0 && t >= self.timing.end()) || (self.rate < 0.0 && t <= 0.0)
    }

    pub fn state(&self, now: f64) -> PlayState {
        match self.current(now) {
            None => PlayState::Idle,
            _ if self.paused => PlayState::Paused,
            Some(t) if self.at_end(t) => PlayState::Finished,
            _ => PlayState::Running,
        }
    }

    /// Continue from local time `t`.
    fn resume(&mut self, now: f64, t: f64) {
        if self.paused || self.rate == 0.0 {
            self.hold = Some(t);
        } else {
            self.start = now - t / self.rate;
            self.hold = None;
        }
        self.idle = false;
        self.fresh = true;
    }

    pub fn play(&mut self, now: f64) {
        let end = self.timing.end();
        let t = self
            .current(now)
            .unwrap_or(if self.rate < 0.0 { end } else { 0.0 });
        // playing a finished one starts it over
        let t = if self.rate > 0.0 && t >= end {
            0.0
        } else if self.rate < 0.0 && t <= 0.0 {
            end
        } else {
            t
        };
        self.paused = false;
        self.finished = false;
        self.resume(now, if t.is_finite() { t } else { 0.0 });
    }

    pub fn pause(&mut self, now: f64) {
        let t = self.current(now).unwrap_or(0.0);
        self.paused = true;
        self.resume(now, t);
    }

    pub fn seek(&mut self, now: f64, t: f64) {
        if !t.is_finite() {
            return;
        }
        self.finished = false;
        self.resume(now, t);
    }

    pub fn set_rate(&mut self, now: f64, rate: f64) {
        if !rate.is_finite() {
            return;
        }
        let t = self.current(now);
        self.rate = rate;
        if let Some(t) = t {
            self.finished = false;
            self.resume(now, t);
        }
    }

    pub fn finish(&mut self, now: f64) {
        let end = self.timing.end();
        let t = if self.rate < 0.0 { 0.0 } else { end };
        if t.is_finite() && self.rate != 0.0 {
            self.paused = false;
            self.resume(now, t);
        }
    }

    pub fn cancel(&mut self) {
        self.idle = true;
        self.paused = false;
        self.finished = false;
        self.hold = None;
        self.fresh = true;
    }
}

/// The animations and transitions of one page.
pub(crate) struct Motion {
    pub clock: Arc<dyn FrameClock>,
    elements: HashMap<Target, Element>,
    scripted: Vec<Scripted>,
    next_id: u32,
    events: Vec<Event>,
    /// When the last frame was made.
    last_frame: u64,
    /// What the last frames took, in ms.
    pub cost: u64,
    /// Something in view moves: a frame is due after this one.
    moving: bool,
}

/// In node order, each element before its pseudo-elements. (One function:
/// every other sort would be that much more code.)
fn in_order(targets: &mut Vec<Target>) {
    let key = |(n, p): Target| (n.0, p.map_or(0, |p| p as u8 + 1));
    // a Shell sort: the standard ones are kilobytes of code each
    let mut gap = targets.len() / 2;
    while gap > 0 {
        for i in gap..targets.len() {
            let mut j = i;
            while j >= gap && key(targets[j - gap]) > key(targets[j]) {
                targets.swap(j - gap, j);
                j -= gap;
            }
        }
        gap /= 2;
    }
    targets.dedup();
}

pub(crate) fn style_of(map: &StyleMap, t: Target) -> Option<&Arc<ComputedStyle>> {
    match t.1 {
        None => map.get(t.0),
        Some(PseudoElement::Before) => map.before.get(&t.0),
        Some(PseudoElement::After) => map.after.get(&t.0),
        Some(_) => None,
    }
}

/// The name of a property, for `propertyName`.
fn prop_name(p: Prop) -> &'static str {
    const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];
    const CORNERS: [&str; 4] = [
        "border-top-left-radius",
        "border-top-right-radius",
        "border-bottom-right-radius",
        "border-bottom-left-radius",
    ];
    const MARGIN: [&str; 4] = ["margin-top", "margin-right", "margin-bottom", "margin-left"];
    const PADDING: [&str; 4] = [
        "padding-top",
        "padding-right",
        "padding-bottom",
        "padding-left",
    ];
    const WIDTH: [&str; 4] = [
        "border-top-width",
        "border-right-width",
        "border-bottom-width",
        "border-left-width",
    ];
    const COLOR: [&str; 4] = [
        "border-top-color",
        "border-right-color",
        "border-bottom-color",
        "border-left-color",
    ];
    match p {
        Prop::Opacity => "opacity",
        Prop::Visibility => "visibility",
        Prop::Color => "color",
        Prop::BackgroundColor => "background-color",
        Prop::BackgroundPosition => "background-position",
        Prop::BackgroundSize => "background-size",
        Prop::OutlineColor => "outline-color",
        Prop::OutlineWidth => "outline-width",
        Prop::OutlineOffset => "outline-offset",
        Prop::TextDecorationColor => "text-decoration-color",
        Prop::Transform => "transform",
        Prop::TransformOrigin => "transform-origin",
        Prop::Translate => "translate",
        Prop::Rotate => "rotate",
        Prop::Scale => "scale",
        Prop::Width => "width",
        Prop::Height => "height",
        Prop::MinWidth => "min-width",
        Prop::MinHeight => "min-height",
        Prop::MaxWidth => "max-width",
        Prop::MaxHeight => "max-height",
        Prop::Inset(i) => SIDES[i as usize & 3],
        Prop::Margin(i) => MARGIN[i as usize & 3],
        Prop::Padding(i) => PADDING[i as usize & 3],
        Prop::BorderWidth(i) => WIDTH[i as usize & 3],
        Prop::BorderColor(i) => COLOR[i as usize & 3],
        Prop::BorderRadius(i) => CORNERS[i as usize & 3],
        Prop::FontSize => "font-size",
        Prop::FontWeight => "font-weight",
        Prop::LineHeight => "line-height",
        Prop::LetterSpacing => "letter-spacing",
        Prop::WordSpacing => "word-spacing",
        Prop::TextIndent => "text-indent",
        Prop::RowGap => "row-gap",
        Prop::ColumnGap => "column-gap",
        Prop::FlexGrow => "flex-grow",
        Prop::FlexShrink => "flex-shrink",
        Prop::FlexBasis => "flex-basis",
        Prop::GridColumns => "grid-template-columns",
        Prop::GridRows => "grid-template-rows",
        Prop::Order => "order",
        Prop::ZIndex => "z-index",
        Prop::BoxShadow => "box-shadow",
        Prop::TextShadow => "text-shadow",
        Prop::Filter => "filter",
        Prop::BackdropFilter => "backdrop-filter",
        Prop::ObjectPosition => "object-position",
        Prop::Fill => "fill",
        Prop::FillOpacity => "fill-opacity",
        Prop::Stroke => "stroke",
        Prop::StrokeOpacity => "stroke-opacity",
        Prop::StrokeWidth => "stroke-width",
        Prop::StrokeDashoffset => "stroke-dashoffset",
        Prop::StrokeDasharray => "stroke-dasharray",
        Prop::StopColor => "stop-color",
        Prop::StopOpacity => "stop-opacity",
    }
}

impl Motion {
    pub fn new(clock: Arc<dyn FrameClock>) -> Motion {
        Motion {
            clock,
            elements: HashMap::new(),
            scripted: Vec::new(),
            next_id: 1,
            events: Vec::new(),
            last_frame: 0,
            cost: 0,
            moving: false,
        }
    }

    pub fn now(&self) -> f64 {
        self.clock.now_ms() as f64
    }

    pub fn is_idle(&self) -> bool {
        self.elements.is_empty() && self.scripted.is_empty() && self.events.is_empty()
    }

    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    pub fn has_events(&self) -> bool {
        !self.events.is_empty()
    }

    fn event(events: &mut Vec<Event>, t: Target, kind: &'static str, name: &str, elapsed_ms: f64) {
        if events.len() < MAX_EVENTS {
            events.push(Event::Css {
                node: t.0,
                pseudo: t.1,
                kind,
                name: name.to_string(),
                elapsed: (elapsed_ms / 1000.0).max(0.0),
            });
        }
    }

    /// Stop everything `animation` and `transition` run on `t`.
    fn cancel(&mut self, t: Target, now: f64) {
        let Some(e) = self.elements.remove(&t) else {
            return;
        };
        for a in e.css {
            if !matches!(a.phase, None | Some(Phase::After)) {
                let at = a.local(now) - a.timing.delay;
                Self::event(&mut self.events, t, "animationcancel", &a.name, at);
            }
        }
        for tr in e.transitions {
            let at = now - tr.start - tr.delay;
            Self::event(&mut self.events, t, "transitioncancel", tr.name, at);
        }
    }

    /// Are `n`'s ancestors moving the inherited property `p`?
    fn moved_above(&self, doc: &Document, n: Target, p: Prop) -> bool {
        if !p.inherited() {
            return false;
        }
        let above = n.1.map(|_| n.0);
        above.into_iter().chain(doc.flat_ancestors(n.0)).any(|a| {
            self.elements.get(&(a, None)).is_some_and(|e| {
                e.transitions.iter().any(|t| t.prop == p)
                    || e.css.iter().any(|r| r.frames.animates(p))
            })
        })
    }

    /// Every target to reconcile after all styles were computed again.
    pub fn candidates(&self, map: &StyleMap) -> Vec<Target> {
        let has = |s: &Arc<ComputedStyle>| s.motion.is_some();
        let mut all: Vec<Target> = self.elements.keys().copied().collect();
        for (i, s) in map.styles.iter().enumerate() {
            if s.as_ref().is_some_and(has) {
                all.push((NodeId(i as u32), None));
            }
        }
        let pseudos = [
            (&map.before, PseudoElement::Before),
            (&map.after, PseudoElement::After),
        ];
        for (styles, which) in pseudos {
            for (n, s) in styles {
                if has(s) {
                    all.push((*n, Some(which)));
                }
            }
        }
        in_order(&mut all);
        all
    }

    /// The style of `t` is now that of `map` and was `old`: start, change
    /// and stop animations and transitions accordingly. Without
    /// `rendered`, nothing has been shown, so nothing transitions.
    pub fn reconcile(
        &mut self,
        cascade: &mut Cascade,
        doc: &Document,
        map: &StyleMap,
        t: Target,
        old: Option<&Arc<ComputedStyle>>,
        rendered: bool,
    ) {
        let now = self.now();
        let new = style_of(map, t).filter(|s| s.display != cs_css::style::Display::None);
        let Some(new) = new else {
            self.cancel(t, now);
            return;
        };
        if !self.elements.contains_key(&t) {
            if new.motion.is_none() || self.elements.len() >= MAX_ELEMENTS {
                return;
            }
        }
        let mut e = self.elements.remove(&t).unwrap_or_default();
        self.reconcile_animations(cascade, doc, t, &mut e, new, now);

        let target = cascade.transition_target(t).unwrap_or(new).clone();
        let before = e.target.clone().or_else(|| old.cloned());
        match (before, old) {
            (Some(before), Some(current)) if rendered => {
                self.reconcile_transitions(doc, t, &mut e, &before, current, &target, new, now);
            }
            _ => {}
        }
        e.target = Some(target);
        if !e.css.is_empty() || !e.transitions.is_empty() {
            self.elements.insert(t, e);
        } else {
            e.fresh = false;
            let fx = self.effects_of(t, now);
            cascade.set_effects(t, fx);
        }
    }

    fn reconcile_animations(
        &mut self,
        cascade: &mut Cascade,
        doc: &Document,
        t: Target,
        e: &mut Element,
        new: &ComputedStyle,
        now: f64,
    ) {
        let wanted = match &new.motion {
            Some(m) => m.animations(),
            None => Vec::new(),
        };
        let mut old = std::mem::take(&mut e.css);
        for a in wanted {
            let Some(name) = &a.name else { continue };
            let Some(frames) = cascade.keyframes(doc, t.0, name) else {
                continue;
            };
            let timing = Timing::of(&a);
            let kept = old.iter().position(|r| r.name == *name);
            let mut r = match kept {
                Some(i) => {
                    let mut r = old.remove(i);
                    if r.timing != timing
                        || r.easing != a.easing
                        || !Arc::ptr_eq(&r.frames, &frames)
                    {
                        e.fresh = true;
                    }
                    (r.timing, r.easing, r.frames) = (timing, a.easing.clone(), frames);
                    r
                }
                None => {
                    e.fresh = true;
                    Running {
                        name: name.clone(),
                        timing,
                        easing: a.easing.clone(),
                        frames,
                        start: now,
                        held: None,
                        phase: None,
                    }
                }
            };
            match (a.paused, r.held) {
                (true, None) => {
                    r.held = Some(now - r.start);
                    e.fresh = true;
                }
                (false, Some(at)) => {
                    r.start = now - at;
                    r.held = None;
                    e.fresh = true;
                }
                _ => {}
            }
            e.css.push(r);
        }
        for r in old {
            e.fresh = true;
            if !matches!(r.phase, None | Some(Phase::After)) {
                let at = r.local(now) - r.timing.delay;
                Self::event(&mut self.events, t, "animationcancel", &r.name, at);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn reconcile_transitions(
        &mut self,
        doc: &Document,
        t: Target,
        e: &mut Element,
        before: &Arc<ComputedStyle>,
        current: &Arc<ComputedStyle>,
        target: &Arc<ComputedStyle>,
        new: &ComputedStyle,
        now: f64,
    ) {
        let list = match &new.motion {
            Some(m) => m.transitions(),
            None => Vec::new(),
        };
        // the last entry that covers a property has the say
        let entry = |p: Prop| {
            list.iter().rev().find(|x| match &x.property {
                TransitionProperty::All => true,
                TransitionProperty::None => false,
                TransitionProperty::Name(n) => props_of(n).contains(&p),
            })
        };
        let events = &mut self.events;
        e.transitions.retain(|tr| {
            let keep = entry(tr.prop).is_some_and(|x| x.duration + x.delay.max(0.0) > 0.0);
            if !keep {
                let at = now - tr.start - tr.delay;
                Self::event(events, t, "transitioncancel", tr.name, at);
                e.fresh = true;
            }
            keep
        });
        if Arc::ptr_eq(before, target) {
            return;
        }
        let changed: Vec<Prop> = Prop::all()
            .filter(|&p| differs(before, target, p))
            .filter(|&p| !e.css.iter().any(|r| r.frames.animates(p)))
            .collect();
        for p in changed {
            if let Some(i) = e.transitions.iter().position(|tr| tr.prop == p) {
                let tr = e.transitions.remove(i);
                let at = now - tr.start - tr.delay;
                Self::event(&mut self.events, t, "transitioncancel", tr.name, at);
                e.fresh = true;
            }
            let Some(x) = entry(p) else { continue };
            let (duration, delay) = (x.duration as f64 * 1000.0, x.delay as f64 * 1000.0);
            if duration + delay <= 0.0
                || !differs(current, target, p)
                || !(x.allow_discrete || smooth(current, target, p))
                || self.moved_above(doc, t, p)
            {
                continue;
            }
            e.fresh = true;
            Self::event(&mut self.events, t, "transitionrun", prop_name(p), -delay);
            e.transitions.push(Transition {
                prop: p,
                name: prop_name(p),
                from: current.clone(),
                start: now,
                delay,
                duration,
                easing: x.easing.clone(),
                started: false,
            });
        }
    }

    /// What plays on `t` at `now`.
    fn effects_of(&self, t: Target, now: f64) -> Effects {
        let mut fx = Effects::default();
        if let Some(e) = self.elements.get(&t) {
            for r in &e.css {
                if let (_, Some(progress)) = r.timing.at(r.local(now)) {
                    fx.samples.push(Sample {
                        frames: r.frames.clone(),
                        progress,
                        easing: r.easing.clone(),
                    });
                }
            }
            for tr in &e.transitions {
                let local = ((now - tr.start - tr.delay) / tr.duration.max(1.0)).clamp(0.0, 1.0);
                fx.transitions.push(Transit {
                    prop: tr.prop,
                    from: tr.from.clone(),
                    progress: tr.easing.apply(local as f32),
                });
            }
        }
        for s in self.scripted.iter().filter(|s| s.target == t) {
            let Some(at) = s.current(now) else { continue };
            // at the very end with `rate` < 0 the start counts as before
            if let (_, Some(progress)) = s.timing.at(at) {
                fx.samples.push(Sample {
                    frames: s.frames.clone(),
                    progress: s.easing.apply(progress),
                    easing: Easing::Linear(vec![(0.0, 0.0), (1.0, 1.0)]),
                });
            }
        }
        fx
    }

    /// Move everything to the clock's time and tell the cascade what each
    /// element now looks like. `in_view` says whether frames that move
    /// these properties of an element would be seen; without it (right
    /// after styles changed) only what starts or ends is applied.
    pub fn sample(
        &mut self,
        cascade: &mut Cascade,
        map: &StyleMap,
        mut in_view: Option<&mut dyn FnMut(Target, &[Prop]) -> bool>,
    ) {
        let now = self.now();
        let clock = self.clock.now_ms();
        let interval = (self.cost * 4).clamp(FRAME_MS, SLOWEST_MS);
        let due = clock >= self.last_frame + interval;
        let mut moving = false;
        let mut targets: Vec<Target> = self.elements.keys().copied().collect();
        targets.extend(self.scripted.iter().map(|s| s.target));
        in_order(&mut targets);
        for t in targets {
            if style_of(map, t).is_none() {
                // gone or not rendered: its CSS animations end, those of
                // `element.animate()` run on unseen
                self.cancel(t, now);
                cascade.set_effects(t, Effects::default());
            }
            // apply now: something began, ended or changed
            let mut now_due = false;
            let mut running = false;
            let mut props: Vec<Prop> = Vec::new();
            if let Some(e) = self.elements.get_mut(&t) {
                now_due |= std::mem::take(&mut e.fresh);
                for r in &mut e.css {
                    let local = r.local(now);
                    let (phase, _) = r.timing.at(local);
                    let was = r.phase.replace(phase);
                    if was != Some(phase) {
                        now_due = true;
                        Self::css_events(&mut self.events, t, r, was, phase);
                    }
                    if r.held.is_none() && phase != Phase::After {
                        running = true;
                        props.extend_from_slice(r.frames.props());
                    }
                }
                let events = &mut self.events;
                e.transitions.retain_mut(|tr| {
                    let local = now - tr.start - tr.delay;
                    if local >= 0.0 && !tr.started {
                        tr.started = true;
                        now_due = true;
                        Self::event(events, t, "transitionstart", tr.name, -tr.delay);
                    }
                    if local >= tr.duration {
                        now_due = true;
                        Self::event(events, t, "transitionend", tr.name, tr.duration);
                        return false;
                    }
                    running = true;
                    props.push(tr.prop);
                    true
                });
            }
            for s in self.scripted.iter_mut().filter(|s| s.target == t) {
                now_due |= std::mem::take(&mut s.fresh);
                let Some(at) = s.current(now) else { continue };
                if s.paused {
                    continue;
                }
                if s.at_end(at) {
                    s.hold = Some(at);
                    if !std::mem::replace(&mut s.finished, true) {
                        now_due = true;
                        if self.events.len() < MAX_EVENTS {
                            self.events.push(Event::Finished(s.id));
                        }
                    }
                } else if s.rate != 0.0 {
                    running = true;
                    props.extend_from_slice(s.frames.props());
                }
            }
            let seen = running && in_view.as_mut().is_some_and(|f| f(t, &props));
            moving |= seen;
            if now_due || (seen && due) {
                let fx = self.effects_of(t, now);
                cascade.set_effects(t, fx);
            }
        }
        if in_view.is_some() {
            if due && moving {
                self.last_frame = clock;
            }
            self.moving = moving;
        }
    }

    fn css_events(events: &mut Vec<Event>, t: Target, r: &Running, was: Option<Phase>, is: Phase) {
        let (delay, active) = (r.timing.delay, r.timing.active());
        let start = (-delay).clamp(0.0, active.min(f64::MAX));
        let mut event = |kind, at| Self::event(events, t, kind, &r.name, at);
        match (was, is) {
            (None | Some(Phase::Before), Phase::Active(_)) => event("animationstart", start),
            (None | Some(Phase::Before), Phase::After) => {
                event("animationstart", start);
                event("animationend", active);
            }
            (Some(Phase::Active(a)), Phase::Active(b)) if a != b => {
                event("animationiteration", b as f64 * r.timing.duration)
            }
            (Some(Phase::Active(_)), Phase::After) => event("animationend", active),
            _ => {}
        }
    }

    /// When (on the frame clock) the next frame or event is due.
    pub fn next_due(&self) -> Option<u64> {
        let now = self.now();
        let clock = self.clock.now_ms();
        if !self.events.is_empty() {
            return Some(clock);
        }
        let interval = (self.cost * 4).clamp(FRAME_MS, SLOWEST_MS);
        let mut due: Option<f64> = self.moving.then_some((self.last_frame + interval) as f64);
        // a time that has passed and was not dealt with is due at once
        let mut at = |t: f64| {
            if t.is_finite() {
                let t = t.max(now);
                due = Some(due.map_or(t, |d| d.min(t)));
            }
        };
        for e in self.elements.values() {
            if e.fresh {
                at(now);
            }
            for r in e.css.iter().filter(|r| r.held.is_none()) {
                match r.phase {
                    None => at(now),
                    Some(Phase::Before) => at(r.start + r.timing.delay),
                    Some(Phase::Active(_)) => at(r.start + r.timing.delay + r.timing.active()),
                    Some(Phase::After) => {}
                }
            }
            for tr in &e.transitions {
                let end = if tr.started { tr.duration } else { 0.0 };
                at(tr.start + tr.delay + end);
            }
        }
        for s in &self.scripted {
            if s.fresh {
                at(now);
            }
            if !s.idle && !s.finished && s.hold.is_none() && s.rate > 0.0 {
                at(s.start + s.timing.end() / s.rate);
            } else if !s.idle && !s.finished && s.hold.is_none() && s.rate < 0.0 {
                at(s.start);
            }
        }
        due.map(|d| d.max(0.0).ceil() as u64)
    }

    /// Does something end soon? A headless dump waits for it.
    pub fn ending(&self) -> bool {
        let now = self.now();
        let soon = |left: f64| left > 0.0 && left < SETTLE_MS;
        self.elements.values().any(|e| {
            e.css
                .iter()
                .any(|r| r.held.is_none() && soon(r.timing.end() - r.local(now)))
                || e.transitions
                    .iter()
                    .any(|t| soon(t.start + t.delay + t.duration - now))
        }) || self.scripted.iter().any(|s| {
            s.state(now) == PlayState::Running
                && s.rate > 0.0
                && soon((s.timing.end() - s.current(now).unwrap_or(0.0)) / s.rate)
        })
    }

    /// Add an `element.animate()` animation, playing. None: too many.
    pub fn animate(
        &mut self,
        target: Target,
        frames: Arc<Frames>,
        timing: Timing,
        easing: Easing,
    ) -> Option<u32> {
        if self.scripted.len() >= MAX_SCRIPTED {
            // the oldest one that no longer shows makes room; scripts that
            // still hold it can add it again
            let now = self.now();
            let gone = self.scripted.iter().position(|s| match s.current(now) {
                None => true,
                Some(t) => s.at_end(t) && s.timing.at(t).1.is_none(),
            })?;
            self.scripted.remove(gone);
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let now = self.now();
        self.scripted.push(Scripted {
            id,
            target,
            frames,
            timing,
            easing,
            start: now,
            hold: None,
            rate: 1.0,
            paused: false,
            idle: false,
            finished: false,
            fresh: true,
        });
        Some(id)
    }

    pub fn remove(&mut self, id: u32) {
        self.scripted.retain(|s| s.id != id);
    }

    pub fn scripted(&mut self, id: u32) -> Option<&mut Scripted> {
        self.scripted.iter_mut().find(|s| s.id == id)
    }

    /// The `element.animate()` animations that run on or still show at the
    /// elements `of` accepts.
    pub fn scripted_ids(&self, of: &mut dyn FnMut(NodeId) -> bool) -> Vec<u32> {
        let now = self.now();
        self.scripted
            .iter()
            .filter(|s| match s.current(now) {
                None => false,
                Some(t) => !s.at_end(t) || s.timing.at(t).1.is_some(),
            })
            .filter(|s| of(s.target.0))
            .map(|s| s.id)
            .collect()
    }

    /// Bring one scripted animation's element up to date at once, so that
    /// styles read next show it.
    pub fn apply(&mut self, cascade: &mut Cascade, t: Target) {
        let now = self.now();
        let fx = self.effects_of(t, now);
        cascade.set_effects(t, fx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timing(delay: f64, duration: f64, iterations: f64) -> Timing {
        Timing {
            delay,
            duration,
            iterations,
            direction: Direction::Normal,
            fill: FillMode::None,
        }
    }

    #[test]
    fn phases_and_progress() {
        let mut t = timing(100.0, 200.0, 2.0);
        assert_eq!(t.at(0.0), (Phase::Before, None));
        assert_eq!(t.at(150.0), (Phase::Active(0), Some(0.25)));
        assert_eq!(t.at(350.0), (Phase::Active(1), Some(0.25)));
        assert_eq!(t.at(500.0), (Phase::After, None));
        t.fill = FillMode::Both;
        assert_eq!(t.at(0.0), (Phase::Before, Some(0.0)));
        assert_eq!(t.at(500.0), (Phase::After, Some(1.0)));
        t.direction = Direction::Alternate;
        assert_eq!(t.at(350.0), (Phase::Active(1), Some(0.75)));
        assert_eq!(t.at(500.0), (Phase::After, Some(0.0)));
        t.iterations = 1.5;
        assert_eq!(t.at(500.0), (Phase::After, Some(0.5)));
    }

    #[test]
    fn no_duration_ends_at_once() {
        let mut t = timing(0.0, 0.0, f64::INFINITY);
        t.fill = FillMode::Forwards;
        assert_eq!(t.active(), 0.0);
        assert_eq!(t.at(0.0).0, Phase::After);
        let endless = timing(0.0, 1000.0, f64::INFINITY);
        assert_eq!(endless.end(), f64::INFINITY);
        assert_eq!(endless.at(2500.0), (Phase::Active(2), Some(0.5)));
    }
}
