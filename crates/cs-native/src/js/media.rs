//! The natives under `media.js`: a media element's state
//! ([`crate::media`]) read and changed by scripts.

use kelp::{Call, JsResult, ObjRef, Value, Vm};

use super::natives::{arg_node, arg_num, arg_str, dom_err, page_mut, s};
use crate::media::{can_play, Element, Plan};

/// The element's state `name`.
fn n_get(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let name = arg_str(vm, c, 1)?;
    let page = page_mut(vm);
    let of_video = page.doc.is(n, "video");
    let Some(e) = page.media_element(n) else {
        return Ok(Value::Undefined);
    };
    Ok(match name.as_str() {
        "network" => Value::Num(e.network as f64),
        "ready" => Value::Num(e.ready as f64),
        "paused" => Value::Bool(e.paused),
        "ended" => Value::Bool(e.ended),
        "seeking" => Value::Bool(e.seeking),
        "time" => Value::Num(e.time()),
        "duration" => Value::Num(duration(e)),
        "volume" => Value::Num(e.volume),
        "muted" => Value::Bool(e.muted),
        "rate" => Value::Num(e.rate),
        "defaultRate" => Value::Num(e.default_rate),
        "src" => s(&e.current_src),
        "width" | "height" => {
            let (w, h) = e.size.filter(|_| of_video).unwrap_or((0, 0));
            Value::Num(if name == "width" { w } else { h } as f64)
        }
        "epoch" => Value::Num(e.epoch as f64),
        "error" => e
            .error
            .as_ref()
            .map_or(Value::Null, |x| Value::Num(x.0 as f64)),
        "problem" => s(e.error.as_ref().map_or("", |x| &x.1)),
        _ => Value::Undefined,
    })
}

fn duration(e: &Element) -> f64 {
    match e.duration {
        Some(d) => d,
        None if e.ready > 0 => f64::INFINITY,
        None => f64::NAN,
    }
}

/// The parts that have arrived: start, end, start, …
fn n_buffered(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let parts = page_mut(vm).media_element(n).map(|e| e.buffered());
    let flat = parts.unwrap_or_default();
    let flat = flat.into_iter().flat_map(|(a, b)| [a, b].map(Value::Num));
    let flat = flat.collect();
    Ok(Value::Obj(vm.new_array(flat)))
}

/// `mediaSet(element, name, number)`
fn n_set(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let name = arg_str(vm, c, 1)?;
    let v = arg_num(vm, c, 2)?;
    let page = page_mut(vm);
    match name.as_str() {
        "time" => {
            if let Some(e) = page.media_element(n) {
                e.seek(v);
            }
        }
        "volume" => page.media_volume(n, v),
        "muted" => page.media_mute(n, v != 0.0),
        "rate" => page.media_rate(n, v),
        "defaultRate" => {
            if let Some(e) = page.media_element(n) {
                e.default_rate = v;
            }
        }
        _ => {}
    }
    Ok(Value::Undefined)
}

/// Start to play; null, or why not: "name message".
fn n_play(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    Ok(match page_mut(vm).media_play(n, false) {
        Ok(()) => Value::Null,
        Err((name, why)) => s(&format!("{name} {why}")),
    })
}

fn n_pause(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    if let Some(e) = page_mut(vm).media_element(n) {
        e.pause();
    }
    Ok(Value::Undefined)
}

fn n_load(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    page_mut(vm).media_load(n);
    Ok(Value::Undefined)
}

fn n_can(vm: &mut Vm, c: &Call) -> JsResult {
    let ty = arg_str(vm, c, 0)?;
    Ok(s(can_play(&ty)))
}

/// `recordable(element, what)` throws if the page may not read what the
/// canvas or media element shows.
fn n_recordable(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let page = page_mut(vm);
    let tainted = match page.media_element(n) {
        Some(e) => !e.is_clean(),
        None => page.canvases.is_tainted(n),
    };
    if tainted {
        let msg = format!("Failed to execute {}", arg_str(vm, c, 1)?);
        return Err(dom_err(vm, "SecurityError", &msg));
    }
    Ok(Value::Undefined)
}

/// `recordStart(video | null, audio | null, rate, videoBits, audioBits)`:
/// the number of the recording.
fn n_record_start(vm: &mut Vm, c: &Call) -> JsResult {
    let node = |vm: &mut Vm, i| match c.arg(i) {
        Value::Null => Ok(None),
        _ => arg_node(vm, c, i).map(Some),
    };
    let plan = Plan {
        video: node(vm, 0)?,
        audio: node(vm, 1)?,
        rate: arg_num(vm, c, 2)?,
        video_bits: arg_num(vm, c, 3)? as u32,
        audio_bits: arg_num(vm, c, 4)? as u32,
    };
    match page_mut(vm).record(plan) {
        Ok(id) => Ok(Value::Num(id as f64)),
        Err(why) => Err(dom_err(vm, "UnknownError", &why)),
    }
}

fn n_record_pause(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_num(vm, c, 0)? as u32;
    let on = matches!(c.arg(1), Value::Bool(true));
    page_mut(vm).media.recorders.pause(id, on);
    Ok(Value::Undefined)
}

/// `recordPart(id, last)`: ask for what was recorded.
fn n_record_part(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_num(vm, c, 0)? as u32;
    let last = matches!(c.arg(1), Value::Bool(true));
    page_mut(vm).record_part(id, last);
    Ok(Value::Undefined)
}

/// The next part, null while there is none, or why it failed.
fn n_record_take(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_num(vm, c, 0)? as u32;
    match page_mut(vm).media.recorders.take(id) {
        Ok(Some(bytes)) => Ok(Value::Obj(vm.new_uint8_array(bytes)?)),
        Ok(None) => Ok(Value::Null),
        Err(why) => Ok(s(&why)),
    }
}

pub(super) fn install(vm: &mut Vm, o: ObjRef) {
    vm.method(o, "mediaGet", 2, n_get);
    vm.method(o, "mediaSet", 3, n_set);
    vm.method(o, "mediaBuffered", 1, n_buffered);
    vm.method(o, "mediaPlay", 1, n_play);
    vm.method(o, "mediaPause", 1, n_pause);
    vm.method(o, "mediaLoad", 1, n_load);
    vm.method(o, "mediaCan", 1, n_can);
    vm.method(o, "recordable", 2, n_recordable);
    vm.method(o, "recordStart", 5, n_record_start);
    vm.method(o, "recordPause", 2, n_record_pause);
    vm.method(o, "recordPart", 2, n_record_part);
    vm.method(o, "recordTake", 1, n_record_take);
}
