//! The page process's side of the broker: `cs-net`, `cs-audio` and
//! `cs-block` ask the shell's process instead of the system.

use std::fs::File;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use cs_net::host::{Entry, Host};
use cs_net::http::{ErrorKind, NetError};
use cs_net::Space;

use crate::broker::MAX_SAMPLES;
use crate::proto::{Failed, Refused, Request};
use crate::sys;
use crate::wire::{receive, send, Wire};

struct Broker(UnixStream);

static BROKER: OnceLock<Arc<Broker>> = OnceLock::new();

/// Send what the engine needs through `requests`.
pub(crate) fn install(requests: UnixStream) {
    let broker = Arc::new(Broker(requests));
    let _ = BROKER.set(broker.clone());
    cs_net::host::install(Box::new(Asks(broker.clone())));
    cs_audio::play_elsewhere(|| Some(Box::new(Speakers::open()?)));
    cs_block::shared().defer(Box::new(move |url, kind, document, page| {
        let r = Request::Blocks {
            url: url.to_string(),
            kind,
            document: document.to_string(),
            page: page.to_string(),
        };
        broker.ask(&r).is_ok_and(|(blocked, _)| blocked)
    }));
}

impl Broker {
    fn request(&self, r: &Request) -> io::Result<UnixStream> {
        let (mut mine, theirs) = UnixStream::pair()?;
        sys::send_fd(&self.0, &theirs)?;
        sys::wait_until_arrived(&mine);
        drop(theirs);
        send(&mut mine, r)?;
        Ok(mine)
    }

    fn ask<T: Wire>(&self, r: &Request) -> io::Result<(T, UnixStream)> {
        let mut s = self.request(r)?;
        Ok((receive(&mut s)?, s))
    }
}

struct Asks(Arc<Broker>);

impl Host for Asks {
    fn connect(
        &self,
        name: &str,
        port: u16,
        from: Option<Space>,
    ) -> Result<(TcpStream, Space), NetError> {
        let r = Request::Connect {
            name: name.into(),
            port,
            from,
        };
        let lost = |e: io::Error| NetError::new(ErrorKind::Connect, format!("{name}:{port}: {e}"));
        let (got, s) = self.0.ask::<Result<Space, Refused>>(&r).map_err(lost)?;
        let space = got.map_err(NetError::from)?;
        Ok((TcpStream::from(sys::recv_fd(&s).map_err(lost)?), space))
    }

    fn open(&self, path: &Path) -> io::Result<File> {
        let r = Request::Open(path.into());
        let (got, s) = self.0.ask::<Result<bool, Failed>>(&r)?;
        got?;
        Ok(sys::recv_fd(&s)?.into())
    }

    fn list(&self, path: &Path) -> io::Result<Vec<Entry>> {
        let r = Request::List(path.into());
        let (got, _) = self.0.ask::<Result<Vec<Entry>, Failed>>(&r)?;
        Ok(got?)
    }

    /// (the shell knows the directory)
    fn create(&self, _: &Path, name: &str) -> io::Result<(File, PathBuf)> {
        let r = Request::Create(name.into());
        let (got, s) = self.0.ask::<Result<PathBuf, Failed>>(&r)?;
        let path = got?;
        Ok((sys::recv_fd(&s)?.into(), path))
    }

    fn discard(&self, path: &Path) {
        let _ = self.0.ask::<bool>(&Request::Discard(path.into()));
    }
}

/// The device, in the other process.
struct Speakers {
    to: UnixStream,
    /// Frames still to be played, and when that was.
    left: (usize, Instant),
}

impl Speakers {
    fn open() -> Option<Speakers> {
        let to = BROKER.get()?.request(&Request::Sound).ok()?;
        Some(Speakers {
            to,
            left: (0, Instant::now()),
        })
    }
}

impl cs_audio::Sink for Speakers {
    fn write(&mut self, pcm: &[f32]) -> io::Result<()> {
        for piece in pcm.chunks(MAX_SAMPLES / 4) {
            let mut b = Vec::with_capacity(4 + 4 * piece.len());
            b.extend_from_slice(&(4 * piece.len() as u32).to_le_bytes());
            piece
                .iter()
                .for_each(|v| b.extend_from_slice(&v.to_le_bytes()));
            self.to.write_all(&b)?;
            let mut left = [0; 4];
            self.to.read_exact(&mut left)?;
            self.left = (u32::from_le_bytes(left) as usize, Instant::now());
        }
        Ok(())
    }

    fn delay(&mut self) -> usize {
        let (left, then) = self.left;
        let played = then.elapsed().as_secs_f64() * cs_audio::RATE as f64;
        left.saturating_sub(played as usize)
    }
}
