//! The bytes of a media file, for `cs-player`: requests with byte ranges
//! that follow the page's rules (mixed content, CORS, cookies, redirects),
//! and local files, which are read in pieces.

use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use cs_net::cache::CacheMode;
use cs_net::http::{Client, Headers, Response};
use cs_net::stream::{Body, Cancel};
use cs_net::url::Url;
use cs_player::{Loader, Opened, Stream};

use crate::csp::{Csp, Use};
use crate::fetch::{Credentials, FetchPlan, FetchSpec, Mode, Redirect, Step};
use crate::origin::Origin;

/// Bytes read from a local file at a time.
const PIECE: usize = 64 << 10;

/// What the element that plays the file knows of its loading.
#[derive(Clone, Default)]
pub(super) struct Link {
    /// Ends the request under way, and any after it.
    pub cancel: Cancel,
    /// Some of the bytes are from an origin that didn't allow the page to
    /// read them: no canvas may give the pictures away.
    pub tainted: Arc<AtomicBool>,
}

pub(super) struct Load {
    pub client: Arc<Client>,
    pub page: Origin,
    pub csp: Csp,
    pub url: Url,
    /// `crossorigin`: ask for permission, with cookies or without.
    pub cors: Option<Credentials>,
    pub link: Link,
}

impl Load {
    fn spec(&self) -> FetchSpec {
        FetchSpec {
            what: Use::Media,
            csp: self.csp.clone(),
            own_headers: true,
            method: "GET".into(),
            url: self.url.clone(),
            headers: vec![(
                "Accept".into(),
                "video/webm,video/ogg,audio/ogg,audio/*;q=0.9,video/*;q=0.8,*/*;q=0.5".into(),
            )],
            body: Vec::new(),
            mode: match self.cors {
                Some(_) => Mode::Cors,
                None => Mode::NoCors,
            },
            credentials: self.cors.unwrap_or(Credentials::Include),
            redirect: Redirect::Follow,
            cache: CacheMode::NoStore,
        }
    }

    fn local(&self, from: u64) -> Result<Opened, String> {
        // (a page may read what is in the file only as a picture it shows)
        self.link.tainted.store(true, Ordering::Relaxed);
        let path = self.url.to_file_path().ok_or("not a file")?;
        // (looked at first: opening a pipe would wait for its writer)
        let meta = std::fs::metadata(&path).map_err(|e| e.to_string())?;
        if !meta.is_file() {
            return Err("not a file".into());
        }
        let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        file.seek(SeekFrom::Start(from))
            .map_err(|e| e.to_string())?;
        Ok(Opened {
            start: from,
            size: Some(meta.len()),
            stream: Box::new(Local(file)),
        })
    }
}

impl Loader for Load {
    fn open(&mut self, from: u64) -> Result<Opened, String> {
        if self.url.scheme == "file" {
            crate::cors::may_load(&self.page, &self.url)?;
            self.csp.allows(Use::Media, &self.page, &self.url, false)?;
            return self.local(from);
        }
        let (mut plan, mut step) = FetchPlan::start(self.spec(), &self.page);
        let mut last: Option<(Response, Body)> = None;
        loop {
            match step {
                Step::Send(mut req) => {
                    if let Some((_, body)) = last.take() {
                        body.discard();
                    }
                    // Set here because the plan drops `Range` in no-cors
                    // mode, for scripts. A simple range needs no preflight.
                    if req.method == "GET" {
                        req.headers.set("Range", &format!("bytes={from}-"));
                        req.headers.set("Accept-Encoding", "identity");
                    }
                    let (head, body) = self
                        .client
                        .open(&req, &self.link.cancel)
                        .map_err(|e| e.message)?;
                    step = plan.on_response(Ok(head.clone()));
                    last = Some((head, body));
                }
                Step::Done(outcome) => {
                    let kind = outcome.map(|r| r.kind)?;
                    let (head, body) = last.ok_or("no response")?;
                    if !matches!(head.status, 200 | 206) {
                        return Err(format!(
                            "the server responded with a status of {} ({})",
                            head.status, head.status_text
                        ));
                    }
                    if kind == "opaque" {
                        self.link.tainted.store(true, Ordering::Relaxed);
                    }
                    let (start, size) = extent(head.status, &head.headers);
                    if start > from {
                        return Err("the server sent another part of the file".into());
                    }
                    return Ok(Opened {
                        start,
                        size,
                        stream: Box::new(Remote(body)),
                    });
                }
            }
        }
    }
}

/// Where the bytes of a response start in the file, and how large that is.
fn extent(status: u16, h: &Headers) -> (u64, Option<u64>) {
    if status == 206 {
        // "bytes 100-199/2000", the size may be "*"
        let range = h.get("content-range").unwrap_or("");
        let range = range.trim().strip_prefix("bytes").unwrap_or("").trim();
        let (part, size) = range.split_once('/').unwrap_or((range, ""));
        let start = part.split('-').next().unwrap_or("").trim().parse();
        return (start.unwrap_or(0), size.trim().parse().ok());
    }
    let coded = h
        .get("content-encoding")
        .is_some_and(|c| !c.trim().is_empty() && !c.trim().eq_ignore_ascii_case("identity"));
    let length = h.get("content-length").and_then(|l| l.trim().parse().ok());
    (0, length.filter(|_| !coded))
}

struct Remote(Body);

impl Stream for Remote {
    fn read(&mut self) -> Result<Option<Vec<u8>>, String> {
        self.0.read().map_err(|e| e.message)
    }
}

struct Local(std::fs::File);

impl Stream for Local {
    fn read(&mut self) -> Result<Option<Vec<u8>>, String> {
        let mut buf = vec![0; PIECE];
        let n = self.0.read(&mut buf).map_err(|e| e.to_string())?;
        buf.truncate(n);
        Ok((n > 0).then_some(buf))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_extent_of_a_response() {
        let h = |v: &[(&str, &str)]| {
            Headers(
                v.iter()
                    .map(|(a, b)| (a.to_string(), b.to_string()))
                    .collect(),
            )
        };
        let range = |r: &str| extent(206, &h(&[("content-range", r), ("content-length", "5")]));
        assert_eq!(range("bytes 100-199/2000"), (100, Some(2000)));
        assert_eq!(range("bytes 7-/*"), (7, None));
        assert_eq!(range("nonsense"), (0, None));
        assert_eq!(extent(200, &h(&[("content-length", "5")])), (0, Some(5)));
        let zipped = h(&[("content-length", "5"), ("content-encoding", "gzip")]);
        assert_eq!(extent(200, &zipped), (0, None));
        assert_eq!(extent(200, &h(&[])), (0, None));
    }
}
