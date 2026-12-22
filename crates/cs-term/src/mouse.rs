//! SGR (1006) mouse report decoding.

use cs_api::Modifiers;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermButton {
    Left,
    Middle,
    Right,
    Back,
    Forward,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermMouseKind {
    Press(TermButton),
    Release(TermButton),
    /// Movement with no button held.
    Motion,
    /// Movement while a button is held.
    Drag(TermButton),
    /// The pointer left the window (kitty, SGR-Pixels); no position.
    Leave,
    /// Wheel notches: dy > 0 scrolls down, dx > 0 scrolls right.
    Wheel {
        dx: i32,
        dy: i32,
    },
}

/// A mouse report. `x`/`y` are 0-based cells — or pixels when SGR-Pixels
/// mode (1016) is active; the caller knows which mode it enabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TermMouse {
    pub kind: TermMouseKind,
    pub x: u32,
    pub y: u32,
    pub mods: Modifiers,
}

/// Decode `CSI < b ; x ; y M` (press/motion) or `... m` (release).
pub fn decode_sgr(b: u32, x: u32, y: u32, press: bool) -> Option<TermMouse> {
    let mods = Modifiers {
        shift: b & 4 != 0,
        alt: b & 8 != 0,
        ctrl: b & 16 != 0,
        meta: false,
    };
    let low = b & 3;
    let motion = b & 32 != 0;
    if b & 256 != 0 {
        // kitty: "all other bits should be ignored"
        return Some(TermMouse {
            kind: TermMouseKind::Leave,
            x: 0,
            y: 0,
            mods: Modifiers::NONE,
        });
    }
    if b & 64 != 0 && !press {
        return None; // a wheel has no release: don't count the notch twice
    }
    let kind = if b & 64 != 0 {
        match low {
            0 => TermMouseKind::Wheel { dx: 0, dy: -1 },
            1 => TermMouseKind::Wheel { dx: 0, dy: 1 },
            2 => TermMouseKind::Wheel { dx: -1, dy: 0 },
            _ => TermMouseKind::Wheel { dx: 1, dy: 0 },
        }
    } else {
        let button = if b & 128 != 0 {
            match low {
                0 => TermButton::Back,
                1 => TermButton::Forward,
                _ => return None,
            }
        } else {
            match low {
                0 => TermButton::Left,
                1 => TermButton::Middle,
                2 => TermButton::Right,
                _ => {
                    // 3 = no button
                    return Some(TermMouse {
                        kind: TermMouseKind::Motion,
                        x: x.saturating_sub(1),
                        y: y.saturating_sub(1),
                        mods,
                    });
                }
            }
        };
        if motion {
            TermMouseKind::Drag(button)
        } else if press {
            TermMouseKind::Press(button)
        } else {
            TermMouseKind::Release(button)
        }
    };
    Some(TermMouse {
        kind,
        x: x.saturating_sub(1),
        y: y.saturating_sub(1),
        mods,
    })
}
