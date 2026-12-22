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
//! a multiple of 6. The last row of tiles overlaps the one above it if it
//! must: Konsole rounds an image's height up to whole bands, and would
//! scroll the screen for one that reaches into the status line.
//!
//! With Kitty graphics the terminal keeps every tile as an image (one id
//! per tile slot) on a layer under text cells that have a background.
//! Text drawn over the viewport (menus, dialogs) therefore hides a tile
//! without destroying it, and [`Renderer::invalidate_cells`] only has to
//! erase those cells again ("restore") instead of re-sending pixels. In
//! placeholder mode (tmux) the tile *is* text, and restoring re-writes it.

use std::time::Instant;

use cs_api::{Frame, Rect};

use crate::blocks;
use crate::iterm2::Iterm2Encoder;
use crate::kitty::{self, KittyEncoder};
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
    /// Send image sequences through tmux's passthrough; the pane's top left
    /// cell in the outer terminal, where Sixel and iTerm2 images go.
    pub tmux: Option<(u32, u32)>,
    /// Kitty: virtual placements drawn with Unicode placeholder text.
    pub kitty_placeholders: bool,
    /// Kitty: images survive text drawn over them
    /// ([`crate::Caps::kitty_keeps_covered`]).
    pub kitty_keeps_covered: bool,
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
    /// Kitty tiles whose cells were restored without re-sending pixels.
    pub tiles_restored: usize,
    pub bytes: usize,
    pub micros: u128,
}

pub struct Renderer {
    cfg: RenderConfig,
    tiles: Vec<Tile>,
    tile_cols: u32,
    hashes: Vec<u64>,
    valid: Vec<bool>,
    /// Kitty: the image is intact but text was drawn over its cells.
    restore: Vec<bool>,
    sixel: SixelEncoder,
    iterm: Iterm2Encoder,
    kitty: KittyEncoder,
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
            let (row0, rows) = match cfg.protocol {
                Protocol::Sixel => {
                    let k = 6 / gcd(cfg.cell_h.max(1), 6);
                    let whole = rows.next_multiple_of(k).min(cfg.rows);
                    (row + rows - whole, whole)
                }
                _ => (row, rows),
            };
            let mut col = 0;
            while col < cfg.cols {
                let cols = tw.min(cfg.cols - col);
                tiles.push(Tile {
                    col,
                    row: row0,
                    cols,
                    rows,
                    px: Rect::new(
                        (col * cfg.cell_w) as i32,
                        (row0 * cfg.cell_h) as i32,
                        (cols * cfg.cell_w) as i32,
                        (rows * cfg.cell_h) as i32,
                    ),
                });
                col += cols;
            }
            row = row0 + rows;
        }
        let n = tiles.len();
        Renderer {
            sixel: SixelEncoder::new(cfg.color_registers.max(2), cfg.dither),
            iterm: Iterm2Encoder {
                level: 1,
                tmux: false, // the renderer wraps it with its position
            },
            kitty: KittyEncoder {
                level: 1,
                tmux: cfg.tmux.is_some(),
                placeholders: cfg.kitty_placeholders,
            },
            tile_cols: cfg.cols.div_ceil(tw.max(1)),
            cfg,
            tiles,
            hashes: vec![0; n],
            valid: vec![false; n],
            restore: vec![false; n],
        }
    }

    /// Escapes that remove this renderer's images from the terminal (Kitty
    /// keeps them until told otherwise). Call before replacing a renderer
    /// or switching protocols; nothing for the other protocols.
    pub fn teardown(&self, out: &mut Vec<u8>) {
        if self.cfg.protocol == Protocol::Kitty {
            self.kitty
                .teardown((0..self.tiles.len()).map(kitty::tile_id), out);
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
        self.tiles.len()
    }

    /// Forget what the terminal shows; everything is redrawn next frame.
    pub fn invalidate_all(&mut self) {
        self.valid.fill(false);
        self.restore.fill(false);
    }

    /// Absolute terminal cells were overwritten (e.g. by a text overlay).
    pub fn invalidate_cells(&mut self, col: u32, row: u32, cols: u32, rows: u32) {
        let r = Rect::new(col as i32, row as i32, cols as i32, rows as i32)
            .translate(-(self.cfg.origin_col as i32), -(self.cfg.origin_row as i32));
        let kept = self.cfg.protocol == Protocol::Kitty
            && (self.cfg.kitty_keeps_covered || self.cfg.kitty_placeholders);
        for (i, t) in self.tiles.iter().enumerate() {
            let tr = Rect::new(t.col as i32, t.row as i32, t.cols as i32, t.rows as i32);
            if tr.intersects(&r) {
                if kept && self.valid[i] {
                    self.restore[i] = true;
                } else {
                    self.valid[i] = false;
                }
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
        let mut stats = RenderStats {
            tiles_total: self.tiles.len(),
            ..Default::default()
        };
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
        let restores: Vec<usize> = (0..self.tiles.len())
            .filter(|&i| self.restore[i] && self.valid[i] && !changed.contains(&i))
            .collect();
        self.restore.fill(false);
        for &i in &restores {
            let t = &self.tiles[i];
            let (row, col) = (
                self.cfg.origin_row + t.row + 1,
                self.cfg.origin_col + t.col + 1,
            );
            let before = out.len();
            if self.kitty.placeholders {
                self.kitty
                    .placeholder_cells(kitty::tile_id(i), row, col, t.cols, t.rows, out);
            } else {
                erase_cells(out, row, col, t.cols, t.rows);
            }
            stats.bytes += out.len() - before;
        }
        stats.tiles_restored = restores.len();
        if changed.is_empty() {
            stats.micros = start.elapsed().as_micros();
            return stats;
        }
        let threads = if self.cfg.threads == 0 {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .min(8)
        } else {
            self.cfg.threads
        };
        let encode_one = |i: usize, scratch: &mut Scratch| -> Vec<u8> {
            let t = &self.tiles[i];
            let mut buf = Vec::new();
            let row = self.cfg.origin_row + t.row + 1;
            let col = self.cfg.origin_col + t.col + 1;
            match self.cfg.protocol {
                Protocol::Sixel | Protocol::Iterm2 => {
                    // tmux doesn't move the outer cursor for a passthrough:
                    // the position goes inside. Its own cells are blanked.
                    let (left, top) = self.cfg.tmux.unwrap_or_default();
                    let mut seq = format!("\x1b[{};{}H", top + row, left + col).into_bytes();
                    if self.cfg.protocol == Protocol::Sixel {
                        self.sixel.encode(frame, t.px, scratch, &mut seq);
                    } else {
                        self.iterm.encode(frame, t.px, t.cols, t.rows, &mut seq);
                    }
                    if self.cfg.tmux.is_some() {
                        erase_cells(&mut buf, row, col, t.cols, t.rows);
                        crate::tmux::wrap(&seq, &mut buf);
                    } else {
                        buf = seq;
                    }
                }
                Protocol::Kitty => {
                    let id = kitty::tile_id(i);
                    if self.kitty.placeholders {
                        self.kitty.encode(frame, t.px, t.cols, t.rows, id, &mut buf);
                        self.kitty
                            .placeholder_cells(id, row, col, t.cols, t.rows, &mut buf);
                    } else {
                        // cells with the default background show the image
                        erase_cells(&mut buf, row, col, t.cols, t.rows);
                        buf.extend_from_slice(format!("\x1b[{row};{col}H").as_bytes());
                        self.kitty.encode(frame, t.px, t.cols, t.rows, id, &mut buf);
                    }
                }
                Protocol::Blocks => {
                    blocks::encode(frame, t.px, t.cols, t.rows, row, col, &mut buf);
                }
            }
            buf
        };
        let parts: Vec<Vec<u8>> = if threads <= 1 || changed.len() < 4 {
            let mut scratch = Scratch::default();
            changed
                .iter()
                .map(|&i| encode_one(i, &mut scratch))
                .collect()
        } else {
            let chunk = changed.len().div_ceil(threads);
            std::thread::scope(|s| {
                let handles: Vec<_> = changed
                    .chunks(chunk)
                    .map(|ids| {
                        let encode_one = &encode_one;
                        s.spawn(move || {
                            let mut scratch = Scratch::default();
                            ids.iter()
                                .map(|&i| encode_one(i, &mut scratch))
                                .collect::<Vec<_>>()
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .flat_map(|h| h.join().expect("encoder thread panicked"))
                    .collect()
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
        Protocol::Iterm2 | Protocol::Kitty => ((256 / cw).max(4), (128 / ch).max(2)),
        Protocol::Blocks => (16, 4),
    }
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
        }
    }

    #[test]
    fn sixel_tiles_are_band_aligned() {
        for ch in 8..40 {
            let r = Renderer::new(cfg(Protocol::Sixel, 9, ch));
            for t in &r.tiles {
                assert_eq!(t.px.h % 6, 0, "cell_h {ch} tile {:?}", t.px);
                assert!(t.row + t.rows <= 12);
            }
            let last = r.tiles.last().unwrap();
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
