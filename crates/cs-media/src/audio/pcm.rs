//! Uncompressed samples, A-law and µ-law.

use super::Decoder;
use crate::{Pcm, Result};

pub(super) struct PcmDecoder {
    pub format: Pcm,
    pub channels: usize,
}

fn a_law(b: u8) -> f32 {
    let b = b ^ 0x55;
    let (e, m) = ((b >> 4 & 7) as i32, (b & 15) as i32);
    let v = if e == 0 {
        (m << 4) + 8
    } else {
        ((m << 4) + 0x108) << (e - 1)
    };
    let v = v as f32 / 32768.0;
    if b & 0x80 != 0 {
        v
    } else {
        -v
    }
}

fn mu_law(b: u8) -> f32 {
    let b = !b;
    let (e, m) = ((b >> 4 & 7) as i32, (b & 15) as i32);
    let v = (((m << 3) + 0x84) << e) - 0x84;
    let v = v as f32 / 32768.0;
    if b & 0x80 != 0 {
        -v
    } else {
        v
    }
}

impl Decoder for PcmDecoder {
    fn decode(&mut self, p: &[u8], out: &mut Vec<f32>) -> Result<()> {
        // numbers that aren't become silence
        let clean = |v: f32| {
            if v.is_finite() {
                v.clamp(-8.0, 8.0)
            } else {
                0.0
            }
        };
        let from = out.len();
        match self.format {
            Pcm::U8 => out.extend(p.iter().map(|&b| (b as f32 - 128.0) / 128.0)),
            Pcm::I8 => out.extend(p.iter().map(|&b| b as i8 as f32 / 128.0)),
            Pcm::ALaw => out.extend(p.iter().map(|&b| a_law(b))),
            Pcm::MuLaw => out.extend(p.iter().map(|&b| mu_law(b))),
            Pcm::Int { bytes, big_endian } => {
                let n = (bytes as usize).clamp(1, 4);
                out.extend(p.chunks_exact(n).map(|c| {
                    let v = if big_endian {
                        c.iter().fold(0u32, |v, &b| v << 8 | b as u32)
                    } else {
                        c.iter().rev().fold(0u32, |v, &b| v << 8 | b as u32)
                    };
                    ((v << (32 - 8 * n)) as i32) as f32 / 2_147_483_648.0
                }));
            }
            Pcm::F32 { big_endian } => out.extend(p.chunks_exact(4).map(|c| {
                let b = [c[0], c[1], c[2], c[3]];
                clean(if big_endian {
                    f32::from_be_bytes(b)
                } else {
                    f32::from_le_bytes(b)
                })
            })),
            Pcm::F64 { big_endian } => out.extend(p.chunks_exact(8).map(|c| {
                let b = [c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]];
                clean(if big_endian {
                    f64::from_be_bytes(b)
                } else {
                    f64::from_le_bytes(b)
                } as f32)
            })),
        }
        // a cut-off frame at the end
        out.truncate(out.len() - (out.len() - from) % self.channels);
        Ok(())
    }
    fn reset(&mut self) {}
}
