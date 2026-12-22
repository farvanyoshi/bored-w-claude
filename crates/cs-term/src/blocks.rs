//! Unicode half-block fallback: every terminal cell shows two vertically
//! stacked "pixels" using `▀` (U+2580) — the foreground color paints the
//! top half and the background color the bottom half. Works in any
//! terminal with 24-bit color, with no image protocol at all.

use cs_api::{Frame, Rect};

/// Average color of a pixel rectangle (clipped to the frame).
pub(crate) fn average(frame: &Frame, r: Rect) -> [u8; 3] {
    let r = r.intersect(&frame.bounds());
    if r.is_empty() {
        return [0, 0, 0];
    }
    let mut acc = [0u64; 3];
    let stride = frame.width as usize * 4;
    for y in r.y..r.bottom() {
        let row = &frame.pixels[y as usize * stride..];
        for x in r.x..r.right() {
            let p = &row[x as usize * 4..];
            acc[0] += p[0] as u64;
            acc[1] += p[1] as u64;
            acc[2] += p[2] as u64;
        }
    }
    let n = (r.w * r.h) as u64;
    [(acc[0] / n) as u8, (acc[1] / n) as u8, (acc[2] / n) as u8]
}

/// Encode the cells `cols` × `rows` whose pixel area in `frame` is `rect`.
/// The caller positions the cursor at the first cell; each subsequent row
/// is reached with an absolute `CUP` to (`row0` + i, `col0`) (1-based).
pub fn encode(
    frame: &Frame,
    rect: Rect,
    cols: u32,
    rows: u32,
    row0: u32,
    col0: u32,
    out: &mut Vec<u8>,
) {
    if cols == 0 || rows == 0 {
        return;
    }
    let cw = rect.w as f32 / cols as f32;
    let ch = rect.h as f32 / rows as f32;
    let mut last: Option<([u8; 3], [u8; 3])> = None;
    for r in 0..rows {
        out.extend_from_slice(format!("\x1b[{};{}H", row0 + r, col0).as_bytes());
        for c in 0..cols {
            let x0 = rect.x + (c as f32 * cw) as i32;
            let x1 = rect.x + ((c + 1) as f32 * cw) as i32;
            let y0 = rect.y + (r as f32 * ch) as i32;
            let ym = rect.y + ((r as f32 + 0.5) * ch) as i32;
            let y1 = rect.y + ((r + 1) as f32 * ch) as i32;
            let top = average(frame, Rect::new(x0, y0, (x1 - x0).max(1), (ym - y0).max(1)));
            let bot = average(frame, Rect::new(x0, ym, (x1 - x0).max(1), (y1 - ym).max(1)));
            match last {
                Some((t, b)) if t == top && b == bot => {}
                Some((t, _)) if t == top => out.extend_from_slice(
                    format!("\x1b[48;2;{};{};{}m", bot[0], bot[1], bot[2]).as_bytes(),
                ),
                Some((_, b)) if b == bot => out.extend_from_slice(
                    format!("\x1b[38;2;{};{};{}m", top[0], top[1], top[2]).as_bytes(),
                ),
                _ => out.extend_from_slice(
                    format!(
                        "\x1b[38;2;{};{};{};48;2;{};{};{}m",
                        top[0], top[1], top[2], bot[0], bot[1], bot[2]
                    )
                    .as_bytes(),
                ),
            }
            last = Some((top, bot));
            out.extend_from_slice("▀".as_bytes());
        }
    }
    out.extend_from_slice(b"\x1b[0m");
}
