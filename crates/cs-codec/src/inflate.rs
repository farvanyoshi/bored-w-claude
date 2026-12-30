//! DEFLATE decoder (RFC 1951).

use crate::bits::BitReader;
use crate::huffman::Decoder;
use crate::{CodecError, Result};

pub(crate) const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
pub(crate) const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
pub(crate) const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
pub(crate) const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
/// Order in which code-length code lengths are stored.
pub(crate) const CL_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// Default output cap (protects against decompression bombs).
pub const DEFAULT_LIMIT: usize = 1 << 30;

/// Decompress a raw DEFLATE stream.
pub fn decompress(data: &[u8]) -> Result<Vec<u8>> {
    decompress_partial(data, DEFAULT_LIMIT).map(|(v, _)| v)
}

/// Decompress a raw DEFLATE stream that may be followed by other data.
/// Returns the output and the number of input bytes consumed.
pub fn decompress_partial(data: &[u8], limit: usize) -> Result<(Vec<u8>, usize)> {
    let mut out = Vec::with_capacity((data.len() * 3).min(limit).min(64 << 20));
    let mut br = BitReader::new(data);
    loop {
        let bfinal = br.bits(1);
        let btype = br.bits(2);
        br.check()?;
        match btype {
            0 => {
                br.align();
                let len = br.bits(16);
                let nlen = br.bits(16);
                br.check()?;
                if len != !nlen & 0xFFFF {
                    return Err(CodecError::Invalid("stored block length"));
                }
                if out.len() + len as usize > limit {
                    return Err(CodecError::TooLarge);
                }
                br.read_aligned_bytes(len as usize, &mut out)?;
            }
            1 => {
                let (lit, dist) = fixed_decoders();
                inflate_block(&mut br, &mut out, lit, dist, limit)?;
            }
            2 => {
                let (lit, dist) = read_dynamic_tables(&mut br)?;
                inflate_block(&mut br, &mut out, &lit, &dist, limit)?;
            }
            _ => return Err(CodecError::Invalid("block type 3")),
        }
        if bfinal == 1 {
            break;
        }
    }
    br.check()?;
    Ok((out, br.byte_position()))
}

pub(crate) fn fixed_decoders() -> (&'static Decoder, &'static Decoder) {
    use std::sync::OnceLock;
    static FIXED: OnceLock<(Decoder, Decoder)> = OnceLock::new();
    let (l, d) = FIXED.get_or_init(|| {
        let mut lengths = [0u8; 288];
        lengths[..144].fill(8);
        lengths[144..256].fill(9);
        lengths[256..280].fill(7);
        lengths[280..].fill(8);
        let lit = Decoder::new(&lengths).expect("fixed lit table");
        let dist = Decoder::new(&[5u8; 30]).expect("fixed dist table");
        (lit, dist)
    });
    (l, d)
}

pub(crate) fn read_dynamic_tables(br: &mut BitReader) -> Result<(Decoder, Decoder)> {
    let hlit = br.bits(5) as usize + 257;
    let hdist = br.bits(5) as usize + 1;
    let hclen = br.bits(4) as usize + 4;
    if hlit > 286 || hdist > 30 {
        return Err(CodecError::Invalid("too many length or distance codes"));
    }
    let mut cl_lengths = [0u8; 19];
    for &idx in CL_ORDER.iter().take(hclen) {
        cl_lengths[idx] = br.bits(3) as u8;
    }
    br.check()?;
    let cl = Decoder::new(&cl_lengths)?;
    let mut lengths = vec![0u8; hlit + hdist];
    let mut i = 0;
    while i < hlit + hdist {
        let sym = cl.decode(br)?;
        match sym {
            0..=15 => {
                lengths[i] = sym as u8;
                i += 1;
            }
            16 => {
                if i == 0 {
                    return Err(CodecError::Invalid("repeat with no previous length"));
                }
                let prev = lengths[i - 1];
                let n = 3 + br.bits(2) as usize;
                if i + n > lengths.len() {
                    return Err(CodecError::Invalid("code lengths overflow"));
                }
                lengths[i..i + n].fill(prev);
                i += n;
            }
            17 | 18 => {
                let n = if sym == 17 {
                    3 + br.bits(3) as usize
                } else {
                    11 + br.bits(7) as usize
                };
                if i + n > lengths.len() {
                    return Err(CodecError::Invalid("code lengths overflow"));
                }
                i += n; // already zero
            }
            _ => return Err(CodecError::Invalid("code length symbol")),
        }
        br.check()?;
    }
    if lengths[256] == 0 {
        return Err(CodecError::Invalid("missing end-of-block code"));
    }
    let lit = Decoder::new(&lengths[..hlit])?;
    let dist = Decoder::new(&lengths[hlit..])?;
    Ok((lit, dist))
}

fn inflate_block(
    br: &mut BitReader,
    out: &mut Vec<u8>,
    lit: &Decoder,
    dist: &Decoder,
    limit: usize,
) -> Result<()> {
    loop {
        let sym = lit.decode(br)? as usize;
        if sym < 256 {
            if out.len() >= limit {
                return Err(CodecError::TooLarge);
            }
            out.push(sym as u8);
            // past the end the reader yields zeros, which may decode for ever
            br.check()?;
            continue;
        }
        if sym == 256 {
            br.check()?;
            return Ok(());
        }
        let li = sym - 257;
        if li >= 29 {
            return Err(CodecError::Invalid("length symbol"));
        }
        let len = LENGTH_BASE[li] as usize + br.bits(LENGTH_EXTRA[li] as u32) as usize;
        let ds = dist.decode(br)? as usize;
        if ds >= 30 {
            return Err(CodecError::Invalid("distance symbol"));
        }
        let d = DIST_BASE[ds] as usize + br.bits(DIST_EXTRA[ds] as u32) as usize;
        br.check()?;
        if d > out.len() {
            return Err(CodecError::Invalid("distance too far back"));
        }
        if out.len() + len > limit {
            return Err(CodecError::TooLarge);
        }
        let start = out.len() - d;
        if d >= len {
            out.extend_from_within(start..start + len);
        } else {
            for k in 0..len {
                let b = out[start + k];
                out.push(b);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_short_stream_is_not_decoded_for_ever() {
        // 114 bytes the fuzzer found: their zero-bit tail decodes to output
        let data = include_bytes!("../../cs-fuzz/corpus/inflate/cut-short-stream.in");
        let result = decompress_partial(data, 1 << 20);
        assert!(matches!(result, Err(CodecError::Truncated)), "{result:?}");
    }
    #[test]
    fn stored_and_fixed() {
        // "Hello" in a stored block
        let stored = [0x01, 0x05, 0x00, 0xFA, 0xFF, b'H', b'e', b'l', b'l', b'o'];
        assert_eq!(decompress(&stored).unwrap(), b"Hello");
        // zlib.compress(b"hello hello hello hello")[2:-4] (fixed Huffman)
        let fixed = [0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x57, 0xc8, 0x40, 0x27, 0x01];
        assert_eq!(decompress(&fixed).unwrap(), b"hello hello hello hello");
        assert_eq!(decompress(&fixed[..5]), Err(CodecError::Truncated));
    }
}
