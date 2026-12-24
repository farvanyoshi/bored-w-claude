//! Sizes of blocks and of transforms. Blocks are measured in units of 4
//! pixels, as logarithms.

pub const BLOCK_4X4: u8 = 0;
pub const BLOCK_8X8: u8 = 3;
pub const BLOCK_32X32: u8 = 9;

const BLOCKS: [(u32, u32); 22] = [
    (0, 0),
    (0, 1),
    (1, 0),
    (1, 1),
    (1, 2),
    (2, 1),
    (2, 2),
    (2, 3),
    (3, 2),
    (3, 3),
    (3, 4),
    (4, 3),
    (4, 4),
    (4, 5),
    (5, 4),
    (5, 5),
    (0, 2),
    (2, 0),
    (1, 3),
    (3, 1),
    (2, 4),
    (4, 2),
];

const BLOCK_OF: [[u8; 6]; 6] = {
    let mut of = [[0; 6]; 6];
    let mut i = 0;
    while i < BLOCKS.len() {
        of[BLOCKS[i].0 as usize][BLOCKS[i].1 as usize] = i as u8;
        i += 1;
    }
    of
};

pub fn block_size(wide: u32, high: u32) -> u8 {
    BLOCK_OF[wide as usize][high as usize]
}

#[inline(always)]
pub fn wide(size: u8) -> u32 {
    BLOCKS[size as usize % 22].0
}

#[inline(always)]
pub fn high(size: u8) -> u32 {
    BLOCKS[size as usize % 22].1
}

/// Blocks about as large, for some contexts.
pub fn size_group(size: u8) -> usize {
    (wide(size).min(high(size)) as usize).min(3)
}

/// Whether two pictures can be split along a line in a block.
pub fn has_wedge(size: u8) -> bool {
    let (w, h) = (wide(size), high(size));
    (1..=3).contains(&w) && (1..=3).contains(&h)
}

pub const TX_4X4: u8 = 0;
pub const TX_64X64: u8 = 4;

const TXS: [(u32, u32); 19] = [
    (0, 0),
    (1, 1),
    (2, 2),
    (3, 3),
    (4, 4),
    (0, 1),
    (1, 0),
    (1, 2),
    (2, 1),
    (2, 3),
    (3, 2),
    (3, 4),
    (4, 3),
    (0, 2),
    (2, 0),
    (1, 3),
    (3, 1),
    (2, 4),
    (4, 2),
];

const TX_OF: [[u8; 5]; 5] = {
    let mut of = [[0; 5]; 5];
    let mut i = 0;
    while i < TXS.len() {
        of[TXS[i].0 as usize][TXS[i].1 as usize] = i as u8;
        i += 1;
    }
    of
};

pub fn tx_size(wide: u32, high: u32) -> u8 {
    TX_OF[wide.min(4) as usize][high.min(4) as usize]
}

#[inline(always)]
pub fn tx_wide(tx: u8) -> u32 {
    TXS[tx as usize % 19].0
}

#[inline(always)]
pub fn tx_high(tx: u8) -> u32 {
    TXS[tx as usize % 19].1
}

/// The largest transform in a block.
pub fn max_tx(size: u8) -> u8 {
    tx_size(wide(size), high(size))
}

/// The transform one step smaller.
pub fn split_tx(tx: u8) -> u8 {
    let (w, h) = (tx_wide(tx), tx_high(tx));
    match w.cmp(&h) {
        std::cmp::Ordering::Equal => tx_size(w.saturating_sub(1), h.saturating_sub(1)),
        std::cmp::Ordering::Greater => tx_size(w - 1, h),
        std::cmp::Ordering::Less => tx_size(w, h - 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        for i in 0..22 {
            assert_eq!(block_size(wide(i), high(i)), i);
        }
        // 64x16 to 32x16 to 16x16, 16x4 to 8x4, 32x32 to 16x16
        assert_eq!([18, 10, 14, 3].map(split_tx), [10, 2, 6, 2]);
        assert_eq!(max_tx(15), TX_64X64);
        let wedges = (0..22).filter(|&i| has_wedge(i));
        assert!(wedges.eq([3, 4, 5, 6, 7, 8, 9, 18, 19]));
        let groups = [0, 0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 3, 3, 3, 3, 3, 0, 0, 1, 1, 2, 2];
        assert!((0..22).map(size_group).eq(groups));
    }
}
