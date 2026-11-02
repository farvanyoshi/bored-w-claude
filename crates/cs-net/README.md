# cs-net: networking for the native engine

Written from scratch. TLS is the one part delegated to a library
(`rustls`); root certificates come from the system PEM bundle, read with
our own parser.

| File | Contents |
|---|---|
| `src/url.rs` | WHATWG-style URL parsing and joining, percent-encoding, IDNA, `origin()` |
| `src/http.rs` | `Request`/`Response`/`Headers`; `Client::fetch` (HTTP/1.1 keep-alive pool, chunked, gzip/deflate, redirects, cookies, CONNECT proxies, `data:`/`file:`/`about:`); `DEFAULT_USER_AGENT`; `mime_from_path` |
| `src/cookies.rs` | cookie jar (RFC 6265 subset; `HttpOnly` hidden from scripts) |
| `src/charset.rs` | UTF-8/UTF-16/windows-1252 decoding and HTML charset sniffing |
| `src/data.rs` | `data:` URLs |
| `src/proxy.rs` | `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY`/`NO_PROXY` |
| `src/tls.rs` | rustls client config with the system roots |
| `src/fetch.rs` | `Fetcher`: a worker-thread pool (`submit(Request) -> id`, `take_results()`), used by cs-native tabs |
| `examples/fetch.rs` | `cargo run -p cs-net --example fetch URL` |
| `tests/server.rs` | local HTTP server tests; live HTTPS-through-proxy test gated by `CELLSURF_NET_TESTS=1` |

**Requests and cookies.**
- `Request.with_cookies` turns cookies on.
- `Request.cookie_origin` restricts them to one origin, even across
  redirects. That is fetch's `credentials: "same-origin"`, used by
  cs-native's CORS code.

**Policy.**
- The User-Agent is honest and must stay that way; don't try to get past
  sites' bot checks.
- Never skip TLS verification.

**Formatting:** this crate is not rustfmt-formatted. Don't run `cargo fmt`
on it as part of a feature change.

**Tests:** `cargo test -p cs-net`.
