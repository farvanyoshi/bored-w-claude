//! GIF decoder (87a/89a): LZW, global/local palettes, transparency,
//! interlacing, and all animation frames with their delays and disposal.

use crate::{CodecError, Result, RgbaImage};

pub struct Frame {
    pub image: RgbaImage,
    /// Delay before the next frame, in milliseconds.
    pub delay_ms: u32,
}

pub fn is_gif(data: &[u8]) -> bool {
    data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")
}

pub fn dimensions(data: &[u8]) -> Result<(u32, u32)> {
    if !is_gif(data) || data.len() < 10 {
        return Err(CodecError::Invalid("not a GIF"));
    }
    Ok((
        u16::from_le_bytes([data[6], data[7]]) as u32,
        u16::from_le_bytes([data[8], data[9]]) as u32,
    ))
}

/// Decode the first frame.
pub fn decode(data: &[u8]) -> Result<RgbaImage> {
    decode_frames(data, 1)?
        .into_iter()
        .next()
        .map(|f| f.image)
        .ok_or(CodecError::Invalid("GIF without frames"))
}

fn emit(
    c: u32,
    prefix: &[u16],
    suffix: &[u8],
    len: &[u16],
    stack: &mut Vec<u8>,
    out: &mut Vec<u8>,
) {
    let mut c = c as usize;
    stack.clear();
    loop {
        stack.push(suffix[c]);
        if len[c] <= 1 {
            break;
        }
        c = prefix[c] as usize;
    }
    out.extend(stack.iter().rev());
}

fn lzw_decode(data: &[u8], min_size: u8, npixels: usize) -> Vec<u8> {
    let min_size = min_size.clamp(2, 11) as u32;
    let clear = 1u32 << min_size;
    let eoi = clear + 1;
    let mut prefix = vec![0u16; 4096];
    let mut suffix = vec![0u8; 4096];
    let mut first = vec![0u8; 4096];
    let mut len = vec![0u16; 4096];
    for i in 0..clear as usize {
        suffix[i] = i as u8;
        first[i] = i as u8;
        len[i] = 1;
    }
    // grown as data arrives: the size comes from the file
    let mut out = Vec::with_capacity(npixels.min(1 << 20));
    let mut code_size = min_size + 1;
    let mut next = eoi + 1;
    let mut prev: Option<u32> = None;
    let (mut acc, mut nbits, mut pos) = (0u32, 0u32, 0usize);
    let mut stack = Vec::with_capacity(4096);
    loop {
        while nbits < code_size {
            if pos >= data.len() {
                return out;
            }
            acc |= (data[pos] as u32) << nbits;
            pos += 1;
            nbits += 8;
        }
        let code = acc & ((1 << code_size) - 1);
        acc >>= code_size;
        nbits -= code_size;
        if code == clear {
            code_size = min_size + 1;
            next = eoi + 1;
            prev = None;
            continue;
        }
        if code == eoi {
            break;
        }
        match prev {
            None => {
                if code >= next {
                    break;
                }
                emit(code, &prefix, &suffix, &len, &mut stack, &mut out);
            }
            Some(p) => {
                let new_first = if code < next {
                    first[code as usize]
                } else {
                    first[p as usize]
                };
                if next < 4096 {
                    prefix[next as usize] = p as u16;
                    suffix[next as usize] = new_first;
                    first[next as usize] = first[p as usize];
                    len[next as usize] = len[p as usize] + 1;
                    next += 1;
                    if next == (1 << code_size) && code_size < 12 {
                        code_size += 1;
                    }
                }
                if code >= next {
                    break; // invalid code
                }
                emit(code, &prefix, &suffix, &len, &mut stack, &mut out);
            }
        }
        prev = Some(code);
        if out.len() >= npixels {
            break;
        }
    }
    out
}

/// Decode up to `max_frames` frames, composited onto the logical screen.
pub fn decode_frames(data: &[u8], max_frames: usize) -> Result<Vec<Frame>> {
    let (sw, sh) = dimensions(data)?;
    if sw == 0 || sh == 0 || sw as u64 * sh as u64 > crate::MAX_PIXELS {
        return Err(CodecError::TooLarge);
    }
    let flags = *data.get(10).ok_or(CodecError::Truncated)?;
    let mut pos = 13;
    let read_table = |pos: &mut usize, n: usize| -> Result<Vec<[u8; 3]>> {
        let bytes = data.get(*pos..*pos + 3 * n).ok_or(CodecError::Truncated)?;
        *pos += 3 * n;
        Ok(bytes.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect())
    };
    let global = if flags & 0x80 != 0 {
        Some(read_table(&mut pos, 2 << (flags & 7))?)
    } else {
        None
    };
    let mut canvas = vec![0u8; (sw * sh * 4) as usize];
    let mut frames = Vec::new();
    let (mut transparent, mut delay, mut disposal): (Option<u8>, u32, u8) = (None, 100, 0);
    while pos < data.len() && frames.len() < max_frames {
        match data[pos] {
            0x3B => break,
            0x21 => {
                let label = *data.get(pos + 1).ok_or(CodecError::Truncated)?;
                pos += 2;
                if label == 0xF9 {
                    let b = data.get(pos..pos + 6).ok_or(CodecError::Truncated)?;
                    // b[0] = block size (4)
                    disposal = (b[1] >> 2) & 7;
                    transparent = if b[1] & 1 != 0 { Some(b[4]) } else { None };
                    let d = u16::from_le_bytes([b[2], b[3]]) as u32 * 10;
                    delay = if d < 20 { 100 } else { d };
                }
                // skip sub-blocks
                while pos < data.len() {
                    let n = data[pos] as usize;
                    pos += 1 + n;
                    if n == 0 {
                        break;
                    }
                }
            }
            0x2C => {
                let d = data.get(pos + 1..pos + 10).ok_or(CodecError::Truncated)?;
                let fx = u16::from_le_bytes([d[0], d[1]]) as u32;
                let fy = u16::from_le_bytes([d[2], d[3]]) as u32;
                let fw = u16::from_le_bytes([d[4], d[5]]) as u32;
                let fh = u16::from_le_bytes([d[6], d[7]]) as u32;
                let fflags = d[8];
                pos += 10;
                // a frame may be larger than the screen (it is clipped), but
                // its size is still what the decompressor allocates for
                if fw as u64 * fh as u64 > crate::MAX_PIXELS {
                    return Err(CodecError::TooLarge);
                }
                let local = if fflags & 0x80 != 0 {
                    Some(read_table(&mut pos, 2 << (fflags & 7))?)
                } else {
                    None
                };
                let palette = local
                    .as_ref()
                    .or(global.as_ref())
                    .ok_or(CodecError::Invalid("GIF without palette"))?;
                let min_size = *data.get(pos).ok_or(CodecError::Truncated)?;
                pos += 1;
                let mut lzw = Vec::new();
                while pos < data.len() {
                    let n = data[pos] as usize;
                    pos += 1;
                    if n == 0 {
                        break;
                    }
                    lzw.extend_from_slice(
                        data.get(pos..pos + n)
                            .unwrap_or(&data[pos.min(data.len())..]),
                    );
                    pos += n;
                }
                let npx = (fw * fh) as usize;
                let indices = lzw_decode(&lzw, min_size, npx);
                let before = if disposal == 3 {
                    Some(canvas.clone())
                } else {
                    None
                };
                // row order for interlaced images
                let rows: Vec<u32> = if fflags & 0x40 != 0 {
                    let mut r = Vec::with_capacity(fh as usize);
                    for (start, step) in [(0, 8), (4, 8), (2, 4), (1, 2)] {
                        let mut y = start;
                        while y < fh {
                            r.push(y);
                            y += step;
                        }
                    }
                    r
                } else {
                    (0..fh).collect()
                };
                for (i, &ry) in rows.iter().enumerate() {
                    for x in 0..fw {
                        let Some(&idx) = indices.get(i * fw as usize + x as usize) else {
                            break;
                        };
                        if Some(idx) == transparent {
                            continue;
                        }
                        let (cx, cy) = (fx + x, fy + ry);
                        if cx >= sw || cy >= sh {
                            continue;
                        }
                        let c = palette.get(idx as usize).copied().unwrap_or([0, 0, 0]);
                        let o = ((cy * sw + cx) * 4) as usize;
                        canvas[o..o + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
                    }
                }
                frames.push(Frame {
                    image: RgbaImage {
                        width: sw,
                        height: sh,
                        data: canvas.clone(),
                    },
                    delay_ms: delay,
                });
                match disposal {
                    2 => {
                        for y in fy..(fy + fh).min(sh) {
                            for x in fx..(fx + fw).min(sw) {
                                let o = ((y * sw + x) * 4) as usize;
                                canvas[o..o + 4].fill(0);
                            }
                        }
                    }
                    3 => {
                        if let Some(b) = before {
                            canvas = b;
                        }
                    }
                    _ => {}
                }
                transparent = None;
                delay = 100;
                disposal = 0;
            }
            _ => break,
        }
    }
    if frames.is_empty() {
        return Err(CodecError::Invalid("GIF without frames"));
    }
    Ok(frames)
}
