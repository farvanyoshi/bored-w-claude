//! gzip container (RFC 1952), including multi-member streams.

use crate::crc32::crc32;
use crate::{deflate, inflate, CodecError, Result};

const FTEXT: u8 = 1;
const FHCRC: u8 = 2;
const FEXTRA: u8 = 4;
const FNAME: u8 = 8;
const FCOMMENT: u8 = 16;

pub fn compress(data: &[u8], level: u8) -> Vec<u8> {
    let mut out = vec![
        0x1f,
        0x8b,
        8,
        0,
        0,
        0,
        0,
        0,
        if level >= 9 { 2 } else { 0 },
        255,
    ];
    out.extend_from_slice(&deflate::compress(data, level));
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

pub fn decompress(data: &[u8]) -> Result<Vec<u8>> {
    decompress_limit(data, inflate::DEFAULT_LIMIT)
}

pub fn decompress_limit(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut pos = 0;
    loop {
        let rest = &data[pos..];
        if rest.len() < 10 {
            return Err(CodecError::Truncated);
        }
        if rest[0] != 0x1f || rest[1] != 0x8b {
            return Err(CodecError::Invalid("gzip magic"));
        }
        if rest[2] != 8 {
            return Err(CodecError::Unsupported("gzip compression method"));
        }
        let flg = rest[3];
        let _ = FTEXT;
        let mut p = 10;
        if flg & FEXTRA != 0 {
            if rest.len() < p + 2 {
                return Err(CodecError::Truncated);
            }
            let xlen = u16::from_le_bytes([rest[p], rest[p + 1]]) as usize;
            p += 2 + xlen;
        }
        for flag in [FNAME, FCOMMENT] {
            if flg & flag != 0 {
                while p < rest.len() && rest[p] != 0 {
                    p += 1;
                }
                p += 1;
            }
        }
        if flg & FHCRC != 0 {
            p += 2;
        }
        if p > rest.len() {
            return Err(CodecError::Truncated);
        }
        let (member, used) =
            inflate::decompress_partial(&rest[p..], limit.saturating_sub(out.len()))?;
        let t = p + used;
        if rest.len() >= t + 8 {
            let crc = u32::from_le_bytes([rest[t], rest[t + 1], rest[t + 2], rest[t + 3]]);
            if crc != crc32(&member) {
                return Err(CodecError::Invalid("gzip crc mismatch"));
            }
        }
        out.extend_from_slice(&member);
        pos += t + 8;
        // Another member follows only if its magic is there (ignore padding).
        if pos + 2 > data.len() || data[pos] != 0x1f || data[pos + 1] != 0x8b {
            break;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip_and_multimember() {
        let a = compress(b"hello ", 6);
        let b = compress(b"world", 1);
        let mut both = a.clone();
        both.extend_from_slice(&b);
        assert_eq!(decompress(&a).unwrap(), b"hello ");
        assert_eq!(decompress(&both).unwrap(), b"hello world");
    }
    #[test]
    fn python_gzip_with_name() {
        // gzip.compress-like stream with FNAME "a.txt", body "abcabcabc"
        let mut g = vec![0x1f, 0x8b, 8, FNAME, 0, 0, 0, 0, 0, 3];
        g.extend_from_slice(b"a.txt\0");
        g.extend_from_slice(&crate::deflate::compress(b"abcabcabc", 6));
        g.extend_from_slice(&crc32(b"abcabcabc").to_le_bytes());
        g.extend_from_slice(&9u32.to_le_bytes());
        assert_eq!(decompress(&g).unwrap(), b"abcabcabc");
    }
}
