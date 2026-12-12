//! Byte-level mutation of seed inputs: bit flips, extreme bytes, cuts,
//! repeats, dictionary tokens, splices from other seeds and huge 32-bit
//! fields (sizes, lengths, offsets).

use crate::rng::Rng;

/// Inputs grow no larger than this.
pub const MAX_LEN: usize = 256 << 10;

/// Apply 1 to 4 mutations to `d`. `tokens` are pieces that mean something
/// to the code under test; `others` are seeds to splice from.
pub fn mutate(d: &mut Vec<u8>, rng: &mut Rng, tokens: &[&[u8]], others: &[Vec<u8>]) {
    for _ in 0..rng.range(1, 4) {
        if d.is_empty() {
            d.push(b'a');
        }
        match rng.below(10) {
            0 => {
                let i = rng.below(d.len());
                d[i] ^= 1 << rng.below(8);
            }
            1 => {
                let i = rng.below(d.len());
                d[i] = *rng.pick(&[0u8, 1, 0x7f, 0x80, 0xc0, 0xfe, 0xff]);
            }
            2 => {
                let n = rng.below(d.len());
                d.truncate(n);
            }
            3 => {
                let i = rng.below(d.len());
                let n = rng.range(1, 64).min(d.len() - i);
                d.drain(i..i + n);
            }
            4 => {
                let i = rng.below(d.len());
                let n = rng.range(1, 64).min(d.len() - i);
                let run = d[i..i + n].to_vec();
                for _ in 0..rng.range(1, 30) {
                    d.splice(i..i, run.iter().copied());
                }
            }
            5 | 6 if !tokens.is_empty() => {
                let t = *rng.pick(tokens);
                let i = rng.below(d.len() + 1);
                for _ in 0..1 + rng.small() {
                    d.splice(i..i, t.iter().copied());
                }
            }
            7 if !others.is_empty() => {
                let o = rng.pick(others);
                if !o.is_empty() {
                    let a = rng.below(o.len());
                    let b = (a + rng.range(1, 256)).min(o.len());
                    let i = rng.below(d.len() + 1);
                    d.splice(i..i, o[a..b].iter().copied());
                }
            }
            8 if d.len() >= 4 => {
                let i = rng.below(d.len() - 3);
                let v: [u8; 4] = *rng.pick(&[
                    [0xff, 0xff, 0xff, 0x7f],
                    [0x7f, 0xff, 0xff, 0xff],
                    [0xff, 0xff, 0xff, 0xff],
                    [0, 0, 0, 0],
                    [0x80, 0, 0, 0],
                    [0, 0, 0x80, 0],
                ]);
                d[i..i + 4].copy_from_slice(&v);
            }
            _ => {
                let i = rng.below(d.len() + 1);
                let n = rng.range(1, 8);
                let bytes: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
                d.splice(i..i, bytes);
            }
        }
        d.truncate(MAX_LEN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutation_is_deterministic_and_bounded() {
        let seed = b"<p>hello</p>".to_vec();
        let run = |s| {
            let mut r = Rng::new(s);
            let mut d = seed.clone();
            for _ in 0..200 {
                mutate(
                    &mut d,
                    &mut r,
                    &[b"<b>", b"&amp;"],
                    std::slice::from_ref(&seed),
                );
            }
            d
        };
        assert_eq!(run(5), run(5));
        assert_ne!(run(5), run(6));
        assert!(run(7).len() <= MAX_LEN);
    }
}
