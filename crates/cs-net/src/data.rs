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
    let meta_dec = String::from_utf8_lossy(&percent_decode(meta)).into_owned();
    let mut mime = meta_dec.trim().to_string();
    let base64 = mime.to_ascii_lowercase().trim_end().ends_with(";base64");
    if base64 {
        let l = mime.len() - ";base64".len();
        mime.truncate(l);
    }
    let mime = mime.trim().to_string();
    let mime = if mime.is_empty() || mime.starts_with(';') {
        format!("text/plain{mime};charset=US-ASCII").replace(";;", ";")
    } else {
        mime
    };
    let raw = percent_decode(payload);
    let body = if base64 {
        cs_codec::base64::decode(&raw)
            .ok_or_else(|| NetError::new(ErrorKind::Protocol, "invalid base64 in data: URL"))?
    } else {
        raw
    };
    Ok(Response {
        url: url.clone(),
        status: 200,
        status_text: "OK".into(),
        headers: Headers(vec![("content-type".into(), mime)]),
        body,
        redirected: false,
    })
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
}
