//! # cs-media — audio and video written from scratch
//!
//! * [`demux`] — files into packets: WebM/Matroska, MP4 (also fragmented),
//!   Ogg, FLAC, MP3 and WAV, read through a [`Source`] so that a file can
//!   still be downloading
//! * [`audio`] — packets into samples: PCM, FLAC, MP3, Vorbis, Opus
//! * [`video`] — packets into pictures: VP8, VP9, AV1 (all in `cs-video`)
//!
//! Everything here reads hostile input: no `unsafe`, sizes are checked
//! before anything is allocated, and every length a file claims is bounded.
#![forbid(unsafe_code)]

pub mod audio;
pub mod demux;
pub mod mux;
pub mod segments;
mod util;
pub mod video;
pub mod webvtt;

/// Why something could not be read or decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The data ended.
    Eof,
    /// Structurally invalid data, with a short reason.
    Invalid(&'static str),
    /// Valid, but uses something we do not implement.
    Unsupported(String),
    /// The file could not be read (a network error, say).
    Io(String),
    /// The reader was told to stop.
    Interrupted,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Eof => write!(f, "unexpected end of data"),
            Error::Invalid(s) => write!(f, "invalid data: {s}"),
            Error::Unsupported(s) => write!(f, "unsupported: {s}"),
            Error::Io(s) => write!(f, "{s}"),
            Error::Interrupted => write!(f, "interrupted"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// Random access to a media file. Reads may block (while the bytes are
/// downloaded); [`Error::Interrupted`] ends a read early.
pub trait Source: Send {
    /// The size of the file, if known.
    fn size(&mut self) -> Result<Option<u64>>;
    /// Read some bytes at `pos`; 0 at the end of the file.
    fn read_at(&mut self, pos: u64, buf: &mut [u8]) -> Result<usize>;
}

/// A file that is already in memory.
pub struct Memory(pub std::sync::Arc<[u8]>);

impl Source for Memory {
    fn size(&mut self) -> Result<Option<u64>> {
        Ok(Some(self.0.len() as u64))
    }
    fn read_at(&mut self, pos: u64, buf: &mut [u8]) -> Result<usize> {
        let from = usize::try_from(pos).map_or(self.0.len(), |p| p.min(self.0.len()));
        let n = buf.len().min(self.0.len() - from);
        buf[..n].copy_from_slice(&self.0[from..from + n]);
        Ok(n)
    }
}

/// How samples are stored in a PCM track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pcm {
    U8,
    I8,
    /// Signed integers of 2, 3 or 4 bytes.
    Int {
        bytes: u8,
        big_endian: bool,
    },
    F32 {
        big_endian: bool,
    },
    F64 {
        big_endian: bool,
    },
    ALaw,
    MuLaw,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Codec {
    Pcm(Pcm),
    Flac,
    Mp3,
    Vorbis,
    Opus,
    Vp8,
    Vp9,
    Av1,
    /// Something else, named for the error message ("H.264", "AAC", …).
    Other(String),
}

impl Codec {
    pub fn is_supported(&self) -> bool {
        !matches!(self, Codec::Other(_))
    }
    pub fn name(&self) -> &str {
        match self {
            Codec::Pcm(_) => "PCM",
            Codec::Flac => "FLAC",
            Codec::Mp3 => "MP3",
            Codec::Vorbis => "Vorbis",
            Codec::Opus => "Opus",
            Codec::Vp8 => "VP8",
            Codec::Vp9 => "VP9",
            Codec::Av1 => "AV1",
            Codec::Other(s) => s,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Audio { rate: u32, channels: u32 },
    Video { width: u32, height: u32 },
}

/// One track of a file.
#[derive(Clone, Debug)]
pub struct Track {
    pub kind: Kind,
    pub codec: Codec,
    /// Codec set-up data, as the codec's WebM mapping defines it.
    pub extra: Vec<u8>,
    /// Audio to drop at the start of the track, in microseconds.
    pub delay_us: i64,
    /// Audio to decode and drop after a seek, in microseconds.
    pub preroll_us: i64,
}

/// One coded frame.
#[derive(Clone, Debug)]
pub struct Packet {
    /// Index into [`demux::Demuxer::tracks`].
    pub track: usize,
    /// Presentation time in microseconds; `None` continues where the
    /// packet before it ended.
    pub pts: Option<i64>,
    pub key: bool,
    /// Audio to drop at the end of the packet, in microseconds.
    pub trim_end_us: i64,
    pub data: Vec<u8>,
}

/// Largest packet a file may contain.
pub const MAX_PACKET: usize = 32 << 20;
/// Most audio channels a track may have.
pub const MAX_CHANNELS: u32 = 8;
/// Highest sample rate a track may have.
pub const MAX_RATE: u32 = 384_000;
