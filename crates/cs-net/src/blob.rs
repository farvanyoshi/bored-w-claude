//! The blob URL store (File API): `URL.createObjectURL` puts bytes under an
//! unguessable `blob:` URL, and [`crate::Client`] loads them from there like
//! any other resource.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::http::{ErrorKind, Headers, NetError, Response};
use crate::space::Space;
use crate::url::Url;

/// How long a revoked URL still loads what was asked for before
/// (`link.click(); URL.revokeObjectURL(link.href)`).
const GRACE: Duration = Duration::from_secs(10);

struct Entry {
    bytes: Arc<Vec<u8>>,
    mime: String,
    revoked: Option<Instant>,
}

impl Entry {
    fn over(&self) -> bool {
        self.revoked.is_some_and(|t| t.elapsed() > GRACE)
    }
}

/// Shared by every page of a [`crate::Client`]; pages remove their own
/// entries when they end.
#[derive(Default)]
pub struct Blobs(Mutex<HashMap<String, Entry>>);

impl Blobs {
    pub fn insert(&self, url: String, bytes: Vec<u8>, mime: String) {
        let mut map = crate::lock(&self.0);
        map.retain(|_, e| !e.over());
        let entry = Entry {
            bytes: Arc::new(bytes),
            mime,
            revoked: None,
        };
        map.insert(url, entry);
    }

    pub fn remove(&self, url: &str) {
        crate::lock(&self.0).remove(url);
    }

    /// No new use of `url` from now on.
    pub fn revoke(&self, url: &str) {
        let mut map = crate::lock(&self.0);
        map.retain(|_, e| !e.over());
        if let Some(e) = map.get_mut(url) {
            e.revoked = Some(Instant::now());
        }
    }

    /// May `url` be used (it exists and wasn't revoked)?
    pub fn is_live(&self, url: &Url) -> bool {
        crate::lock(&self.0)
            .get(&url.without_fragment().to_string())
            .is_some_and(|e| e.revoked.is_none())
    }

    pub(crate) fn load(&self, url: &Url) -> Result<Response, NetError> {
        let gone = || NetError::new(ErrorKind::NotFound, format!("{url}: no such blob"));
        let (bytes, mime) = crate::lock(&self.0)
            .get(&url.without_fragment().to_string())
            .filter(|e| !e.over())
            .map(|e| (e.bytes.clone(), e.mime.clone()))
            .ok_or_else(gone)?;
        let mut headers = Headers(vec![("content-length".into(), bytes.len().to_string())]);
        if !mime.is_empty() {
            headers.0.push(("content-type".into(), mime));
        }
        Ok(Response {
            url: url.clone(),
            status: 200,
            status_text: "OK".into(),
            headers,
            body: bytes.to_vec(),
            redirected: false,
            space: Space::Public,
        })
    }
}
