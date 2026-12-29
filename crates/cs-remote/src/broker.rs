//! Gets the page process what it may have but can't take: connections,
//! files, sound. Threads of the shell's process do this, so a request never
//! waits for the user interface.

use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;
use std::time::Duration;

use cs_net::host::{Direct, Host};
use cs_net::Url;

use crate::files::Files;
use crate::proto::{Failed, Refused, Request};
use crate::sys;
use crate::wire::{send, weigh};

/// Requests under way at once; more are refused.
const MAX_REQUESTS: usize = 256;
/// Speakers open at once. A page process plays all its sound through one;
/// the rest is room for one that is closing as the next opens.
const MAX_SPEAKERS: usize = 4;
/// Bytes of a request: room for three long addresses.
const MAX_REQUEST: usize = 128 << 10;
/// Bytes of samples taken at a time.
pub(crate) const MAX_SAMPLES: usize = 64 << 10;

/// Answer what comes in on `requests` until the other end is gone.
pub(crate) fn start(requests: UnixStream, files: Arc<Files>) -> io::Result<()> {
    let busy = Arc::new(AtomicUsize::new(0));
    let serve = move || loop {
        let socket = match sys::recv_fd(&requests) {
            Ok(fd) => UnixStream::from(fd),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => continue,
            Err(_) => return,
        };
        sys::arrived(&socket);
        if busy.load(SeqCst) >= MAX_REQUESTS {
            continue;
        }
        busy.fetch_add(1, SeqCst);
        let (files, done) = (files.clone(), busy.clone());
        let answer = move || {
            let _ = answer(socket, &files);
            done.fetch_sub(1, SeqCst);
        };
        if spawn("broker-request", answer).is_err() {
            busy.fetch_sub(1, SeqCst);
        }
    };
    spawn("broker", serve)
}

pub(crate) fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> io::Result<()> {
    // (boxed, so that the code to start a thread is there only once)
    fn start(name: &str, f: Box<dyn FnOnce() + Send>) -> io::Result<()> {
        let thread = std::thread::Builder::new().name(name.into());
        thread.spawn(f).map(|_| ())
    }
    start(name, Box::new(f))
}

fn answer(mut s: UnixStream, files: &Files) -> io::Result<()> {
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    // the answer, and what goes with it
    fn give<T: crate::wire::Wire>(
        s: &mut UnixStream,
        got: Result<(impl AsRawFd, T), Failed>,
    ) -> io::Result<()> {
        match got {
            Ok((fd, v)) => {
                send(s, &Ok::<T, Failed>(v))?;
                sys::send_fd(s, &fd)?;
                sys::wait_until_arrived(s);
                Ok(())
            }
            Err(e) => send(s, &Err::<T, Failed>(e)),
        }
    }
    match weigh(&mut s, MAX_REQUEST)?.0 {
        Request::Connect { name, port, from } => match Direct.connect(&name, port, from) {
            Ok((socket, space)) => {
                send(&mut s, &Ok::<_, Refused>(space))?;
                sys::send_fd(&s, &socket)?;
                sys::wait_until_arrived(&s);
                Ok(())
            }
            Err(e) => send(&mut s, &Err::<cs_net::Space, _>(Refused::from(e))),
        },
        Request::Open(path) => {
            let got = files.open(&path).map(|f| (f, true));
            give(&mut s, got.map_err(Failed::from))
        }
        Request::List(path) => send(&mut s, &files.list(&path).map_err(Failed::from)),
        Request::Create(name) => {
            let got = files.create(&name);
            give(&mut s, got.map_err(Failed::from))
        }
        Request::Discard(path) => {
            files.discard(&path);
            send(&mut s, &true)
        }
        Request::Blocks {
            url,
            kind,
            document,
            page,
        } => {
            let urls = [url, document, page].map(|u| Url::parse(&u));
            let blocked = match &urls {
                [Ok(url), Ok(document), Ok(page)] => {
                    cs_block::shared().blocks(url, kind, document, page)
                }
                _ => false,
            };
            send(&mut s, &blocked)
        }
        Request::Sound => {
            static OPEN: AtomicUsize = AtomicUsize::new(0);
            match Speaker::take(&OPEN) {
                Some(_held) => play(s),
                None => Ok(()),
            }
        }
    }
}

/// One of the [`MAX_SPEAKERS`], given back when it is dropped.
struct Speaker<'a>(&'a AtomicUsize);

impl<'a> Speaker<'a> {
    fn take(open: &'a AtomicUsize) -> Option<Speaker<'a>> {
        let more = |n| (n < MAX_SPEAKERS).then_some(n + 1);
        open.fetch_update(SeqCst, SeqCst, more).ok()?;
        Some(Speaker(open))
    }
}

impl Drop for Speaker<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

/// Samples come as their number of bytes and then themselves; the answer to
/// each piece is how many frames the device still has to play.
fn play(mut s: UnixStream) -> io::Result<()> {
    s.set_read_timeout(None)?;
    let mut device = cs_audio::open_device();
    let mut bytes = Vec::new();
    loop {
        let mut n = [0; 4];
        s.read_exact(&mut n)?;
        let n = u32::from_le_bytes(n) as usize;
        if n > MAX_SAMPLES || n % 8 != 0 {
            return Ok(());
        }
        bytes.resize(n, 0);
        s.read_exact(&mut bytes)?;
        let sample = |b: &[u8]| {
            let v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            if v.is_nan() {
                0.0
            } else {
                v.clamp(-1.0, 1.0)
            }
        };
        let pcm: Vec<f32> = bytes.chunks_exact(4).map(sample).collect();
        device.write(&pcm)?;
        s.write_all(&(device.delay() as u32).to_le_bytes())?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_process_cannot_open_speakers_without_end() {
        let open = AtomicUsize::new(0);
        let mut held: Vec<_> = (0..MAX_SPEAKERS).map(|_| Speaker::take(&open)).collect();
        assert!(held.iter().all(Option::is_some));
        assert!(Speaker::take(&open).is_none());
        held.pop();
        assert!(Speaker::take(&open).is_some());
    }
}
