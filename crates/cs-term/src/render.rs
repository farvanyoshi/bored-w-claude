//! Tile-based frame renderer.
//!
//! The graphics viewport is split into columns of tiles aligned to terminal
//! cells, and each column into strips one cell high. Each frame, only strips
//! that intersect the engine's damage rectangles are examined; their pixels
//! are hashed and compared with what the terminal currently shows. Runs of
//! strips that changed become images, at most a tile high, which are encoded
//! in parallel and written, each preceded by a cursor move to its cell.
//!
//! When the page scrolled by whole cells, what the terminal shows is moved
//! first ([`Moves`]) and only the rows that came into view are sent.
//!
//! For Sixel, image heights are chosen so every edge falls on a 6-pixel
//! band boundary: `k = 6 / gcd(cell_h, 6)` rows makes `k·cell_h` a multiple
//! of 6. An image at the bottom overlaps the one above it if it must:
//! Konsole rounds an image's height up to whole bands, and would scroll the
//! screen for one that reaches into the status line.
//!
//! With Kitty graphics the terminal keeps every image under an id, on a
//! layer under text cells that have a background. Text drawn over the
//! viewport (menus, dialogs) therefore hides an image without destroying
//! it, and [`Renderer::invalidate_cells`] only has to erase those cells
//! again ("restore") instead of re-sending pixels. In placeholder mode
//! (tmux) the image *is* text, and restoring re-writes it. An image that is
//! partly replaced or scrolled out stays, shown in parts, until none of its
//! rows is visible; when there are too many, everything is sent afresh.

use std::time::Instant;

use cs_api::{Frame, Rect};

use crate::blocks;
use crate::iterm2::Iterm2Encoder;
use crate::kitty::{self, KittyEncoder};
use crate::probe::Protocol;
use crate::scroll;
use crate::sixel::{Palette, Scratch, SixelEncoder};

/// How to scroll what the terminal shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moves {
    /// It can't be relied on: changed tiles are sent again, whole.
    None,
    /// Its lines carry the images along (see [`crate::Caps::moves`]).
    Lines,
    /// Kitty images stay where they are and are placed anew.
    Place,
}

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
    /// Send image sequences through tmux's passthrough; the pane's top left
    /// cell in the outer terminal, where Sixel and iTerm2 images go.
    pub tmux: Option<(u32, u32)>,
    /// Kitty: virtual placements drawn with Unicode placeholder text.
    pub kitty_placeholders: bool,
    /// Kitty: images survive text drawn over them
    /// ([`crate::Caps::kitty_keeps_covered`]).
    pub kitty_keeps_covered: bool,
    pub moves: Moves,
    /// For a slow link: fewer colours (Kitty and iTerm2: 16 levels a
    /// channel, compressed harder; Sixel: fewer greys).
    pub low_data: bool,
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

/// A strip of a tile column, one cell high.
#[derive(Clone, Copy, Debug, Default)]
struct Strip {
    /// Of the pixels the terminal shows; None if it shows something else.
    hash: Option<u64>,
    /// Kitty: the image is intact but text was drawn over the cells.
    covered: bool,
    /// Kitty: the image shown here, and which of its rows.
    image: Option<(usize, u32)>,
}

/// An image to send.
#[derive(Clone, Copy, Debug)]
struct Piece {
    /// Its tile column.
    column: usize,
    /// Its first row, relative to the viewport.
    row: u32,
    rows: u32,
    /// Kitty: the id to keep it under.
    slot: usize,
}

/// Rows of a Kitty image that are shown together.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Run {
    /// Row of the viewport and row of the image it starts at.
    row: u32,
    at: u32,
    rows: u32,
}

#[derive(Clone, Debug, Default)]
pub struct RenderStats {
    pub tiles_total: usize,
    /// Cell-high strips whose pixels were compared.
    pub tiles_checked: usize,
    /// Images sent.
    pub tiles_encoded: usize,
    /// Kitty images whose cells were restored without re-sending pixels.
    pub tiles_restored: usize,
    /// How many rows the picture on the screen was moved up.
    pub moved: i32,
    pub bytes: usize,
    pub micros: u128,
}

pub struct Renderer {
    cfg: RenderConfig,
    /// Tile size in cells.
    tile: (u32, u32),
    tile_cols: usize,
    /// What the terminal shows: `tile_cols` strips for each row.
    strips: Vec<Strip>,
    /// Text lies over the page: moving lines would drag it along.
    pub overlaid: bool,
    /// Kitty: the placements of each image, and the unused slots.
    placed: Vec<Vec<Run>>,
    free: Vec<usize>,
    sixel: SixelEncoder,
    iterm: Iterm2Encoder,
    kitty: KittyEncoder,
}

/// Kitty: up to this many times the number of tiles in images at once. They
/// get small when the page scrolls a little at a time.
const MAX_IMAGES: usize = 4;

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

impl Renderer {
    pub fn new(cfg: RenderConfig) -> Renderer {
        let tile = tile_cells(&cfg);
        let tile_cols = cfg.cols.div_ceil(tile.0) as usize;
        let tiles = tile_cols * cfg.rows.div_ceil(tile.1) as usize;
        // enough to replace the most images there can be with new ones
        let slots = match cfg.protocol {
            Protocol::Kitty => (MAX_IMAGES + 1) * tiles,
            _ => 0,
        };
        let level = if cfg.low_data { 4 } else { 1 };
        let mut sixel = SixelEncoder::new(cfg.color_registers.max(2), cfg.dither);
        if cfg.low_data {
            // text is mostly greys: with no more of them than the colour
            // cube has, it takes half the bytes
            sixel.palette = Palette::build(sixel.palette.cube, sixel.palette.cube);
        }
        Renderer {
            sixel,
            iterm: Iterm2Encoder {
                level,
                tmux: false, // the renderer wraps it with its position
            },
            kitty: KittyEncoder {
                level,
                tmux: cfg.tmux.is_some(),
                placeholders: cfg.kitty_placeholders,
            },
            tile,
            tile_cols,
            strips: vec![Strip::default(); tile_cols * cfg.rows as usize],
            overlaid: false,
            placed: vec![Vec::new(); slots],
            free: (0..slots).rev().collect(),
            cfg,
        }
    }

    /// Escapes that remove this renderer's images from the terminal (Kitty
    /// keeps them until told otherwise). Call before replacing a renderer
    /// or switching protocols; nothing for the other protocols.
    pub fn teardown(&self, out: &mut Vec<u8>) {
        if self.cfg.protocol == Protocol::Kitty {
            self.kitty
                .teardown((0..self.placed.len()).map(kitty::tile_id), out);
        }
    }

    /// The bytes [`Renderer::teardown`] writes (for the restore sequence).
    pub fn teardown_bytes(&self) -> Vec<u8> {
        let mut v = Vec::new();
        self.teardown(&mut v);
        v
    }

    pub fn config(&self) -> &RenderConfig {
        &self.cfg
    }

    pub fn tile_count(&self) -> usize {
        self.tile_cols * self.cfg.rows.div_ceil(self.tile.1) as usize
    }

    /// Forget what the terminal shows; everything is redrawn next frame.
    pub fn invalidate_all(&mut self) {
        for s in &mut self.strips {
            s.hash = None;
            s.covered = false;
        }
    }

    /// Absolute terminal cells were overwritten (e.g. by a text overlay).
    pub fn invalidate_cells(&mut self, col: u32, row: u32, cols: u32, rows: u32) {
        let r = Rect::new(col as i32, row as i32, cols as i32, rows as i32)
            .translate(-(self.cfg.origin_col as i32), -(self.cfg.origin_row as i32));
        let kept = self.cfg.protocol == Protocol::Kitty
            && (self.cfg.kitty_keeps_covered || self.cfg.kitty_placeholders);
        for i in 0..self.strips.len() {
            let (row, column) = (i / self.tile_cols, i % self.tile_cols);
            let (col, cols) = self.column(column);
            if Rect::new(col as i32, row as i32, cols as i32, 1).intersects(&r) {
                let s = &mut self.strips[i];
                if kept && s.hash.is_some() {
                    s.covered = true;
                } else {
                    s.hash = None;
                }
            }
        }
    }

    /// Number of tile columns (for debugging/tests).
    pub fn tile_columns(&self) -> u32 {
        self.tile_cols as u32
    }

    /// First cell and width in cells of a tile column.
    fn column(&self, i: usize) -> (u32, u32) {
        let col = i as u32 * self.tile.0;
        (col, self.tile.0.min(self.cfg.cols - col))
    }

    /// The pixels of `rows` rows of a tile column.
    fn area(&self, column: usize, row: u32, rows: u32) -> Rect {
        let (col, cols) = self.column(column);
        let (w, h) = (self.cfg.cell_w, self.cfg.cell_h);
        Rect::new(
            (col * w) as i32,
            (row * h) as i32,
            (cols * w) as i32,
            (rows * h) as i32,
        )
    }

    /// The terminal cell (1-based row and column) where a strip starts.
    fn cell(&self, column: usize, row: u32) -> (u32, u32) {
        (
            self.cfg.origin_row + row + 1,
            self.cfg.origin_col + self.column(column).0 + 1,
        )
    }

    /// Encode the changed parts of `frame` and append them to `out`.
    /// `damage` lists frame rectangles that may have changed since the
    /// previous call; cells invalidated by overlays are always redrawn.
    pub fn render(&mut self, frame: &Frame, damage: &[Rect], out: &mut Vec<u8>) -> RenderStats {
        let start = Instant::now();
        let before = out.len();
        let mut stats = RenderStats {
            tiles_total: self.tile_count(),
            ..Default::default()
        };
        let mut want: Vec<Option<u64>> = self.strips.iter().map(|s| s.hash).collect();
        for (i, want) in want.iter_mut().enumerate() {
            let px = self.area(i % self.tile_cols, (i / self.tile_cols) as u32, 1);
            if want.is_none() || damage.iter().any(|d| d.intersects(&px)) {
                stats.tiles_checked += 1;
                *want = Some(hash_rect(frame, px));
            }
        }
        stats.moved = self.scroll(&want, out);

        let mut pieces = self.pieces(&want);
        if self.cfg.protocol == Protocol::Kitty {
            if self.placed.len() - self.free.len() + pieces.len() > MAX_IMAGES * self.tile_count() {
                self.invalidate_all();
                pieces = self.pieces(&want);
            }
            for p in &mut pieces {
                p.slot = self.free.pop().expect("a slot for each image");
                self.placed[p.slot] = vec![Run {
                    row: p.row,
                    at: 0,
                    rows: p.rows,
                }];
            }
        }
        for part in self.encode(frame, &pieces) {
            out.extend_from_slice(&part);
        }
        for p in &pieces {
            for r in 0..p.rows {
                let i = (p.row + r) as usize * self.tile_cols + p.column;
                self.strips[i] = Strip {
                    hash: want[i],
                    covered: false,
                    image: (self.cfg.protocol == Protocol::Kitty).then_some((p.slot, r)),
                };
            }
        }
        if self.cfg.protocol == Protocol::Kitty {
            stats.tiles_restored = self.restore(out);
            self.place(out);
        }
        stats.tiles_encoded = pieces.len();
        stats.bytes = out.len() - before;
        stats.micros = start.elapsed().as_micros();
        stats
    }

    /// Move what the terminal shows if that saves sending much of the frame
    /// whose strips should have the hashes `want`. Returns by how many rows.
    fn scroll(&mut self, want: &[Option<u64>], out: &mut Vec<u8>) -> i32 {
        if self.cfg.moves == Moves::None || (self.cfg.moves == Moves::Lines && self.overlaid) {
            return 0;
        }
        let cols = self.tile_cols;
        let found = scroll::find(
            self.cfg.rows as usize,
            cols,
            2 * cols as i32,
            |new, old, c| want[new * cols + c] == self.strips[old * cols + c].hash,
        );
        let Some(by) = found else { return 0 };
        let covered: Vec<bool> = self.strips.iter().map(|s| s.covered).collect();
        scroll::grid(&mut self.strips, cols, by, Strip::default());
        if self.cfg.moves == Moves::Lines {
            scroll::lines(self.cfg.origin_row, self.cfg.rows, by, out);
        } else {
            // the text over the images stays where it is
            for (s, covered) in self.strips.iter_mut().zip(covered) {
                s.covered = covered;
            }
        }
        by
    }

    /// The images to send so that the terminal shows the strips `want`.
    fn pieces(&self, want: &[Option<u64>]) -> Vec<Piece> {
        let (cols, rows, tall) = (self.tile_cols, self.cfg.rows, self.tile.1);
        let whole = match self.cfg.protocol {
            Protocol::Sixel => 6 / gcd(self.cfg.cell_h.max(1), 6),
            _ => 1,
        };
        let mut out = Vec::new();
        for column in 0..cols {
            let changed = |row: u32| {
                let i = row as usize * cols + column;
                self.strips[i].hash.is_none() || self.strips[i].hash != want[i]
            };
            let mut row = 0;
            while row < rows {
                let (mut first, mut n) = (row, tall.min(rows - row));
                if self.cfg.moves == Moves::None {
                    // whole tiles
                    row += n;
                    if !(first..first + n).any(changed) {
                        continue;
                    }
                } else {
                    if !changed(row) {
                        row += 1;
                        continue;
                    }
                    n = (1..n).find(|&i| !changed(first + i)).unwrap_or(n);
                }
                n = n.next_multiple_of(whole).min(rows);
                first = first.min(rows - n);
                row = row.max(first + n);
                out.push(Piece {
                    column,
                    row: first,
                    rows: n,
                    slot: 0,
                });
            }
        }
        out
    }

    fn encode(&self, frame: &Frame, pieces: &[Piece]) -> Vec<Vec<u8>> {
        let threads = if self.cfg.threads == 0 {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .min(8)
        } else {
            self.cfg.threads
        };
        let encode = |pieces: &[Piece]| -> Vec<Vec<u8>> {
            let mut scratch = Scratch::default();
            pieces
                .iter()
                .map(|p| self.encode_one(frame, p, &mut scratch))
                .collect()
        };
        if threads <= 1 || pieces.len() < 4 {
            return encode(pieces);
        }
        std::thread::scope(|s| {
            let handles: Vec<_> = pieces
                .chunks(pieces.len().div_ceil(threads))
                .map(|part| s.spawn(|| encode(part)))
                .collect();
            handles
                .into_iter()
                .flat_map(|h| h.join().expect("encoder thread panicked"))
                .collect()
        })
    }

    fn encode_one(&self, frame: &Frame, p: &Piece, scratch: &mut Scratch) -> Vec<u8> {
        let mut buf = Vec::new();
        let px = self.area(p.column, p.row, p.rows);
        let (row, col) = self.cell(p.column, p.row);
        let (cols, rows) = (self.column(p.column).1, p.rows);
        let coarse = (self.cfg.low_data
            && matches!(self.cfg.protocol, Protocol::Kitty | Protocol::Iterm2))
        .then(|| coarsen(frame, px));
        let (frame, px) = coarse.as_ref().map_or((frame, px), |c| (c, c.bounds()));
        match self.cfg.protocol {
            Protocol::Sixel | Protocol::Iterm2 => {
                // tmux doesn't move the outer cursor for a passthrough:
                // the position goes inside. Its own cells are blanked.
                let (left, top) = self.cfg.tmux.unwrap_or_default();
                let mut seq = format!("\x1b[{};{}H", top + row, left + col).into_bytes();
                if self.cfg.protocol == Protocol::Sixel {
                    self.sixel.encode(frame, px, scratch, &mut seq);
                } else {
                    self.iterm.encode(frame, px, cols, rows, &mut seq);
                }
                if self.cfg.tmux.is_some() {
                    erase_cells(&mut buf, row, col, cols, rows);
                    crate::tmux::wrap(&seq, &mut buf);
                } else {
                    buf = seq;
                }
            }
            Protocol::Kitty => {
                let id = kitty::tile_id(p.slot);
                if self.kitty.placeholders {
                    self.kitty.encode(frame, px, cols, rows, id, &mut buf);
                    self.kitty
                        .placeholder_cells(id, 0, row, col, cols, rows, &mut buf);
                } else {
                    // cells with the default background show the image
                    erase_cells(&mut buf, row, col, cols, rows);
                    buf.extend_from_slice(format!("\x1b[{row};{col}H").as_bytes());
                    self.kitty.encode(frame, px, cols, rows, id, &mut buf);
                }
            }
            Protocol::Blocks => blocks::encode(frame, px, cols, rows, row, col, &mut buf),
        }
        buf
    }

    /// Kitty: the parts of images that a tile column shows, top to bottom.
    fn runs(&self, column: usize) -> Vec<(usize, Run)> {
        let mut out: Vec<(usize, Run)> = Vec::new();
        for row in 0..self.cfg.rows {
            let Some((slot, at)) = self.strips[row as usize * self.tile_cols + column].image else {
                continue;
            };
            match out.last_mut() {
                Some((s, r)) if *s == slot && r.row + r.rows == row && r.at + r.rows == at => {
                    r.rows += 1
                }
                _ => out.push((slot, Run { row, at, rows: 1 })),
            }
        }
        out
    }

    /// Kitty: clear the text off images that are intact under it. Returns
    /// how many.
    fn restore(&mut self, out: &mut Vec<u8>) -> usize {
        let mut n = 0;
        for column in 0..self.tile_cols {
            let covered = |r: u32| self.strips[r as usize * self.tile_cols + column].covered;
            for (slot, run) in self.runs(column) {
                let rows = run.row..run.row + run.rows;
                let Some(first) = rows.clone().find(|&r| covered(r)) else {
                    continue;
                };
                let last = rows.rev().find(|&r| covered(r)).unwrap_or(first);
                let (row, col) = self.cell(column, first);
                let (cols, rows) = (self.column(column).1, last - first + 1);
                if self.kitty.placeholders {
                    let at = run.at + first - run.row;
                    let id = kitty::tile_id(slot);
                    self.kitty
                        .placeholder_cells(id, at, row, col, cols, rows, out);
                } else {
                    erase_cells(out, row, col, cols, rows);
                }
                n += 1;
            }
        }
        for s in &mut self.strips {
            s.covered = false;
        }
        n
    }

    /// Kitty: put images where the strips say they are, and free those that
    /// are no longer shown.
    fn place(&mut self, out: &mut Vec<u8>) {
        let mut runs: Vec<Vec<Run>> = vec![Vec::new(); self.placed.len()];
        let mut column_of = vec![0; self.placed.len()];
        for column in 0..self.tile_cols {
            for (slot, run) in self.runs(column) {
                runs[slot].push(run);
                column_of[slot] = column;
            }
        }
        for (slot, runs) in runs.into_iter().enumerate() {
            let old = std::mem::take(&mut self.placed[slot]);
            let id = kitty::tile_id(slot);
            if runs.is_empty() {
                if !old.is_empty() {
                    self.kitty.delete(id, out);
                    self.free.push(slot);
                }
                continue;
            }
            // placeholder cells have moved with the text already
            if !self.kitty.placeholders {
                let column = column_of[slot];
                for (i, r) in runs.iter().enumerate() {
                    if old.get(i) != Some(r) {
                        let (row, col) = self.cell(column, r.row);
                        out.extend_from_slice(format!("\x1b[{row};{col}H").as_bytes());
                        let source = self.area(column, r.at, r.rows);
                        let source = Rect { x: 0, ..source };
                        let cells = (self.column(column).1, r.rows);
                        self.kitty.place(id, i as u32 + 1, source, cells, out);
                    }
                }
                for i in runs.len()..old.len() {
                    self.kitty.unplace(id, i as u32 + 1, out);
                }
            }
            self.placed[slot] = runs;
        }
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
        Protocol::Iterm2 | Protocol::Kitty => ((256 / cw).max(4), (128 / ch).max(2)),
        Protocol::Blocks => (16, 4),
    }
}

/// The part `r` of `frame` in 16 levels a colour, which compresses to half
/// or less. Black, white and the greys between stay grey.
fn coarsen(frame: &Frame, r: Rect) -> Frame {
    let mut f = frame.crop(r);
    for v in &mut f.pixels {
        *v = ((*v as u16 + 8) / 17) as u8 * 17;
    }
    f
}

/// Reset the cells of a tile (1-based `row`/`col`) to blanks with the
/// default background (`ECH` with SGR 0), so a Kitty image under them shows.
fn erase_cells(out: &mut Vec<u8>, row: u32, col: u32, cols: u32, rows: u32) {
    out.extend_from_slice(b"\x1b[0m");
    for r in 0..rows {
        out.extend_from_slice(format!("\x1b[{};{}H\x1b[{}X", row + r, col, cols).as_bytes());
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
            h = (h ^ b as u64)
                .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                .rotate_left(29);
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
            tmux: None,
            kitty_placeholders: false,
            kitty_keeps_covered: true,
            moves: Moves::Lines,
            low_data: false,
        }
    }

    fn whole(r: &mut Renderer) -> Vec<Piece> {
        let want = vec![Some(1); r.strips.len()];
        r.pieces(&want)
    }

    #[test]
    fn low_data_sends_coarser_and_smaller_images() {
        let mut c = cfg(Protocol::Kitty, 10, 20);
        let (w, h) = c.viewport_px();
        let mut f = Frame::new(w, h);
        for (i, px) in f.pixels.chunks_exact_mut(4).enumerate() {
            let v = (i as u32 % w * 255 / w) as u8;
            px.copy_from_slice(&[v, v / 2, 255 - v, 255]);
        }
        let draw = |c: &RenderConfig| {
            let mut out = Vec::new();
            let mut vs = VirtualScreen::new(40, 14, 10, 20);
            Renderer::new(c.clone()).render(&f, &[f.bounds()], &mut out);
            vs.feed(&out);
            (out.len(), vs.pixel(100, 30))
        };
        let full = draw(&c);
        c.low_data = true;
        let low = draw(&c);
        assert!(low.0 < full.0, "{} {}", low.0, full.0);
        assert_eq!(full.1, [63, 31, 192, 255]);
        assert_eq!(low.1, [68, 34, 187, 255]);
        // Sixel: fewer greys
        c.protocol = Protocol::Sixel;
        for (i, px) in f.pixels.chunks_exact_mut(4).enumerate() {
            let v = (i as u32 % w * 255 / w) as u8;
            px.copy_from_slice(&[v, v, v, 255]);
        }
        let draw = |c: &RenderConfig| {
            let mut out = Vec::new();
            Renderer::new(c.clone()).render(&f, &[f.bounds()], &mut out);
            out.len()
        };
        let low = draw(&c);
        c.low_data = false;
        let full = draw(&c);
        assert!(low < full * 3 / 4, "{low} {full}");
    }

    /// Whatever happens to the page, and in whatever order, the terminal
    /// ends up showing the last frame.
    #[test]
    fn the_screen_shows_every_frame() {
        use Protocol::*;
        let mut seed = 7u32;
        let mut rnd = |n: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % n
        };
        for (protocol, placeholders, moves) in [
            (Sixel, false, Moves::Lines),
            (Sixel, false, Moves::None),
            (Iterm2, false, Moves::Lines),
            (Iterm2, false, Moves::None),
            (Blocks, false, Moves::Lines),
            (Kitty, true, Moves::Lines),
            (Kitty, false, Moves::Place),
            (Kitty, false, Moves::None),
        ] {
            let mut c = cfg(protocol, 6, 12);
            // two tile columns, the last of them narrow
            (c.cols, c.rows) = (46, 23);
            (c.kitty_placeholders, c.moves) = (placeholders, moves);
            let (w, h) = c.viewport_px();
            let page = 4000;
            // a page of random blocks in Sixel's colours, blank in places
            let mut colors: Vec<[u8; 4]> = Vec::new();
            for _ in 0..page / 4 * w / 23 {
                let v = [0, 255][rnd(2) as usize];
                let c = [v, [0, 255][rnd(2) as usize], 255, 255];
                colors.push(if rnd(3) > 0 { [255; 4] } else { c });
            }
            let color = |x: u32, y: u32| {
                // text mode shows half a cell in one colour
                let (x, y) = (x / 6 * 6, y / 6 * 6);
                colors[((y / 4 * (w / 23) + x / 23) as usize) % colors.len()]
            };
            let mut r = Renderer::new(c.clone());
            let mut vs = VirtualScreen::new(46, 25, 6, 12);
            let (mut y, mut moved, mut menu) = (1200u32, 0, None);
            let mut spots: Vec<(u32, u32)> = Vec::new();
            for step in 0..150 {
                match rnd(8) {
                    0..=3 => y = (y + 12 * rnd(9)).saturating_sub(48).min(page - h),
                    4 => y = (y + rnd(300)).saturating_sub(150).min(page - h),
                    5 => spots.push((rnd(w), y + rnd(h))),
                    6 => spots.clear(),
                    _ => {}
                }
                if protocol == Blocks {
                    y = y / 6 * 6;
                }
                let mut f = Frame::filled(w, h, [255; 4]);
                for (i, px) in f.pixels.chunks_exact_mut(4).enumerate() {
                    let (x, fy) = (i as u32 % w, i as u32 / w);
                    // a header that stays
                    px.copy_from_slice(&if fy < 24 {
                        [0, 0, 255, 255]
                    } else {
                        color(x, y + fy)
                    });
                }
                for &(x, sy) in &spots {
                    let r = Rect::new(x as i32 / 6 * 6, (sy as i32 - y as i32) / 6 * 6, 18, 6);
                    f.fill_rect(r.intersect(&f.bounds()), [255, 0, 0, 255]);
                }
                let mut out = Vec::new();
                if let Some((row, col)) = menu.take() {
                    r.invalidate_cells(col, row, 9, 4);
                }
                if rnd(4) == 0 {
                    menu = Some((1 + rnd(19), rnd(37)));
                }
                r.overlaid = menu.is_some();
                let s = r.render(&f, &[f.bounds()], &mut out);
                moved += (s.moved != 0) as u32;
                if let Some((row, col)) = menu {
                    overlay(&mut out, row, col, 9, 4);
                }
                vs.feed(&out);
                for (i, want) in f.pixels.chunks_exact(4).enumerate().step_by(7) {
                    let (x, fy) = (i as u32 % w, i as u32 / w);
                    let (col, row) = (x / 6, fy / 12 + 1);
                    if protocol == Blocks && fy % 12 < 6 {
                        continue; // the model terminal has no upper halves
                    }
                    let under = menu.is_some_and(|(r, c)| {
                        (r..r + 4).contains(&row) && (c..c + 9).contains(&col)
                    });
                    let want = if under { &[0, 200, 0, 255] } else { want };
                    let seen = vs.pixel(x as usize, fy as usize + 12);
                    assert_eq!(seen, want, "{protocol:?} {moves:?} {step}: {x},{fy}");
                }
                let (images, placements, _) = vs.kitty_counts();
                assert!(images <= MAX_IMAGES * r.tile_count(), "{images} images");
                assert!(placements <= r.strips.len(), "{placements} placements");
                assert_eq!(vs.pixel(3, 3)[3], 0, "above the page");
                assert_eq!(vs.pixel(3, 24 * 12 + 3)[3], 0, "below the page");
            }
            assert_eq!(moved > 30, moves != Moves::None, "{protocol:?}: {moved}");
        }
    }

    /// Scrolling sends the rows that come into view and little else.
    #[test]
    fn scrolling_sends_only_new_rows() {
        for (protocol, moves) in [
            (Protocol::Sixel, Moves::Lines),
            (Protocol::Iterm2, Moves::Lines),
            (Protocol::Kitty, Moves::Place),
        ] {
            let mut c = cfg(protocol, 10, 20);
            (c.rows, c.moves) = (30, moves);
            let (w, h) = c.viewport_px();
            let mut r = Renderer::new(c);
            let frame = |top: u32| {
                let mut f = Frame::filled(w, h, [255; 4]);
                for (i, px) in f.pixels.chunks_exact_mut(4).enumerate() {
                    let i = (i as u32 + top * w).wrapping_mul(0x9E37_79B1);
                    px[..3].copy_from_slice(&i.to_le_bytes()[1..]);
                }
                f
            };
            let all = r.render(
                &frame(0),
                &[Rect::new(0, 0, w as i32, h as i32)],
                &mut vec![],
            );
            let s = r.render(
                &frame(60),
                &[Rect::new(0, 0, w as i32, h as i32)],
                &mut vec![],
            );
            assert_eq!((all.moved, s.moved), (0, 3), "{protocol:?}");
            assert!(s.bytes < all.bytes / 7, "{} of {}", s.bytes, all.bytes);
        }
    }

    #[test]
    fn sixel_tiles_are_band_aligned() {
        for ch in 8..40 {
            let mut r = Renderer::new(cfg(Protocol::Sixel, 9, ch));
            let pieces = whole(&mut r);
            assert_eq!(pieces.len(), r.tile_count());
            for p in &pieces {
                assert_eq!(p.rows * ch % 6, 0, "cell_h {ch}: {p:?}");
                assert!(p.row + p.rows <= 12);
            }
            let last = pieces.last().unwrap();
            assert_eq!(last.row + last.rows, 12, "cell_h {ch}: down to the end");
        }
    }

    #[test]
    fn only_changed_tiles_are_redrawn() {
        for proto in [
            Protocol::Sixel,
            Protocol::Iterm2,
            Protocol::Kitty,
            Protocol::Blocks,
        ] {
            let c = cfg(proto, 10, 20);
            let (w, h) = c.viewport_px();
            let mut r = Renderer::new(c);
            let mut f = Frame::filled(w, h, [255, 255, 255, 255]);
            let mut out = Vec::new();
            let s = r.render(&f, &[f.bounds()], &mut out);
            assert_eq!(s.tiles_encoded, r.tile_count());
            out.clear();
            let s = r.render(&f, &[f.bounds()], &mut out);
            assert_eq!(
                s.tiles_encoded, 0,
                "{proto:?}: identical frame must not redraw"
            );
            f.fill_rect(Rect::new(15, 25, 3, 3), [0, 0, 255, 255]);
            let s = r.render(&f, &[Rect::new(15, 25, 3, 3)], &mut out);
            assert_eq!(s.tiles_encoded, 1, "{proto:?}");
            r.invalidate_cells(0, 1, 1, 1);
            out.clear();
            let s = r.render(&f, &[], &mut out);
            if proto == Protocol::Kitty {
                // the image survived; only its cells are erased again
                assert_eq!(
                    (s.tiles_encoded, s.tiles_restored),
                    (0, 1),
                    "{proto:?}: restored tile"
                );
                assert!(!out.windows(3).any(|w| w == b"\x1b_G"), "no pixels re-sent");
            } else {
                assert_eq!(s.tiles_encoded, 1, "{proto:?}: invalidated tile");
            }
        }
    }

    #[test]
    fn virtual_screen_shows_rendered_frame() {
        for (proto, placeholders) in [
            (Protocol::Sixel, false),
            (Protocol::Iterm2, false),
            (Protocol::Kitty, false),
            (Protocol::Kitty, true),
        ] {
            let mut c = cfg(proto, 10, 20);
            c.kitty_placeholders = placeholders;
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

    /// Draw an explicit-background text box over cells (like a menu).
    fn overlay(out: &mut Vec<u8>, row: u32, col: u32, w: u32, h: u32) {
        let style = crate::text::Style::new([0, 0, 0], [0, 200, 0]);
        for r in 0..h {
            crate::text::write_field(out, row + r, col, w, "menu", style);
        }
    }

    #[test]
    fn kitty_overlays_hide_tiles_and_closing_them_resends_nothing() {
        for placeholders in [false, true] {
            let mut c = cfg(Protocol::Kitty, 10, 20);
            c.kitty_placeholders = placeholders;
            let (w, h) = c.viewport_px();
            let mut r = Renderer::new(c);
            let f = Frame::filled(w, h, [200, 0, 0, 255]);
            let mut out = Vec::new();
            r.render(&f, &[f.bounds()], &mut out);
            let mut vs = VirtualScreen::new(40, 14, 10, 20);
            vs.feed(&out);
            assert_eq!(
                vs.pixel(55, 65),
                [200, 0, 0, 255],
                "placeholders={placeholders}: page visible"
            );
            // a menu over cells (5..9, 3..4): its background covers the page
            out.clear();
            overlay(&mut out, 3, 5, 4, 1);
            vs.feed(&out);
            assert_eq!(
                vs.pixel(55, 65),
                [0, 200, 0, 255],
                "placeholders={placeholders}: overlay on top"
            );
            assert!(vs.row_text(3).contains("menu"));
            // closing it: the shell invalidates the cells; nothing is re-sent
            r.invalidate_cells(5, 3, 4, 1);
            out.clear();
            let s = r.render(&f, &[], &mut out);
            assert_eq!(s.tiles_encoded, 0);
            assert!(s.tiles_restored >= 1);
            assert!(
                !out.windows(3).any(|w| w == b"\x1b_G"),
                "placeholders={placeholders}: no image data re-sent"
            );
            vs.feed(&out);
            assert_eq!(
                vs.pixel(55, 65),
                [200, 0, 0, 255],
                "placeholders={placeholders}: page visible again"
            );
            assert!(!vs.row_text(3).contains("menu"));
        }
    }

    /// The page stays visible right of a menu that covers part of a tile.
    #[test]
    fn placeholders_right_of_an_overlay_keep_their_image() {
        let mut c = cfg(Protocol::Kitty, 10, 20);
        c.kitty_placeholders = true;
        let (w, h) = c.viewport_px();
        let f = Frame::filled(w, h, [200, 0, 0, 255]);
        let mut out = Vec::new();
        Renderer::new(c).render(&f, &[f.bounds()], &mut out);
        overlay(&mut out, 3, 5, 4, 1);
        let mut vs = VirtualScreen::new(40, 14, 10, 20);
        vs.feed(&out);
        assert_eq!(vs.pixel(85, 65), [0, 200, 0, 255], "menu");
        assert_eq!(vs.pixel(95, 65), [200, 0, 0, 255], "right of it");
    }

    /// WezTerm keeps images in the cells text overwrites.
    #[test]
    fn covered_kitty_tiles_are_resent_where_text_destroys_them() {
        let mut c = cfg(Protocol::Kitty, 10, 20);
        c.kitty_keeps_covered = false;
        let (w, h) = c.viewport_px();
        let mut r = Renderer::new(c);
        let f = Frame::filled(w, h, [200, 0, 0, 255]);
        r.render(&f, &[f.bounds()], &mut Vec::new());
        r.invalidate_cells(5, 3, 4, 1);
        let s = r.render(&f, &[], &mut Vec::new());
        assert_eq!((s.tiles_encoded, s.tiles_restored), (1, 0));
    }

    /// Sixel and iTerm2 images go around tmux, to where its pane is.
    #[test]
    fn tmux_passthrough_places_images_at_the_pane() {
        for proto in [Protocol::Sixel, Protocol::Iterm2] {
            let mut c = cfg(proto, 10, 20);
            c.tmux = Some((3, 2));
            (c.cols, c.rows) = (12, 3);
            let (w, h) = c.viewport_px();
            let f = Frame::filled(w, h, [255, 0, 0, 255]);
            let mut out = Vec::new();
            Renderer::new(c).render(&f, &[f.bounds()], &mut out);
            assert!(out.starts_with(b"\x1b[0m\x1b[2;1H\x1b["), "cells blanked");
            // one tile: the rest is what the outer terminal gets
            let at = out.windows(7).position(|w| w == b"\x1bPtmux;").unwrap();
            let seen = crate::tmux::unwrap_all(&out[at..]);
            let mut vs = VirtualScreen::new(50, 20, 10, 20);
            vs.feed(&seen);
            // origin row 1 + pane row 2, pane column 3
            assert_eq!(vs.pixel(31, 61), [255, 0, 0, 255], "{proto:?}");
            assert_eq!(vs.pixel(29, 61)[3], 0, "{proto:?}: left of the pane");
            assert_eq!(vs.pixel(31, 59)[3], 0, "{proto:?}: above the viewport");
        }
    }

    #[test]
    fn kitty_teardown_removes_old_tiles() {
        for placeholders in [false, true] {
            let mut c = cfg(Protocol::Kitty, 10, 20);
            c.kitty_placeholders = placeholders;
            let (w, h) = c.viewport_px();
            let mut r = Renderer::new(c.clone());
            let f = Frame::filled(w, h, [10, 20, 30, 255]);
            let mut out = Vec::new();
            r.render(&f, &[f.bounds()], &mut out);
            let mut vs = VirtualScreen::new(40, 14, 10, 20);
            vs.feed(&out);
            let (images, ..) = vs.kitty_counts();
            assert_eq!(images, r.tile_count());
            // shrink the viewport: tear down the old renderer, clear, redraw
            out.clear();
            r.teardown(&mut out);
            out.extend_from_slice(b"\x1b[2J");
            c.cols = 20;
            c.rows = 5;
            let (w2, h2) = c.viewport_px();
            let mut r2 = Renderer::new(c);
            let f2 = Frame::filled(w2, h2, [10, 20, 30, 255]);
            r2.render(&f2, &[f2.bounds()], &mut out);
            vs.feed(&out);
            let (images, placements, virtuals) = vs.kitty_counts();
            assert_eq!(
                images,
                r2.tile_count(),
                "placeholders={placeholders}: old images freed"
            );
            assert_eq!(placements + virtuals, r2.tile_count());
            assert_eq!(
                vs.pixel(300, 50)[3],
                0,
                "placeholders={placeholders}: nothing left outside the new viewport"
            );
            assert_eq!(vs.pixel(50, 50), [10, 20, 30, 255]);
        }
    }
}
