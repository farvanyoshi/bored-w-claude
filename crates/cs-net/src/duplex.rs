//! A connection, encrypted or not, that one thread reads while another one
//! writes (HTTP/2, WebSocket).

use std::io::{ErrorKind as Io, Read, Write};
use std::net::TcpStream;
use std::sync::Mutex;

use crate::http::{ErrorKind, NetError};
use crate::lock;

pub(crate) struct Duplex {
    /// What is read here goes through [`Duplex::decrypt`].
    pub sock: TcpStream,
    tls: Option<Mutex<rustls::ClientConnection>>,
}

impl Duplex {
    pub fn new(sock: TcpStream, tls: Option<rustls::ClientConnection>) -> Duplex {
        let tls = tls.map(|mut t| {
            // what we write is sent at once, so nothing piles up
            t.set_buffer_limit(None);
            Mutex::new(t)
        });
        Duplex { sock, tls }
    }

    /// Send all of `bytes`; only one thread at a time may. When the socket
    /// takes nothing for as long as its timeout, `patient` decides.
    pub fn send(&self, bytes: &[u8], patient: impl Fn() -> bool) -> std::io::Result<()> {
        let mut out = Vec::new();
        let mut left = bytes;
        if let Some(tls) = &self.tls {
            out.reserve(bytes.len() + 64);
            let mut t = lock(tls);
            t.writer().write_all(bytes)?;
            while t.wants_write() {
                t.write_tls(&mut out)?;
            }
            left = &out;
        }
        while !left.is_empty() {
            match (&self.sock).write(left) {
                Ok(0) => return Err(Io::WriteZero.into()),
                Ok(n) => left = &left[n..],
                Err(e) if e.kind() == Io::Interrupted => {}
                Err(e) if matches!(e.kind(), Io::WouldBlock | Io::TimedOut) && patient() => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Append what `raw` decrypts to (or `raw` itself without TLS). With
    /// nothing in `raw`: what the handshake left behind.
    pub fn decrypt(&self, mut raw: &[u8], out: &mut Vec<u8>) -> Result<(), NetError> {
        let Some(tls) = &self.tls else {
            out.extend_from_slice(raw);
            return Ok(());
        };
        let failed = |e: String| NetError::new(ErrorKind::Tls, e);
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
}
