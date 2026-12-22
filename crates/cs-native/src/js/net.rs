//! The natives behind `fetch` and `XMLHttpRequest` (`net.js`), and the way
//! results get back to scripts.
//!
//! A script's request becomes a [`FetchSpec`]; the page runs it through
//! [`crate::fetch::FetchPlan`], which holds every rule. Bodies cross the
//! boundary as "binary strings" (one UTF-16 unit per byte); `arrayBuffer()`
//! and friends convert at the edge (`binaryToBuffer`, `bufferToBinary`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use cs_api::LogLevel;
use cs_net::cache::CacheMode;
use cs_net::charset::{self, Encoding};
use cs_net::http::Client;
use cs_net::url::Url;
use kelp::{Call, JsResult, JsStr, Value, Vm};

use super::{host, natives, Js};
use crate::fetch::{Credentials, FetchOutcome, FetchPlan, FetchSpec, Mode, Redirect, Step};

/// How long a synchronous XMLHttpRequest may block the page.
const SYNC_LIMIT: Duration = Duration::from_secs(10);

thread_local! {
    static SYNC: std::cell::Cell<Duration> = const { std::cell::Cell::new(SYNC_LIMIT) };
}

/// A shorter limit for tests.
#[cfg(test)]
pub(crate) fn set_sync_limit(d: Duration) {
    SYNC.with(|s| s.set(d));
}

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
    let cache = match elem_str(vm, desc, 7)?.as_str() {
        "no-store" => CacheMode::NoStore,
        "reload" => CacheMode::Reload,
        "no-cache" => CacheMode::NoCache,
        "force-cache" => CacheMode::ForceCache,
        "only-if-cached" => CacheMode::OnlyIfCached,
        _ => CacheMode::Default,
    };
    Ok(FetchSpec {
        method,
        url,
        headers,
        body,
        mode,
        credentials,
        redirect,
        cache,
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

/// `binaryToBuffer(binary string) -> ArrayBuffer`.
pub(crate) fn n_binary_to_buffer(vm: &mut Vm, c: &Call) -> JsResult {
    let bytes = bytes_of(vm, &c.arg(0))?;
    Ok(Value::Obj(vm.new_array_buffer_from(bytes)?))
}

/// `binaryToBytes(binary string) -> Uint8Array`.
pub(crate) fn n_binary_to_bytes(vm: &mut Vm, c: &Call) -> JsResult {
    let bytes = bytes_of(vm, &c.arg(0))?;
    Ok(Value::Obj(vm.new_uint8_array(bytes)?))
}

/// `bufferToBinary(bufferSource) -> binary string`, or undefined when the
/// argument is not an ArrayBuffer, typed array or DataView.
pub(crate) fn n_buffer_to_binary(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(match vm.buffer_source_bytes(&c.arg(0)) {
        Some(bytes) => binary(&bytes),
        None => Value::Undefined,
    })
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

/// An outcome as script values: `ok, status, statusText, url, redirected,
/// type, [name, value, …], body`, or just `false` with the reason to log.
/// Why a request failed goes to the console only: a script must not
/// learn, say, whether a server it may not read exists.
fn outcome_values(vm: &mut Vm, outcome: FetchOutcome) -> (Vec<Value>, Option<String>) {
    match outcome {
        Ok(r) => {
            let flat: Vec<Value> = r
                .headers
                .iter()
                .flat_map(|(k, v)| [Value::str(k), Value::str(v)])
                .collect();
            let headers = Value::Obj(vm.new_array(flat));
            let values = vec![
                Value::Bool(true),
                Value::Num(r.status as f64),
                Value::str(&r.status_text),
                Value::str(&r.url),
                Value::Bool(r.redirected),
                Value::str(r.kind),
                headers,
                binary(&r.body),
            ];
            (values, None)
        }
        Err(why) => (vec![Value::Bool(false)], Some(why)),
    }
}

/// Run a request to its end on this thread: every HTTP exchange happens
/// on a helper thread so the wait can be cut off at `limit`.
fn run_blocking(spec: FetchSpec, page: &Url, client: Arc<Client>, limit: Duration) -> FetchOutcome {
    let target = spec.url.to_string();
    let until = Instant::now() + limit;
    let (mut plan, mut step) = FetchPlan::start(spec, page);
    loop {
        let req = match step {
            Step::Done(outcome) => return *outcome,
            Step::Send(req) => req,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let c = client.clone();
        let spawned = std::thread::Builder::new()
            .name("sync-xhr".into())
            .spawn(move || {
                let _ = tx.send(c.fetch(*req));
            });
        if spawned.is_err() {
            return Err(format!("{target}: couldn't start the request"));
        }
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(result) => step = plan.on_response(result),
            Err(_) => {
                return Err(format!(
                    "Synchronous request to {target} gave no answer within {:.0} s",
                    limit.as_secs_f64().ceil()
                ))
            }
        }
    }
}

/// `fetchSync(desc) -> [ok, status, …]`: a request that blocks the page
/// (synchronous XMLHttpRequest), under the same rules as any other.
pub(crate) fn n_fetch_sync(vm: &mut Vm, c: &Call) -> JsResult {
    let spec = spec_from(vm, &c.arg(0))?;
    let st = host(vm);
    let page = st.page.as_ref().map(|p| p.url.clone());
    let client = st.env.as_ref().map(|e| e.client.clone());
    let started = Instant::now();
    let outcome = match (page, client) {
        (Some(page), Some(client)) => run_blocking(spec, &page, client, SYNC.with(|s| s.get())),
        _ => Err("no page to make the request for".into()),
    };
    // the script wasn't running while it waited: don't charge its budget
    let waited = started.elapsed();
    if let Some(d) = vm.deadline.as_mut() {
        *d += waited;
    }
    let (values, why) = outcome_values(vm, outcome);
    if let Some(why) = why {
        host(vm).console.borrow_mut().push((LogLevel::Error, why));
    }
    Ok(Value::Obj(vm.new_array(values)))
}

/// `formEntries(form, submitter | null) -> [name, value, …]`: what the
/// form would submit (for `new FormData(form)`).
pub(crate) fn n_form_entries(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(form) = natives::node_of(vm, &c.arg(0)) else {
        return vm.type_error("parameter 1 is not of type 'HTMLFormElement'");
    };
    let submitter = natives::node_of(vm, &c.arg(1));
    let pairs = match host(vm).page.as_ref() {
        Some(p) => crate::page::form_entries(&p.doc, form, submitter),
        None => Vec::new(),
    };
    let flat: Vec<Value> = pairs
        .iter()
        .flat_map(|(k, v)| [Value::str(k), Value::str(v)])
        .collect();
    Ok(Value::Obj(vm.new_array(flat)))
}

impl Js {
    /// Tell the script how its request `id` ended.
    pub fn fetch_done(&mut self, id: u64, outcome: FetchOutcome) {
        let (values, why) = outcome_values(&mut self.vm, outcome);
        if let Some(why) = why {
            self.log(LogLevel::Error, why);
        }
        let mut args = vec![Value::Num(id as f64)];
        args.extend(values);
        let f = Value::Obj(self.hooks.fetch_done);
        self.call_hook(f, &args, "fetch");
    }
}

#[cfg(test)]
mod tests {
    /// Matrix gap G7: a synchronous XMLHttpRequest blocks the page for 10 s
    /// at most (the mechanism itself is tested with a shorter limit, in
    /// `xml_http_request`).
    #[test]
    fn synchronous_requests_wait_ten_seconds_at_most() {
        assert_eq!(super::SYNC_LIMIT, std::time::Duration::from_secs(10));
        assert_eq!(super::SYNC.with(|s| s.get()), super::SYNC_LIMIT);
    }
}
