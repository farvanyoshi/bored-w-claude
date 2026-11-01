//! Tile-based frame renderer.
//!
//! The graphics viewport is split into tiles aligned to terminal cells.
//! Each frame, only tiles that intersect the engine's damage rectangles are
//! examined; their pixels are hashed and compared with what the terminal
//! currently shows, and only tiles that really changed are encoded (in
//! parallel) and written, each preceded by a cursor move to its cell.
//!
//! For Sixel, tile heights are chosen so every tile edge falls on a
//! 6-pixel band boundary: `k = 6 / gcd(cell_h, 6)` rows makes `k·cell_h`
//! a multiple of 6.

use std::time::Instant;

use cs_api::{Frame, Rect};

use crate::blocks;
use crate::iterm2::Iterm2Encoder;
use crate::probe::Protocol;
use crate::sixel::{Scratch, SixelEncoder};

#[derive(Clone, Debug, PartialEq)]
pub struct RenderConfig {
    pub protocol: Protocol,
    /// Device pixels per terminal cell. For `Blocks` this is the virtual
    /// resolution the engine renders at before downsampling.
    pub cell_w: u32,
    pub cell_h: u32,
    /// 0-based terminal cell where the viewport starts.
    pub origin_col: u32,
    pub origin_row: u32,
    /// Viewport size in cells.
    pub cols: u32,
    pub rows: u32,
    pub dither: bool,
    pub color_registers: u32,
    /// Worker threads for encoding (0 = automatic).
    pub threads: usize,
    /// Wrap image sequences for tmux passthrough.
    pub tmux: bool,
}

impl RenderConfig {
    /// Pixel size the engine should render the viewport at.
    pub fn viewport_px(&self) -> (u32, u32) {
        (self.cols * self.cell_w, self.rows * self.cell_h)
    }

    /// Convert a viewport pixel position to an absolute 0-based cell.
    pub fn px_to_cell(&self, x: f32, y: f32) -> (u32, u32) {
        (
            self.origin_col + (x.max(0.0) as u32 / self.cell_w.max(1)),
            self.origin_row + (y.max(0.0) as u32 / self.cell_h.max(1)),
        )
    }
}

#[derive(Clone, Copy, Debug)]
struct Tile {
    /// cells relative to the viewport origin
    col: u32,
    row: u32,
    cols: u32,
    rows: u32,
    px: Rect,
}

#[derive(Clone, Debug, Default)]
pub struct RenderStats {
    pub tiles_total: usize,
    pub tiles_checked: usize,
    pub tiles_encoded: usize,
    pub bytes: usize,
    pub micros: u128,
}

pub struct Renderer {
    cfg: RenderConfig,
    tiles: Vec<Tile>,
    tile_cols: u32,
    hashes: Vec<u64>,
    valid: Vec<bool>,
    sixel: SixelEncoder,
    iterm: Iterm2Encoder,
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

impl Renderer {
    pub fn new(cfg: RenderConfig) -> Renderer {
        let (tw, th) = tile_cells(&cfg);
        let mut tiles = Vec::new();
        let mut row = 0;
        while row < cfg.rows {
            let rows = th.min(cfg.rows - row);
            let mut col = 0;
            while col < cfg.cols {
                let cols = tw.min(cfg.cols - col);
                tiles.push(Tile {
                    col,
                    row,
                    cols,
                    rows,
                    px: Rect::new(
                        (col * cfg.cell_w) as i32,
                        (row * cfg.cell_h) as i32,
                        (cols * cfg.cell_w) as i32,
                        (rows * cfg.cell_h) as i32,
                    ),
                });
                col += cols;
            }
            row += rows;
        }
        let n = tiles.len();
        Renderer {
            sixel: SixelEncoder::new(cfg.color_registers.max(2), cfg.dither),
            iterm: Iterm2Encoder { level: 1, tmux: cfg.tmux },
            tile_cols: cfg.cols.div_ceil(tw.max(1)),
            cfg,
            tiles,
            hashes: vec![0; n],
            valid: vec![false; n],
        }
    }

    pub fn config(&self) -> &RenderConfig {
        &self.cfg
    }

    pub fn tile_count(&self) -> usize {
        self.tiles.len()
    }

    /// Forget what the terminal shows; everything is redrawn next frame.
    pub fn invalidate_all(&mut self) {
        self.valid.fill(false);
    }

    /// Absolute terminal cells were overwritten (e.g. by a text overlay).
    pub fn invalidate_cells(&mut self, col: u32, row: u32, cols: u32, rows: u32) {
        let r = Rect::new(col as i32, row as i32, cols as i32, rows as i32)
            .translate(-(self.cfg.origin_col as i32), -(self.cfg.origin_row as i32));
        for (i, t) in self.tiles.iter().enumerate() {
            let tr = Rect::new(t.col as i32, t.row as i32, t.cols as i32, t.rows as i32);
            if tr.intersects(&r) {
                self.valid[i] = false;
            }
        }
    }

    /// Number of tile columns (for debugging/tests).
    pub fn tile_columns(&self) -> u32 {
        self.tile_cols
    }

    /// Encode the changed parts of `frame` and append them to `out`.
    /// `damage` lists frame rectangles that may have changed since the
    /// previous call; tiles invalidated by overlays are always redrawn.
    pub fn render(&mut self, frame: &Frame, damage: &[Rect], out: &mut Vec<u8>) -> RenderStats {
        let start = Instant::now();
        let mut stats = RenderStats { tiles_total: self.tiles.len(), ..Default::default() };
        let mut changed: Vec<usize> = Vec::new();
        for (i, t) in self.tiles.iter().enumerate() {
            let candidate = !self.valid[i] || damage.iter().any(|d| d.intersects(&t.px));
            if !candidate {
                continue;
            }
            stats.tiles_checked += 1;
            let h = hash_rect(frame, t.px);
            if !self.valid[i] || h != self.hashes[i] {
                self.hashes[i] = h;
                changed.push(i);
            }
        }
        if changed.is_empty() {
            stats.micros = start.elapsed().as_micros();
            return stats;
        }
        let threads = if self.cfg.threads == 0 {
            std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(8)
        } else {
            self.cfg.threads
        };
        let encode_one = |i: usize, scratch: &mut Scratch| -> Vec<u8> {
            let t = &self.tiles[i];
            let mut buf = Vec::new();
            let row = self.cfg.origin_row + t.row + 1;
            let col = self.cfg.origin_col + t.col + 1;
            match self.cfg.protocol {
                Protocol::Sixel => {
                    buf.extend_from_slice(format!("\x1b[{row};{col}H").as_bytes());
                    self.sixel.encode(frame, t.px, scratch, &mut buf);
                }
                Protocol::Iterm2 => {
                    buf.extend_from_slice(format!("\x1b[{row};{col}H").as_bytes());
                    self.iterm.encode(frame, t.px, t.cols, t.rows, &mut buf);
                }
                Protocol::Blocks => {
                    blocks::encode(frame, t.px, t.cols, t.rows, row, col, &mut buf);
                }
            }
            buf
        };
        let parts: Vec<Vec<u8>> = if threads <= 1 || changed.len() < 4 {
            let mut scratch = Scratch::default();
            changed.iter().map(|&i| encode_one(i, &mut scratch)).collect()
        } else {
            let chunk = changed.len().div_ceil(threads);
            std::thread::scope(|s| {
                let handles: Vec<_> = changed
                    .chunks(chunk)
                    .map(|ids| {
                        let encode_one = &encode_one;
                        s.spawn(move || {
                            let mut scratch = Scratch::default();
                            ids.iter().map(|&i| encode_one(i, &mut scratch)).collect::<Vec<_>>()
                        })
                    })
                    .collect();
                handles.into_iter().flat_map(|h| h.join().expect("encoder thread panicked")).collect()
            })
        };
        for p in parts {
            stats.bytes += p.len();
            out.extend_from_slice(&p);
        }
        for &i in &changed {
            self.valid[i] = true;
        }
        stats.tiles_encoded = changed.len();
        stats.micros = start.elapsed().as_micros();
        stats
    }
}

/// Tile size in cells for a configuration.
fn tile_cells(cfg: &RenderConfig) -> (u32, u32) {
    let (cw, ch) = (cfg.cell_w.max(1), cfg.cell_h.max(1));
    match cfg.protocol {
        Protocol::Sixel => {
            let k = 6 / gcd(ch, 6);
            let mut th = k;
            while th * ch < 48 {
                th += k;
            }
            let tw = (128 / cw).max(1);
            (tw, th)
        }
        Protocol::Iterm2 => ((256 / cw).max(4), (128 / ch).max(2)),
        Protocol::Blocks => (16, 4),
    }
}

/// Fast 64-bit hash of a frame rectangle.
pub fn hash_rect(frame: &Frame, r: Rect) -> u64 {
    let r = r.intersect(&frame.bounds());
    let mut h: u64 = 0x243F_6A88_85A3_08D3 ^ ((r.w as u64) << 32 | r.h as u64);
    if r.is_empty() {
        return h;
    }
    let stride = frame.width as usize * 4;
    for y in r.y..r.bottom() {
        let row = &frame.pixels[y as usize * stride + r.x as usize * 4..][..r.w as usize * 4];
        let mut chunks = row.chunks_exact(8);
        for c in &mut chunks {
            let v = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
            h = (h ^ v).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29);
        }
        for &b in chunks.remainder() {
            h = (h ^ b as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29);
        }
    }
    h ^ (h >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::VirtualScreen;

    fn cfg(protocol: Protocol, cell_w: u32, cell_h: u32) -> RenderConfig {
        RenderConfig {
            protocol,
            cell_w,
            cell_h,
            origin_col: 0,
            origin_row: 1,
            cols: 40,
            rows: 12,
            dither: true,
            color_registers: 256,
            threads: 2,
            tmux: false,
        }
    }

    #[test]
    fn sixel_tiles_are_band_aligned() {
        for ch in 8..40 {
            let r = Renderer::new(cfg(Protocol::Sixel, 9, ch));
            for t in &r.tiles {
                // every tile except the last row starts on a 6px boundary
                assert_eq!(t.px.y % 6, 0, "cell_h {ch} tile {:?}", t.px);
            }
        }
    }

    #[test]
    fn only_changed_tiles_are_redrawn() {
        for proto in [Protocol::Sixel, Protocol::Iterm2, Protocol::Blocks] {
            let c = cfg(proto, 10, 20);
            let (w, h) = c.viewport_px();
            let mut r = Renderer::new(c);
            let mut f = Frame::filled(w, h, [255, 255, 255, 255]);
            let mut out = Vec::new();
            let s = r.render(&f, &[f.bounds()], &mut out);
            assert_eq!(s.tiles_encoded, r.tile_count());
            out.clear();
            let s = r.render(&f, &[f.bounds()], &mut out);
            assert_eq!(s.tiles_encoded, 0, "{proto:?}: identical frame must not redraw");
            f.fill_rect(Rect::new(15, 25, 3, 3), [0, 0, 255, 255]);
            let s = r.render(&f, &[Rect::new(15, 25, 3, 3)], &mut out);
            assert_eq!(s.tiles_encoded, 1, "{proto:?}");
            r.invalidate_cells(0, 1, 1, 1);
            out.clear();
            let s = r.render(&f, &[], &mut out);
            assert_eq!(s.tiles_encoded, 1, "{proto:?}: invalidated tile");
        }
    }

    #[test]
    fn virtual_screen_shows_rendered_frame() {
        for proto in [Protocol::Sixel, Protocol::Iterm2] {
            let c = cfg(proto, 10, 20);
            let (w, h) = c.viewport_px();
            let mut r = Renderer::new(c);
            let mut f = Frame::filled(w, h, [255, 255, 255, 255]);
            f.fill_rect(Rect::new(100, 40, 50, 30), [255, 0, 0, 255]);
            let mut out = Vec::new();
            r.render(&f, &[f.bounds()], &mut out);
            let mut vs = VirtualScreen::new(40, 14, 10, 20);
            vs.feed(&out);
            // viewport starts at row 1 → +20px
            assert_eq!(vs.pixel(120, 60), [255, 0, 0, 255], "{proto:?}");
            assert_eq!(vs.pixel(5, 25), [255, 255, 255, 255], "{proto:?}");
            assert_eq!(vs.pixel(5, 5)[3], 0, "{proto:?}: row 0 untouched");
        }
    }
}
