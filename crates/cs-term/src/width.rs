//! Display width of characters in terminal cells (a compact wcwidth).

use crate::width_table::{WIDE, ZERO};

/// Width in cells: 0 for combining/zero-width, 2 for East Asian wide and
/// most emoji, 1 otherwise. Control characters count as 0.
pub fn char_width(c: char) -> usize {
    let cp = c as u32;
    if cp < 0x20 || (0x7F..0xA0).contains(&cp) {
        return 0;
    }
    if cp < 0x300 && cp != 0xAD {
        return 1;
    }
    if in_ranges(cp, ZERO) {
        return 0;
    }
    if in_ranges(cp, WIDE) {
        2
    } else {
        1
    }
}

pub fn str_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

fn in_ranges(cp: u32, ranges: &[(u32, u32)]) -> bool {
    // ranges are sorted; binary search
    let mut lo = 0;
    let mut hi = ranges.len();
    while lo < hi {
        let mid = (lo + hi) / 2;
        let (a, b) = ranges[mid];
        if cp < a {
            hi = mid;
        } else if cp > b {
            lo = mid + 1;
        } else {
            return true;
        }
    }
    false
}

/// Truncate `s` to at most `max` cells, appending `…` if cut.
pub fn truncate(s: &str, max: usize) -> String {
    if str_width(s) <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut w = 0;
    for c in s.chars() {
        let cw = char_width(c);
        if w + cw > max - 1 {
            break;
        }
        out.push(c);
        w += cw;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn widths() {
        assert_eq!(str_width("abc"), 3);
        assert_eq!(str_width("日本"), 4);
        assert_eq!(str_width("e\u{301}"), 1);
        // Tamil, Khmer, a soft hyphen
        assert_eq!(str_width("நீ"), 1);
        assert_eq!(str_width("ខ្មែ"), 3);
        assert_eq!(str_width("a\u{ad}b"), 2);
        assert_eq!(truncate("hello world", 6), "hello…");
        assert_eq!(truncate("日本語", 4), "日…");
    }
}
