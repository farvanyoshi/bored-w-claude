//! The arithmetic decoder of AV1 (section 8.2 of the specification) and the
//! probabilities it learns.

/// What can be told of a value: 32768 less the probability that it is below
/// each next one, highest first. The last place counts how often it was used;
/// there can be zeros before it.
trait Learned: Sized {
    /// How long one is.
    const LEN: usize;
    fn flat(all: &mut [Self]) -> &mut [u16];
}

impl<const N: usize> Learned for [u16; N] {
    const LEN: usize = N;
    fn flat(all: &mut [Self]) -> &mut [u16] {
        all.as_flattened_mut()
    }
}

impl<T: Learned, const N: usize> Learned for [T; N] {
    const LEN: usize = T::LEN;
    fn flat(all: &mut [Self]) -> &mut [u16] {
        T::flat(all.as_flattened_mut())
    }
}

/// Forget how often each was used.
#[inline(never)]
fn restart(all: &mut [u16], len: usize) {
    for one in all.chunks_exact_mut(len) {
        one[len - 1] = 0;
    }
}

fn restart_all<T: Learned>(all: &mut T) {
    restart(T::flat(std::slice::from_mut(all)), T::LEN);
}

macro_rules! learned {
    ($(#[$doc:meta])* pub struct $name:ident {
        $($(#[$d:meta])* pub $field:ident: $t:ty,)*
    }) => {
        $(#[$doc])*
        #[derive(Clone)]
        pub struct $name {
            $($(#[$d])* pub $field: $t,)*
        }

        impl $name {
            pub fn restart(&mut self) {
                $(restart_all(&mut self.$field);)*
            }
        }
    };
}

learned! {
    /// What describes blocks.
    pub struct Modes {
        /// The mode of a block without references, in a frame without.
        pub kf_y: [[[u16; 13]; 5]; 5],
        /// The same in other frames.
        pub y: [[u16; 13]; 4],
        pub uv: [[u16; 13]; 13],
        pub uv_cfl: [[u16; 14]; 13],
        pub angle: [[u16; 7]; 8],
        pub intrabc: [u16; 2],
        /// By size; 8 has 4 of them and 128 has 8.
        pub partition: [[[u16; 10]; 4]; 5],
        pub segment: [[u16; 8]; 3],
        pub segment_same: [[u16; 2]; 3],
        /// By size; 8 has 2.
        pub tx_depth: [[[u16; 3]; 3]; 4],
        pub tx_split: [[u16; 2]; 21],
        pub filter_intra: [[u16; 2]; 22],
        pub filter_intra_mode: [u16; 5],
        pub interp: [[u16; 3]; 16],
        pub motion: [[u16; 3]; 22],
        pub new_mv: [[u16; 2]; 6],
        pub zero_mv: [[u16; 2]; 2],
        pub ref_mv: [[u16; 2]; 6],
        pub compound_mode: [[u16; 8]; 8],
        pub drl: [[u16; 2]; 3],
        pub is_inter: [[u16; 2]; 4],
        pub comp: [[u16; 2]; 5],
        pub skip_mode: [[u16; 2]; 3],
        pub skip: [[u16; 2]; 3],
        pub comp_ref: [[[u16; 2]; 3]; 3],
        pub comp_bwd_ref: [[[u16; 2]; 2]; 3],
        pub single_ref: [[[u16; 2]; 6]; 3],
        pub comp_ref_type: [[u16; 2]; 5],
        pub uni_comp_ref: [[[u16; 2]; 3]; 3],
        pub palette_y: [[[u16; 2]; 3]; 7],
        pub palette_uv: [[u16; 2]; 2],
        pub palette_size: [[[u16; 7]; 7]; 2],
        /// By plane and the number of colours less 2.
        pub palette_color: [[[[u16; 8]; 5]; 7]; 2],
        pub delta_q: [u16; 4],
        /// Of all filters, then of each.
        pub delta_lf: [[u16; 4]; 5],
        pub intra_tx1: [[[u16; 7]; 13]; 2],
        pub intra_tx2: [[[u16; 5]; 13]; 3],
        pub inter_tx1: [[u16; 16]; 2],
        pub inter_tx2: [u16; 12],
        pub inter_tx3: [[u16; 2]; 4],
        pub obmc: [[u16; 2]; 22],
        pub interintra: [[u16; 2]; 3],
        pub interintra_mode: [[u16; 4]; 3],
        pub interintra_wedge: [[u16; 2]; 22],
        pub wedge: [[u16; 16]; 22],
        pub comp_group: [[u16; 2]; 6],
        pub compound_idx: [[u16; 2]; 6],
        pub compound_type: [[u16; 2]; 22],
        pub cfl_sign: [u16; 8],
        pub cfl_alpha: [[u16; 16]; 6],
        pub wiener: [u16; 2],
        pub self_guided: [u16; 2],
        pub restoration: [u16; 3],
        /// Motion vectors: those of inter prediction, then of copies.
        pub mv_joint: [[u16; 4]; 2],
        pub mv_class: [[[u16; 11]; 2]; 2],
        pub mv_sign: [[[u16; 2]; 2]; 2],
        pub mv_class0: [[[u16; 2]; 2]; 2],
        pub mv_class0_fr: [[[[u16; 4]; 2]; 2]; 2],
        pub mv_class0_hp: [[[u16; 2]; 2]; 2],
        pub mv_bit: [[[[u16; 2]; 10]; 2]; 2],
        pub mv_fr: [[[u16; 4]; 2]; 2],
        pub mv_hp: [[[u16; 2]; 2]; 2],
    }
}

learned! {
    /// What describes coefficients.
    pub struct Coefs {
        /// A block has no coefficients.
        pub skip: [[[u16; 2]; 13]; 5],
        /// By the size of the block, with 5 to 11 of them.
        pub eob: [[[[u16; 11]; 2]; 2]; 7],
        pub eob_extra: [[[[u16; 2]; 9]; 2]; 5],
        pub dc_sign: [[[u16; 2]; 3]; 2],
        /// The last coefficient, the others, and what is more than 2.
        pub base_eob: [[[[u16; 3]; 4]; 2]; 5],
        pub base: [[[[u16; 4]; 42]; 2]; 5],
        pub more: [[[[u16; 4]; 21]; 2]; 5],
    }
}

/// Everything that is learned.
#[derive(Clone)]
pub struct Cdfs {
    pub m: Modes,
    pub c: Coefs,
}

impl Cdfs {
    /// The start for a picture with this quantizer.
    pub fn new(q: u8) -> Cdfs {
        Cdfs {
            m: super::tables::MODES.clone(),
            c: Cdfs::coefs(q),
        }
    }

    pub fn coefs(q: u8) -> Coefs {
        let i = match q {
            0..=20 => 0,
            21..=60 => 1,
            61..=120 => 2,
            _ => 3,
        };
        super::tables::COEFS[i].clone()
    }

    pub fn restart(&mut self) {
        self.m.restart();
        self.c.restart();
    }
}

pub struct Symbols<'a> {
    data: &'a [u8],
    /// Inverted bits, the ones to look at highest; ones below what was read.
    window: u64,
    range: u32,
    /// Bits in the window after the 16 to look at.
    spare: i32,
    learn: bool,
}

impl<'a> Symbols<'a> {
    pub fn new(data: &'a [u8], learn: bool) -> Symbols<'a> {
        let mut s = Symbols {
            data,
            window: u64::MAX >> 1,
            range: 1 << 15,
            spare: -15,
            learn,
        };
        s.fill();
        s
    }

    fn fill(&mut self) {
        let n = ((48 - self.spare) / 8) as usize;
        let at = (16 + self.spare) as u32;
        if let Some(b) = self.data.first_chunk::<8>() {
            let w = u64::from_be_bytes(*b) >> (64 - 8 * n) << (64 - 8 * n);
            self.window ^= w >> at;
            self.data = &self.data[n..];
        } else {
            // (past the end there are zeros)
            let (last, rest) = self.data.split_at(n.min(self.data.len()));
            for (i, &b) in last.iter().enumerate() {
                self.window ^= (b as u64) << 56 >> (at as usize + 8 * i);
            }
            self.data = rest;
        }
        self.spare += 8 * n as i32;
    }

    #[inline(always)]
    fn take(&mut self, low: u32, high: u32) {
        self.range = high - low;
        let window = self.window - ((low as u64) << 48);
        let bits = self.range.leading_zeros() - 16;
        self.range <<= bits;
        self.window = !(!window << bits);
        self.spare -= bits as i32;
        if self.spare < 0 {
            self.fill();
        }
    }

    /// A value that `cdf` tells about, of `n`.
    #[inline(always)]
    fn read(&mut self, cdf: &mut [u16], n: usize) -> usize {
        let c = (self.window >> 48) as u32;
        let r = self.range >> 8;
        let mut high = self.range;
        let mut v = 0;
        let mut low;
        loop {
            if v == n - 1 {
                low = 0;
                break;
            }
            low = ((r * (cdf[v] >> 6) as u32) >> 1) + 4 * (n - 1 - v) as u32;
            if c >= low {
                break;
            }
            high = low;
            v += 1;
        }
        self.take(low, high);
        if self.learn {
            let last = cdf.len() - 1;
            let count = cdf[last];
            let rate = 3 + (count > 15) as u32 + (count > 31) as u32 + n.ilog2().min(2);
            for p in &mut cdf[..v] {
                *p += (32768 - *p) >> rate;
            }
            for p in &mut cdf[v..n - 1] {
                *p -= *p >> rate;
            }
            cdf[last] = count + (count < 32) as u16;
        }
        v
    }

    /// The same, where speed matters less than size.
    #[inline(never)]
    fn small(&mut self, cdf: &mut [u16], n: usize) -> usize {
        self.read(cdf, n)
    }

    pub fn symbol<const N: usize>(&mut self, cdf: &mut [u16; N]) -> usize {
        self.small(cdf, N)
    }

    /// As `symbol`, for one of only `n` values.
    pub fn some<const N: usize>(&mut self, cdf: &mut [u16; N], n: usize) -> usize {
        self.small(cdf, n)
    }

    /// As `symbol`, but faster.
    #[inline(always)]
    pub fn fast<const N: usize>(&mut self, cdf: &mut [u16; N]) -> usize {
        self.read(cdf, N)
    }

    pub fn bool(&mut self, cdf: &mut [u16; 2]) -> bool {
        self.small(cdf, 2) == 1
    }

    /// Whether something happens that is as likely as `p`, of 32768.
    pub fn chance(&mut self, p: u32) -> bool {
        let c = (self.window >> 48) as u32;
        let low = (((self.range >> 8) * (p >> 6)) >> 1) + 4;
        match c >= low {
            true => self.take(low, self.range),
            false => self.take(0, low),
        }
        c < low
    }

    /// A number of `n` bits, all equally likely.
    pub fn literal(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |v, _| v << 1 | self.chance(1 << 14) as u32)
    }
}
