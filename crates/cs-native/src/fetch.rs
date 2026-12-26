//! One request made by a page's script (`fetch`, `XMLHttpRequest`) as a
//! state machine: [`FetchPlan::start`] and [`FetchPlan::on_response`] each
//! answer with the next HTTP request to send or the final outcome.
//!
//! Nothing here does I/O, so the same plan runs asynchronously through the
//! tab's fetcher and synchronously for blocking XHR, and the rules can be
//! tested without a network. The rules themselves are in [`crate::cors`];
//! this file applies them in order:
//!
//! * every hop is checked: redirects are followed here, one at a time
//!   (never inside the HTTP client), so the policy, the `Origin` header,
//!   the cookie rule and the CORS check apply to each URL on the way;
//! * a cross-origin request that isn't "simple" is preceded by an
//!   `OPTIONS` preflight, also after a redirect, so custom headers never
//!   reach another origin that didn't agree to them;
//! * the script gets only what it may see: filtered response headers, an
//!   opaque result in `no-cors` mode, and no detail about failures (the
//!   reason goes to the console; scripts see `TypeError: Failed to fetch`).

use cs_net::cache::CacheMode;
use cs_net::http::{Headers, NetError, Request, Response};
use cs_net::url::Url;

use crate::cors;
use crate::csp::{Csp, Use};
use crate::origin::Origin;

/// Redirects followed for one request.
const MAX_REDIRECTS: u8 = 20;
/// Largest response body handed to a script.
pub(crate) const MAX_BODY: usize = 64 << 20;

/// `Request.mode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Cors,
    SameOrigin,
    NoCors,
}

/// `Request.credentials`: which requests carry cookies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Credentials {
    Omit,
    SameOrigin,
    Include,
}

/// `Request.redirect`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Redirect {
    Follow,
    Error,
    Manual,
}

/// What the script asked for.
pub(crate) struct FetchSpec {
    /// What the page's policy has to allow.
    pub what: Use,
    /// The policy of the page.
    pub csp: Csp,
    pub method: String,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub mode: Mode,
    pub credentials: Credentials,
    pub redirect: Redirect,
    pub cache: CacheMode,
    /// The browser itself chose the headers (EventSource): they need no
    /// preflight.
    pub own_headers: bool,
}

/// What the script gets back.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FetchResponse {
    pub url: String,
    pub status: u16,
    pub status_text: String,
    /// Lower-case names; only the headers the script may see.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub redirected: bool,
    /// `Response.type`: basic, cors, opaque or opaqueredirect; "error" for
    /// a request of the browser's own that didn't get through.
    pub kind: &'static str,
}

impl FetchResponse {
    fn empty(url: &Url) -> FetchResponse {
        FetchResponse {
            url: url.without_fragment().to_string(),
            status: 0,
            status_text: String::new(),
            headers: Vec::new(),
            body: Vec::new(),
            redirected: false,
            kind: "opaqueredirect",
        }
    }
}

/// The outcome of a request: the response, or why it failed (for the
/// console).
pub(crate) type FetchOutcome = Result<FetchResponse, String>;

/// What to do next.
pub(crate) enum Step {
    Send(Box<Request>),
    Done(Box<FetchOutcome>),
}

fn fail(msg: impl Into<String>) -> Step {
    Step::Done(Box::new(Err(msg.into())))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Preflight,
    Main,
}

pub(crate) struct FetchPlan {
    page: Origin,
    what: Use,
    csp: Csp,
    origin: String,
    method: String,
    /// The URL of the current hop.
    url: Url,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    mode: Mode,
    credentials: Credentials,
    redirect: Redirect,
    cache: CacheMode,
    own_headers: bool,
    stage: Stage,
    hops: u8,
    /// Some hop left the page's origin: from then on every response needs
    /// to pass the CORS check, and the result is of type "cors".
    cross: bool,
}

impl FetchPlan {
    /// Begin a request from the page at `page`.
    pub fn start(spec: FetchSpec, page: &Origin) -> (FetchPlan, Step) {
        let mut method = spec.method;
        for m in ["GET", "HEAD", "POST", "PUT", "DELETE", "OPTIONS", "PATCH"] {
            if method.eq_ignore_ascii_case(m) {
                method = m.to_string();
            }
        }
        let mut plan = FetchPlan {
            page: page.clone(),
            what: spec.what,
            csp: spec.csp,
            origin: page.serialized(),
            method,
            url: spec.url,
            headers: spec.headers,
            body: spec.body,
            mode: spec.mode,
            credentials: spec.credentials,
            redirect: spec.redirect,
            cache: spec.cache,
            own_headers: spec.own_headers,
            stage: Stage::Main,
            hops: 0,
            cross: false,
        };
        let step = plan.begin();
        (plan, step)
    }

    fn begin(&mut self) -> Step {
        if !cors::is_token(&self.method) || cors::forbidden_method(&self.method) {
            return fail(format!("'{}' HTTP method is unsupported.", self.method));
        }
        if let Some((k, _)) = self
            .headers
            .iter()
            .find(|(k, v)| !cors::is_token(k) || !cors::valid_header_value(v))
        {
            return fail(format!("Invalid request header '{k}'."));
        }
        self.headers
            .retain(|(k, v)| !cors::forbidden_request_header(k, v));
        if self.mode == Mode::NoCors {
            if !cors::simple_method(&self.method) {
                return fail(format!("'{}' is unsupported in no-cors mode.", self.method));
            }
            self.headers
                .retain(|(k, v)| cors::cors_safelisted_request_header(k, v));
        }
        if matches!(self.method.as_str(), "GET" | "HEAD") {
            self.body.clear();
        }
        self.hop()
    }

    /// Are cookies part of cross-origin requests (which makes the CORS
    /// check stricter)?
    fn with_credentials(&self) -> bool {
        self.credentials == Credentials::Include
    }

    /// Check the current URL and send to it, a preflight first if needed.
    fn hop(&mut self) -> Step {
        // (media, like images, is tried over https before it is refused)
        let upgrade = self.csp.upgrades() || self.what == Use::Media && self.page.secure;
        if upgrade && !self.url.is_potentially_trustworthy() {
            cs_net::hsts::to_https(&mut self.url);
        }
        let ok = cors::may_request(&self.page, &self.url).and_then(|()| {
            let (page, url) = (&self.page, &self.url);
            self.csp.allows(self.what, page, url, self.hops > 0)
        });
        if let Err(e) = ok {
            return fail(e);
        }
        if !cors::same_origin(&self.page, &self.url) {
            self.cross = true;
        }
        if self.cross {
            match self.mode {
                Mode::SameOrigin => {
                    return fail(format!(
                        "Fetch API cannot load {}. Request mode is \"same-origin\" but the URL's origin is not same as the request origin {}.",
                        self.url, self.origin
                    ));
                }
                Mode::NoCors => {}
                Mode::Cors => {
                    let names = match self.own_headers {
                        true => Vec::new(),
                        false => cors::unsafe_header_names(&self.headers),
                    };
                    if !cors::simple_method(&self.method) || !names.is_empty() {
                        self.stage = Stage::Preflight;
                        return Step::Send(Box::new(self.preflight(&names)));
                    }
                }
            }
        }
        self.stage = Stage::Main;
        Step::Send(Box::new(self.request()))
    }

    fn preflight(&self, names: &[String]) -> Request {
        let mut r = Request::get(self.url.clone());
        r.method = "OPTIONS".into();
        self.page.sign(&mut r);
        r.follow_redirects = false;
        r.with_cookies = false;
        let mut h = Headers::default();
        h.set("Accept", "*/*");
        h.set("Origin", &self.origin);
        h.set("Access-Control-Request-Method", &self.method);
        if !names.is_empty() {
            h.set("Access-Control-Request-Headers", &names.join(","));
        }
        r.headers = h;
        r
    }

    fn request(&self) -> Request {
        let mut r = Request::get(self.url.clone());
        r.method = self.method.clone();
        r.body = self.body.clone();
        r.follow_redirects = false;
        r.cache = self.cache;
        self.page.sign(&mut r);
        match self.credentials {
            Credentials::Omit => r.with_cookies = false,
            // only while the URL is the page's own origin
            Credentials::SameOrigin => r.cookie_origin = Some(self.origin.clone()),
            Credentials::Include => {}
        }
        let mut h = Headers(self.headers.clone());
        if !h.has("accept") {
            h.set("Accept", "*/*");
        }
        // a server refuses other sites' requests by it, so another site's
        // request that may change something says who asks, CORS or not
        if self.cross && self.mode == Mode::Cors {
            h.set("Origin", &self.origin);
        } else if self.cross && !matches!(self.method.as_str(), "GET" | "HEAD") {
            let down = self.page.url.is_potentially_trustworthy()
                && !self.url.is_potentially_trustworthy();
            h.set("Origin", if down { "null" } else { &self.origin });
        }
        r.headers = h;
        r
    }

    /// The answer to the request [`Step::Send`] asked for.
    pub fn on_response(&mut self, result: Result<Response, NetError>) -> Step {
        let resp = match result {
            Ok(r) => r,
            // the script asks again after a while (EventSource)
            Err(_) if self.own_headers => {
                let mut r = FetchResponse::empty(&self.url);
                r.kind = "error";
                return Step::Done(Box::new(Ok(r)));
            }
            Err(e) => return fail(format!("{} {}: {}", self.method, self.url, e.message)),
        };
        if self.stage == Stage::Preflight {
            let names = cors::unsafe_header_names(&self.headers);
            if let Err(e) = cors::preflight_check(
                &resp,
                &self.origin,
                self.with_credentials(),
                &self.method,
                &names,
            ) {
                return fail(e);
            }
            self.stage = Stage::Main;
            return Step::Send(Box::new(self.request()));
        }
        // every cross-origin response must opt in, redirects included
        if self.cross && self.mode == Mode::Cors {
            if let Err(e) = cors::cors_check(&resp, &self.origin, self.with_credentials()) {
                return fail(e);
            }
        }
        let location = resp.headers.get("location").map(str::to_string);
        if let (true, Some(loc)) = (matches!(resp.status, 301 | 302 | 303 | 307 | 308), location) {
            return self.redirected_to(resp.status, &loc);
        }
        if resp.body.len() > MAX_BODY {
            return fail(format!("{}: the response is too large", self.url));
        }
        Step::Done(Box::new(Ok(self.finish(resp))))
    }

    fn redirected_to(&mut self, status: u16, location: &str) -> Step {
        match self.redirect {
            Redirect::Error => fail(format!(
                "{} was redirected, but the request's redirect mode is \"error\".",
                self.url
            )),
            Redirect::Manual => Step::Done(Box::new(Ok(FetchResponse::empty(&self.url)))),
            Redirect::Follow => {
                if self.hops >= MAX_REDIRECTS {
                    return fail(format!("{}: too many redirects", self.url));
                }
                let Ok(next) = self.url.join(location) else {
                    return fail(format!("{}: bad redirect location {location:?}", self.url));
                };
                // Fetch: a redirect to any other scheme is a network error
                if !matches!(next.scheme.as_str(), "http" | "https") {
                    return fail(format!(
                        "{} was redirected to {next}, which is not an HTTP(S) URL",
                        self.url
                    ));
                }
                self.hops += 1;
                let becomes_get = (matches!(status, 301 | 302) && self.method == "POST")
                    || (status == 303 && !matches!(self.method.as_str(), "GET" | "HEAD"));
                if becomes_get {
                    self.method = "GET".into();
                    self.body.clear();
                    self.headers
                        .retain(|(k, _)| !k.to_ascii_lowercase().starts_with("content-"));
                }
                if next.origin() != self.url.origin() {
                    self.headers
                        .retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
                }
                self.url = next;
                self.hop()
            }
        }
    }

    fn finish(&self, resp: Response) -> FetchResponse {
        if self.cross && self.mode == Mode::NoCors {
            // the script learns nothing, not even whether it worked
            return FetchResponse {
                url: String::new(),
                status: 0,
                status_text: String::new(),
                headers: Vec::new(),
                body: Vec::new(),
                redirected: false,
                kind: "opaque",
            };
        }
        FetchResponse {
            headers: cors::exposed_response_headers(&resp, self.cross, self.with_credentials()),
            url: resp.url.without_fragment().to_string(),
            status: resp.status,
            status_text: resp.status_text,
            body: resp.body,
            redirected: self.hops > 0,
            kind: if self.cross { "cors" } else { "basic" },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn spec(method: &str, url: &str, headers: &[(&str, &str)]) -> FetchSpec {
        FetchSpec {
            what: Use::Connect,
            csp: Csp::default(),
            method: method.into(),
            url: u(url),
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: Vec::new(),
            mode: Mode::Cors,
            credentials: Credentials::SameOrigin,
            redirect: Redirect::Follow,
            cache: CacheMode::Default,
            own_headers: false,
        }
    }

    fn resp(url: &str, status: u16, headers: &[(&str, &str)]) -> Result<Response, NetError> {
        Ok(Response {
            url: u(url),
            status,
            status_text: "X".into(),
            headers: Headers(
                headers
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            ),
            body: b"body".to_vec(),
            redirected: false,
            space: cs_net::Space::Public,
        })
    }

    fn sent(step: Step) -> Request {
        match step {
            Step::Send(r) => *r,
            Step::Done(r) => panic!("finished early: {r:?}"),
        }
    }

    fn done(step: Step) -> FetchOutcome {
        match step {
            Step::Done(r) => *r,
            Step::Send(r) => panic!("sent {} {} instead of finishing", r.method, r.url),
        }
    }

    const PAGE: &str = "https://a.example/app/index.html";
    const ACAO: (&str, &str) = ("Access-Control-Allow-Origin", "https://a.example");

    #[test]
    fn same_origin_requests_are_plain() {
        let page = Origin::of(&u(PAGE));
        let s = spec(
            "post",
            "https://a.example/api",
            &[
                ("X-Token", "t"),
                ("Cookie", "evil=1"),
                ("User-Agent", "Fake"),
            ],
        );
        let (mut plan, step) = FetchPlan::start(s, &page);
        let req = sent(step);
        assert_eq!(req.method, "POST");
        assert!(!req.follow_redirects && req.cookies_allowed());
        assert_eq!(req.headers.get("x-token"), Some("t"));
        // forbidden headers are dropped, no Origin for our own origin
        assert!(!req.headers.has("cookie") && !req.headers.has("user-agent"));
        assert!(!req.headers.has("origin"));
        let r = done(plan.on_response(resp(
            "https://a.example/api",
            201,
            &[("Set-Cookie", "s=1"), ("X-Any", "v")],
        )))
        .unwrap();
        assert_eq!((r.status, r.kind, r.redirected), (201, "basic", false));
        assert_eq!(r.headers, [("x-any".to_string(), "v".to_string())]);
        assert_eq!(r.body, b"body");
    }

    #[test]
    fn simple_cross_origin_requests_need_the_response_to_opt_in() {
        let page = Origin::of(&u(PAGE));
        let (mut plan, step) = FetchPlan::start(spec("GET", "https://b.example/x", &[]), &page);
        let req = sent(step);
        assert_eq!(req.method, "GET");
        assert_eq!(req.headers.get("origin"), Some("https://a.example"));
        assert!(!req.cookies_allowed(), "no cookies cross-origin by default");
        let e = done(plan.on_response(resp("https://b.example/x", 200, &[]))).unwrap_err();
        assert!(e.contains("CORS policy"), "{e}");

        let (mut plan, _) = FetchPlan::start(spec("GET", "https://b.example/x", &[]), &page);
        let r = done(plan.on_response(resp(
            "https://b.example/x",
            200,
            &[ACAO, ("X-Hidden", "h"), ("Content-Type", "text/plain")],
        )))
        .unwrap();
        assert_eq!(r.kind, "cors");
        assert_eq!(
            r.headers,
            [("content-type".to_string(), "text/plain".to_string())]
        );
    }

    #[test]
    fn other_cross_origin_requests_are_preflighted() {
        let page = Origin::of(&u(PAGE));
        let s = || {
            spec(
                "PUT",
                "https://b.example/item",
                &[("X-Token", "t"), ("Content-Type", "application/json")],
            )
        };
        let (mut plan, step) = FetchPlan::start(s(), &page);
        let pre = sent(step);
        assert_eq!(pre.method, "OPTIONS");
        assert_eq!(
            pre.headers.get("access-control-request-method"),
            Some("PUT")
        );
        assert_eq!(
            pre.headers.get("access-control-request-headers"),
            Some("content-type,x-token")
        );
        assert!(!pre.with_cookies && !pre.headers.has("x-token"));
        let allow = [
            ACAO,
            ("Access-Control-Allow-Methods", "PUT"),
            ("Access-Control-Allow-Headers", "content-type, x-token"),
        ];
        let real = sent(plan.on_response(resp("https://b.example/item", 204, &allow)));
        assert_eq!(real.method, "PUT");
        assert_eq!(real.headers.get("x-token"), Some("t"));
        assert!(done(plan.on_response(resp("https://b.example/item", 200, &[ACAO]))).is_ok());

        // the server doesn't allow the header: the real request is never sent
        let (mut plan, _) = FetchPlan::start(s(), &page);
        let refused = [ACAO, ("Access-Control-Allow-Methods", "PUT")];
        let e = done(plan.on_response(resp("https://b.example/item", 204, &refused))).unwrap_err();
        assert!(e.contains("content-type") || e.contains("x-token"), "{e}");
    }

    #[test]
    fn redirects_are_checked_hop_by_hop() {
        let page = Origin::of(&u(PAGE));
        // our own URL redirects to another origin: the custom header needs
        // a preflight there before it is sent
        let s = spec("GET", "https://a.example/go", &[("X-Token", "t")]);
        let (mut plan, step) = FetchPlan::start(s, &page);
        assert!(sent(step).headers.has("x-token"));
        let next = sent(plan.on_response(resp(
            "https://a.example/go",
            302,
            &[("Location", "https://b.example/landed")],
        )));
        assert_eq!(next.method, "OPTIONS");
        assert_eq!(next.url.to_string(), "https://b.example/landed");
        assert!(!next.headers.has("x-token"));

        // a POST redirected with 303 becomes a GET without its body
        let mut s = spec(
            "POST",
            "https://a.example/form",
            &[("Content-Type", "text/plain")],
        );
        s.body = b"data".to_vec();
        let (mut plan, _) = FetchPlan::start(s, &page);
        let next = sent(plan.on_response(resp(
            "https://a.example/form",
            303,
            &[("Location", "/done")],
        )));
        assert_eq!((next.method.as_str(), next.body.len()), ("GET", 0));
        assert!(!next.headers.has("content-type"));
        let r = done(plan.on_response(resp("https://a.example/done", 200, &[]))).unwrap();
        assert!(r.redirected);
        assert_eq!(r.url, "https://a.example/done");

        // a cross-origin redirect response must itself pass CORS
        let (mut plan, _) = FetchPlan::start(spec("GET", "https://b.example/r", &[]), &page);
        let e = done(plan.on_response(resp(
            "https://b.example/r",
            302,
            &[("Location", "https://a.example/back")],
        )))
        .unwrap_err();
        assert!(e.contains("CORS policy"), "{e}");

        // once another origin was involved, coming back doesn't lift the check
        let (mut plan, _) = FetchPlan::start(spec("GET", "https://b.example/r", &[]), &page);
        let back = sent(plan.on_response(resp(
            "https://b.example/r",
            302,
            &[ACAO, ("Location", "https://a.example/back")],
        )));
        assert_eq!(back.headers.get("origin"), Some("https://a.example"));
        assert!(done(plan.on_response(resp("https://a.example/back", 200, &[]))).is_err());
    }

    #[test]
    fn redirect_modes_and_limits() {
        let page = Origin::of(&u(PAGE));
        let to = [("Location", "/next")];
        let mut s = spec("GET", "https://a.example/r", &[]);
        s.redirect = Redirect::Error;
        let (mut plan, _) = FetchPlan::start(s, &page);
        assert!(done(plan.on_response(resp("https://a.example/r", 301, &to))).is_err());

        let mut s = spec("GET", "https://a.example/r", &[]);
        s.redirect = Redirect::Manual;
        let (mut plan, _) = FetchPlan::start(s, &page);
        let r = done(plan.on_response(resp("https://a.example/r", 301, &to))).unwrap();
        assert_eq!((r.status, r.kind), (0, "opaqueredirect"));

        let (mut plan, _) = FetchPlan::start(spec("GET", "https://a.example/r", &[]), &page);
        for _ in 0..MAX_REDIRECTS {
            sent(plan.on_response(resp("https://a.example/r", 307, &to)));
        }
        let e = done(plan.on_response(resp("https://a.example/r", 307, &to))).unwrap_err();
        assert!(e.contains("too many redirects"), "{e}");

        // Authorization doesn't follow a redirect to another origin
        let s = spec(
            "GET",
            "https://a.example/r",
            &[("Authorization", "Bearer x")],
        );
        let (mut plan, _) = FetchPlan::start(s, &page);
        let next = sent(plan.on_response(resp(
            "https://a.example/r",
            307,
            &[("Location", "https://b.example/")],
        )));
        assert_eq!(next.method, "GET", "nothing unsafe left, so no preflight");
        assert!(!next.headers.has("authorization"));
    }

    #[test]
    fn redirects_lead_to_http_only() {
        // Fetch: a redirect to anything but http(s) is a network error, even
        // to a scheme that could be fetched directly (data:)
        let page = Origin::of(&u(PAGE));
        for loc in [
            "data:text/plain,hi",
            "file:///etc/hostname",
            "about:blank",
            "javascript:1",
            "ftp://a.example/",
        ] {
            let s = spec("GET", "https://a.example/r", &[]);
            let (mut plan, _) = FetchPlan::start(s, &page);
            let step = plan.on_response(resp("https://a.example/r", 302, &[("Location", loc)]));
            let e = done(step).unwrap_err();
            assert!(e.contains("not an HTTP"), "{loc}: {e}");
        }
    }

    #[test]
    fn a_post_to_another_site_says_who_asks_without_cors_too() {
        let page = Origin::of(&u(PAGE));
        let mut s = spec("POST", "https://b.example/x", &[]);
        s.mode = Mode::NoCors;
        let (_, step) = FetchPlan::start(s, &page);
        assert_eq!(sent(step).headers.get("origin"), Some("https://a.example"));
    }

    #[test]
    fn modes_and_credentials() {
        let page = Origin::of(&u(PAGE));
        let mut s = spec("GET", "https://b.example/x", &[]);
        s.mode = Mode::SameOrigin;
        let (_, step) = FetchPlan::start(s, &page);
        assert!(done(step).unwrap_err().contains("same-origin"));

        // no-cors: sent, but the script sees nothing
        let mut s = spec("GET", "https://b.example/x", &[("X-Token", "t")]);
        s.mode = Mode::NoCors;
        let (mut plan, step) = FetchPlan::start(s, &page);
        let req = sent(step);
        assert!(!req.headers.has("x-token") && !req.headers.has("origin"));
        let r = done(plan.on_response(resp("https://b.example/x", 200, &[]))).unwrap();
        assert_eq!(
            (r.status, r.kind, r.body.len(), r.url.as_str()),
            (0, "opaque", 0, "")
        );
        let mut s = spec("DELETE", "https://b.example/x", &[]);
        s.mode = Mode::NoCors;
        assert!(done(FetchPlan::start(s, &page).1).is_err());

        // credentials: include sends cookies and needs an exact, explicit yes
        let include = || {
            let mut s = spec("GET", "https://b.example/x", &[]);
            s.credentials = Credentials::Include;
            s
        };
        let (mut plan, step) = FetchPlan::start(include(), &page);
        assert!(sent(step).cookies_allowed());
        let star = [("Access-Control-Allow-Origin", "*")];
        assert!(done(plan.on_response(resp("https://b.example/x", 200, &star))).is_err());
        let (mut plan, _) = FetchPlan::start(include(), &page);
        let yes = [ACAO, ("Access-Control-Allow-Credentials", "true")];
        assert!(done(plan.on_response(resp("https://b.example/x", 200, &yes))).is_ok());

        let mut s = spec("GET", "https://a.example/x", &[]);
        s.credentials = Credentials::Omit;
        assert!(!sent(FetchPlan::start(s, &page).1).cookies_allowed());
    }

    #[test]
    fn bad_requests_fail_before_anything_is_sent() {
        let page = Origin::of(&u(PAGE));
        let bad = |s: FetchSpec, page: &Origin| done(FetchPlan::start(s, page).1).unwrap_err();
        assert!(bad(spec("TRACE", "https://a.example/", &[]), &page).contains("unsupported"));
        assert!(bad(spec("GE T", "https://a.example/", &[]), &page).contains("unsupported"));
        let inject = spec("GET", "https://a.example/", &[("X-A", "1\r\nHost: evil")]);
        assert!(bad(inject, &page).contains("Invalid request header"));
        // mixed content, local files, other schemes
        assert!(bad(spec("GET", "http://b.example/", &[]), &page).contains("Mixed Content"));
        assert!(bad(spec("GET", "file:///etc/passwd", &[]), &page).contains("local resource"));
        assert!(bad(spec("GET", "ftp://a.example/", &[]), &page).contains("not supported"));
        let file = Origin {
            reads_files: true,
            ..Origin::of(&u("file:///home/me/site/index.html"))
        };
        assert!(bad(spec("GET", "file:///home/me/other/x", &[]), &file).contains("local resource"));
        let (_, step) = FetchPlan::start(spec("GET", "file:///home/me/site/data.json", &[]), &file);
        assert_eq!(sent(step).url.path, "/home/me/site/data.json");
        // a network failure names the request
        let (mut plan, _) = FetchPlan::start(spec("GET", "https://a.example/x", &[]), &page);
        let e = done(plan.on_response(Err(NetError::new(
            cs_net::http::ErrorKind::Connect,
            "refused",
        ))))
        .unwrap_err();
        assert!(
            e.contains("https://a.example/x") && e.contains("refused"),
            "{e}"
        );
    }

    /// Matrix gap G6: a response over the 64 MiB body limit fails the
    /// request; one at the limit is delivered.
    #[test]
    fn responses_over_the_body_limit_fail() {
        let page = Origin::of(&u(PAGE));
        let sized = |n: usize| {
            resp("https://a.example/big", 200, &[]).map(|mut r| {
                r.body = vec![b'x'; n];
                r
            })
        };
        let (mut plan, _) = FetchPlan::start(spec("GET", "https://a.example/big", &[]), &page);
        let e = done(plan.on_response(sized(MAX_BODY + 1))).unwrap_err();
        assert!(e.contains("too large"), "{e}");
        let (mut plan, _) = FetchPlan::start(spec("GET", "https://a.example/big", &[]), &page);
        let ok = done(plan.on_response(sized(MAX_BODY))).unwrap();
        assert_eq!(ok.body.len(), MAX_BODY);
    }
}
