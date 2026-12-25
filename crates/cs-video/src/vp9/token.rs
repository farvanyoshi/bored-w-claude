//! Coefficients: the tokens of one transform block.

use super::probs::Counts;
use super::tables as t;
use cs_codec::webp::lossy::BoolDecoder;

pub const BANDS: usize = 6;
const BANDS_4X4: [u8; 16] = [0, 1, 1, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 5, 5, 5];
const BANDS_LARGE: [u8; 21] = [
    0, 1, 1, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4,
];

/// Extra bits of the large tokens.
const CAT1: &[u8] = &[159];
const CAT2: &[u8] = &[165, 145];
const CAT3: &[u8] = &[173, 148, 140];
const CAT4: &[u8] = &[176, 155, 140, 135];
const CAT5: &[u8] = &[180, 157, 141, 134, 130];
const CAT6: &[u8] = &[
    254, 254, 254, 252, 249, 243, 230, 196, 177, 153, 140, 133, 130, 129,
];

/// An order to read coefficients in, and the two neighbours that tell
/// what to expect from each.
#[derive(Clone, Copy)]
pub struct Scan {
    order: &'static [u16],
    near: &'static [[u16; 2]],
}

const fn scan(order: &'static [u16], near: &'static [[u16; 2]]) -> Scan {
    Scan { order, near }
}

/// By transform size and kind.
pub static SCANS: [[Scan; 4]; 4] = {
    const D4: Scan = scan(&t::DEFAULT4, &t::DEFAULT4_NEAR);
    const R4: Scan = scan(&t::ROW4, &t::ROW4_NEAR);
    const C4: Scan = scan(&t::COL4, &t::COL4_NEAR);
    const D8: Scan = scan(&t::DEFAULT8, &t::DEFAULT8_NEAR);
    const R8: Scan = scan(&t::ROW8, &t::ROW8_NEAR);
    const C8: Scan = scan(&t::COL8, &t::COL8_NEAR);
    const D16: Scan = scan(&t::DEFAULT16, &t::DEFAULT16_NEAR);
    const R16: Scan = scan(&t::ROW16, &t::ROW16_NEAR);
    const C16: Scan = scan(&t::COL16, &t::COL16_NEAR);
    const D32: Scan = scan(&t::DEFAULT32, &t::DEFAULT32_NEAR);
    [
        [D4, R4, C4, D4],
        [D8, R8, C8, D8],
        [D16, R16, C16, D16],
        [D32; 4],
    ]
};

/// Room for a block's coefficients. All zero between blocks.
pub struct Coefs {
    pub values: [i16; 1024],
    /// How large the tokens read so far were.
    sizes: [u8; 1024],
}

impl Default for Coefs {
    fn default() -> Self {
        Coefs {
            values: [0; 1024],
            sizes: [0; 1024],
        }
    }
}

/// What a kind of block uses.
pub struct Kind<'a> {
    pub probs: &'a [[[u8; 3]; 6]; 6],
    pub size: u8,
    pub chroma: bool,
    pub inter: bool,
    /// Quantizer steps of the first coefficient and the others.
    pub quant: [i32; 2],
}

/// Read a block. Returns how many coefficients there were before the end,
/// and the last position that holds one.
pub fn read(
    r: &mut BoolDecoder,
    k: Kind,
    scan: Scan,
    mut ctx: usize,
    out: &mut Coefs,
    counts: Option<&mut Counts>,
) -> (usize, usize) {
    let count = 16usize << (k.size * 2);
    let (order, near) = (&scan.order[..count], &scan.near[..count]);
    let bands: &[u8] = if k.size == 0 {
        &BANDS_4X4
    } else {
        &BANDS_LARGE
    };
    let half = (k.size == 3) as u32;
    let mut quant = k.quant[0];
    let mut counts = counts.map(|c| {
        let (s, p, i) = (k.size as usize, k.chroma as usize, k.inter as usize);
        (&mut c.coef[s][p][i], &mut c.ends[s][p][i])
    });
    let mut last = 0;
    let mut i = 0;
    let extra =
        |r: &mut BoolDecoder, bits: &[u8]| bits.iter().fold(0, |v, &p| v << 1 | r.bool(p) as i32);
    let context = |sizes: &[u8; 1024], i: usize| {
        let [a, b] = near[i];
        (1 + sizes[a as usize & 1023] as usize + sizes[b as usize & 1023] as usize) >> 1
    };
    'block: while i < count {
        let band = bands.get(i).map_or(5, |&b| b as usize);
        let mut p = &k.probs[band][ctx];
        let mut tally = counts.as_mut().map(|(c, e)| {
            e[band][ctx] += 1;
            &mut c[band][ctx]
        });
        if !r.bool(p[0]) {
            if let Some(t) = tally {
                t[3] += 1;
            }
            break;
        }
        while !r.bool(p[1]) {
            if let Some(t) = tally {
                t[0] += 1;
            }
            quant = k.quant[1];
            out.sizes[order[i] as usize & 1023] = 0;
            i += 1;
            if i == count {
                break 'block;
            }
            ctx = context(&out.sizes, i);
            let band = bands.get(i).map_or(5, |&b| b as usize);
            p = &k.probs[band][ctx];
            tally = counts.as_mut().map(|(c, _)| &mut c[band][ctx]);
        }
        let one = !r.bool(p[2]);
        if let Some(t) = tally {
            t[if one { 1 } else { 2 }] += 1;
        }
        let (size, value) = if one {
            (1, 1)
        } else {
            let p = &t::PARETO[p[2].max(1) as usize - 1];
            if !r.bool(p[0]) {
                if !r.bool(p[1]) {
                    (2, 2)
                } else {
                    (3, 3 + r.bool(p[2]) as i32)
                }
            } else if !r.bool(p[3]) {
                if !r.bool(p[4]) {
                    (4, 5 + extra(r, CAT1))
                } else {
                    (4, 7 + extra(r, CAT2))
                }
            } else if !r.bool(p[5]) {
                if !r.bool(p[6]) {
                    (5, 11 + extra(r, CAT3))
                } else {
                    (5, 19 + extra(r, CAT4))
                }
            } else if !r.bool(p[7]) {
                (5, 35 + extra(r, CAT5))
            } else {
                (5, 67 + extra(r, CAT6))
            }
        };
        let at = order[i] as usize & 1023;
        let v = (value * quant) >> half;
        out.values[at] = if r.bool(128) { -v } else { v } as i16;
        out.sizes[at] = size;
        last = last.max(at);
        quant = k.quant[1];
        i += 1;
        if i < count {
            ctx = context(&out.sizes, i);
        }
    }
    (i, last)
}
