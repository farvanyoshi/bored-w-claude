//! Terminal capability detection.
//!
//! We send a batch of queries followed by Primary Device Attributes (DA1).
//! Every terminal answers DA1, and terminals answer in order, so once the
//! DA1 reply arrives every other reply that is coming has arrived too.

use std::time::{Duration, Instant};

use crate::input::{Event, InputParser, Response};
use crate::tty::{Tty, WinSize};

/// How page pixels are sent to the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    Sixel,
    Iterm2,
    /// Unicode upper-half blocks with 24-bit colors (2 pixels per cell).
    Blocks,
}

impl Protocol {
    pub fn parse(s: &str) -> Option<Protocol> {
        match s {
            "sixel" => Some(Protocol::Sixel),
            "iterm2" | "iterm" => Some(Protocol::Iterm2),
            "blocks" | "text" | "halfblocks" => Some(Protocol::Blocks),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Protocol::Sixel => "sixel",
            Protocol::Iterm2 => "iterm2",
            Protocol::Blocks => "blocks",
        }
    }
}

/// What we learned about the terminal.
#[derive(Clone, Debug, Default)]
pub struct Caps {
    pub da1: Vec<u32>,
    pub version: Option<String>,
    pub winsize: WinSize,
    pub cell_px_reply: Option<(u32, u32)>,
    pub window_px_reply: Option<(u32, u32)>,
    pub iterm_cell: Option<(f32, f32, f32)>,
    pub color_registers: Option<u32>,
    pub sixel_max: Option<(u32, u32)>,
    pub sgr_pixels: bool,
    pub sync_output: bool,
    /// Environment suggests an iTerm2-protocol terminal.
    pub iterm2_env: bool,
    pub in_tmux: bool,
    pub answered: bool,
}

impl Caps {
    pub fn sixel(&self) -> bool {
        self.da1.contains(&4)
    }

    fn version_lower(&self) -> String {
        self.version.clone().unwrap_or_default().to_lowercase()
    }

    pub fn iterm2(&self) -> bool {
        let v = self.version_lower();
        self.iterm2_env || v.contains("iterm2") || v.contains("wezterm") || v.contains("mintty")
    }

    /// Best protocol for this terminal.
    pub fn best_protocol(&self) -> Protocol {
        if self.iterm2() {
            Protocol::Iterm2
        } else if self.sixel() {
            Protocol::Sixel
        } else {
            Protocol::Blocks
        }
    }

    /// Cell size in device pixels, from the most trustworthy source.
    pub fn cell_size(&self) -> Option<(u32, u32)> {
        if let Some((w, h)) = self.cell_px_reply.filter(|&(w, h)| w > 0 && h > 0) {
            return Some((w, h));
        }
        let ws = self.winsize;
        if ws.xpixel > 0 && ws.ypixel > 0 && ws.cols > 0 && ws.rows > 0 {
            return Some((ws.xpixel as u32 / ws.cols as u32, ws.ypixel as u32 / ws.rows as u32));
        }
        if let Some((w, h)) = self.window_px_reply.filter(|&(w, h)| w > 0 && h > 0) {
            if ws.cols > 0 && ws.rows > 0 {
                return Some((w / ws.cols as u32, h / ws.rows as u32));
            }
        }
        if let Some((w, h, scale)) = self.iterm_cell {
            return Some(((w * scale).round() as u32, (h * scale).round() as u32));
        }
        if let Some((w, h)) = self.sixel_max {
            // xterm reports the text area size as the maximum geometry
            if ws.cols > 0 && ws.rows > 0 && w >= ws.cols as u32 && h >= ws.rows as u32 {
                let (cw, ch) = (w / ws.cols as u32, h / ws.rows as u32);
                if (4..=64).contains(&cw) && (8..=128).contains(&ch) {
                    return Some((cw, ch));
                }
            }
        }
        None
    }
}

/// Read terminal-identifying environment variables.
pub fn env_hints(caps: &mut Caps) {
    let get = |k: &str| std::env::var(k).unwrap_or_default();
    let tp = get("TERM_PROGRAM");
    caps.iterm2_env = matches!(tp.as_str(), "iTerm.app" | "WezTerm" | "mintty")
        || get("LC_TERMINAL") == "iTerm2"
        || !get("WEZTERM_EXECUTABLE").is_empty();
    caps.in_tmux = !get("TMUX").is_empty();
}

/// Send the probe queries and collect replies (blocks up to `timeout`).
/// Unrelated input that arrives meanwhile (keys, mouse) is returned too.
pub fn probe(tty: &Tty, parser: &mut InputParser, timeout: Duration) -> (Caps, Vec<Event>) {
    let mut caps = Caps { winsize: tty.size(), ..Caps::default() };
    env_hints(&mut caps);
    let mut q: Vec<u8> = Vec::new();
    q.extend_from_slice(b"\x1b[>q"); // XTVERSION
    q.extend_from_slice(b"\x1b[16t"); // cell size in pixels
    q.extend_from_slice(b"\x1b[14t"); // text area in pixels
    q.extend_from_slice(b"\x1b[?1;1;0S"); // number of color registers
    q.extend_from_slice(b"\x1b[?2;1;0S"); // max sixel geometry
    q.extend_from_slice(b"\x1b[?1016$p"); // SGR-Pixels mouse mode supported?
    q.extend_from_slice(b"\x1b[?2026$p"); // synchronized output supported?
    if caps.iterm2_env {
        q.extend_from_slice(b"\x1b]1337;ReportCellSize\x07");
    }
    q.extend_from_slice(b"\x1b[c"); // DA1 — sentinel, always answered
    let _ = tty.write_all(&q);

    let mut other = Vec::new();
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::new();
    while !caps.answered {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        if !tty.wait_readable(Some(deadline - now)) {
            continue;
        }
        buf.clear();
        if tty.read_available(&mut buf).is_err() {
            break;
        }
        for ev in parser.feed(&buf) {
            match ev {
                Event::Response(r) => apply(&mut caps, r),
                e => other.push(e),
            }
        }
    }
    (caps, other)
}

/// Fold one reply into the capabilities.
pub fn apply(caps: &mut Caps, r: Response) {
    match r {
        Response::DeviceAttributes(v) => {
            caps.da1 = v;
            caps.answered = true;
        }
        Response::Version(v) => caps.version = Some(v),
        Response::CellSizePx { width, height } => caps.cell_px_reply = Some((width, height)),
        Response::WindowSizePx { width, height } => caps.window_px_reply = Some((width, height)),
        Response::ITermCellSize { width, height, scale } => caps.iterm_cell = Some((width, height, scale)),
        Response::Graphics { item: 1, status: 0, values } => caps.color_registers = values.first().copied(),
        Response::Graphics { item: 2, status: 0, values } if values.len() >= 2 => {
            caps.sixel_max = Some((values[0], values[1]))
        }
        Response::Mode { mode: 1016, value } => caps.sgr_pixels = matches!(value, 1 | 2 | 3),
        Response::Mode { mode: 2026, value } => caps.sync_output = matches!(value, 1 | 2 | 3),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn xterm_like_replies() {
        let mut caps = Caps { winsize: WinSize { rows: 24, cols: 80, xpixel: 804, ypixel: 484 }, ..Caps::default() };
        let mut p = InputParser::new();
        for ev in p.feed(b"\x1bP>|XTerm(390)\x1b\\\x1b[?1;0;256S\x1b[?2;0;800;480S\x1b[?1016;2$y\x1b[?2026;0$y\x1b[?63;1;2;4;6;9c") {
            if let Event::Response(r) = ev {
                apply(&mut caps, r);
            }
        }
        assert!(caps.answered && caps.sixel() && caps.sgr_pixels && !caps.sync_output);
        assert_eq!(caps.color_registers, Some(256));
        assert_eq!(caps.cell_size(), Some((10, 20)));
        assert_eq!(caps.best_protocol(), Protocol::Sixel);
        caps.winsize.xpixel = 0;
        assert_eq!(caps.cell_size(), Some((10, 20))); // from XTSMGRAPHICS geometry
    }
}
