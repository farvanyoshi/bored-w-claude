//! Keyboard and mouse input, already decoded from terminal escape sequences.

/// Modifier key state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

impl Modifiers {
    pub const NONE: Modifiers = Modifiers {
        shift: false,
        ctrl: false,
        alt: false,
        meta: false,
    };
    pub fn is_empty(&self) -> bool {
        !(self.shift || self.ctrl || self.alt || self.meta)
    }
    /// Decode the xterm modifier parameter (`CSI 1;<m>A`): m = 1 + bits.
    pub fn from_xterm_param(m: u32) -> Modifiers {
        let bits = m.saturating_sub(1);
        Modifiers {
            shift: bits & 1 != 0,
            alt: bits & 2 != 0,
            ctrl: bits & 4 != 0,
            meta: bits & 8 != 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    Back,
    Forward,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MouseKind {
    Move,
    Down(MouseButton),
    Up(MouseButton),
    /// How far to scroll in device pixels: positive dy = down, dx = right.
    Wheel {
        dx: f32,
        dy: f32,
    },
    /// Pointer left the viewport.
    Leave,
}

/// A mouse event in viewport device-pixel coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MouseInput {
    pub kind: MouseKind,
    pub x: f32,
    pub y: f32,
    pub mods: Modifiers,
    /// 1 = single click, 2 = double click, ...
    pub click_count: u32,
    /// Buttons currently held (for drags): bit0 left, bit1 middle, bit2 right.
    pub buttons: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Char(char),
    Enter,
    Tab,
    BackTab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    F(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyInput {
    pub key: Key,
    pub mods: Modifiers,
}

impl KeyInput {
    pub fn new(key: Key) -> Self {
        KeyInput {
            key,
            mods: Modifiers::NONE,
        }
    }
    pub fn ctrl(c: char) -> Self {
        KeyInput {
            key: Key::Char(c),
            mods: Modifiers {
                ctrl: true,
                ..Modifiers::NONE
            },
        }
    }
    pub fn is_char(&self, c: char) -> bool {
        self.key == Key::Char(c) && !self.mods.ctrl && !self.mods.alt && !self.mods.meta
    }
}
