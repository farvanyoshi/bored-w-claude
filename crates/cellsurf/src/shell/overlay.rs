//! Text overlays drawn over the graphics viewport: hint labels, menus,
//! dialogs, the JS console, help and URL suggestions. An overlay is a box
//! of styled text lines at absolute terminal cells.

use cs_term::text::{self, Style};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct CellRect {
    pub col: u32,
    pub row: u32,
    pub w: u32,
    pub h: u32,
}

impl CellRect {
    pub fn contains(&self, col: u32, row: u32) -> bool {
        col >= self.col && row >= self.row && col < self.col + self.w && row < self.row + self.h
    }
}

/// What clicking a line of an overlay does.
#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    None,
    MenuItem(usize),
    DialogOk,
    DialogCancel,
    DialogMute,
    Suggestion(usize),
    Close,
}

#[derive(Clone, Debug)]
pub struct Line {
    pub spans: Vec<(String, Style)>,
    pub fill: Style,
    pub hit: Hit,
}

impl Line {
    pub fn plain(s: impl Into<String>, style: Style) -> Line {
        Line {
            spans: vec![(s.into(), style)],
            fill: style,
            hit: Hit::None,
        }
    }
    pub fn with_hit(mut self, hit: Hit) -> Line {
        self.hit = hit;
        self
    }
}

#[derive(Clone, Debug)]
pub struct Overlay {
    pub rect: CellRect,
    pub lines: Vec<Line>,
}

impl Overlay {
    pub fn draw(&self, out: &mut Vec<u8>) {
        for (i, line) in self.lines.iter().enumerate().take(self.rect.h as usize) {
            let spans: Vec<(&str, Style)> =
                line.spans.iter().map(|(s, st)| (s.as_str(), *st)).collect();
            text::write_spans(
                out,
                self.rect.row + i as u32,
                self.rect.col,
                self.rect.w,
                &spans,
                line.fill,
            );
        }
    }

    /// Which line (if any) is under the cell.
    pub fn hit(&self, col: u32, row: u32) -> Option<&Hit> {
        if !self.rect.contains(col, row) {
            return None;
        }
        self.lines
            .get((row - self.rect.row) as usize)
            .map(|l| &l.hit)
    }
}

pub mod theme {
    use cs_term::text::Style;
    pub const BAR: Style = Style {
        fg: Some([20, 20, 20]),
        bg: Some([214, 214, 214]),
        bold: false,
        underline: false,
        reverse: false,
    };
    pub const TAB: Style = Style {
        fg: Some([40, 40, 40]),
        bg: Some([190, 190, 190]),
        bold: false,
        underline: false,
        reverse: false,
    };
    pub const TAB_ACTIVE: Style = Style {
        fg: Some([255, 255, 255]),
        bg: Some([45, 85, 160]),
        bold: true,
        underline: false,
        reverse: false,
    };
    pub const BUTTON: Style = Style {
        fg: Some([20, 20, 20]),
        bg: Some([214, 214, 214]),
        bold: true,
        underline: false,
        reverse: false,
    };
    pub const BUTTON_OFF: Style = Style {
        fg: Some([150, 150, 150]),
        bg: Some([214, 214, 214]),
        bold: false,
        underline: false,
        reverse: false,
    };
    pub const URL: Style = Style {
        fg: Some([0, 0, 0]),
        bg: Some([250, 250, 250]),
        bold: false,
        underline: false,
        reverse: false,
    };
    pub const URL_EDIT: Style = Style {
        fg: Some([0, 0, 0]),
        bg: Some([255, 255, 225]),
        bold: false,
        underline: false,
        reverse: false,
    };
    pub const CARET: Style = Style {
        fg: Some([255, 255, 255]),
        bg: Some([0, 0, 0]),
        bold: false,
        underline: false,
        reverse: false,
    };
    pub const STATUS: Style = Style {
        fg: Some([230, 230, 230]),
        bg: Some([40, 44, 52]),
        bold: false,
        underline: false,
        reverse: false,
    };
    pub const MODE_NORMAL: Style = Style {
        fg: Some([0, 0, 0]),
        bg: Some([140, 200, 120]),
        bold: true,
        underline: false,
        reverse: false,
    };
    pub const MODE_INSERT: Style = Style {
        fg: Some([0, 0, 0]),
        bg: Some([240, 190, 80]),
        bold: true,
        underline: false,
        reverse: false,
    };
    pub const MODE_OTHER: Style = Style {
        fg: Some([0, 0, 0]),
        bg: Some([120, 170, 240]),
        bold: true,
        underline: false,
        reverse: false,
    };
    pub const ERROR: Style = Style {
        fg: Some([255, 140, 140]),
        bg: Some([40, 44, 52]),
        bold: true,
        underline: false,
        reverse: false,
    };
    pub const HINT: Style = Style {
        fg: Some([0, 0, 0]),
        bg: Some([255, 215, 0]),
        bold: true,
        underline: false,
        reverse: false,
    };
    pub const HINT_TYPED: Style = Style {
        fg: Some([150, 110, 0]),
        bg: Some([255, 215, 0]),
        bold: true,
        underline: false,
        reverse: false,
    };
    pub const MENU: Style = Style {
        fg: Some([20, 20, 20]),
        bg: Some([245, 245, 245]),
        bold: false,
        underline: false,
        reverse: false,
    };
    pub const MENU_SEL: Style = Style {
        fg: Some([255, 255, 255]),
        bg: Some([45, 85, 160]),
        bold: false,
        underline: false,
        reverse: false,
    };
    pub const MENU_TITLE: Style = Style {
        fg: Some([255, 255, 255]),
        bg: Some([70, 70, 70]),
        bold: true,
        underline: false,
        reverse: false,
    };
    pub const MENU_DIM: Style = Style {
        fg: Some([120, 120, 120]),
        bg: Some([245, 245, 245]),
        bold: false,
        underline: false,
        reverse: false,
    };
    pub const CONSOLE: Style = Style {
        fg: Some([220, 220, 220]),
        bg: Some([24, 24, 28]),
        bold: false,
        underline: false,
        reverse: false,
    };
    pub const CONSOLE_WARN: Style = Style {
        fg: Some([250, 210, 110]),
        bg: Some([24, 24, 28]),
        bold: false,
        underline: false,
        reverse: false,
    };
    pub const CONSOLE_ERR: Style = Style {
        fg: Some([255, 130, 130]),
        bg: Some([24, 24, 28]),
        bold: false,
        underline: false,
        reverse: false,
    };
    pub const CONSOLE_RES: Style = Style {
        fg: Some([140, 200, 255]),
        bg: Some([24, 24, 28]),
        bold: false,
        underline: false,
        reverse: false,
    };
    pub const CONSOLE_IN: Style = Style {
        fg: Some([255, 255, 255]),
        bg: Some([45, 45, 55]),
        bold: false,
        underline: false,
        reverse: false,
    };
}
