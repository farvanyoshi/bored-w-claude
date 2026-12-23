//! # cs-codec — compression and image codecs written from scratch
//!
//! * [`base64`] — RFC 4648 encode/decode
//! * [`crc32`], [`adler32`] — checksums used by PNG, gzip and zlib
//! * [`inflate`] — RFC 1951 DEFLATE decoder (stored/fixed/dynamic blocks)
//! * [`inflate_stream`] — the same for raw, zlib and gzip data that arrives in
//!   pieces
//! * [`deflate`] — RFC 1951 encoder: LZ77 hash chains + dynamic Huffman
//! * [`zlib`], [`gzip`] — RFC 1950 / RFC 1952 container formats
//! * [`zstd`] — Zstandard decoder (RFC 8878)
//! * [`brotli`] — RFC 7932 Brotli decoder
//! * [`bzip2`], [`tar`], [`sha2`] — unpack and check the Chromium download
//! * [`png`] — PNG decoder (all color types, bit depths, Adam7) and encoder
//! * [`jpeg`] — baseline + progressive JPEG decoder
//! * [`gif`] — GIF decoder (LZW, transparency, interlace, animation)
//! * [`bmp`] — BMP decoder
//! * [`sha2`] — SHA-256, SHA-384 and SHA-512
//! * [`webp`] — WebP decoder (lossy VP8, lossless VP8L, alpha, animation)
//!
//! No external crates are used.

pub mod adler32;
pub mod base64;
pub mod bits;
pub mod bmp;
pub mod brotli;
pub mod bzip2;
pub mod crc32;
pub mod deflate;
pub mod gif;
pub mod gzip;
pub mod huffman;
pub mod inflate;
pub mod inflate_stream;
pub mod jpeg;
pub mod png;
pub mod sha2;
pub mod tar;
pub mod webp;
pub mod zlib;
pub mod zstd;

/// A decoded image: tightly packed RGBA8, row-major.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// One frame of an animation, composited onto the canvas.
pub struct Frame {
    pub image: RgbaImage,
    /// Delay before the next frame, in milliseconds.
    pub delay_ms: u32,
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

/// Image formats we can decode, sniffed from magic bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Gif,
    Bmp,
    Webp,
    Svg,
    Unknown,
}

/// The largest image, in pixels, that the decoders accept: 64 megapixels,
/// which is 256 MiB once decoded to RGBA. A header can claim any size, so
/// every decoder checks this before it allocates.
pub const MAX_PIXELS: u64 = 1 << 26;

pub fn sniff_image(data: &[u8]) -> ImageFormat {
    if png::is_png(data) {
        ImageFormat::Png
    } else if jpeg::is_jpeg(data) {
        ImageFormat::Jpeg
    } else if gif::is_gif(data) {
        ImageFormat::Gif
    } else if bmp::is_bmp(data) {
        ImageFormat::Bmp
    } else if webp::is_webp(data) {
        ImageFormat::Webp
    } else if data
        .iter()
        .take(512)
        .skip_while(|b| b.is_ascii_whitespace())
        .take(5)
        .copied()
        .collect::<Vec<u8>>()
        .starts_with(b"<svg")
        || String::from_utf8_lossy(&data[..data.len().min(512)]).contains("<svg")
    {
        ImageFormat::Svg
    } else {
        ImageFormat::Unknown
    }
}

/// Decode any supported image to RGBA.
pub fn decode_image(data: &[u8]) -> Result<RgbaImage> {
    match sniff_image(data) {
        ImageFormat::Png => png::decode(data),
        ImageFormat::Jpeg => jpeg::decode(data),
        ImageFormat::Gif => gif::decode(data),
        ImageFormat::Bmp => bmp::decode(data),
        ImageFormat::Webp => webp::decode(data),
        ImageFormat::Svg => Err(CodecError::Unsupported("SVG")),
        ImageFormat::Unknown => Err(CodecError::Invalid("unknown image format")),
    }
}

/// Intrinsic size without decoding (when the format allows it cheaply).
pub fn image_dimensions(data: &[u8]) -> Result<(u32, u32)> {
    match sniff_image(data) {
        ImageFormat::Png => png::dimensions(data),
        ImageFormat::Jpeg => jpeg::dimensions(data),
        ImageFormat::Gif => gif::dimensions(data),
        ImageFormat::Webp => webp::dimensions(data),
        _ => decode_image(data).map(|i| (i.width, i.height)),
    }
}
