//! Targets for what a server, the network or a file says outside of page
//! content, and for what page text becomes on its way to the terminal.

use std::io::{Read, Write};
use std::time::Duration;

use cs_net::url::Url;
use cs_net::{Client, Headers, Request, Response, Space};

use crate::mutate::mutate;
use crate::rng::Rng;

/// Strings that mean something somewhere: controls, separators, names.
const TOKENS: &[&[u8]] = &[
    b"\x1b]52;c;QQ==\x07",
    b"\x1b[2J",
    b"\x1b_Gi=1;\x1b\\",
    b"\xc2\x9b",
    b"\xe2\x80\xae",
    b"\xf4\x8e\xbb\xae", // kitty's placeholder
    b"\r\n",
    b"\n",
    b"\t",
    b"\0",
    b"../",
    b"/",
    b"\\",
    b"%2f",
    b"%00",
    b"\"",
    b";",
    b"=",
    b"filename*=UTF-8''",
    b"charset=utf-16le",
    b"max-age=",
    b"no-cache",
    b"Thu, 01 Jan 1970 00:00:00 GMT",
    b"99999999999999999999",
    b"-1",
    b"\xff\xfe",
    b"\xef\xbb\xbf",
];

// --------------------------------------------------------------- HTTP/2

fn frame(out: &mut Vec<u8>, kind: u8, flags: u8, id: u32, payload: &[u8]) {
    out.extend(&(payload.len() as u32).to_be_bytes()[1..]);
    out.extend([kind, flags]);
    out.extend(id.to_be_bytes());
    out.extend(payload);
}

fn header_block(rng: &mut Rng) -> Vec<u8> {
    let mut enc = cs_net::hpack::Encoder::default();
    let mut b = Vec::new();
    for _ in 0..rng.range(0, 5) {
        let name = *rng.pick(&[
            ":status",
            "content-length",
            "content-encoding",
            "location",
            "set-cookie",
            "connection",
            "x",
            ":path",
            "Bad Name",
            "",
        ]);
        let long = "v".repeat(rng.small() * 100);
        let value = *rng.pick(&["200", "0", "gzip", "/", "a=1", "\r\nx: y", "304", &long]);
        enc.encode(name, value, &mut b);
    }
    if rng.chance(1, 4) {
        mutate(
            &mut b,
            rng,
            &[b"\x20", b"\x3f\xff\xff\xff\x0f", b"\x7f", b"\xff"],
            &[],
        );
    }
    b
}

pub fn gen_h2(rng: &mut Rng) -> Vec<u8> {
    let mut d = Vec::new();
    if !rng.chance(1, 8) {
        let mut p = Vec::new();
        for _ in 0..rng.range(0, 3) {
            p.extend((rng.range(0, 8) as u16).to_be_bytes());
            let v = *rng.pick(&[0u32, 1, 100, 16384, 65535, 1 << 31, u32::MAX]);
            p.extend(v.to_be_bytes());
        }
        frame(&mut d, 4, 0, 0, &p);
    }
    for _ in 0..rng.range(1, 8) {
        let id = *rng.pick(&[1u32, 1, 1, 0, 2, 3, u32::MAX]);
        let flags = *rng.pick(&[4u8, 5, 0, 1, 0x2d, 0xff]);
        let kind = *rng.pick(&[1u8, 1, 1, 0, 0, 3, 4, 5, 6, 7, 8, 9, 200]);
        let payload = match kind {
            1 | 5 | 9 => header_block(rng),
            4 => vec![0; *rng.pick(&[0, 6, 5])],
            0 => vec![b'x'; rng.small() * 50],
            _ => vec![rng.below(256) as u8; *rng.pick(&[4, 8, 5, 0, 1])],
        };
        frame(&mut d, kind, flags, id, &payload);
    }
    if rng.chance(1, 3) {
        mutate(&mut d, rng, &[b"\0\0\0\x04\0\0\0\0\0", b"\0\0\x01"], &[]);
    }
    d
}

/// A server that answers with the input, whatever it is asked.
pub fn run_h2(d: &[u8]) -> Result<(), String> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| format!("io: {e}"))?;
    let addr = listener.local_addr().map_err(|e| format!("io: {e}"))?;
    let body = d.to_vec();
    let server = std::thread::spawn(move || {
        // (a request is tried three times at most)
        for _ in 0..3 {
            let Ok((mut s, _)) = listener.accept() else {
                return;
            };
            let _ = s.set_read_timeout(Some(Duration::from_millis(50)));
            let mut buf = [0u8; 4096];
            if s.read(&mut buf).is_ok() && buf.starts_with(b"STOP") {
                return;
            }
            let _ = s.write_all(&body);
            let _ = s.read(&mut buf);
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    });
    let mut client = Client::new();
    client.timeout = Duration::from_millis(500);
    client.h2_cleartext = true;
    client.max_body = 1 << 20;
    let url = Url::parse(&format!("http://{addr}/")).expect("url");
    let mut bad = Ok(());
    if let Ok(r) = client.fetch(Request::get(url)) {
        let headers = r.headers.0.iter();
        for (k, v) in headers.filter(|(k, v)| format!("{k}{v}").contains(['\r', '\n', '\0'])) {
            bad = Err(format!("a header with a line break: {k:?}: {v:?}"));
        }
    }
    while !server.is_finished() {
        if let Ok(mut s) = std::net::TcpStream::connect(addr) {
            let _ = s.write_all(b"STOP");
        }
    }
    let _ = server.join();
    bad
}

// ------------------------------------------------------------ WebSocket

pub fn gen_ws(rng: &mut Rng) -> Vec<u8> {
    let mut d = Vec::new();
    for _ in 0..rng.range(1, 10) {
        let kind = *rng.pick(&[1u8, 1, 2, 0, 0, 8, 9, 10, 3, 15]);
        let flags = *rng.pick(&[0x80u8, 0x80, 0x80, 0, 0, 0x40, 0xf0]);
        d.push(flags | kind);
        let payload = match kind {
            8 => {
                let mut p = (*rng.pick(&[1000u16, 1005, 1006, 3000, 999, 65535]))
                    .to_be_bytes()
                    .to_vec();
                p.extend(*rng.pick(&[&b"bye"[..], b"", b"\xff\xfe"]));
                p.truncate(*rng.pick(&[0, 1, 2, 9]));
                p
            }
            _ => {
                let text = *rng.pick(&["x", "\u{e9}", "\u{1F600}", "\0"]);
                let mut p = text.repeat(rng.small() * 40).into_bytes();
                p.truncate(rng.range(0, 1 + p.len()));
                p
            }
        };
        let claimed = match rng.chance(1, 8) {
            true => *rng.pick(&[0, 1 << 16, 1 << 40, u64::MAX, 1 << 63]),
            false => payload.len() as u64,
        };
        let masked = if rng.chance(1, 12) { 0x80 } else { 0 };
        match claimed {
            n @ 0..=125 if !rng.chance(1, 12) => d.push(masked | n as u8),
            n @ 0..=0xffff if !rng.chance(1, 12) => {
                d.push(masked | 126);
                d.extend((n as u16).to_be_bytes());
            }
            n => {
                d.push(masked | 127);
                d.extend(n.to_be_bytes());
            }
        }
        d.extend(payload);
    }
    if rng.chance(1, 4) {
        mutate(&mut d, rng, &[b"\x81\x7f", b"\x00\x80", b"\x88\x02"], &[]);
    }
    d
}

/// A server that shakes hands and then sends the input.
pub fn run_ws(d: &[u8]) -> Result<(), String> {
    use cs_net::ws::{accept, Handshake, Message};
    const MAX: usize = 4096;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| format!("io: {e}"))?;
    let addr = listener.local_addr().map_err(|e| format!("io: {e}"))?;
    let body = d.to_vec();
    let server = std::thread::spawn(move || {
        let Ok((mut s, _)) = listener.accept() else {
            return;
        };
        let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
        let (mut head, mut buf) = (Vec::new(), [0u8; 4096]);
        while !head.ends_with(b"\r\n\r\n") {
            match s.read(&mut buf) {
                Ok(n) if n > 0 => head.extend(&buf[..n]),
                _ => return,
            }
        }
        let head = String::from_utf8_lossy(&head);
        let key = head
            .lines()
            .find_map(|l| l.strip_prefix("Sec-WebSocket-Key: "));
        let _ = write!(s, "HTTP/1.1 101 OK\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n", accept(key.unwrap_or("")));
        let _ = s.write_all(&body);
        let _ = s.shutdown(std::net::Shutdown::Write);
        while s.read(&mut buf).is_ok_and(|n| n > 0) {}
    });
    let url = Url::parse(&format!("ws://{addr}/")).expect("url");
    let ask = Handshake {
        request: &Request::get(url),
        protocols: &[],
        max_message: MAX,
        fits: |_| true,
    };
    let result = match Client::new().websocket(&ask, &Default::default()) {
        Err(e) => Err(format!("no connection: {}", e.message)),
        Ok(mut o) => loop {
            match o.incoming.next() {
                Ok(Message::Text(s)) if s.len() > MAX => break Err("a text too long".into()),
                Ok(Message::Binary(b)) if b.len() > MAX => break Err("too many bytes".into()),
                Ok(_) => {}
                Err(c) if c.clean && c.error.is_some() => {
                    break Err("a clean end with an error".into())
                }
                Err(_) => break Ok(()),
            }
        },
    };
    let _ = server.join();
    result
}

pub fn gen_hpack(rng: &mut Rng) -> Vec<u8> {
    let mut d = Vec::new();
    for _ in 0..rng.range(1, 4) {
        d.extend(header_block(rng));
    }
    mutate(
        &mut d,
        rng,
        &[b"\x20", b"\x3f\xe1\x1f", b"\xff\xff\xff\xff\x0f", b"\x80"],
        &[],
    );
    d
}

/// Decoded headers, encoded and decoded again, are the same.
pub fn run_hpack(d: &[u8]) -> Result<(), String> {
    use cs_net::hpack::{Decoder, Encoder};
    let limit = 64 << 10;
    let Ok(headers) = Decoder::default().decode(d, limit) else {
        return Ok(());
    };
    let size: usize = headers.iter().map(|(k, v)| k.len() + v.len()).sum();
    if size > limit {
        return Err(format!("{size} bytes of headers with a limit of {limit}"));
    }
    let (mut enc, mut block) = (Encoder::default(), Vec::new());
    for (k, v) in &headers {
        enc.encode(k, v, &mut block);
    }
    match Decoder::default().decode(&block, usize::MAX) {
        Ok(again) if again == headers => Ok(()),
        _ => Err(format!("hpack round trip: {headers:?}")),
    }
}

// --------------------------------------------- headers, names and files

pub fn gen_text(rng: &mut Rng) -> Vec<u8> {
    let mut d = rng
        .pick(&[
            "attachment; filename=\"report.pdf\"",
            "attachment; filename*=UTF-8''%e2%82%ac%20rates.txt",
            "text/html; charset=\"windows-1252\"",
            "<meta http-equiv=content-type content=\"text/html; charset=utf-16\">",
            "<meta charset=iso-8859-15><p>\u{e9}",
            "max-age=31536000; includeSubDomains; preload",
            "public, max-age=60, s-maxage=\"5\"",
            "Wed, 21 Oct 2015 07:28:00 GMT",
            "Digest realm=\"d, e\", nonce=\"\\\"\", Basic realm=\"staff\"",
            "/a/b/../../etc/passwd?x#y",
            "data:text/html;charset=utf-8;base64,PHA+aGk8L3A+",
            "# cellsurf cookies 1\nexample.com\t/\t4102444800\ths\ta\t1\n",
            "# cellsurf https-only hosts 1\n4102444800\t1\texample.com\n",
            "Basic realm=\"a, \\\"b\", charset=UTF-8, Digest realm=c, nonce=d",
        ])
        .as_bytes()
        .to_vec();
    mutate(&mut d, rng, TOKENS, &[]);
    d
}

/// The input as each header, name and file that is read as text.
pub fn run_text(d: &[u8]) -> Result<(), String> {
    use cs_net::{charset, cookies, data, download};
    let s = String::from_utf8_lossy(d).into_owned();
    for enc in [
        "utf-8",
        "utf-16le",
        "utf-16be",
        "windows-1252",
        "iso-8859-15",
    ] {
        if let Some(enc) = charset::Encoding::for_label(enc) {
            let _ = charset::decode(d, enc);
        }
    }
    let _ = (charset::sniff_html(d, Some(&s)), charset::prescan_meta(d));
    let _ = cookies::parse_http_date(&s);
    let _ = cs_net::psl::registrable(&s);
    if let Ok(u) = Url::parse(&s) {
        let _ = data::load_data_url(&u);
        let _ = cs_net::site::site(&u);
    }

    let url = Url::parse("https://example.com/f.bin").expect("url");
    let header = |k: &str| (k.to_string(), s.clone());
    let r = Response {
        headers: Headers(vec![
            header("content-disposition"),
            header("content-type"),
            header("cache-control"),
            header("expires"),
            header("date"),
            header("vary"),
            header("www-authenticate"),
        ]),
        url: url.clone(),
        status: 200,
        status_text: String::new(),
        body: d.to_vec(),
        redirected: false,
        space: Space::Public,
    };
    for name in [download::name_for(&r, &s), download::safe_name(&s)] {
        let bad = name.is_empty()
            || name.starts_with('.')
            || name.len() > 255
            || name.chars().any(|c| c == '/' || c.is_control());
        if bad {
            return Err(format!("not a file name: {name:?}"));
        }
    }
    let now = std::time::SystemTime::now();
    let body = std::sync::Arc::new(r.body.clone());
    let none = Headers::default();
    if let Some(e) =
        cs_net::cache::Entry::new(&none, 200, "", &r.headers, body, Space::Public, now, now)
    {
        let _ = (e.is_fresh(now), e.updated(&r.headers), e.conditions());
    }
    let challenge = Headers(vec![header("www-authenticate")]);
    let _ = cs_net::auth::Challenge::of(&challenge);
    let mut hsts = cs_net::hsts::Hsts::default();
    hsts.note(&url, &s);
    let _ = cs_net::auth::Challenge::of(&r.headers);

    // the same as files somebody changed
    let dir = std::env::temp_dir().join(format!("cs-fuzz-text-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("io: {e}"))?;
    let file = dir.join("file");
    let write = || std::fs::write(&file, d).map_err(|e| format!("io: {e}"));
    write()?;
    let _ = hsts.load(&file);
    let _ = hsts.save(&file);
    write()?;
    let mut jar = cookies::CookieJar::new();
    let _ = jar.load(&file);
    let sent = jar.header_for(&url, false).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    if sent.contains(['\r', '\n', '\0']) {
        return Err(format!("a cookie file made the header {sent:?}"));
    }
    Ok(())
}

pub fn gen_zstd(rng: &mut Rng) -> Vec<u8> {
    use std::sync::OnceLock;
    static SEEDS: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    let seeds = SEEDS.get_or_init(|| {
        let dir = crate::targets::repo().join("crates/cs-codec/tests/zstd");
        let mut out = Vec::new();
        crate::targets::files(&dir, &["zst"], &mut out);
        out
    });
    if seeds.is_empty() {
        return Vec::new();
    }
    let mut d = rng.pick(seeds).clone();
    mutate(
        &mut d,
        rng,
        &[b"\x28\xb5\x2f\xfd", b"\x53\x2a\x4d\x18"],
        seeds,
    );
    d
}

pub fn run_zstd(d: &[u8]) -> Result<(), String> {
    let limit = 1 << 24;
    match cs_codec::zstd::decompress_limit(d, limit) {
        Ok(out) if out.len() > limit => Err(format!("{} bytes, over the limit", out.len())),
        _ => Ok(()),
    }
}

pub fn gen_xz(rng: &mut Rng) -> Vec<u8> {
    use std::sync::OnceLock;
    static SEEDS: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    let seeds = SEEDS.get_or_init(|| {
        let dir = crate::targets::repo().join("tests/fixtures/codec");
        let mut out = Vec::new();
        crate::targets::files(&dir, &["xz"], &mut out);
        out
    });
    if seeds.is_empty() {
        return Vec::new();
    }
    let mut d = rng.pick(seeds).clone();
    mutate(&mut d, rng, &[b"\xfd7zXZ\0", b"\x21\x01\x16"], seeds);
    d
}

pub fn run_xz(d: &[u8]) -> Result<(), String> {
    use std::io::Read;
    let mut file = cs_codec::xz::Reader::new(d, 2).take(1 << 24);
    let _ = std::io::copy(&mut file, &mut std::io::sink());
    Ok(())
}

// -------------------------------------------------------- to the terminal

pub fn gen_screen(rng: &mut Rng) -> Vec<u8> {
    let mut d = Vec::new();
    for _ in 0..rng.range(1, 6) {
        let word = *rng.pick(&[
            "hello",
            "中文",
            "e\u{301}",
            "\u{1f469}\u{200d}\u{1f469}",
            " ",
        ]);
        d.extend(word.as_bytes());
        d.extend(*rng.pick(TOKENS));
    }
    mutate(&mut d, rng, TOKENS, &[]);
    d
}

/// Take `out` apart as a terminal would, leaving out the sequences the
/// browser itself writes; any other control character came from the text.
fn check_output(what: &str, out: &[u8], text: &str) -> Result<(), String> {
    let s = std::str::from_utf8(out).map_err(|e| format!("{what}: not UTF-8: {e}"))?;
    let fail = |why: &str| Err(format!("{what}: {why} in {s:.300?} for {text:.200?}"));
    let mut rest = s;
    while let Some(i) = rest.find(|c: char| c.is_control() || c == '\u{10eeee}') {
        let Some(seq) = rest[i..].strip_prefix('\x1b') else {
            return fail("a control character");
        };
        rest = if let Some(csi) = seq.strip_prefix('[') {
            let end = csi.find(|c: char| !matches!(c, '0'..='9' | ';' | ':'));
            let end = end.unwrap_or(csi.len());
            if !csi[end..].starts_with(['H', 'm', 'C']) {
                return fail("a strange CSI sequence");
            }
            &csi[end + 1..]
        } else if let Some(osc) = seq.strip_prefix("]2;").or(seq.strip_prefix("]52;c;")) {
            let end = osc.find(|c: char| c.is_control()).unwrap_or(osc.len());
            if !osc[end..].starts_with("\x1b\\") {
                return fail("an OSC sequence that is cut");
            }
            &osc[end + 2..]
        } else {
            return fail("a strange sequence");
        };
    }
    Ok(())
}

pub fn run_screen(d: &[u8]) -> Result<(), String> {
    use cs_term::color::ColorDepth;
    use cs_term::render::RenderConfig;
    use cs_term::text::{self, Style};
    use cs_term::textmode::TextRenderer;
    let s = String::from_utf8_lossy(d).into_owned();
    let style = Style::new([1, 2, 3], [4, 5, 6]);
    for width in [0, 1, 2, 7, 200] {
        let mut out = Vec::new();
        text::write_field(&mut out, 1, 2, width, &s, style);
        text::write_spans(&mut out, 1, 2, width, &[(&s, style), (&s, style)], style);
        check_output("a field", &out, &s)?;
    }
    let mut out = Vec::new();
    text::window_title(&mut out, &s);
    text::clipboard(&mut out, &s);
    check_output("title and clipboard", &out, &s)?;
    let copied = out
        .windows(7)
        .position(|w| w == b"\x1b]52;c;")
        .and_then(|i| cs_codec::base64::decode(&out[i + 7..out.len() - 2]))
        .ok_or("the clipboard isn't base64")?;
    let copied = String::from_utf8(copied).map_err(|e| e.to_string())?;
    if copied.contains(|c: char| c.is_control() && c != '\n' && c != '\t') {
        return Err(format!("copied text with control characters: {copied:?}"));
    }
    if text::escape_controls(&s).contains(char::is_control) {
        return Err(format!("a control character in the log: {s:?}"));
    }

    // the page's text, as characters
    let cfg = RenderConfig {
        protocol: cs_term::probe::Protocol::Blocks,
        cell_w: 8,
        cell_h: 16,
        origin_col: 0,
        origin_row: 2,
        cols: 20,
        rows: 4,
        dither: false,
        color_registers: 256,
        threads: 1,
        tmux: None,
        kitty_placeholders: false,
        kitty_keeps_covered: false,
        low_data: false,
        moves: cs_term::render::Moves::Lines,
    };
    let view = cs_api::Rect::new(0, 0, 160, 64);
    let frame = cs_api::Frame::new(160, 64);
    let run = |x: f32, y: f32| cs_api::TextRun {
        x,
        y,
        text: s.clone(),
        width: 0.0,
        clip: view,
        color: [10, 20, 30, 200],
        bold: x > 0.0,
        italic: false,
        underline: y > 0.0,
        strike: false,
        reverse: false,
    };
    let runs = [run(0.0, 0.0), run(77.0, 16.0), run(-30.5, 47.9)];
    for depth in [ColorDepth::Full, ColorDepth::Palette256, ColorDepth::Ansi16] {
        let mut r = TextRenderer::new(cfg.clone(), depth);
        let mut out = Vec::new();
        r.render(&frame, &runs, &[view], &mut out);
        check_output("text mode", &depth.convert(out), &s)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_terminal_oracle_sees_what_gets_through() {
        for ok in [
            "plain",
            "\x1b[1;2H\x1b[0mx",
            "\x1b]2;t\x1b\\",
            "\x1b]52;c;QQ==\x1b\\",
        ] {
            assert!(check_output("", ok.as_bytes(), "").is_ok(), "{ok:?}");
        }
        for bad in [
            "a\nb",
            "\x1b[2J",
            "\x1b]2;t\x07",
            "\u{9b}2J",
            "\x1bc",
            "\u{10eeee}",
        ] {
            assert!(check_output("", bad.as_bytes(), "").is_err(), "{bad:?}");
        }
    }
}
