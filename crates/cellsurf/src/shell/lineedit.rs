//! A single-line text editor (URL bar, find, prompts, JS console input)
//! with emacs-style keys.

use cs_api::{Key, KeyInput};

#[derive(Clone, Debug, Default)]
pub struct LineEdit {
    pub text: Vec<char>,
    pub cursor: usize,
    /// First character visible when the text is wider than the field.
    pub scroll: usize,
    /// Typing replaces everything (set after pre-filling with the old URL).
    pub select_all: bool,
}

pub enum EditResult {
    /// Text or cursor changed (or nothing happened).
    Edited,
    Submit,
    Cancel,
    /// Key not handled by the editor (e.g. Up/Down for history).
    Unhandled,
}

impl LineEdit {
    pub fn new(s: &str) -> Self {
        let text: Vec<char> = s.chars().collect();
        LineEdit {
            cursor: text.len(),
            text,
            scroll: 0,
            select_all: false,
        }
    }

    pub fn value(&self) -> String {
        self.text.iter().collect()
    }

    pub fn set(&mut self, s: &str) {
        self.text = s.chars().collect();
        self.cursor = self.text.len();
        self.select_all = false;
    }

    pub fn insert_str(&mut self, s: &str) {
        if self.select_all {
            self.text.clear();
            self.cursor = 0;
            self.select_all = false;
        }
        for c in s.chars().filter(|c| !c.is_control()) {
            self.text.insert(self.cursor, c);
            self.cursor += 1;
        }
    }

    fn word_left(&self) -> usize {
        let mut i = self.cursor;
        while i > 0 && !self.text[i - 1].is_alphanumeric() {
            i -= 1;
        }
        while i > 0 && self.text[i - 1].is_alphanumeric() {
            i -= 1;
        }
        i
    }

    fn word_right(&self) -> usize {
        let mut i = self.cursor;
        let n = self.text.len();
        while i < n && !self.text[i].is_alphanumeric() {
            i += 1;
        }
        while i < n && self.text[i].is_alphanumeric() {
            i += 1;
        }
        i
    }

    pub fn key(&mut self, k: &KeyInput) -> EditResult {
        let ctrl = k.mods.ctrl;
        let alt = k.mods.alt;
        let sel = std::mem::take(&mut self.select_all);
        match k.key {
            Key::Enter => return EditResult::Submit,
            Key::Escape => return EditResult::Cancel,
            Key::Char('c') if ctrl => return EditResult::Cancel,
            Key::Char('g') if ctrl => return EditResult::Cancel,
            Key::Left if ctrl || alt => self.cursor = self.word_left(),
            Key::Right if ctrl || alt => self.cursor = self.word_right(),
            Key::Char('b') if alt => self.cursor = self.word_left(),
            Key::Char('f') if alt => self.cursor = self.word_right(),
            Key::Left | Key::Char('b') if !alt && (k.key == Key::Left || ctrl) => {
                self.cursor = self.cursor.saturating_sub(1)
            }
            Key::Right | Key::Char('f') if !alt && (k.key == Key::Right || ctrl) => {
                self.cursor = (self.cursor + 1).min(self.text.len())
            }
            Key::Home => self.cursor = 0,
            Key::Char('a') if ctrl => self.cursor = 0,
            Key::End => self.cursor = self.text.len(),
            Key::Char('e') if ctrl => self.cursor = self.text.len(),
            Key::Backspace if ctrl || alt => {
                let to = self.word_left();
                self.text.drain(to..self.cursor);
                self.cursor = to;
            }
            Key::Char('w') if ctrl => {
                let to = self.word_left();
                self.text.drain(to..self.cursor);
                self.cursor = to;
            }
            Key::Backspace | Key::Char('h') if k.key == Key::Backspace || ctrl => {
                if sel {
                    self.text.clear();
                    self.cursor = 0;
                } else if self.cursor > 0 {
                    self.cursor -= 1;
                    self.text.remove(self.cursor);
                }
            }
            Key::Delete | Key::Char('d') if k.key == Key::Delete || ctrl => {
                if self.cursor < self.text.len() {
                    self.text.remove(self.cursor);
                }
            }
            Key::Char('u') if ctrl => {
                self.text.drain(..self.cursor);
                self.cursor = 0;
            }
            Key::Char('k') if ctrl => {
                self.text.truncate(self.cursor);
            }
            Key::Char(c) if !ctrl && !alt => {
                self.select_all = sel;
                self.insert_str(&c.to_string());
            }
            Key::Up | Key::Down | Key::Tab | Key::BackTab | Key::PageUp | Key::PageDown => {
                self.select_all = sel;
                return EditResult::Unhandled;
            }
            _ => {
                self.select_all = sel;
                return EditResult::Unhandled;
            }
        }
        EditResult::Edited
    }

    /// Visible slice and cursor column for a field `width` cells wide.
    pub fn view(&mut self, width: usize) -> (String, usize) {
        let width = width.max(2);
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
        }
        while cs_term::width::str_width(
            &self.text[self.scroll..self.cursor]
                .iter()
                .collect::<String>(),
        ) >= width
        {
            self.scroll += 1;
        }
        let mut out = String::new();
        let mut w = 0;
        for &c in &self.text[self.scroll..] {
            let cw = cs_term::width::char_width(c);
            if w + cw > width {
                break;
            }
            out.push(c);
            w += cw;
        }
        let col = cs_term::width::str_width(
            &self.text[self.scroll..self.cursor]
                .iter()
                .collect::<String>(),
        );
        (out, col)
    }

    /// Place the cursor at a clicked column within the field.
    pub fn click(&mut self, col: usize) {
        let mut w = 0;
        let mut i = self.scroll;
        while i < self.text.len() {
            let cw = cs_term::width::char_width(self.text[i]);
            if w + cw > col {
                break;
            }
            w += cw;
            i += 1;
        }
        self.cursor = i;
        self.select_all = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn k(c: char) -> KeyInput {
        KeyInput::new(Key::Char(c))
    }
    #[test]
    fn editing() {
        let mut e = LineEdit::new("hello world");
        e.key(&KeyInput::ctrl('w'));
        assert_eq!(e.value(), "hello ");
        e.key(&k('x'));
        assert_eq!(e.value(), "hello x");
        e.key(&KeyInput::new(Key::Home));
        e.key(&k('>'));
        assert_eq!(e.value(), ">hello x");
        let mut s = LineEdit::new("https://old");
        s.select_all = true;
        s.key(&k('n'));
        assert_eq!(s.value(), "n");
        let mut v = LineEdit::new("abcdefghij");
        let (txt, col) = v.view(5);
        assert_eq!(col, 4);
        assert_eq!(txt, "ghij");
    }
}
