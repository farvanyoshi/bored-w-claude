//! What pages need from the operating system: connections to servers, and
//! the user's files. Everything that serves a page asks for them here, so
//! that a process that may not get them itself can ask another one
//! ([`install`]; see the crate `cs-remote`).

use std::fs::File;
use std::io::{self, ErrorKind as Io};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use crate::http::{may_reach, ErrorKind, NetError};
use crate::Space;

/// Something in a directory.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    /// It is a directory, or a link to one.
    pub is_dir: bool,
    pub is_link: bool,
    /// It is a regular file itself.
    pub is_file: bool,
}

pub trait Host: Send + Sync {
    /// Connect to `name`, but to none of its addresses that a page `from`
    /// somewhere may not reach.
    fn connect(
        &self,
        name: &str,
        port: u16,
        from: Option<Space>,
    ) -> Result<(TcpStream, Space), NetError> {
        let addrs = (name, port)
            .to_socket_addrs()
            .map_err(|e| NetError::new(ErrorKind::Dns, format!("{name}: {e}")))?;
        reach(name, addrs, from)
    }

    /// Open a regular file to read. A directory is the error
    /// `IsADirectory`.
    fn open(&self, path: &Path) -> io::Result<File> {
        // (looked at first: opening a pipe would wait for its writer)
        regular(&std::fs::metadata(path)?)?;
        File::open(path)
    }

    /// What is in the directory `path`, unsorted.
    fn list(&self, path: &Path) -> io::Result<Vec<Entry>> {
        let entry = |e: std::fs::DirEntry| {
            let kind = e.file_type().ok()?;
            Some(Entry {
                name: e.file_name().to_string_lossy().into_owned(),
                is_dir: e.path().is_dir(),
                is_link: kind.is_symlink(),
                is_file: kind.is_file(),
            })
        };
        Ok(std::fs::read_dir(path)?
            .flatten()
            .filter_map(entry)
            .collect())
    }

    /// Make a new file for a download called `name` in `dir`.
    fn create(&self, dir: &Path, name: &str) -> io::Result<(File, PathBuf)> {
        crate::download::create(dir, name)
    }

    /// Take back what [`Host::create`] made.
    fn discard(&self, path: &Path) {
        let _ = std::fs::remove_file(path);
    }
}

/// This process asks the system itself.
pub struct Direct;

impl Host for Direct {}

static HOST: OnceLock<Box<dyn Host>> = OnceLock::new();

/// Ask `host` from now on. Only the first one counts.
pub fn install(host: Box<dyn Host>) {
    let _ = HOST.set(host);
}

pub fn host() -> &'static dyn Host {
    HOST.get().map_or(&Direct, |h| &**h)
}

/// May a page be given this? A device or a pipe never ends, or never
/// answers.
pub fn regular(meta: &std::fs::Metadata) -> io::Result<()> {
    if meta.is_dir() {
        return Err(Io::IsADirectory.into());
    }
    match meta.is_file() {
        true => Ok(()),
        false => Err(io::Error::new(Io::Unsupported, "not a regular file")),
    }
}

/// Connect to the first of `addrs` that answers and that a page `from`
/// somewhere may reach.
pub(crate) fn reach(
    name: &str,
    addrs: impl Iterator<Item = SocketAddr>,
    from: Option<Space>,
) -> Result<(TcpStream, Space), NetError> {
    let mut last = None;
    for a in addrs {
        let space = Space::of(a.ip());
        if let Err(e) = may_reach(from, space, name) {
            last = Some(e);
            continue;
        }
        match TcpStream::connect_timeout(&a, Duration::from_secs(15)) {
            Ok(s) => return Ok((s, space)),
            Err(e) => {
                let e = format!("{name}:{}: {e}", a.port());
                last = Some(NetError::new(ErrorKind::Connect, e));
            }
        }
    }
    Err(last.unwrap_or_else(|| NetError::new(ErrorKind::Dns, format!("{name}: no addresses"))))
}
