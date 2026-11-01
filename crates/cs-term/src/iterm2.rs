//! iTerm2 inline image protocol encoder (also understood by WezTerm,
//! mintty, Konsole, VS Code and others).
//!
//! `ESC ] 1337 ; File=inline=1;size=N;width=W;height=H;... : <base64> BEL`
//! where the payload is an ordinary image file — we send PNG produced by
//! our own encoder. `width`/`height` without a unit are in character
//! cells, which makes placement independent of the terminal's pixel
//! density (Retina scaling, fractional cell sizes).

use cs_api::{Frame, Rect};
use cs_codec::png::{encode_rgba, EncodeOptions, FilterStrategy};

pub struct Iterm2Encoder {
    /// DEFLATE level for the PNG payload (1 = fastest).
    pub level: u8,
    /// Wrap the sequence for tmux passthrough (`allow-passthrough on`).
    pub tmux: bool,
}

impl Default for Iterm2Encoder {
    fn default() -> Self {
        Iterm2Encoder { level: 1, tmux: false }
    }
}

impl Iterm2Encoder {
    /// Encode `rect` of `frame`, to be displayed over `cols` × `rows` cells
    /// starting at the current cursor position.
    pub fn encode(&self, frame: &Frame, rect: Rect, cols: u32, rows: u32, out: &mut Vec<u8>) {
        let rect = rect.intersect(&frame.bounds());
        if rect.is_empty() {
            return;
        }
        let tile = frame.crop(rect);
        let png = encode_rgba(
            tile.width,
            tile.height,
            &tile.pixels,
            EncodeOptions { level: self.level, filter: FilterStrategy::Fast, alpha: false },
        );
        let mut seq = Vec::with_capacity(png.len() * 4 / 3 + 128);
        seq.extend_from_slice(
            format!(
                "\x1b]1337;File=inline=1;size={};width={cols};height={rows};preserveAspectRatio=0;doNotMoveCursor=1:",
                png.len()
            )
            .as_bytes(),
        );
        cs_codec::base64::encode_into(&png, &mut seq);
        seq.push(0x07);
        if self.tmux {
            wrap_tmux(&seq, out);
        } else {
            out.extend_from_slice(&seq);
        }
    }
}

/// Wrap an escape sequence in tmux's DCS passthrough, doubling ESCs.
pub fn wrap_tmux(seq: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(b"\x1bPtmux;");
    for &b in seq {
        if b == 0x1b {
            out.push(0x1b);
        }
        out.push(b);
    }
    out.extend_from_slice(b"\x1b\\");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::decode_iterm2;

    #[test]
    fn roundtrip() {
        let mut f = Frame::new(40, 30);
        f.fill_rect(Rect::new(10, 5, 20, 10), [200, 10, 30, 255]);
        let mut out = Vec::new();
        Iterm2Encoder::default().encode(&f, Rect::new(8, 4, 24, 12), 3, 1, &mut out);
        let (params, img) = decode_iterm2(&out).unwrap();
        assert_eq!(params.get("width").map(String::as_str), Some("3"));
        assert_eq!((img.width, img.height), (24, 12));
        assert_eq!(&img.data[0..4], &[255, 255, 255, 255]);
        let i = ((1 * 24 + 2) * 4) as usize; // (2,1) in tile = (10,5) in frame
        assert_eq!(&img.data[i..i + 4], &[200, 10, 30, 255]);
    }
}
