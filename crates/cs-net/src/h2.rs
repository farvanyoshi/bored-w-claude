//! HTTP/2 (RFC 9113), the client side. One [`Connection`] carries many
//! requests at once: each caller blocks in [`Connection::request`] or
//! [`Reader::read`] while a thread of the connection's own reads what the
//! server sends and hands it to the streams.
//!
//! The server is not trusted: header blocks, frames in flight and queued
//! replies are bounded, and frames that achieve nothing are counted, so
//! that none of the known floods (pings, settings, resets, empty frames,
//! endless header blocks) costs more than a closed connection.

use std::collections::HashMap;
use std::io::{ErrorKind as Io, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use crate::hpack::{Decoder, Encoder};
use crate::http::{ErrorKind, Headers, NetError, MAX_HEAD, MAX_INTERIM};
use crate::lock;
use crate::stream::{Cancel, Stop};

const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

// frame types
const DATA: u8 = 0;
const HEADERS: u8 = 1;
const RST_STREAM: u8 = 3;
const SETTINGS: u8 = 4;
const PUSH_PROMISE: u8 = 5;
const PING: u8 = 6;
const GOAWAY: u8 = 7;
const WINDOW_UPDATE: u8 = 8;
const CONTINUATION: u8 = 9;

// frame flags
const END_STREAM: u8 = 1;
const ACK: u8 = 1;
const END_HEADERS: u8 = 4;
const PADDED: u8 = 8;
const PRIORITIZED: u8 = 0x20;

// error codes
const NO_ERROR: u32 = 0;
const PROTOCOL_ERROR: u32 = 1;
const FLOW_CONTROL_ERROR: u32 = 3;
const FRAME_SIZE_ERROR: u32 = 6;
const REFUSED_STREAM: u32 = 7;
const CANCEL: u32 = 8;
const COMPRESSION_ERROR: u32 = 9;
const ENHANCE_YOUR_CALM: u32 = 11;
const HTTP_1_1_REQUIRED: u32 = 13;

/// The largest frame we accept (the protocol's default).
const MAX_FRAME: usize = 16 << 10;
/// What the server may send ahead, per stream and in all: large enough not
/// to slow a fast, distant server down. A stream's window opens again as
/// its body is read, so a slow reader holds its server back; the window of
/// the connection opens at once, so that it holds back nobody else's.
const STREAM_WINDOW: i64 = 4 << 20;
const CONN_WINDOW: i64 = 16 << 20;
const MAX_WINDOW: i64 = (1 << 31) - 1;
/// Requests in flight, whatever the server would allow.
const MAX_STREAMS: usize = 100;
/// Frames in a row that bring no request forward.
const MAX_IDLE_FRAMES: usize = 10_000;
/// Frames one header block may be split into.
const MAX_CONTINUATIONS: usize = 64;
/// Replies waiting to be sent.
const MAX_QUEUED: usize = 1 << 20;
/// An unused connection is closed after this long.
const IDLE: Duration = Duration::from_secs(90);
/// A connection that was quiet for a while may be dead (the computer slept,
/// the network changed): it is pinged with the next request, and given up
/// if nothing at all arrives. Both as fractions of the timeout: 5 s and
/// 10 s of the usual 30.
const STALE: u32 = 6;
const PROBE: u32 = 3;

/// Why a request failed.
#[derive(Clone, Debug)]
pub enum Error {
    /// The server did not act on it: any request may be sent again.
    Unprocessed(NetError),
    /// The server wants it over HTTP/1.1.
    Http11Required,
    /// The connection broke before any of the response came. The server
    /// may have acted on it.
    Lost(NetError),
    Failed(NetError),
}

impl From<Error> for NetError {
    fn from(e: Error) -> NetError {
        match e {
            Error::Unprocessed(e) | Error::Lost(e) | Error::Failed(e) => e,
            Error::Http11Required => protocol("HTTP/1.1 required"),
        }
    }
}

fn protocol(why: impl std::fmt::Display) -> NetError {
    NetError::new(ErrorKind::Protocol, format!("HTTP/2: {why}"))
}

/// Why the whole connection must end: an error code to tell the server.
struct Fatal(u32, NetError);

fn fatal<T>(code: u32, why: impl std::fmt::Display) -> Result<T, Fatal> {
    Err(Fatal(code, protocol(why)))
}

struct Stream {
    head: Option<(u16, Headers)>,
    /// What came of the body and wasn't read yet, and how much came in all.
    body: Vec<u8>,
    received: usize,
    interim: usize,
    /// The response carries no body whatever its Content-Length says.
    bodiless: bool,
    send_window: i64,
    recv_window: i64,
    outcome: Option<Result<(), Error>>,
    /// When something last arrived for it (or was sent).
    active: Instant,
    /// Woken when any of it changes.
    done: Arc<Condvar>,
}

struct State {
    streams: HashMap<u32, Stream>,
    next_id: u32,
    max_streams: usize,
    peer_window: i64,
    peer_frame: usize,
    /// Table sizes the server asked for, for the encoder.
    table_sizes: Vec<usize>,
    send_window: i64,
    recv_window: i64,
    /// Frames to send that nobody waits for (acknowledgements, windows).
    queue: Vec<u8>,
    /// No new requests: the server is going away, or the ids ran out.
    closing: bool,
    failed: Option<NetError>,
    idle_frames: usize,
    last_read: Instant,
    last_used: Instant,
}

pub struct Connection {
    sock: TcpStream,
    tls: Option<Mutex<rustls::ClientConnection>>,
    /// Held while frames go out. It is taken before `state` or `tls`, and
    /// the reading thread never waits for it: it queues its frames instead.
    writer: Mutex<Encoder>,
    state: Mutex<State>,
    /// Woken when a stream or window may have become available.
    room: Condvar,
    timeout: Duration,
}

/// The body of a response, read as it arrives. Dropping it early tells the
/// server to stop.
pub struct Reader {
    conn: Arc<Connection>,
    id: u32,
    done: Arc<Condvar>,
    /// How long the server may be silent; None: for ever.
    pub patience: Option<Duration>,
}

impl Reader {
    /// The next bytes, as soon as there are any; None at the end.
    pub fn read(&mut self) -> Result<Option<Vec<u8>>, NetError> {
        let mut s = lock(&self.conn.state);
        loop {
            let state = &mut *s;
            let Some(st) = state.streams.get_mut(&self.id) else {
                return Ok(None);
            };
            if !st.body.is_empty() {
                let body = std::mem::take(&mut st.body);
                if st.outcome.is_none() && st.recv_window < STREAM_WINDOW / 2 {
                    let more = (STREAM_WINDOW - st.recv_window) as u32;
                    st.recv_window = STREAM_WINDOW;
                    let more = more.to_be_bytes();
                    frame(WINDOW_UPDATE, 0, self.id, &more, &mut state.queue);
                    drop(s);
                    self.conn.flush();
                }
                return Ok(Some(body));
            }
            if st.outcome.is_some() {
                let outcome = state.streams.remove(&self.id).and_then(|st| st.outcome);
                state.last_used = Instant::now();
                drop(s);
                self.conn.room.notify_all();
                self.conn.flush();
                return match outcome {
                    Some(Err(e)) => Err(e.into()),
                    _ => Ok(None),
                };
            }
            let left = match self.patience {
                Some(t) => t.saturating_sub(st.active.elapsed()),
                None => Duration::from_secs(3600),
            };
            if left.is_zero() {
                let why = "the server stopped answering";
                return Err(NetError::new(ErrorKind::Timeout, why));
            }
            s = wait(&self.done, s, left);
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.conn.give_up(self.id);
    }
}

fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes()[1..]);
    out.extend_from_slice(&[kind, flags]);
    out.extend_from_slice(&stream.to_be_bytes());
    out.extend_from_slice(payload);
}

fn reset(stream: u32, code: u32, out: &mut Vec<u8>) {
    frame(RST_STREAM, 0, stream, &code.to_be_bytes(), out);
}

fn wait<'a, T>(c: &Condvar, g: MutexGuard<'a, T>, t: Duration) -> MutexGuard<'a, T> {
    // never zero: a wait that returns at once would spin
    c.wait_timeout(g, t.max(Duration::from_millis(1)))
        .unwrap_or_else(PoisonError::into_inner)
        .0
}

impl Connection {
    /// Start HTTP/2 on a connected socket (whose TLS handshake is done).
    pub fn start(
        sock: TcpStream,
        tls: Option<rustls::ClientConnection>,
        timeout: Duration,
    ) -> std::io::Result<Arc<Connection>> {
        let now = Instant::now();
        let mut hello = PREFACE.to_vec();
        let mut settings = Vec::new();
        for (id, value) in [
            (2u16, 0u32), // no server push
            (4, STREAM_WINDOW as u32),
            (6, MAX_HEAD as u32),
        ] {
            settings.extend_from_slice(&id.to_be_bytes());
            settings.extend_from_slice(&value.to_be_bytes());
        }
        frame(SETTINGS, 0, 0, &settings, &mut hello);
        let more = (CONN_WINDOW - 65_535) as u32;
        frame(WINDOW_UPDATE, 0, 0, &more.to_be_bytes(), &mut hello);
        let conn = Arc::new(Connection {
            sock,
            tls: tls.map(|mut t| {
                // what we write is sent at once, so nothing piles up
                t.set_buffer_limit(None);
                Mutex::new(t)
            }),
            writer: Mutex::new(Encoder::default()),
            state: Mutex::new(State {
                streams: HashMap::new(),
                next_id: 1,
                max_streams: MAX_STREAMS,
                peer_window: 65_535,
                peer_frame: MAX_FRAME,
                table_sizes: Vec::new(),
                send_window: 65_535,
                recv_window: CONN_WINDOW,
                queue: Vec::new(),
                closing: false,
                failed: None,
                idle_frames: 0,
                last_read: now,
                last_used: now,
            }),
            room: Condvar::new(),
            timeout,
        });
        conn.send(&hello)?;
        let c = conn.clone();
        std::thread::Builder::new()
            .name("http2".into())
            .spawn(move || {
                crate::fetch::mark_worker();
                let r = catch_unwind(AssertUnwindSafe(|| c.read_loop()));
                let end = r.unwrap_or_else(|p| {
                    let why = crate::panic_text(p.as_ref());
                    Fatal(PROTOCOL_ERROR, protocol(format!("internal error: {why}")))
                });
                c.fail(end);
            })?;
        Ok(conn)
    }

    /// Can new requests use this connection?
    pub fn usable(&self) -> bool {
        let s = lock(&self.state);
        !s.closing && s.failed.is_none()
    }

    /// End the connection and everything on it.
    pub fn close(&self) {
        self.fail(Fatal(NO_ERROR, NetError::new(ErrorKind::Io, "closed")));
    }

    fn fail(&self, Fatal(code, why): Fatal) {
        {
            let mut s = lock(&self.state);
            if s.failed.is_some() {
                return;
            }
            s.failed = Some(why.clone());
            for st in s.streams.values_mut() {
                let e = match st.head {
                    None => Error::Lost(why.clone()),
                    Some(_) => Error::Failed(why.clone()),
                };
                st.finish(Err(e));
            }
            let mut last = [0; 8];
            last[4..].copy_from_slice(&code.to_be_bytes());
            frame(GOAWAY, 0, 0, &last, &mut s.queue);
        }
        self.room.notify_all();
        // the server hears why only if it did something wrong: ending a
        // connection nobody complains about mustn't wait for a slow socket
        if code != NO_ERROR {
            self.flush();
        }
        let _ = self.sock.shutdown(Shutdown::Both);
    }

    // ------------------------------------------------------------ writing

    /// Write to the socket, encrypted if need be. The caller holds `writer`.
    fn send(&self, bytes: &[u8]) -> std::io::Result<()> {
        let Some(tls) = &self.tls else {
            return (&self.sock).write_all(bytes);
        };
        let mut out = Vec::with_capacity(bytes.len() + 64);
        {
            let mut t = lock(tls);
            t.writer().write_all(bytes)?;
            while t.wants_write() {
                t.write_tls(&mut out)?;
            }
        }
        (&self.sock).write_all(&out)
    }

    /// Send what is queued, unless another thread is writing: it calls this
    /// once it is done.
    fn flush(&self) {
        loop {
            let w = match self.writer.try_lock() {
                Ok(w) => w,
                Err(TryLockError::Poisoned(p)) => p.into_inner(),
                Err(TryLockError::WouldBlock) => return,
            };
            let queue = std::mem::take(&mut lock(&self.state).queue);
            let sent = self.send(&queue);
            drop(w);
            if let Err(e) = sent {
                // half a frame may be out: nothing can follow it
                return self.fail(Fatal(NO_ERROR, crate::http::io_err(e)));
            }
            // more may have been queued while `writer` was held
            if lock(&self.state).queue.is_empty() {
                return;
            }
        }
    }

    /// End a stream (from any thread): who waits for it gets an error.
    pub fn cancel(&self, id: u32) {
        let mut s = lock(&self.state);
        let Some(st) = s.streams.get_mut(&id) else {
            return;
        };
        if st.outcome.is_none() {
            st.finish(Err(Error::Failed(NetError::new(ErrorKind::Io, "canceled"))));
            reset(id, CANCEL, &mut s.queue);
        }
        drop(s);
        self.flush();
    }

    /// Nobody reads stream `id` any more.
    fn give_up(&self, id: u32) {
        let mut s = lock(&self.state);
        let Some(st) = s.streams.remove(&id) else {
            return;
        };
        if st.outcome.is_none() {
            reset(id, CANCEL, &mut s.queue);
        }
        s.last_used = Instant::now();
        drop(s);
        self.room.notify_all();
        self.flush();
    }

    /// Send a request and wait for the head of its response, at most
    /// `patience` for each sign of life. `headers` starts with the
    /// pseudo-headers; names are in lower case.
    pub fn request(
        self: &Arc<Self>,
        headers: &[(String, String)],
        body: &[u8],
        head_only: bool,
        cancel: &Cancel,
        patience: Duration,
    ) -> Result<(u16, Headers, Reader), Error> {
        let (id, done) = self.open(headers, body.is_empty(), head_only)?;
        let mut reader = Reader {
            conn: self.clone(),
            id,
            done: done.clone(),
            patience: Some(patience),
        };
        cancel
            .attach(Stop::Http2(self.clone(), id))
            .map_err(Error::Failed)?;
        let sent = self.send_body(id, body);
        let mut s = lock(&self.state);
        if let Err(e) = sent {
            if let Some(st) = s.streams.get_mut(&id) {
                st.finish(Err(Error::Lost(e)));
            }
        }
        let started = Instant::now();
        let probed = started.duration_since(s.last_read) > self.timeout / STALE;
        if probed {
            frame(PING, 0, 0, b"cellsurf", &mut s.queue);
            drop(s);
            self.flush();
            s = lock(&self.state);
        }
        let mut dead = false;
        let head = loop {
            let last_read = s.last_read;
            let Some(st) = s.streams.get_mut(&id) else {
                return Err(Error::Failed(protocol("lost a stream")));
            };
            if st.head.is_some() {
                break st.head.clone();
            }
            if let Some(Err(e)) = &st.outcome {
                return Err(e.clone());
            }
            let mut left = patience.saturating_sub(st.active.elapsed());
            if probed && last_read < started {
                let probe = (self.timeout / PROBE).saturating_sub(started.elapsed());
                dead = probe.is_zero();
                left = left.min(probe);
            }
            if left.is_zero() {
                // nothing at all since we asked: the connection is gone
                dead |= last_read < started;
                break None;
            }
            s = wait(&done, s, left);
        };
        drop(s);
        let Some((status, headers)) = head else {
            let why = NetError::new(ErrorKind::Timeout, "the server stopped answering");
            if dead {
                self.fail(Fatal(NO_ERROR, why.clone()));
                return Err(Error::Lost(why));
            }
            return Err(Error::Failed(why));
        };
        self.flush();
        reader.patience = Some(patience);
        Ok((status, headers, reader))
    }

    /// Open a stream: wait for a free one, then send the header block.
    fn open(
        &self,
        headers: &[(String, String)],
        end: bool,
        head_only: bool,
    ) -> Result<(u32, Arc<Condvar>), Error> {
        let started = Instant::now();
        loop {
            // ids must go out in order, so they are given while writing
            let mut enc = lock(&self.writer);
            let mut s = lock(&self.state);
            if let Some(e) = &s.failed {
                return Err(Error::Unprocessed(e.clone()));
            }
            if s.closing {
                return Err(Error::Unprocessed(protocol("the server is closing")));
            }
            let open = s.streams.values().filter(|st| st.outcome.is_none());
            if open.count() >= s.max_streams {
                drop(enc);
                if started.elapsed() > self.timeout {
                    let why = "too many requests to this server at once";
                    return Err(Error::Failed(NetError::new(ErrorKind::Timeout, why)));
                }
                drop(wait(&self.room, s, Duration::from_secs(1)));
                self.flush();
                continue;
            }
            let id = s.next_id;
            s.next_id += 2;
            s.closing = s.next_id > 1 << 30;
            let done = Arc::new(Condvar::new());
            let window = s.peer_window;
            s.streams.insert(
                id,
                Stream {
                    head: None,
                    body: Vec::new(),
                    received: 0,
                    interim: 0,
                    bodiless: head_only,
                    send_window: window,
                    recv_window: STREAM_WINDOW,
                    outcome: None,
                    active: Instant::now(),
                    done: done.clone(),
                },
            );
            for size in std::mem::take(&mut s.table_sizes) {
                enc.set_table_size(size);
            }
            let max = s.peer_frame;
            // what is queued goes first: the end of an earlier request makes
            // room for this one
            let mut out = std::mem::take(&mut s.queue);
            drop(s);
            let mut block = Vec::new();
            for (k, v) in headers {
                enc.encode(k, v, &mut block);
            }
            out.reserve(block.len() + 9);
            let mut parts = block.chunks(max).peekable();
            let mut kind = HEADERS;
            while let Some(p) = parts.next() {
                let mut flags = 0;
                if kind == HEADERS && end {
                    flags |= END_STREAM;
                }
                if parts.peek().is_none() {
                    flags |= END_HEADERS;
                }
                frame(kind, flags, id, p, &mut out);
                kind = CONTINUATION;
            }
            let sent = self.send(&out);
            drop(enc);
            match sent {
                Ok(()) => self.flush(),
                Err(e) => self.fail(Fatal(NO_ERROR, crate::http::io_err(e))),
            }
            return Ok((id, done));
        }
    }

    /// Send the request body as the windows allow. Stops early, without an
    /// error, when the response is already there.
    fn send_body(&self, id: u32, body: &[u8]) -> Result<(), NetError> {
        let mut rest = body;
        while !rest.is_empty() {
            let n = {
                let mut s = lock(&self.state);
                loop {
                    let conn = s.send_window;
                    let max = s.peer_frame.min(MAX_FRAME);
                    let Some(st) = s.streams.get_mut(&id) else {
                        return Ok(());
                    };
                    if st.outcome.is_some() {
                        // answered or refused without reading it all
                        reset(id, CANCEL, &mut s.queue);
                        return Ok(());
                    }
                    let n = conn.min(st.send_window).min(max as i64);
                    if n > 0 {
                        let n = rest.len().min(n as usize);
                        st.send_window -= n as i64;
                        st.active = Instant::now();
                        s.send_window -= n as i64;
                        s.idle_frames = 0;
                        break n;
                    }
                    if st.active.elapsed() > self.timeout {
                        let why = "the server stopped reading the request";
                        return Err(NetError::new(ErrorKind::Timeout, why));
                    }
                    s = wait(&self.room, s, Duration::from_secs(1));
                }
            };
            let (now, later) = rest.split_at(n);
            rest = later;
            let mut out = Vec::with_capacity(n + 9);
            let flags = if rest.is_empty() { END_STREAM } else { 0 };
            frame(DATA, flags, id, now, &mut out);
            let w = lock(&self.writer);
            let sent = self.send(&out);
            drop(w);
            if let Err(e) = sent {
                let e = crate::http::io_err(e);
                self.fail(Fatal(NO_ERROR, e.clone()));
                return Err(e);
            }
            self.flush();
        }
        Ok(())
    }

    // ------------------------------------------------------------ reading

    fn read_loop(&self) -> Fatal {
        let mut decoder = Decoder::default();
        let mut buf: Vec<u8> = Vec::new();
        let mut raw = vec![0; 32 << 10];
        let mut block: Option<Block> = None;
        let mut first = true;
        // the handshake may have left decrypted data behind
        let mut got = self.decrypt(&[], &mut buf);
        loop {
            let used =
                match got.and_then(|()| self.frames(&buf, &mut first, &mut block, &mut decoder)) {
                    Ok(n) => n,
                    Err(e) => return e,
                };
            buf.drain(..used);
            self.flush();
            let n = match (&self.sock).read(&mut raw) {
                Ok(0) => {
                    let why = NetError::new(ErrorKind::Io, "the server closed the connection");
                    return Fatal(NO_ERROR, why);
                }
                Ok(n) => n,
                Err(e) if e.kind() == Io::Interrupted => 0,
                Err(e) if matches!(e.kind(), Io::WouldBlock | Io::TimedOut) => {
                    let mut s = lock(&self.state);
                    if s.failed.is_some() || s.streams.is_empty() && s.last_used.elapsed() > IDLE {
                        // (closed under the lock, so that no request gets in)
                        s.closing = true;
                        return Fatal(NO_ERROR, NetError::new(ErrorKind::Io, "unused"));
                    }
                    0
                }
                Err(e) => return Fatal(NO_ERROR, crate::http::io_err(e)),
            };
            got = if n > 0 {
                lock(&self.state).last_read = Instant::now();
                self.decrypt(&raw[..n], &mut buf)
            } else {
                Ok(())
            };
        }
    }

    /// Append what `raw` decrypts to (or `raw` itself without TLS).
    fn decrypt(&self, mut raw: &[u8], out: &mut Vec<u8>) -> Result<(), Fatal> {
        let Some(tls) = &self.tls else {
            out.extend_from_slice(raw);
            return Ok(());
        };
        let failed = |e: String| Fatal(NO_ERROR, NetError::new(ErrorKind::Tls, e));
        let mut t = lock(tls);
        loop {
            if !raw.is_empty() {
                t.read_tls(&mut raw).map_err(|e| failed(e.to_string()))?;
            }
            let io = t.process_new_packets().map_err(|e| failed(e.to_string()))?;
            let (at, n) = (out.len(), io.plaintext_bytes_to_read());
            out.resize(at + n, 0);
            if n > 0 {
                t.reader()
                    .read_exact(&mut out[at..])
                    .map_err(|e| failed(e.to_string()))?;
            }
            if raw.is_empty() {
                return Ok(());
            }
        }
    }

    /// Handle every whole frame in `buf`; how many bytes they took.
    fn frames(
        &self,
        buf: &[u8],
        first: &mut bool,
        block: &mut Option<Block>,
        decoder: &mut Decoder,
    ) -> Result<usize, Fatal> {
        let mut at = 0;
        while let Some(h) = buf.get(at..at + 9) {
            let len = u32::from_be_bytes([0, h[0], h[1], h[2]]) as usize;
            if len > MAX_FRAME {
                return fatal(FRAME_SIZE_ERROR, "frame too large");
            }
            let (kind, flags) = (h[3], h[4]);
            let id = u32::from_be_bytes([h[5], h[6], h[7], h[8]]) & 0x7FFF_FFFF;
            if std::mem::take(first) && (kind != SETTINGS || flags & ACK != 0) {
                return fatal(PROTOCOL_ERROR, "the server doesn't speak it");
            }
            let Some(payload) = buf.get(at + 9..at + 9 + len) else {
                break;
            };
            at += 9 + len;
            self.on_frame(kind, flags, id, payload, block, decoder)?;
        }
        Ok(at)
    }

    fn on_frame(
        &self,
        kind: u8,
        flags: u8,
        id: u32,
        payload: &[u8],
        block: &mut Option<Block>,
        decoder: &mut Decoder,
    ) -> Result<(), Fatal> {
        // a header block's frames come one after the other
        if block.as_ref().map(|b| b.id) != (kind == CONTINUATION).then_some(id) {
            return fatal(PROTOCOL_ERROR, "misplaced CONTINUATION");
        }
        let number = |p: &[u8]| p.try_into().map(u32::from_be_bytes);
        let mut guard = lock(&self.state);
        let s = &mut *guard;
        // streams are only ever opened by us, with odd ids
        let ours = id % 2 == 1 && id < s.next_id;
        match kind {
            DATA | HEADERS | RST_STREAM if !ours => {
                return fatal(PROTOCOL_ERROR, format!("frame on stream {id}"));
            }
            SETTINGS | PING | GOAWAY if id != 0 => {
                return fatal(PROTOCOL_ERROR, format!("connection frame on stream {id}"));
            }
            _ => {}
        }
        s.idle_frames += 1;
        if s.idle_frames > MAX_IDLE_FRAMES {
            return fatal(ENHANCE_YOUR_CALM, "a flood of empty frames");
        }
        match kind {
            DATA => {
                let len = payload.len() as i64;
                s.recv_window -= len;
                if s.recv_window < 0 {
                    return fatal(FLOW_CONTROL_ERROR, "more data than allowed");
                }
                if s.recv_window < CONN_WINDOW / 2 {
                    let more = (CONN_WINDOW - s.recv_window) as u32;
                    s.recv_window = CONN_WINDOW;
                    frame(WINDOW_UPDATE, 0, 0, &more.to_be_bytes(), &mut s.queue);
                }
                let data = unpad(payload, flags)?;
                // (not there: given up, but the server didn't know yet)
                let Some(st) = s.streams.get_mut(&id) else {
                    return Ok(());
                };
                if st.outcome.is_some() {
                    return Ok(());
                }
                st.recv_window -= len;
                if st.recv_window < 0 {
                    return fatal(FLOW_CONTROL_ERROR, "more data than allowed");
                }
                if !data.is_empty() {
                    st.active = Instant::now();
                    s.idle_frames = 0;
                }
                let end = flags & END_STREAM != 0;
                let bad = if st.head.is_none() {
                    Some(protocol("a body before the headers"))
                } else if st.bodiless && !data.is_empty() {
                    Some(protocol("a body where none belongs"))
                } else {
                    None
                };
                if let Some(e) = bad {
                    st.finish(Err(Error::Failed(e)));
                    reset(id, CANCEL, &mut s.queue);
                    return Ok(());
                }
                st.body.extend_from_slice(data);
                st.received += data.len();
                if end {
                    st.complete();
                } else {
                    st.done.notify_all();
                }
            }
            HEADERS => {
                let mut p = unpad(payload, flags)?;
                if flags & PRIORITIZED != 0 {
                    p = match p.get(5..) {
                        Some(p) => p,
                        None => return fatal(FRAME_SIZE_ERROR, "short HEADERS frame"),
                    };
                }
                let b = Block {
                    id,
                    end: flags & END_STREAM != 0,
                    frames: 0,
                    bytes: p.to_vec(),
                };
                if flags & END_HEADERS != 0 {
                    s.on_headers(b, decoder)?;
                } else {
                    *block = Some(b);
                }
            }
            CONTINUATION => {
                let Some(mut b) = block.take() else {
                    return fatal(PROTOCOL_ERROR, "misplaced CONTINUATION");
                };
                b.frames += 1;
                b.bytes.extend_from_slice(payload);
                if b.bytes.len() > MAX_HEAD || b.frames > MAX_CONTINUATIONS {
                    return fatal(ENHANCE_YOUR_CALM, "response headers too large");
                }
                if flags & END_HEADERS != 0 {
                    s.on_headers(b, decoder)?;
                } else {
                    *block = Some(b);
                }
            }
            RST_STREAM => {
                let Ok(code) = number(payload) else {
                    return fatal(FRAME_SIZE_ERROR, "RST_STREAM size");
                };
                if let Some(st) = s.streams.get_mut(&id) {
                    let why = protocol(format!("the server reset the stream (error {code})"));
                    st.finish(Err(match code {
                        REFUSED_STREAM => Error::Unprocessed(why),
                        HTTP_1_1_REQUIRED => Error::Http11Required,
                        _ => Error::Failed(why),
                    }));
                }
                self.room.notify_all();
            }
            SETTINGS if flags & ACK != 0 => {
                if !payload.is_empty() {
                    return fatal(FRAME_SIZE_ERROR, "SETTINGS size");
                }
            }
            SETTINGS => {
                if payload.len() % 6 != 0 {
                    return fatal(FRAME_SIZE_ERROR, "SETTINGS size");
                }
                for p in payload.chunks_exact(6) {
                    let v = u32::from_be_bytes([p[2], p[3], p[4], p[5]]) as usize;
                    s.set(u16::from_be_bytes([p[0], p[1]]), v)?;
                }
                frame(SETTINGS, ACK, 0, &[], &mut s.queue);
                self.room.notify_all();
            }
            PUSH_PROMISE => return fatal(PROTOCOL_ERROR, "a push that was turned off"),
            PING => {
                if payload.len() != 8 {
                    return fatal(FRAME_SIZE_ERROR, "PING size");
                }
                if flags & ACK == 0 {
                    frame(PING, ACK, 0, payload, &mut s.queue);
                }
            }
            GOAWAY => {
                let Some(Ok(last)) = payload.get(..4).map(number) else {
                    return fatal(FRAME_SIZE_ERROR, "GOAWAY size");
                };
                s.closing = true;
                for (i, st) in &mut s.streams {
                    if *i > last & 0x7FFF_FFFF {
                        let why = protocol("the server is closing");
                        st.finish(Err(Error::Unprocessed(why)));
                    }
                }
                self.room.notify_all();
            }
            WINDOW_UPDATE => {
                let Ok(n) = number(payload) else {
                    return fatal(FRAME_SIZE_ERROR, "WINDOW_UPDATE size");
                };
                let n = (n & 0x7FFF_FFFF) as i64;
                if id != 0 && !ours {
                    return fatal(PROTOCOL_ERROR, format!("frame on stream {id}"));
                }
                if id == 0 {
                    s.send_window += n;
                    if n == 0 || s.send_window > MAX_WINDOW {
                        return fatal(FLOW_CONTROL_ERROR, "bad window");
                    }
                } else if let Some(st) = s.streams.get_mut(&id) {
                    st.send_window += n;
                    if n == 0 || st.send_window > MAX_WINDOW {
                        st.finish(Err(Error::Failed(protocol("bad window"))));
                        reset(id, FLOW_CONTROL_ERROR, &mut s.queue);
                    }
                }
                self.room.notify_all();
            }
            _ => {} // PRIORITY (2), and frames of extensions
        }
        if guard.queue.len() > MAX_QUEUED {
            return fatal(ENHANCE_YOUR_CALM, "the server doesn't read our replies");
        }
        Ok(())
    }
}

/// A header block being received.
struct Block {
    id: u32,
    end: bool,
    frames: usize,
    bytes: Vec<u8>,
}

fn unpad(p: &[u8], flags: u8) -> Result<&[u8], Fatal> {
    if flags & PADDED == 0 {
        return Ok(p);
    }
    let inner = p
        .split_first()
        .and_then(|(n, rest)| Some(&rest[..rest.len().checked_sub(*n as usize)?]));
    match inner {
        Some(p) => Ok(p),
        None => fatal(PROTOCOL_ERROR, "bad padding"),
    }
}

impl Stream {
    fn finish(&mut self, outcome: Result<(), Error>) {
        if self.outcome.is_none() {
            self.outcome = Some(outcome);
            self.done.notify_all();
        }
    }

    /// The response has ended: is it whole?
    fn complete(&mut self) {
        let length = self
            .head
            .as_ref()
            .and_then(|(_, h)| h.get("content-length"));
        let whole = match length {
            Some(n) if !self.bodiless => n.parse() == Ok(self.received),
            _ => true,
        };
        self.finish(match whole {
            true => Ok(()),
            false => Err(Error::Failed(protocol("the body has the wrong length"))),
        });
    }

    /// Take in a decoded header block; an error is the response's fault.
    fn on_headers(&mut self, list: Vec<(String, String)>, end: bool) -> Result<(), &'static str> {
        let mut status = None;
        let mut headers = Headers::default();
        for (k, v) in list {
            if v.contains(['\r', '\n', '\0']) {
                return Err("a header value with a line break");
            }
            if k.starts_with(':') {
                if k != ":status" || status.is_some() || !headers.0.is_empty() {
                    return Err("bad pseudo-header");
                }
                let three = v.len() == 3 && v.bytes().all(|b| b.is_ascii_digit());
                status = v.parse::<u16>().ok().filter(|s| three && *s >= 100);
                if status.is_none() {
                    return Err("bad status");
                }
                continue;
            }
            let token = |b: u8| b.is_ascii_graphic() && !b"\"(),/:;<=>?@[\\]{}".contains(&b);
            if k.is_empty() || !k.bytes().all(|b| token(b) && !b.is_ascii_uppercase()) {
                return Err("bad header name");
            }
            if matches!(
                k.as_str(),
                "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "upgrade"
            ) {
                return Err("a header of HTTP/1.1's");
            }
            headers.0.push((k, v.trim().to_string()));
        }
        match (status, &self.head) {
            // trailers: read past, like in HTTP/1.1
            (None, Some(_)) if end => {}
            (Some(100 | 102..=199), None) if !end => {
                self.interim += 1;
                if self.interim > MAX_INTERIM {
                    return Err("too many interim (1xx) responses");
                }
                return Ok(());
            }
            (Some(s @ 200..), None) => {
                self.bodiless |= matches!(s, 204 | 304);
                self.head = Some((s, headers));
                self.done.notify_all();
            }
            _ => return Err("misplaced headers"),
        }
        if end {
            self.complete();
        }
        Ok(())
    }
}

impl State {
    fn on_headers(&mut self, b: Block, decoder: &mut Decoder) -> Result<(), Fatal> {
        // decoded even when nobody waits for it: the table must keep up
        let list = match decoder.decode(&b.bytes, MAX_HEAD) {
            Ok(l) => l,
            Err(e) => return fatal(COMPRESSION_ERROR, e.0),
        };
        let Some(st) = self.streams.get_mut(&b.id) else {
            return Ok(());
        };
        if st.outcome.is_some() {
            return Ok(());
        }
        st.active = Instant::now();
        self.idle_frames = 0;
        if let Err(why) = st.on_headers(list, b.end) {
            st.finish(Err(Error::Failed(protocol(why))));
            reset(b.id, PROTOCOL_ERROR, &mut self.queue);
        }
        Ok(())
    }

    fn set(&mut self, id: u16, v: usize) -> Result<(), Fatal> {
        match id {
            1 => {
                // only the smallest and the last one matter
                self.table_sizes.push(v);
                if self.table_sizes.len() > 2 {
                    let low = self.table_sizes.iter().copied().min().unwrap_or(v);
                    self.table_sizes = vec![low, v];
                }
            }
            3 => self.max_streams = v.min(MAX_STREAMS),
            4 => {
                if v as i64 > MAX_WINDOW {
                    return fatal(FLOW_CONTROL_ERROR, "bad window");
                }
                let change = v as i64 - self.peer_window;
                self.peer_window = v as i64;
                for st in self.streams.values_mut() {
                    st.send_window += change;
                    if st.send_window > MAX_WINDOW {
                        return fatal(FLOW_CONTROL_ERROR, "bad window");
                    }
                }
            }
            5 => {
                if !(16_384..1 << 24).contains(&v) {
                    return fatal(PROTOCOL_ERROR, "bad frame size");
                }
                self.peer_frame = v;
            }
            _ => {}
        }
        Ok(())
    }
}
