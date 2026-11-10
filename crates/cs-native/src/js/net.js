// fetch, Headers, Request and Response for the native engine. Compiled
// together with dom.js (see `dom_code` in mod.rs), which calls
// `installNet` once per page with the primitives `N`, the global `G` and
// the dom.js internals it needs (`D`). Pages can reach neither.
//
// The rules of the web (same-origin policy, CORS, preflights, redirects,
// which headers a script may set or read) are enforced in Rust
// (crates/cs-native/src/fetch.rs and cors.rs), never here: this file only
// shapes the API. Bodies travel as "binary strings", one UTF-16 unit per
// byte, because kelp has no ArrayBuffer.

function installNet(N, G, D) {
  "use strict";
  const { I, hidden, define, domError, URL, URLSearchParams } = D;

  // ---------------------------------------------------------- Headers

  const TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
  // headers the browser controls (the engine drops them too)
  const FORBIDDEN = new Set([
    "accept-charset", "accept-encoding", "access-control-request-headers", "access-control-request-method", "connection",
    "content-length", "cookie", "cookie2", "date", "dnt", "expect", "host", "keep-alive", "origin", "referer", "set-cookie",
    "te", "trailer", "transfer-encoding", "upgrade", "user-agent", "via",
  ]);
  const forbiddenName = (n) => FORBIDDEN.has(n) || n.startsWith("proxy-") || n.startsWith("sec-");
  const headerName = (name) => {
    name = String(name);
    if (!TOKEN.test(name)) throw new TypeError("Invalid header name: '" + name + "'");
    return name.toLowerCase();
  };
  const headerValue = (v) => {
    v = String(v).replace(/^[\t\n\r ]+|[\t\n\r ]+$/g, "");
    if (/[\u0000\r\n]/.test(v)) throw new TypeError("Invalid header value");
    return v;
  };
  // may `name` be changed? (throws for immutable headers)
  const writable = (s, name) => {
    if (s.guard === "immutable") throw new TypeError("Headers are immutable");
    return !(s.guard === "request" && forbiddenName(name));
  };
  const appendHeader = (h, name, value) => {
    name = headerName(name);
    value = headerValue(value);
    if (writable(h[I], name)) h[I].list.push([name, value]);
  };
  const fillHeaders = (h, init) => {
    if (init instanceof Headers) {
      for (const [k, v] of init[I].list) appendHeader(h, k, v);
    } else if (typeof init === "object" && typeof init[Symbol.iterator] === "function") {
      for (const pair of init) {
        const p = [...pair];
        if (p.length !== 2) throw new TypeError("Failed to construct 'Headers': Invalid value");
        appendHeader(h, p[0], p[1]);
      }
    } else if (typeof init === "object") {
      for (const k of Object.keys(init)) appendHeader(h, k, init[k]);
    } else {
      throw new TypeError("Failed to construct 'Headers': The provided value is not of type '(record or sequence)'.");
    }
  };
  // sorted by name, values of one name joined (Set-Cookie stays separate)
  const sortedHeaders = (h) => {
    const names = [...new Set(h[I].list.map((x) => x[0]))].sort();
    const out = [];
    for (const n of names) {
      const values = h[I].list.filter((x) => x[0] === n).map((x) => x[1]);
      if (n === "set-cookie") for (const v of values) out.push([n, v]);
      else out.push([n, values.join(", ")]);
    }
    return out;
  };

  class Headers {
    constructor(init) {
      hidden(this, I, { list: [], guard: "none" });
      if (init !== undefined && init !== null) fillHeaders(this, init);
    }
    append(name, value) { appendHeader(this, name, value); }
    delete(name) {
      name = headerName(name);
      const s = this[I];
      if (writable(s, name)) s.list = s.list.filter((h) => h[0] !== name);
    }
    get(name) {
      name = headerName(name);
      const values = this[I].list.filter((h) => h[0] === name).map((h) => h[1]);
      return values.length ? values.join(", ") : null;
    }
    getSetCookie() { return this[I].list.filter((h) => h[0] === "set-cookie").map((h) => h[1]); }
    has(name) {
      name = headerName(name);
      return this[I].list.some((h) => h[0] === name);
    }
    set(name, value) {
      name = headerName(name);
      value = headerValue(value);
      const s = this[I];
      if (!writable(s, name)) return;
      const i = s.list.findIndex((h) => h[0] === name);
      if (i < 0) s.list.push([name, value]);
      else {
        s.list[i][1] = value;
        s.list = s.list.filter((h, j) => j === i || h[0] !== name);
      }
    }
    forEach(cb, thisArg) {
      for (const [k, v] of sortedHeaders(this)) cb.call(thisArg, v, k, this);
    }
    entries() { return sortedHeaders(this)[Symbol.iterator](); }
    keys() { return sortedHeaders(this).map((h) => h[0])[Symbol.iterator](); }
    values() { return sortedHeaders(this).map((h) => h[1])[Symbol.iterator](); }
    [Symbol.iterator]() { return this.entries(); }
  }
  const guarded = (init, guard) => {
    const h = new Headers();
    h[I].guard = guard === "immutable" ? "none" : guard;
    if (init !== undefined && init !== null) fillHeaders(h, init);
    h[I].guard = guard;
    return h;
  };

  // ---------------------------------------------------------- bodies

  // A body is `{ bin, used }`: a binary string or null, read at most once.
  const BODY = Symbol("body");
  // BodyInit -> [binary string or null, default Content-Type or null]
  const extractBody = (body) => {
    if (body === undefined || body === null) return [null, null];
    if (body instanceof URLSearchParams) return [N.utf8Encode(String(body)), "application/x-www-form-urlencoded;charset=UTF-8"];
    return [N.utf8Encode(String(body)), "text/plain;charset=UTF-8"];
  };
  const consume = (o) => {
    const b = o[BODY];
    if (b.used) return Promise.reject(new TypeError("Failed to read the body: body stream already read"));
    if (b.bin !== null) b.used = true;
    return Promise.resolve(b.bin === null ? "" : b.bin);
  };
  const unsupported = (what) => Promise.reject(domError("NotSupportedError", what + " isn't supported by the native engine yet"));
  const bodyMixin = {
    get body() { return null; },
    get bodyUsed() { return this[BODY].used; },
    text() { return consume(this).then((bin) => N.utf8Decode(bin)); },
    json() { return consume(this).then((bin) => JSON.parse(N.utf8Decode(bin))); },
    arrayBuffer() { return unsupported("arrayBuffer() (there is no ArrayBuffer)"); },
    bytes() { return unsupported("bytes() (there is no Uint8Array)"); },
    blob() { return unsupported("blob()"); },
    formData() { return unsupported("formData()"); },
  };

  // ---------------------------------------------------------- Request

  const METHODS = ["DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT", "PATCH"];
  const oneOf = (v, allowed, what) => {
    v = String(v);
    if (!allowed.includes(v)) throw new TypeError("Failed to construct 'Request': The provided value '" + v + "' is not a valid enum value of type " + what + ".");
    return v;
  };

  class Request {
    constructor(input, init) {
      init = init === undefined || init === null ? {} : init;
      let s;
      let body = [null, null];
      if (input instanceof Request) {
        if (input[BODY].used) throw new TypeError("Failed to construct 'Request': Cannot construct a Request with a Request object that has already been used.");
        s = Object.assign({}, input[I]);
        s.headers = guarded(input[I].headers, "request");
        body = [input[BODY].bin, null];
      } else {
        let url;
        try {
          url = new URL(String(input), N.base());
        } catch (e) {
          throw new TypeError("Failed to construct 'Request': Failed to parse URL from " + String(input));
        }
        if (url.username || url.password) throw new TypeError("Failed to construct 'Request': Request cannot be constructed from a URL that includes credentials: " + String(input));
        s = {
          url: url.href, method: "GET", headers: guarded(null, "request"), mode: "cors", credentials: "same-origin", redirect: "follow",
          cache: "default", referrer: "about:client", referrerPolicy: "", integrity: "", keepalive: false, signal: null,
        };
      }
      if (init.method !== undefined) {
        let m = String(init.method);
        if (!TOKEN.test(m)) throw new TypeError("Failed to construct 'Request': '" + m + "' is not a valid HTTP method.");
        const upper = m.toUpperCase();
        if (["CONNECT", "TRACE", "TRACK"].includes(upper)) throw new TypeError("Failed to construct 'Request': '" + m + "' HTTP method is unsupported.");
        if (METHODS.includes(upper)) m = upper;
        s.method = m;
      }
      if (init.mode !== undefined) s.mode = oneOf(init.mode, ["cors", "no-cors", "same-origin"], "RequestMode");
      if (init.credentials !== undefined) s.credentials = oneOf(init.credentials, ["omit", "same-origin", "include"], "RequestCredentials");
      if (init.redirect !== undefined) s.redirect = oneOf(init.redirect, ["follow", "error", "manual"], "RequestRedirect");
      if (init.cache !== undefined) s.cache = String(init.cache);
      if (init.referrer !== undefined) s.referrer = String(init.referrer);
      if (init.referrerPolicy !== undefined) s.referrerPolicy = String(init.referrerPolicy);
      if (init.integrity !== undefined) s.integrity = String(init.integrity);
      if (init.keepalive !== undefined) s.keepalive = !!init.keepalive;
      if (init.signal !== undefined) s.signal = init.signal === null ? null : init.signal;
      if (init.headers !== undefined) s.headers = guarded(init.headers, "request");
      if (init.body !== undefined && init.body !== null) {
        body = extractBody(init.body);
        if (body[1] !== null && !s.headers.has("content-type")) s.headers.append("content-type", body[1]);
      }
      if (body[0] !== null && (s.method === "GET" || s.method === "HEAD")) throw new TypeError("Failed to construct 'Request': Request with GET/HEAD method cannot have body.");
      hidden(this, I, s);
      hidden(this, BODY, { bin: body[0], used: false });
      if (input instanceof Request && body[0] !== null && init.body === undefined) input[BODY].used = true;
    }
    get url() { return this[I].url; }
    get method() { return this[I].method; }
    get headers() { return this[I].headers; }
    get mode() { return this[I].mode; }
    get credentials() { return this[I].credentials; }
    get redirect() { return this[I].redirect; }
    get cache() { return this[I].cache; }
    get referrer() { return this[I].referrer; }
    get referrerPolicy() { return this[I].referrerPolicy; }
    get integrity() { return this[I].integrity; }
    get keepalive() { return this[I].keepalive; }
    get destination() { return ""; }
    get signal() {
      const s = this[I];
      if (!s.signal) s.signal = new G.AbortController().signal;
      return s.signal;
    }
    clone() {
      if (this[BODY].used) throw new TypeError("Failed to execute 'clone' on 'Request': Request body is already used");
      const r = Object.create(Request.prototype);
      hidden(r, I, Object.assign({}, this[I], { headers: guarded(this[I].headers, "request") }));
      hidden(r, BODY, { bin: this[BODY].bin, used: false });
      return r;
    }
  }
  define(Request.prototype, bodyMixin);

  // ---------------------------------------------------------- Response

  const NULL_BODY = [101, 103, 204, 205, 304];
  const makeResponse = (s, bin, headers) => {
    const r = Object.create(Response.prototype);
    hidden(r, I, Object.assign({ type: "default", url: "", redirected: false, status: 200, statusText: "" }, s, { headers }));
    hidden(r, BODY, { bin, used: false });
    return r;
  };

  class Response {
    constructor(body, init) {
      init = init === undefined || init === null ? {} : init;
      const status = init.status === undefined ? 200 : init.status >>> 0;
      if (status < 200 || status > 599) throw new RangeError("Failed to construct 'Response': The status provided (" + init.status + ") is outside the range [200, 599].");
      const statusText = init.statusText === undefined ? "" : String(init.statusText);
      if (/[^\t -~\u0080-ÿ]/.test(statusText)) throw new TypeError("Failed to construct 'Response': Invalid statusText");
      const headers = guarded(init.headers, "none");
      const [bin, type] = extractBody(body);
      if (bin !== null && NULL_BODY.includes(status)) throw new TypeError("Failed to construct 'Response': Response with null body status cannot have body");
      if (type !== null && !headers.has("content-type")) headers.append("content-type", type);
      hidden(this, I, { type: "default", url: "", redirected: false, status, statusText, headers });
      hidden(this, BODY, { bin, used: false });
    }
    static error() {
      return makeResponse({ type: "error", status: 0 }, null, guarded(null, "immutable"));
    }
    static redirect(url, status) {
      status = status === undefined ? 302 : status >>> 0;
      const target = new URL(String(url), N.base()).href;
      if (![301, 302, 303, 307, 308].includes(status)) throw new RangeError("Failed to execute 'redirect' on 'Response': Invalid status code");
      return makeResponse({ status }, null, guarded([["location", target]], "immutable"));
    }
    static json(data, init) {
      const text = JSON.stringify(data);
      if (text === undefined) throw new TypeError("Failed to execute 'json' on 'Response': The data is not JSON serializable");
      const r = new Response(text, init);
      if (!(init && init.headers && new Headers(init.headers).has("content-type"))) r[I].headers.set("content-type", "application/json");
      return r;
    }
    get type() { return this[I].type; }
    get url() { return this[I].url; }
    get redirected() { return this[I].redirected; }
    get status() { return this[I].status; }
    get ok() { return this[I].status >= 200 && this[I].status <= 299; }
    get statusText() { return this[I].statusText; }
    get headers() { return this[I].headers; }
    clone() {
      if (this[BODY].used) throw new TypeError("Failed to execute 'clone' on 'Response': Response body is already used");
      return makeResponse(this[I], this[BODY].bin, guarded(this[I].headers, this[I].headers[I].guard));
    }
  }
  define(Response.prototype, bodyMixin);

  // ---------------------------------------------------------- fetch

  // requests under way: id -> (ok, status, statusText, url, redirected, type, headers, body)
  const pending = new Map();

  // Start the request described by a Request's state; `done` is called
  // once unless it is cancelled. Returns the id.
  const startRequest = (s, bin, done) => {
    const flat = [];
    for (const [k, v] of s.headers[I].list) flat.push(k, v);
    const id = N.fetchStart([s.method, s.url, flat, bin, s.mode, s.credentials, s.redirect]);
    pending.set(id, done);
    return id;
  };
  const cancelRequest = (id) => {
    pending.delete(id);
    N.fetchCancel(id);
  };
  const pairs = (flat) => {
    const out = [];
    for (let i = 0; i + 1 < flat.length; i += 2) out.push([flat[i], flat[i + 1]]);
    return out;
  };

  function fetch(input, init) {
    return new Promise((resolve, reject) => {
      const request = new Request(input, init);
      const s = request[I];
      const signal = s.signal;
      if (signal && signal.aborted) return reject(signal.reason);
      const body = request[BODY];
      let id = 0;
      const onAbort = () => {
        cancelRequest(id);
        reject(signal.reason);
      };
      id = startRequest(s, body.bin, (ok, status, statusText, url, redirected, type, headers, bin) => {
        if (signal) signal.removeEventListener("abort", onAbort);
        if (!ok) return reject(new TypeError("Failed to fetch"));
        const noBody = type === "opaque" || type === "opaqueredirect" || NULL_BODY.includes(status) || s.method === "HEAD";
        resolve(makeResponse({ type, url, redirected, status, statusText }, noBody ? null : bin, guarded(pairs(headers), "immutable")));
      });
      if (body.bin !== null) body.used = true;
      if (signal) signal.addEventListener("abort", onAbort);
    });
  }

  // navigator.sendBeacon: a fire-and-forget POST. Unlike browsers it sends
  // no cookies to other sites.
  function sendBeacon(url, data) {
    try {
      fetch(url, { method: "POST", body: data, mode: "no-cors", keepalive: true }).catch(() => {});
      return true;
    } catch (e) {
      return false;
    }
  }

  return {
    classes: { Headers, Request, Response },
    methods: { fetch },
    sendBeacon,
    hooks: {
      // the engine finished request `id` (the reason for a failure is in
      // the console; scripts don't get it)
      fetchDone(id, ok, status, statusText, url, redirected, type, headers, bin) {
        const done = pending.get(id);
        if (!done) return;
        pending.delete(id);
        done(ok, status, statusText, url, redirected, type, headers, bin);
      },
    },
  };
}
