//! Responses whose body is read as it arrives ([`Client::open`]), and
//! requests that another thread can stop ([`Cancel`]).

use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cs_codec::inflate_stream::{Format, InflateStream};

use crate::h2;
use crate::http::{codings, decode_body, Begun, Client, Conn, ErrorKind, Headers, NetError};
use crate::http::{Request, Response, Store, Wire};

/// How long the head of a streamed response may take (servers hold requests
/// open until they have something to say: long polling).
const HEAD_PATIENCE: Duration = Duration::from_secs(300);
/// Bytes handed out at a time.
const CHUNK: usize = 64 * 1024;

/// Stops the request it was given to, from any thread, also in the middle
/// of a wait for the server.
#[derive(Clone, Default)]
pub struct Cancel(Arc<Mutex<Target>>);

#[derive(Default)]
struct Target {
    canceled: bool,
    stop: Option<Stop>,
}

/// What ends a request.
pub(crate) enum Stop {
    /// Closing its connection.
    Socket(TcpStream),
    /// Resetting its stream.
    Http2(Arc<h2::Connection>, u32),
}

impl Cancel {
    pub fn cancel(&self) {
        let stop = {
            let mut t = crate::lock(&self.0);
            t.canceled = true;
            t.stop.take()
        };
        match stop {
            Some(Stop::Socket(s)) => {
                let _ = s.shutdown(Shutdown::Both);
            }
            Some(Stop::Http2(conn, id)) => conn.cancel(id),
            None => {}
        }
    }

    pub fn is_canceled(&self) -> bool {
        crate::lock(&self.0).canceled
    }

    /// What `cancel` does from now on.
    pub(crate) fn attach(&self, stop: Stop) -> Result<(), NetError> {
        let mut t = crate::lock(&self.0);
        if t.canceled {
            return Err(NetError::new(ErrorKind::Io, "canceled"));
        }
        t.stop = Some(stop);
        Ok(())
    }

    fn detach(&self) {
        crate::lock(&self.0).stop = None;
    }
}

enum Framing {
    /// Bytes left.
    Length(usize),
    /// Bytes left of the current chunk; `true` once there was one.
    Chunked(usize, bool),
    /// Until the server closes the connection.
    Close,
    Done,
}

/// Splits a connection's bytes into the body of one response.
pub(crate) struct Framed {
    framing: Framing,
    keep: bool,
}

impl Framed {
    pub(crate) fn new(req: &Request, status: u16, headers: &Headers, version11: bool) -> Framed {
        let has = |name: &str, what: &str| {
            headers
                .get(name)
                .is_some_and(|v| v.to_ascii_lowercase().contains(what))
        };
        let length = headers.get("content-length");
        let framing = if req.method == "HEAD" || matches!(status, 204 | 304) {
            Framing::Done
        } else if has("transfer-encoding", "chunked") {
            Framing::Chunked(0, false)
        } else if let Some(n) = length.and_then(|v| v.trim().parse().ok()) {
            Framing::Length(n)
        } else {
            Framing::Close
        };
        let close = match headers.get("connection") {
            Some(_) => has("connection", "close"),
            None => !version11,
        };
        let keep = !close && !matches!(framing, Framing::Close);
        Framed { framing, keep }
    }

    /// The body's size, when the head gave it.
    pub(crate) fn length(&self) -> Option<usize> {
        match self.framing {
            Framing::Length(n) => Some(n),
            _ => None,
        }
    }

    /// The body has ended and the connection can serve another request.
    pub(crate) fn reusable(&self) -> bool {
        self.keep && matches!(self.framing, Framing::Done)
    }

    /// The next bytes of the body, as soon as there are any.
    pub(crate) fn next(&mut self, conn: &mut Conn) -> Result<Option<Vec<u8>>, NetError> {
        let left = match &mut self.framing {
            Framing::Done => return Ok(None),
            Framing::Close => {
                let v = conn.read_some(CHUNK)?;
                if v.is_empty() {
                    self.framing = Framing::Done;
                    return Ok(None);
                }
                return Ok(Some(v));
            }
            Framing::Length(0) => {
                self.framing = Framing::Done;
                return Ok(None);
            }
            Framing::Length(n) => n,
            Framing::Chunked(n, started) => {
                if *n == 0 {
                    if std::mem::replace(started, true) {
                        conn.read_line()?; // the end of the chunk before
                    }
                    let line = conn.read_line()?;
                    let size = line.split(';').next().unwrap_or("").trim();
                    *n = usize::from_str_radix(size, 16).map_err(|_| {
                        NetError::new(ErrorKind::Protocol, format!("bad chunk size {size:?}"))
                    })?;
                    if *n == 0 {
                        // trailers
                        while !conn.read_line()?.is_empty() {}
                        self.framing = Framing::Done;
                        return Ok(None);
                    }
                }
                n
            }
        };
        let v = conn.read_some((*left).min(CHUNK))?;
        if v.is_empty() {
            return Err(NetError::new(ErrorKind::Protocol, "unexpected end of body"));
        }
        *left -= v.len();
        Ok(Some(v))
    }
}

enum Coding {
    Identity,
    Inflate(Box<InflateStream>, &'static str),
    /// A coding without an incremental decoder: decoded when all is there.
    Whole(Headers, Vec<u8>),
}

/// The body of a response from [`Client::open`].
pub struct Body {
    client: Arc<Client>,
    wire: Option<Box<Wire>>,
    cancel: Cancel,
    coding: Coding,
    /// Bytes to hand out: a body that was there at once, or one decoded as
    /// a whole.
    ready: Arc<Vec<u8>>,
    at: usize,
    /// The response goes into the cache with the bytes read so far.
    store: Option<(Box<Store>, Vec<u8>)>,
}

impl Client {
    /// Send one request (redirects aren't followed) and return as soon as
    /// the head of the response is there; the response's `body` is empty,
    /// [`Body::read`] gives it piece by piece.
    pub fn open(
        self: &Arc<Self>,
        req: &Request,
        cancel: &Cancel,
    ) -> Result<(Response, Body), NetError> {
        let body = |ready| Body {
            client: self.clone(),
            wire: None,
            cancel: cancel.clone(),
            coding: Coding::Identity,
            ready,
            at: 0,
            store: None,
        };
        if !matches!(req.url.scheme.as_str(), "http" | "https") {
            let mut head = self.send_once(req)?;
            let ready = Arc::new(std::mem::take(&mut head.body));
            return Ok((head, body(ready)));
        }
        let mut req = req.clone();
        crate::lock(&self.hsts).upgrade(&mut req.url);
        if !req.headers.has("accept-encoding") {
            // only what can be decoded as it arrives
            req.headers.set("Accept-Encoding", "gzip, deflate");
        }
        let (head, mut wire, store) = match self.begin(&req, cancel, HEAD_PATIENCE)? {
            Begun::Stored(head, bytes) => {
                return Ok((head.response(&req.url, Vec::new()), body(bytes)))
            }
            Begun::Wire(head, wire, store) => (head, wire, store),
        };
        // a stream may be silent for as long as it likes
        wire.set_patience(None);
        let coding = match &codings(&head.headers)?[..] {
            [] => Coding::Identity,
            [c] if c == "gzip" || c == "x-gzip" => {
                Coding::Inflate(Box::new(InflateStream::new(Format::Gzip)), "gzip")
            }
            [c] if c == "deflate" => {
                Coding::Inflate(Box::new(InflateStream::new(Format::ZlibOrRaw)), "deflate")
            }
            _ => Coding::Whole(head.headers.clone(), Vec::new()),
        };
        let body = Body {
            wire: Some(wire),
            coding,
            store: store.map(|s| (s, Vec::new())),
            ..body(Arc::default())
        };
        Ok((head.response(&req.url, Vec::new()), body))
    }
}

impl Body {
    /// The next piece of the decoded body; None at its end.
    pub fn read(&mut self) -> Result<Option<Vec<u8>>, NetError> {
        let piece = self.decoded()?;
        match (&piece, &mut self.store) {
            (Some(p), Some(s)) if s.1.len() + p.len() <= crate::cache::MAX_ENTRY => {
                s.1.extend_from_slice(p);
            }
            (Some(_), store) => *store = None,
            (None, store) => {
                if let Some(s) = store.take() {
                    self.client.store(*s.0, Arc::new(s.1));
                }
            }
        }
        Ok(piece)
    }

    fn decoded(&mut self) -> Result<Option<Vec<u8>>, NetError> {
        loop {
            if self.at < self.ready.len() {
                let from = self.at;
                self.at = self.ready.len().min(from + CHUNK);
                return Ok(Some(self.ready[from..self.at].to_vec()));
            }
            if let Coding::Inflate(z, name) = &mut self.coding {
                let v = z.read(CHUNK).map_err(|e| bad_data(name, e))?;
                if !v.is_empty() {
                    return Ok(Some(v));
                }
            }
            let Some(wire) = &mut self.wire else {
                return Ok(None);
            };
            let limit = self.client.max_body;
            match wire.next()? {
                Some(piece) => match &mut self.coding {
                    Coding::Identity => return Ok(Some(piece)),
                    Coding::Inflate(z, _) => z.feed(&piece),
                    Coding::Whole(_, all) => {
                        if all.len() + piece.len() > limit {
                            return Err(NetError::new(ErrorKind::TooLarge, "body too large"));
                        }
                        all.extend_from_slice(&piece);
                    }
                },
                None => {
                    self.cancel.detach();
                    if let Some(w) = self.wire.take() {
                        w.release();
                    }
                    match &mut self.coding {
                        Coding::Identity => {}
                        Coding::Inflate(z, _) if z.is_empty() => {}
                        Coding::Inflate(z, name) => z.finish().map_err(|e| bad_data(name, e))?,
                        Coding::Whole(headers, all) => {
                            let all = decode_body(headers, std::mem::take(all), limit)?;
                            (self.ready, self.at) = (Arc::new(all), 0);
                        }
                    }
                }
            }
        }
    }

    /// Read past what is left if that is little, so that the connection can
    /// be used again; else close it.
    pub fn discard(mut self) {
        if let Some(w) = &mut self.wire {
            if w.left().is_some_and(|n| n <= CHUNK) {
                w.set_patience(Some(Duration::from_secs(5)));
                while let Ok(Some(_)) = self.read() {}
            }
        }
    }
}

fn bad_data(coding: &str, e: cs_codec::CodecError) -> NetError {
    NetError::new(ErrorKind::Protocol, format!("{coding}: {e}"))
}
