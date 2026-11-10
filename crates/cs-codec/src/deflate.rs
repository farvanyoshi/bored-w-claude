//! DEFLATE encoder (RFC 1951): LZ77 with hash chains (+ lazy matching at
//! higher levels) feeding per-block dynamic Huffman codes. For every block
//! the cheapest of stored / fixed / dynamic encodings is chosen.

use crate::bits::BitWriter;
use crate::huffman::{build_lengths, canonical_codes};
use crate::inflate::{CL_ORDER, DIST_BASE, DIST_EXTRA, LENGTH_BASE, LENGTH_EXTRA};

const WSIZE: usize = 1 << 15;
const WMASK: usize = WSIZE - 1;
const HBITS: u32 = 15;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
/// Tokens per block before the block is flushed.
const BLOCK_TOKENS: usize = 1 << 15;

#[derive(Clone, Copy)]
struct LevelParams {
    max_chain: u32,
    nice: usize,
    lazy: bool,
}

fn params(level: u8) -> LevelParams {
    match level {
        0 | 1 => LevelParams {
            max_chain: 4,
            nice: 16,
            lazy: false,
        },
        2 => LevelParams {
            max_chain: 8,
            nice: 32,
            lazy: false,
        },
        3 => LevelParams {
            max_chain: 16,
            nice: 32,
            lazy: false,
        },
        4 => LevelParams {
            max_chain: 16,
            nice: 64,
            lazy: true,
        },
        5 => LevelParams {
            max_chain: 32,
            nice: 128,
            lazy: true,
        },
        6 => LevelParams {
            max_chain: 128,
            nice: 128,
            lazy: true,
        },
        7 => LevelParams {
            max_chain: 256,
            nice: 258,
            lazy: true,
        },
        8 => LevelParams {
            max_chain: 1024,
            nice: 258,
            lazy: true,
        },
        _ => LevelParams {
            max_chain: 4096,
            nice: 258,
            lazy: true,
        },
    }
}

/// A literal (bit 31 clear) or a match: `1<<31 | len<<16 | (dist-1)`.
type Token = u32;

#[inline]
fn tok_lit(b: u8) -> Token {
    b as u32
}
#[inline]
fn tok_match(len: usize, dist: usize) -> Token {
    0x8000_0000 | (len as u32) << 16 | (dist as u32 - 1)
}

const fn length_codes() -> [u8; MAX_MATCH + 1] {
    let mut t = [0u8; MAX_MATCH + 1];
    let mut code = 0;
    while code < 29 {
        let base = LENGTH_BASE[code] as usize;
        let n = 1usize << LENGTH_EXTRA[code];
        let mut k = 0;
        while k < n && base + k <= MAX_MATCH {
            t[base + k] = code as u8;
            k += 1;
        }
        code += 1;
    }
    t[258] = 28;
    t
}
static LEN_CODE: [u8; MAX_MATCH + 1] = length_codes();

#[inline]
fn dist_code(dist: usize) -> usize {
    // dist in 1..=32768
    let d = dist - 1;
    if d < 4 {
        d
    } else {
        let nbits = 31 - (d as u32).leading_zeros(); // floor(log2 d)
        (2 * nbits as usize) + ((d >> (nbits - 1)) & 1)
    }
}

/// Compress `data` into a raw DEFLATE stream. `level` 0 = store only,
/// 1 = fastest .. 9 = best.
pub fn compress(data: &[u8], level: u8) -> Vec<u8> {
    let mut w = BitWriter::with_capacity(data.len() / 2 + 64);
    if level == 0 || data.is_empty() {
        write_stored(&mut w, data, true);
        return w.finish();
    }
    let p = params(level);
    let mut head = vec![0u32; 1 << HBITS];
    let mut prev = vec![0u32; WSIZE];
    let mut tokens: Vec<Token> = Vec::with_capacity(BLOCK_TOKENS + 2);
    let mut block_start = 0usize;
    let n = data.len();

    let hash = |i: usize| -> usize {
        let v = (data[i] as u32) | (data[i + 1] as u32) << 8 | (data[i + 2] as u32) << 16;
        (v.wrapping_mul(0x9E37_79B1) >> (32 - HBITS)) as usize
    };
    let insert = |i: usize, head: &mut [u32], prev: &mut [u32]| {
        if i + MIN_MATCH <= n {
            let h = hash(i);
            prev[i & WMASK] = head[h];
            head[h] = i as u32 + 1;
        }
    };
    // Longest match at i (searching the chain *before* inserting i).
    let find = |i: usize, head: &[u32], prev: &[u32], prev_len: usize| -> (usize, usize) {
        if i + MIN_MATCH > n {
            return (0, 0);
        }
        let max_len = MAX_MATCH.min(n - i);
        let mut best_len = prev_len.max(MIN_MATCH - 1);
        let mut best_dist = 0;
        let mut cand = head[hash(i)] as usize;
        let mut chain = p.max_chain;
        let mut last = usize::MAX;
        while cand != 0 && chain > 0 {
            let pos = cand - 1;
            if pos >= last || i - pos > WSIZE {
                break;
            }
            last = pos;
            if data[pos + best_len.min(max_len - 1)] == data[i + best_len.min(max_len - 1)]
                && data[pos] == data[i]
            {
                let mut l = 0;
                while l < max_len && data[pos + l] == data[i + l] {
                    l += 1;
                }
                if l > best_len {
                    best_len = l;
                    best_dist = i - pos;
                    if l >= p.nice || l == max_len {
                        break;
                    }
                }
            }
            cand = prev[pos & WMASK] as usize;
            chain -= 1;
        }
        if best_dist == 0 {
            (0, 0)
        } else {
            (best_len, best_dist)
        }
    };

    let mut i = 0usize;
    // Pending match for lazy evaluation: found at position i-1.
    let mut pending: Option<(usize, usize)> = None;
    while i < n {
        let (len, dist) = find(i, &head, &prev, 0);
        insert(i, &mut head, &mut prev);
        if p.lazy {
            if let Some((plen, pdist)) = pending {
                if len > plen {
                    // the match starting here is better: emit the previous byte
                    tokens.push(tok_lit(data[i - 1]));
                    pending = Some((len, dist));
                    i += 1;
                } else {
                    // commit the pending match that started at i-1
                    tokens.push(tok_match(plen, pdist));
                    let end = i - 1 + plen;
                    for k in i + 1..end {
                        insert(k, &mut head, &mut prev);
                    }
                    i = end;
                    pending = None;
                }
            } else if len >= MIN_MATCH {
                if len >= p.nice {
                    tokens.push(tok_match(len, dist));
                    for k in i + 1..i + len {
                        insert(k, &mut head, &mut prev);
                    }
                    i += len;
                } else {
                    pending = Some((len, dist));
                    i += 1;
                }
            } else {
                tokens.push(tok_lit(data[i]));
                i += 1;
            }
        } else if len >= MIN_MATCH {
            tokens.push(tok_match(len, dist));
            for k in i + 1..i + len {
                insert(k, &mut head, &mut prev);
            }
            i += len;
        } else {
            tokens.push(tok_lit(data[i]));
            i += 1;
        }
        if tokens.len() >= BLOCK_TOKENS && pending.is_none() {
            write_block(&mut w, &tokens, &data[block_start..i], false);
            tokens.clear();
            block_start = i;
        }
    }
    if let Some((plen, pdist)) = pending {
        // Unreachable in practice (a pending match is always resolved at the
        // next position), but commit it rather than lose data.
        tokens.push(tok_match(plen, pdist));
    }
    write_block(&mut w, &tokens, &data[block_start..], true);
    w.finish()
}

fn write_stored(w: &mut BitWriter, data: &[u8], last: bool) {
    let mut chunks = data.chunks(65535).peekable();
    if data.is_empty() {
        w.write(last as u32, 1);
        w.write(0, 2);
        w.align();
        w.write_bytes(&[0, 0, 0xFF, 0xFF]);
        return;
    }
    while let Some(c) = chunks.next() {
        let fin = last && chunks.peek().is_none();
        w.write(fin as u32, 1);
        w.write(0, 2);
        w.align();
        let len = c.len() as u16;
        w.write_bytes(&len.to_le_bytes());
        w.write_bytes(&(!len).to_le_bytes());
        w.write_bytes(c);
    }
}

struct Tables {
    lit_len: Vec<u8>,
    lit_code: Vec<u16>,
    dist_len: Vec<u8>,
    dist_code: Vec<u16>,
}

fn fixed_tables() -> Tables {
    let mut lit_len = vec![0u8; 288];
    lit_len[..144].fill(8);
    lit_len[144..256].fill(9);
    lit_len[256..280].fill(7);
    lit_len[280..].fill(8);
    let dist_len = vec![5u8; 30];
    Tables {
        lit_code: canonical_codes(&lit_len),
        dist_code: canonical_codes(&dist_len),
        lit_len,
        dist_len,
    }
}

fn data_cost(tokens: &[Token], lit_len: &[u8], dist_len: &[u8]) -> usize {
    let mut bits = lit_len[256] as usize;
    for &t in tokens {
        if t & 0x8000_0000 == 0 {
            bits += lit_len[t as usize] as usize;
        } else {
            let len = ((t >> 16) & 0x1FF) as usize;
            let dist = (t & 0xFFFF) as usize + 1;
            let lc = LEN_CODE[len] as usize;
            let dc = dist_code(dist);
            bits += lit_len[257 + lc] as usize + LENGTH_EXTRA[lc] as usize;
            bits += dist_len[dc] as usize + DIST_EXTRA[dc] as usize;
        }
    }
    bits
}

/// Run-length encode the concatenated code lengths with symbols 16/17/18.
/// Returns (symbol, extra_bits_value) pairs.
fn rle_lengths(lengths: &[u8]) -> Vec<(u8, u8)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lengths.len() {
        let l = lengths[i];
        let mut run = 1;
        while i + run < lengths.len() && lengths[i + run] == l {
            run += 1;
        }
        if l == 0 {
            let mut r = run;
            while r >= 11 {
                let k = r.min(138);
                out.push((18, (k - 11) as u8));
                r -= k;
            }
            if r >= 3 {
                out.push((17, (r - 3) as u8));
                r = 0;
            }
            for _ in 0..r {
                out.push((0, 0));
            }
        } else {
            out.push((l, 0));
            let mut r = run - 1;
            while r >= 3 {
                let k = r.min(6);
                out.push((16, (k - 3) as u8));
                r -= k;
            }
            for _ in 0..r {
                out.push((l, 0));
            }
        }
        i += run;
    }
    out
}

fn write_block(w: &mut BitWriter, tokens: &[Token], raw: &[u8], last: bool) {
    // Symbol frequencies.
    let mut lf = vec![0u32; 286];
    let mut df = vec![0u32; 30];
    lf[256] = 1;
    for &t in tokens {
        if t & 0x8000_0000 == 0 {
            lf[t as usize] += 1;
        } else {
            let len = ((t >> 16) & 0x1FF) as usize;
            let dist = (t & 0xFFFF) as usize + 1;
            lf[257 + LEN_CODE[len] as usize] += 1;
            df[dist_code(dist)] += 1;
        }
    }
    // Some decoders dislike trees with a single code: guarantee two.
    let used = |f: &[u32]| f.iter().filter(|&&x| x > 0).count();
    if used(&lf) < 2 {
        if lf[0] == 0 {
            lf[0] = 1
        } else {
            lf[1] = 1
        }
    }
    while used(&df) < 2 {
        let z = df.iter().position(|&x| x == 0).unwrap();
        df[z] = 1;
    }
    let mut lit_len = build_lengths(&lf, 15);
    let dist_len = build_lengths(&df, 15);
    lit_len.resize(286, 0);
    let hlit = 257.max(lit_len.iter().rposition(|&l| l > 0).unwrap() + 1);
    let hdist = 1.max(dist_len.iter().rposition(|&l| l > 0).unwrap() + 1);
    let mut all = lit_len[..hlit].to_vec();
    all.extend_from_slice(&dist_len[..hdist]);
    let rle = rle_lengths(&all);
    let mut cf = [0u32; 19];
    for &(s, _) in &rle {
        cf[s as usize] += 1;
    }
    let cl_len = build_lengths(&cf, 7);
    let hclen = 4.max(CL_ORDER.iter().rposition(|&o| cl_len[o] > 0).unwrap() + 1);
    let extra_bits = |s: u8| match s {
        16 => 2,
        17 => 3,
        18 => 7,
        _ => 0,
    };
    let header_bits = 5
        + 5
        + 4
        + 3 * hclen
        + rle
            .iter()
            .map(|&(s, _)| cl_len[s as usize] as usize + extra_bits(s))
            .sum::<usize>();
    let dyn_cost = 3 + header_bits + data_cost(tokens, &lit_len, &dist_len);
    let fixed = fixed_tables();
    let fixed_cost = 3 + data_cost(tokens, &fixed.lit_len, &fixed.dist_len);
    let stored_cost = (raw.len() + 5 * raw.len().div_ceil(65535).max(1)) * 8 + 10;

    if stored_cost <= dyn_cost && stored_cost <= fixed_cost {
        write_stored(w, raw, last);
        return;
    }
    if fixed_cost <= dyn_cost {
        w.write(last as u32, 1);
        w.write(1, 2);
        write_tokens(w, tokens, &fixed);
        return;
    }
    w.write(last as u32, 1);
    w.write(2, 2);
    w.write((hlit - 257) as u32, 5);
    w.write((hdist - 1) as u32, 5);
    w.write((hclen - 4) as u32, 4);
    for &o in CL_ORDER.iter().take(hclen) {
        w.write(cl_len[o] as u32, 3);
    }
    let cl_code = canonical_codes(&cl_len);
    for &(s, e) in &rle {
        w.write(cl_code[s as usize] as u32, cl_len[s as usize] as u32);
        let eb = extra_bits(s);
        if eb > 0 {
            w.write(e as u32, eb as u32);
        }
    }
    let t = Tables {
        lit_code: canonical_codes(&lit_len),
        dist_code: canonical_codes(&dist_len),
        lit_len,
        dist_len,
    };
    write_tokens(w, tokens, &t);
}

fn write_tokens(w: &mut BitWriter, tokens: &[Token], t: &Tables) {
    for &tok in tokens {
        if tok & 0x8000_0000 == 0 {
            let s = tok as usize;
            w.write(t.lit_code[s] as u32, t.lit_len[s] as u32);
        } else {
            let len = ((tok >> 16) & 0x1FF) as usize;
            let dist = (tok & 0xFFFF) as usize + 1;
            let lc = LEN_CODE[len] as usize;
            w.write(t.lit_code[257 + lc] as u32, t.lit_len[257 + lc] as u32);
            if LENGTH_EXTRA[lc] > 0 {
                w.write(
                    (len - LENGTH_BASE[lc] as usize) as u32,
                    LENGTH_EXTRA[lc] as u32,
                );
            }
            let dc = dist_code(dist);
            w.write(t.dist_code[dc] as u32, t.dist_len[dc] as u32);
            if DIST_EXTRA[dc] > 0 {
                w.write(
                    (dist - DIST_BASE[dc] as usize) as u32,
                    DIST_EXTRA[dc] as u32,
                );
            }
        }
    }
    w.write(t.lit_code[256] as u32, t.lit_len[256] as u32);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inflate::decompress;

    fn sample_inputs() -> Vec<Vec<u8>> {
        let mut v = vec![
            Vec::new(),
            b"a".to_vec(),
            b"hello hello hello hello".to_vec(),
            vec![0u8; 100_000],
            (0..=255u8).collect(),
        ];
        // pseudo-random bytes (incompressible)
        let mut x = 12345u32;
        v.push(
            (0..70_000)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    x as u8
                })
                .collect(),
        );
        // text-like data with repeats
        let words = [
            "the ", "quick ", "brown ", "fox ", "jumps ", "over ", "lazy ", "dog ", "\n",
        ];
        let mut s = Vec::new();
        let mut y = 7u32;
        for _ in 0..40_000 {
            y = y.wrapping_mul(1103515245).wrapping_add(12345);
            s.extend_from_slice(words[(y >> 16) as usize % words.len()].as_bytes());
        }
        v.push(s);
        v
    }

    #[test]
    fn dist_codes() {
        for (code, &base) in DIST_BASE.iter().enumerate() {
            assert_eq!(dist_code(base as usize), code, "base {base}");
            let top = base as usize + (1 << DIST_EXTRA[code]) - 1;
            assert_eq!(dist_code(top), code, "top {top}");
        }
    }

    #[test]
    fn roundtrip_all_levels() {
        for data in sample_inputs() {
            for level in [0u8, 1, 3, 6, 9] {
                let c = compress(&data, level);
                let d = decompress(&c)
                    .unwrap_or_else(|e| panic!("level {level} len {}: {e}", data.len()));
                assert_eq!(d, data, "level {level} len {}", data.len());
            }
        }
    }

    #[test]
    fn compresses_repetitive_data() {
        let data = vec![b'x'; 100_000];
        assert!(compress(&data, 6).len() < 1000);
    }
}
