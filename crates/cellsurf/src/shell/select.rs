//! Copying to the clipboard, and SELECT mode: selecting text with the
//! keyboard (`v`).

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use cs_api::{Key, KeyInput, Motion};
use cs_term::text;
use cs_term::width::truncate;

use super::{Shell, COPY_PAUSE};

/// SELECT mode.
#[derive(Clone, Copy, Default)]
pub struct Selecting {
    /// Moving the caret extends the selection.
    extend: bool,
    /// Something is selected (and not only the caret on show).
    any: bool,
}

impl Shell {
    pub(super) fn start_selecting(&mut self) {
        let any = !self.tab().tab.selected_text().is_empty();
        self.selecting = Some(Selecting { extend: any, any });
        self.tab().tab.caret_mode(true);
        self.flash("move with h j k l w b 0 $ g G, v or Space starts, y copies, Esc leaves");
    }

    /// Leave SELECT mode; `clear` what is selected too.
    pub(super) fn stop_selecting(&mut self, clear: bool) {
        if self.selecting.take().is_some() {
            let tab = &mut self.tab().tab;
            tab.caret_mode(false);
            if clear {
                tab.clear_selection();
            }
            self.message = None;
            self.chrome_dirty = true;
        }
    }

    pub(super) fn select_key(&mut self, k: KeyInput) {
        let Some(mut s) = self.selecting else { return };
        if k.mods.ctrl && k.key != Key::Char('c') || k.mods.alt {
            return;
        }
        let (by, forward) = match k.key {
            Key::Char('h') | Key::Left => (Motion::Character, false),
            Key::Char('l') | Key::Right => (Motion::Character, true),
            Key::Char('k') | Key::Up => (Motion::Line, false),
            Key::Char('j') | Key::Down => (Motion::Line, true),
            Key::Char('b') => (Motion::Word, false),
            Key::Char('w' | 'e') => (Motion::Word, true),
            Key::Char('0' | '^') | Key::Home => (Motion::LineEdge, false),
            Key::Char('$') | Key::End => (Motion::LineEdge, true),
            Key::Char('{') => (Motion::Paragraph, false),
            Key::Char('}') => (Motion::Paragraph, true),
            Key::PageUp => (Motion::Page, false),
            Key::PageDown => (Motion::Page, true),
            Key::Char('g') => (Motion::Document, false),
            Key::Char('G') => (Motion::Document, true),
            Key::Char('v' | ' ') => {
                s.extend = !s.extend;
                self.selecting = Some(s);
                return;
            }
            Key::Char('y' | 'c') | Key::Enter => {
                if s.any && self.copy_selection() {
                    let copied = self.message.take();
                    self.stop_selecting(true);
                    self.message = copied;
                } else {
                    self.flash("nothing is selected: v or Space starts selecting");
                }
                return;
            }
            Key::Escape | Key::Char('q') => return self.stop_selecting(true),
            _ => return,
        };
        let arrow = !matches!(k.key, Key::Char(_));
        let extend = s.extend || arrow && k.mods.shift;
        self.tab().tab.move_caret(by, forward, extend);
        s.any = extend;
        self.selecting = Some(s);
    }

    /// How long until what a page copied may go to the clipboard.
    pub(super) fn copy_wait(&self) -> Option<Duration> {
        self.page_copy.as_ref()?;
        let since = self.page_copied.map_or(COPY_PAUSE, |t| t.elapsed());
        Some(COPY_PAUSE.saturating_sub(since))
    }

    pub(super) fn copy_for_page(&mut self) {
        if let Some(text) = self.page_copy.take() {
            self.copy(&text);
            self.page_copied = Some(Instant::now());
        }
    }

    /// Put `text` on the clipboard of the terminal, and of this computer.
    pub(super) fn copy(&mut self, text: &str) {
        self.page_copy = None; // (older)
        let mut seq = Vec::new();
        text::clipboard(&mut seq, text);
        let mut out = Vec::new();
        if self.session.borrow().caps.in_tmux {
            // tmux keeps programs from the clipboard unless `set-clipboard`
            // is on, but may let the sequence through to its terminal
            cs_term::tmux::wrap(&seq, &mut out);
        }
        out.extend(seq);
        self.session.borrow().write(&out);
        copy_here(text);
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        self.flash(format!("copied {}", truncate(&line, 70)));
    }

    pub(super) fn copy_selection(&mut self) -> bool {
        let selected = self.tab().tab.selected_text();
        if !selected.is_empty() {
            self.copy(&selected);
        }
        !selected.is_empty()
    }
}

/// Many terminals (GNOME's and Apple's among them) ignore programs that set
/// the clipboard, so hand the text to the system's own tool as well, unless
/// the terminal is on another computer.
fn copy_here(text: &str) {
    let set = |name| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    if set("SSH_TTY") || set("SSH_CONNECTION") {
        return;
    }
    let tools: &[&[&str]] = if cfg!(target_os = "macos") {
        &[&["pbcopy"]]
    } else if set("WAYLAND_DISPLAY") {
        &[&["wl-copy"]]
    } else if set("DISPLAY") {
        &[&["xclip", "-selection", "clipboard"], &["xsel", "-ib"]]
    } else {
        return;
    };
    let child = tools.iter().find_map(|t| {
        let mut c = Command::new(t[0]);
        c.args(&t[1..]).stdin(Stdio::piped());
        c.stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok()
    });
    let Some(mut child) = child else { return };
    let text = text.to_string();
    // (a stuck tool must not hold up the browser)
    let _ = std::thread::Builder::new().spawn(move || {
        if let Some(mut to) = child.stdin.take() {
            let _ = to.write_all(text.as_bytes());
        }
        let _ = child.wait();
    });
}
