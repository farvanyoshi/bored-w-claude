//! A small deterministic random source. Every input is generated from
//! (seed, target, index) alone, so any input can be made again anywhere
//! without running the ones before it.

/// FNV-1a, 64 bits: names and inputs to numbers, for seeds and digests.
pub fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn splitmix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// xorshift64*, seeded through splitmix64.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(splitmix(seed) | 1)
    }

    /// The generator for input `index` of `target` in a campaign.
    pub fn for_input(seed: u64, target: &str, index: u64) -> Rng {
        Rng::new(splitmix(seed ^ fnv(target.as_bytes())) ^ splitmix(index.wrapping_add(1)))
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// 0..n (0 when n is 0).
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }

    /// lo..=hi
    pub fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + self.below(hi - lo + 1)
    }

    /// True `n` times in `d`.
    pub fn chance(&mut self, n: usize, d: usize) -> bool {
        self.below(d) < n
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    /// A small count, usually 0 to 3, now and then much more.
    pub fn small(&mut self) -> usize {
        match self.below(16) {
            0 => self.range(4, 40),
            1..=4 => 0,
            n => n % 4,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_seed_same_numbers() {
        let a: Vec<u64> = (0..5).map(|_| Rng::for_input(1, "js", 3).next()).collect();
        assert!(a.windows(2).all(|w| w[0] == w[1]));
        assert_ne!(
            Rng::for_input(1, "js", 3).next(),
            Rng::for_input(1, "js", 4).next()
        );
        assert_ne!(
            Rng::for_input(1, "js", 3).next(),
            Rng::for_input(1, "css", 3).next()
        );
        assert_ne!(
            Rng::for_input(1, "js", 3).next(),
            Rng::for_input(2, "js", 3).next()
        );
        let mut r = Rng::new(9);
        assert!((0..1000).all(|_| r.below(7) < 7));
        assert_eq!(r.below(0), 0);
    }
}
