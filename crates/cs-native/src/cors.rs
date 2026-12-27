//! The same-origin policy for requests that pages make themselves (module
//! scripts, and `fetch`/`XMLHttpRequest`): which URLs a page may request,
//! which responses it may read, and which headers it may set or see.
//!
//! The rules follow the Fetch standard closely enough to protect users the
//! way browsers do:
//! * an https page can't load http resources (mixed content), except from
//!   loopback hosts;
//! * no page may read `file:` URLs, not even a `file:` page (a page saved
//!   next to other things could send those away); with
//!   [`crate::NativeOptions::file_access`] it may in its own directory
//!   tree;
//! * a `blob:` URL works only for pages of the origin that made it;
//! * a cross-origin response is readable only when its
//!   `Access-Control-Allow-Origin` names the page's origin (or `*` when no
//!   credentials were sent), checked on the final URL after redirects;
//! * cookies go only to the page's own origin unless the script asked for
//!   credentials (`Request::cookie_origin` keeps that true across
//!   redirects).

use cs_mem::LeanSort;
use cs_net::http::{Request, Response};
use cs_net::url::Url;

use crate::origin::Origin;

/// Is `target` in the directory tree of the `file:` page `page`?
///
/// The loader percent-decodes a path before it opens the file
/// (`Url::to_file_path`), so the test is made on decoded paths: an encoded
/// `/` or `..` that the URL parser kept as part of a segment must not get
/// past it. (`fetch('..%2fsecret.txt')` once did.)
fn within_dir(page: &Url, target: &Url) -> bool {
    use cs_net::url::percent_decode_str;
    let Some(i) = page.path.rfind('/') else {
        return false;
    };
    // An encoded separator or NUL has no honest use in a file path and
    // changes what the path means once decoded.
    let encoded = target.path.to_ascii_lowercase();
    if ["%2f", "%5c", "%00"].iter().any(|e| encoded.contains(e)) {
        return false;
    }
    let dir = percent_decode_str(&page.path[..=i]);
    let path = percent_decode_str(&target.path);
    path.starts_with(&dir) && !path[dir.len()..].split(['/', '\\']).any(|s| s == "..")
}

/// May a document at `current` change its address to `target` without
/// loading anything (`history.pushState`)? The HTML standard's "can have
/// its URL rewritten": an http(s) page may change its path, query and
/// fragment; a `file:` page its query and fragment; any other page its
/// fragment only. Scheme, credentials, host and port never change.
///
/// Comparing origins is not enough: every `file:` page (and every `data:`
/// page) has the same opaque origin, so a `file:` page could move itself
/// into another directory and read what the directory rule protects.
pub(crate) fn can_rewrite_url(current: &Url, target: &Url) -> bool {
    if current.scheme != target.scheme
        || current.username != target.username
        || current.password != target.password
        || current.host != target.host
        || current.port != target.port
    {
        return false;
    }
    match target.scheme.as_str() {
        "http" | "https" => true,
        "file" => current.path == target.path,
        _ => current.path == target.path && current.query == target.query,
    }
}

/// May a page at `page` send a request to `target` at all?
pub(crate) fn may_request(page: &Origin, target: &Url) -> Result<(), String> {
    match target.scheme.as_str() {
        "http" | "https" => {
            if page.secure && !target.is_potentially_trustworthy() {
                return Err(format!(
                    "Mixed Content: the page at '{}' was loaded over HTTPS, but requested an insecure resource '{target}'. This request has been blocked.",
                    page.url
                ));
            }
            Ok(())
        }
        "data" => Ok(()),
        "file"
            if page.reads_files
                && !page.opaque
                && page.url.scheme == "file"
                && within_dir(&page.url, target) =>
        {
            Ok(())
        }
        // a blob: URL belongs to the origin that made it
        "blob" if same_origin(page, target) => Ok(()),
        "file" | "blob" => Err(format!("Not allowed to load local resource: {target}")),
        other => Err(format!("URL scheme \"{other}\" is not supported.")),
    }
}

/// May a page at `page` use `target` as a subresource named in its
/// markup or style sheets: a classic script, a style sheet, an image?
///
/// This is about loading, not reading, so it differs from [`may_request`]
/// for local files: a `file:` page may use scripts, styles and images from
/// anywhere on disk, as in every browser, while a web page may use none.
/// For http(s) targets the mixed-content rule is the same.
pub(crate) fn may_load(page: &Origin, target: &Url) -> Result<(), String> {
    match target.scheme.as_str() {
        "file" if page.url.scheme == "file" => Ok(()),
        _ => may_request(page, target),
    }
}

/// Do responses from `target` count as the page's own (no CORS check)?
pub(crate) fn same_origin(page: &Origin, target: &Url) -> bool {
    match target.scheme.as_str() {
        // data: responses are readable (as in Fetch); file: is checked by may_request
        "data" | "about" => true,
        "file" => !page.opaque && page.url.scheme == "file",
        // only who made a blob:null URL knows it: it can't be guessed
        "blob" => page.serialized() == target.origin(),
        _ => {
            let o = page.serialized();
            o != "null" && o == target.origin()
        }
    }
}

/// The CORS check on a cross-origin response.
pub(crate) fn cors_check(resp: &Response, origin: &str, credentials: bool) -> Result<(), String> {
    let blocked = format!(
        "Access to '{}' from origin '{origin}' has been blocked by CORS policy",
        resp.url
    );
    match resp.headers.get("access-control-allow-origin").map(str::trim) {
        None => Err(format!(
            "{blocked}: No 'Access-Control-Allow-Origin' header is present on the requested resource."
        )),
        Some("*") if credentials => Err(format!(
            "{blocked}: The value of the 'Access-Control-Allow-Origin' header must not be the wildcard '*' when the request's credentials mode is 'include'."
        )),
        Some("*") => Ok(()),
        Some(v) if v == origin => {
            let creds = resp
                .headers
                .get("access-control-allow-credentials")
                .map(str::trim)
                == Some("true");
            if credentials && !creds {
                Err(format!(
                    "{blocked}: The value of the 'Access-Control-Allow-Credentials' header is '' which must be 'true' when the request's credentials mode is 'include'."
                ))
            } else {
                Ok(())
            }
        }
        Some(v) => Err(format!(
            "{blocked}: The 'Access-Control-Allow-Origin' header has a value '{v}' that is not equal to the supplied origin."
        )),
    }
}

pub(crate) fn is_js_mime(m: &str) -> bool {
    matches!(
        m,
        "text/javascript"
            | "application/javascript"
            | "application/x-javascript"
            | "application/ecmascript"
            | "application/x-ecmascript"
            | "text/ecmascript"
            | "text/x-javascript"
            | "text/x-ecmascript"
            | "text/jscript"
            | "text/livescript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
    )
}

fn is_json_mime(m: &str) -> bool {
    m == "application/json" || m == "text/json" || m.ends_with("+json")
}

/// Did the server say that the type it gave is not to be doubted?
fn nosniff(resp: &Response) -> bool {
    let v = resp.headers.get("x-content-type-options").unwrap_or("");
    let first = v.split(',').next().unwrap_or("").trim();
    first.eq_ignore_ascii_case("nosniff")
}

/// Is the response one that may run as a classic script (Fetch: "should
/// response be blocked due to its MIME type", and "nosniff")? What a user
/// of a site uploaded as a picture isn't.
pub(crate) fn script_type(resp: &Response) -> Result<(), String> {
    let m = resp.mime();
    let media = ["image/", "audio/", "video/"]
        .iter()
        .any(|p| m.starts_with(p));
    if media || m == "text/csv" || nosniff(resp) && !is_js_mime(&m) {
        return Err(format!("its type is '{m}', which is no script"));
    }
    Ok(())
}

/// The same for a style sheet.
pub(crate) fn style_type(resp: &Response) -> Result<(), String> {
    match resp.mime() {
        m if nosniff(resp) && m != "text/css" => {
            Err(format!("its type is '{m}', which is no style sheet"))
        }
        _ => Ok(()),
    }
}

/// The request of a `<script>` or `<link>` with this `crossorigin`.
pub(crate) fn element_request(page: &Origin, mut r: Request, mode: Option<&str>) -> Request {
    let Some(mode) = mode else { return r };
    if !same_origin(page, &r.url) {
        r.headers.set("Origin", &page.serialized());
    }
    if !mode.eq_ignore_ascii_case("use-credentials") {
        r.cookie_origin = Some(page.serialized());
    }
    r
}

/// Is the response as its `crossorigin` and `integrity` ask for?
pub(crate) fn element_response(
    page: &Origin,
    resp: &Response,
    mode: Option<&str>,
    want: Option<&str>,
) -> Result<(), String> {
    let own = same_origin(page, &resp.url);
    if let (false, Some(mode)) = (own, mode) {
        let credentials = mode.eq_ignore_ascii_case("use-credentials");
        cors_check(resp, &page.serialized(), credentials)?;
    }
    let Some(want) = want.filter(|w| !w.trim().is_empty()) else {
        return Ok(());
    };
    // the answer would tell the page what another site sent
    if !own && mode.is_none() {
        return Err("its 'integrity' can't be checked without 'crossorigin'".into());
    }
    integrity(want, resp)
}

pub(crate) fn integrity(want: &str, resp: &Response) -> Result<(), String> {
    match crate::csp::intact(want, &resp.body) {
        true => Ok(()),
        false => Err("it is not what its 'integrity' says".into()),
    }
}

/// The request for a web font (CORS mode, as CSS Fonts asks for: a server
/// may keep its fonts to its own pages).
pub(crate) fn font_request(page: &Origin, url: &Url) -> Result<Request, String> {
    may_load(page, url)?;
    let mut r = Request::get(url.clone());
    r.headers.set(
        "Accept",
        "font/woff2,font/woff;q=0.9,font/ttf;q=0.8,font/otf;q=0.8,*/*;q=0.5",
    );
    r.cookie_origin = Some(page.serialized());
    if !same_origin(page, url) {
        r.headers.set("Origin", &page.serialized());
    }
    Ok(r)
}

/// May the page use this response as a font?
pub(crate) fn font_response(page: &Origin, resp: &Response) -> Result<(), String> {
    may_load(page, &resp.url)?;
    if !same_origin(page, &resp.url) {
        cors_check(resp, &page.serialized(), false)?;
    }
    Ok(())
}

/// The request for a module script (CORS mode, credentials same-origin).
pub(crate) fn module_request(page: &Origin, url: &Url, kind: &str) -> Result<Request, String> {
    may_request(page, url)?;
    let mut r = Request::get(url.clone());
    r.headers.set(
        "Accept",
        if kind == "json" {
            "application/json,*/*;q=0.5"
        } else {
            "*/*"
        },
    );
    r.cookie_origin = Some(page.serialized());
    if !same_origin(page, url) {
        r.headers.set("Origin", &page.serialized());
    }
    Ok(r)
}

/// Check a module script response and return its text (always UTF-8).
pub(crate) fn module_response(
    page: &Origin,
    resp: &Response,
    kind: &str,
) -> Result<String, String> {
    may_request(page, &resp.url)?;
    if !same_origin(page, &resp.url) {
        cors_check(resp, &page.serialized(), false)?;
    }
    if !resp.ok() {
        return Err(format!("HTTP {} {}", resp.status, resp.status_text));
    }
    if resp.url.scheme != "file" {
        let mime = resp.mime();
        if kind == "json" && !is_json_mime(&mime) {
            return Err(format!(
                "Expected a JSON module script but the server responded with a MIME type of \"{mime}\""
            ));
        }
        if kind != "json" && !is_js_mime(&mime) {
            return Err(format!(
                "Expected a JavaScript module script but the server responded with a MIME type of \"{mime}\". Strict MIME type checking is enforced for module scripts per HTML spec."
            ));
        }
    }
    Ok(cs_net::charset::decode(
        &resp.body,
        cs_net::charset::Encoding::Utf8,
    ))
}

// ------------------------------------------------------------ fetch / XHR

/// An HTTP token (method and header names).
pub(crate) fn is_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// A header value that can't break out of its line.
pub(crate) fn valid_header_value(v: &str) -> bool {
    !v.bytes().any(|b| matches!(b, 0 | b'\r' | b'\n'))
}

/// Methods scripts may not use.
pub(crate) fn forbidden_method(m: &str) -> bool {
    ["CONNECT", "TRACE", "TRACK"]
        .iter()
        .any(|f| m.eq_ignore_ascii_case(f))
}

/// Request headers scripts may not set: the browser controls them. That
/// includes `User-Agent`, which stays the engine's honest one.
pub(crate) fn forbidden_request_header(name: &str, value: &str) -> bool {
    let n = name.to_ascii_lowercase();
    if matches!(
        n.as_str(),
        "x-http-method" | "x-http-method-override" | "x-method-override"
    ) {
        // (servers take it for the method)
        return value.split(',').any(|m| forbidden_method(m.trim()));
    }
    matches!(
        n.as_str(),
        "accept-charset"
            | "accept-encoding"
            | "access-control-request-headers"
            | "access-control-request-method"
            | "connection"
            | "content-length"
            | "cookie"
            | "cookie2"
            | "date"
            | "dnt"
            | "expect"
            | "host"
            | "keep-alive"
            | "origin"
            | "referer"
            | "set-cookie"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "user-agent"
            | "via"
    ) || n.starts_with("proxy-")
        || n.starts_with("sec-")
}

/// Methods that never need a preflight.
pub(crate) fn simple_method(m: &str) -> bool {
    matches!(m, "GET" | "HEAD" | "POST")
}

/// May this header go on a cross-origin request without a preflight?
pub(crate) fn cors_safelisted_request_header(name: &str, value: &str) -> bool {
    if value.len() > 128 {
        return false;
    }
    match name.to_ascii_lowercase().as_str() {
        "accept" => !value
            .bytes()
            .any(|b| (b < 0x20 && b != b'\t') || b"\"():<>?@[\\]{}\x7f".contains(&b)),
        "accept-language" | "content-language" => value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" *,-.;=".contains(&b)),
        "content-type" => {
            let essence = value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            matches!(
                essence.as_str(),
                "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
            )
        }
        _ => false,
    }
}

/// The header names that make a cross-origin request need a preflight
/// (lower-case, sorted, unique).
pub(crate) fn unsafe_header_names(headers: &[(String, String)]) -> Vec<String> {
    let mut v: Vec<String> = headers
        .iter()
        .filter(|(k, val)| !cors_safelisted_request_header(k, val))
        .map(|(k, _)| k.to_ascii_lowercase())
        .collect();
    v.lean_sort();
    v.dedup();
    v
}

fn list(resp: &Response, name: &str) -> Vec<String> {
    resp.headers
        .get_all(name)
        .flat_map(|v| v.split(','))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Does the answer to a preflight allow the real request?
pub(crate) fn preflight_check(
    resp: &Response,
    origin: &str,
    credentials: bool,
    method: &str,
    unsafe_names: &[String],
) -> Result<(), String> {
    cors_check(resp, origin, credentials)?;
    let blocked = format!(
        "Access to '{}' from origin '{origin}' has been blocked by CORS policy",
        resp.url
    );
    if !resp.ok() {
        return Err(format!(
            "{blocked}: Response to preflight request doesn't pass access control check: It does not have HTTP ok status."
        ));
    }
    let methods = list(resp, "access-control-allow-methods");
    let wildcard = |l: &[String]| !credentials && l.iter().any(|x| x == "*");
    if !(simple_method(method) || methods.iter().any(|m| m == method) || wildcard(&methods)) {
        return Err(format!(
            "{blocked}: Method {method} is not allowed by Access-Control-Allow-Methods in preflight response."
        ));
    }
    let headers: Vec<String> = list(resp, "access-control-allow-headers")
        .into_iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();
    for name in unsafe_names {
        // `*` never covers Authorization
        let by_wildcard = wildcard(&headers) && name != "authorization";
        if !(headers.contains(name) || by_wildcard) {
            return Err(format!(
                "{blocked}: Request header field {name} is not allowed by Access-Control-Allow-Headers in preflight response."
            ));
        }
    }
    Ok(())
}

/// The response headers a script may see. `Set-Cookie` never; from another
/// origin only the safelisted ones and those the server exposes.
pub(crate) fn exposed_response_headers(
    resp: &Response,
    cross_origin: bool,
    credentials: bool,
) -> Vec<(String, String)> {
    let exposed: Vec<String> = list(resp, "access-control-expose-headers")
        .into_iter()
        .map(|h| h.to_ascii_lowercase())
        .collect();
    let all = !credentials && exposed.iter().any(|x| x == "*");
    resp.headers
        .0
        .iter()
        .filter(|(k, _)| {
            let n = k.to_ascii_lowercase();
            if n == "set-cookie" || n == "set-cookie2" {
                return false;
            }
            !cross_origin
                || all
                || exposed.contains(&n)
                || matches!(
                    n.as_str(),
                    "cache-control"
                        | "content-language"
                        | "content-length"
                        | "content-type"
                        | "expires"
                        | "last-modified"
                        | "pragma"
                )
        })
        .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn o(page: &Url) -> Origin {
        Origin::of(page)
    }
    use cs_net::http::Headers;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn resp(url: &str, headers: &[(&str, &str)]) -> Response {
        Response {
            url: u(url),
            status: 200,
            status_text: "OK".into(),
            headers: Headers(
                headers
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            ),
            body: b"export default 1".to_vec(),
            redirected: false,
            space: cs_net::Space::Public,
        }
    }

    #[test]
    fn subresources() {
        let web = u("http://a.example/page");
        let secure = u("https://a.example/page");
        let local = u("file:///home/me/site/index.html");
        let blank = u("about:blank");
        // local files: for local pages only, from any directory
        assert!(may_load(&o(&local), &u("file:///home/me/shared/site.css")).is_ok());
        assert!(may_load(&o(&local), &u("file:///usr/share/x.png")).is_ok());
        for page in [&web, &secure, &blank, &u("data:text/html,x")] {
            let e = may_load(&o(page), &u("file:///home/me/shared/site.css")).unwrap_err();
            assert!(e.contains("Not allowed to load local resource"), "{e}");
        }
        // the web: mixed content is refused, the rest is fine
        assert!(may_load(&o(&web), &u("http://b.example/x.js")).is_ok());
        assert!(may_load(&o(&web), &u("https://b.example/x.js")).is_ok());
        assert!(may_load(&o(&secure), &u("https://b.example/x.js")).is_ok());
        assert!(may_load(&o(&secure), &u("http://b.example/x.js"))
            .unwrap_err()
            .contains("Mixed Content"));
        assert!(may_load(&o(&secure), &u("http://localhost:8000/x.js")).is_ok());
        assert!(may_load(&o(&local), &u("https://b.example/x.js")).is_ok());
        assert!(may_load(&o(&blank), &u("http://b.example/x.png")).is_ok());
        // data: everywhere; anything else nowhere
        assert!(may_load(&o(&web), &u("data:image/png;base64,AAAA")).is_ok());
        assert!(may_load(&o(&web), &u("javascript:alert(1)")).is_err());
        assert!(may_load(&o(&web), &u("ftp://b.example/x.png")).is_err());
    }

    #[test]
    fn url_rewriting() {
        let ok = |a: &str, b: &str| can_rewrite_url(&u(a), &u(b));
        // http(s): anything within the origin, and no change of credentials
        assert!(ok("https://a.example/x?1#2", "https://a.example/y/z?3#4"));
        assert!(!ok("https://a.example/", "http://a.example/"));
        assert!(!ok("https://a.example/", "https://b.example/"));
        assert!(!ok("https://a.example/", "https://a.example:8443/"));
        assert!(!ok("https://a.example/", "https://user@a.example/"));
        assert!(!ok("https://a.example/", "https://user:pw@a.example/"));
        // file: query and fragment only
        assert!(ok("file:///home/me/a.html", "file:///home/me/a.html?q=1#f"));
        assert!(!ok("file:///home/me/a.html", "file:///home/me/b.html"));
        assert!(!ok("file:///home/me/a.html", "file:///etc/passwd"));
        assert!(!ok("file:///home/me/a.html", "file://host/home/me/a.html"));
        assert!(!ok("file:///home/me/a.html", "data:text/html,x"));
        // anything else: the fragment only
        assert!(ok("data:text/html,x", "data:text/html,x#f"));
        assert!(!ok("data:text/html,x", "data:text/html,y"));
        assert!(!ok("data:text/html,x", "about:blank"));
        assert!(ok("about:blank", "about:blank#f"));
        assert!(!ok("about:blank", "about:blank?q"));
    }

    #[test]
    fn mixed_content_and_files() {
        let https = u("https://a.example/x/page.html");
        assert!(may_request(&o(&https), &u("http://b.example/m.js")).is_err());
        assert!(may_request(&o(&https), &u("http://localhost:8000/m.js")).is_ok());
        assert!(may_request(&o(&https), &u("http://127.0.0.1:8000/m.js")).is_ok());
        assert!(may_request(&o(&https), &u("http://[::1]:8000/m.js")).is_ok());
        assert!(may_request(&o(&https), &u("https://b.example/m.js")).is_ok());
        // names that only look like loopback addresses go over the network
        for name in [
            "http://127.0.0.1.attacker.example/m.js",
            "http://127.attacker.example/m.js",
            "http://localhost.attacker.example/m.js",
        ] {
            assert!(may_request(&o(&https), &u(name)).is_err(), "{name}");
            assert!(may_load(&o(&https), &u(name)).is_err(), "{name}");
        }
        assert!(may_request(&o(&https), &u("file:///etc/passwd")).is_err());
        let file = u("file:///home/me/site/index.html");
        let near = u("file:///home/me/site/js/a.mjs");
        assert!(may_request(&o(&file), &near).is_err());
        let o = |page: &Url| Origin {
            reads_files: true,
            ..Origin::of(page)
        };
        assert!(may_request(&o(&file), &near).is_ok());
        assert!(may_request(&o(&file), &file.join("../secret.txt").unwrap()).is_err());
        // however the path is spelled: the loader decodes it before opening
        for sneaky in [
            "..%2fsecret.txt",
            "..%2Fsecret.txt",
            "%2e%2e%2fsecret.txt",
            "js/..%2f..%2fsecret.txt",
            ".%2e/secret.txt",
            "%2E%2E/secret.txt",
            "js/%2e%2e/%2e%2e/secret.txt",
            "..%5csecret.txt",
            "js/a.mjs%00.txt",
            "//localhost/etc/passwd",
            "/home/me/site/../secret.txt",
            "/home/me/site/..%2fsecret.txt",
        ] {
            let target = file.join(sneaky).unwrap();
            assert!(
                may_request(&o(&file), &target).is_err(),
                "{sneaky} -> {target}"
            );
        }
        for fine in [
            "js/a.mjs",
            "./js/../js/a.mjs",
            "a%20b.json",
            "caf%C3%A9.json",
            "js/..a/b",
        ] {
            let target = file.join(fine).unwrap();
            assert!(
                may_request(&o(&file), &target).is_ok(),
                "{fine} -> {target}"
            );
        }
        // a page whose own path needs decoding still reads its siblings
        let spaced = u("file:///home/me/my%20site/index.html");
        assert!(may_request(&o(&spaced), &spaced.join("data.json").unwrap()).is_ok());
        assert!(may_request(&o(&spaced), &u("file:///home/me/my site/data.json")).is_ok());
        assert!(may_request(&o(&spaced), &u("file:///home/me/other/data.json")).is_err());
        assert!(may_request(&o(&file), &u("file:///etc/passwd")).is_err());
        assert!(may_request(&o(&file), &u("data:text/javascript,1")).is_ok());
    }

    #[test]
    fn cors_rules() {
        let o = "https://a.example";
        let none = resp("https://b.example/m.js", &[]);
        assert!(cors_check(&none, o, false).is_err());
        let star = resp(
            "https://b.example/m.js",
            &[("Access-Control-Allow-Origin", "*")],
        );
        assert!(cors_check(&star, o, false).is_ok());
        assert!(cors_check(&star, o, true).is_err());
        let exact = resp(
            "https://b.example/m.js",
            &[("access-control-allow-origin", o)],
        );
        assert!(cors_check(&exact, o, false).is_ok());
        assert!(cors_check(&exact, o, true).is_err());
        let creds = resp(
            "https://b.example/m.js",
            &[
                ("access-control-allow-origin", o),
                ("access-control-allow-credentials", "true"),
            ],
        );
        assert!(cors_check(&creds, o, true).is_ok());
        let other = resp(
            "https://b.example/m.js",
            &[("access-control-allow-origin", "https://c.example")],
        );
        assert!(cors_check(&other, o, false).is_err());
    }

    #[test]
    fn module_requests_and_responses() {
        let page = u("https://a.example/index.html");
        let same = module_request(&o(&page), &u("https://a.example/m.js"), "").unwrap();
        assert!(!same.headers.has("origin"));
        assert!(same.cookies_allowed());
        let cross = module_request(&o(&page), &u("https://b.example/m.js"), "").unwrap();
        assert_eq!(cross.headers.get("origin"), Some("https://a.example"));
        assert!(!cross.cookies_allowed());
        // MIME type is enforced, CORS on the final URL
        let js = resp(
            "https://a.example/m.js",
            &[("content-type", "text/javascript")],
        );
        assert!(module_response(&o(&page), &js, "").is_ok());
        assert!(module_response(&o(&page), &js, "json").is_err());
        let txt = resp("https://a.example/m.js", &[("content-type", "text/plain")]);
        assert!(module_response(&o(&page), &txt, "")
            .unwrap_err()
            .contains("MIME type"));
        let x = resp(
            "https://b.example/m.js",
            &[("content-type", "text/javascript")],
        );
        assert!(module_response(&o(&page), &x, "")
            .unwrap_err()
            .contains("CORS"));
    }

    #[test]
    fn request_header_rules() {
        assert!(forbidden_method("trace") && !forbidden_method("PATCH"));
        for h in [
            "Cookie",
            "host",
            "User-Agent",
            "Sec-Fetch-Mode",
            "Proxy-Authorization",
            "Content-Length",
        ] {
            assert!(forbidden_request_header(h, "x"), "{h}");
        }
        assert!(!forbidden_request_header("X-Requested-With", "x"));
        for h in [
            "X-HTTP-Method",
            "x-http-method-override",
            "X-Method-Override",
        ] {
            assert!(forbidden_request_header(h, "GET, trace"));
            assert!(!forbidden_request_header(h, "PUT"));
        }
        assert!(is_token("X-Custom_1") && !is_token("bad name") && !is_token(""));
        assert!(valid_header_value("a b") && !valid_header_value("a\r\nX-Injected: 1"));
        assert!(cors_safelisted_request_header("Accept", "application/json"));
        assert!(cors_safelisted_request_header(
            "Content-Type",
            "text/plain;charset=UTF-8"
        ));
        assert!(!cors_safelisted_request_header(
            "Content-Type",
            "application/json"
        ));
        assert!(!cors_safelisted_request_header("Accept", &"a".repeat(129)));
        assert!(!cors_safelisted_request_header("X-Token", "1"));
        let h = vec![
            ("X-B".to_string(), "1".to_string()),
            ("Accept".to_string(), "*/*".to_string()),
            ("Content-Type".to_string(), "application/json".to_string()),
            ("x-b".to_string(), "2".to_string()),
        ];
        assert_eq!(unsafe_header_names(&h), ["content-type", "x-b"]);
    }

    #[test]
    fn preflight_rules() {
        let o = "https://a.example";
        let names = vec!["x-token".to_string()];
        let ok = resp(
            "https://b.example/api",
            &[
                ("Access-Control-Allow-Origin", o),
                ("Access-Control-Allow-Methods", "GET, PUT"),
                ("Access-Control-Allow-Headers", "X-Token, Content-Type"),
            ],
        );
        assert!(preflight_check(&ok, o, false, "PUT", &names).is_ok());
        assert!(preflight_check(&ok, o, false, "DELETE", &names)
            .unwrap_err()
            .contains("Method DELETE"));
        let other = vec!["x-other".to_string()];
        assert!(preflight_check(&ok, o, false, "PUT", &other)
            .unwrap_err()
            .contains("x-other"));
        // `*` works without credentials only, and never for Authorization
        let star = resp(
            "https://b.example/api",
            &[
                ("Access-Control-Allow-Origin", "*"),
                ("Access-Control-Allow-Methods", "*"),
                ("Access-Control-Allow-Headers", "*"),
            ],
        );
        assert!(preflight_check(&star, o, false, "DELETE", &names).is_ok());
        let auth = vec!["authorization".to_string()];
        assert!(preflight_check(&star, o, false, "GET", &auth).is_err());
        assert!(preflight_check(&star, o, true, "DELETE", &names).is_err());
        // no CORS headers at all
        assert!(
            preflight_check(&resp("https://b.example/api", &[]), o, false, "PUT", &[]).is_err()
        );
    }

    #[test]
    fn response_header_filtering() {
        let r = resp(
            "https://b.example/x",
            &[
                ("Content-Type", "text/plain"),
                ("Set-Cookie", "a=1"),
                ("X-Secret", "s"),
                ("X-Shown", "v"),
                ("Access-Control-Expose-Headers", "X-Shown"),
            ],
        );
        let names = |v: Vec<(String, String)>| v.into_iter().map(|(k, _)| k).collect::<Vec<_>>();
        assert_eq!(
            names(exposed_response_headers(&r, false, false)),
            [
                "content-type",
                "x-secret",
                "x-shown",
                "access-control-expose-headers"
            ]
        );
        assert_eq!(
            names(exposed_response_headers(&r, true, false)),
            ["content-type", "x-shown"]
        );
    }
}
