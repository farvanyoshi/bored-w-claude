# cs-net: networking for the native engine

Written from scratch. TLS is the one part delegated to a library
(`rustls`); root certificates come from the system PEM bundle, read with
our own parser.

| File | Contents |
|---|---|
| `src/url.rs` | WHATWG-style URL parsing and joining (IPv4 and IPv6 hosts parsed and written as the URL Standard says), percent-encoding, IDNA (punycode only, without the UTS #46 mapping), `origin()`, `is_loopback_host`, `is_potentially_trustworthy` |
| `src/http.rs` | `Request`/`Response`/`Headers`; `Client::fetch` (HTTP/2 where TLS negotiates it, else an HTTP/1.1 keep-alive pool; chunked, gzip/deflate, and Brotli/Zstandard over https; redirects to http(s) only, cookies, CONNECT proxies, `data:`/`file:`/`about:`); `referrer_for` (the default Referer policy); `DEFAULT_USER_AGENT`; `mime_from_path` |
| `src/host.rs` | `Host`: where connections, `file:` pages and downloads come from. By itself this process opens them (`Direct`); in a page process `cs-remote` asks for them. Code that opens one goes through `host()` |
| `src/stream.rs` | `Client::open`: a response whose `Body` is read piece by piece, and which a `Cancel` ends from another thread |
| `src/blob.rs` | the bytes behind `blob:` URLs (`Client::blobs`) |
| `src/h2.rs` | HTTP/2 (RFC 9113): a connection shared by all requests to a server, with a reading thread of its own; flow control both ways |
| `src/ws.rs` | WebSocket (RFC 6455, no extensions): `Client::websocket` shakes hands; a thread per connection writes, the caller reads |
| `src/duplex.rs` | a plain or TLS connection that one thread reads while another writes (for `h2.rs` and `ws.rs`) |
| `src/hpack.rs` | HTTP/2 header compression (RFC 7541) |
| `src/cache.rs` | the HTTP cache (RFC 9111), in memory: freshness, revalidation, `Vary`, and `CacheMode` (Fetch's `Request.cache`) |
| `src/cookies.rs` | cookie jar (RFC 6265 subset; `HttpOnly` hidden from scripts; no public-suffix list) |
| `src/auth.rs` | HTTP Basic sign-in: the server's challenge, and what the user answered, kept in memory by origin, realm and directory |
| `src/mime.rs` | the type of a response from its `Content-Type` headers |
| `src/charset.rs` | UTF-8, UTF-16, windows-1252 and ISO-8859-15 decoding and HTML charset sniffing (BOM, `Content-Type`, a simplified `<meta charset>` prescan) |
| `src/data.rs` | `data:` URLs |
| `src/proxy.rs` | `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY`/`NO_PROXY` |
| `src/tls.rs` | rustls client config with the system roots (`SSL_CERT_FILE`, if set, is read instead) |
| `src/fetch.rs` | `Fetcher`: a pool of worker threads, started as needed and ended when idle (`submit(Request) -> id`, `take_results()`), used by cs-native tabs; a panic in a job becomes an error for that job |
| `examples/fetch.rs` | `cargo run -p cs-net --example fetch URL` |
| `tests/server.rs` | local HTTP server tests, including hostile servers and a seeded campaign of mutated responses (`HTTP_ROUNDS=n` for more than the default 60 per seed); live HTTPS-through-proxy test gated by `CELLSURF_NET_TESTS=1` |
| `tests/h2.rs` | HTTP/2 against scripted servers: multiplexing, windows, connections going away, some 40 attacks, a seeded campaign (also `HTTP_ROUNDS`), and negotiation over TLS (needs `openssl`) |
| `tests/ws.rs` | WebSocket against scripted servers: handshakes, fragments, broken frames, endings, TLS (needs `openssl`) |
| `tests/cache.rs` | the cache, content codings, and HTTP/1.1 connection limits and retries |
| `tests/corrupt.rs` | seeded mutations of `data:` URLs, IP-address hosts and text in every encoding: an error or a result, never a panic (300 rounds per seed; `CORRUPT_ROUNDS=n` for more) |

**Requests and cookies.**
- `Request.with_cookies` turns cookies on.
- `Request.cookie_origin` restricts them to one origin, even across
  redirects. That is fetch's `credentials: "same-origin"`, used by
  cs-native's CORS code.

**Sign-in.** `Client::logins` adds `Authorization` to requests for the origin
and directory the user signed in to, under the rules of cookies (never for a
page of another site). Digest and other schemes are not supported.

**Certificates.** A refused certificate is `ErrorKind::Certificate` with the
reason. There is no way to go on without a valid one.

**Cache.** Entries are keyed by URL, by the page's origin
(`Request.partition`), and by whether cookies were allowed, so one site
can't time what another loaded. It is lost when the browser exits.

**Repeating requests.** A request lost with a reused connection is sent
again on a new one if its method is safe to repeat, or if the server
can't have acted on it (HTTP/2 says so; HTTP/1.1: the connection closed
before any answer). A POST that timed out is never repeated.

**Limits.**
- Cache: 64 MiB in all, 16 MiB per response; the least recently used go
  first.
- HTTP/1.1: six connections per server. HTTP/2: 100 requests at once,
  4 MiB of window per stream and 16 MiB per connection.
- HTTP/2 connections are closed after 10,000 frames in a row that bring no
  request forward, 64 CONTINUATION frames for one header block, or 1 MiB
  of replies the server doesn't read.
- WebSocket: one handshake at a time per server; the caller sets the
  largest message; one answer to a ping waits at most; 10 s for the
  server's goodbye.
- At most four content codings on one response.
- Response bodies: 256 MiB (`Client::max_body`), checked without overflow;
  compressed bodies are inflated up to the same limit.
- Response heads: 128 KiB. Lines of a chunked body (chunk sizes,
  trailers): 8 KiB. At most 32 interim (`1xx`) responses before the final
  one. 30 s per read.
- `file:` reads regular files (and directories) only, up to the body
  limit, so a device or a named pipe can't block a worker.
- Cookies: lifetimes capped at 400 days, at most 4,096 bytes per cookie,
  180 per domain and 3,000 in all (the oldest go first). Names and values
  with control characters are ignored, and a cookie set by an IP address
  is sent to that address only.

**Policy.**
- The User-Agent is honest and must stay that way; don't try to get past
  sites' bot checks.
- Never skip TLS verification.

**Tests:** `cargo test -p cs-net`.
