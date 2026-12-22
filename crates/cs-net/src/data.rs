//! `data:` URLs (RFC 2397 as profiled by the WHATWG Fetch standard).

use crate::http::{ErrorKind, Headers, NetError, Response};
use crate::url::{percent_decode, Url};

pub fn load_data_url(url: &Url) -> Result<Response, NetError> {
    // Everything after "data:" (path + query), without the fragment.
    let mut s = url.path.clone();
    if let Some(q) = &url.query {
        s.push('?');
        s.push_str(q);
    }
    let comma = s
        .find(',')
        .ok_or_else(|| NetError::new(ErrorKind::Protocol, "data: URL without a comma"))?;
    let (meta, payload) = (&s[..comma], &s[comma + 1..]);
    // The Fetch standard's data: URL processor: the MIME type is taken as
    // written (only the body is percent-decoded), and it says base64 when
    // it ends in ';', any spaces, then "base64".
    let mut mime = meta
        .trim_matches(|c: char| c.is_ascii_whitespace())
        .to_string();
    let base64 = mime
        .to_ascii_lowercase()
        .strip_suffix("base64")
        .is_some_and(|rest| rest.trim_end_matches(' ').ends_with(';'));
    if base64 {
        mime.truncate(mime.len() - "base64".len());
        let without_semicolon = mime.trim_end_matches(' ').len() - 1;
        mime.truncate(without_semicolon);
    }
    if mime.starts_with(';') {
        mime.insert_str(0, "text/plain");
    }
    if !is_mime_type(&mime) {
        mime = "text/plain;charset=US-ASCII".into();
    }
    let raw = percent_decode(payload);
    let body = if base64 {
        cs_codec::base64::decode(&raw)
            .ok_or_else(|| NetError::new(ErrorKind::Protocol, "invalid base64 in data: URL"))?
    } else {
        raw
    };
    Ok(Response {
        space: crate::Space::Public,
        url: url.clone(),
        status: 200,
        status_text: "OK".into(),
        headers: Headers(vec![("content-type".into(), mime)]),
        body,
        redirected: false,
    })
}

/// Does `s` start with `type/subtype`, both HTTP tokens (as "parse a MIME
/// type" requires before any parameters)?
fn is_mime_type(s: &str) -> bool {
    let essence = s.split(';').next().unwrap_or("");
    let essence = essence.trim_end_matches([' ', '\t', '\n', '\r']);
    let token = |t: &str| {
        !t.is_empty()
            && t.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
    };
    essence
        .split_once('/')
        .is_some_and(|(t, sub)| token(t) && token(sub))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn data_urls() {
        let r =
            load_data_url(&Url::parse("data:text/html;charset=utf-8,%3Cb%3Ehi%3C%2Fb%3E").unwrap())
                .unwrap();
        assert_eq!(r.body, b"<b>hi</b>");
        assert_eq!(r.mime(), "text/html");
        let r = load_data_url(&Url::parse("data:image/png;base64,iVBORw0KGgo=").unwrap()).unwrap();
        assert_eq!(&r.body[..4], b"\x89PNG");
        let r = load_data_url(&Url::parse("data:,Hello%2C%20World!").unwrap()).unwrap();
        assert_eq!(r.body, b"Hello, World!");
        assert_eq!(r.mime(), "text/plain");
    }

    /// The MIME type the way the Fetch standard's data: URL processor
    /// reads it: spaces may come before "base64"; the type is taken as
    /// written, not percent-decoded; one that starts with ';' is
    /// text/plain, and one that isn't a MIME type is
    /// text/plain;charset=US-ASCII.
    #[test]
    fn mime_types_as_in_fetch() {
        let mut wrong = Vec::new();
        for (url, ct, body) in [
            ("data:text/plain; base64,SGk=", "text/plain", "Hi"),
            ("data:text/plain;  BASE64,SGk=", "text/plain", "Hi"),
            ("data:;base64,SGk=", "text/plain;charset=US-ASCII", "Hi"),
            ("data:;charset=utf-8,x", "text/plain;charset=utf-8", "x"),
            ("data:garbage,x", "text/plain;charset=US-ASCII", "x"),
            ("data:text/html%3Bbase64,PGI+", "text/html%3Bbase64", "PGI+"),
            ("data:,x", "text/plain;charset=US-ASCII", "x"),
            (
                "data: text/html ;charset=utf-8,<b>",
                "text/html ;charset=utf-8",
                "<b>",
            ),
        ] {
            match load_data_url(&Url::parse(url).unwrap()) {
                Ok(r) if r.content_type() == Some(ct) && r.body == body.as_bytes() => {}
                Ok(r) => wrong.push(format!(
                    "{url}: {:?} {:?}, expected {ct:?} {body:?}",
                    r.content_type(),
                    String::from_utf8_lossy(&r.body)
                )),
                Err(e) => wrong.push(format!("{url}: {e}")),
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}
