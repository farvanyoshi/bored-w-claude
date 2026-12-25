//! The probabilities behind the entropy coding: how frames change them
//! outright, and how they adapt to what was read.

use super::tables as t;
use super::token::BANDS;
use cs_codec::webp::lossy::BoolDecoder;

/// A tree of yes/no questions, two entries for each: positive entries lead
/// to another question, the others are answers (negated).
pub type Tree = [i8];
pub const INTRA_TREE: &Tree = &[
    0, 2, -9, 4, -1, 6, 8, 12, -2, 10, -4, -5, -3, 14, -8, 16, -6, -7,
];
/// Nearest, near, zero, new.
pub const INTER_TREE: &Tree = &[-2, 2, 0, 4, -1, -3];
/// None, horizontal, vertical, split.
pub const PARTITION_TREE: &Tree = &[0, 2, -1, 4, -2, -3];
pub const INTERP_TREE: &Tree = &[0, 2, -1, -2];
pub const SEGMENT_TREE: &Tree = &[2, 4, 6, 8, 10, 12, 0, -1, -2, -3, -4, -5, -6, -7];
/// Neither, column only, row only, both.
pub const JOINT_TREE: &Tree = &[0, 2, -1, 4, -2, -3];
pub const CLASS_TREE: &Tree = &[
    0, 2, -1, 4, 6, 8, -2, -3, 10, 12, -4, -5, -6, 14, 16, 18, -7, -8, -9, -10,
];
pub const FRACTION_TREE: &Tree = &[0, 2, -1, 4, -2, -3];

pub fn read_tree(r: &mut BoolDecoder, tree: &Tree, probs: &[u8]) -> usize {
    let mut i = 0;
    loop {
        let next = tree[i + r.bool(probs[i >> 1]) as usize];
        if next <= 0 {
            return -next as usize;
        }
        i = next as usize;
    }
}

type CoefProbs = [[[[[[u8; 3]; 6]; 6]; 2]; 2]; 4];

#[derive(Clone)]
pub struct Probs {
    pub coef: CoefProbs,
    pub skip: [u8; 3],
    pub inter_mode: [[u8; 3]; 7],
    pub interp: [[u8; 2]; 4],
    pub inter: [u8; 4],
    pub compound: [u8; 5],
    pub single_ref: [[u8; 2]; 5],
    pub compound_ref: [u8; 5],
    pub y_mode: [[u8; 9]; 4],
    pub uv_mode: [[u8; 9]; 10],
    pub partition: [[u8; 3]; 16],
    pub tx8: [[u8; 1]; 2],
    pub tx16: [[u8; 2]; 2],
    pub tx32: [[u8; 3]; 2],
    pub joints: [u8; 3],
    /// Of the row, and of the column.
    pub vectors: [VectorProbs; 2],
}

#[derive(Clone)]
pub struct VectorProbs {
    pub sign: u8,
    pub classes: [u8; 10],
    pub class0: [u8; 1],
    pub bits: [u8; 10],
    pub class0_fraction: [[u8; 3]; 2],
    pub fraction: [u8; 3],
    pub class0_fine: u8,
    pub fine: u8,
}

impl Default for Probs {
    fn default() -> Self {
        let vector = |sign, classes, class0, bits| VectorProbs {
            sign,
            classes,
            class0: [class0],
            bits,
            class0_fraction: [[128, 128, 64], [96, 112, 64]],
            fraction: [64, 96, 64],
            class0_fine: 160,
            fine: 128,
        };
        let bits = [136, 140, 148, 160, 176, 192, 224, 234, 234, 240];
        Probs {
            coef: t::COEF,
            skip: [192, 128, 64],
            inter_mode: t::INTER_MODE,
            interp: t::INTERP,
            inter: [9, 102, 187, 225],
            compound: [239, 183, 119, 96, 41],
            single_ref: [[33, 16], [77, 74], [142, 142], [172, 170], [238, 247]],
            compound_ref: [50, 126, 123, 221, 226],
            y_mode: t::Y_MODE,
            uv_mode: t::UV_MODE,
            partition: t::PARTITION,
            tx8: t::TX8,
            tx16: t::TX16,
            tx32: t::TX32,
            joints: [32, 64, 96],
            vectors: [
                vector(
                    128,
                    [224, 144, 192, 168, 192, 176, 192, 198, 198, 245],
                    216,
                    bits,
                ),
                vector(
                    128,
                    [216, 128, 176, 160, 176, 176, 192, 198, 198, 208],
                    208,
                    bits,
                ),
            ],
        }
    }
}

/// How often each choice was made in a frame.
#[derive(Clone, Default)]
pub struct Counts {
    /// Zero, one, more, and the end.
    pub coef: [[[[[[u32; 4]; 6]; 6]; 2]; 2]; 4],
    /// How often the end was asked for.
    pub ends: [[[[[u32; 6]; 6]; 2]; 2]; 4],
    pub skip: [[u32; 2]; 3],
    pub inter_mode: [[u32; 4]; 7],
    pub interp: [[u32; 3]; 4],
    pub inter: [[u32; 2]; 4],
    pub compound: [[u32; 2]; 5],
    pub single_ref: [[[u32; 2]; 2]; 5],
    pub compound_ref: [[u32; 2]; 5],
    pub y_mode: [[u32; 10]; 4],
    pub uv_mode: [[u32; 10]; 10],
    pub partition: [[u32; 4]; 16],
    /// By the largest transform possible.
    pub tx: [[[u32; 4]; 2]; 4],
    pub joints: [u32; 4],
    pub vectors: [VectorCounts; 2],
}

#[derive(Clone, Default)]
pub struct VectorCounts {
    pub sign: [u32; 2],
    pub classes: [u32; 11],
    pub class0: [u32; 2],
    pub bits: [[u32; 2]; 10],
    pub class0_fraction: [[u32; 4]; 2],
    pub fraction: [u32; 4],
    pub class0_fine: [u32; 2],
    pub fine: [u32; 2],
}

/// How blocks refer to earlier pictures.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum References {
    #[default]
    Single,
    Compound,
    /// Each block says.
    Choice,
}

/// The largest transform, or 4 if each block says.
pub const TX_CHOICE: u8 = 4;

// ---------------------------------------------------------------------------
// The compressed header

/// A new value for a probability, coded as how far it is from the old one.
fn update(r: &mut BoolDecoder, p: &mut u8) {
    if !r.bool(252) {
        return;
    }
    let v = if !r.bool(128) {
        r.literal(4)
    } else if !r.bool(128) {
        r.literal(4) + 16
    } else if !r.bool(128) {
        r.literal(5) + 32
    } else {
        let v = r.literal(7);
        64 + if v < 65 {
            v
        } else {
            (v << 1) - 65 + r.literal(1)
        }
    };
    // the first 20 are coarse steps, then all other distances
    let distance = match v {
        0..=19 => v * 13 + 7,
        _ => (v - 19 + (v - 14) / 12).min(253),
    } as i32;
    let near = |v: i32, m: i32| match v {
        _ if v > 2 * m => v,
        _ if v & 1 == 1 => m - ((v + 1) >> 1),
        _ => m + (v >> 1),
    };
    let m = *p as i32 - 1;
    *p = if m << 1 <= 255 {
        1 + near(distance, m)
    } else {
        255 - near(distance, 254 - m)
    } as u8;
}

fn update_all<'p>(r: &mut BoolDecoder, probs: impl IntoIterator<Item = &'p mut u8>) {
    for p in probs {
        update(r, p);
    }
}

/// What the compressed header says besides the probabilities.
#[derive(Clone, Copy, Default)]
pub struct Modes {
    pub tx: u8,
    pub references: References,
}

/// What reading the compressed header depends on.
pub struct Wanted {
    pub lossless: bool,
    pub intra: bool,
    pub switchable: bool,
    pub compound: bool,
    pub fine_vectors: bool,
}

impl Probs {
    pub fn read(&mut self, r: &mut BoolDecoder, w: Wanted) -> Modes {
        let mut m = Modes::default();
        if !w.lossless {
            m.tx = r.literal(2) as u8;
            if m.tx == 3 {
                m.tx += r.literal(1) as u8;
            }
            if m.tx == TX_CHOICE {
                update_all(r, self.tx8.as_flattened_mut());
                update_all(r, self.tx16.as_flattened_mut());
                update_all(r, self.tx32.as_flattened_mut());
            }
        }
        for size in self.coef.iter_mut().take(m.tx.min(3) as usize + 1) {
            if r.bool(128) {
                for by_band in size.as_flattened_mut() {
                    for (band, contexts) in by_band.iter_mut().enumerate() {
                        let n = if band == 0 { 3 } else { 6 };
                        update_all(r, contexts[..n].as_flattened_mut());
                    }
                }
            }
        }
        update_all(r, &mut self.skip);
        if w.intra {
            return m;
        }
        update_all(r, self.inter_mode.as_flattened_mut());
        if w.switchable {
            update_all(r, self.interp.as_flattened_mut());
        }
        update_all(r, &mut self.inter);
        if w.compound && r.bool(128) {
            m.references = if r.bool(128) {
                References::Choice
            } else {
                References::Compound
            };
        }
        if m.references == References::Choice {
            update_all(r, &mut self.compound);
        }
        if m.references != References::Compound {
            update_all(r, self.single_ref.as_flattened_mut());
        }
        if m.references != References::Single {
            update_all(r, &mut self.compound_ref);
        }
        update_all(r, self.y_mode.as_flattened_mut());
        update_all(r, self.partition.as_flattened_mut());
        self.read_vectors(r, w.fine_vectors);
        m
    }

    fn read_vectors(&mut self, r: &mut BoolDecoder, fine: bool) {
        let mut replace = |probs: &mut [u8]| {
            for p in probs {
                if r.bool(252) {
                    *p = (r.literal(7) << 1) as u8 | 1;
                }
            }
        };
        replace(&mut self.joints);
        for v in &mut self.vectors {
            replace(std::slice::from_mut(&mut v.sign));
            replace(&mut v.classes);
            replace(&mut v.class0);
            replace(&mut v.bits);
        }
        for v in &mut self.vectors {
            replace(v.class0_fraction.as_flattened_mut());
            replace(&mut v.fraction);
        }
        if fine {
            for v in &mut self.vectors {
                replace(std::slice::from_mut(&mut v.class0_fine));
                replace(std::slice::from_mut(&mut v.fine));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Adapting

/// `old`, moved by `factor` / 256 towards the share of `no` in what was read.
#[inline(never)]
fn blend(old: u8, no: u32, total: u32, factor: u32) -> u8 {
    let new = ((no as u64 * 256 + (total as u64 >> 1)) / total as u64).clamp(1, 255) as u32;
    ((old as u32 * (256 - factor) + new * factor + 128) >> 8) as u8
}

#[inline(never)]
fn merge(old: u8, [no, yes]: [u32; 2]) -> u8 {
    let total = no + yes;
    if total == 0 {
        return old;
    }
    // 128 * count / 20, rounded
    const FACTORS: [u8; 21] = [
        0, 6, 12, 19, 25, 32, 38, 44, 51, 57, 64, 70, 76, 83, 89, 96, 102, 108, 115, 121, 128,
    ];
    blend(old, no, total, FACTORS[total.min(20) as usize] as u32)
}

fn merge_all<const N: usize>(new: &mut [u8; N], old: &[u8; N], counts: &[[u32; 2]; N]) {
    for ((new, old), &count) in new.iter_mut().zip(old).zip(counts) {
        *new = merge(*old, count);
    }
}

fn merge_tree(tree: &Tree, new: &mut [u8], old: &[u8], counts: &[u32]) {
    fn go(i: usize, tree: &Tree, new: &mut [u8], old: &[u8], counts: &[u32]) -> u32 {
        let c = [tree[i], tree[i + 1]].map(|next| {
            if next <= 0 {
                counts[-next as usize]
            } else {
                go(next as usize, tree, new, old, counts)
            }
        });
        new[i >> 1] = merge(old[i >> 1], c);
        c[0] + c[1]
    }
    go(0, tree, new, old, counts);
}

fn merge_trees<const P: usize, const C: usize>(
    tree: &Tree,
    new: &mut [[u8; P]],
    old: &[[u8; P]],
    counts: &[[u32; C]],
) {
    for ((new, old), counts) in new.iter_mut().zip(old).zip(counts) {
        merge_tree(tree, new, old, counts);
    }
}

impl Probs {
    /// Adapt the coefficient probabilities of a frame that started from
    /// `old`. `factor` is how much a common choice counts, out of 256.
    pub fn adapt_coefs(&mut self, old: &Probs, counts: &Counts, factor: u32) {
        let new = self.coef.as_flattened_mut().as_flattened_mut();
        let old = old.coef.as_flattened().as_flattened();
        let ends = counts.ends.as_flattened().as_flattened();
        let counts = counts.coef.as_flattened().as_flattened();
        for i in 0..new.len() {
            for band in 0..BANDS {
                for ctx in 0..if band == 0 { 3 } else { 6 } {
                    let [zero, one, more, end] = counts[i][band][ctx];
                    let not_end = ends[i][band][ctx] - end;
                    let c = [[end, not_end], [zero, one + more], [one, more]];
                    for (m, [no, yes]) in c.into_iter().enumerate() {
                        let old = old[i][band][ctx][m];
                        let total = no + yes;
                        new[i][band][ctx][m] = if total == 0 {
                            old
                        } else {
                            blend(old, no, total, factor * total.min(24) / 24)
                        };
                    }
                }
            }
        }
    }

    /// Adapt the others, after a frame with motion.
    pub fn adapt_modes(&mut self, old: &Probs, c: &Counts, m: Modes, interp: bool, fine: bool) {
        merge_all(&mut self.inter, &old.inter, &c.inter);
        merge_all(&mut self.compound, &old.compound, &c.compound);
        merge_all(&mut self.compound_ref, &old.compound_ref, &c.compound_ref);
        for i in 0..5 {
            merge_all(
                &mut self.single_ref[i],
                &old.single_ref[i],
                &c.single_ref[i],
            );
        }
        merge_trees(
            INTER_TREE,
            &mut self.inter_mode,
            &old.inter_mode,
            &c.inter_mode,
        );
        merge_trees(INTRA_TREE, &mut self.y_mode, &old.y_mode, &c.y_mode);
        merge_trees(INTRA_TREE, &mut self.uv_mode, &old.uv_mode, &c.uv_mode);
        merge_trees(
            PARTITION_TREE,
            &mut self.partition,
            &old.partition,
            &c.partition,
        );
        if interp {
            merge_trees(INTERP_TREE, &mut self.interp, &old.interp, &c.interp);
        }
        if m.tx == TX_CHOICE {
            const SIZES: &Tree = &[0, 2, -1, 4, -2, -3];
            for i in 0..2 {
                merge_tree(&[0, -1], &mut self.tx8[i], &old.tx8[i], &c.tx[1][i]);
                merge_tree(
                    &[0, 2, -1, -2],
                    &mut self.tx16[i],
                    &old.tx16[i],
                    &c.tx[2][i],
                );
                merge_tree(SIZES, &mut self.tx32[i], &old.tx32[i], &c.tx[3][i]);
            }
        }
        merge_all(&mut self.skip, &old.skip, &c.skip);
        merge_tree(JOINT_TREE, &mut self.joints, &old.joints, &c.joints);
        for ((new, old), c) in self.vectors.iter_mut().zip(&old.vectors).zip(&c.vectors) {
            new.sign = merge(old.sign, c.sign);
            merge_tree(CLASS_TREE, &mut new.classes, &old.classes, &c.classes);
            merge_tree(&[0, -1], &mut new.class0, &old.class0, &c.class0);
            merge_all(&mut new.bits, &old.bits, &c.bits);
            merge_trees(
                FRACTION_TREE,
                &mut new.class0_fraction,
                &old.class0_fraction,
                &c.class0_fraction,
            );
            merge_tree(FRACTION_TREE, &mut new.fraction, &old.fraction, &c.fraction);
            if fine {
                new.class0_fine = merge(old.class0_fine, c.class0_fine);
                new.fine = merge(old.fine, c.fine);
            }
        }
    }
}
