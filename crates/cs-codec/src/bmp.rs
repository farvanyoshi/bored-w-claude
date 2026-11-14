//! BMP decoder: 1/4/8-bit palettes, 16/24/32-bit (BI_RGB and BI_BITFIELDS),
//! bottom-up and top-down rows.

use crate::{CodecError, Result, RgbaImage};

pub fn is_bmp(data: &[u8]) -> bool {
    data.len() > 26 && data.starts_with(b"BM")
}

fn u16le(d: &[u8], o: usize) -> Result<u32> {
    Ok(u16::from_le_bytes([
        *d.get(o).ok_or(CodecError::Truncated)?,
        *d.get(o + 1).ok_or(CodecError::Truncated)?,
    ]) as u32)
}
fn u32le(d: &[u8], o: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(
        d.get(o..o + 4)
            .ok_or(CodecError::Truncated)?
            .try_into()
            .unwrap(),
    ))
}

pub fn decode(data: &[u8]) -> Result<RgbaImage> {
    if !is_bmp(data) {
        return Err(CodecError::Invalid("not a BMP"));
    }
    let px_off = u32le(data, 10)? as usize;
    let hdr = u32le(data, 14)? as usize;
    if hdr < 40 {
        return Err(CodecError::Unsupported("OS/2 BMP"));
    }
    let w = u32le(data, 18)? as i32;
    let h = u32le(data, 22)? as i32;
    let bpp = u16le(data, 28)?;
    let compression = u32le(data, 30)?;
    let (w, top_down, h) = (w.unsigned_abs(), h < 0, h.unsigned_abs());
    if w == 0 || h == 0 || w as u64 * h as u64 > crate::MAX_PIXELS {
        return Err(CodecError::TooLarge);
    }
    let mut masks = [0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000];
    if bpp == 16 {
        masks = [0x7C00, 0x03E0, 0x001F, 0];
    }
    if compression == 3 || compression == 6 {
        masks[0] = u32le(data, 54)?;
        masks[1] = u32le(data, 58)?;
        masks[2] = u32le(data, 62)?;
        masks[3] = if hdr >= 56 || compression == 6 {
            u32le(data, 66).unwrap_or(0)
        } else {
            0
        };
    } else if compression != 0 {
        return Err(CodecError::Unsupported("compressed BMP"));
    }
    if bpp == 32 && compression == 0 {
        masks[3] = 0; // BI_RGB 32-bit: the 4th byte is usually unused
    }
    let colors = match u32le(data, 46)? {
        0 if bpp <= 8 => 1 << bpp,
        n => n,
    } as usize;
    let pal_off = 14 + hdr;
    let palette: Vec<[u8; 3]> = if bpp <= 8 {
        (0..colors.min(256))
            .map(|i| {
                data.get(pal_off + 4 * i..pal_off + 4 * i + 3)
                    .map(|c| [c[2], c[1], c[0]])
                    .unwrap_or([0, 0, 0])
            })
            .collect()
    } else {
        Vec::new()
    };
    let row_bytes = ((w * bpp as u32).div_ceil(32) * 4) as usize;
    let mut out = vec![255u8; (w * h * 4) as usize];
    let extract = |v: u32, m: u32| -> u8 {
        if m == 0 {
            return 255;
        }
        let shift = m.trailing_zeros();
        let bits = (m >> shift).count_ones();
        let x = (v & m) >> shift;
        ((x * 255 + ((1 << bits) - 1) / 2) / ((1 << bits) - 1)) as u8
    };
    for row in 0..h {
        let src_row = if top_down { row } else { h - 1 - row };
        let base = px_off + src_row as usize * row_bytes;
        let line = data
            .get(base..base + row_bytes)
            .ok_or(CodecError::Truncated)?;
        for x in 0..w as usize {
            let rgba = match bpp {
                1 | 4 | 8 => {
                    let bit = x * bpp as usize;
                    let byte = line[bit / 8];
                    let idx = (byte >> (8 - bpp as usize - bit % 8)) & ((1u16 << bpp) - 1) as u8;
                    let c = palette.get(idx as usize).copied().unwrap_or([0, 0, 0]);
                    [c[0], c[1], c[2], 255]
                }
                24 => [line[x * 3 + 2], line[x * 3 + 1], line[x * 3], 255],
                16 | 32 => {
                    let v = if bpp == 16 {
                        u16::from_le_bytes([line[x * 2], line[x * 2 + 1]]) as u32
                    } else {
                        u32::from_le_bytes([
                            line[x * 4],
                            line[x * 4 + 1],
                            line[x * 4 + 2],
                            line[x * 4 + 3],
                        ])
                    };
                    [
                        extract(v, masks[0]),
                        extract(v, masks[1]),
                        extract(v, masks[2]),
                        extract(v, masks[3]),
                    ]
                }
                _ => return Err(CodecError::Unsupported("BMP bit depth")),
            };
            let o = (row as usize * w as usize + x) * 4;
            out[o..o + 4].copy_from_slice(&rgba);
        }
    }
    Ok(RgbaImage {
        width: w,
        height: h,
        data: out,
    })
}
