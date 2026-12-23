//! Terminal capability detection.
//!
//! We send a batch of queries followed by Primary Device Attributes (DA1).
//! Every terminal answers DA1, and terminals answer in order, so once the
//! DA1 reply arrives every other reply that is coming has arrived too.

use std::time::{Duration, Instant};

use crate::input::{Event, InputParser, Response};
use crate::render::Moves;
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
    /// Inside tmux: what it says about the attached client and our pane.
    pub tmux: TmuxInfo,
    pub answered: bool,
}

/// What tmux knows about its client's terminal and our pane.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TmuxInfo {
    /// `client_termname` and `client_termtype`, lowercased.
    pub client: String,
    /// `client_termfeatures` lists `sixel`.
    pub sixel: bool,
    /// `allow-passthrough` is on for our pane.
    pub passthrough: bool,
    /// The pane's top left cell in the outer terminal (0-based).
    pub origin: (u32, u32),
}

impl TmuxInfo {
    /// Ask the tmux server (None if it can't be reached).
    pub fn query() -> Option<TmuxInfo> {
        let format = "#{client_termname} #{client_termtype}|#{client_termfeatures}|\
                      #{allow-passthrough}|#{pane_left}|#{pane_top}|#{status}|#{status-position}";
        let mut args = vec!["display-message", "-p"];
        let pane = std::env::var("TMUX_PANE").unwrap_or_default();
        if !pane.is_empty() {
            args.extend(["-t", &pane]);
        }
        args.push(format);
        run_with_timeout("tmux", &args, Duration::from_millis(400)).map(|s| TmuxInfo::parse(&s))
    }

    fn parse(reply: &str) -> TmuxInfo {
        let s = reply.trim().to_lowercase();
        // from the right: the terminal's own name comes first
        let mut f = s.rsplitn(7, '|');
        let mut next = || f.next().unwrap_or("");
        let (position, status) = (next(), next());
        let status_rows = match status {
            "off" | "" => 0,
            n => n.parse().unwrap_or(1),
        };
        let top: u32 = next().parse().unwrap_or(0);
        let left: u32 = next().parse().unwrap_or(0);
        let passthrough = matches!(next(), "on" | "all");
        let sixel = next().split(',').any(|f| f == "sixel");
        TmuxInfo {
            client: next().to_string(),
            sixel,
            passthrough,
            origin: (left, top + if position == "top" { status_rows } else { 0 }),
        }
    }

    fn client_is(&self, names: &[&str]) -> bool {
        names.iter().any(|t| self.client.contains(t))
    }
}

impl Caps {
    /// Sixel images reach the terminal. tmux built with Sixel claims it in
    /// DA1 whatever terminal it runs in, keeps only a handful of images and
    /// drops them when text touches their lines, so there the images must
    /// go around it.
    pub fn sixel(&self) -> bool {
        if self.in_tmux {
            self.tmux.passthrough && self.tmux.sixel
        } else {
            // the first parameter is the conformance level, not a feature
            self.da1.iter().skip(1).any(|&p| p == 4)
        }
    }

    fn version_lower(&self) -> String {
        self.version.clone().unwrap_or_default().to_lowercase()
    }

    /// The terminal shows iTerm2 images. Its own name decides; environment
    /// variables, which programs started from it inherit, only count when
    /// it doesn't give one.
    pub fn iterm2(&self) -> bool {
        const NAMES: [&str; 3] = ["iterm2", "wezterm", "mintty"];
        if self.in_tmux {
            return self.tmux.passthrough && self.tmux.client_is(&NAMES);
        }
        match &self.version {
            Some(_) => NAMES.iter().any(|t| self.version_lower().contains(t)),
            None => self.iterm2_env,
        }
    }

    /// Kitty graphics can reach the terminal: the query was answered or,
    /// inside tmux (which keeps the query to itself), the attached client
    /// knows Unicode placeholders and passthrough is enabled. (WezTerm and
    /// Konsole have Kitty graphics but no placeholders.)
    pub fn kitty(&self) -> bool {
        if self.in_tmux {
            self.tmux.passthrough && self.tmux.client_is(&["kitty", "ghostty"])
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

    /// Text drawn over a Kitty image leaves it intact, as the protocol
    /// says. WezTerm keeps images in the text cells, so there (and in
    /// terminals we don't know) covered tiles are sent again.
    pub fn kitty_keeps_covered(&self) -> bool {
        self.in_tmux
            || ["kitty", "ghostty", "konsole"]
                .iter()
                .any(|t| self.version_lower().starts_with(t))
    }

    /// How to scroll the images on the screen. Lines take them along in
    /// iTerm2 and WezTerm, which keep them in the text cells, and were seen
    /// to in xterm. Konsole and kitty leave them behind, and foot (1.16)
    /// loses its place after a few scrolls.
    pub fn moves(&self, protocol: Protocol) -> Moves {
        let is = |names: &[&str]| names.iter().any(|t| self.version_lower().starts_with(t));
        match protocol {
            Protocol::Kitty if self.kitty_placeholders() => Moves::Lines,
            Protocol::Kitty if self.kitty_keeps_covered() => Moves::Place,
            Protocol::Blocks => Moves::Lines,
            // tmux doesn't move what went around it
            _ if self.in_tmux => Moves::None,
            Protocol::Iterm2 if is(&["iterm2", "wezterm"]) => Moves::Lines,
            Protocol::Sixel if is(&["xterm("]) => Moves::Lines,
            _ => Moves::None,
        }
    }

    /// Best protocol for this terminal: Kitty, then iTerm2, Sixel, blocks.
    /// iTerm2 also answers the Kitty query, but gets its own protocol.
    pub fn best_protocol(&self) -> Protocol {
        if self.kitty() && !self.version_lower().starts_with("iterm2") {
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
        caps.tmux = TmuxInfo::query().unwrap_or_default();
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
    let mut other = Vec::new();
    ask(tty, parser, timeout, &q, &mut caps, &mut other);
    // A terminal window opened from a tmux pane inherits $TMUX, and tmux at
    // the other end of an ssh connection doesn't set it here: the name the
    // terminal gives is the truth.
    if caps.version.is_some() {
        let named_tmux = caps.version_lower().starts_with("tmux");
        if caps.in_tmux && !named_tmux {
            caps.answered = false;
            ask(
                tty,
                parser,
                timeout,
                crate::kitty::QUERY,
                &mut caps,
                &mut other,
            );
        }
        caps.in_tmux = named_tmux;
    }
    (caps, other)
}

/// Queries whose answers change with the window or font size.
pub const SIZE_QUERY: &[u8] = b"\x1b[16t\x1b[14t\x1b[?2;1;0S";

/// Send `q` and DA1, and collect replies until DA1's (or the timeout).
fn ask(
    tty: &Tty,
    parser: &mut InputParser,
    timeout: Duration,
    q: &[u8],
    caps: &mut Caps,
    other: &mut Vec<Event>,
) {
    // DA1 — sentinel, always answered
    let _ = tty.write_all(&[q, b"\x1b[c"].concat());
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
                Event::Response(r) => apply(caps, r),
                e => other.push(e),
            }
        }
    }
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
        Response::Mode { mode: 1016, value } => caps.sgr_pixels = matches!(value, 1..=3),
        Response::Mode { mode: 2026, value } => caps.sync_output = matches!(value, 1..=3),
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
        caps.tmux.client = "xterm-kitty kitty 0.36.1".into();
        assert!(!caps.kitty(), "passthrough off");
        caps.tmux.passthrough = true;
        assert!(caps.kitty() && caps.kitty_placeholders());
        assert_eq!(caps.best_protocol(), Protocol::Kitty);
        caps.tmux.client = "xterm-256color ".into();
        assert!(!caps.kitty());
        // Kitty graphics without placeholders: its iTerm2 images instead
        caps.tmux.client = "xterm-256color wezterm 20240203".into();
        assert_eq!(caps.best_protocol(), Protocol::Iterm2);
    }

    /// Replies as tmux 3.4 gives them inside xterm, foot and kitty.
    #[test]
    fn tmux_info_and_sixel() {
        let xterm = TmuxInfo::parse(
            "xterm|XTerm(390)|256,bpaste,RGB,sixel,title|on|40|3|2|top\n"
                .replacen('|', " ", 1)
                .as_str(),
        );
        assert_eq!(xterm.client, "xterm xterm(390)");
        assert!(xterm.sixel && xterm.passthrough);
        assert_eq!(xterm.origin, (40, 5));
        let kitty = TmuxInfo::parse("xterm-kitty |bpaste,RGB|off|0|0|on|bottom");
        assert!(!kitty.sixel && !kitty.passthrough);
        assert_eq!(kitty.origin, (0, 0));
        assert_eq!(TmuxInfo::parse(""), TmuxInfo::default());
        // tmux says "Sixel" in DA1 for any client: only the client counts
        let mut caps = Caps {
            in_tmux: true,
            da1: vec![1, 2, 4],
            iterm2_env: true,
            tmux: kitty,
            ..Caps::default()
        };
        assert_eq!(caps.best_protocol(), Protocol::Blocks);
        caps.tmux = xterm;
        assert_eq!(caps.best_protocol(), Protocol::Sixel);
        caps.tmux.passthrough = false;
        assert_eq!(caps.best_protocol(), Protocol::Blocks);
    }

    #[test]
    fn the_terminals_name_beats_inherited_variables() {
        // xterm started from a WezTerm window
        let mut caps = Caps {
            iterm2_env: true,
            da1: vec![63, 1, 2, 4],
            version: Some("XTerm(390)".into()),
            ..Caps::default()
        };
        assert_eq!(caps.best_protocol(), Protocol::Sixel);
        caps.version = None;
        assert_eq!(caps.best_protocol(), Protocol::Iterm2);
        // iTerm2 3.7 answers the Kitty query too
        caps.version = Some("iTerm2 3.7.7".into());
        caps.kitty_graphics = true;
        assert_eq!(caps.best_protocol(), Protocol::Iterm2);
        // a VT132 (conformance level 4) has no Sixel
        let vt132 = Caps {
            da1: vec![4, 6],
            ..Caps::default()
        };
        assert_eq!(vt132.best_protocol(), Protocol::Blocks);
        // which terminals keep a Kitty image under text
        for (v, keeps) in [("kitty(0.32.2)", true), ("WezTerm 2024", false)] {
            caps.version = Some(v.into());
            assert_eq!(caps.kitty_keeps_covered(), keeps, "{v}");
        }
        // which ones take images along when lines scroll
        for (v, p, how) in [
            ("XTerm(390)", Protocol::Sixel, Moves::Lines),
            ("foot(1.16.2)", Protocol::Sixel, Moves::None),
            ("Konsole 23.8", Protocol::Sixel, Moves::None),
            ("Konsole 23.8", Protocol::Kitty, Moves::Place),
            ("WezTerm 2024", Protocol::Kitty, Moves::None),
            ("WezTerm 2024", Protocol::Iterm2, Moves::Lines),
            ("mintty 3.7", Protocol::Iterm2, Moves::None),
        ] {
            caps.version = Some(v.into());
            assert_eq!(caps.moves(p), how, "{v}");
        }
    }
}
