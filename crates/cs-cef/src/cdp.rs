//! Running scripts in a page through Chromium's DevTools protocol, and
//! reading their results.
//!
//! cellsurf's own scripts (link hints, text mode) run in an *isolated world*:
//! they share the page's DOM but not its JavaScript objects, so a page that
//! replaces `console.debug` or `JSON.stringify` can neither see nor change
//! what they report. Console input runs in the page's own world, and its
//! result comes back in the protocol's reply.

use std::collections::HashMap;

use cef::*;

use crate::bridge::{self, js_string};
use crate::client::{Shared, Stage};
use crate::hints::{self, Scan, Step};
use cs_api::TabEvent;

/// What a protocol reply is for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Call {
    /// Text mode's script: the page's main frame, then its isolated world.
    FrameTree,
    World,
    /// Link hints.
    Scan(Step),
    Eval(u64),
    Describe(u64),
    Ignore,
    /// The first page may come.
    Ready,
}

#[derive(Default)]
pub struct Cdp {
    last_id: i32,
    waiting: HashMap<i32, Call>,
    pub scan: Option<Scan>,
    /// Keeps the observer attached.
    registration: Option<Registration>,
}

impl Cdp {
    /// Replies for a scan that is over mean nothing.
    pub fn forget_scan(&mut self) {
        self.waiting.retain(|_, c| !matches!(c, Call::Scan(_)));
    }
}

/// Start listening for replies; called once the browser exists.
pub fn attach(shared: &Shared, host: &BrowserHost) {
    let mut observer = ReplyObserver::new(shared.clone());
    let registration = host.add_dev_tools_message_observer(Some(&mut observer));
    shared.borrow_mut().cdp.registration = registration;
}

/// Stop listening (the observer holds the tab's state).
pub fn detach(shared: &Shared) {
    let old = std::mem::take(&mut shared.borrow_mut().cdp);
    drop(old);
}

/// Send a command to a process of the page (its session; empty for the
/// tab's own).
pub fn send(shared: &Shared, session: &str, call: Call, method: &str, params: &str) -> bool {
    let (host, id) = {
        let mut sh = shared.borrow_mut();
        let Some(host) = sh.browser.as_ref().and_then(|b| b.host()) else {
            return false;
        };
        sh.cdp.last_id = sh.cdp.last_id.wrapping_add(1).max(1);
        let id = sh.cdp.last_id;
        sh.cdp.waiting.insert(id, call);
        (host, id)
    };
    let session = match session {
        "" => String::new(),
        s => format!(r#","sessionId":{}"#, js_string(s)),
    };
    let message = format!(r#"{{"id":{id},"method":"{method}","params":{{{params}}}{session}}}"#);
    let sent = host.send_dev_tools_message(Some(message.as_bytes())) == 1;
    if !sent {
        shared.borrow_mut().cdp.waiting.remove(&id);
    }
    sent
}

/// Turn text mode on or off in the page now in the main frame.
pub fn show_text(shared: &Shared) {
    send(shared, "", Call::FrameTree, "Page.getFrameTree", "");
}

/// Tell pages that may know the user's place where it is, or that nobody
/// knows. Chromium itself never looks it up.
pub fn set_location(shared: &Shared) {
    let place = shared.borrow().env.location;
    let params = place.map_or(String::new(), |(lat, lon)| {
        format!(r#""latitude":{lat},"longitude":{lon},"accuracy":100"#)
    });
    let method = "Emulation.setGeolocationOverride";
    send(shared, "", Call::Ignore, method, &params);
}

/// Without a display Chromium refuses what a page asks for before anyone is
/// asked (camera and microphone aside). `permissions.js` then has the page's
/// calls wait until the user has decided.
pub fn ask_without_display(shared: &Shared) {
    let script = include_str!("permissions.js").trim_end();
    let script = format!("{script}({});", js_string(&shared.borrow().env.token));
    let params = format!(r#""source":{}"#, js_string(&script));
    let method = "Page.addScriptToEvaluateOnNewDocument";
    send(shared, "", Call::Ignore, "Page.enable", "");
    if !send(shared, "", Call::Ready, method, &params) {
        load_pending(shared);
    }
}

/// The first page is there: forget the empty one before it.
pub fn forget_blank(shared: &Shared) {
    let method = "Page.resetNavigationHistory";
    send(shared, "", Call::Ignore, method, "");
}

/// Go to the address that was asked for before the tab was ready.
pub fn load_pending(shared: &Shared) {
    let (browser, url) = {
        let mut sh = shared.borrow_mut();
        if sh.stage == Stage::Blank {
            sh.stage = Stage::Loading;
        }
        (sh.browser.clone(), sh.pending_url.take())
    };
    if let (Some(url), Some(f)) = (url, browser.and_then(|b| b.main_frame())) {
        f.load_url(Some(&CefString::from(url.as_str())));
    }
}

pub fn world_params(frame: &str) -> String {
    format!(r#""frameId":{},"worldName":"cellsurf""#, js_string(frame))
}

/// Evaluate console input in the page's world. `replMode` allows top-level
/// `await`, and declaring the same `let` twice.
pub fn eval(shared: &Shared, id: u64, code: &str) {
    let params = format!(
        r#""expression":{},"objectGroup":"console","replMode":true,"awaitPromise":true"#,
        js_string(code)
    );
    send(shared, "", Call::Eval(id), "Runtime.evaluate", &params);
}

fn on_reply(shared: &Shared, id: i32, reply: Option<DictionaryValue>) {
    let Some(call) = shared.borrow_mut().cdp.waiting.remove(&id) else {
        return;
    };
    let push = |ev| shared.borrow_mut().events.push(ev);
    match call {
        Call::Ignore => {}
        Call::Ready => load_pending(shared),
        Call::Scan(step) => hints::on_reply(shared, step, reply),
        Call::FrameTree => {
            let frame = reply.and_then(|r| text(&r, &["frameTree", "frame", "id"]));
            if let Some(frame) = frame {
                let params = world_params(&frame);
                send(shared, "", Call::World, "Page.createIsolatedWorld", &params);
            }
        }
        Call::World => {
            let world = reply.and_then(|r| get(&r, &["executionContextId"]));
            let Some(world) = world.map(|v| v.int()) else {
                return;
            };
            let script = {
                let sh = shared.borrow();
                crate::textmode::snippet(&sh.env.token, sh.text_cells)
            };
            let params = format!(
                r#""expression":{},"contextId":{world},"returnByValue":true"#,
                js_string(&script)
            );
            send(shared, "", Call::Ignore, "Runtime.evaluate", &params);
        }
        Call::Eval(id) => {
            let Some(r) = reply else {
                return push(result(id, Err("the page could not run this".into())));
            };
            if get(&r, &["exceptionDetails"]).is_some() {
                let e = text(&r, &["exceptionDetails", "exception", "description"])
                    .or_else(|| get(&r, &["exceptionDetails", "exception", "value"]).map(show))
                    .or_else(|| text(&r, &["exceptionDetails", "text"]))
                    .unwrap_or_default();
                // the message and the first places in the stack
                let e: Vec<&str> = e.lines().take(3).map(str::trim).collect();
                return push(result(id, Err(e.join(" | "))));
            }
            if let Some(object) = text(&r, &["result", "objectId"]) {
                let params = format!(
                    r#""objectId":{},"functionDeclaration":{},"returnByValue":true"#,
                    js_string(&object),
                    js_string(bridge::DESCRIBE)
                );
                send(
                    shared,
                    "",
                    Call::Describe(id),
                    "Runtime.callFunctionOn",
                    &params,
                );
                return;
            }
            let shown = get(&r, &["result", "value"])
                .map(show)
                .or_else(|| text(&r, &["result", "unserializableValue"]))
                .or_else(|| text(&r, &["result", "description"]))
                .unwrap_or_else(|| "undefined".into());
            push(result(id, Ok(shown)));
        }
        Call::Describe(id) => {
            let shown = reply.and_then(|r| text(&r, &["result", "value"]));
            push(result(id, Ok(shown.unwrap_or_else(|| "[object]".into()))));
            send(
                shared,
                "",
                Call::Ignore,
                "Runtime.releaseObjectGroup",
                r#""objectGroup":"console""#,
            );
        }
    }
}

fn result(id: u64, result: Result<String, String>) -> TabEvent {
    TabEvent::JsResult { id, result }
}

/// The value at `path` in nested dictionaries.
pub fn get(root: &DictionaryValue, path: &[&str]) -> Option<Value> {
    let (last, parents) = path.split_last()?;
    let mut at = root.clone();
    for key in parents {
        at = at.dictionary(Some(&CefString::from(*key)))?;
    }
    at.value(Some(&CefString::from(*last)))
}

pub fn text(root: &DictionaryValue, path: &[&str]) -> Option<String> {
    let v = get(root, path)?;
    (v.get_type() == ValueType::STRING).then(|| CefString::from(&v.string()).to_string())
}

pub fn number(root: &DictionaryValue, path: &[&str]) -> Option<i32> {
    let v = get(root, path)?;
    (v.get_type() == ValueType::INT).then(|| v.int())
}

fn show(v: Value) -> String {
    match v.get_type() {
        ValueType::STRING => CefString::from(&v.string()).to_string(),
        ValueType::BOOL => (v.bool() != 0).to_string(),
        ValueType::INT => v.int().to_string(),
        ValueType::DOUBLE => v.double().to_string(),
        _ => "null".into(),
    }
}

wrap_dev_tools_message_observer! {
    struct ReplyObserver {
        shared: Shared,
    }

    impl DevToolsMessageObserver {
        // (CEF's own split of replies doesn't know those of sessions)
        fn on_dev_tools_message(
            &self,
            _browser: Option<&mut Browser>,
            message: Option<&[u8]>
        ) -> ::std::os::raw::c_int {
            let m = parse_json_buffer(message, JsonParserOptions::RFC).and_then(|v| v.dictionary());
            let Some(m) = m else { return 1 };
            let part = |name| get(&m, &[name]).and_then(|v| v.dictionary());
            if let Some(id) = number(&m, &["id"]) {
                on_reply(&self.shared, id, part("result"));
                return 1;
            }
            let Some(params) = part("params") else { return 1 };
            match text(&m, &["method"]).as_deref() {
                Some("Target.attachedToTarget") => {
                    let session = text(&m, &["sessionId"]).unwrap_or_default();
                    hints::on_attached(&self.shared, &session, &params);
                }
                _ => {}
            }
            1
        }
    }
}
