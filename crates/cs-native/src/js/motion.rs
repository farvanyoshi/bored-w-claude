//! The natives under `animate.js`: `element.animate()` animations, kept by
//! [`crate::css_anim`].

use std::sync::Arc;

use cs_css::cascade::Frames;
use cs_css::effects::{Direction, Easing, FillMode};
use cs_css::parser::parse_inline_style;
use cs_css::selector::PseudoElement;
use kelp::{Call, JsResult, ObjRef, Value, Vm};

use super::natives::{arg_node, arg_num, arg_str, page_mut, s};
use crate::css_anim::{PlayState, Timing};

/// Characters kept of one keyframe's declarations.
const MAX_CSS: usize = 4096;

/// The first `n` items of the array `v`.
fn items(vm: &Vm, v: Value, n: usize) -> Vec<Value> {
    let mut all = vm.array_items(&v);
    all.truncate(n);
    all
}

/// `animations()`: the function that sets up animate.js.
fn n_animations(vm: &mut Vm, _c: &Call) -> JsResult {
    match super::animate_code() {
        Ok(code) => vm.run_code(code),
        Err(e) => vm.type_error(e),
    }
}

/// `easing(css)`: is it an easing function?
fn n_easing(vm: &mut Vm, c: &Call) -> JsResult {
    let css = arg_str(vm, c, 0)?;
    Ok(Value::Bool(Easing::from_css(&css).is_some()))
}

/// `animate(element, pseudo, offsets, styles, easings, delay, duration,
/// iterations, direction, fill, easing) -> id | null`
fn n_animate(vm: &mut Vm, c: &Call) -> JsResult {
    let node = arg_node(vm, c, 0)?;
    let pseudo = if c.arg(1).is_nullish() {
        None
    } else {
        match arg_str(vm, c, 1)?.trim_start_matches(':') {
            "before" => Some(PseudoElement::Before),
            "after" => Some(PseudoElement::After),
            _ => return Ok(Value::Null),
        }
    };
    let offsets = items(vm, c.arg(2), 256);
    let styles = items(vm, c.arg(3), 256);
    let easings = items(vm, c.arg(4), 256);
    let mut frames = Vec::new();
    for ((offset, css), easing) in offsets.into_iter().zip(styles).zip(easings) {
        let offset = vm.to_number(&offset)? as f32;
        let css = vm.to_string(&css)?.to_string();
        let css: String = css.chars().take(MAX_CSS).collect();
        let easing = Easing::from_css(&vm.to_string(&easing)?.to_string());
        frames.push((offset, parse_inline_style(&css), easing));
    }
    let borrowed = frames.iter().map(|(o, d, e)| (*o, d.as_slice(), e.clone()));
    let frames = Arc::new(Frames::new(borrowed.collect()));
    let delay = arg_num(vm, c, 5)?;
    let duration = arg_num(vm, c, 6)?;
    let iterations = arg_num(vm, c, 7)?;
    let direction = match arg_str(vm, c, 8)?.as_str() {
        "reverse" => Direction::Reverse,
        "alternate" => Direction::Alternate,
        "alternate-reverse" => Direction::AlternateReverse,
        _ => Direction::Normal,
    };
    let fill = match arg_str(vm, c, 9)?.as_str() {
        "forwards" => FillMode::Forwards,
        "backwards" => FillMode::Backwards,
        "both" => FillMode::Both,
        _ => FillMode::None,
    };
    let easing = Easing::from_css(&arg_str(vm, c, 10)?)
        .unwrap_or_else(|| Easing::Linear(vec![(0.0, 0.0), (1.0, 1.0)]));
    let timing = Timing {
        delay: if delay.is_finite() { delay } else { 0.0 },
        duration: duration.max(0.0),
        iterations: iterations.max(0.0),
        direction,
        fill,
    };
    let page = page_mut(vm);
    let target = (node, pseudo);
    let id = page.motion.animate(target, frames, timing, easing);
    if id.is_some() {
        page.motion.apply(&mut page.cascade, target);
    }
    Ok(id.map_or(Value::Null, |i| Value::Num(i as f64)))
}

fn state_name(s: PlayState) -> &'static str {
    match s {
        PlayState::Idle => "idle",
        PlayState::Running => "running",
        PlayState::Paused => "paused",
        PlayState::Finished => "finished",
    }
}

/// `animGet(id) -> [playState, currentTime | null, rate] | null`
fn n_get(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_num(vm, c, 0)? as u32;
    let page = page_mut(vm);
    let now = page.motion.now();
    let Some(a) = page.motion.scripted(id) else {
        return Ok(Value::Null);
    };
    let values = vec![
        s(state_name(a.state(now))),
        a.current(now).map_or(Value::Null, Value::Num),
        Value::Num(a.rate),
    ];
    Ok(Value::Obj(vm.new_array(values)))
}

/// `animSet(id, op, value) -> known`
fn n_set(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_num(vm, c, 0)? as u32;
    let op = arg_str(vm, c, 1)?;
    let v = arg_num(vm, c, 2)?;
    let page = page_mut(vm);
    let now = page.motion.now();
    let Some(a) = page.motion.scripted(id) else {
        return Ok(Value::Bool(false));
    };
    let target = a.target;
    match op.as_str() {
        "play" => a.play(now),
        "pause" => a.pause(now),
        "cancel" => a.cancel(),
        "finish" => a.finish(now),
        "time" => a.seek(now, v),
        "rate" => a.set_rate(now, v),
        _ => {}
    }
    if op == "drop" {
        page.motion.remove(id);
    }
    page.motion.apply(&mut page.cascade, target);
    Ok(Value::Bool(true))
}

/// `animList(element, subtree) -> ids`
fn n_list(vm: &mut Vm, c: &Call) -> JsResult {
    let node = arg_node(vm, c, 0)?;
    let subtree = matches!(c.arg(1), Value::Bool(true));
    let page = page_mut(vm);
    let doc = &page.doc;
    let ids = page
        .motion
        .scripted_ids(&mut |n| n == node || (subtree && doc.ancestors(n).any(|a| a == node)));
    let ids = ids.into_iter().map(|i| Value::Num(i as f64)).collect();
    Ok(Value::Obj(vm.new_array(ids)))
}

pub(super) fn install(vm: &mut Vm, o: ObjRef) {
    vm.method(o, "animations", 0, n_animations);
    vm.method(o, "easing", 1, n_easing);
    vm.method(o, "animate", 11, n_animate);
    vm.method(o, "animGet", 1, n_get);
    vm.method(o, "animSet", 3, n_set);
    vm.method(o, "animList", 2, n_list);
}
