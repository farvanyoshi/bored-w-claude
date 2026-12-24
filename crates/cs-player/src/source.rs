//! A file that is read while it downloads.
//!
//! A thread keeps the connection and stays some way ahead of the reader.
//! What has arrived is kept in blocks up to a limit; the blocks furthest
//! from the reader go first. Reading somewhere else opens a new connection
//! there, if the server can do that.

use crate::lock;
use cs_media::{Error, Result, Source};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

/// How a file is fetched.
pub trait Loader: Send {
    /// Ask for the file from byte `from` on.
    fn open(&mut self, from: u64) -> std::result::Result<Opened, String>;
}

/// The answer to a request.
pub struct Opened {
    /// The byte the stream starts at: what was asked for, or 0 if the
    /// server can only send all of it.
    pub start: u64,
    /// The size of the whole file, if known.
    pub size: Option<u64>,
    pub stream: Box<dyn Stream>,
}

/// Bytes on their way.
pub trait Stream: Send {
    /// The next piece, `None` at the end. Fails soon after the player that
    /// reads it has gone.
    fn read(&mut self) -> std::result::Result<Option<Vec<u8>>, String>;
}

/// Where a player gets its media from, as its owner sees it.
pub(crate) trait Input: Send + Sync {
    fn quit(&self);
    /// Make a waiting read return at once with [`Error::Interrupted`], and
    /// those after it until this is taken back.
    fn interrupt(&self, on: bool);
    fn set_playing(&self, on: bool);
    /// The parts that are there, in seconds, for media of this length.
    fn buffered(&self, duration: Option<f64>) -> Vec<(f64, f64)>;
    /// The length, if it can change.
    fn duration(&self) -> Option<Option<f64>> {
        None
    }
    fn is_waiting(&self) -> bool;
}

const BLOCK: u64 = 64 << 10;
/// Most of a file that is kept.
const KEEP: usize = 48 << 20;
/// How far the download runs ahead while playing, and while not.
const AHEAD: u64 = 12 << 20;
const AHEAD_IDLE: u64 = 1 << 20;
/// Bytes that are read and dropped rather than asking again from there.
const SKIP: u64 = 512 << 10;
/// Failed connections in a row that are tried again.
const RETRIES: u32 = 2;

#[derive(Default)]
struct State {
    /// Block number → its bytes; only the block being written and the last
    /// one are short.
    blocks: BTreeMap<u64, Vec<u8>>,
    size: Option<u64>,
    /// Where the reader is, or waits.
    want: u64,
    waiting: bool,
    playing: bool,
    /// Nothing more comes, for this reason.
    failed: Option<String>,
    quit: bool,
}

impl State {
    /// The first byte at or after `pos` that is not there; the end of the
    /// file if all is.
    fn gap(&self, pos: u64) -> u64 {
        let mut n = pos / BLOCK;
        let mut at = pos;
        while let Some(b) = self.blocks.get(&n) {
            let end = n * BLOCK + b.len() as u64;
            if end <= at && end < (n + 1) * BLOCK {
                break;
            }
            at = at.max(end);
            if (b.len() as u64) < BLOCK {
                break;
            }
            n += 1;
        }
        at
    }

    /// Put `data`, which starts at `pos`, where it belongs. A piece that
    /// starts in the middle of a block that is not there is cut.
    fn store(&mut self, mut pos: u64, mut data: &[u8]) {
        while !data.is_empty() {
            let (n, off) = (pos / BLOCK, (pos % BLOCK) as usize);
            let here = data.len().min(BLOCK as usize - off);
            let b = if off == 0 {
                Some(self.blocks.entry(n).or_default())
            } else {
                self.blocks.get_mut(&n)
            };
            if let Some(b) = b.filter(|b| b.len() >= off) {
                let have = b.len() - off;
                if have < here {
                    b.extend_from_slice(&data[have..here]);
                }
            }
            pos += here as u64;
            data = &data[here..];
        }
        while self.blocks.len() > KEEP / BLOCK as usize {
            let want = self.want / BLOCK;
            let (Some((&first, _)), Some((&last, _))) =
                (self.blocks.first_key_value(), self.blocks.last_key_value())
            else {
                break;
            };
            // the end of the file, which has an index in many formats, is
            // worth no more than the rest
            let far = if want.saturating_sub(first) >= last.saturating_sub(want) {
                first
            } else {
                last
            };
            self.blocks.remove(&far);
        }
    }
}

#[derive(Default)]
pub(crate) struct Download {
    state: Mutex<State>,
    /// The reader has something, or the thread has something to do.
    changed: Condvar,
    interrupt: AtomicBool,
}

impl Download {
    pub fn start(loader: Box<dyn Loader>) -> Arc<Download> {
        let d = Arc::new(Download::default());
        let me = d.clone();
        let thread = std::thread::Builder::new()
            .name("media-load".into())
            .stack_size(1 << 20);
        let r = thread.spawn(move || {
            let r = crate::contained(|| me.run(loader));
            if let Err(e) = r.and_then(|r| r) {
                lock(&me.state).failed = Some(e);
            }
            me.changed.notify_all();
        });
        if let Err(e) = r {
            lock(&d.state).failed = Some(e.to_string());
        }
        d
    }

    /// The download thread.
    fn run(&self, mut loader: Box<dyn Loader>) -> std::result::Result<(), String> {
        let mut open: Option<(u64, Box<dyn Stream>)> = None;
        let mut failures = 0;
        loop {
            // what is needed next
            let mut s = lock(&self.state);
            let from = loop {
                if s.quit {
                    return Ok(());
                }
                let gap = s.gap(s.want);
                let ahead = if s.playing { AHEAD } else { AHEAD_IDLE };
                let done = s.size.is_some_and(|z| gap >= z);
                if !done && gap < s.want + ahead {
                    break gap;
                }
                if done {
                    // the connection is of no more use
                    open = None;
                }
                s = self.changed.wait(s).unwrap_or_else(PoisonError::into_inner);
            };
            // go on where a block breaks off, or start a new one
            let n = from / BLOCK;
            let begin = n * BLOCK + s.blocks.get(&n).map_or(0, |b| b.len() as u64);
            drop(s);
            let near = |at: u64| at <= begin && begin - at <= SKIP;
            let (mut at, mut stream) = match open.take() {
                Some((at, s)) if near(at) => (at, s),
                _ => match loader.open(begin) {
                    Ok(o) => {
                        if let Some(size) = o.size {
                            lock(&self.state).size = Some(size);
                        }
                        (o.start, o.stream)
                    }
                    Err(e) => {
                        failures += 1;
                        if failures > RETRIES {
                            return Err(e);
                        }
                        continue;
                    }
                },
            };
            match stream.read() {
                Ok(Some(data)) => {
                    failures = 0;
                    if cs_mem::would_exceed(data.len()) {
                        return Err(cs_mem::OOM.into());
                    }
                    let mut s = lock(&self.state);
                    // only near the reader: a server that sends everything
                    // from the start must not push out what is needed
                    let end = at + data.len() as u64;
                    if end + SKIP >= s.want {
                        s.store(at, &data);
                    }
                    at = end;
                    drop(s);
                    open = Some((at, stream));
                    self.changed.notify_all();
                }
                Ok(None) => {
                    let mut s = lock(&self.state);
                    match s.size {
                        // cut short: ask for the rest
                        Some(z) if at < z => {
                            failures += 1;
                            if failures > RETRIES {
                                return Err("the file ends early".into());
                            }
                        }
                        Some(_) => {}
                        None => s.size = Some(at),
                    }
                    drop(s);
                    self.changed.notify_all();
                }
                Err(e) => {
                    failures += 1;
                    if failures > RETRIES {
                        return Err(e);
                    }
                }
            }
        }
    }
}

impl Input for Download {
    fn quit(&self) {
        lock(&self.state).quit = true;
        self.changed.notify_all();
    }

    fn interrupt(&self, on: bool) {
        self.interrupt.store(on, Ordering::SeqCst);
        // with the lock, so that a reader about to wait does not miss it
        drop(lock(&self.state));
        self.changed.notify_all();
    }

    fn set_playing(&self, on: bool) {
        lock(&self.state).playing = on;
        self.changed.notify_all();
    }

    /// (About: as if every second had as many bytes.)
    fn buffered(&self, duration: Option<f64>) -> Vec<(f64, f64)> {
        let s = lock(&self.state);
        let (Some(size), Some(d)) = (s.size.filter(|&s| s > 0), duration) else {
            return Vec::new();
        };
        let mut out: Vec<(u64, u64)> = Vec::new();
        for (n, b) in &s.blocks {
            let (from, to) = (n * BLOCK, n * BLOCK + b.len() as u64);
            match out.last_mut() {
                Some(l) if l.1 == from => l.1 = to,
                _ => out.push((from, to)),
            }
        }
        let time = |at: u64| at.min(size) as f64 / size as f64 * d;
        out.iter().map(|&(a, b)| (time(a), time(b))).collect()
    }

    fn is_waiting(&self) -> bool {
        lock(&self.state).waiting
    }
}

/// The reader's end.
pub(crate) struct Reading(pub Arc<Download>);

impl Reading {
    /// Wait until `f` has an answer.
    fn wait<T>(&self, mut f: impl FnMut(&mut State) -> Option<T>) -> Result<T> {
        let d = &self.0;
        let mut s = lock(&d.state);
        loop {
            if d.interrupt.load(Ordering::SeqCst) || s.quit {
                s.waiting = false;
                return Err(Error::Interrupted);
            }
            if let Some(v) = f(&mut s) {
                s.waiting = false;
                return Ok(v);
            }
            if let Some(e) = &s.failed {
                return Err(Error::Io(e.clone()));
            }
            s.waiting = true;
            s = d.changed.wait(s).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Source for Reading {
    fn size(&mut self) -> Result<Option<u64>> {
        // known with the first answer; a server that does not say makes
        // this wait for all of the file only if it is short
        self.wait(|s| match s.size {
            Some(z) => Some(Some(z)),
            None if !s.blocks.is_empty() => Some(None),
            None => None,
        })
    }

    fn read_at(&mut self, pos: u64, buf: &mut [u8]) -> Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.wait(|s| {
            if s.size.is_some_and(|z| pos >= z) {
                return Some(0);
            }
            if s.want != pos {
                s.want = pos;
                self.0.changed.notify_all();
            }
            let b = s.blocks.get(&(pos / BLOCK))?;
            let b = b.get((pos % BLOCK) as usize..).filter(|b| !b.is_empty())?;
            let n = b.len().min(buf.len());
            buf[..n].copy_from_slice(&b[..n]);
            Some(n)
        })
    }
}
