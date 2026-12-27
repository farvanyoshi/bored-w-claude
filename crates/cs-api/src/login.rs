//! Filling in a login the user picked (see [`crate::Tab::fill_login`]).

/// Fills the sign-in form of the document it runs in, if that document's
/// origin is `origin`. It answers `filled` (a password, and the user name if
/// there is a field for it), `user` (the first step of a sign-in: the name
/// only), `nothing` (no field for either) or `moved` (another page by now).
///
/// The check is part of the script, so no navigation can come between it and
/// the filling. (`window.location` can't be replaced by a page.)
pub fn fill_script(origin: &str, user: &str, password: &str) -> String {
    format!(
        "{}({},{},{})",
        include_str!("login.js").trim_end(),
        quoted(origin),
        quoted(user),
        quoted(password)
    )
}

/// `s` as a JavaScript string literal, with nothing in it but letters,
/// digits and escapes.
fn quoted(s: &str) -> String {
    let mut out = String::from("\"");
    for unit in s.encode_utf16() {
        match char::from_u32(u32::from(unit)) {
            Some(c) if c.is_ascii_alphanumeric() => out.push(c),
            _ => out.push_str(&format!("\\u{unit:04x}")),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_stays_a_string() {
        assert_eq!(quoted("a1\"\\\n"), r#""a1\u0022\u005c\u000a""#);
        assert_eq!(quoted("😀"), r#""\ud83d\ude00""#);
        let script = fill_script("https://a.example", "u", "\");alert(1)//");
        assert!(!script.contains("alert(1)"), "{script}");
    }
}
