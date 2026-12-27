//! A terminal session: owns the tty, knows the terminal's capabilities and
//! geometry, and turns raw input into higher-level events.

use std::collections::VecDeque;
use std::io;
use std::time::{Duration, Instant};

use cs_term::input::{Event, InputParser, Response};
use cs_term::mouse::TermMouse;
use cs_term::probe::{self, Caps, Protocol, TmuxInfo};
use cs_term::render::RenderConfig;
use cs_term::tty::{self, SignalPipe, Tty};

/// Things the main loop reacts to.
#[derive(Debug)]
pub enum SessionEvent {
    Input(Event),
    Resized,
    Terminate,
    /// Woken by another thread (engine work available).
    Wake,
}

pub struct SessionOptions {
    pub protocol: Option<Protocol>,
    pub cell_size: Option<(u32, u32)>,
    pub dither: bool,
    /// None: when the terminal is on another computer ([`over_ssh`]).
    pub low_data: Option<bool>,
}

/// Is the terminal on another computer?
pub fn over_ssh() -> bool {
    ["SSH_TTY", "SSH_CONNECTION"]
        .iter()
        .any(|v| std::env::var_os(v).is_some_and(|v| !v.is_empty()))
}

/// Low-data mode: how much may be on its way to the terminal, in bytes,
/// before the next frame waits.
const IN_FLIGHT: usize = 32 << 10;

/// After this long without an answer, stop waiting for it. (Less through
/// tmux, which drops what a window that is not in view sends on.)
const PATIENCE: Duration = Duration::from_secs(15);
const PATIENCE_TMUX: Duration = Duration::from_secs(5);

/// Frames on their way to the terminal. SSH takes megabytes ahead of what
/// the link carries, which puts the screen many seconds behind the keys; so
/// each frame ends with a status query, and the answers say how far the
/// terminal got.
#[derive(Default)]
struct Pace {
    /// Sizes of the frames not yet answered.
    sent: VecDeque<usize>,
    /// The terminal has answered at all (else nothing waits).
    answers: bool,
    /// When the oldest of them was last known to be on its way.
    since: Option<Instant>,
}

impl Pace {
    fn wrote(&mut self, bytes: usize) {
        if self.sent.is_empty() {
            self.since = Some(Instant::now());
        }
        self.sent.push_back(bytes);
        if !self.answers && self.sent.len() > 64 {
            self.sent.pop_front();
        }
    }

    fn answered(&mut self) {
        self.answers = true;
        self.sent.pop_front();
        self.since = Some(Instant::now());
    }

    fn behind(&mut self, patience: Duration) -> bool {
        if self.since.is_some_and(|t| t.elapsed() > patience) {
            self.sent.clear();
        }
        self.answers && self.sent.iter().sum::<usize>() > IN_FLIGHT
    }
}

pub struct Session {
    pub tty: Tty,
    pub parser: InputParser,
    pub caps: Caps,
    pub protocol: Protocol,
    pub cell_w: u32,
    pub cell_h: u32,
    pub cols: u32,
    pub rows: u32,
    pub pixel_mouse: bool,
    /// The terminal's real cell size, which pixel mouse reports count in
    /// (`--cell` changes only what is drawn).
    mouse_cell: (u32, u32),
    /// The cell size before a resize, until the terminal tells the new one.
    last_cell: Option<(u32, u32)>,
    /// No protocol was asked for: follow what the terminal says.
    auto_protocol: bool,
    pub dither: bool,
    pub low_data: bool,
    pace: Pace,
    sig: SignalPipe,
    pending_since: Option<Instant>,
    forced_cell: Option<(u32, u32)>,
    early_events: Vec<Event>,
}

const ESC_TIMEOUT: Duration = Duration::from_millis(30);

impl Session {
    pub fn start(opts: SessionOptions) -> io::Result<Session> {
        tty::install_panic_hook();
        // panics inside page scripts and on the network and decoder
        // threads are caught by the native engine: the terminal stays as is
        tty::set_contained_panic_check(cs_native::panic_is_contained);
        let sig = tty::install_signal_pipe()?;
        let mut t = Tty::open()?;
        t.enable_raw(&leave_sequence(false))?;
        let mut parser = InputParser::new();
        let (caps, early) = probe::probe(&t, &mut parser, Duration::from_millis(700));
        let protocol = opts.protocol.unwrap_or_else(|| caps.best_protocol());
        // pixel reports are no use without knowing how big a cell is
        let pixel_mouse = caps.sgr_pixels && caps.cell_size().is_some();
        t.set_leave_sequence(&leave_sequence(pixel_mouse));
        let mut s = Session {
            tty: t,
            parser,
            caps,
            protocol,
            cell_w: 10,
            cell_h: 20,
            cols: 80,
            rows: 24,
            pixel_mouse,
            mouse_cell: (1, 1),
            last_cell: None,
            auto_protocol: opts.protocol.is_none(),
            dither: opts.dither,
            low_data: opts.low_data.unwrap_or_else(over_ssh),
            pace: Pace::default(),
            sig,
            pending_since: None,
            forced_cell: opts.cell_size,
            early_events: early,
        };
        s.update_geometry();
        s.write(&enter_sequence(s.pixel_mouse));
        Ok(s)
    }

    /// Give the terminal back, for another program to use
    /// ([`Session::resume`] takes it again). `teardown` as for
    /// [`Session::set_graphics_teardown`].
    pub fn suspend(&mut self, teardown: &[u8]) {
        self.set_graphics_teardown(teardown);
        self.finish();
    }

    pub fn resume(&mut self) -> io::Result<()> {
        self.tty.enable_raw(&leave_sequence(self.pixel_mouse))?;
        self.write(&enter_sequence(self.pixel_mouse));
        self.pace.sent.clear();
        // the window may have changed meanwhile
        self.on_winch();
        Ok(())
    }

    /// The window or its font changed size: use the new cell count now, and
    /// ask for the cell size, whose answer arrives as input. Until then the
    /// old one stands, unless the kernel knows better.
    fn on_winch(&mut self) {
        self.last_cell = self.caps.cell_size().or(self.last_cell);
        if let Some(info) = self.caps.in_tmux.then(TmuxInfo::query).flatten() {
            self.caps.tmux = info;
        }
        self.caps.winsize = self.tty.size();
        self.caps.cell_px_reply = None;
        self.caps.window_px_reply = None;
        self.caps.sixel_max = None;
        self.update_geometry();
        self.write(probe::SIZE_QUERY);
    }

    /// A reply that came after start-up. True if the picture changes.
    fn on_reply(&mut self, r: Response) -> bool {
        let before = (self.protocol, self.cell_w, self.cell_h);
        let late = !self.caps.answered;
        probe::apply(&mut self.caps, r);
        if late && self.caps.answered && self.auto_protocol {
            // a slow connection: the answers missed the probe's deadline
            self.protocol = self.caps.best_protocol();
        }
        self.update_geometry();
        before != (self.protocol, self.cell_w, self.cell_h)
    }

    /// Re-read the terminal size (after SIGWINCH).
    pub fn update_geometry(&mut self) {
        let ws = self.tty.size();
        self.caps.winsize = ws;
        self.cols = ws.cols.max(10) as u32;
        self.rows = ws.rows.max(4) as u32;
        let real = self.caps.cell_size().or(self.last_cell);
        self.mouse_cell = real.unwrap_or((1, 1));
        let (cw, ch) = self.forced_cell.or(real).unwrap_or(match self.protocol {
            Protocol::Blocks => (8, 16),
            _ => (10, 20),
        });
        self.cell_w = cw.clamp(2, 128);
        self.cell_h = ch.clamp(4, 256);
    }

    /// Render configuration for a viewport occupying rows
    /// `top..rows-bottom` (full width).
    pub fn viewport(&self, top: u32, bottom: u32) -> RenderConfig {
        RenderConfig {
            protocol: self.protocol,
            cell_w: self.cell_w,
            cell_h: self.cell_h,
            origin_col: 0,
            origin_row: top,
            cols: self.cols,
            rows: self.rows.saturating_sub(top + bottom).max(1),
            dither: self.dither,
            color_registers: self.caps.color_registers.unwrap_or(256),
            threads: 0,
            // without passthrough tmux draws Sixel itself, if it can
            tmux: (self.caps.in_tmux
                && (self.caps.tmux.passthrough || self.protocol != Protocol::Sixel))
                .then_some(self.caps.tmux.origin),
            kitty_placeholders: self.protocol == Protocol::Kitty && self.caps.kitty_placeholders(),
            kitty_keeps_covered: self.caps.kitty_keeps_covered(),
            moves: self.caps.moves(self.protocol),
            low_data: self.low_data,
        }
    }

    /// Escapes to run before the terminal is restored (on exit, signals
    /// and panics): the current renderer's Kitty image teardown.
    pub fn set_graphics_teardown(&self, teardown: &[u8]) {
        let mut seq = teardown.to_vec();
        seq.extend_from_slice(&leave_sequence(self.pixel_mouse));
        self.tty.set_leave_sequence(&seq);
    }

    /// Switch the graphics protocol (callers then rebuild their renderer).
    pub fn set_protocol(&mut self, p: Protocol) {
        self.protocol = p;
        self.auto_protocol = false;
        self.update_geometry();
    }

    pub fn write(&self, data: &[u8]) {
        let _ = self.tty.write_all(data);
    }

    /// [`Session::write`] a frame of the screen.
    pub fn write_frame(&mut self, mut data: Vec<u8>) {
        if self.low_data {
            // tmux answers for itself: through it, to ask the terminal
            if self.through_tmux() {
                cs_term::tmux::wrap(b"\x1b[5n", &mut data);
            } else {
                data.extend_from_slice(b"\x1b[5n");
            }
            self.pace.wrote(data.len());
        }
        self.write(&data);
    }

    /// The terminal is too far behind for another frame yet.
    pub fn behind(&mut self) -> bool {
        let patience = if self.through_tmux() {
            PATIENCE_TMUX
        } else {
            PATIENCE
        };
        self.low_data && self.pace.behind(patience)
    }

    fn through_tmux(&self) -> bool {
        self.caps.in_tmux && self.caps.tmux.passthrough
    }

    /// Absolute terminal pixel → (0-based cell, pixel within viewport).
    pub fn mouse_position(&self, m: &TermMouse, vp: &RenderConfig) -> (u32, u32, f32, f32) {
        if self.pixel_mouse {
            let (cw, ch) = self.mouse_cell;
            let (col, row) = (m.x / cw.max(1), m.y / ch.max(1));
            // terminal pixels to page pixels (the same without --cell)
            let x = m.x as f32 * self.cell_w as f32 / cw.max(1) as f32;
            let y = m.y as f32 * self.cell_h as f32 / ch.max(1) as f32;
            let vx = x - (vp.origin_col * self.cell_w) as f32;
            let vy = y - (vp.origin_row * self.cell_h) as f32;
            (col, row, vx, vy)
        } else {
            let vx = ((m.x as f32 - vp.origin_col as f32) + 0.5) * self.cell_w as f32;
            let vy = ((m.y as f32 - vp.origin_row as f32) + 0.5) * self.cell_h as f32;
            (m.x, m.y, vx, vy)
        }
    }

    /// Wait for input, a signal, or the timeout. Returns decoded events.
    pub fn poll(&mut self, timeout: Option<Duration>) -> Vec<SessionEvent> {
        let mut out: Vec<SessionEvent> = self
            .early_events
            .drain(..)
            .map(SessionEvent::Input)
            .collect();
        if !out.is_empty() {
            return out;
        }
        let mut timeout = timeout;
        if let Some(since) = self.pending_since {
            let left = ESC_TIMEOUT.saturating_sub(since.elapsed());
            timeout = Some(timeout.map_or(left, |t| t.min(left)));
        }
        let mut fds = [
            libc::pollfd {
                fd: self.tty.fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.sig.read_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        tty::poll_fds(&mut fds, timeout);
        if fds[1].revents & libc::POLLIN != 0 {
            let (resized, term) = self.sig.drain();
            if resized {
                self.on_winch();
                out.push(SessionEvent::Resized);
            }
            if term {
                out.push(SessionEvent::Terminate);
            }
            if !resized && !term {
                out.push(SessionEvent::Wake);
            }
        }
        if fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            let mut buf = Vec::new();
            match self.tty.read_available(&mut buf) {
                Ok(0) if fds[0].revents & libc::POLLHUP != 0 => out.push(SessionEvent::Terminate),
                Ok(_) => {
                    for ev in self.parser.feed(&buf) {
                        match ev {
                            Event::Response(Response::Other(r)) if r == b"\x1b[0n" => {
                                self.pace.answered()
                            }
                            Event::Response(r) => {
                                if self.on_reply(r) {
                                    out.push(SessionEvent::Resized);
                                }
                            }
                            ev => out.push(SessionEvent::Input(ev)),
                        }
                    }
                }
                Err(_) => out.push(SessionEvent::Terminate),
            }
        }
        if self.parser.has_pending() {
            match self.pending_since {
                None => self.pending_since = Some(Instant::now()),
                Some(t) if t.elapsed() >= ESC_TIMEOUT => {
                    for ev in self.parser.flush_pending() {
                        out.push(SessionEvent::Input(ev));
                    }
                    self.pending_since = None;
                }
                _ => {}
            }
        } else {
            self.pending_since = None;
        }
        out
    }

    pub fn finish(&mut self) {
        // answers still on their way would end up at the shell's prompt
        let end = Instant::now() + Duration::from_millis(1500);
        while self.pace.answers && !self.pace.sent.is_empty() && Instant::now() < end {
            self.poll(Some(Duration::from_millis(50)));
        }
        // (a terminal that never answered won't now)
        if self.caps.answered {
            self.tty.leave(Duration::from_millis(1500));
        }
        self.tty.restore();
    }
}

/// Escape sequence that takes over the screen and turns on what we read.
fn enter_sequence(pixel_mouse: bool) -> Vec<u8> {
    let mut v = Vec::new();
    // save the window title (xterm's title stack): pages set it
    v.extend_from_slice(b"\x1b[22;2t");
    v.extend_from_slice(b"\x1b[?1049h\x1b[?25l\x1b[?7l\x1b[8l\x1b[2J");
    v.extend_from_slice(b"\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h");
    if pixel_mouse {
        v.extend_from_slice(b"\x1b[?1016h");
    }
    v.extend_from_slice(b"\x1b[?2004h\x1b[?1004h");
    v
}

/// Escape sequence that undoes everything we enabled.
pub fn leave_sequence(pixel_mouse: bool) -> Vec<u8> {
    let mut v = Vec::new();
    if pixel_mouse {
        v.extend_from_slice(b"\x1b[?1016l");
    }
    v.extend_from_slice(b"\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?2004l\x1b[?1004l");
    // the pointer shape back, the saved window title back, then the screen
    v.extend_from_slice(b"\x1b]22;default\x1b\\\x1b[23;2t");
    v.extend_from_slice(b"\x1b[0m\x1b[8h\x1b[?7h\x1b[?25h\x1b[2J\x1b[?1049l");
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_wait_for_a_terminal_that_answers() {
        let mut p = Pace::default();
        // never answered: nothing to wait for
        p.wrote(IN_FLIGHT * 4);
        assert!(!p.behind(PATIENCE));
        p.answered();
        p.wrote(100);
        assert!(!p.behind(PATIENCE), "small frames go on");
        p.wrote(IN_FLIGHT);
        assert!(p.behind(PATIENCE));
        p.answered();
        assert!(!p.behind(PATIENCE));
        // an answer that got lost
        p.wrote(IN_FLIGHT);
        p.since = Instant::now().checked_sub(PATIENCE * 2);
        assert!(!p.behind(PATIENCE));
    }

    #[test]
    fn the_answer_is_read_as_one() {
        let ev = InputParser::new().feed(b"\x1b[0n");
        let want = Response::Other(b"\x1b[0n".to_vec());
        assert_eq!(ev, [Event::Response(want)]);
    }
}
