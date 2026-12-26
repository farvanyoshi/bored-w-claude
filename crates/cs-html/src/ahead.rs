//! What the rest of a document will load, for a parser that waits for a
//! script.

use cs_dom::Attr;

use crate::tokenizer::{RawKind, Token, Tokenizer};

/// The start tags of the `<script>`s and `<link>`s in `html`, up to `most`
/// or up to where a tag changes what addresses or requests mean (`<base>`, a
/// policy in a `<meta>`).
pub fn scan(html: &str, most: usize) -> Vec<(String, Vec<Attr>)> {
    let mut tokens = Tokenizer::new(html);
    let mut found = Vec::new();
    // what is in a template loads nothing
    let mut templates = 0usize;
    while found.len() < most {
        let (name, attrs) = match tokens.next_token() {
            Token::Eof => break,
            Token::EndTag { name } if name == "template" => {
                templates = templates.saturating_sub(1);
                continue;
            }
            Token::StartTag { name, attrs, .. } => (name, attrs),
            _ => continue,
        };
        match name.as_str() {
            "title" | "textarea" => tokens.set_raw(&name, RawKind::RcData),
            "script" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "noscript" => {
                tokens.set_raw(&name, RawKind::RawText)
            }
            "plaintext" => break,
            _ => {}
        }
        match name.as_str() {
            "template" => templates += 1,
            "base" => break,
            "meta" if attrs.iter().any(is_policy) => break,
            "script" | "link" if templates == 0 => found.push((name, attrs)),
            _ => {}
        }
    }
    found
}

fn is_policy(a: &Attr) -> bool {
    let is = |v: &str| a.value.trim().eq_ignore_ascii_case(v);
    match a.name.as_str() {
        "http-equiv" => is("content-security-policy"),
        "name" => is("referrer"),
        _ => false,
    }
}

#[test]
fn finds_what_loads() {
    let html = "x</p><!-- <script src=no> --><script src=a>'<link href=no>'</script>\
        <template><script src=no></script></template><noscript><link href=no></noscript>\
        <LINK REL=stylesheet HREF=b><base href=/><script src=no></script>";
    let found: Vec<_> = scan(html, 9)
        .into_iter()
        .map(|(n, a)| (n, a.last().map(|a| a.value.clone()).unwrap_or_default()))
        .collect();
    let want = [("script", "a"), ("link", "b")].map(|(n, v)| (n.into(), v.into()));
    assert_eq!(found, want);
    assert_eq!(scan("<link><link><link>", 2).len(), 2);
    let after = |meta: &str| scan(&format!("<meta {meta}><link>"), 9).len();
    assert_eq!(after("http-equiv=X-UA-Compatible"), 1);
    assert_eq!(after("http-equiv=Content-Security-Policy"), 0);
}
