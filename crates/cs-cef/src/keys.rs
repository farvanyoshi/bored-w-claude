//! Terminal keys → Chromium key events: Windows virtual-key codes, and on
//! macOS the Mac's own, because CEF there looks at nothing else.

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

/// The Mac's code (`kVK_…`) for a virtual key, and the character AppKit gives
/// a key that types none. An event with neither is taken for a modifier.
#[cfg(any(target_os = "macos", test))]
fn mac_key(vk: i32) -> Option<(i32, Option<u16>)> {
    // the keys in the order of their codes; a dot is a key not used here
    const TYPED: &[u8] =
        b"ASDFHGZXCV.BQWERYT123465\xBB97\xBD80\xDDOU\xDBIP.LJ\xDEK\xBA\xDC\xBC\xBFNM\xBE..\xC0";
    const F_KEYS: [i32; 20] = [
        0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F, 0x69, 0x6B, 0x71,
        0x6A, 0x40, 0x4F, 0x50, 0x5A,
    ];
    let (code, ch) = match vk {
        0x08 => (0x33, 0x7F),
        0x09 => (0x30, 0x09),
        0x0D => (0x24, 0x0D),
        0x1B => (0x35, 0x1B),
        0x20 => (0x31, 0x20),
        0x21 => (0x74, 0xF72C),
        0x22 => (0x79, 0xF72D),
        0x23 => (0x77, 0xF72B),
        0x24 => (0x73, 0xF729),
        0x25 => (0x7B, 0xF702),
        0x26 => (0x7E, 0xF700),
        0x27 => (0x7C, 0xF703),
        0x28 => (0x7D, 0xF701),
        0x2D => (0x72, 0xF727),
        0x2E => (0x75, 0xF728),
        0x70..=0x83 => (F_KEYS[vk as usize - 0x70], 0xF704 + vk as u16 - 0x70),
        _ => {
            let code = TYPED.iter().position(|&k| k != b'.' && k as i32 == vk)?;
            return Some((code as i32, None));
        }
    };
    Some((code, Some(ch)))
}

/// The key events to send for one terminal key press. Returns `None` for
/// characters without a virtual key (non-ASCII text), which should be
/// inserted with `ime_commit_text` instead.
pub fn key_events(k: &KeyInput) -> Option<Vec<KeyEvent>> {
    let mut mods = flags(&k.mods);
    #[cfg(target_os = "macos")]
    let mac;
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
            #[cfg(target_os = "macos")]
            {
                mac = mac_key(vk);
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
            #[cfg(target_os = "macos")]
            {
                mac = mac_key(vk);
            }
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
    #[cfg(target_os = "macos")]
    if let Some((code, ch)) = mac {
        for e in &mut evs {
            e.native_key_code = code;
            if let Some(ch) = ch {
                e.character = ch;
                e.unmodified_character = ch;
            }
        }
    }
    Some(evs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_has_a_mac_code() {
        let mut seen = std::collections::HashSet::new();
        for c in ' '..='~' {
            let (vk, _) = vk_for_char(c);
            assert!(mac_key(vk).is_some(), "{c:?}");
            seen.insert(vk);
        }
        let codes: std::collections::HashSet<_> =
            seen.iter().map(|&vk| mac_key(vk).unwrap().0).collect();
        assert_eq!(codes.len(), seen.len(), "two keys share a code");
        for (c, code) in [
            ('a', 0x00),
            ('t', 0x11),
            ('5', 0x17),
            ('=', 0x18),
            ('0', 0x1D),
            ('p', 0x23),
            ('\'', 0x27),
            ('\\', 0x2A),
            ('/', 0x2C),
            ('.', 0x2F),
            ('`', 0x32),
            (' ', 0x31),
        ] {
            assert_eq!(mac_key(vk_for_char(c).0).unwrap().0, code, "{c:?}");
        }
        for k in [
            Key::Enter,
            Key::Backspace,
            Key::Down,
            Key::Delete,
            Key::F(12),
        ] {
            assert!(mac_key(special_vk(k).unwrap().0).unwrap().1.is_some());
        }
    }
}
