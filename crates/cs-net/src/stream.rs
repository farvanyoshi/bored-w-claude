//! Responses whose body is read as it arrives ([`Client::open`]), and
//! requests that another thread can stop ([`Cancel`]).

use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cs_codec::inflate_stream::{Format, InflateStream};

use crate::http::{decode_body, Client, Conn, ErrorKind, Headers, NetError, PoolKey};
use crate::http::{Request, Response};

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
    socket: Option<TcpStream>,
}

impl Cancel {
    pub fn cancel(&self) {
        let mut t = crate::lock(&self.0);
        t.canceled = true;
        if let Some(s) = t.socket.take() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }

    pub fn is_canceled(&self) -> bool {
        crate::lock(&self.0).canceled
    }

    /// From now on `cancel` closes this connection.
    pub(crate) fn attach(&self, conn: &Conn) -> Result<(), NetError> {
        let mut t = crate::lock(&self.0);
        if t.canceled {
            return Err(NetError::new(ErrorKind::Io, "canceled"));
        }
        t.socket = conn.socket().try_clone().ok();
        Ok(())
    }

    fn detach(&self) {
        crate::lock(&self.0).socket = None;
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
    pub(crate) fn new(req: &Request, resp: &Response) -> Result<Framed, NetError> {
        let has = |name: &str, what: &str| {
            resp.headers
                .get(name)
                .is_some_and(|v| v.to_ascii_lowercase().contains(what))
        };
        let length = resp.headers.get("content-length");
        let framing = if req.method == "HEAD" || matches!(resp.status, 204 | 304) {
            Framing::Done
        } else if has("transfer-encoding", "chunked") {
            Framing::Chunked(0, false)
        } else if let Some(n) = length.and_then(|v| v.trim().parse().ok()) {
            Framing::Length(n)
        } else {
            Framing::Close
        };
        let keep = !has("connection", "close") && !matches!(framing, Framing::Close);
        Ok(Framed { framing, keep })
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

struct Wire {
    client: Arc<Client>,
    conn: Conn,
    key: PoolKey,
    framed: Framed,
    cancel: Cancel,
}

/// The body of a response from [`Client::open`].
pub struct Body {
    wire: Option<Box<Wire>>,
    coding: Coding,
    /// A body that was there at once (`data:`, `file:`, `blob:`).
    ready: Vec<u8>,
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
        if !matches!(req.url.scheme.as_str(), "http" | "https") {
            let mut head = self.send_once(req)?;
            let body = Body {
                wire: None,
                coding: Coding::Identity,
                ready: std::mem::take(&mut head.body),
            };
            return Ok((head, body));
        }
        let (conn, key, head) = self.exchange(req, cancel, HEAD_PATIENCE)?;
        // a stream may be silent for as long as it likes
        conn.set_read_timeout(None);
        let framed = Framed::new(req, &head)?;
        let coding = head.headers.get("content-encoding").unwrap_or("").trim();
        let coding = match coding.to_ascii_lowercase().as_str() {
            "" | "identity" => Coding::Identity,
            "gzip" | "x-gzip" => {
                Coding::Inflate(Box::new(InflateStream::new(Format::Gzip)), "gzip")
            }
            "deflate" => {
                Coding::Inflate(Box::new(InflateStream::new(Format::ZlibOrRaw)), "deflate")
            }
            _ => Coding::Whole(head.headers.clone(), Vec::new()),
        };
        let body = Body {
            wire: Some(Box::new(Wire {
                client: self.clone(),
                conn,
                key,
                framed,
                cancel: cancel.clone(),
            })),
            coding,
            ready: Vec::new(),
        };
        Ok((head, body))
    }
}

impl Body {
    /// The next piece of the decoded body; None at its end.
    pub fn read(&mut self) -> Result<Option<Vec<u8>>, NetError> {
        loop {
            if !self.ready.is_empty() {
                let rest = self.ready.split_off(self.ready.len().min(CHUNK));
                return Ok(Some(std::mem::replace(&mut self.ready, rest)));
            }
            if let Coding::Inflate(z, name) = &mut self.coding {
                let v = z.read(CHUNK).map_err(|e| bad_data(name, e))?;
                if !v.is_empty() {
                    return Ok(Some(v));
                }
            }
            let Some(w) = &mut self.wire else {
                return Ok(None);
            };
            match w.framed.next(&mut w.conn)? {
                Some(piece) => match &mut self.coding {
                    Coding::Identity => return Ok(Some(piece)),
                    Coding::Inflate(z, _) => z.feed(&piece),
                    Coding::Whole(_, all) => {
                        if all.len() + piece.len() > w.client.max_body {
                            return Err(NetError::new(ErrorKind::TooLarge, "body too large"));
                        }
                        all.extend_from_slice(&piece);
                    }
                },
                None => {
                    let limit = w.client.max_body;
                    self.release();
                    match &mut self.coding {
                        Coding::Identity => {}
                        Coding::Inflate(z, _) if z.is_empty() => {}
                        Coding::Inflate(z, name) => z.finish().map_err(|e| bad_data(name, e))?,
                        Coding::Whole(headers, all) => {
                            self.ready = decode_body(headers, std::mem::take(all), limit)?;
                        }
                    }
                }
            }
        }
    }

    /// Read past what is left if that is little, so that the connection can
    /// be used again; else close it.
    pub fn discard(mut self) {
        let short = |w: &Wire| w.framed.length().is_some_and(|n| n <= CHUNK);
        if self.wire.as_deref().is_some_and(short) {
            self.coding = Coding::Identity;
            if let Some(w) = &self.wire {
                w.conn.set_read_timeout(Some(Duration::from_secs(5)));
            }
            while let Ok(Some(_)) = self.read() {}
        }
    }

    fn release(&mut self) {
        if let Some(w) = self.wire.take() {
            w.cancel.detach();
            if w.framed.reusable() {
                w.client.keep(w.key, w.conn);
            }
        }
    }
}

fn bad_data(coding: &str, e: cs_codec::CodecError) -> NetError {
    NetError::new(ErrorKind::Protocol, format!("{coding}: {e}"))
}
