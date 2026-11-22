//! Text decoding: UTF-8, UTF-16 and windows-1252 (which per the WHATWG
//! Encoding Standard is also what `iso-8859-1`, `latin1` and `us-ascii`
//! mean on the web), plus charset sniffing.

/// windows-1252 code points for bytes 0x80..=0x9F.
const CP1252_HIGH: [u16; 32] = [
    0x20AC, 0x0081, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039,
    0x0152, 0x008D, 0x017D, 0x008F, 0x0090, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
    0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x009D, 0x017E, 0x0178,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    Windows1252,
}

impl Encoding {
    /// Map an encoding label (case-insensitive) to an encoding we support.
    pub fn for_label(label: &str) -> Option<Encoding> {
        let l = label.trim().trim_matches('"').to_ascii_lowercase();
        Some(match l.as_str() {
            "utf-8" | "utf8" | "unicode-1-1-utf-8" | "x-unicode20utf8" => Encoding::Utf8,
            "utf-16le" | "utf-16" | "ucs-2" | "unicode" => Encoding::Utf16Le,
            "utf-16be" | "unicodefffe" => Encoding::Utf16Be,
            "windows-1252" | "cp1252" | "x-cp1252" | "iso-8859-1" | "iso8859-1" | "latin1"
            | "l1" | "us-ascii" | "ascii" | "iso-8859-15" | "iso8859-15" | "latin-9"
            | "ansi_x3.4-1968" | "cp819" | "ibm819" => Encoding::Windows1252,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf16Le => "UTF-16LE",
            Encoding::Utf16Be => "UTF-16BE",
            Encoding::Windows1252 => "windows-1252",
        }
    }
}

pub fn decode(bytes: &[u8], enc: Encoding) -> String {
    match enc {
        Encoding::Utf8 => {
            let b = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
            String::from_utf8_lossy(b).into_owned()
        }
        Encoding::Windows1252 => bytes
            .iter()
            .map(|&b| {
                if (0x80..0xA0).contains(&b) {
                    char::from_u32(CP1252_HIGH[(b - 0x80) as usize] as u32).unwrap_or('\u{FFFD}')
                } else {
                    b as char
                }
            })
            .collect(),
        Encoding::Utf16Le | Encoding::Utf16Be => {
            let le = enc == Encoding::Utf16Le;
            let mut units: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|c| {
                    if le {
                        u16::from_le_bytes([c[0], c[1]])
                    } else {
                        u16::from_be_bytes([c[0], c[1]])
                    }
                })
                .collect();
            if units.first() == Some(&0xFEFF) {
                units.remove(0);
            }
            let mut s = String::from_utf16_lossy(&units);
            // a byte left over is an error, the same one as a lone lead
            // surrogate just before it
            let lead = units.last().is_some_and(|u| (0xD800..0xDC00).contains(u));
            if bytes.len() % 2 == 1 && !lead {
                s.push('\u{FFFD}');
            }
            s
        }
    }
}

/// `charset=` parameter of a Content-Type value.
pub fn content_type_charset(ct: &str) -> Option<&str> {
    ct.split(';').skip(1).find_map(|p| {
        let (k, v) = p.split_once('=')?;
        if k.trim().eq_ignore_ascii_case("charset") {
            Some(v.trim().trim_matches('"'))
        } else {
            None
        }
    })
}

/// Look for `<meta charset>` / `<meta http-equiv content="...charset=...">`
/// in the first 1024 bytes (simplified prescan).
pub fn prescan_meta(bytes: &[u8]) -> Option<Encoding> {
    let head = &bytes[..bytes.len().min(1024)];
    let s = String::from_utf8_lossy(head).to_ascii_lowercase();
    let mut pos = 0;
    while let Some(i) = s[pos..].find("<meta") {
        let start = pos + i;
        let end = s[start..].find('>').map(|e| start + e).unwrap_or(s.len());
        let tag = &s[start..end];
        if let Some(c) = tag.find("charset") {
            let rest = tag[c + 7..]
                .trim_start()
                .trim_start_matches('=')
                .trim_start();
            let rest = rest.trim_start_matches(['"', '\'']);
            let val: String = rest
                .chars()
                .take_while(|c| {
                    c.is_ascii_alphanumeric() || *c == '-' || *c == '_' || *c == ':' || *c == '.'
                })
                .collect();
            if let Some(e) = Encoding::for_label(&val) {
                // a meta charset of utf-16 means utf-8 (the page was decoded as ASCII-compatible)
                return Some(if matches!(e, Encoding::Utf16Le | Encoding::Utf16Be) {
                    Encoding::Utf8
                } else {
                    e
                });
            }
        }
        pos = end;
    }
    None
}

/// Decide how to decode an HTML document: BOM, then the Content-Type
/// header, then a meta prescan, then UTF-8 if valid else windows-1252.
pub fn sniff_html(bytes: &[u8], content_type: Option<&str>) -> Encoding {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Encoding::Utf8;
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return Encoding::Utf16Le;
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return Encoding::Utf16Be;
    }
    if let Some(e) = content_type
        .and_then(content_type_charset)
        .and_then(Encoding::for_label)
    {
        return e;
    }
    if let Some(e) = prescan_meta(bytes) {
        return e;
    }
    if std::str::from_utf8(&bytes[..bytes.len().min(64 * 1024)]).is_ok()
        || bytes.len() > 64 * 1024 && std::str::from_utf8(bytes).is_ok()
    {
        Encoding::Utf8
    } else {
        Encoding::Windows1252
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decoding() {
        assert_eq!(decode(b"caf\xe9 \x80", Encoding::Windows1252), "café €");
        assert_eq!(
            decode(&[0xFF, 0xFE, b'h', 0, b'i', 0], Encoding::Utf16Le),
            "hi"
        );
        assert_eq!(
            sniff_html(b"<meta charset=\"ISO-8859-1\"><p>", None),
            Encoding::Windows1252
        );
        assert_eq!(
            sniff_html(b"<p>x", Some("text/html; charset=utf-8")),
            Encoding::Utf8
        );
        assert_eq!(
            sniff_html(
                b"<meta http-equiv=\"Content-Type\" content=\"text/html; charset=windows-1252\">",
                None
            ),
            Encoding::Windows1252
        );
        assert_eq!(sniff_html(b"caf\xe9", None), Encoding::Windows1252);
    }

    /// A byte left over at the end of UTF-16 text is an error, which the
    /// Encoding Standard's decoder turns into U+FFFD (one, also when a
    /// lone lead surrogate comes just before it), not nothing.
    #[test]
    fn utf16_with_a_byte_left_over() {
        let mut wrong = Vec::new();
        for (bytes, enc, want) in [
            (&b"h\0i\0!"[..], Encoding::Utf16Le, "hi\u{FFFD}"),
            (&b"\0h\0i\0"[..], Encoding::Utf16Be, "hi\u{FFFD}"),
            (&b"!"[..], Encoding::Utf16Le, "\u{FFFD}"),
            (&[0x00, 0xD8, 0x41][..], Encoding::Utf16Le, "\u{FFFD}"),
            (&[0xFF, 0xFE, 0x41][..], Encoding::Utf16Le, "\u{FFFD}"),
            (&b"h\0i\0"[..], Encoding::Utf16Le, "hi"),
            (
                &[0x00, 0xD8, 0x68, 0x00][..],
                Encoding::Utf16Le,
                "\u{FFFD}h",
            ),
        ] {
            let got = decode(bytes, enc);
            if got != want {
                wrong.push(format!("{bytes:?} as {enc:?}: {got:?}, expected {want:?}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}
