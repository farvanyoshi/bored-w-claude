//! tmux passthrough: tmux swallows escape sequences it doesn't understand
//! (image protocols among them) unless they are wrapped in its DCS
//! passthrough envelope, which it forwards to the outer terminal when the
//! `allow-passthrough` option is on.

/// Wrap one escape sequence as `ESC P tmux ; … ESC \`, doubling every ESC
/// inside it.
pub fn wrap(seq: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(b"\x1bPtmux;");
    for &b in seq {
        if b == 0x1b {
            out.push(0x1b);
        }
        out.push(b);
    }
    out.extend_from_slice(b"\x1b\\");
}

/// Undo [`wrap`] for every passthrough envelope in `data`, leaving other
/// bytes alone (used by tests and the virtual terminal).
pub fn unwrap_all(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if data[i..].starts_with(b"\x1bPtmux;") {
            let mut j = i + 7;
            while j < data.len() {
                if data[j] == 0x1b {
                    match data.get(j + 1) {
                        Some(0x1b) => {
                            out.push(0x1b);
                            j += 2;
                            continue;
                        }
                        Some(b'\\') => {
                            j += 2;
                            break;
                        }
                        _ => {}
                    }
                }
                out.push(data[j]);
                j += 1;
            }
            i = j;
        } else {
            out.push(data[i]);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let seq = b"\x1b_Ga=T;AAAA\x1b\\";
        let mut w = Vec::new();
        wrap(seq, &mut w);
        assert_eq!(w, b"\x1bPtmux;\x1b\x1b_Ga=T;AAAA\x1b\x1b\\\x1b\\");
        let mut both = b"x".to_vec();
        both.extend_from_slice(&w);
        both.extend_from_slice(b"\x1b[1;1Hy");
        assert_eq!(unwrap_all(&both), [&b"x"[..], seq, b"\x1b[1;1Hy"].concat());
    }
}
