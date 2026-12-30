//! Which rendering mode a doctype asks for (HTML Standard §13.2.6.4.1).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    NoQuirks,
    /// "Limited-quirks", also called almost standards mode.
    Limited,
    Quirks,
}

/// Public identifiers from before the standards. They match as prefixes,
/// in any case.
const QUIRKY: &[&str] = &[
    "+//silmaril//dtd html pro v0r11 19970101//",
    "-//as//dtd html 3.0 aswedit + extensions//",
    "-//advasoft ltd//dtd html 3.0 aswedit + extensions//",
    "-//ietf//dtd html 2.0 level 1//",
    "-//ietf//dtd html 2.0 level 2//",
    "-//ietf//dtd html 2.0 strict level 1//",
    "-//ietf//dtd html 2.0 strict level 2//",
    "-//ietf//dtd html 2.0 strict//",
    "-//ietf//dtd html 2.0//",
    "-//ietf//dtd html 2.1e//",
    "-//ietf//dtd html 3.0//",
    "-//ietf//dtd html 3.2 final//",
    "-//ietf//dtd html 3.2//",
    "-//ietf//dtd html 3//",
    "-//ietf//dtd html level 0//",
    "-//ietf//dtd html level 1//",
    "-//ietf//dtd html level 2//",
    "-//ietf//dtd html level 3//",
    "-//ietf//dtd html strict level 0//",
    "-//ietf//dtd html strict level 1//",
    "-//ietf//dtd html strict level 2//",
    "-//ietf//dtd html strict level 3//",
    "-//ietf//dtd html strict//",
    "-//ietf//dtd html//",
    "-//metrius//dtd metrius presentational//",
    "-//microsoft//dtd internet explorer 2.0 html strict//",
    "-//microsoft//dtd internet explorer 2.0 html//",
    "-//microsoft//dtd internet explorer 2.0 tables//",
    "-//microsoft//dtd internet explorer 3.0 html strict//",
    "-//microsoft//dtd internet explorer 3.0 html//",
    "-//microsoft//dtd internet explorer 3.0 tables//",
    "-//netscape comm. corp.//dtd html//",
    "-//netscape comm. corp.//dtd strict html//",
    "-//o'reilly and associates//dtd html 2.0//",
    "-//o'reilly and associates//dtd html extended 1.0//",
    "-//o'reilly and associates//dtd html extended relaxed 1.0//",
    "-//sq//dtd html 2.0 hotmetal + extensions//",
    "-//softquad software//dtd hotmetal pro 6.0::19990601::extensions to html 4.0//",
    "-//softquad//dtd hotmetal pro 4.0::19971010::extensions to html 4.0//",
    "-//spyglass//dtd html 2.0 extended//",
    "-//sun microsystems corp.//dtd hotjava html//",
    "-//sun microsystems corp.//dtd hotjava strict html//",
    "-//w3c//dtd html 3 1995-03-24//",
    "-//w3c//dtd html 3.2 draft//",
    "-//w3c//dtd html 3.2 final//",
    "-//w3c//dtd html 3.2//",
    "-//w3c//dtd html 3.2s draft//",
    "-//w3c//dtd html 4.0 frameset//",
    "-//w3c//dtd html 4.0 transitional//",
    "-//w3c//dtd html experimental 19960712//",
    "-//w3c//dtd html experimental 970421//",
    "-//w3c//dtd w3 html//",
    "-//w3o//dtd w3 html 3.0//",
    "-//webtechs//dtd mozilla html 2.0//",
    "-//webtechs//dtd mozilla html//",
];

/// The name, public and system identifiers, and mode of the doctype whose
/// text after `<!doctype` is `text`. `closed`: a `>` ended it, not the end
/// of the file.
pub fn parse(text: &str, closed: bool) -> (String, [String; 2], Mode) {
    let text = text.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let end = text
        .find(|c: char| c.is_ascii_whitespace())
        .unwrap_or(text.len());
    let name = text[..end].to_ascii_lowercase();
    let ids = ids(&text[end..]);
    let mode = match ids {
        Some((public, system)) if closed && name == "html" => mode(public, system),
        _ => Mode::Quirks,
    };
    let (public, system) = ids.unwrap_or_default();
    let ids = [public, system].map(|i| i.unwrap_or("").to_string());
    (name, ids, mode)
}

/// A quoted string at the start of `s`, and what follows it.
fn quoted(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let q = s.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    s[1..].split_once(q)
}

/// The public and system identifiers; nothing if they are malformed.
pub(crate) fn ids(s: &str) -> Option<(Option<&str>, Option<&str>)> {
    let s = s.trim_ascii();
    if s.is_empty() {
        return Some((None, None));
    }
    let (word, rest) = s.split_at_checked(6)?;
    if word.eq_ignore_ascii_case("system") {
        return Some((None, Some(quoted(rest)?.0)));
    }
    if !word.eq_ignore_ascii_case("public") {
        return None;
    }
    let (public, rest) = quoted(rest)?;
    if rest.trim_ascii().is_empty() {
        return Some((Some(public), None));
    }
    Some((Some(public), Some(quoted(rest)?.0)))
}

fn mode(public: Option<&str>, system: Option<&str>) -> Mode {
    let p = public.unwrap_or("").to_ascii_lowercase();
    let starts = |list: &[&str]| list.iter().any(|x| p.starts_with(x));
    let html4 = starts(&[
        "-//w3c//dtd html 4.01 frameset//",
        "-//w3c//dtd html 4.01 transitional//",
    ]);
    let whole = [
        "-//w3o//dtd w3 html strict 3.0//en//",
        "-/w3c/dtd html 4.0 transitional/en",
        "html",
    ];
    let ibm = "http://www.ibm.com/data/dtd/v11/ibmxhtml1-transitional.dtd";
    if whole.contains(&p.as_str())
        || system.is_some_and(|s| s.eq_ignore_ascii_case(ibm))
        || starts(QUIRKY)
        || (html4 && system.is_none())
    {
        Mode::Quirks
    } else if html4
        || starts(&[
            "-//w3c//dtd xhtml 1.0 frameset//",
            "-//w3c//dtd xhtml 1.0 transitional//",
        ])
    {
        Mode::Limited
    } else {
        Mode::NoQuirks
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes() {
        let xhtml = r#" html PUBLIC "-//W3C//DTD XHTML 1.0 Transitional//EN" "http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd""#;
        let html4 = r#" HTML PUBLIC "-//W3C//DTD HTML 4.01 Transitional//EN""#;
        for (text, want) in [
            (" html", Mode::NoQuirks),
            ("html", Mode::NoQuirks),
            (" HTML ", Mode::NoQuirks),
            (r#" html SYSTEM "about:legacy-compat""#, Mode::NoQuirks),
            (
                r#" HTML PUBLIC "-//W3C//DTD HTML 4.01//EN""#,
                Mode::NoQuirks,
            ),
            (xhtml, Mode::Limited),
            (&format!("{html4} 'x.dtd'"), Mode::Limited),
            (html4, Mode::Quirks),
            (r#" html PUBLIC "-//IETF//DTD HTML 2.0//EN""#, Mode::Quirks),
            (" html PUBLIC", Mode::Quirks),
            (r#" html PUBLIC "x"#, Mode::Quirks),
            (" html é→é→", Mode::Quirks),
            (" svg", Mode::Quirks),
            ("", Mode::Quirks),
        ] {
            assert_eq!(parse(text, true).2, want, "{text}");
        }
        assert_eq!(
            parse(" html", false),
            ("html".into(), Default::default(), Mode::Quirks)
        );
        assert_eq!(
            parse(" x PUBLIC 'p' 's'", true).1,
            ["p".to_string(), "s".to_string()]
        );
    }
}
