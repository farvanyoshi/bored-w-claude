//! Terminal keys → Chromium key events (Windows virtual-key codes, which
//! is what CEF expects on every platform).

use cef::{KeyEvent, KeyEventType};
use cs_api::{Key, KeyInput, Modifiers};

pub const SHIFT: u32 = 1 << 1;
pub const CONTROL: u32 = 1 << 2;
pub const ALT: u32 = 1 << 3;
pub const LEFT_BUTTON: u32 = 1 << 4;
pub const MIDDLE_BUTTON: u32 = 1 << 5;
pub const RIGHT_BUTTON: u32 = 1 << 6;
pub const COMMAND: u32 = 1 << 7;

pub fn flags(m: &Modifiers) -> u32 {
    let mut f = 0;
    if m.shift {
        f |= SHIFT;
    }
    if m.ctrl {
        f |= CONTROL;
    }
    if m.alt {
        f |= ALT;
    }
    if m.meta {
        f |= COMMAND;
    }
    f
}

/// Virtual-key code and whether Shift is implied (US layout).
fn vk_for_char(c: char) -> (i32, bool) {
    match c {
        'a'..='z' => (c.to_ascii_uppercase() as i32, false),
        'A'..='Z' => (c as i32, true),
        '0'..='9' => (c as i32, false),
        ' ' => (0x20, false),
        ')' => (0x30, true),
        '!' => (0x31, true),
        '@' => (0x32, true),
        '#' => (0x33, true),
        '$' => (0x34, true),
        '%' => (0x35, true),
        '^' => (0x36, true),
        '&' => (0x37, true),
        '*' => (0x38, true),
        '(' => (0x39, true),
        ';' => (0xBA, false),
        ':' => (0xBA, true),
        '=' => (0xBB, false),
        '+' => (0xBB, true),
        ',' => (0xBC, false),
        '<' => (0xBC, true),
        '-' => (0xBD, false),
        '_' => (0xBD, true),
        '.' => (0xBE, false),
        '>' => (0xBE, true),
        '/' => (0xBF, false),
        '?' => (0xBF, true),
        '`' => (0xC0, false),
        '~' => (0xC0, true),
        '[' => (0xDB, false),
        '{' => (0xDB, true),
        '\\' => (0xDC, false),
        '|' => (0xDC, true),
        ']' => (0xDD, false),
        '}' => (0xDD, true),
        '\'' => (0xDE, false),
        '"' => (0xDE, true),
        _ => (0, false),
    }
}

fn special_vk(k: Key) -> Option<(i32, u16)> {
    // (virtual key, character for the CHAR event or 0)
    Some(match k {
        Key::Enter => (0x0D, 0x0D),
        Key::Tab | Key::BackTab => (0x09, 0x09),
        Key::Backspace => (0x08, 0x08),
        Key::Escape => (0x1B, 0x1B),
        Key::PageUp => (0x21, 0),
        Key::PageDown => (0x22, 0),
        Key::End => (0x23, 0),
        Key::Home => (0x24, 0),
        Key::Left => (0x25, 0),
        Key::Up => (0x26, 0),
        Key::Right => (0x27, 0),
        Key::Down => (0x28, 0),
        Key::Insert => (0x2D, 0),
        Key::Delete => (0x2E, 0),
        Key::F(n) if (1..=24).contains(&n) => (0x6F + n as i32, 0),
        _ => return None,
    })
}

/// The key events to send for one terminal key press. Returns `None` for
/// characters without a virtual key (non-ASCII text), which should be
/// inserted with `ime_commit_text` instead.
pub fn key_events(k: &KeyInput) -> Option<Vec<KeyEvent>> {
    let mut mods = flags(&k.mods);
    let base = KeyEvent {
        size: std::mem::size_of::<cef::sys::_cef_key_event_t>(),
        ..Default::default()
    };
    let mut evs = Vec::with_capacity(3);
    match k.key {
        Key::Char(c) => {
            let (vk, shift) = vk_for_char(c);
            if vk == 0 {
                return None;
            }
            if shift {
                mods |= SHIFT;
            }
            let ch = c as u32 as u16;
            evs.push(KeyEvent {
                type_: KeyEventType::RAWKEYDOWN,
                modifiers: mods,
                windows_key_code: vk,
                character: ch,
                unmodified_character: ch,
                ..base.clone()
            });
            if !k.mods.ctrl && !k.mods.alt && !k.mods.meta {
                evs.push(KeyEvent {
                    type_: KeyEventType::CHAR,
                    modifiers: mods,
                    windows_key_code: ch as i32,
                    character: ch,
                    unmodified_character: ch,
                    ..base.clone()
                });
            }
            evs.push(KeyEvent {
                type_: KeyEventType::KEYUP,
                modifiers: mods,
                windows_key_code: vk,
                character: ch,
                unmodified_character: ch,
                ..base
            });
        }
        other => {
            let (vk, ch) = special_vk(other)?;
            if other == Key::BackTab {
                mods |= SHIFT;
            }
            evs.push(KeyEvent {
                type_: KeyEventType::RAWKEYDOWN,
                modifiers: mods,
                windows_key_code: vk,
                ..base.clone()
            });
            if ch != 0 && !k.mods.ctrl && !k.mods.alt {
                evs.push(KeyEvent {
                    type_: KeyEventType::CHAR,
                    modifiers: mods,
                    windows_key_code: ch as i32,
                    character: ch,
                    unmodified_character: ch,
                    ..base.clone()
                });
            }
            evs.push(KeyEvent {
                type_: KeyEventType::KEYUP,
                modifiers: mods,
                windows_key_code: vk,
                ..base
            });
        }
    }
    Some(evs)
}
