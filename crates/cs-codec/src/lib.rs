//! # cs-codec — compression and image codecs written from scratch
//!
//! * [`base64`] — RFC 4648 encode/decode
//! * [`crc32`], [`adler32`] — checksums used by PNG, gzip and zlib
//! * [`inflate`] — RFC 1951 DEFLATE decoder (stored/fixed/dynamic blocks)
//! * [`deflate`] — RFC 1951 encoder: LZ77 hash chains + dynamic Huffman
//! * [`zlib`], [`gzip`] — RFC 1950 / RFC 1952 container formats
//! * [`png`] — PNG decoder (all color types, bit depths, Adam7) and encoder
//!
//! No external crates are used.

pub mod adler32;
pub mod base64;
pub mod bits;
pub mod crc32;
pub mod deflate;
pub mod gzip;
pub mod huffman;
pub mod inflate;
pub mod png;
pub mod zlib;

/// A decoded image: tightly packed RGBA8, row-major.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Errors produced by the decoders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodecError {
    /// Input ended before the format said it would.
    Truncated,
    /// Structurally invalid data, with a short reason.
    Invalid(&'static str),
    /// Valid but uses a feature we do not implement.
    Unsupported(&'static str),
    /// Output would exceed the configured safety limit.
    TooLarge,
}

impl std::fmt::Display for CodecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CodecError::Truncated => write!(f, "truncated data"),
            CodecError::Invalid(s) => write!(f, "invalid data: {s}"),
            CodecError::Unsupported(s) => write!(f, "unsupported: {s}"),
            CodecError::TooLarge => write!(f, "output too large"),
        }
    }
}

impl std::error::Error for CodecError {}

pub type Result<T> = std::result::Result<T, CodecError>;
