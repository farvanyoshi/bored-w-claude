//! Canonical Huffman codes: length-limited construction (encoder side) and
//! table-driven decoding (decoder side).

use crate::bits::BitReader;
use crate::{CodecError, Result};

pub const MAX_BITS: usize = 15;
const FAST_BITS: u32 = 10;

/// Compute code lengths (<= `max_bits`) for symbol frequencies.
/// Symbols with frequency zero get length zero. If only one symbol is used it
/// gets length 1.
pub fn build_lengths(freqs: &[u32], max_bits: u32) -> Vec<u8> {
    let mut lengths = vec![0u8; freqs.len()];
    let mut syms: Vec<(u32, u16)> = freqs
        .iter()
        .enumerate()
        .filter(|(_, &f)| f > 0)
        .map(|(i, &f)| (f, i as u16))
        .collect();
    let n = syms.len();
    if n == 0 {
        return lengths;
    }
    if n == 1 {
        lengths[syms[0].1 as usize] = 1;
        return lengths;
    }
    syms.sort_unstable();

    // Two-queue Huffman construction over sorted leaves.
    let total = 2 * n - 1;
    let mut weight = vec![0u64; total];
    let mut parent = vec![0usize; total];
    for (i, &(f, _)) in syms.iter().enumerate() {
        weight[i] = f as u64;
    }
    let (mut leaf, mut internal, mut next) = (0usize, n, n);
    let pick = |leaf: &mut usize, internal: &mut usize, next: usize, weight: &[u64]| -> usize {
        if *leaf < n && (*internal >= next || weight[*leaf] <= weight[*internal]) {
            *leaf += 1;
            *leaf - 1
        } else {
            *internal += 1;
            *internal - 1
        }
    };
    while next < total {
        let a = pick(&mut leaf, &mut internal, next, &weight);
        let b = pick(&mut leaf, &mut internal, next, &weight);
        weight[next] = weight[a] + weight[b];
        parent[a] = next;
        parent[b] = next;
        next += 1;
    }
    let mut depth = vec![0u32; total];
    for node in (0..total - 1).rev() {
        depth[node] = depth[parent[node]] + 1;
    }

    // Count codes per length, then enforce the maximum length (the method
    // used by miniz): fold overlong codes into max_bits and repair the
    // Kraft inequality by lengthening shorter codes.
    let mut counts = [0u32; 64];
    for d in depth.iter().take(n) {
        counts[(*d as usize).min(63)] += 1;
    }
    let max = max_bits as usize;
    for i in max + 1..64 {
        counts[max] += counts[i];
        counts[i] = 0;
    }
    let mut kraft: u64 = 0;
    for i in 1..=max {
        kraft += (counts[i] as u64) << (max - i);
    }
    while kraft > 1u64 << max {
        counts[max] -= 1;
        for i in (1..max).rev() {
            if counts[i] > 0 {
                counts[i] -= 1;
                counts[i + 1] += 2;
                break;
            }
        }
        kraft -= 1;
    }
    // Assign shortest lengths to the most frequent symbols.
    let mut j = n;
    for len in 1..=max {
        for _ in 0..counts[len] {
            j -= 1;
            lengths[syms[j].1 as usize] = len as u8;
        }
    }
    lengths
}

/// Canonical codes for the given lengths, bit-reversed for LSB-first output.
pub fn canonical_codes(lengths: &[u8]) -> Vec<u16> {
    let mut bl_count = [0u16; MAX_BITS + 1];
    for &l in lengths {
        bl_count[l as usize] += 1;
    }
    bl_count[0] = 0;
    let mut next = [0u16; MAX_BITS + 2];
    let mut code = 0u16;
    for bits in 1..=MAX_BITS {
        code = (code + bl_count[bits - 1]) << 1;
        next[bits] = code;
    }
    lengths
        .iter()
        .map(|&l| {
            if l == 0 {
                0
            } else {
                let c = next[l as usize];
                next[l as usize] += 1;
                reverse_bits(c, l as u32)
            }
        })
        .collect()
}

#[inline]
pub fn reverse_bits(code: u16, len: u32) -> u16 {
    code.reverse_bits() >> (16 - len)
}

/// Table-driven canonical Huffman decoder.
pub struct Decoder {
    /// Indexed by the next FAST_BITS input bits: `sym | len << 9`, 0 = slow.
    fast: Vec<u16>,
    counts: [u16; MAX_BITS + 1],
    symbols: Vec<u16>,
}

impl Decoder {
    pub fn new(lengths: &[u8]) -> Result<Decoder> {
        let mut counts = [0u16; MAX_BITS + 1];
        for &l in lengths {
            if l as usize > MAX_BITS {
                return Err(CodecError::Invalid("huffman code length"));
            }
            counts[l as usize] += 1;
        }
        counts[0] = 0;
        let mut left: i32 = 1;
        for len in 1..=MAX_BITS {
            left <<= 1;
            left -= counts[len] as i32;
            if left < 0 {
                return Err(CodecError::Invalid("over-subscribed huffman code"));
            }
        }
        let mut offs = [0u16; MAX_BITS + 2];
        for len in 1..=MAX_BITS {
            offs[len + 1] = offs[len] + counts[len];
        }
        let mut symbols = vec![0u16; offs[MAX_BITS + 1] as usize];
        for (sym, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbols[offs[l as usize] as usize] = sym as u16;
                offs[l as usize] += 1;
            }
        }
        let mut fast = vec![0u16; 1 << FAST_BITS];
        let mut code: u32 = 0;
        let mut idx = 0usize;
        for len in 1..=MAX_BITS as u32 {
            for _ in 0..counts[len as usize] {
                if len <= FAST_BITS {
                    let rev = reverse_bits(code as u16, len) as u32;
                    let entry = symbols[idx] | (len as u16) << 9;
                    let mut fill = rev;
                    while fill < (1 << FAST_BITS) {
                        fast[fill as usize] = entry;
                        fill += 1 << len;
                    }
                }
                code += 1;
                idx += 1;
            }
            code <<= 1;
        }
        Ok(Decoder {
            fast,
            counts,
            symbols,
        })
    }

    #[inline]
    pub fn decode(&self, br: &mut BitReader) -> Result<u16> {
        br.refill();
        let e = self.fast[br.peek(FAST_BITS) as usize];
        if e != 0 {
            br.consume((e >> 9) as u32);
            return Ok(e & 0x1FF);
        }
        // Slow path: walk the canonical code one bit at a time.
        let bits = br.peek(MAX_BITS as u32);
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..=MAX_BITS {
            code |= ((bits >> (len - 1)) & 1) as i32;
            let count = self.counts[len] as i32;
            if code - first < count {
                br.consume(len as u32);
                return Ok(self.symbols[(index + code - first) as usize]);
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err(CodecError::Invalid("bad huffman code"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lengths_respect_limit_and_kraft() {
        // Fibonacci frequencies force very deep unrestricted trees.
        let mut f = vec![1u32, 1];
        for i in 2..40 {
            let v = f[i - 1].saturating_add(f[i - 2]);
            f.push(v);
        }
        for max in [7u32, 9, 15] {
            let l = build_lengths(&f, max);
            assert!(l.iter().all(|&x| x as u32 <= max && x > 0));
            let kraft: f64 = l.iter().map(|&x| 0.5f64.powi(x as i32)).sum();
            assert!(kraft <= 1.0 + 1e-12, "kraft {kraft}");
        }
    }
    #[test]
    fn single_symbol() {
        let l = build_lengths(&[0, 5, 0], 15);
        assert_eq!(l, vec![0, 1, 0]);
    }
}
