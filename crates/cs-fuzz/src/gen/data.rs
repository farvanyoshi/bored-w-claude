//! Generators for the smaller formats: JSON, regular expressions, URLs,
//! Set-Cookie headers, HTTP responses and terminal input.

use crate::rng::Rng;

// ------------------------------------------------------------------ JSON

pub fn json(rng: &mut Rng) -> String {
    let mut out = String::new();
    json_value(rng, &mut out, 0);
    out
}

fn ws(rng: &mut Rng, out: &mut String) {
    if rng.chance(1, 4) {
        out.push_str(rng.pick(&[" ", "\n", "\t", "\r\n ", "  "]));
    }
}

fn json_value(rng: &mut Rng, out: &mut String, depth: usize) {
    ws(rng, out);
    let deep = depth > 5;
    match rng.below(if deep { 4 } else { 7 }) {
        0 => out.push_str(rng.pick(&[
            "0",
            "-0",
            "1",
            "-1",
            "0.5",
            "1e2",
            "1E-2",
            "1e400",
            "-1e400",
            "5e-324",
            "2e-324",
            "123456789012345678901234567890",
            "9007199254740993",
            "0.1",
            "1.0",
            "-0.0",
            "1e+0",
        ])),
        1 => {
            out.push('"');
            for _ in 0..rng.small() {
                out.push_str(rng.pick(&[
                    "a",
                    "é",
                    "😀",
                    "\\n",
                    "\\\"",
                    "\\\\",
                    "\\/",
                    "\\b",
                    "\\f",
                    "\\t",
                    "\\u0000",
                    "\\u0041",
                    "\\ud83d\\ude00",
                    "\\ud800",
                    "\\udc00",
                    "\\uDBFF\\uDFFF",
                    "__proto__",
                    "\u{2028}",
                    " ",
                    "key",
                ]));
            }
            out.push('"');
        }
        2 => out.push_str(rng.pick(&["true", "false", "null"])),
        3 => out.push_str("{}"),
        4 => {
            out.push('[');
            for i in 0..rng.small() {
                if i > 0 {
                    out.push(',');
                }
                json_value(rng, out, depth + 1);
            }
            ws(rng, out);
            out.push(']');
        }
        5 => {
            // very deep nesting
            let n = rng.range(10, 3000);
            out.push_str(&"[".repeat(n));
            out.push_str(&"]".repeat(n));
        }
        _ => {
            out.push('{');
            for i in 0..rng.small() {
                if i > 0 {
                    out.push(',');
                }
                ws(rng, out);
                out.push_str(rng.pick(&[
                    "\"a\"",
                    "\"b\"",
                    "\"__proto__\"",
                    "\"\"",
                    "\"0\"",
                    "\"4294967295\"",
                    "\"a\"",
                ]));
                ws(rng, out);
                out.push(':');
                json_value(rng, out, depth + 1);
            }
            ws(rng, out);
            out.push('}');
        }
    }
    ws(rng, out);
}

// ----------------------------------------------------------------- regex

/// Pattern, flags and subject, separated by NUL bytes.
pub fn regex(rng: &mut Rng) -> String {
    let mut p = String::new();
    regex_alt(rng, &mut p, 0);
    let mut flags = String::new();
    for f in ['d', 'g', 'i', 'm', 's', 'u', 'y'] {
        if rng.chance(1, 4) {
            flags.push(f);
        }
    }
    if rng.chance(1, 10) {
        flags = flags.replace('u', "");
        flags.push('v');
    }
    let mut subject = String::new();
    for _ in 0..rng.range(0, 40) {
        subject.push_str(rng.pick(&[
            "a",
            "b",
            "ab",
            "aaa",
            "x",
            "1",
            "2024",
            "-",
            " ",
            "\n",
            "é",
            "É",
            "ß",
            "ſ",
            "K",
            "\u{212a}",
            "😀",
            "\u{fffd}",
            "_",
            "\u{0}",
            "\r\n",
            "abc",
            "\u{1F1FA}",
        ]));
    }
    format!("{p}\0{flags}\0{subject}")
}

fn regex_alt(rng: &mut Rng, out: &mut String, depth: usize) {
    for i in 0..rng.range(1, 3) {
        if i > 0 {
            out.push('|');
        }
        for _ in 0..rng.range(0, 4) {
            regex_term(rng, out, depth);
        }
    }
}

fn regex_term(rng: &mut Rng, out: &mut String, depth: usize) {
    match rng.below(if depth > 4 { 3 } else { 6 }) {
        0 => out.push_str(rng.pick(&[
            "a",
            "b",
            "x",
            ".",
            "\\d",
            "\\D",
            "\\w",
            "\\W",
            "\\s",
            "\\S",
            "\\b",
            "\\B",
            "^",
            "$",
            "\\n",
            "\\t",
            "\\0",
            "\\x41",
            "\\u0041",
            "\\u{1F600}",
            "\\cA",
            "\\/",
            "\\.",
            "\\-",
            "\\p{L}",
            "\\P{Lu}",
            "\\p{Script=Greek}",
            "\\p{Emoji}",
            "\\1",
            "\\2",
            "\\k<n>",
            "\\8",
            "é",
            "😀",
            "\\ud83d\\ude00",
            "\\ud83d",
            "{",
            "}",
            "]",
            "\\c",
            "\\q{ab}",
        ])),
        1 => {
            out.push('[');
            if rng.chance(1, 3) {
                out.push('^');
            }
            for _ in 0..rng.range(0, 4) {
                out.push_str(rng.pick(&[
                    "a",
                    "a-z",
                    "0-9",
                    "\\d",
                    "\\w",
                    "-",
                    "\\]",
                    "\\b",
                    "\\u{10000}-\\u{10FFFF}",
                    "z-a",
                    "\\s-x",
                    "\\p{L}",
                    "[a]",
                    "&&",
                    "--",
                    "\\q{abc|d}",
                    "^",
                ]));
            }
            out.push(']');
        }
        2 => {
            let q = *rng.pick(&[
                "*",
                "+",
                "?",
                "{2}",
                "{1,3}",
                "{0,}",
                "{3,1}",
                "{99999999999}",
                "*?",
                "+?",
                "??",
                "{2,}?",
            ]);
            if !out.is_empty() && !out.ends_with(['|', '(']) {
                out.push_str(q);
            }
        }
        _ => {
            out.push_str(rng.pick(&[
                "(", "(?:", "(?=", "(?!", "(?<=", "(?<!", "(?<n>", "(?<m>", "(?i:", "(?-i:",
                "(?<n>",
            ]));
            regex_alt(rng, out, depth + 1);
            out.push(')');
            if rng.chance(1, 3) {
                out.push_str(rng.pick(&["*", "+", "?", "{2,5}"]));
            }
        }
    }
}

// ------------------------------------------------------------------- URL

pub fn url(rng: &mut Rng) -> String {
    let mut u = String::new();
    u.push_str(rng.pick(&[
        "http://",
        "https://",
        "file://",
        "ftp://",
        "ws://",
        "data:",
        "javascript:",
        "about:",
        "blob:https://e.x/",
        "mailto:",
        "HTTP://",
        "http:",
        "http:/",
        "//",
        "/",
        "",
        "x:",
        "view-source:",
        "http:\\\\",
        "h\tttp://",
        " https://",
    ]));
    if rng.chance(1, 5) {
        u.push_str(rng.pick(&["user@", "u:p@", "@", ":@", "a%40b:c@", "u@h@", "%00@"]));
    }
    u.push_str(rng.pick(&[
        "example.com",
        "EXAMPLE.com",
        "e.x",
        "localhost",
        "127.0.0.1",
        "0x7f.1",
        "0177.0.0.1",
        "2130706433",
        "1.2.3.4.5",
        "256.1.1.1",
        "[::1]",
        "[2001:db8::1]",
        "[::ffff:1.2.3.4]",
        "[::1",
        "[v1.x]",
        "xn--bcher-kva.example",
        "bücher.example",
        "ＥＸＡＭＰＬＥ.com",
        "%41.com",
        "a..b",
        ".",
        "",
        "a b",
        "a%00b",
        "[0:0:0:0:0:0:0:0:0]",
        "1.1.1.1.",
        "0x",
        "例え.テスト",
        "xn--",
        "a\u{ad}b.com",
        "\u{2e}\u{3002}",
        "-a-.com",
    ]));
    if rng.chance(1, 4) {
        u.push_str(rng.pick(&[
            ":80",
            ":443",
            ":0",
            ":65535",
            ":65536",
            ":",
            ":-1",
            ":99999999999",
            ":8a",
        ]));
    }
    for _ in 0..rng.small() {
        u.push_str(rng.pick(&[
            "/", "/a", "/..", "/.", "/%2e%2E", "/a b", "/%", "/%zz", "//", "\\", "/é", "/😀",
            "/;x", "/C:", "/c|", "/%00", "/a\tb", "/\u{0}", "/?", "/#",
        ]));
    }
    if rng.chance(1, 3) {
        u.push('?');
        u.push_str(rng.pick(&["a=1&b=2", "", "a b", "%", "é", "x=%zz", "'\"<>", "?", "&&="]));
    }
    if rng.chance(1, 3) {
        u.push('#');
        u.push_str(rng.pick(&["frag", "", "a b", "#", "%", "é", "`"]));
    }
    u
}

// ------------------------------------------------------------- cookies

pub fn cookie(rng: &mut Rng) -> String {
    let mut c = String::new();
    c.push_str(rng.pick(&[
        "a=b",
        "a=",
        "=b",
        "",
        "a",
        "__Secure-a=1",
        "__Host-a=1",
        "a=b=c",
        "a=\"b\"",
        " a = b ",
        "a=b\u{0}c",
        "a=b\rc",
        "a\nb=c",
        "é=ü",
        "a=😀",
        "a=x;",
        ";",
        "a=%00",
        "\"a\"=b",
    ]));
    for _ in 0..rng.small() {
        c.push_str(rng.pick(&["; ", ";", " ;", ";;"]));
        c.push_str(rng.pick(&[
            "Domain=example.com",
            "Domain=.example.com",
            "Domain=com",
            "Domain=",
            "Domain=e.x.",
            "Domain=127.0.0.1",
            "Domain=xn--bcher-kva.example",
            "Path=/",
            "Path=/a",
            "Path=",
            "Path=a",
            "Path=/%2e",
            "Secure",
            "HttpOnly",
            "SameSite=Lax",
            "SameSite=None",
            "SameSite=x",
            "Max-Age=0",
            "Max-Age=-1",
            "Max-Age=99999999999999999999",
            "Max-Age=1e3",
            "Expires=Thu, 01 Jan 1970 00:00:00 GMT",
            "Expires=Wed, 21 Oct 2015 07:28:00 GMT",
            "Expires=Sun, 06 Nov 1994 08:49:37 GMT",
            "Expires=Sunday, 06-Nov-94 08:49:37 GMT",
            "Expires=Sun Nov  6 08:49:37 1994",
            "Expires=31 Dec 9999 23:59:59",
            "Expires=",
            "Expires=Feb 30 2020",
            "Expires=1 Jan 1600 00:00:00",
            "Expires=99:99:99 1 Jan 2000",
            "Partitioned",
            "Priority=High",
            "x=y",
            "Domain=a;Domain=b",
        ]));
    }
    c
}

// ------------------------------------------------------------------ HTTP

/// A raw HTTP/1.1 response, as a server might send it.
pub fn http(rng: &mut Rng) -> Vec<u8> {
    let mut r: Vec<u8> = Vec::new();
    r.extend_from_slice(
        rng.pick(&[
            "HTTP/1.1 200 OK\r\n",
            "HTTP/1.0 200 OK\r\n",
            "HTTP/1.1 301 Moved\r\n",
            "HTTP/1.1 404 Not Found\r\n",
            "HTTP/1.1 204 No Content\r\n",
            "HTTP/1.1 304 Not Modified\r\n",
            "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\n",
            "HTTP/1.1 999 X\r\n",
            "HTTP/1.1 200\r\n",
            "HTTP/2 200\r\n",
            "http/1.1 200 ok\n",
            "HTTP/1.1 -1 X\r\n",
            "HTTP/1.1 0200 OK\r\n",
            "\r\n",
            "ICY 200 OK\r\n",
            "HTTP/1.1 200 OK\n",
        ])
        .as_bytes(),
    );
    let body_text = *rng.pick(&["hello", "", "<p>hi</p>", "{\"a\":1}", "\u{e9}t\u{e9}"]);
    let mut body: Vec<u8> = body_text.as_bytes().to_vec();
    let mut chunked = false;
    let mut encoded = "";
    for _ in 0..rng.range(0, 6) {
        let h: String = match rng.below(12) {
            0 => format!(
                "Content-Length: {}\r\n",
                rng.pick(&[
                    "0",
                    "5",
                    "-1",
                    "99999999999999999999",
                    "5, 5",
                    "5, 6",
                    " 5",
                    "0x5",
                    ""
                ])
            ),
            1 => {
                chunked = true;
                "Transfer-Encoding: chunked\r\n".into()
            }
            2 => {
                encoded = *rng.pick(&["gzip", "deflate", "br", "x", "gzip, gzip", "identity"]);
                format!("Content-Encoding: {encoded}\r\n")
            }
            3 => format!(
                "Content-Type: {}\r\n",
                rng.pick(&[
                    "text/html",
                    "text/html; charset=utf-8",
                    "text/plain; charset=shift_jis",
                    "text/html; charset=\"x\"",
                    "application/json",
                    ";;",
                    "image/png",
                    "text/html; charset=utf-16le",
                ])
            ),
            4 => format!("Location: {}\r\n", url(rng)),
            5 => format!("Set-Cookie: {}\r\n", cookie(rng)),
            6 => "Connection: close\r\n".into(),
            7 => "Connection: keep-alive\r\n".into(),
            8 => format!("X-Long: {}\r\n", "a".repeat(rng.range(0, 70000))),
            9 => " folded\r\n".into(),
            10 => "Bad Header\r\n".into(),
            _ => format!("Refresh: {}\r\n", rng.pick(&["0; url=/x", "x", "1"])),
        };
        r.extend_from_slice(h.as_bytes());
    }
    r.extend_from_slice(b"\r\n");
    match encoded {
        "gzip" => body = cs_codec::gzip::compress(&body, 6),
        "deflate" => body = cs_codec::zlib::compress(&body, 6),
        _ => {}
    }
    if chunked {
        let mut c = Vec::new();
        for piece in body.chunks(rng.range(1, 8)) {
            c.extend_from_slice(format!("{:x}\r\n", piece.len()).as_bytes());
            c.extend_from_slice(piece);
            c.extend_from_slice(b"\r\n");
        }
        c.extend_from_slice(
            rng.pick(&[
                "0\r\n\r\n",
                "0\r\nX: y\r\n\r\n",
                "",
                "fffffffffffffffff\r\n",
                "0;ext\r\n\r\n",
            ])
            .as_bytes(),
        );
        body = c;
    }
    r.extend_from_slice(&body);
    r
}

// -------------------------------------------------------------- terminal

/// Terminal input: keys, escape sequences, replies, mouse and paste.
pub fn term(rng: &mut Rng) -> Vec<u8> {
    let mut d = Vec::new();
    for _ in 0..rng.range(1, 20) {
        let piece: &[u8] = rng.pick(&[
            b"a".as_slice(),
            b"\x1b",
            b"\x1b[A",
            b"\x1b[1;5C",
            b"\x1bOP",
            b"\x1b[15~",
            b"\x1b[200~",
            b"\x1b[201~",
            b"\x1b[<0;10;20M",
            b"\x1b[<0;10;20m",
            b"\x1b[M !!",
            b"\x1b[?62;4c",
            b"\x1b[8;24;80t",
            b"\x1b[4;600;800t",
            b"\x1b[6;16;8t",
            b"\x1bP>|xterm\x1b\\",
            b"\x1b]11;rgb:0000/0000/0000\x07",
            b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\",
            b"\x1b_Gi=1;OK\x1b\\",
            b"\x1b[?2026;2$y",
            b"\x1b[I",
            b"\x1b[O",
            b"\x1b[3~",
            b"\x1b[27;5;13~",
            b"\x1b[97;5u",
            b"\x1b[1;2P",
            b"\x7f",
            b"\r",
            b"\n",
            b"\t",
            b"\x00",
            b"\x03",
            b"\xc3\xa9",
            b"\xf0\x9f\x98\x80",
            b"\xe2\x82",
            b"\xff",
            b"\x1b\x1b",
            b"\x1b[",
            b"\x1b[999999999999999999999A",
            b"\x1b[;;;;;;m",
            b"\x1b[<",
            b"\x1b]",
            b"\x1bP",
            b"\x9b",
            b"\x1b[?u",
            b"\x1b[?1u",
            b"\x1b[0n",
            b"\x1b[1;1R",
        ]);
        d.extend_from_slice(piece);
    }
    d
}
