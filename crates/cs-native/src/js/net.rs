//! The natives behind `fetch` and `XMLHttpRequest` (`net.js`), and the way
//! results get back to scripts.
//!
//! A script's request becomes a [`FetchSpec`]; the page runs it through
//! [`crate::fetch::FetchPlan`], which holds every rule. Bodies cross the
//! boundary as "binary strings" (one UTF-16 unit per byte); `arrayBuffer()`
//! and friends convert at the edge (`binaryToBuffer`, `bufferToBinary`).

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cs_api::LogLevel;
use cs_net::cache::CacheMode;
use cs_net::charset::{self, Encoding};
use cs_net::http::{Client, ErrorKind, NetError, Request, Response};
use cs_net::url::Url;
use kelp::{Call, JsResult, JsStr, Value, Vm};

use super::requests::Event;
use super::{host, natives, HostState, Js};
use crate::csp::Use;
use crate::fetch::{Credentials, FetchOutcome, FetchPlan, FetchSpec, Mode, Redirect, Step};
use crate::origin::Origin;
use cs_dom::Entry;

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
pub(super) fn binary(bytes: &[u8]) -> Value {
    Value::Str(JsStr::from_units(bytes.iter().map(|&b| b as u16).collect()))
}

/// A binary string's bytes (units above 255 are cut to their low byte;
/// `net.js` never makes any).
pub(super) fn bytes_of(vm: &mut Vm, v: &Value) -> Result<Vec<u8>, Value> {
    let s = vm.to_string(v)?;
    Ok(s.units().iter().map(|&u| u as u8).collect())
}

pub(super) fn elem(vm: &mut Vm, v: &Value, i: usize) -> JsResult {
    vm.get_elem(v, &Value::Num(i as f64))
}

fn elem_str(vm: &mut Vm, v: &Value, i: usize) -> Result<String, Value> {
    let x = elem(vm, v, i)?;
    Ok(vm.to_string(&x)?.to_rust())
}

/// `[method, url, [name, value, …], body | null, mode, credentials, redirect,
/// cache, keepalive, own headers, a file for media]`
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
    let page = host(vm).page.as_ref();
    let csp = page.map(|p| p.csp.clone()).unwrap_or_default();
    let own_headers = matches!(elem(vm, desc, 9)?, Value::Bool(true));
    // a file for `<video>`
    let media = matches!(elem(vm, desc, 10)?, Value::Bool(true));
    Ok(FetchSpec {
        what: if media { Use::Media } else { Use::Connect },
        csp,
        method,
        url,
        headers,
        body,
        mode,
        credentials,
        redirect,
        cache,
        own_headers,
    })
}

/// `fetchStart(desc, whole) -> id`: the outcome comes back through the
/// `fetchDone` hook, in a later task: with `whole` when all of the response
/// is there, else with its head.
pub(crate) fn n_fetch_start(vm: &mut Vm, c: &Call) -> JsResult {
    let spec = spec_from(vm, &c.arg(0))?;
    let keepalive = matches!(elem(vm, &c.arg(0), 8)?, Value::Bool(true));
    let whole = matches!(c.arg(1), Value::Bool(true));
    let st = host(vm);
    let page = match st.page.as_ref() {
        Some(p) => p.origin.clone(),
        None => return vm.type_error("no page to make the request for"),
    };
    let id = st.requests.start(spec, &page, whole, keepalive);
    Ok(Value::Num(id as f64))
}

/// `fetchCancel(id)`: the script no longer wants the answer.
pub(crate) fn n_fetch_cancel(vm: &mut Vm, c: &Call) -> JsResult {
    let id = vm.to_number(&c.arg(0))? as u64;
    host(vm).requests.cancel(id);
    Ok(Value::Undefined)
}

/// `fetchPull(id)`: the next piece of the body, please (`fetchBody` hook).
pub(crate) fn n_fetch_pull(vm: &mut Vm, c: &Call) -> JsResult {
    let id = vm.to_number(&c.arg(0))? as u64;
    host(vm).requests.pull(id);
    Ok(Value::Undefined)
}

/// `fetchCollect(id)`: all of the body at once, when it is there.
pub(crate) fn n_fetch_collect(vm: &mut Vm, c: &Call) -> JsResult {
    let id = vm.to_number(&c.arg(0))? as u64;
    host(vm).requests.collect(id);
    Ok(Value::Undefined)
}

/// `blobUrl(binary string, type) -> url`: a new `blob:` URL of this page.
pub(crate) fn n_blob_url(vm: &mut Vm, c: &Call) -> JsResult {
    let bytes = bytes_of(vm, &c.arg(0))?;
    let mime = vm.to_string(&c.arg(1))?.to_rust();
    let url = new_blob_url(vm)?;
    let st = host(vm);
    st.client.blobs.insert(url.clone(), bytes, mime);
    st.blob_urls.insert(url.clone());
    Ok(Value::str(&url))
}

/// An address for something of this page.
pub(super) fn new_blob_url(vm: &mut Vm) -> Result<String, Value> {
    let mut id = String::new();
    for (i, b) in random(vm, 16)?.into_iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            id.push('-');
        }
        let b = match i {
            6 => b & 0x0F | 0x40,
            8 => b & 0x3F | 0x80,
            _ => b,
        };
        id.push_str(&format!("{b:02x}"));
    }
    let st = host(vm);
    let origin = st.page.as_ref().map(|p| p.origin.serialized());
    let origin = origin.unwrap_or_else(|| "null".into());
    Ok(format!("blob:{origin}/{id}"))
}

/// `blobRevoke(url)`: only a page's own URLs can be revoked.
pub(crate) fn n_blob_revoke(vm: &mut Vm, c: &Call) -> JsResult {
    let url = vm.to_string(&c.arg(0))?.to_rust();
    let st = host(vm);
    if st.blob_urls.remove(&url) {
        st.client.blobs.revoke(&url);
    }
    if let Some(p) = &mut st.page {
        p.media.sources.revoke(&url);
    }
    Ok(Value::Undefined)
}

/// Random bytes from the operating system.
pub(crate) fn system_random(n: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = vec![0; n];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn random(vm: &mut Vm, n: usize) -> Result<Vec<u8>, Value> {
    match system_random(n) {
        Ok(bytes) => Ok(bytes),
        Err(e) => vm.throw(
            kelp::ErrKind::Error,
            format!("no random numbers from the system: {e}"),
        ),
    }
}

/// `randomBytes(n) -> Uint8Array` (n is at most 65,536).
pub(crate) fn n_random_bytes(vm: &mut Vm, c: &Call) -> JsResult {
    let n = vm.to_number(&c.arg(0))?.clamp(0.0, 65536.0) as usize;
    let bytes = random(vm, n)?;
    Ok(Value::Obj(vm.new_uint8_array(bytes)?))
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

/// `decodeChunk(binary string, encoding, more, fatal, keepBom) -> [text, n]`
/// or null for invalid data when `fatal`. With `more`, the last `n` bytes
/// are the start of a character: they weren't decoded.
pub(crate) fn n_decode_chunk(vm: &mut Vm, c: &Call) -> JsResult {
    let bytes = bytes_of(vm, &c.arg(0))?;
    let enc = vm.to_string(&c.arg(1))?.to_rust();
    let enc = Encoding::for_label(&enc).unwrap_or(Encoding::Utf8);
    let flag = |i| matches!(c.arg(i), Value::Bool(true));
    let rest = if flag(2) {
        charset::incomplete(&bytes, enc)
    } else {
        0
    };
    let whole = &bytes[..bytes.len() - rest];
    if flag(3) && !charset::is_valid(whole, enc) {
        return Ok(Value::Null);
    }
    let mut text = charset::decode(whole, enc);
    if flag(4) && charset::has_bom(whole, enc) {
        text.insert(0, '\u{FEFF}');
    }
    let out = vec![Value::str(&text), Value::Num(rest as f64)];
    Ok(Value::Obj(vm.new_array(out)))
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

/// Fetch on a helper thread and wait for the answer: until `until`, or
/// until `stop` is set (looked at every now and then).
pub(super) fn fetch_blocking(
    client: &Arc<Client>,
    req: Request,
    until: Instant,
    stop: Option<&AtomicBool>,
) -> Option<Result<Response, NetError>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let c = client.clone();
    let spawned = std::thread::Builder::new()
        .name("sync-fetch".into())
        .spawn(move || {
            let _ = tx.send(c.fetch(req));
        });
    if let Err(e) = spawned {
        return Some(Err(NetError::new(ErrorKind::Io, e.to_string())));
    }
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || stop.is_some_and(|s| s.load(Relaxed)) {
            return None;
        }
        let slice = match stop {
            Some(_) => left.min(Duration::from_millis(50)),
            None => left,
        };
        match rx.recv_timeout(slice) {
            Ok(r) => return Some(r),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                let e = NetError::new(ErrorKind::Io, "the request failed");
                return Some(Err(e));
            }
        }
    }
}

/// Run a request to its end, at most for `limit`.
fn run_blocking(
    spec: FetchSpec,
    page: &Origin,
    client: Arc<Client>,
    limit: Duration,
    stop: Option<&AtomicBool>,
) -> FetchOutcome {
    let target = spec.url.to_string();
    let until = Instant::now() + limit;
    let (mut plan, mut step) = FetchPlan::start(spec, page);
    loop {
        let req = match step {
            Step::Done(outcome) => return *outcome,
            Step::Send(req) => req,
        };
        match fetch_blocking(&client, *req, until, stop) {
            Some(result) => step = plan.on_response(result),
            None => {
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
    let stop = vm.interrupt.clone();
    let st = host(vm);
    let page = st.page.as_ref().map(|p| p.origin.clone());
    let client = st.env.as_ref().map(|e| e.client.clone());
    let started = Instant::now();
    let outcome = match (page, client) {
        (Some(page), Some(client)) => {
            let stop = stop.as_deref();
            run_blocking(spec, &page, client, SYNC.with(|s| s.get()), stop)
        }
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

/// `formEntries(form, submitter | null) -> [[name, value], …]`: what the
/// form would submit (for `new FormData(form)`); files as in [`file_value`].
///
/// [`file_value`]: super::asking::file_value
pub(crate) fn n_form_entries(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(form) = natives::node_of(vm, &c.arg(0)) else {
        return vm.type_error("parameter 1 is not of type 'HTMLFormElement'");
    };
    let submitter = natives::node_of(vm, &c.arg(1));
    let pairs = match host(vm).page.as_ref() {
        Some(p) => crate::forms::form_entries(&p.doc, form, submitter),
        None => Vec::new(),
    };
    super::asking::list(vm, &pairs, |vm, (k, v)| {
        let v = match v {
            Entry::Text(t) => Value::str(t),
            Entry::File(f) => super::asking::file_value(vm, f)?,
        };
        let pair = vm.persist(v.clone());
        let out = vm.new_array(vec![Value::str(k), v]);
        vm.unpersist(pair);
        Ok(Value::Obj(out))
    })
}

impl Js {
    /// Is there news about this page's requests?
    pub fn requests_ready(&self) -> bool {
        let st = self.vm.host.data.as_ref();
        st.and_then(|d| d.downcast_ref::<HostState>())
            .is_some_and(|st| st.requests.ready())
    }

    pub fn take_request_events(&mut self) -> Vec<Event> {
        host(&mut self.vm).requests.take()
    }

    /// The user stopped the page.
    pub fn stop_requests(&mut self) {
        host(&mut self.vm).requests.stop();
    }

    /// Tell the script about one of its requests.
    pub fn request_event(&mut self, e: Event) {
        let body =
            |kind: f64, id: u64, data: Value| vec![Value::Num(id as f64), Value::Num(kind), data];
        let args = match e {
            Event::Done(id, outcome) => {
                let (values, why) = outcome_values(&mut self.vm, outcome);
                if let Some(why) = why {
                    self.log(LogLevel::Error, why);
                }
                let mut args = vec![Value::Num(id as f64)];
                args.extend(values);
                let f = Value::Obj(self.hooks.fetch_done);
                self.call_hook(f, &args, "fetch");
                return;
            }
            Event::Data(id, bytes) => match self.vm.new_uint8_array(bytes) {
                Ok(a) => body(0.0, id, Value::Obj(a)),
                Err(e) => body(3.0, id, e),
            },
            Event::End(id, bytes) => body(1.0, id, binary(&bytes)),
            Event::Failed(id, why) => {
                let args = body(2.0, id, Value::str(&why));
                self.log(LogLevel::Error, why);
                args
            }
        };
        let f = Value::Obj(self.hooks.fetch_body);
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
