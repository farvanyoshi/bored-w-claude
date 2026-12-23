//! The natives under `media.js`: a media element's state
//! ([`crate::media`]) read and changed by scripts.

use kelp::{Call, JsResult, ObjRef, Value, Vm};

use cs_player::{Feed, Refused};
use std::sync::Arc;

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
        "feed" => e.feed.map_or(Value::Null, |id| Value::Num(id as f64)),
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

/// `sourceNew()`: the number of a new `MediaSource`.
fn n_source_new(vm: &mut Vm, _: &Call) -> JsResult {
    match page_mut(vm).media.sources.add() {
        Some(id) => Ok(Value::Num(id as f64)),
        None => Err(dom_err(
            vm,
            "QuotaExceededError",
            "Too many MediaSources play.",
        )),
    }
}

/// A `blob:` address for the source.
fn n_source_url(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_num(vm, c, 0)? as u32;
    let url = super::net::new_blob_url(vm)?;
    page_mut(vm).media.sources.name(id, url.clone());
    Ok(s(&url))
}

/// The feed of the source in the first argument, and the source buffer in
/// the second.
fn feed(vm: &mut Vm, c: &Call) -> Result<Option<(Arc<Feed>, u32)>, Value> {
    let id = arg_num(vm, c, 0)? as u32;
    let buffer = match c.arg(1) {
        Value::Num(n) => n as u32,
        _ => 0,
    };
    let feed = page_mut(vm).media.sources.feed(id);
    Ok(feed.map(|f| (f, buffer)))
}

/// A new source buffer, or null.
fn n_source_add(vm: &mut Vm, c: &Call) -> JsResult {
    let id = feed(vm, c)?.and_then(|(f, _)| f.add());
    Ok(id.map_or(Value::Null, |id| Value::Num(id as f64)))
}

/// `sourceDo(source, buffer, what, number, number)`
fn n_source_do(vm: &mut Vm, c: &Call) -> JsResult {
    let Some((f, b)) = feed(vm, c)? else {
        return Ok(Value::Undefined);
    };
    let what = arg_str(vm, c, 2)?;
    let mut number = |i| match c.arg(i) {
        Value::Undefined => Ok(0.0),
        _ => arg_num(vm, c, i),
    };
    let (x, y) = (number(3)?, number(4)?);
    match what.as_str() {
        "drop" => f.drop_buffer(b),
        "abort" => f.abort(b),
        "offset" => f.set_offset(b, x),
        "window" => f.set_window(b, x, y),
        "sequence" => f.set_sequence(b, x != 0.0),
        "remove" => f.remove(b, x, y),
        "duration" => f.set_duration(Some(x).filter(|x| x.is_finite())),
        "ended" => {
            f.set_ended(x != 0.0);
            if x == 0.0 {
                let id = arg_num(vm, c, 0)? as u32;
                page_mut(vm).media_reopened(id);
            }
        }
        _ => {}
    }
    Ok(Value::Undefined)
}

/// `sourceGet(source, buffer, what)`
fn n_source_get(vm: &mut Vm, c: &Call) -> JsResult {
    let what = arg_str(vm, c, 2)?;
    let Some((f, b)) = feed(vm, c)? else {
        return Ok(Value::Undefined);
    };
    Ok(match what.as_str() {
        "duration" => Value::Num(f.length()),
        "end" => Value::Num(f.end()),
        "offset" => Value::Num(f.offset(b)),
        "buffered" => {
            let flat = f.buffered(b).into_iter();
            let flat = flat.flat_map(|(a, b)| [a, b].map(Value::Num)).collect();
            Value::Obj(vm.new_array(flat))
        }
        _ => Value::Undefined,
    })
}

/// `sourceRoom(source, bytes)`: whether they fit.
fn n_source_room(vm: &mut Vm, c: &Call) -> JsResult {
    let bytes = arg_num(vm, c, 1)? as usize;
    let fits = feed(vm, c)?.is_none_or(|(f, _)| f.room(bytes).is_ok());
    Ok(Value::Bool(fits))
}

/// `sourceAppend(source, buffer, bytes)`: null, or why not.
fn n_source_append(vm: &mut Vm, c: &Call) -> JsResult {
    let bytes = vm.buffer_source_bytes(&c.arg(2)).unwrap_or_default();
    let Some((f, b)) = feed(vm, c)? else {
        return Ok(Value::Null);
    };
    Ok(match f.append(b, &bytes) {
        Ok(()) => Value::Null,
        Err(Refused::Full) => s("there is no room"),
        Err(Refused::Bad(why)) => s(&why),
    })
}

/// `sourceFail(source, of the network, why)`
fn n_source_fail(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_num(vm, c, 0)? as u32;
    let network = matches!(c.arg(1), Value::Bool(true));
    let why = arg_str(vm, c, 2)?;
    page_mut(vm).media_source_failed(id, network, &why);
    Ok(Value::Undefined)
}

pub(super) fn install(vm: &mut Vm, o: ObjRef) {
    vm.method(o, "mediaGet", 2, n_get);
    vm.method(o, "mediaSet", 3, n_set);
    vm.method(o, "mediaBuffered", 1, n_buffered);
    vm.method(o, "mediaPlay", 1, n_play);
    vm.method(o, "mediaPause", 1, n_pause);
    vm.method(o, "mediaLoad", 1, n_load);
    vm.method(o, "mediaCan", 1, n_can);
    vm.method(o, "sourceNew", 0, n_source_new);
    vm.method(o, "sourceUrl", 1, n_source_url);
    vm.method(o, "sourceAdd", 1, n_source_add);
    vm.method(o, "sourceDo", 5, n_source_do);
    vm.method(o, "sourceGet", 3, n_source_get);
    vm.method(o, "sourceRoom", 2, n_source_room);
    vm.method(o, "sourceAppend", 3, n_source_append);
    vm.method(o, "sourceFail", 3, n_source_fail);
    vm.method(o, "recordable", 2, n_recordable);
    vm.method(o, "recordStart", 5, n_record_start);
    vm.method(o, "recordPause", 2, n_record_pause);
    vm.method(o, "recordPart", 2, n_record_part);
    vm.method(o, "recordTake", 1, n_record_take);
}
