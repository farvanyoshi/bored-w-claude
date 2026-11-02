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
    /// Kitty graphics protocol (kitty, Ghostty, WezTerm, Konsole; tmux via
    /// Unicode placeholders).
    Kitty,
    Sixel,
    Iterm2,
    /// Unicode upper-half blocks with 24-bit colors (2 pixels per cell).
    Blocks,
}

impl Protocol {
    pub fn parse(s: &str) -> Option<Protocol> {
        match s {
            "kitty" => Some(Protocol::Kitty),
            "sixel" => Some(Protocol::Sixel),
            "iterm2" | "iterm" => Some(Protocol::Iterm2),
            "blocks" | "text" | "halfblocks" => Some(Protocol::Blocks),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Protocol::Kitty => "kitty",
            Protocol::Sixel => "sixel",
            Protocol::Iterm2 => "iterm2",
            Protocol::Blocks => "blocks",
        }
    }
    /// All protocols, for help texts.
    pub const ALL: [Protocol; 4] = [
        Protocol::Kitty,
        Protocol::Sixel,
        Protocol::Iterm2,
        Protocol::Blocks,
    ];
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
    /// The terminal answered the Kitty graphics query with OK.
    pub kitty_graphics: bool,
    pub in_tmux: bool,
    /// Inside tmux: the attached client's terminal (`client_termname` and
    /// `client_termtype`, lowercased) …
    pub tmux_client: String,
    /// … and whether `allow-passthrough` is on for us.
    pub tmux_passthrough: bool,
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

    /// Kitty graphics can reach the terminal: the query was answered or,
    /// inside tmux (which keeps the query to itself), the attached client
    /// is a Kitty-protocol terminal and passthrough is enabled.
    pub fn kitty(&self) -> bool {
        if self.in_tmux {
            self.tmux_passthrough
                && ["kitty", "ghostty", "wezterm"]
                    .iter()
                    .any(|t| self.tmux_client.contains(t))
        } else {
            self.kitty_graphics
        }
    }

    /// Kitty images must use Unicode placeholders (inside tmux, or forced
    /// with `CELLSURF_KITTY_PLACEHOLDERS=1`).
    pub fn kitty_placeholders(&self) -> bool {
        self.in_tmux
            || std::env::var("CELLSURF_KITTY_PLACEHOLDERS")
                .map(|v| v == "1")
                .unwrap_or(false)
    }

    /// Best protocol for this terminal: Kitty, then iTerm2, Sixel, blocks.
    pub fn best_protocol(&self) -> Protocol {
        if self.kitty() {
            Protocol::Kitty
        } else if self.iterm2() {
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
            return Some((
                ws.xpixel as u32 / ws.cols as u32,
                ws.ypixel as u32 / ws.rows as u32,
            ));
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
    if caps.in_tmux {
        if let Some(s) = run_with_timeout(
            "tmux",
            &[
                "display-message",
                "-p",
                "#{client_termname}|#{client_termtype}|#{allow-passthrough}",
            ],
            Duration::from_millis(400),
        ) {
            let s = s.trim().to_lowercase();
            let mut parts = s.rsplitn(2, '|');
            let passthrough = parts.next().unwrap_or("");
            caps.tmux_client = parts.next().unwrap_or("").to_string();
            caps.tmux_passthrough = matches!(passthrough, "on" | "all");
        }
    }
}

/// Run a command and return its stdout, or None on error or timeout.
fn run_with_timeout(cmd: &str, args: &[&str], timeout: Duration) -> Option<String> {
    use std::process::{Command, Stdio};
    let mut child = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let mut out = String::new();
                std::io::Read::read_to_string(child.stdout.as_mut()?, &mut out).ok()?;
                return Some(out);
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Send the probe queries and collect replies (blocks up to `timeout`).
/// Unrelated input that arrives meanwhile (keys, mouse) is returned too.
pub fn probe(tty: &Tty, parser: &mut InputParser, timeout: Duration) -> (Caps, Vec<Event>) {
    let mut caps = Caps {
        winsize: tty.size(),
        ..Caps::default()
    };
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
    if !caps.in_tmux {
        q.extend_from_slice(crate::kitty::QUERY); // Kitty graphics? (APC, ignored elsewhere)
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
        Response::ITermCellSize {
            width,
            height,
            scale,
        } => caps.iterm_cell = Some((width, height, scale)),
        Response::Graphics {
            item: 1,
            status: 0,
            values,
        } => caps.color_registers = values.first().copied(),
        Response::Graphics {
            item: 2,
            status: 0,
            values,
        } if values.len() >= 2 => caps.sixel_max = Some((values[0], values[1])),
        Response::Mode { mode: 1016, value } => caps.sgr_pixels = matches!(value, 1 | 2 | 3),
        Response::Mode { mode: 2026, value } => caps.sync_output = matches!(value, 1 | 2 | 3),
        Response::KittyGraphics { id: 31, message } => caps.kitty_graphics = message == "OK",
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn xterm_like_replies() {
        let mut caps = Caps {
            winsize: WinSize {
                rows: 24,
                cols: 80,
                xpixel: 804,
                ypixel: 484,
            },
            ..Caps::default()
        };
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

    #[test]
    fn kitty_like_replies() {
        let mut caps = Caps {
            winsize: WinSize {
                rows: 24,
                cols: 80,
                xpixel: 0,
                ypixel: 0,
            },
            ..Caps::default()
        };
        let mut p = InputParser::new();
        for ev in p.feed(
            b"\x1bP>|kitty(0.36.1)\x1b\\\x1b_Gi=31;OK\x1b\\\x1b[6;20;10t\x1b[?1016;2$y\x1b[?62;22c",
        ) {
            if let Event::Response(r) = ev {
                apply(&mut caps, r);
            }
        }
        assert!(caps.answered && caps.kitty_graphics && !caps.sixel());
        assert_eq!(caps.best_protocol(), Protocol::Kitty);
        assert_eq!(caps.cell_size(), Some((10, 20)));
        // an error reply (or none at all) means no Kitty graphics
        let mut caps2 = Caps::default();
        for ev in p.feed(b"\x1b_Gi=31;ENOTSUPPORTED:no\x1b\\\x1b[?62;4c") {
            if let Event::Response(r) = ev {
                apply(&mut caps2, r);
            }
        }
        assert!(!caps2.kitty_graphics);
        assert_eq!(caps2.best_protocol(), Protocol::Sixel);
    }

    #[test]
    fn kitty_inside_tmux_needs_capable_client_and_passthrough() {
        let mut caps = Caps {
            in_tmux: true,
            kitty_graphics: true,
            ..Caps::default()
        };
        assert!(
            !caps.kitty(),
            "the query never reaches the outer terminal inside tmux"
        );
        caps.tmux_client = "xterm-kitty|kitty 0.36.1".into();
        assert!(!caps.kitty(), "passthrough off");
        caps.tmux_passthrough = true;
        assert!(caps.kitty() && caps.kitty_placeholders());
        assert_eq!(caps.best_protocol(), Protocol::Kitty);
        caps.tmux_client = "xterm-256color|".into();
        assert!(!caps.kitty());
    }
}
