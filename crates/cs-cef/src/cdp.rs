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
use cs_api::{Motion, TabEvent};

/// What cellsurf runs in its isolated world.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Job {
    /// Text mode's script.
    Text,
    /// Keyboard selection: begin (or end) it, or move its caret.
    Caret(Caret),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Caret {
    Show,
    /// `fresh`: only the caret (one selected character) shows so far.
    Move {
        by: Motion,
        forward: bool,
        extend: bool,
        fresh: bool,
    },
    Clear,
}

/// Chromium draws no caret in a page that isn't editable: the character
/// after it is selected instead.
fn caret_script(c: Caret) -> String {
    let run = match c {
        Caret::Clear => "s.removeAllRanges()".to_string(),
        Caret::Show => "if (s.isCollapsed) {
            let r = null;
            for (let y = 2; y < innerHeight && !(r && r.startContainer.nodeType === 3 && r.getBoundingClientRect().top >= 0); y += 8) r = document.caretRangeFromPoint(2, y);
            if (r) { s.collapse(r.startContainer, r.startOffset); s.modify('extend', 'forward', 'character'); }
          }"
        .to_string(),
        Caret::Move {
            by,
            forward,
            extend,
            fresh,
        } => {
            let (name, times) = match by {
                Motion::Character => ("character", 1),
                Motion::Word => ("word", 1),
                Motion::Line => ("line", 1),
                Motion::LineEdge => ("lineboundary", 1),
                Motion::Paragraph => ("paragraph", 1),
                Motion::Page => ("line", 10),
                Motion::Document => ("documentboundary", 1),
            };
            let way = if forward { "forward" } else { "backward" };
            let how = if extend { "extend" } else { "move" };
            let start = match (fresh, extend) {
                (true, _) => "if (s.rangeCount) s.collapseToStart();",
                (false, false) => "if (s.rangeCount) s.collapse(s.focusNode, s.focusOffset);",
                (false, true) => "",
            };
            let mark = if extend { "" } else { "s.modify('extend', 'forward', 'character');" };
            format!("{start} for (let i = 0; i < {times}; i++) s.modify('{how}', '{way}', '{name}'); {mark}")
        }
    };
    format!("{{ const s = getSelection(); {run}; s.toString() }}")
}

/// What a protocol reply is for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Call {
    /// A script of ours: the page's main frame, then its isolated world.
    FrameTree(Job),
    World(Job),
    /// Link hints.
    Scan(Step),
    Eval(u64),
    Describe(u64),
    Ignore,
    Caret,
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
    run(shared, Job::Text);
}

/// Run `job` in the isolated world of the page now in the main frame.
pub fn run(shared: &Shared, job: Job) {
    send(shared, "", Call::FrameTree(job), "Page.getFrameTree", "");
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

/// Refuses passkey requests, which would wait for a window of Chromium's
/// that is never shown. Also run in every frame as it starts to load
/// (client.rs), for the frames of other sites that this does not reach.
pub const PASSKEYS: &str = include_str!("passkeys.js");

/// Have pages refuse passkeys before their first script runs. `ready` is
/// what Chromium's answer leads to.
pub fn refuse_passkeys(shared: &Shared, ready: Call) {
    let params = format!(r#""source":{}"#, js_string(PASSKEYS));
    let method = "Page.addScriptToEvaluateOnNewDocument";
    send(shared, "", Call::Ignore, "Page.enable", "");
    let then_load = matches!(ready, Call::Ready);
    if !send(shared, "", ready, method, &params) && then_load {
        load_pending(shared);
    }
}

/// Without a display Chromium refuses what a page asks for before anyone is
/// asked (camera and microphone aside). `permissions.js` then has the page's
/// calls wait until the user has decided.
pub fn ask_without_display(shared: &Shared) {
    let script = include_str!("permissions.js").trim_end();
    let script = format!("{script}({});", js_string(&shared.borrow().env.token));
    let params = format!(r#""source":{}"#, js_string(&script));
    let method = "Page.addScriptToEvaluateOnNewDocument";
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
        // (Chromium only tells of selections that the mouse or a key made)
        Call::Caret => {
            let selected = reply.and_then(|r| text(&r, &["result", "value"]));
            shared.borrow_mut().selected = selected.unwrap_or_default();
        }
        Call::Ready => load_pending(shared),
        Call::Scan(step) => hints::on_reply(shared, step, reply),
        Call::FrameTree(job) => {
            let frame = reply.and_then(|r| text(&r, &["frameTree", "frame", "id"]));
            if let Some(frame) = frame {
                let params = world_params(&frame);
                send(
                    shared,
                    "",
                    Call::World(job),
                    "Page.createIsolatedWorld",
                    &params,
                );
            }
        }
        Call::World(job) => {
            let world = reply.and_then(|r| get(&r, &["executionContextId"]));
            let Some(world) = world.map(|v| v.int()) else {
                return;
            };
            let (then, script) = match job {
                Job::Caret(c) => (Call::Caret, caret_script(c)),
                Job::Text => {
                    let sh = shared.borrow();
                    let script = crate::textmode::snippet(&sh.env.token, sh.text_cells);
                    (Call::Ignore, script)
                }
            };
            let params = format!(
                r#""expression":{},"contextId":{world},"returnByValue":true"#,
                js_string(&script)
            );
            send(shared, "", then, "Runtime.evaluate", &params);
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
            if text(&m, &["method"]).as_deref() == Some("Target.attachedToTarget") {
                let session = text(&m, &["sessionId"]).unwrap_or_default();
                hints::on_attached(&self.shared, &session, &params);
            }
            1
        }
    }
}
