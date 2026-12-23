//! Kitty terminal graphics protocol encoder (kitty, Ghostty, WezTerm,
//! Konsole, …).
//!
//! Each tile is sent as raw 24-bit RGB, zlib-compressed (`o=z`) and base64
//! encoded, in `ESC _ G <keys> ; <data> ESC \` escapes of at most 4096
//! payload bytes. The terminal keeps the image under the tile's id, so a
//! tile is re-sent only when its pixels change.
//!
//! **Direct mode** places the image at the cursor (`a=T`) scaled to the
//! tile's cells (`c`, `r`), without moving the cursor (`C=1`), at a
//! z-index below INT32_MIN/2: such images are drawn *under cells that have a
//! non-default background*, so cellsurf's text overlays (menus, dialogs,
//! hints — all with explicit backgrounds) cover the page just as they do
//! with Sixel, while cells with the default background show the image.
//!
//! **Placeholder mode** (used inside tmux) creates a *virtual* placement
//! (`U=1`) and then draws the tile as text: every cell is U+10EEEE, the
//! foreground color is the image id's low byte (`38;5;N`), and combining
//! diacritics give the row, column and the id's high byte. tmux treats it
//! as ordinary text, keeps it in place and redraws it; the outer terminal
//! turns those cells into the image. The escapes themselves travel through
//! tmux's DCS passthrough.

use std::sync::OnceLock;

use cs_api::{Frame, Rect};

/// Below INT32_MIN/2: drawn under cells with non-default background colors.
pub const Z_UNDER_TEXT_BG: i32 = -1_073_741_825;

/// The Unicode placeholder character.
pub const PLACEHOLDER: char = '\u{10EEEE}';

/// Maximum base64 payload bytes per escape (a multiple of 4).
const CHUNK: usize = 4096;

/// Combining diacritics encoding the numbers 0..256 in placeholder cells:
/// the first 256 entries of kitty's `gen/rowcolumn-diacritics.txt`.
pub const DIACRITICS: [u32; 256] = [
    0x0305, 0x030D, 0x030E, 0x0310, 0x0312, 0x033D, 0x033E, 0x033F, 0x0346, 0x034A, 0x034B, 0x034C,
    0x0350, 0x0351, 0x0352, 0x0357, 0x035B, 0x0363, 0x0364, 0x0365, 0x0366, 0x0367, 0x0368, 0x0369,
    0x036A, 0x036B, 0x036C, 0x036D, 0x036E, 0x036F, 0x0483, 0x0484, 0x0485, 0x0486, 0x0487, 0x0592,
    0x0593, 0x0594, 0x0595, 0x0597, 0x0598, 0x0599, 0x059C, 0x059D, 0x059E, 0x059F, 0x05A0, 0x05A1,
    0x05A8, 0x05A9, 0x05AB, 0x05AC, 0x05AF, 0x05C4, 0x0610, 0x0611, 0x0612, 0x0613, 0x0614, 0x0615,
    0x0616, 0x0617, 0x0657, 0x0658, 0x0659, 0x065A, 0x065B, 0x065D, 0x065E, 0x06D6, 0x06D7, 0x06D8,
    0x06D9, 0x06DA, 0x06DB, 0x06DC, 0x06DF, 0x06E0, 0x06E1, 0x06E2, 0x06E4, 0x06E7, 0x06E8, 0x06EB,
    0x06EC, 0x0730, 0x0732, 0x0733, 0x0735, 0x0736, 0x073A, 0x073D, 0x073F, 0x0740, 0x0741, 0x0743,
    0x0745, 0x0747, 0x0749, 0x074A, 0x07EB, 0x07EC, 0x07ED, 0x07EE, 0x07EF, 0x07F0, 0x07F1, 0x07F3,
    0x0816, 0x0817, 0x0818, 0x0819, 0x081B, 0x081C, 0x081D, 0x081E, 0x081F, 0x0820, 0x0821, 0x0822,
    0x0823, 0x0825, 0x0826, 0x0827, 0x0829, 0x082A, 0x082B, 0x082C, 0x082D, 0x0951, 0x0953, 0x0954,
    0x0F82, 0x0F83, 0x0F86, 0x0F87, 0x135D, 0x135E, 0x135F, 0x17DD, 0x193A, 0x1A17, 0x1A75, 0x1A76,
    0x1A77, 0x1A78, 0x1A79, 0x1A7A, 0x1A7B, 0x1A7C, 0x1B6B, 0x1B6D, 0x1B6E, 0x1B6F, 0x1B70, 0x1B71,
    0x1B72, 0x1B73, 0x1CD0, 0x1CD1, 0x1CD2, 0x1CDA, 0x1CDB, 0x1CE0, 0x1DC0, 0x1DC1, 0x1DC3, 0x1DC4,
    0x1DC5, 0x1DC6, 0x1DC7, 0x1DC8, 0x1DC9, 0x1DCB, 0x1DCC, 0x1DD1, 0x1DD2, 0x1DD3, 0x1DD4, 0x1DD5,
    0x1DD6, 0x1DD7, 0x1DD8, 0x1DD9, 0x1DDA, 0x1DDB, 0x1DDC, 0x1DDD, 0x1DDE, 0x1DDF, 0x1DE0, 0x1DE1,
    0x1DE2, 0x1DE3, 0x1DE4, 0x1DE5, 0x1DE6, 0x1DFE, 0x20D0, 0x20D1, 0x20D4, 0x20D5, 0x20D6, 0x20D7,
    0x20DB, 0x20DC, 0x20E1, 0x20E7, 0x20E9, 0x20F0, 0x2CEF, 0x2CF0, 0x2CF1, 0x2DE0, 0x2DE1, 0x2DE2,
    0x2DE3, 0x2DE4, 0x2DE5, 0x2DE6, 0x2DE7, 0x2DE8, 0x2DE9, 0x2DEA, 0x2DEB, 0x2DEC, 0x2DED, 0x2DEE,
    0x2DEF, 0x2DF0, 0x2DF1, 0x2DF2, 0x2DF3, 0x2DF4, 0x2DF5, 0x2DF6, 0x2DF7, 0x2DF8, 0x2DF9, 0x2DFA,
    0x2DFB, 0x2DFC, 0x2DFD, 0x2DFE, 0x2DFF, 0xA66F, 0xA67C, 0xA67D, 0xA6F0, 0xA6F1, 0xA8E0, 0xA8E1,
    0xA8E2, 0xA8E3, 0xA8E4, 0xA8E5,
];

/// The diacritic for `n` (0..256).
pub fn diacritic(n: u32) -> char {
    char::from_u32(DIACRITICS[n.min(255) as usize]).unwrap_or('\u{305}')
}

/// The number a diacritic stands for.
pub fn diacritic_value(c: char) -> Option<u32> {
    DIACRITICS
        .iter()
        .position(|&d| d == c as u32)
        .map(|i| i as u32)
}

/// High byte shared by this process's image ids. Kitty ids live in one
/// namespace per window (shared by every tmux pane), so a per-run random
/// high byte keeps us clear of other programs' images.
fn id_high_byte() -> u32 {
    static HI: OnceLock<u32> = OnceLock::new();
    *HI.get_or_init(|| {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let x = (std::process::id() ^ t.rotate_left(7)).wrapping_mul(0x9E37_79B1);
        16 + (x >> 8) % 96
    })
}

/// Image id of tile number `k`: `high << 24 | low` with `low` in 1..=255
/// (the placeholder foreground color) and `high` from the per-run base.
/// Ids stay below 2^31: Konsole reads larger ones as 0, all the same image.
pub fn tile_id(k: usize) -> u32 {
    let high = (id_high_byte() + (k / 255) as u32).min(127);
    let low = 1 + (k % 255) as u32;
    (high << 24) | low
}

#[derive(Clone, Debug, Default)]
pub struct KittyEncoder {
    /// DEFLATE level for the zlib payload (1 = fastest).
    pub level: u8,
    /// Wrap every escape in tmux passthrough.
    pub tmux: bool,
    /// Virtual placements + Unicode placeholder text instead of placing
    /// the image at the cursor.
    pub placeholders: bool,
}

impl KittyEncoder {
    fn emit(&self, seq: &[u8], out: &mut Vec<u8>) {
        if self.tmux {
            crate::tmux::wrap(seq, out);
        } else {
            out.extend_from_slice(seq);
        }
    }

    /// Transmit `rect` of `frame` as image `id`, shown over `cols` × `rows`
    /// cells: placed at the cursor (direct mode) or as a virtual placement
    /// for [`KittyEncoder::placeholder_cells`].
    pub fn encode(
        &self,
        frame: &Frame,
        rect: Rect,
        cols: u32,
        rows: u32,
        id: u32,
        out: &mut Vec<u8>,
    ) {
        let rect = rect.intersect(&frame.bounds());
        if rect.is_empty() || cols == 0 || rows == 0 {
            return;
        }
        let (w, h) = (rect.w as usize, rect.h as usize);
        let stride = frame.width as usize * 4;
        let mut rgb = Vec::with_capacity(w * h * 3);
        for y in rect.y as usize..rect.y as usize + h {
            let row = &frame.pixels[y * stride + rect.x as usize * 4..][..w * 4];
            for p in row.chunks_exact(4) {
                rgb.extend_from_slice(&p[..3]);
            }
        }
        let z = cs_codec::zlib::compress(&rgb, self.level);
        let mut b64 = Vec::with_capacity(cs_codec::base64::encoded_len(z.len()));
        cs_codec::base64::encode_into(&z, &mut b64);
        let keys = if self.placeholders {
            format!("a=T,U=1,f=24,o=z,s={w},v={h},c={cols},r={rows},i={id},q=2")
        } else {
            format!(
                "a=T,f=24,o=z,s={w},v={h},c={cols},r={rows},i={id},p=1,C=1,z={Z_UNDER_TEXT_BG},q=2"
            )
        };
        let n = b64.len().div_ceil(CHUNK).max(1);
        let mut seq = Vec::with_capacity(CHUNK + 128);
        for (i, chunk) in b64.chunks(CHUNK).enumerate() {
            seq.clear();
            seq.extend_from_slice(b"\x1b_G");
            if i == 0 {
                seq.extend_from_slice(keys.as_bytes());
                seq.push(b',');
            } else {
                seq.extend_from_slice(b"q=2,");
            }
            seq.extend_from_slice(if i + 1 < n { b"m=1;" } else { b"m=0;" });
            seq.extend_from_slice(chunk);
            seq.extend_from_slice(b"\x1b\\");
            self.emit(&seq, out);
        }
    }

    /// Show the part `source` (in pixels) of image `id` at the cursor over
    /// `cells` (columns, rows), as its placement number `p`, wherever that
    /// was before.
    pub fn place(&self, id: u32, p: u32, source: Rect, cells: (u32, u32), out: &mut Vec<u8>) {
        let Rect { x, y, w, h } = source;
        let (c, r) = cells;
        self.emit(
            format!(
                "\x1b_Ga=p,i={id},p={p},x={x},y={y},w={w},h={h},c={c},r={r},C=1,z={Z_UNDER_TEXT_BG},q=2\x1b\\"
            )
            .as_bytes(),
            out,
        );
    }

    /// Take placement `p` of image `id` off the screen.
    pub fn unplace(&self, id: u32, p: u32, out: &mut Vec<u8>) {
        self.emit(
            format!("\x1b_Ga=d,d=i,i={id},p={p},q=2\x1b\\").as_bytes(),
            out,
        );
    }

    /// Delete image `id` and all its placements.
    pub fn delete(&self, id: u32, out: &mut Vec<u8>) {
        self.emit(format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\").as_bytes(), out);
    }

    /// Placeholder text for `rows` rows of image `id`, from row `at` on, over
    /// `cols` cells each, the first at (`row`, `col`) (1-based). Every cell carries
    /// its row, column and id-high-byte diacritics: a bare placeholder
    /// inherits them from its left neighbour, and would lose them when a
    /// menu covers that one.
    #[allow(clippy::too_many_arguments)]
    pub fn placeholder_cells(
        &self,
        id: u32,
        at: u32,
        row: u32,
        col: u32,
        cols: u32,
        rows: u32,
        out: &mut Vec<u8>,
    ) {
        let low = id & 0xff;
        let high = id >> 24;
        out.extend_from_slice(format!("\x1b[0;38;5;{low}m").as_bytes());
        let mut buf = [0u8; 4];
        for r in 0..rows {
            out.extend_from_slice(format!("\x1b[{};{}H", row + r, col).as_bytes());
            for c in 0..cols {
                out.extend_from_slice(PLACEHOLDER.encode_utf8(&mut buf).as_bytes());
                for d in [diacritic(at + r), diacritic(c), diacritic(high)] {
                    out.extend_from_slice(d.encode_utf8(&mut buf).as_bytes());
                }
            }
        }
        out.extend_from_slice(b"\x1b[0m");
    }

    /// Delete our images: in direct mode every placement at our z-index
    /// (one escape); in placeholder mode each id (virtual placements are
    /// only reached by id-based deletes). Uppercase forms free the data.
    pub fn teardown(&self, ids: impl IntoIterator<Item = u32>, out: &mut Vec<u8>) {
        if self.placeholders {
            for id in ids {
                self.delete(id, out);
            }
        } else {
            self.emit(
                format!("\x1b_Ga=d,d=Z,z={Z_UNDER_TEXT_BG},q=2\x1b\\").as_bytes(),
                out,
            );
        }
    }
}

/// The graphics query sent while probing (answered with `ESC _ G i=31;OK`).
pub const QUERY: &[u8] = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{decode_kitty, KittyCommand};

    #[test]
    fn diacritic_table_matches_kitty() {
        assert_eq!(
            &DIACRITICS[..6],
            &[0x0305, 0x030D, 0x030E, 0x0310, 0x0312, 0x033D]
        );
        assert_eq!(DIACRITICS[255], 0xA8E5);
        for (i, &d) in DIACRITICS.iter().enumerate() {
            let c = char::from_u32(d).unwrap();
            assert_eq!(
                crate::width::char_width(c),
                0,
                "U+{d:04X} must be zero-width"
            );
            assert_eq!(diacritic_value(c), Some(i as u32));
        }
    }

    #[test]
    fn ids() {
        let a = tile_id(0);
        assert_eq!(a & 0xff, 1);
        assert_eq!(tile_id(254) & 0xff, 255);
        assert_eq!(tile_id(255) & 0xff, 1);
        assert_eq!(tile_id(255) >> 24, (a >> 24) + 1);
        assert!((16..=111).contains(&(a >> 24)));
        assert!(tile_id(100_000) <= i32::MAX as u32, "Konsole's limit");
        assert_eq!(tile_id(3) & 0x00ff_ff00, 0, "middle bytes stay zero");
    }

    fn noisy_frame(w: u32, h: u32) -> Frame {
        let mut f = Frame::new(w, h);
        let mut x: u32 = 12345;
        for p in f.pixels.chunks_exact_mut(4) {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            p.copy_from_slice(&[(x >> 16) as u8, (x >> 8) as u8, (x >> 24) as u8, 255]);
        }
        f
    }

    #[test]
    fn direct_round_trip_with_chunks() {
        let f = noisy_frame(120, 90);
        let mut out = Vec::new();
        let enc = KittyEncoder {
            level: 1,
            tmux: false,
            placeholders: false,
        };
        enc.encode(&f, Rect::new(10, 5, 100, 80), 10, 4, tile_id(7), &mut out);
        // several escapes: all but the last carry m=1 and a multiple-of-4 payload
        let escapes: Vec<&[u8]> = out
            .split(|&b| b == 0x1b)
            .filter(|s| s.first() == Some(&b'_'))
            .collect();
        assert!(escapes.len() > 2, "noise should need several chunks");
        for (i, e) in escapes.iter().enumerate() {
            let body = &e[2..];
            let semi = body.iter().position(|&b| b == b';').unwrap();
            let payload = &body[semi + 1..];
            assert!(payload.len() <= 4096);
            let last = i + 1 == escapes.len();
            assert_eq!(
                std::str::from_utf8(&body[..semi]).unwrap().contains("m=1"),
                !last
            );
            if !last {
                assert_eq!(payload.len() % 4, 0);
            }
        }
        let cmds = decode_kitty(&out);
        assert_eq!(cmds.len(), 1);
        let KittyCommand { keys, image } = &cmds[0];
        let get = |k: &str| keys.get(k).map(String::as_str);
        assert_eq!(
            (get("a"), get("c"), get("r"), get("C"), get("q"), get("p")),
            (
                Some("T"),
                Some("10"),
                Some("4"),
                Some("1"),
                Some("2"),
                Some("1")
            )
        );
        assert_eq!(get("z"), Some("-1073741825"));
        assert_eq!(
            get("i").and_then(|v| v.parse::<u32>().ok()),
            Some(tile_id(7))
        );
        let img = image.as_ref().unwrap();
        assert_eq!((img.width, img.height), (100, 80));
        for (x, y) in [(0u32, 0u32), (37, 41), (99, 79)] {
            let s = ((y + 5) * 120 + x + 10) as usize * 4;
            let d = (y * 100 + x) as usize * 4;
            assert_eq!(&img.data[d..d + 3], &f.pixels[s..s + 3], "pixel ({x},{y})");
        }
    }

    #[test]
    fn placeholder_mode_and_tmux() {
        let mut f = Frame::new(40, 40);
        f.fill_rect(Rect::new(0, 0, 40, 40), [9, 99, 199, 255]);
        let enc = KittyEncoder {
            level: 1,
            tmux: true,
            placeholders: true,
        };
        let mut out = Vec::new();
        enc.encode(&f, f.bounds(), 4, 2, tile_id(0), &mut out);
        assert!(out.starts_with(b"\x1bPtmux;\x1b\x1b_G"), "wrapped for tmux");
        let cmds = decode_kitty(&crate::tmux::unwrap_all(&out));
        assert_eq!(cmds[0].keys.get("U").map(String::as_str), Some("1"));
        assert!(!cmds[0].keys.contains_key("z") && !cmds[0].keys.contains_key("p"));
        let mut text = Vec::new();
        enc.placeholder_cells(tile_id(0), 0, 3, 5, 4, 2, &mut text);
        let s = String::from_utf8(text).unwrap();
        assert!(s.starts_with(&format!("\x1b[0;38;5;{}m\x1b[3;5H", tile_id(0) & 0xff)));
        assert_eq!(s.matches(PLACEHOLDER).count(), 8);
        let first_row: Vec<char> = s
            .split("\x1b[3;5H")
            .nth(1)
            .unwrap()
            .chars()
            .take(4)
            .collect();
        assert_eq!(
            first_row,
            vec![
                PLACEHOLDER,
                diacritic(0),
                diacritic(0),
                diacritic(tile_id(0) >> 24)
            ]
        );
    }

    #[test]
    fn teardown_forms() {
        let mut out = Vec::new();
        KittyEncoder {
            level: 1,
            tmux: false,
            placeholders: false,
        }
        .teardown([1, 2], &mut out);
        assert_eq!(out, b"\x1b_Ga=d,d=Z,z=-1073741825,q=2\x1b\\");
        out.clear();
        KittyEncoder {
            level: 1,
            tmux: false,
            placeholders: true,
        }
        .teardown([5, 6], &mut out);
        assert_eq!(
            out,
            b"\x1b_Ga=d,d=I,i=5,q=2\x1b\\\x1b_Ga=d,d=I,i=6,q=2\x1b\\"
        );
    }
}
