//! Forms in this engine: what a submission holds and how it is written
//! into a request. The state of controls and their validation are cs-dom's
//! (`cs_dom::forms`), which gets its JavaScript regular expressions and URL
//! parser from here.

use std::cell::RefCell;
use std::collections::HashMap;

use cs_dom::{Document, Entry, NodeId};

/// Give a page's document what validation needs.
pub(crate) fn install(doc: &mut Document) {
    doc.form.pattern_mismatch = Some(pattern_mismatch);
    doc.form.valid_url = Some(|s| cs_net::url::Url::parse(s).is_ok());
}

/// Matches remembered: selectors ask again and again, and a bad pattern
/// takes long each time.
const MAX_KNOWN: usize = 256;

thread_local! {
    static KNOWN: RefCell<HashMap<(String, String), bool>> = RefCell::default();
}

/// Does `value` fail the `pattern` attribute? A pattern that is no regular
/// expression fails nothing.
fn pattern_mismatch(pattern: &str, value: &str) -> bool {
    let key = (pattern.to_string(), value.to_string());
    if let Some(known) = KNOWN.with(|k| k.borrow().get(&key).copied()) {
        return known;
    }
    let mismatch = compiled(pattern, value).unwrap_or(false);
    KNOWN.with(|k| {
        let mut k = k.borrow_mut();
        if k.len() >= MAX_KNOWN {
            k.clear();
        }
        k.insert(key, mismatch);
    });
    mismatch
}

fn compiled(pattern: &str, value: &str) -> Option<bool> {
    let units = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
    let flags = kelp::regex::Flags::parse(&units("v"))?;
    // (alone first: `a)(b` must not become a pattern by being wrapped)
    kelp::regex::Regex::new(&units(pattern), flags).ok()?;
    let whole = units(&format!("^(?:{pattern})$"));
    let flags = kelp::regex::Flags::parse(&units("v"))?;
    let re = kelp::regex::Regex::new(&whole, flags).ok()?;
    let found = re.exec(&units(value), 0).ok()?;
    Some(found.is_none())
}

/// The entries a form submits (its "successful controls"), in tree order:
/// what `<form>` submission sends and `new FormData(form)` holds.
pub(crate) fn form_entries(
    d: &Document,
    form: NodeId,
    submitter: Option<NodeId>,
) -> Vec<(String, Entry)> {
    let mut pairs: Vec<(String, Entry)> = Vec::new();
    let text = |s: &str| Entry::Text(s.to_string());
    let crlf = |s: &str| s.replace("\r\n", "\n").replace(['\r', '\n'], "\r\n");
    for n in d.form_controls(form, true) {
        if d.is_disabled(n) || d.ancestors(n).any(|a| d.is(a, "datalist")) {
            continue;
        }
        let name = d.attr(n, "name").unwrap_or("").to_string();
        if let Some(element) = d.form.associated.get(&n) {
            for (own, value) in &element.value {
                match own {
                    Some(k) => pairs.push((k.clone(), value.clone())),
                    None if !name.is_empty() => pairs.push((name.clone(), value.clone())),
                    None => {}
                }
            }
            continue;
        }
        match d.tag(n) {
            Some("input") => match d.input_type(n) {
                "submit" => {
                    if Some(n) == submitter && !name.is_empty() {
                        pairs.push((name, text(d.attr(n, "value").unwrap_or("Submit"))));
                    }
                }
                "button" | "reset" => {}
                "image" => {
                    if Some(n) == submitter {
                        let pre = if name.is_empty() {
                            String::new()
                        } else {
                            format!("{name}.")
                        };
                        pairs.push((format!("{pre}x"), text("0")));
                        pairs.push((format!("{pre}y"), text("0")));
                    }
                }
                _ if name.is_empty() => {}
                "checkbox" | "radio" => {
                    if d.is_checked(n) {
                        pairs.push((name, text(d.attr(n, "value").unwrap_or("on"))));
                    }
                }
                "file" => {
                    let files = d.files.get(&n).cloned().unwrap_or_default();
                    // (none is one without a name)
                    let files = if files.is_empty() {
                        vec![no_file()]
                    } else {
                        files
                    };
                    let files = files.into_iter().map(|f| (name.clone(), Entry::File(f)));
                    pairs.extend(files);
                }
                "hidden" if name == "_charset_" => pairs.push((name, text("UTF-8"))),
                _ => {
                    pairs.push((name, Entry::Text(d.control_value(n))));
                    dirname(d, n, &mut pairs);
                }
            },
            Some("textarea") if !name.is_empty() => {
                pairs.push((name, Entry::Text(crlf(&d.raw_value(n)))));
                dirname(d, n, &mut pairs);
            }
            Some("select") if !name.is_empty() => {
                for o in d.selected_options(n) {
                    if !d.is_disabled(o) {
                        pairs.push((name.clone(), Entry::Text(d.option_value(o))));
                    }
                }
            }
            Some("button") if Some(n) == submitter && !name.is_empty() => {
                pairs.push((name, text(d.attr(n, "value").unwrap_or(""))));
            }
            _ => {}
        }
    }
    pairs
}

/// `dirname`: the direction of the text, under that name.
fn dirname(d: &Document, n: NodeId, pairs: &mut Vec<(String, Entry)>) {
    let Some(name) = d.attr(n, "dirname").filter(|v| !v.is_empty()) else {
        return;
    };
    let own = std::iter::once(n).chain(d.ancestors(n));
    let dir = own.filter_map(|a| d.attr(a, "dir")).next();
    let rtl = dir.is_some_and(|v| v.eq_ignore_ascii_case("rtl"));
    let value = if rtl { "rtl" } else { "ltr" };
    pairs.push((name.to_string(), Entry::Text(value.into())));
}

fn no_file() -> cs_dom::File {
    cs_dom::File {
        id: 0,
        name: String::new(),
        path: String::new(),
        mime: "application/octet-stream".into(),
        modified: 0.0,
        bytes: Vec::new().into(),
    }
}

/// How a form's entries are written into a request.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum FormType {
    UrlEncoded,
    Multipart,
    Plain,
}

/// The body of a form's request, and its type.
pub(crate) fn form_body(entries: &[(String, Entry)], how: FormType) -> (Vec<u8>, String) {
    let plain = |v: &Entry| match v {
        Entry::Text(t) => t.clone(),
        Entry::File(f) => f.name.clone(),
    };
    match how {
        FormType::UrlEncoded => {
            let encode = cs_net::url::form_encode;
            let pairs: Vec<String> = entries
                .iter()
                .map(|(k, v)| format!("{}={}", encode(k), encode(&plain(v))))
                .collect();
            let ty = "application/x-www-form-urlencoded";
            (pairs.join("&").into_bytes(), ty.into())
        }
        FormType::Plain => {
            let lines = entries.iter().map(|(k, v)| format!("{k}={}\r\n", plain(v)));
            (lines.collect::<String>().into_bytes(), "text/plain".into())
        }
        FormType::Multipart => {
            let mut boundary = String::from("----cellsurfFormBoundary");
            for b in crate::js::net::system_random(16).unwrap_or_default() {
                boundary += &format!("{b:02x}");
            }
            let name = |s: &str| {
                let s = s.replace("\r\n", "\n").replace(['\r', '\n'], "%0D%0A");
                s.replace('"', "%22")
            };
            let mut out = Vec::new();
            for (k, v) in entries {
                let head = format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"",
                    name(k)
                );
                out.extend_from_slice(head.as_bytes());
                match v {
                    Entry::Text(t) => {
                        out.extend_from_slice(format!("\r\n\r\n{t}").as_bytes());
                    }
                    Entry::File(f) => {
                        let mime = match f.mime.as_str() {
                            "" => "application/octet-stream",
                            m => m,
                        };
                        let head = format!(
                            "; filename=\"{}\"\r\nContent-Type: {mime}\r\n\r\n",
                            name(&f.name)
                        );
                        out.extend_from_slice(head.as_bytes());
                        out.extend_from_slice(&f.bytes);
                    }
                }
                out.extend_from_slice(b"\r\n");
            }
            out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
            (out, format!("multipart/form-data; boundary={boundary}"))
        }
    }
}

