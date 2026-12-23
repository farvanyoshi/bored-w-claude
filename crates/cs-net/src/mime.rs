//! The type of a response, from its `Content-Type` headers (MIME Sniffing
//! and Fetch, "extract a MIME type"): of several types the last one counts,
//! and what isn't a type doesn't.

use crate::http::Headers;

#[derive(Clone, Debug, PartialEq)]
pub struct Mime {
    /// `type/subtype`, in lower case.
    pub essence: String,
    pub charset: Option<String>,
}

impl std::fmt::Display for Mime {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.essence)?;
        match &self.charset {
            Some(c) => write!(f, ";charset={c}"),
            None => Ok(()),
        }
    }
}

const SPACE: [char; 4] = [' ', '\t', '\r', '\n'];

fn is_token(s: &str) -> bool {
    let ok = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
    !s.is_empty() && s.bytes().all(ok)
}

/// Where the quoted string that starts `s` ends, and what it says.
fn quoted(s: &str) -> (usize, String) {
    let mut out = String::new();
    let mut chars = s.char_indices().skip(1);
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return (i + 1, out),
            '\\' => out.push(chars.next().map_or('\\', |(_, c)| c)),
            _ => out.push(c),
        }
    }
    (s.len(), out)
}

impl Mime {
    pub fn parse(s: &str) -> Option<Mime> {
        let s = s.trim_matches(SPACE);
        let end = s.find(';').unwrap_or(s.len());
        let (kind, sub) = s[..end].trim_end_matches(SPACE).split_once('/')?;
        if !is_token(kind) || !is_token(sub) {
            return None;
        }
        let mut charset = None;
        let mut rest = &s[end..];
        while let Some(r) = rest.strip_prefix(';') {
            let r = r.trim_start_matches(SPACE);
            let at = r.find([';', '=']).unwrap_or(r.len());
            let (name, r) = r.split_at(at);
            let Some(r) = r.strip_prefix('=') else {
                rest = r;
                continue;
            };
            let (end, quote) = if r.starts_with('"') {
                let (end, v) = quoted(r);
                (end, Some(v))
            } else {
                (0, None)
            };
            let end = r[end..].find(';').map_or(r.len(), |i| end + i);
            let value = quote.unwrap_or_else(|| r[..end].trim_end_matches(SPACE).to_string());
            rest = &r[end..];
            if name.eq_ignore_ascii_case("charset") && charset.is_none() && !value.is_empty() {
                charset = Some(value);
            }
        }
        Some(Mime {
            essence: s[..kind.len() + 1 + sub.len()].to_ascii_lowercase(),
            charset,
        })
    }

    /// The type that `headers` give.
    pub fn of(headers: &Headers) -> Option<Mime> {
        let all: Vec<&str> = headers.get_all("content-type").collect();
        let mut found: Option<Mime> = None;
        // (the charset stays while the type is the same)
        for m in split(&all.join(", ")).into_iter().filter_map(Mime::parse) {
            if m.essence == "*/*" {
                continue;
            }
            let charset = m.charset.or_else(|| {
                let same = found.take().filter(|f| f.essence == m.essence);
                same.and_then(|f| f.charset)
            });
            found = Some(Mime {
                essence: m.essence,
                charset,
            });
        }
        found
    }
}

/// The values of a header, at the commas outside quoted strings.
fn split(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut at) = (0, 0);
    while let Some(i) = s[at..].find([',', '"']) {
        at += i;
        if s[at..].starts_with('"') {
            at += quoted(&s[at..]).0;
        } else {
            out.push(&s[start..at]);
            at += 1;
            start = at;
        }
    }
    out.push(&s[start..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cases of web-platform-tests' fetch/content-type.
    #[test]
    fn the_last_type_counts() {
        for (values, want) in [
            (&["text/HTML; charset=utf-8"][..], "text/html;charset=utf-8"),
            (&["text/html;\";charset=gbk"], "text/html;charset=gbk"),
            (
                &["text/html;charset=\"a\\\"b\";x"],
                "text/html;charset=a\"b",
            ),
            (&["text/html;charset=\"gbk"], "text/html;charset=gbk"),
            (&["text/html;charset=a;charset=b"], "text/html;charset=a"),
            (&["text/html\u{c}"], "-"),
            (&["\"text/html\""], "-"),
            (&["text/ html"], "-"),
            (&["text /html"], "-"),
            (&["text"], "-"),
            (&[""], "-"),
            (&[], "-"),
            (&["x/x", "text/html"], "text/html"),
            (&["text/html, x/x"], "x/x"),
            (&["x/x;charset=gbk", "text/html"], "text/html"),
            (
                &["text/html;charset=gbk", "text/html"],
                "text/html;charset=gbk",
            ),
            (&["text/html;\"", "x/x"], "text/html"),
            (&["text/html", "", "*/*", "error"], "text/html"),
            (&["text/html;charset=gbk", "x/x", "text/html"], "text/html"),
            (
                &[
                    "x/x;\"",
                    "x/y;\\\"",
                    "text/html;charset=gbk;\"",
                    "text/html",
                ],
                "text/html",
            ),
        ] {
            let h = values
                .iter()
                .map(|v| ("Content-Type".into(), v.to_string()));
            let got = Mime::of(&Headers(h.collect()));
            let got = got.map_or("-".to_string(), |m| m.to_string());
            assert_eq!(got, want, "{values:?}");
        }
    }
}
