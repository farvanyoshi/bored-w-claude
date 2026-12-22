//! WebP (RFC 9649): the RIFF container with its simple lossy (`VP8 `),
//! simple lossless (`VP8L`) and extended (`VP8X`) layouts, alpha (`ALPH`,
//! raw or VP8L-compressed, with its prediction filters) and animation
//! (`ANIM`/`ANMF`, composited onto the canvas like libwebp's animation
//! decoder).
//!
//! * [`lossy`]: the VP8 key-frame decoder;
//! * [`lossless`]: the VP8L decoder.
//!
//! Every size is checked against [`crate::MAX_PIXELS`] before anything is
//! allocated for it, and every loop is bounded by the input or the pixel
//! count, so hostile files cost bounded memory and time.

pub mod lossless;
pub mod lossy;
pub mod tables;

use crate::{CodecError, Frame, Result, RgbaImage};

/// `RIFF....WEBP`.
pub fn is_webp(data: &[u8]) -> bool {
    data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP"
}

pub(crate) fn check_size(w: u32, h: u32) -> Result<()> {
    if w == 0 || h == 0 {
        return Err(CodecError::Invalid("WebP image without pixels"));
    }
    if w as u64 * h as u64 > crate::MAX_PIXELS {
        return Err(CodecError::TooLarge);
    }
    Ok(())
}

struct Chunk<'a> {
    tag: [u8; 4],
    body: &'a [u8],
}

/// Split a sequence of chunks (each a tag, a little-endian size and a body
/// padded to an even length).
fn chunks(mut data: &[u8]) -> Result<Vec<Chunk<'_>>> {
    let mut out = Vec::new();
    while data.len() >= 8 {
        let tag = [data[0], data[1], data[2], data[3]];
        let size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
        let rest = &data[8..];
        if size > rest.len() {
            // a file cut short: its last chunk gets what is there, so a
            // partly downloaded lossy image still shows its top rows
            out.push(Chunk { tag, body: rest });
            break;
        }
        out.push(Chunk {
            tag,
            body: &rest[..size],
        });
        data = &rest[(size + (size & 1)).min(rest.len())..];
    }
    Ok(out)
}

/// The chunks inside the RIFF container.
fn top_chunks(data: &[u8]) -> Result<Vec<Chunk<'_>>> {
    if !is_webp(data) {
        return Err(CodecError::Invalid("not a WebP file"));
    }
    let riff = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    if riff < 4 {
        return Err(CodecError::Invalid("WebP RIFF size"));
    }
    let end = riff.saturating_add(8).min(data.len());
    let list = chunks(&data[12..end])?;
    if list.is_empty() {
        return Err(CodecError::Truncated);
    }
    Ok(list)
}

fn u24(b: &[u8]) -> u32 {
    b[0] as u32 | (b[1] as u32) << 8 | (b[2] as u32) << 16
}

/// The `VP8X` header: flags and canvas size.
struct Extended {
    animated: bool,
    width: u32,
    height: u32,
}

fn extended(body: &[u8]) -> Result<Extended> {
    if body.len() < 10 {
        return Err(CodecError::Truncated);
    }
    Ok(Extended {
        animated: body[0] & 0x02 != 0,
        width: u24(&body[4..7]) + 1,
        height: u24(&body[7..10]) + 1,
    })
}

/// Intrinsic size from the headers alone.
pub fn dimensions(data: &[u8]) -> Result<(u32, u32)> {
    let list = top_chunks(data)?;
    let c = &list[0];
    match &c.tag {
        b"VP8 " => lossy::dimensions(c.body),
        b"VP8L" => lossless::dimensions(c.body),
        b"VP8X" => {
            let x = extended(c.body)?;
            Ok((x.width, x.height))
        }
        _ => Err(CodecError::Invalid("WebP without image chunk")),
    }
}

/// Decode the image (the first frame of an animation).
pub fn decode(data: &[u8]) -> Result<RgbaImage> {
    let list = top_chunks(data)?;
    if &list[0].tag == b"VP8X" {
        let x = extended(list[0].body)?;
        check_size(x.width, x.height)?;
        if x.animated {
            return decode_frames(data, 1)?
                .into_iter()
                .next()
                .map(|f| f.image)
                .ok_or(CodecError::Invalid("WebP animation without frames"));
        }
        let img = decode_image_chunks(&list[1..])?;
        if (img.width, img.height) != (x.width, x.height) {
            return Err(CodecError::Invalid("WebP image and canvas sizes differ"));
        }
        return Ok(img);
    }
    decode_image_chunks(&list[..1])
}

/// Decode one image from its chunks: an optional `ALPH` followed by `VP8 `,
/// or `VP8L`. Unknown chunks (ICCP, EXIF, XMP, …) are skipped.
fn decode_image_chunks(list: &[Chunk]) -> Result<RgbaImage> {
    let mut alpha = None;
    for c in list {
        match &c.tag {
            b"ALPH" => alpha = alpha.or(Some(c.body)),
            b"VP8 " => {
                let yuv = lossy::decode(c.body)?;
                let (w, h) = (yuv.width, yuv.height);
                let mut data = yuv.to_rgba();
                if let Some(a) = alpha {
                    let plane = decode_alpha(a, w, h)?;
                    for (px, a) in data.chunks_exact_mut(4).zip(plane) {
                        px[3] = a;
                    }
                }
                return Ok(RgbaImage {
                    width: w,
                    height: h,
                    data,
                });
            }
            b"VP8L" => {
                let (w, h, px) = lossless::decode_argb(c.body)?;
                let mut data = Vec::with_capacity(px.len() * 4);
                for p in px {
                    data.extend_from_slice(&[
                        (p >> 16) as u8,
                        (p >> 8) as u8,
                        p as u8,
                        (p >> 24) as u8,
                    ]);
                }
                return Ok(RgbaImage {
                    width: w,
                    height: h,
                    data,
                });
            }
            _ => {}
        }
    }
    Err(CodecError::Invalid("WebP without image chunk"))
}

/// Decode an `ALPH` chunk to one alpha byte per pixel.
fn decode_alpha(body: &[u8], w: u32, h: u32) -> Result<Vec<u8>> {
    let (&head, rest) = body.split_first().ok_or(CodecError::Truncated)?;
    let method = head & 3;
    let filter = (head >> 2) & 3;
    let preprocessing = (head >> 4) & 3;
    if method > 1 || preprocessing > 1 || head >> 6 != 0 {
        return Err(CodecError::Invalid("WebP alpha header"));
    }
    let n = w as usize * h as usize;
    let mut a = if method == 0 {
        rest.get(..n).ok_or(CodecError::Truncated)?.to_vec()
    } else {
        lossless::decode_alpha(rest, w, h)?
    };
    unfilter_alpha(&mut a, w as usize, h as usize, filter);
    Ok(a)
}

/// Undo the alpha prediction filter (none, horizontal, vertical, gradient).
fn unfilter_alpha(a: &mut [u8], w: usize, h: usize, filter: u8) {
    if filter == 0 {
        return;
    }
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let i = row + x;
            let pred = if y == 0 {
                if x == 0 {
                    0
                } else {
                    a[i - 1]
                }
            } else if x == 0 {
                a[i - w]
            } else {
                match filter {
                    1 => a[i - 1],
                    2 => a[i - w],
                    _ => (a[i - 1] as i32 + a[i - w] as i32 - a[i - w - 1] as i32).clamp(0, 255)
                        as u8,
                }
            };
            a[i] = a[i].wrapping_add(pred);
        }
    }
}

/// Decode up to `max_frames` frames of an animation, each composited onto
/// the canvas. A still image gives one frame. Frames stop early once
/// their total size would pass [`crate::MAX_PIXELS`].
pub fn decode_frames(data: &[u8], max_frames: usize) -> Result<Vec<Frame>> {
    let list = top_chunks(data)?;
    let animated = &list[0].tag == b"VP8X" && extended(list[0].body)?.animated;
    if !animated {
        if max_frames == 0 {
            return Ok(Vec::new());
        }
        return Ok(vec![Frame {
            image: decode(data)?,
            delay_ms: 0,
        }]);
    }
    let x = extended(list[0].body)?;
    check_size(x.width, x.height)?;
    let (cw, ch) = (x.width as usize, x.height as usize);
    let mut canvas = vec![0u8; cw * ch * 4];
    let mut frames = Vec::new();
    let mut dispose: Option<(usize, usize, usize, usize)> = None;
    let mut total = 0u64;
    for c in list.iter().filter(|c| &c.tag == b"ANMF") {
        if frames.len() >= max_frames {
            break;
        }
        total += (cw * ch) as u64;
        if !frames.is_empty() && total > crate::MAX_PIXELS {
            break;
        }
        let b = c.body;
        if b.len() < 16 {
            return Err(CodecError::Truncated);
        }
        let fx = 2 * u24(&b[0..3]) as usize;
        let fy = 2 * u24(&b[3..6]) as usize;
        let fw = u24(&b[6..9]) as usize + 1;
        let fh = u24(&b[9..12]) as usize + 1;
        let delay_ms = u24(&b[12..15]);
        let flags = b[15];
        if fx + fw > cw || fy + fh > ch {
            return Err(CodecError::Invalid("WebP frame outside the canvas"));
        }
        let img = decode_image_chunks(&chunks(&b[16..])?)?;
        if (img.width as usize, img.height as usize) != (fw, fh) {
            return Err(CodecError::Invalid("WebP frame size"));
        }
        // the previous frame's disposal happens before this one is drawn
        if let Some((dx, dy, dw, dh)) = dispose.take() {
            for row in dy..dy + dh {
                canvas[(row * cw + dx) * 4..(row * cw + dx + dw) * 4].fill(0);
            }
        }
        let blend = flags & 0x02 == 0;
        for row in 0..fh {
            for col in 0..fw {
                let s = &img.data[(row * fw + col) * 4..][..4];
                let di = ((fy + row) * cw + fx + col) * 4;
                let d = &mut canvas[di..di + 4];
                if blend {
                    blend_pixel(s, d);
                } else {
                    d.copy_from_slice(s);
                }
            }
        }
        if flags & 0x01 != 0 {
            dispose = Some((fx, fy, fw, fh));
        }
        frames.push(Frame {
            image: RgbaImage {
                width: cw as u32,
                height: ch as u32,
                data: canvas.clone(),
            },
            delay_ms,
        });
    }
    Ok(frames)
}

/// Non-premultiplied "source over", as libwebp's animation decoder does it.
fn blend_pixel(src: &[u8], dst: &mut [u8]) {
    let sa = src[3] as u32;
    if sa == 0 {
        return;
    }
    if sa == 255 {
        dst.copy_from_slice(src);
        return;
    }
    let da = dst[3] as u32;
    let dfa = (da * (256 - sa)) >> 8;
    let ba = sa + dfa;
    let scale = (1u32 << 24) / ba;
    for k in 0..3 {
        let v = src[k] as u32 * sa + dst[k] as u32 * dfa;
        dst[k] = ((v * scale) >> 24) as u8;
    }
    dst[3] = ba as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alpha_filters_invert() {
        // 3×2 plane, gradient filter: residuals chosen by hand
        let mut a = vec![10, 5, 5, 20, 1, 2];
        unfilter_alpha(&mut a, 3, 2, 3);
        // row 0: 10, 15, 20; row 1: x0 = 10+20 = 30, then clip(30+15-10)+1 = 36,
        // clip(36+20-15)+2 = 43
        assert_eq!(a, vec![10, 15, 20, 30, 36, 43]);
        let mut a = vec![1, 1, 1, 1, 1, 1];
        unfilter_alpha(&mut a, 3, 2, 2);
        assert_eq!(a, vec![1, 2, 3, 2, 3, 4]);
    }

    #[test]
    fn truncated_files() {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/codec");
        let lossy = std::fs::read(dir.join("webp_lossy.webp")).unwrap();
        let full = decode(&lossy).unwrap();
        // most of the token data: the top rows are already right
        let part = decode(&lossy[..lossy.len() * 3 / 4]).unwrap();
        assert_eq!((part.width, part.height), (full.width, full.height));
        assert_eq!(part.data[..61 * 4 * 4], full.data[..61 * 4 * 4]);
        assert_eq!(dimensions(&lossy[..40]).unwrap(), (61, 37));
        // lossless data cut short is an error
        let ll = std::fs::read(dir.join("webp_ll.webp")).unwrap();
        assert!(decode(&ll[..ll.len() / 2]).is_err());
    }

    #[test]
    fn container_errors_never_panic() {
        assert!(decode(b"RIFF\x04\0\0\0WEBP").is_err());
        assert!(decode(b"RIFF\xff\xff\xff\xffWEBPVP8L\x05\0\0\0\x2f").is_err());
        assert!(dimensions(b"RIFF\x0c\0\0\0WEBPVP8X").is_err());
    }
}
