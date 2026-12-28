//! The keys of NORMAL mode. Each runs a command, the same that `:` takes:
//! the ones below, and the user's own from config lines such as
//! `key gn = next-tab`.

use cs_mem::LeanSort;
use std::fmt::Write;

use cs_api::{Key, KeyInput, Modifiers};

use super::store::Config;
use super::{Menu, MenuAction, Shell};

/// Keys and their commands, without a configuration.
#[rustfmt::skip]
const DEFAULT: &[(&str, &str)] = &[
    ("j", "down"), ("down", "down"), ("k", "up"), ("up", "up"),
    ("h", "left"), ("left", "left"), ("l", "right"), ("right", "right"),
    ("d", "half-down"), ("u", "half-up"),
    ("space", "page-down"), ("pagedown", "page-down"),
    ("shift+space", "page-up"), ("pageup", "page-up"),
    ("gg", "top"), ("G", "bottom"),
    ("H", "back"), ("L", "forward"), ("r", "reload"), ("R", "hard-reload"),
    ("o", "open"), ("ge", "open"), ("O", "new-tab"), ("t", "new-tab"), ("P", "new-private-tab"),
    ("gh", "home"), ("gu", "parent"), ("gr", "reader"), ("gp", "password"), ("gw", "watches"),
    ("e", "edit"), ("gc", "edit-code"), ("ctrl+e", "edit-box"),
    ("f", "hint"), ("F", "hint-tab"),
    ("J", "next-tab"), ("gt", "next-tab"), ("K", "previous-tab"), ("gT", "previous-tab"),
    ("g1", "tab 1"), ("g2", "tab 2"), ("g3", "tab 3"), ("g4", "tab 4"), ("g5", "tab 5"),
    ("g6", "tab 6"), ("g7", "tab 7"), ("g8", "tab 8"), ("g9", "tab 9"),
    ("x", "close"), ("X", "reopen"),
    ("/", "find"), ("n", "find-next"), ("N", "find-previous"),
    ("+", "zoom-in"), ("=", "zoom-in"), ("-", "zoom-out"), ("0", "zoom-reset"),
    (":", "command"), ("c", "console"), ("i", "insert"), ("v", "select"), ("y", "copy"),
    ("B", "bookmark"), ("b", "bookmarks"), ("E", "other-engine"),
    ("?", "help"), ("q", "quit"),
];

/// Keys with a name. (A config line can't have `#` and `=` in its key.)
#[rustfmt::skip]
const NAMES: &[(&str, Key)] = &[
    ("space", Key::Char(' ')), ("hash", Key::Char('#')), ("equals", Key::Char('=')),
    ("enter", Key::Enter), ("tab", Key::Tab), ("shift+tab", Key::BackTab), ("backspace", Key::Backspace),
    ("esc", Key::Escape), ("up", Key::Up), ("down", Key::Down), ("left", Key::Left),
    ("right", Key::Right), ("home", Key::Home), ("end", Key::End), ("pageup", Key::PageUp),
    ("pagedown", Key::PageDown), ("insert", Key::Insert), ("delete", Key::Delete),
];

/// The most keys pressed one after the other for a command.
const MAX_KEYS: usize = 4;

/// The config keys of these lines start so.
const PREFIX: &str = "key ";

/// A key as terminals disagree on it: a capital may come with Shift or not.
fn plain(mut k: KeyInput) -> KeyInput {
    if matches!(k.key, Key::Char(c) if c != ' ') || k.key == Key::BackTab {
        k.mods.shift = false;
    }
    k
}

/// `gg`, `ctrl+n`, `, space`: keys pressed one after the other. A word is
/// one key by name or with `ctrl+`, `alt+` or `shift+`; any other is a key
/// per character.
fn parse(text: &str) -> Result<Vec<KeyInput>, String> {
    let mut keys = Vec::new();
    for word in text.split_whitespace() {
        let mut rest = word;
        let mut mods = Modifiers::NONE;
        let named = loop {
            let lower = rest.to_ascii_lowercase();
            if let Some((_, key)) = NAMES.iter().find(|(n, _)| *n == lower) {
                break Some(*key);
            }
            let f = lower.strip_prefix('f').and_then(|n| n.parse().ok());
            if let Some(n @ 1..=12) = f {
                break Some(Key::F(n));
            }
            let modifiers = [
                ("ctrl+", &mut mods.ctrl),
                ("alt+", &mut mods.alt),
                ("shift+", &mut mods.shift),
            ];
            let found = modifiers.into_iter().find(|(p, _)| lower.starts_with(p));
            let Some((prefix, on)) = found.filter(|(p, _)| p.len() < rest.len()) else {
                break None;
            };
            *on = true;
            rest = &rest[prefix.len()..];
        };
        match named {
            Some(key) => keys.push(KeyInput { key, mods }),
            None if mods.is_empty() => {
                keys.extend(rest.chars().map(|c| KeyInput::new(Key::Char(c))))
            }
            None => {
                let mut chars = rest.chars();
                let (Some(mut c), None) = (chars.next(), chars.next()) else {
                    return Err(format!("no key is called {rest}"));
                };
                if mods.shift {
                    // (Ctrl hides Shift from most terminals)
                    if !c.is_alphabetic() || mods.ctrl {
                        return Err(format!("no key {word}: write what Shift makes of it"));
                    }
                    c = c.to_ascii_uppercase();
                }
                let key = Key::Char(c);
                keys.push(KeyInput { key, mods });
            }
        }
    }
    let keys: Vec<KeyInput> = keys.into_iter().map(plain).collect();
    let fixed = |k: &KeyInput| k.key == Key::Escape || *k == KeyInput::ctrl('q');
    if keys.is_empty() || keys.len() > MAX_KEYS {
        return Err(format!("1 to {MAX_KEYS} keys, not {}", keys.len()));
    }
    match keys.iter().any(fixed) {
        true => Err("Esc and Ctrl-Q can't be changed".into()),
        false => Ok(keys),
    }
}

/// `keys` as [`parse`] reads them.
fn show(keys: &[KeyInput]) -> String {
    let mut out = String::new();
    let mut words = false;
    for k in keys {
        let name = NAMES.iter().find(|(_, key)| *key == k.key);
        let word = name.is_some() || matches!(k.key, Key::F(_)) || !k.mods.is_empty();
        if !out.is_empty() && (word || words) {
            out.push(' ');
        }
        words = word;
        for (on, prefix) in [
            (k.mods.ctrl, "ctrl+"),
            (k.mods.alt, "alt+"),
            (k.mods.shift, "shift+"),
        ] {
            if on {
                out.push_str(prefix);
            }
        }
        let _ = match (name, k.key) {
            (Some((n, _)), _) => write!(out, "{n}"),
            (_, Key::F(n)) => write!(out, "f{n}"),
            (_, Key::Char(c)) => write!(out, "{c}"),
            _ => Ok(()),
        };
    }
    out
}

struct Binding {
    keys: Vec<KeyInput>,
    command: String,
    own: bool,
}

/// What the keys pressed so far come to.
pub(super) enum Found {
    Command(String),
    /// More keys are to follow.
    Start,
    Nothing,
}

/// The keys in force.
#[derive(Default)]
pub(super) struct Keys(Vec<Binding>);

impl Keys {
    /// The default keys and those of `config`, and what is wrong with the
    /// latter. A key of the user's takes the place of every default that
    /// starts with it or that it starts with.
    pub(super) fn load(config: &Config) -> (Keys, Vec<String>) {
        let mut wrong = Vec::new();
        let mut own: Vec<Binding> = Vec::new();
        let mut lines: Vec<_> = config.values.iter().collect();
        lines.lean_sort(); // (for the same complaint each time)
        for (key, command) in lines {
            let Some(text) = key.strip_prefix(PREFIX) else {
                continue;
            };
            match parse(text) {
                Err(why) => wrong.push(format!("{key}: {why}")),
                Ok(keys) => match own.iter().find(|b| clash(&b.keys, &keys)) {
                    Some(b) => wrong.push(format!("{key} is in the way of {}", show(&b.keys))),
                    None => own.push(Binding {
                        keys,
                        command: command.trim_start_matches(':').to_string(),
                        own: true,
                    }),
                },
            }
        }
        let defaults = DEFAULT.iter().filter_map(|(text, command)| {
            let keys = parse(text).ok()?;
            let command = command.to_string();
            let own = false;
            Some(Binding { keys, command, own })
        });
        let mut all: Vec<Binding> = defaults
            .filter(|d| !own.iter().any(|b| clash(&b.keys, &d.keys)))
            .collect();
        own.retain(|b| !matches!(b.command.as_str(), "" | "none"));
        all.splice(0..0, own);
        (Keys(all), wrong)
    }

    pub(super) fn find(&self, pressed: &[KeyInput]) -> Found {
        match self.0.iter().find(|b| b.keys.starts_with(pressed)) {
            Some(b) if b.keys.len() == pressed.len() => Found::Command(b.command.clone()),
            Some(_) => Found::Start,
            None => Found::Nothing,
        }
    }
}

/// Of these two, only one can ever be typed to its end.
fn clash(a: &[KeyInput], b: &[KeyInput]) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

impl Shell {
    /// Take the keys from the config, and tell of mistakes but the `known`.
    pub(super) fn load_keys(&mut self, known: &[String]) {
        let (keys, wrong) = Keys::load(&self.config);
        self.keys = keys;
        if let Some(why) = wrong.iter().find(|w| !known.contains(w)) {
            self.flash_error(format!("config: {why}"));
        }
    }

    pub(super) fn normal_key(&mut self, k: KeyInput) {
        let first = self.chord.is_empty();
        if !first {
            self.chrome_dirty = true; // (it shows them)
            if k.key == Key::Escape {
                return self.chord.clear();
            }
        }
        self.chord.push(plain(k));
        match self.keys.find(&self.chord) {
            Found::Start => self.chrome_dirty = true,
            Found::Command(c) => {
                self.chord.clear();
                self.run_command(&c);
            }
            Found::Nothing => {
                self.chord.clear();
                if first {
                    self.unbound_key(k);
                }
            }
        }
    }

    /// The keys pressed so far, of several.
    pub(super) fn chord_text(&self) -> String {
        show(&self.chord)
    }

    /// `:keys`: what every key does.
    pub(super) fn show_keys(&mut self) {
        let items = self.keys.0.iter().map(|b| {
            let own = if b.own { "  (yours)" } else { "" };
            let line = format!("{:<14}{}{own}", show(&b.keys), b.command);
            (line, MenuAction::Close)
        });
        self.menu = Some(Menu {
            title: " Keys — :bind KEYS COMMAND changes one · Esc close ".into(),
            items: items.collect(),
            selected: 0,
            anchor: None,
            list: None,
            scroll: 0,
        });
        self.overlay_dirty = true;
        self.chrome_dirty = true;
    }

    /// `:bind KEYS COMMAND`: change what `KEYS` do, here and in the config
    /// file. (Several keys with names are for the file: a space ends `KEYS`.)
    pub(super) fn bind_command(&mut self, arg: &str) {
        let (text, command) = arg.split_once(' ').unwrap_or((arg, ""));
        let command = command.trim().trim_start_matches(':');
        if text.is_empty() {
            return self.show_keys();
        }
        if command.is_empty() {
            return self.flash_error("usage: :bind KEYS COMMAND (or none, or default)");
        }
        // (the file's comments start at " #")
        if arg.chars().any(char::is_control) || command.contains(" #") {
            return self.flash_error("that can't be written in the config file");
        }
        let keys = match parse(text) {
            Ok(keys) => keys,
            Err(why) => return self.flash_error(why),
        };
        // (the line may be there, spelled in another way)
        let same = |k: &&String| {
            let text = k.strip_prefix(PREFIX);
            text.is_some_and(|t| parse(t).is_ok_and(|t| t == keys))
        };
        let there = self.config.values.keys().find(same).cloned();
        let key = there.unwrap_or_else(|| format!("{PREFIX}{}", show(&keys)));
        let known = Keys::load(&self.config).1;
        let value = (command != "default").then_some(command);
        if let Err(e) = self.config.set(&key, value) {
            return self.flash_error(format!("can't save the key: {e}"));
        }
        self.flash(format!("{key} = {command}"));
        self.load_keys(&known);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(lines: &[(&str, &str)]) -> (Keys, Vec<String>) {
        let values = lines.iter().map(|(k, v)| (k.to_string(), v.to_string()));
        Keys::load(&Config {
            values: values.collect(),
        })
    }

    fn does(k: &Keys, text: &str) -> String {
        match k.find(&parse(text).unwrap()) {
            Found::Command(c) => c,
            Found::Start => "…".into(),
            Found::Nothing => String::new(),
        }
    }

    #[test]
    fn the_default_keys_do_not_clash() {
        let all: Vec<_> = DEFAULT.iter().map(|(t, _)| parse(t).unwrap()).collect();
        for (i, a) in all.iter().enumerate() {
            assert!(!all[..i].iter().any(|b| clash(a, b)), "{}", show(a));
        }
        let (k, wrong) = keys(&[]);
        assert!(wrong.is_empty(), "{wrong:?}");
        for (text, command) in DEFAULT {
            assert_eq!(does(&k, text), *command);
        }
        assert_eq!(does(&k, "g"), "…");
        assert_eq!(does(&k, "gx"), "");
    }

    #[test]
    fn keys_are_read_as_they_are_shown() {
        for text in [
            "gg",
            "G",
            "ctrl+n",
            "alt+x",
            "alt+X",
            "space",
            "shift+space",
            "shift+up",
            "f5",
            "g f5",
            "g space x",
            "+",
            "ctrl++",
            ", ctrl+w q",
            "shift+tab",
            "hash",
            "equals",
            "é",
        ] {
            assert_eq!(show(&parse(text).unwrap()), text);
        }
        assert_eq!(parse("Ctrl+PageUp"), parse("ctrl+pageup"));
        assert_eq!(parse("shift+g"), parse("G"));
        assert_eq!(parse("g g"), parse("gg"));
        for bad in [
            "",
            "esc",
            "g esc",
            "ctrl+q",
            "ctrl+nope",
            "shift+1",
            "ctrl+shift+a",
            "abcde",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        // as kitty's keyboard protocol sends a capital
        let shift = Modifiers::from_xterm_param(2);
        let g = KeyInput {
            key: Key::Char('G'),
            mods: shift,
        };
        assert_eq!(vec![plain(g)], parse("G").unwrap());
    }

    #[test]
    fn own_keys_come_first() {
        let (k, wrong) = keys(&[
            ("key x", "none"),
            ("key gt", ":zoom 150"),
            ("key j k", "insert"),
            ("key ctrl+n", "next-tab"),
            ("zoom", "2"),
        ]);
        assert!(wrong.is_empty(), "{wrong:?}");
        assert_eq!(does(&k, "x"), "");
        assert_eq!(does(&k, "gt"), "zoom 150");
        assert_eq!(does(&k, "gT"), "previous-tab");
        // a longer one takes the shorter default away, or it never came
        assert_eq!(does(&k, "j"), "…");
        assert_eq!(does(&k, "jk"), "insert");
        assert_eq!(does(&k, "ctrl+n"), "next-tab");
        // and a shorter one the longer defaults
        let (k, _) = keys(&[("key g", "top")]);
        assert_eq!(does(&k, "g"), "top");
    }

    #[test]
    fn mistakes_are_told_and_cost_only_themselves() {
        let (k, wrong) = keys(&[("key a", "top"), ("key ab", "bottom"), ("key z", "find")]);
        assert_eq!(wrong, ["key ab is in the way of a"]);
        assert_eq!(does(&k, "a"), "top");
        assert_eq!(does(&k, "z"), "find");
        let (_, wrong) = keys(&[("key ctrl+q", "top")]);
        assert_eq!(wrong, ["key ctrl+q: Esc and Ctrl-Q can't be changed"]);
    }
}
