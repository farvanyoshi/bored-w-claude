//! zlib container (RFC 1950): 2-byte header, DEFLATE data, Adler-32 trailer.

use crate::adler32::adler32;
use crate::{deflate, inflate, CodecError, Result};

/// Compress into a zlib stream.
pub fn compress(data: &[u8], level: u8) -> Vec<u8> {
    let flg = match level {
        0 | 1 => 0x01,
        2..=5 => 0x5E,
        6 => 0x9C,
        _ => 0xDA,
    };
    let body = deflate::compress(data, level);
    let mut out = Vec::with_capacity(body.len() + 6);
    out.push(0x78);
    out.push(flg);
    out.extend_from_slice(&body);
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

/// Decompress a zlib stream (checksum verified).
pub fn decompress(data: &[u8]) -> Result<Vec<u8>> {
    decompress_limit(data, inflate::DEFAULT_LIMIT)
}

pub fn decompress_limit(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    if data.len() < 2 {
        return Err(CodecError::Truncated);
    }
    let (cmf, flg) = (data[0], data[1]);
    if cmf & 0x0F != 8 || cmf >> 4 > 7 || ((cmf as u16) << 8 | flg as u16) % 31 != 0 {
        return Err(CodecError::Invalid("zlib header"));
    }
    if flg & 0x20 != 0 {
        return Err(CodecError::Unsupported("zlib preset dictionary"));
    }
    let (out, used) = inflate::decompress_partial(&data[2..], limit)?;
    let trailer = &data[2 + used..];
    if trailer.len() >= 4 {
        let want = u32::from_be_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
        if want != adler32(&out) {
            return Err(CodecError::Invalid("zlib adler32 mismatch"));
        }
    }
    Ok(out)
}

/// True if `data` starts with a plausible zlib header (used to tell zlib
/// from raw DEFLATE for HTTP `Content-Encoding: deflate`).
pub fn looks_like_zlib(data: &[u8]) -> bool {
    data.len() >= 2
        && data[0] & 0x0F == 8
        && data[0] >> 4 <= 7
        && ((data[0] as u16) << 8 | data[1] as u16) % 31 == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn python_zlib_stream() {
        // zlib.compress(b"hello hello hello hello")
        let z = [
            0x78, 0x9c, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x57, 0xc8, 0x40, 0x27, 0x01, 0x68, 0x03,
            0x08, 0xb1,
        ];
        assert_eq!(decompress(&z).unwrap(), b"hello hello hello hello");
        let ours = compress(b"hello hello hello hello", 6);
        assert!(looks_like_zlib(&ours));
        assert_eq!(decompress(&ours).unwrap(), b"hello hello hello hello");
    }
}
