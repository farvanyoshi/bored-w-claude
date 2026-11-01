//! # cs-net — networking for the native engine, written from scratch
//!
//! * [`url`]: WHATWG-style URL parsing/resolution, percent-encoding, IDNA
//! * [`http`]: HTTP/1.1 client (keep-alive pool, chunked, gzip/deflate,
//!   redirects, cookies, CONNECT proxies) plus data:/file:/about: loading
//! * [`cookies`]: cookie jar (RFC 6265 subset)
//! * [`charset`]: UTF-8 / UTF-16 / windows-1252 decoding and sniffing
//! * [`fetch`]: background worker pool
//!
//! TLS is the one part delegated to a library (`rustls`); root
//! certificates are loaded from the system bundle by [`tls`].

pub mod charset;
pub mod cookies;
pub mod data;
pub mod fetch;
pub mod http;
pub mod proxy;
pub mod tls;
pub mod url;

pub use http::{Client, Headers, NetError, Request, Response};
pub use url::Url;
