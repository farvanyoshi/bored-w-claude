//! # cs-net — networking for the native engine, written from scratch
//!
//! * [`url`]: WHATWG-style URL parsing/resolution, percent-encoding, IDNA
//! * [`http`]: HTTP client (HTTP/1.1 with a keep-alive pool, HTTP/2, content
//!   codings, redirects, cookies, CONNECT proxies) plus data:/file:/about:
//!   loading
//! * [`hpack`]: HTTP/2's header compression
//! * [`cache`]: the HTTP cache (in memory)
//! * [`cookies`]: cookie jar (RFC 6265bis subset), saved between runs
//! * [`psl`]: which part of a host name belongs to one owner
//! * [`hsts`]: hosts to be spoken to over https only
//! * [`site`]: which URLs belong to one site (`SameSite` cookies)
//! * [`charset`]: UTF-8 / UTF-16 / windows-1252 / ISO-8859-15 decoding and
//!   sniffing
//! * [`fetch`]: background worker pool
//! * [`space`]: the internet, the local network and this computer kept apart
//! * [`stream`]: responses whose body is read as it arrives
//! * [`ws`]: WebSocket connections
//! * [`blob`]: what `blob:` URLs stand for
//! * [`download`]: naming and writing downloaded files
//! * [`host`]: asking the system for connections and files
//!
//! TLS is the one part delegated to a library (`rustls`); root
//! certificates are loaded from the system bundle by [`tls`].

pub mod auth;
pub mod blob;
pub mod cache;
pub mod charset;
pub mod cookies;
pub mod data;
pub mod download;
mod duplex;
pub mod fetch;
mod h2;
pub mod host;
pub mod hpack;
pub mod hsts;
pub mod http;
pub mod mime;
pub mod proxy;
pub mod psl;
pub mod site;
pub mod space;
pub mod stream;
pub mod tls;
pub mod url;
pub mod ws;

pub use cache::CacheMode;
pub use http::{Client, Headers, NetError, Request, Response};
pub use space::Space;
pub use url::Url;

/// Lock `m` even if a thread panicked while it held the lock. What these
/// locks guard (queues, the cookie jar, the connection pool) stays usable
/// after a panic; refusing it would turn one failed request into a dead
/// network.
pub fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What a caught panic said, for an error message.
pub fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic".into())
}
