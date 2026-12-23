//! Media files into packets.

mod flac;
mod mkv;
mod mp3;
mod mp4;
mod ogg;
mod wav;

use crate::{Error, Kind, Packet, Result, Source, Track};

/// Reads one file.
pub trait Demuxer: Send {
    fn tracks(&self) -> &[Track];
    /// Length of the file in microseconds, if it says.
    fn duration_us(&self) -> Option<i64>;
    /// The next packet of any track, in file order; `None` at the end.
    fn next(&mut self) -> Result<Option<Packet>>;
    /// Continue at the last point at or before `us` from which every track
    /// can be decoded.
    fn seek(&mut self, us: i64) -> Result<()>;
    /// Can [`Demuxer::seek`] reach any time?
    fn seekable(&self) -> bool {
        true
    }
}

/// Recognize a file by its first bytes and open it.
pub fn open(source: Box<dyn Source>) -> Result<Box<dyn Demuxer>> {
    let mut r = Reader::new(source);
    let mut head = [0u8; 16];
    let n = r.read_some(&mut head)?;
    let head = &head[..n];
    r.seek(0);
    let has = |at: usize, tag: &[u8]| head.get(at..at + tag.len()) == Some(tag);
    if has(0, &[0x1a, 0x45, 0xdf, 0xa3]) {
        Ok(Box::new(mkv::Mkv::open(r)?))
    } else if has(0, b"OggS") {
        Ok(Box::new(ogg::Ogg::open(r)?))
    } else if has(0, b"RIFF") && has(8, b"WAVE") {
        Ok(Box::new(wav::Wav::open(r)?))
    } else if has(0, b"fLaC") {
        Ok(Box::new(flac::FlacFile::open(r)?))
    } else if [
        b"ftyp", b"styp", b"moov", b"moof", b"mdat", b"free", b"skip", b"wide",
    ]
    .iter()
    .any(|t| has(4, *t))
    {
        Ok(Box::new(mp4::Mp4::open(r)?))
    } else if has(0, b"ID3") || (n >= 2 && head[0] == 0xff && head[1] & 0xe0 == 0xe0) {
        if head[0] == 0xff && head[1] & 0x06 == 0 {
            return Err(Error::Unsupported("AAC".into()));
        }
        Ok(Box::new(mp3::Mp3File::open(r)?))
    } else if has(0, b"#EXTM3U") {
        Err(Error::Unsupported("HLS playlists".into()))
    } else if has(0, b"RIFF") && has(8, b"AVI ") {
        Err(Error::Unsupported("AVI files".into()))
    } else {
        Err(Error::Invalid("not an audio or video file we know"))
    }
}

/// Buffered reads from a [`Source`].
pub(crate) struct Reader {
    source: Box<dyn Source>,
    pos: u64,
    buf: Vec<u8>,
    buf_pos: u64,
}

const CHUNK: usize = 64 << 10;

impl Reader {
    pub fn new(source: Box<dyn Source>) -> Reader {
        Reader {
            source,
            pos: 0,
            buf: Vec::new(),
            buf_pos: 0,
        }
    }

    pub fn pos(&self) -> u64 {
        self.pos
    }

    pub fn seek(&mut self, pos: u64) {
        self.pos = pos;
    }

    pub fn skip(&mut self, n: u64) {
        self.pos = self.pos.saturating_add(n);
    }

    pub fn size(&mut self) -> Result<Option<u64>> {
        self.source.size()
    }

    /// Fills `out` as far as the file goes.
    pub fn read_some(&mut self, out: &mut [u8]) -> Result<usize> {
        let mut done = 0;
        while done < out.len() {
            let end = self.buf_pos + self.buf.len() as u64;
            if self.pos >= self.buf_pos && self.pos < end {
                let at = (self.pos - self.buf_pos) as usize;
                let n = (self.buf.len() - at).min(out.len() - done);
                out[done..done + n].copy_from_slice(&self.buf[at..at + n]);
                done += n;
                self.pos += n as u64;
                continue;
            }
            if out.len() - done >= CHUNK {
                let n = self.source.read_at(self.pos, &mut out[done..])?;
                if n == 0 {
                    break;
                }
                done += n;
                self.pos += n as u64;
                continue;
            }
            self.buf.resize(CHUNK, 0);
            let n = match self.source.read_at(self.pos, &mut self.buf) {
                Ok(n) => n,
                Err(e) => {
                    self.buf.clear();
                    return Err(e);
                }
            };
            self.buf.truncate(n);
            self.buf_pos = self.pos;
            if n == 0 {
                break;
            }
        }
        Ok(done)
    }

    pub fn read_exact(&mut self, out: &mut [u8]) -> Result<()> {
        if self.read_some(out)? < out.len() {
            return Err(Error::Eof);
        }
        Ok(())
    }

    /// Reads `n` bytes, growing the buffer only as data arrives, so that a
    /// lying length costs nothing.
    pub fn read_vec(&mut self, n: usize) -> Result<Vec<u8>> {
        let mut v = Vec::new();
        while v.len() < n {
            let at = v.len();
            v.resize(n.min(at + (1 << 20)), 0);
            self.read_exact(&mut v[at..])?;
        }
        Ok(v)
    }

    pub fn u8(&mut self) -> Result<u8> {
        let mut b = [0];
        self.read_exact(&mut b)?;
        Ok(b[0])
    }
}

/// Validates what a file says about an audio track.
pub(crate) fn audio(rate: u32, channels: u32) -> Result<Kind> {
    if rate == 0 || rate > crate::MAX_RATE {
        return Err(Error::Invalid("sample rate"));
    }
    if channels == 0 || channels > crate::MAX_CHANNELS {
        return Err(Error::Invalid("number of channels"));
    }
    Ok(Kind::Audio { rate, channels })
}

/// A track with nothing special about it.
pub(crate) fn plain(kind: Kind, codec: crate::Codec) -> Track {
    Track {
        kind,
        codec,
        extra: Vec::new(),
        delay_us: 0,
        preroll_us: 0,
    }
}
