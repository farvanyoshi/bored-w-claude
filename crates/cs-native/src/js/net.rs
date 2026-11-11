//! The natives behind `fetch` and `XMLHttpRequest` (`net.js`), and the way
//! results get back to scripts.
//!
//! A script's request becomes a [`FetchSpec`]; the page runs it through
//! [`crate::fetch::FetchPlan`], which holds every rule. Bodies cross the
//! boundary as "binary strings" (one UTF-16 unit per byte): kelp has no
//! typed arrays.

use cs_api::LogLevel;
use cs_net::charset::{self, Encoding};
use cs_net::url::Url;
use kelp::{Call, JsResult, JsStr, Value, Vm};

use super::{host, Js};
use crate::fetch::{Credentials, FetchOutcome, FetchSpec, Mode, Redirect};

/// Bytes as a binary string.
fn binary(bytes: &[u8]) -> Value {
    Value::Str(JsStr::from_units(bytes.iter().map(|&b| b as u16).collect()))
}

/// A binary string's bytes (units above 255 are cut to their low byte;
/// `net.js` never makes any).
fn bytes_of(vm: &mut Vm, v: &Value) -> Result<Vec<u8>, Value> {
    let s = vm.to_string(v)?;
    Ok(s.units().iter().map(|&u| u as u8).collect())
}

fn elem(vm: &mut Vm, v: &Value, i: usize) -> JsResult {
    vm.get_elem(v, &Value::Num(i as f64))
}

fn elem_str(vm: &mut Vm, v: &Value, i: usize) -> Result<String, Value> {
    let x = elem(vm, v, i)?;
    Ok(vm.to_string(&x)?.to_rust())
}

/// `[method, url, [name, value, …], body | null, mode, credentials, redirect]`
fn spec_from(vm: &mut Vm, desc: &Value) -> Result<FetchSpec, Value> {
    let method = elem_str(vm, desc, 0)?;
    let url = elem_str(vm, desc, 1)?;
    let Ok(url) = Url::parse(&url) else {
        return vm.type_error(format!("Failed to parse URL from {url}"));
    };
    let flat = elem(vm, desc, 2)?;
    let len = vm.get_str(&flat, "length")?;
    let len = vm.to_number(&len)? as usize;
    let mut headers = Vec::with_capacity(len / 2);
    for i in (0..len.saturating_sub(1)).step_by(2) {
        headers.push((elem_str(vm, &flat, i)?, elem_str(vm, &flat, i + 1)?));
    }
    let body = elem(vm, desc, 3)?;
    let body = if body.is_nullish() {
        Vec::new()
    } else {
        bytes_of(vm, &body)?
    };
    let mode = match elem_str(vm, desc, 4)?.as_str() {
        "same-origin" => Mode::SameOrigin,
        "no-cors" => Mode::NoCors,
        _ => Mode::Cors,
    };
    let credentials = match elem_str(vm, desc, 5)?.as_str() {
        "omit" => Credentials::Omit,
        "include" => Credentials::Include,
        _ => Credentials::SameOrigin,
    };
    let redirect = match elem_str(vm, desc, 6)?.as_str() {
        "error" => Redirect::Error,
        "manual" => Redirect::Manual,
        _ => Redirect::Follow,
    };
    Ok(FetchSpec {
        method,
        url,
        headers,
        body,
        mode,
        credentials,
        redirect,
    })
}

/// `fetchStart(desc) -> id`: the outcome comes back through the
/// `fetchDone` hook, in a later task.
pub(crate) fn n_fetch_start(vm: &mut Vm, c: &Call) -> JsResult {
    let spec = spec_from(vm, &c.arg(0))?;
    let st = host(vm);
    st.next_fetch += 1;
    let id = st.next_fetch;
    let fetcher = st.env.as_ref().map(|e| e.fetcher.clone());
    if let (Some(page), Some(fetcher)) = (st.page.as_mut(), fetcher) {
        page.start_js_fetch(&fetcher, id, spec);
    }
    Ok(Value::Num(id as f64))
}

/// `fetchCancel(id)`: the script no longer wants the answer.
pub(crate) fn n_fetch_cancel(vm: &mut Vm, c: &Call) -> JsResult {
    let id = vm.to_number(&c.arg(0))? as u64;
    if let Some(page) = host(vm).page.as_mut() {
        page.cancel_js_fetch(id);
    }
    Ok(Value::Undefined)
}

/// `utf8Encode(string) -> binary string` (lone surrogates become U+FFFD).
pub(crate) fn n_utf8_encode(vm: &mut Vm, c: &Call) -> JsResult {
    let s = vm.to_string(&c.arg(0))?.to_rust();
    Ok(binary(s.as_bytes()))
}

/// `utf8Decode(binary string) -> string` (lossy; a BOM is dropped).
pub(crate) fn n_utf8_decode(vm: &mut Vm, c: &Call) -> JsResult {
    let bytes = bytes_of(vm, &c.arg(0))?;
    Ok(Value::str(&charset::decode(&bytes, Encoding::Utf8)))
}

/// `decodeText(binary string, contentType) -> string`: decoded with the
/// charset the Content-Type names (UTF-8 otherwise).
pub(crate) fn n_decode_text(vm: &mut Vm, c: &Call) -> JsResult {
    let bytes = bytes_of(vm, &c.arg(0))?;
    let ct = vm.to_string(&c.arg(1))?.to_rust();
    let enc = charset::content_type_charset(&ct)
        .and_then(Encoding::for_label)
        .unwrap_or(Encoding::Utf8);
    Ok(Value::str(&charset::decode(&bytes, enc)))
}

impl Js {
    /// Tell the script how its request `id` ended. Why a request failed
    /// goes to the console only: a script must not learn, say, whether a
    /// server it may not read exists.
    pub fn fetch_done(&mut self, id: u64, outcome: FetchOutcome) {
        let id = Value::Num(id as f64);
        let args = match outcome {
            Ok(r) => {
                let flat: Vec<Value> = r
                    .headers
                    .iter()
                    .flat_map(|(k, v)| [Value::str(k), Value::str(v)])
                    .collect();
                let headers = Value::Obj(self.vm.new_array(flat));
                vec![
                    id,
                    Value::Bool(true),
                    Value::Num(r.status as f64),
                    Value::str(&r.status_text),
                    Value::str(&r.url),
                    Value::Bool(r.redirected),
                    Value::str(r.kind),
                    headers,
                    binary(&r.body),
                ]
            }
            Err(why) => {
                self.log(LogLevel::Error, why);
                vec![id, Value::Bool(false)]
            }
        };
        let f = Value::Obj(self.hooks.fetch_done);
        self.call_hook(f, &args, "fetch");
    }
}
