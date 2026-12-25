//! JavaScript that is part of the program, without what only its authors
//! need: [`lean_js!`](crate::lean_js) drops indentation and the lines that
//! are comments while the program is compiled. Line numbers stay.

/// The next line of `s` from `at`: where its text starts and ends, with the
/// line break. Empty but for the break if it is a comment.
const fn line(s: &[u8], at: usize) -> (usize, usize, bool) {
    let mut from = at;
    while from < s.len() && (s[from] == b' ' || s[from] == b'\t') {
        from += 1;
    }
    let mut to = from;
    while to < s.len() && s[to] != b'\n' {
        to += 1;
    }
    let comment = from + 1 < s.len() && s[from] == b'/' && s[from + 1] == b'/';
    (from, to, comment)
}

/// How long [`lean`] makes `s`.
pub const fn lean_len(s: &str) -> usize {
    let s = s.as_bytes();
    let (mut at, mut n) = (0, 0);
    while at < s.len() {
        let (from, to, comment) = line(s, at);
        if !comment {
            n += to - from;
        }
        if to < s.len() {
            n += 1;
        }
        at = to + 1;
    }
    n
}

/// `s` without indentation and comment lines. (So it must not have a string
/// of several lines.)
pub const fn lean<const N: usize>(s: &str) -> [u8; N] {
    let s = s.as_bytes();
    let mut out = [b'\n'; N];
    let (mut at, mut n) = (0, 0);
    while at < s.len() {
        let (mut from, to, comment) = line(s, at);
        while from < to && !comment {
            out[n] = s[from];
            (from, n) = (from + 1, n + 1);
        }
        if to < s.len() {
            n += 1;
        }
        at = to + 1;
    }
    out
}

/// The text of a JavaScript file next to this one, without indentation and
/// comment lines.
#[macro_export]
macro_rules! lean_js {
    ($file:literal) => {{
        const FULL: &str = include_str!($file);
        #[allow(long_running_const_eval)]
        static LEAN: [u8; $crate::lean::lean_len(FULL)] = $crate::lean::lean(FULL);
        const TEXT: &str = match std::str::from_utf8(&LEAN) {
            Ok(s) => s,
            Err(_) => panic!("not UTF-8"),
        };
        TEXT
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_goes() {
        const S: &str = "// one\n  let a = 1; // two\n\n\t// é\n  é / /b/;\n  //";
        const L: [u8; lean_len(S)] = lean(S);
        assert_eq!(
            std::str::from_utf8(&L),
            Ok("\nlet a = 1; // two\n\n\né / /b/;\n")
        );
    }
}
