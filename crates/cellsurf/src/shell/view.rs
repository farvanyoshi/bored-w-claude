//! How the page gets to the terminal: as images, or as characters when
//! there is no graphics protocol.

use cs_api::{Rect, Tab, TextCells};
use cs_term::color::ColorDepth;
use cs_term::probe::Protocol;
use cs_term::render::{RenderConfig, RenderStats, Renderer};
use cs_term::textmode::TextRenderer;

pub enum PageView {
    Images(Renderer),
    Text(TextRenderer, TextCells),
}

impl PageView {
    pub fn new(cfg: RenderConfig, depth: ColorDepth) -> PageView {
        if cfg.protocol == Protocol::Blocks {
            let cells = TextRenderer::cells(&cfg);
            PageView::Text(TextRenderer::new(cfg, depth), cells)
        } else {
            PageView::Images(Renderer::new(cfg))
        }
    }

    /// The grid tabs lay their text out on, in text mode.
    pub fn text_cells(&self) -> Option<TextCells> {
        match self {
            PageView::Images(_) => None,
            PageView::Text(_, cells) => Some(*cells),
        }
    }

    /// Where the page is told the mouse is, for a pointer at viewport pixel
    /// (`x`, `y`): see [`TextRenderer::page_point`].
    pub fn mouse(&self, x: f32, y: f32) -> (f32, f32) {
        match self {
            PageView::Images(_) => (x, y),
            PageView::Text(r, _) => r.page_point(x, y),
        }
    }

    /// See [`Renderer::teardown_bytes`].
    pub fn teardown_bytes(&self) -> Vec<u8> {
        match self {
            PageView::Images(r) => r.teardown_bytes(),
            PageView::Text(..) => Vec::new(),
        }
    }

    pub fn invalidate_all(&mut self) {
        match self {
            PageView::Images(r) => r.invalidate_all(),
            PageView::Text(r, _) => r.invalidate_all(),
        }
    }

    pub fn invalidate_cells(&mut self, col: u32, row: u32, cols: u32, rows: u32) {
        match self {
            PageView::Images(r) => r.invalidate_cells(col, row, cols, rows),
            PageView::Text(r, _) => r.invalidate_cells(col, row, cols, rows),
        }
    }

    /// Say if anything is drawn over the page: see [`Renderer::overlaid`].
    pub fn set_overlaid(&mut self, yes: bool) {
        match self {
            PageView::Images(r) => r.overlaid = yes,
            PageView::Text(r, _) => r.overlaid = yes,
        }
    }

    pub fn render(&mut self, tab: &dyn Tab, damage: &[Rect], out: &mut Vec<u8>) -> RenderStats {
        let frame = tab.frame();
        match self {
            PageView::Images(r) => r.render(&frame, damage, out),
            PageView::Text(r, _) => r.render(&frame, &tab.text_runs(), damage, out),
        }
    }
}
