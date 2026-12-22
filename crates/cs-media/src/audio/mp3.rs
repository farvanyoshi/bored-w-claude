//! MPEG-1, 2 and 2.5 layer III. The decoder's structure and fast
//! transforms follow minimp3 (public domain, CC0).

use super::mp3_tables::*;
use super::{remix, Decoder};
use crate::util::BitsMsb;
use crate::{Error, Result};

#[derive(Clone, Copy, Debug)]
pub struct FrameHeader {
    pub rate: u32,
    pub channels: u32,
    /// Bytes, header included.
    pub size: usize,
    /// Samples per channel.
    pub samples: u32,
    pub crc: bool,
    kbps: u32,
    mpeg1: bool,
    /// Index into the band tables.
    band: usize,
    mid_side: bool,
    intensity: bool,
}

impl FrameHeader {
    /// A layer III header (free-format streams are not supported).
    pub fn parse(h: &[u8]) -> Option<FrameHeader> {
        const HALF: [[u32; 15]; 2] = [
            [0, 4, 8, 12, 16, 20, 24, 28, 32, 40, 48, 56, 64, 72, 80],
            [0, 16, 20, 24, 28, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160],
        ];
        if h.len() < 4 || h[0] != 0xff || h[1] & 0xe0 != 0xe0 || h[1] >> 3 & 3 == 1 {
            return None;
        }
        let mpeg1 = h[1] & 8 != 0;
        let v25 = h[1] & 0x10 == 0;
        let (layer, bitrate, rate) = (h[1] >> 1 & 3, h[2] >> 4, h[2] >> 2 & 3);
        if layer != 1 || bitrate == 0 || bitrate == 15 || rate == 3 {
            return None;
        }
        let kbps = 2 * HALF[mpeg1 as usize][bitrate as usize];
        let hz = [44100, 48000, 32000][rate as usize] >> !mpeg1 as u32 >> v25 as u32;
        let samples = if mpeg1 { 1152 } else { 576 };
        let table = rate as usize + (mpeg1 as usize + !v25 as usize) * 3;
        let mode = h[3] >> 6;
        Some(FrameHeader {
            rate: hz,
            channels: if mode == 3 { 1 } else { 2 },
            size: (samples * kbps * 125 / hz) as usize + (h[2] >> 1 & 1) as usize,
            samples,
            crc: h[1] & 1 == 0,
            kbps,
            mpeg1,
            band: table.saturating_sub(1),
            mid_side: mode == 1 && h[3] & 0x20 != 0,
            intensity: mode == 1 && h[3] & 0x10 != 0,
        })
    }
    /// Bytes of side information after the header.
    pub fn side_info(&self) -> usize {
        match (self.mpeg1, self.channels) {
            (true, 1) => 17,
            (true, _) => 32,
            (false, 1) => 9,
            (false, _) => 17,
        }
    }
    pub fn same_stream(&self, o: &FrameHeader) -> bool {
        self.rate == o.rate && self.mpeg1 == o.mpeg1 && (self.channels == 1) == (o.channels == 1)
    }
    /// Average frame size without rounding.
    pub fn exact_size(&self) -> f64 {
        (self.samples * self.kbps * 125) as f64 / self.rate as f64
    }
}

#[derive(Clone, Copy, Default)]
struct Granule {
    bits: usize,
    big_values: usize,
    compress: u32,
    gain: i32,
    block_type: u32,
    mixed: bool,
    long: usize,
    short: usize,
    tables: [usize; 3],
    regions: [i32; 3],
    subgain: [u8; 3],
    preflag: bool,
    scale: u32,
    count1: bool,
    scfsi: i32,
}

const SHORT: u32 = 2;
const STOP: u32 = 3;
/// Main data that later frames may refer back to.
const RESERVOIR: usize = 511;

pub(super) struct Mp3Decoder {
    channels: usize,
    reservoir: Vec<u8>,
    overlap: [[f32; 288]; 2],
    qmf: Vec<f32>,
}

impl Mp3Decoder {
    pub fn new(channels: u32) -> Mp3Decoder {
        Mp3Decoder {
            channels: channels as usize,
            reservoir: Vec::new(),
            overlap: [[0.0; 288]; 2],
            qmf: vec![0.0; 15 * 64],
        }
    }
}

impl Decoder for Mp3Decoder {
    fn decode(&mut self, d: &[u8], out: &mut Vec<f32>) -> Result<()> {
        let h = FrameHeader::parse(d).ok_or(Error::Invalid("MP3 frame header"))?;
        let d = &d[..d.len().min(h.size)];
        let nch = h.channels as usize;
        let ngr = if h.mpeg1 { 2 } else { 1 };
        let mut pcm = vec![0f32; 576 * nch * ngr];
        let start = 4 + if h.crc { 2 } else { 0 };
        let result = self.frame(&h, d.get(start..).unwrap_or(&[]), &mut pcm);
        // a broken frame still takes its time
        remix(&pcm, nch, self.channels, out);
        result
    }
    fn reset(&mut self) {
        self.reservoir.clear();
        self.overlap = [[0.0; 288]; 2];
        self.qmf.fill(0.0);
    }
}

impl Mp3Decoder {
    fn frame(&mut self, h: &FrameHeader, d: &[u8], pcm: &mut [f32]) -> Result<()> {
        let nch = h.channels as usize;
        let mut side = BitsMsb::new(d);
        let info = side_info(&mut side, h);
        let body = d.get(h.side_info()..).unwrap_or(&[]);
        let (back, gr) = match info {
            Ok(i) => i,
            Err(e) => {
                self.keep(body);
                return Err(e);
            }
        };
        if back > self.reservoir.len() {
            // the frames before are missing (after a seek): stay silent
            self.keep(body);
            return Ok(());
        }
        let mut main = self.reservoir.split_off(self.reservoir.len() - back);
        main.extend_from_slice(body);
        let total: usize = gr.iter().map(|g| g.bits).sum();
        if total > main.len() * 8 {
            self.keep(body);
            return Err(Error::Eof);
        }
        let mut b = BitsMsb::new(&main);
        // kept between granules, which can share scale factors
        let mut ist = [[0u8; 40]; 2];
        for (g, pcm) in gr.chunks(nch).zip(pcm.chunks_mut(576 * nch)) {
            let mut x = [[0f32; 576]; 2];
            for c in 0..nch {
                let end = b.pos + g[c].bits;
                let mut scf = [0f32; 40];
                scale_factors(h, &g[c], c, &mut b, &mut ist[c], &mut scf);
                huffman(&mut x[c], &mut b, &g[c], h.band, &scf, end);
                b.pos = end;
            }
            if h.intensity {
                intensity(&mut x, &mut ist[1], g, h);
            } else if h.mid_side {
                let (l, r) = x.split_at_mut(1);
                mid_side(&mut l[0], &mut r[0]);
            }
            for c in 0..nch {
                let mut bands = 31;
                let long = if g[c].mixed {
                    2 << (h.band == 1) as usize
                } else {
                    0
                };
                if g[c].short > 0 {
                    bands = usize::saturating_sub(long, 1);
                    reorder(
                        &mut x[c][long * 18..],
                        &band_table(&g[c], h.band)[g[c].long..],
                    );
                }
                antialias(&mut x[c], bands);
                imdct(&mut x[c], &mut self.overlap[c], g[c].block_type, long);
                for (i, v) in x[c].iter_mut().enumerate() {
                    if i / 18 % 2 == 1 && i % 18 % 2 == 1 {
                        *v = -*v;
                    }
                }
            }
            self.synthesis(&mut x, nch, pcm);
        }
        let used = b.pos.div_ceil(8);
        let rest = &main[used.min(main.len())..];
        self.reservoir = rest[rest.len().saturating_sub(RESERVOIR)..].to_vec();
        Ok(())
    }

    fn keep(&mut self, body: &[u8]) {
        self.reservoir.extend_from_slice(body);
        let n = self.reservoir.len().saturating_sub(RESERVOIR);
        self.reservoir.drain(..n);
    }

    /// The polyphase filter bank: 18 time slots of 32 subbands into 576
    /// samples.
    fn synthesis(&mut self, x: &mut [[f32; 576]; 2], nch: usize, pcm: &mut [f32]) {
        for x in x.iter_mut().take(nch) {
            dct2(x);
        }
        let mut lines = vec![0f32; (18 + 15) * 64];
        lines[..15 * 64].copy_from_slice(&self.qmf);
        for i in (0..18).step_by(2) {
            let out = &mut pcm[32 * nch * i..][..64 * nch];
            synth(x, i, out, nch, &mut lines[i * 64..]);
        }
        self.qmf.copy_from_slice(&lines[18 * 64..]);
    }
}

fn band_table(g: &Granule, band: usize) -> &'static [u8] {
    if g.short == 0 {
        &SCF_LONG[band]
    } else if g.mixed {
        &SCF_MIXED[band]
    } else {
        &SCF_SHORT[band]
    }
}

fn side_info(b: &mut BitsMsb, h: &FrameHeader) -> Result<(usize, Vec<Granule>)> {
    let mut count = h.channels as usize;
    let mut scfsi = 0u32;
    let back;
    if h.mpeg1 {
        count *= 2;
        back = b.get(9) as usize;
        scfsi = b.get(7 + count as u32);
    } else {
        back = (b.get(8 + count as u32) >> count) as usize;
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if h.channels == 1 {
            scfsi <<= 4;
        }
        let mut g = Granule {
            bits: b.get(12) as usize,
            big_values: b.get(9) as usize,
            gain: b.get(8) as i32,
            compress: b.get(if h.mpeg1 { 4 } else { 9 }),
            long: 22,
            ..Default::default()
        };
        if g.big_values > 288 {
            return Err(Error::Invalid("MP3 side information"));
        }
        let tables;
        if b.flag() {
            g.block_type = b.get(2);
            if g.block_type == 0 {
                return Err(Error::Invalid("MP3 block type"));
            }
            g.mixed = b.flag();
            g.regions = [7, 255, 255];
            if g.block_type == SHORT {
                scfsi &= 0x0f0f;
                if g.mixed {
                    g.long = if h.mpeg1 { 8 } else { 6 };
                    g.short = 30;
                } else {
                    g.regions[0] = 8;
                    g.long = 0;
                    g.short = 39;
                }
            }
            tables = b.get(10) << 5;
            for s in &mut g.subgain {
                *s = b.get(3) as u8;
            }
        } else {
            tables = b.get(15);
            g.regions = [b.get(4) as i32, b.get(3) as i32, 255];
        }
        g.tables = [
            tables as usize >> 10,
            tables as usize >> 5 & 31,
            tables as usize & 31,
        ];
        g.preflag = if h.mpeg1 { b.flag() } else { g.compress >= 500 };
        g.scale = b.get(1);
        g.count1 = b.flag();
        g.scfsi = (scfsi >> 12 & 15) as i32;
        scfsi <<= 4;
        out.push(g);
    }
    if b.overrun() {
        return Err(Error::Eof);
    }
    Ok((back, out))
}

/// `y * 2^(-e/4)`
fn ldexp_q2(y: f32, e: i32) -> f32 {
    y * (-e as f32 * 0.25).exp2()
}

fn scale_factors(
    h: &FrameHeader,
    g: &Granule,
    ch: usize,
    b: &mut BitsMsb,
    ist: &mut [u8; 40],
    scf: &mut [f32; 40],
) {
    const PARTITIONS: [[u8; 28]; 3] = [
        [
            6, 5, 5, 5, 6, 5, 5, 5, 6, 5, 7, 3, 11, 10, 0, 0, 7, 7, 7, 0, 6, 6, 6, 3, 8, 8, 5, 0,
        ],
        [
            8, 9, 6, 12, 6, 9, 9, 9, 6, 9, 12, 6, 15, 18, 0, 0, 6, 15, 12, 0, 6, 12, 9, 6, 6, 18,
            9, 0,
        ],
        [
            9, 9, 6, 12, 9, 9, 9, 9, 9, 9, 12, 6, 18, 18, 0, 0, 12, 12, 12, 0, 12, 9, 9, 6, 15, 12,
            9, 0,
        ],
    ];
    let mut part = &PARTITIONS[(g.short > 0) as usize + (g.long == 0) as usize][..];
    let mut sizes = [0u32; 4];
    let mut scfsi = g.scfsi;
    if h.mpeg1 {
        const SIZES: [u8; 16] = [0, 1, 2, 3, 12, 5, 6, 7, 9, 10, 11, 13, 14, 15, 18, 19];
        let s = SIZES[g.compress as usize] as u32;
        sizes = [s >> 2, s >> 2, s & 3, s & 3];
    } else {
        const MOD: [i32; 24] = [
            5, 5, 4, 4, 5, 5, 4, 1, 4, 3, 1, 1, 5, 6, 6, 1, 4, 4, 4, 1, 4, 3, 1, 1,
        ];
        let is = (h.intensity && ch == 1) as usize;
        let mut c = g.compress as i32 >> is;
        let mut k = is * 12;
        loop {
            let mut product = 1;
            for i in (0..4).rev() {
                sizes[i] = (c / product % MOD[k + i]) as u32;
                product *= MOD[k + i];
            }
            c -= product;
            k += 4;
            if c < 0 || k >= 24 {
                break;
            }
        }
        part = &part[k.min(24)..];
        scfsi = -16;
    }
    let mut iscf = [0u8; 40];
    let mut at = 0;
    for i in 0..4 {
        let n = part[i] as usize;
        if n == 0 {
            break;
        }
        for k in at..(at + n).min(39) {
            if scfsi & 8 != 0 {
                iscf[k] = ist[k];
            } else {
                let s = b.get(sizes[i]);
                let max = (1u32 << sizes[i]) - 1;
                ist[k] = if scfsi < 0 && sizes[i] > 0 && s == max {
                    255
                } else {
                    s as u8
                };
                iscf[k] = s as u8;
            }
        }
        at += n;
        scfsi *= 2;
    }
    let shift = g.scale + 1;
    if g.short > 0 {
        for i in 0..g.short {
            iscf[g.long + i] += g.subgain[i % 3] << (3 - shift);
        }
    } else if g.preflag {
        for (i, p) in [1, 1, 1, 1, 2, 2, 3, 3, 3, 2].into_iter().enumerate() {
            iscf[11 + i] += p;
        }
    }
    // the output is scaled to ±32768 in the synthesis window
    let exp = g.gain - 214 - if h.mid_side { 2 } else { 0 };
    let gain = ldexp_q2(1.0, -exp);
    for (s, &i) in scf.iter_mut().zip(&iscf).take(g.long + g.short) {
        *s = ldexp_q2(gain, (i as i32) << shift);
    }
}

fn pow43(x: u32) -> f32 {
    static TABLE: std::sync::OnceLock<Vec<f32>> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        (0..8207)
            .map(|i| (i as f64).powf(4.0 / 3.0) as f32)
            .collect()
    });
    t[(x as usize).min(8206)]
}

fn huffman(x: &mut [f32; 576], b: &mut BitsMsb, g: &Granule, band: usize, scf: &[f32], end: usize) {
    let mut sfb = band_table(g, band).iter().map(|&n| n as usize / 2);
    let mut scf = scf.iter().copied();
    let mut left = g.big_values as i32;
    let mut at = 0;
    let mut region = 0;
    let mut gain = 0.0;
    while left > 0 && region < 3 {
        let table = &HUFFMAN[HUFFMAN_AT[g.tables[region]] as usize..];
        let linbits = LINBITS[g.tables[region]] as u32;
        let mut bands = g.regions[region];
        region += 1;
        loop {
            let Some(pairs) = sfb.next().filter(|&n| n > 0) else {
                return;
            };
            gain = scf.next().unwrap_or(0.0);
            for _ in 0..(left as usize).min(pairs) {
                let mut w = 5;
                let mut leaf = table[(b.peek32() >> (32 - w)) as usize] as i32;
                while leaf < 0 {
                    b.pos += w as usize;
                    w = leaf as u32 & 7;
                    let i = (b.peek32() >> (32 - w)) as i32 - (leaf >> 3);
                    leaf = table.get(i as usize).copied().unwrap_or(0) as i32;
                }
                b.pos += (leaf >> 8) as usize;
                for _ in 0..2 {
                    let mut v = leaf as u32 & 15;
                    leaf >>= 4;
                    if v > 0 {
                        if v == 15 && linbits > 0 {
                            v += b.get(linbits);
                        }
                        let s = pow43(v) * gain;
                        x[at] = if b.flag() { -s } else { s };
                    }
                    at += 1;
                }
            }
            left -= pairs as i32;
            bands -= 1;
            if left <= 0 || bands < 0 {
                break;
            }
        }
        if b.pos > end {
            return;
        }
    }
    // quadruples of 0 and ±1, up to the end of the granule's bits
    let mut room = -left;
    'quads: loop {
        let table = if g.count1 { &COUNT1_B[..] } else { &COUNT1_A };
        let mut leaf = table[(b.peek32() >> 28) as usize] as u32;
        if leaf & 8 == 0 {
            let w = leaf & 3;
            let next = ((b.peek32() << 4) as u64) >> (32 - w);
            leaf = table[(leaf >> 3) as usize + next as usize] as u32;
        }
        b.pos += (leaf & 7) as usize;
        if b.pos > end {
            return;
        }
        for i in 0..4 {
            if i % 2 == 0 {
                if room == 0 {
                    let Some(pairs) = sfb.next().filter(|&n| n > 0) else {
                        break 'quads;
                    };
                    room = pairs as i32;
                    gain = scf.next().unwrap_or(0.0);
                }
                room -= 1;
            }
            if leaf & (128 >> i) != 0 {
                x[at + i] = if b.flag() { -gain } else { gain };
            }
        }
        at += 4;
        if at + 4 > 576 {
            return;
        }
    }
}

fn mid_side(l: &mut [f32], r: &mut [f32]) {
    for (l, r) in l.iter_mut().zip(r) {
        (*l, *r) = (*l + *r, *l - *r);
    }
}

fn intensity(x: &mut [[f32; 576]; 2], ist: &mut [u8; 40], g: &[Granule], h: &FrameHeader) {
    const PAN: [[f32; 2]; 7] = [
        [0.0, 1.0],
        [0.211_324_87, 0.788_675_1],
        [0.366_025_4, 0.633_974_6],
        [0.5, 0.5],
        [0.633_974_6, 0.366_025_4],
        [0.788_675_1, 0.211_324_87],
        [1.0, 0.0],
    ];
    let bands = band_table(&g[0], h.band);
    let count = g[0].long + g[0].short;
    // the last band of each window in which the right channel has data
    let mut max = [-1i32; 3];
    let mut at = 0;
    for (i, &n) in bands.iter().take(count).enumerate() {
        if x[1][at..at + n as usize].iter().any(|&v| v != 0.0) {
            max[i % 3] = i as i32;
        }
        at += n as usize;
    }
    if g[0].long > 0 {
        max = [max[0].max(max[1]).max(max[2]); 3];
    }
    let blocks = if g[0].short > 0 { 3 } else { 1 };
    for i in 0..blocks {
        let top = count - blocks + i;
        let prev = top - blocks;
        ist[top] = if max[i] >= prev as i32 {
            if h.mpeg1 {
                3
            } else {
                0
            }
        } else {
            ist[prev]
        };
    }
    let half = g[1].compress & 1;
    let (l, r) = x.split_at_mut(1);
    let mut at = 0;
    for (i, &n) in bands.iter().enumerate().take_while(|b| *b.1 > 0) {
        let range = at..at + n as usize;
        at = range.end;
        let (l, r) = (&mut l[0][range.clone()], &mut r[0][range]);
        let pos = ist[i] as u32;
        if i as i32 > max[i % 3] && pos < if h.mpeg1 { 7 } else { 64 } {
            let s = if h.mid_side {
                std::f32::consts::SQRT_2
            } else {
                1.0
            };
            let [kl, kr] = if h.mpeg1 {
                PAN[pos as usize]
            } else {
                let k = ldexp_q2(1.0, (((pos + 1) >> 1) << half) as i32);
                if pos & 1 != 0 {
                    [k, 1.0]
                } else {
                    [1.0, k]
                }
            };
            for (l, r) in l.iter_mut().zip(r) {
                *r = *l * kr * s;
                *l *= kl * s;
            }
        } else if h.mid_side {
            mid_side(l, r);
        }
    }
}

/// Short blocks: from three windows per band to interleaved lines.
fn reorder(x: &mut [f32], sfb: &[u8]) {
    let src = x.to_vec();
    let mut at = 0;
    for n in sfb.chunks_exact(3).map(|b| b[0] as usize) {
        if n == 0 || at + 3 * n > x.len() {
            break;
        }
        for i in 0..n {
            for w in 0..3 {
                x[at + 3 * i + w] = src[at + w * n + i];
            }
        }
        at += 3 * n;
    }
}

fn antialias(x: &mut [f32; 576], bands: usize) {
    const A: [f32; 8] = [
        0.857_492_9,
        0.881_742,
        0.949_628_65,
        0.983_314_6,
        0.995_517_8,
        0.999_160_6,
        0.999_899_2,
        0.999_993_16,
    ];
    const B: [f32; 8] = [
        0.514_495_76,
        0.471_731_97,
        0.313_377_45,
        0.181_913_2,
        0.094_574_19,
        0.040_965_58,
        0.014_198_56,
        0.003_699_97,
    ];
    for b in 0..bands {
        for i in 0..8 {
            let u = x[18 * b + 18 + i];
            let d = x[18 * b + 17 - i];
            x[18 * b + 18 + i] = u * A[i] - d * B[i];
            x[18 * b + 17 - i] = u * B[i] + d * A[i];
        }
    }
}

fn dct3_9(y: &mut [f32; 9]) {
    let [mut s0, mut s1, mut s2, mut s3, mut s4, mut s5, mut s6, mut s7, mut s8] = *y;
    let mut t0 = s0 + s6 * 0.5;
    s0 -= s6;
    let mut t4 = (s4 + s2) * 0.939_692_6;
    let mut t2 = (s8 + s2) * 0.766_044_44;
    s6 = (s4 - s8) * 0.173_648_18;
    s4 += s8 - s2;
    s2 = s0 - s4 * 0.5;
    y[4] = s4 + s0;
    s8 = t0 - t2 + s6;
    s0 = t0 - t4 + t2;
    s4 = t0 + t4 - s6;
    s3 *= 0.866_025_4;
    t0 = (s5 + s1) * 0.984_807_7;
    t4 = (s5 - s7) * 0.342_020_14;
    t2 = (s1 + s7) * 0.642_787_6;
    s1 = (s1 - s5 - s7) * 0.866_025_4;
    s5 = t0 - s3 - t2;
    s7 = t4 - s3 - t0;
    s3 = t4 + s3 - t2;
    y[0] = s4 - s7;
    y[1] = s2 + s1;
    y[2] = s0 - s3;
    y[3] = s8 + s5;
    y[5] = s8 - s5;
    y[6] = s0 + s3;
    y[7] = s2 - s1;
    y[8] = s4 + s7;
}

fn imdct36(x: &mut [f32], overlap: &mut [f32], window: &[f32; 18]) {
    const TWID: [f32; 18] = [
        0.737_277_3,
        0.793_353_3,
        0.843_391_5,
        0.887_010_8,
        0.923_879_5,
        0.953_716_95,
        0.976_296,
        0.991_444_9,
        0.999_048_2,
        0.675_590_2,
        0.608_761_4,
        0.537_299_6,
        0.461_748_6,
        0.382_683_43,
        0.300_705_8,
        0.216_439_6,
        0.130_526_19,
        0.043_619_38,
    ];
    for (x, overlap) in x.chunks_exact_mut(18).zip(overlap.chunks_exact_mut(9)) {
        let mut co = [0f32; 9];
        let mut si = [0f32; 9];
        co[0] = -x[0];
        si[0] = x[17];
        for i in 0..4 {
            si[8 - 2 * i] = x[4 * i + 1] - x[4 * i + 2];
            co[1 + 2 * i] = x[4 * i + 1] + x[4 * i + 2];
            si[7 - 2 * i] = x[4 * i + 4] - x[4 * i + 3];
            co[2 + 2 * i] = -(x[4 * i + 3] + x[4 * i + 4]);
        }
        dct3_9(&mut co);
        dct3_9(&mut si);
        for i in [1, 3, 5, 7] {
            si[i] = -si[i];
        }
        for i in 0..9 {
            let o = overlap[i];
            let sum = co[i] * TWID[9 + i] + si[i] * TWID[i];
            overlap[i] = co[i] * TWID[i] - si[i] * TWID[9 + i];
            x[i] = o * window[i] - sum * window[9 + i];
            x[17 - i] = o * window[9 + i] + sum * window[i];
        }
    }
}

fn idct3(x0: f32, x1: f32, x2: f32) -> [f32; 3] {
    let m = x1 * 0.866_025_4;
    let a = x0 - x2 * 0.5;
    [a + m, x0 + x2, a - m]
}

fn imdct12(x: &[f32], dst: &mut [f32], overlap: &mut [f32]) {
    const TWID: [f32; 6] = [
        0.793_353_3,
        0.923_879_5,
        0.991_444_9,
        0.608_761_4,
        0.382_683_43,
        0.130_526_19,
    ];
    let co = idct3(-x[0], x[6] + x[3], x[12] + x[9]);
    let mut si = idct3(x[15], x[12] - x[9], x[6] - x[3]);
    si[1] = -si[1];
    for i in 0..3 {
        let o = overlap[i];
        let sum = co[i] * TWID[3 + i] + si[i] * TWID[i];
        overlap[i] = co[i] * TWID[i] - si[i] * TWID[3 + i];
        dst[i] = o * TWID[2 - i] - sum * TWID[5 - i];
        dst[5 - i] = o * TWID[5 - i] + sum * TWID[2 - i];
    }
}

fn imdct(x: &mut [f32; 576], overlap: &mut [f32; 288], block_type: u32, long: usize) {
    const LONG: [f32; 18] = [
        0.999_048_2,
        0.991_444_9,
        0.976_296,
        0.953_716_95,
        0.923_879_5,
        0.887_010_8,
        0.843_391_5,
        0.793_353_3,
        0.737_277_3,
        0.043_619_38,
        0.130_526_19,
        0.216_439_6,
        0.300_705_8,
        0.382_683_43,
        0.461_748_6,
        0.537_299_6,
        0.608_761_4,
        0.675_590_2,
    ];
    const STOP_WINDOW: [f32; 18] = [
        1.0,
        1.0,
        1.0,
        1.0,
        1.0,
        1.0,
        0.991_444_9,
        0.923_879_5,
        0.793_353_3,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.130_526_19,
        0.382_683_43,
        0.608_761_4,
    ];
    let (a, x) = x.split_at_mut(18 * long);
    let (o, overlap) = overlap.split_at_mut(9 * long);
    imdct36(a, o, &LONG);
    if block_type != SHORT {
        let w = if block_type == STOP {
            &STOP_WINDOW
        } else {
            &LONG
        };
        return imdct36(x, overlap, w);
    }
    for (x, o) in x.chunks_exact_mut(18).zip(overlap.chunks_exact_mut(9)) {
        let mut t = [0f32; 18];
        t.copy_from_slice(x);
        x[..6].copy_from_slice(&o[..6]);
        let (first, rest) = o.split_at_mut(6);
        imdct12(&t, &mut x[6..12], rest);
        imdct12(&t[1..], &mut x[12..], rest);
        imdct12(&t[2..], first, rest);
    }
}

/// 32-point DCT-II of every time slot, across the subbands.
fn dct2(g: &mut [f32; 576]) {
    const SEC: [f32; 24] = [
        10.190_008,
        0.500_603,
        0.502_419_3,
        3.407_608_5,
        0.505_470_93,
        0.522_498_6,
        2.057_781,
        0.515_447_3,
        0.566_944_06,
        1.484_164_6,
        0.531_042_6,
        0.646_821_8,
        1.169_439_9,
        0.553_103_9,
        0.788_154_6,
        0.972_568_2,
        0.582_935,
        1.060_677_6,
        0.839_349_6,
        0.622_504_1,
        1.722_447_2,
        0.744_536_3,
        0.674_808_3,
        5.101_148_6,
    ];
    for k in 0..18 {
        let y = &mut g[k..];
        let mut t = [[0f32; 8]; 4];
        for i in 0..8 {
            let (x0, x1) = (y[i * 18], y[(15 - i) * 18]);
            let (x2, x3) = (y[(16 + i) * 18], y[(31 - i) * 18]);
            let t0 = x0 + x3;
            let t1 = x1 + x2;
            let t2 = (x1 - x2) * SEC[3 * i];
            let t3 = (x0 - x3) * SEC[3 * i + 1];
            t[0][i] = t0 + t1;
            t[1][i] = (t0 - t1) * SEC[3 * i + 2];
            t[2][i] = t3 + t2;
            t[3][i] = (t3 - t2) * SEC[3 * i + 2];
        }
        for x in &mut t {
            let [mut x0, mut x1, mut x2, mut x3, mut x4, mut x5, mut x6, mut x7] = *x;
            let mut xt = x0 - x7;
            x0 += x7;
            x7 = x1 - x6;
            x1 += x6;
            x6 = x2 - x5;
            x2 += x5;
            x5 = x3 - x4;
            x3 += x4;
            x4 = x0 - x3;
            x0 += x3;
            x3 = x1 - x2;
            x1 += x2;
            x[0] = x0 + x1;
            x[4] = (x0 - x1) * 0.707_106_77;
            x5 += x6;
            x6 = (x6 + x7) * 0.707_106_77;
            x7 += xt;
            x3 = (x3 + x4) * 0.707_106_77;
            x5 -= x7 * 0.198_912_37;
            x7 += x5 * 0.382_683_43;
            x5 -= x7 * 0.198_912_37;
            x0 = xt - x6;
            xt += x6;
            x[1] = (xt + x7) * 0.509_795_6;
            x[2] = (x4 + x3) * 0.541_196_1;
            x[3] = (x0 - x5) * 0.601_344_9;
            x[5] = (x0 + x5) * 0.899_976_2;
            x[6] = (x4 - x3) * 1.306_563;
            x[7] = (xt - x7) * 2.562_915_6;
        }
        for i in 0..7 {
            let y = &mut y[i * 72..];
            let s = t[3][i] + t[3][i + 1];
            y[0] = t[0][i];
            y[18] = t[2][i] + s;
            y[36] = t[1][i] + t[1][i + 1];
            y[54] = t[2][i + 1] + s;
        }
        y[504] = t[0][7];
        y[522] = t[2][7] + t[3][7];
        y[540] = t[1][7];
        y[558] = t[3][7];
    }
}

const PCM_SCALE: f32 = 1.0 / 32768.0;

fn synth_pair(z: &[f32]) -> (f32, f32) {
    let a = (z[14 * 64] - z[0]) * 29.0
        + (z[64] + z[13 * 64]) * 213.0
        + (z[12 * 64] - z[2 * 64]) * 459.0
        + (z[3 * 64] + z[11 * 64]) * 2037.0
        + (z[10 * 64] - z[4 * 64]) * 5153.0
        + (z[5 * 64] + z[9 * 64]) * 6574.0
        + (z[8 * 64] - z[6 * 64]) * 37489.0
        + z[7 * 64] * 75038.0;
    let z = &z[2..];
    let b = z[14 * 64] * 104.0
        + z[12 * 64] * 1567.0
        + z[10 * 64] * 9727.0
        + z[8 * 64] * 64019.0
        + z[6 * 64] * -9975.0
        + z[4 * 64] * -45.0
        + z[2 * 64] * 146.0
        + z[0] * -5.0;
    (a * PCM_SCALE, b * PCM_SCALE)
}

/// Two time slots of both channels.
fn synth(x: &[[f32; 576]; 2], slot: usize, out: &mut [f32], nch: usize, lines: &mut [f32]) {
    let l = &x[0][slot..];
    let r = &x[nch - 1][slot..];
    const Z: usize = 15 * 64;
    lines[Z + 60] = l[18 * 16];
    lines[Z + 61] = r[18 * 16];
    lines[Z + 62] = l[0];
    lines[Z + 63] = r[0];
    lines[Z + 124] = l[1 + 18 * 16];
    lines[Z + 125] = r[1 + 18 * 16];
    lines[Z + 126] = l[1];
    lines[Z + 127] = r[1];
    for (c, at) in [(nch - 1, 1), (0, 0)] {
        let (a, b) = synth_pair(&lines[60 + at..]);
        out[c] = a;
        out[16 * nch + c] = b;
        let (a, b) = synth_pair(&lines[60 + 64 + at..]);
        out[32 * nch + c] = a;
        out[48 * nch + c] = b;
    }
    for (w, i) in WINDOW.chunks_exact(16).zip((0..15).rev()) {
        let z = Z + 4 * i;
        lines[z] = l[18 * (31 - i)];
        lines[z + 1] = r[18 * (31 - i)];
        lines[z + 2] = l[1 + 18 * (31 - i)];
        lines[z + 3] = r[1 + 18 * (31 - i)];
        lines[z + 64] = l[1 + 18 * (1 + i)];
        lines[z + 65] = r[1 + 18 * (1 + i)];
        lines[z - 62] = l[18 * (1 + i)];
        lines[z - 61] = r[18 * (1 + i)];
        let mut a = [0f32; 4];
        let mut b = [0f32; 4];
        for k in 0..8 {
            let (w0, w1) = (w[2 * k], w[2 * k + 1]);
            let sign = if k % 2 == 0 { 1.0 } else { -1.0 };
            let vz = &lines[z - 64 * k..][..4];
            let vy = &lines[z - 64 * (15 - k)..][..4];
            for j in 0..4 {
                b[j] += vz[j] * w1 + vy[j] * w0;
                a[j] += (vz[j] * w0 - vy[j] * w1) * sign;
            }
        }
        // j: left and right of the first slot, then of the second
        for j in 0..4 {
            let c = if j % 2 == 0 { 0 } else { nch - 1 };
            let base = 32 * (j / 2);
            out[(base + 15 - i) * nch + c] = a[j] * PCM_SCALE;
            out[(base + 17 + i) * nch + c] = b[j] * PCM_SCALE;
        }
    }
}
