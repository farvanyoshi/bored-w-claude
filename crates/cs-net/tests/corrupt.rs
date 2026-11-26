//! Corrupted `data:` URLs, and text in any encoding, must give an error or
//! a result, never a panic. Every seed is mutated with a fixed seed, so a
//! failure reproduces exactly; `CORRUPT_ROUNDS=N` runs a longer campaign
//! with the same sequence (300 rounds per seed by default, as in
//! `cs-codec`'s test of the same name).

use std::panic::{catch_unwind, AssertUnwindSafe};

use cs_net::charset::{self, Encoding};
use cs_net::data::load_data_url;
use cs_net::Url;

/// xorshift64*: small, deterministic, good enough to pick mutations.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// Pieces that mean something to the code under test.
const TOKENS: &[&[u8]] = &[
    b",",
    b";",
    b";base64",
    b"; base64",
    b"base64,",
    b"%",
    b"%2",
    b"%25",
    b"%2C",
    b"%3B",
    b"%00",
    b"%FF",
    b"=",
    b"#",
    b"?",
    b"data:",
    b" ",
    b"\t",
    b"charset=",
    b"charset=utf-16",
    b"charset=\"utf-8\"",
    b"text/html",
    b"<meta",
    b"<meta charset=",
    b"http-equiv=",
    b"content=",
    b">",
    b"\"",
    b"'",
    b"\xEF\xBB\xBF",
    b"\xFF\xFE",
    b"\xFE\xFF",
    b"\xC3",
    b"\xE2\x82",
    b"\xF0\x9F\x98",
    b"\xED\xA0\x80",
    b"\x80",
    b"\x9F",
    b"\x00\xD8",
    b"\xD8\x00",
    b"\x00\xDC",
    b"::",
    b":",
    b".",
    b"0x",
    b"0",
    b"[",
    b"]",
    b"255",
    b"256",
    b"ffff",
];

fn mutate(data: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut d = data.to_vec();
    for _ in 0..1 + rng.below(3) {
        if d.is_empty() {
            d.push(b'a');
        }
        match rng.below(7) {
            // flip a bit
            0 => {
                let i = rng.below(d.len());
                d[i] ^= 1 << rng.below(8);
            }
            // an extreme byte
            1 => {
                let i = rng.below(d.len());
                d[i] = [0, 1, 0x7f, 0x80, 0x9f, 0xff][rng.below(6)];
            }
            // truncate
            2 => d.truncate(rng.below(d.len())),
            // delete a run
            3 => {
                let i = rng.below(d.len());
                let n = (1 + rng.below(16)).min(d.len() - i);
                d.drain(i..i + n);
            }
            // repeat a run
            4 => {
                let i = rng.below(d.len());
                let n = (1 + rng.below(32)).min(d.len() - i);
                let run = d[i..i + n].to_vec();
                for _ in 0..1 + rng.below(8) {
                    d.splice(i..i, run.iter().copied());
                }
            }
            // insert a token, possibly many times
            5 => {
                let t = TOKENS[rng.below(TOKENS.len())];
                let i = rng.below(d.len() + 1);
                for _ in 0..1 + rng.below(20) {
                    d.splice(i..i, t.iter().copied());
                }
            }
            // insert random bytes
            _ => {
                let i = rng.below(d.len() + 1);
                let n = 1 + rng.below(8);
                let bytes: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
                d.splice(i..i, bytes);
            }
        }
    }
    d
}

fn rounds() -> usize {
    std::env::var("CORRUPT_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300)
}

/// Run `check` on `rounds()` mutations of every seed. A panic is a
/// failure, and so is an `Err` (a property that doesn't hold).
fn campaign(
    name: &str,
    seeds: &[Vec<u8>],
    rng: &mut Rng,
    check: impl Fn(&[u8]) -> Result<(), String>,
) -> Vec<String> {
    let mut failures = Vec::new();
    let (mut cases, mut panics) = (0, 0);
    for (si, seed) in seeds.iter().enumerate() {
        for round in 0..rounds() {
            let bad = mutate(seed, rng);
            cases += 1;
            let what = match catch_unwind(AssertUnwindSafe(|| check(&bad))) {
                Ok(Ok(())) => continue,
                Ok(Err(e)) => e,
                Err(_) => {
                    panics += 1;
                    "panic".to_string()
                }
            };
            failures.push(format!(
                "{name} seed {si} round {round}: {what}: {:?}",
                String::from_utf8_lossy(&bad)
            ));
        }
    }
    eprintln!(
        "{name}: {cases} inputs, {panics} panics, {} wrong",
        failures.len() - panics
    );
    failures
}

fn report(failures: &[String]) {
    assert!(
        failures.is_empty(),
        "{} failures, e.g.\n{}",
        failures.len(),
        failures[..failures.len().min(10)].join("\n")
    );
}

#[test]
fn mutated_data_urls_never_panic() {
    let png = cs_codec::png::encode_rgba(2, 2, &[200u8; 16], Default::default());
    let seeds: Vec<Vec<u8>> = [
        "data:text/html;charset=utf-8,%3Cb%3Ehi%3C%2Fb%3E".to_string(),
        "data:,Hello%2C%20World!".into(),
        "data:;base64,SGVsbG8sIFdvcmxkIQ==".into(),
        "data:text/plain;charset=windows-1252,caf%E9%80".into(),
        "data: text/plain ; charset=UTF-16LE ;base64,//5oAGkA".into(),
        "data:application/json,{\"a\":[1,2]}?q=1#frag".into(),
        "data:text/html,<meta charset=utf-16><p>x</p>".into(),
        "data:text/css;base64,cCB7IGNvbG9yOiByZWQgfQ".into(),
        "DATA:TEXT/HTML;BASE64,PGI+aGk8L2I+".into(),
        format!("data:image/png;base64,{}", cs_codec::base64::encode(&png)),
    ]
    .iter()
    .map(|s| s.as_bytes().to_vec())
    .collect();
    let mut rng = Rng(0xDA7A_0000_5EED_0001);
    let mut failures = campaign("data", &seeds, &mut rng, |d| {
        let s = String::from_utf8_lossy(d);
        // through the URL parser, the way pages reach it
        if let Ok(u) = Url::parse(&s) {
            if let Ok(r) = load_data_url(&u) {
                let _ = (r.mime(), r.text());
            }
        }
        // and straight in, with a path the parser would have encoded
        let raw = Url {
            scheme: "data".into(),
            username: String::new(),
            password: String::new(),
            host: None,
            port: None,
            path: s.strip_prefix("data:").unwrap_or(&s).to_string(),
            query: None,
            fragment: None,
            opaque: true,
        };
        if let Ok(r) = load_data_url(&raw) {
            let _ = (r.mime(), r.text());
        }
        Ok(())
    });
    // whatever bytes a data: URL carries come back exactly, in both forms
    for round in 0..rounds() {
        let n = rng.below(300);
        let bytes: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
        let pct: String = bytes.iter().map(|b| format!("%{b:02X}")).collect();
        let b64 = cs_codec::base64::encode(&bytes);
        for url in [
            format!("data:application/octet-stream,{pct}"),
            format!("data:application/octet-stream;base64,{b64}"),
        ] {
            let got = catch_unwind(|| {
                Url::parse(&url)
                    .map_err(|e| e.to_string())
                    .and_then(|u| load_data_url(&u).map_err(|e| e.to_string()))
            });
            match got {
                Ok(Ok(r)) if r.body == bytes => {}
                Ok(Ok(r)) => failures.push(format!("round {round}: {url} gave {:?}", r.body)),
                Ok(Err(e)) => failures.push(format!("round {round}: {url} failed: {e}")),
                Err(_) => failures.push(format!("round {round}: {url}: panic")),
            }
        }
    }
    report(&failures);
}

#[test]
fn mutated_text_decodes_in_every_encoding() {
    let text = "Grüße, 世界! Ünïcödé 😀 — “quotes” € ﬁ";
    let utf16 = |le: bool, bom: bool| -> Vec<u8> {
        let mut units: Vec<u16> = text.encode_utf16().collect();
        if bom {
            units.insert(0, 0xFEFF);
        }
        units
            .iter()
            .flat_map(|u| if le { u.to_le_bytes() } else { u.to_be_bytes() })
            .collect()
    };
    let seeds: Vec<Vec<u8>> = vec![
        text.as_bytes().to_vec(),
        utf16(true, true),
        utf16(false, true),
        utf16(true, false),
        (0u8..=255).collect(),
        b"<!doctype html><meta charset=\"windows-1252\"><title>caf\xe9</title>".to_vec(),
        b"<meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-16\"><p>x".to_vec(),
        b"\xEF\xBB\xBF<p>with a BOM</p>".to_vec(),
        b"<html><head><meta charset='iso-8859-15'></head><body>\x80\x9f\xa4</body>".to_vec(),
        vec![0x00, 0xD8, 0x00, 0xD8, 0x00, 0xDC, 0x3D, 0xD8, 0x00, 0xDE],
    ];
    const CONTENT_TYPES: [&str; 5] = [
        "text/html; charset=utf-8",
        "text/html; charset=\"UTF-16BE\"",
        "text/plain;charset=latin1",
        "text/html; charset=",
        "text/html",
    ];
    let mut rng = Rng(0xC4A2_5E70_0000_0001);
    let failures = campaign("charset", &seeds, &mut rng, |d| {
        for enc in [
            Encoding::Utf8,
            Encoding::Utf16Le,
            Encoding::Utf16Be,
            Encoding::Windows1252,
            Encoding::Iso8859_15,
        ] {
            let s = charset::decode(d, enc);
            // the single-byte encodings: one character per byte, and the
            // bytes where they agree with Latin-1 stay themselves
            let differs: fn(u8) -> bool = match enc {
                Encoding::Windows1252 => |b| (0x80..0xA0).contains(&b),
                Encoding::Iso8859_15 => {
                    |b| matches!(b, 0xA4 | 0xA6 | 0xA8 | 0xB4 | 0xB8 | 0xBC..=0xBE)
                }
                _ => continue,
            };
            let same = s.chars().count() == d.len()
                && s.chars()
                    .zip(d)
                    .all(|(c, &b)| differs(b) || c as u32 == b as u32);
            if !same {
                return Err(format!("{} gave {s:?}", enc.name()));
            }
        }
        // a byte order mark decides, whatever the header says
        let ct = CONTENT_TYPES[d.len() % CONTENT_TYPES.len()];
        let head = String::from_utf8_lossy(&d[..d.len().min(40)]).into_owned();
        for ct in [None, Some(ct), Some(head.as_str())] {
            let e = charset::sniff_html(d, ct);
            let bom = if d.starts_with(b"\xEF\xBB\xBF") {
                Some(Encoding::Utf8)
            } else if d.starts_with(b"\xFF\xFE") {
                Some(Encoding::Utf16Le)
            } else if d.starts_with(b"\xFE\xFF") {
                Some(Encoding::Utf16Be)
            } else {
                None
            };
            if bom.is_some_and(|b| b != e) {
                return Err(format!("BOM {bom:?} but sniffed {e:?} with {ct:?}"));
            }
            let _ = charset::decode(d, e);
        }
        // a meta tag saying UTF-16 means UTF-8 (the page was read as ASCII)
        if let Some(e @ (Encoding::Utf16Le | Encoding::Utf16Be)) = charset::prescan_meta(d) {
            return Err(format!("the meta prescan answered {e:?}"));
        }
        let s = String::from_utf8_lossy(d);
        let _ = charset::content_type_charset(&s);
        let _ = Encoding::for_label(&s);
        Ok(())
    });
    report(&failures);
}

#[test]
fn mutated_ip_hosts_never_panic_and_read_back() {
    let seeds: Vec<Vec<u8>> = [
        "http://[2001:db8::1]:8080/x",
        "http://[::ffff:192.168.0.1]/",
        "http://[1:2:3:4:5:6:7:8]/",
        "https://[::]/",
        "http://0x7f.1/",
        "http://127.0.0.1./",
        "http://4294967295/",
        "http://0177.0.0.01:80/",
        "file://[::1]/x",
        "x://[0::1]/",
    ]
    .iter()
    .map(|s| s.as_bytes().to_vec())
    .collect();
    let mut rng = Rng(0x1F_0000_5EED_0001);
    let failures = campaign("hosts", &seeds, &mut rng, |d| {
        let s = String::from_utf8_lossy(d);
        let Ok(u) = Url::parse(&s) else {
            return Ok(());
        };
        // what the parser writes, it reads back as the same URL
        let t = u.to_string();
        match Url::parse(&t) {
            Ok(again) if again == u && again.to_string() == t => Ok(()),
            other => Err(format!(
                "{t} read back as {:?}",
                other.map(|x| x.to_string())
            )),
        }
    });
    report(&failures);
}
