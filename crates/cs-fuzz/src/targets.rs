//! The targets: what each input is made of and what it is run through.
//!
//! A target's input comes from its grammar generator, from a mutated seed
//! file, or from a mutated generator output. Running it is a finding when
//! it panics anywhere (even where the browser contains the panic), when
//! the worker process dies or hangs, or when the target's oracle says the
//! result is wrong (`Err`). Panics the browser raises on purpose (the
//! memory budget) are not findings.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::gen::{css, data, html, js, policy, svg};
use crate::gl;
use crate::mutate::mutate;
use crate::net;
use crate::rng::Rng;

pub struct Target {
    pub name: &'static str,
    pub about: &'static str,
    /// Inputs per 10 campaign iterations (slow targets run fewer).
    pub weight: u64,
    pub generate: fn(&mut Rng) -> Vec<u8>,
    pub run: fn(&[u8]) -> Result<(), String>,
}

pub const TARGETS: &[Target] = &[
    Target {
        name: "js-parse",
        about: "kelp's parser and early errors",
        weight: 10,
        generate: gen_js,
        run: run_js_parse,
    },
    Target {
        name: "js-run",
        about: "kelp: compile and run, with jobs",
        weight: 10,
        generate: gen_js,
        run: run_js,
    },
    Target {
        name: "js-gc",
        about: "kelp: the same output with a collection every 7 allocations (missing GC roots)",
        weight: 3,
        generate: gen_js,
        run: run_js_gc,
    },
    Target {
        name: "regex",
        about: "kelp's regex compiler and matcher; captures in bounds",
        weight: 10,
        generate: gen_regex,
        run: run_regex,
    },
    Target {
        name: "wasm",
        about: "kelp: WebAssembly decoder and validator; small modules instantiated and run with a step limit",
        weight: 10,
        generate: gen_wasm,
        run: run_wasm,
    },
    Target {
        name: "json",
        about: "JSON.parse; stringify(parse(x)) is stable",
        weight: 10,
        generate: gen_json,
        run: run_json,
    },
    Target {
        name: "html",
        about: "tree builder and serializer; serializing again is stable",
        weight: 10,
        generate: gen_html,
        run: run_html,
    },
    Target {
        name: "css",
        about: "style sheets, selectors, declaration values",
        weight: 10,
        generate: gen_css,
        run: run_css,
    },
    Target {
        name: "layout",
        about: "the native engine without scripts; every box is finite",
        weight: 2,
        generate: gen_layout,
        run: run_layout,
    },
    Target {
        name: "svg",
        about: "random SVG documents laid out and painted; finite boxes and polygons",
        weight: 3,
        generate: gen_svg,
        run: run_svg,
    },
    Target {
        name: "page",
        about: "the native engine with scripts calling the DOM",
        weight: 1,
        generate: gen_page,
        run: run_page,
    },
    Target {
        name: "policy",
        about: "the native engine: frames in frames, content policies, scripts that reach across",
        weight: 1,
        generate: gen_policy,
        run: run_page,
    },
    Target {
        name: "image",
        about: "PNG, JPEG, GIF, BMP decoders; sizes agree",
        weight: 10,
        generate: gen_image,
        run: run_image,
    },
    Target {
        name: "webp",
        about: "WebP: VP8, VP8L, ALPH, VP8X and ANMF, mutated inside valid containers; every frame is the canvas size and the first is the still image",
        weight: 10,
        generate: gen_webp,
        run: run_webp,
    },
    Target {
        name: "media",
        about: "WebM, MP4, Ogg, FLAC, MP3 and WAV files, damaged whole, then played and seeked; samples and pictures have the sizes they should",
        weight: 10,
        generate: gen_media,
        run: run_media,
    },
    Target {
        name: "feed",
        about: "WebM and MP4 in pieces, damaged, moved, cut and removed as a page can (Media Source Extensions), then read and seeked; times go up",
        weight: 10,
        generate: gen_feed,
        run: run_feed,
    },
    Target {
        name: "sound",
        about: "MP3, Vorbis, Opus, FLAC and PCM packets damaged after the container is read; every sample is finite",
        weight: 10,
        generate: gen_sound,
        run: run_packets,
    },
    Target {
        name: "video",
        about: "VP8, VP9 and AV1 packets damaged, dropped and mixed after the container is read; every picture has the size it says",
        weight: 5,
        generate: gen_video,
        run: run_packets,
    },
    Target {
        name: "vtt",
        about: "files of subtitles; times and places are in range, and removing tags adds no text",
        weight: 10,
        generate: gen_vtt,
        run: run_vtt,
    },
    Target {
        name: "encode",
        about: "pictures and sound that pages could record, encoded, written to WebM and decoded; every picture is the one the encoder expects",
        weight: 2,
        generate: gen_encode,
        run: run_encode,
    },
    Target {
        name: "inflate",
        about: "zlib, raw deflate, gzip and Brotli streams",
        weight: 10,
        generate: gen_inflate,
        run: run_inflate,
    },
    Target {
        name: "font",
        about: "TrueType/OpenType/CFF/WOFF parsing, instances, outlines, shaping and colour glyphs (system fonts and tests/golden/fonts as seeds)",
        weight: 5,
        generate: gen_font,
        run: run_font,
    },
    Target {
        name: "shape",
        about: "text of any script and direction: line breaks, runs, shaping in tests/golden/fonts, text for terminals; every glyph has its place in the text, in order",
        weight: 10,
        generate: gen_shape,
        run: run_shape,
    },
    Target {
        name: "url",
        about: "URL parser; serializing parses back to itself",
        weight: 10,
        generate: gen_url,
        run: run_url,
    },
    Target {
        name: "cookie",
        about: "Set-Cookie into the jar; no control characters come out",
        weight: 10,
        generate: gen_cookie,
        run: run_cookie,
    },
    Target {
        name: "http",
        about: "HTTP/1.1 responses from a local server: framing, encodings",
        weight: 3,
        generate: gen_http,
        run: run_http,
    },
    Target {
        name: "term",
        about: "terminal input decoder: read whole or in pieces, the same keys",
        weight: 10,
        generate: gen_term,
        run: run_term,
    },
    Target {
        name: "h2",
        about: "HTTP/2 from a local server: frames in any order, broken header blocks",
        weight: 2,
        generate: net::gen_h2,
        run: net::run_h2,
    },
    Target {
        name: "ws",
        about: "WebSocket frames from a local server, whole, cut up and wrong; no message over the limit",
        weight: 2,
        generate: net::gen_ws,
        run: net::run_ws,
    },
    #[cfg(target_os = "linux")]
    Target {
        name: "remote",
        about: "what a taken-over page process may tell the shell; no file is named",
        weight: 10,
        generate: crate::remote::generate,
        run: crate::remote::run,
    },
    Target {
        name: "hpack",
        about: "HTTP/2 header blocks; what is decoded survives a round trip, within the limit",
        weight: 10,
        generate: net::gen_hpack,
        run: net::run_hpack,
    },
    Target {
        name: "text",
        about: "Content-Disposition, Content-Type, caching, HSTS and sign-in headers, dates, charsets, data: URLs, download names, damaged cookie and HTTPS-only files",
        weight: 10,
        generate: net::gen_text,
        run: net::run_text,
    },
    Target {
        name: "zstd",
        about: "Zstandard streams, within the limit",
        weight: 10,
        generate: net::gen_zstd,
        run: net::run_zstd,
    },
    Target {
        name: "xz",
        about: "xz files (the Chromium download)",
        weight: 5,
        generate: net::gen_xz,
        run: net::run_xz,
    },
    Target {
        name: "screen",
        about: "page text on its way to the terminal: bars, title, clipboard, log, text mode; no control character gets through",
        weight: 10,
        generate: net::gen_screen,
        run: net::run_screen,
    },
    Target {
        name: "form",
        about: "form fields: values, limits, steps and patterns; cleaning a value twice is cleaning it once",
        weight: 10,
        generate: gen_form,
        run: run_form,
    },
    Target {
        name: "filters",
        about: "ad-blocking filter lists and requests; more rules never block less",
        weight: 10,
        generate: gen_filters,
        run: run_filters,
    },
    Target {
        name: "shader",
        about: "WebGL shaders compiled, linked and drawn with, within the time given",
        weight: 5,
        generate: gl::gen_shader,
        run: gl::run_shader,
    },
    Target {
        name: "webgl",
        about: "calls of WebGL's methods; objects stay within their memory and give it back",
        weight: 5,
        generate: gl::gen_calls,
        run: gl::run_calls,
    },
];

pub fn by_name(name: &str) -> Option<&'static Target> {
    TARGETS.iter().find(|t| t.name == name)
}

// ----------------------------------------------------------------- seeds

pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

pub(crate) fn files(dir: &Path, exts: &[&str], out: &mut Vec<Vec<u8>>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for p in paths {
        if p.is_dir() {
            files(&p, exts, out);
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| exts.contains(&e))
        {
            if let Ok(b) = std::fs::read(&p) {
                out.push(b);
            }
        }
    }
}

/// Seed files, read once, always in the same order.
struct Seeds {
    html: Vec<Vec<u8>>,
    js: Vec<Vec<u8>>,
    css: Vec<Vec<u8>>,
    images: Vec<Vec<u8>>,
    webp: Vec<Vec<u8>>,
    streams: Vec<Vec<u8>>,
    fonts: Vec<Vec<u8>>,
    media: Vec<Vec<u8>>,
}

fn seeds() -> &'static Seeds {
    static S: OnceLock<Seeds> = OnceLock::new();
    S.get_or_init(|| {
        let r = repo();
        let mut html = Vec::new();
        files(&r.join("tests/differential"), &["html"], &mut html);
        files(&r.join("tests/fixtures/pages"), &["html"], &mut html);
        let mut js = Vec::new();
        files(&r.join("crates/kelp/tests/js"), &["js"], &mut js);
        let mut css = Vec::new();
        files(&r.join("tests/differential"), &["css"], &mut css);
        for h in &html {
            let s = String::from_utf8_lossy(h);
            if let (Some(a), Some(b)) = (s.find("<style>"), s.find("</style>")) {
                if a + 7 <= b {
                    css.push(s[a + 7..b].as_bytes().to_vec());
                }
            }
            for part in s.split("<script>").skip(1) {
                if let Some(end) = part.find("</script>") {
                    js.push(part.as_bytes()[..end].to_vec());
                }
            }
        }
        let mut images = Vec::new();
        files(
            &r.join("tests/fixtures/codec"),
            &["png", "jpg", "gif", "bmp", "webp"],
            &mut images,
        );
        let mut webp = Vec::new();
        files(&r.join("tests/fixtures/codec"), &["webp"], &mut webp);
        let text: Vec<u8> = (0..5000u32).map(|i| (i * i % 251) as u8).collect();
        let mut streams = vec![
            cs_codec::zlib::compress(&text, 6),
            cs_codec::zlib::compress(b"hello hello hello hello", 1),
            cs_codec::gzip::compress(&text, 9),
            cs_codec::zlib::compress(&[], 6),
        ];
        files(&r.join("tests/fixtures/codec"), &["br"], &mut streams);
        let mut fonts = Vec::new();
        for p in [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSerif-Regular.ttf",
        ] {
            if let Ok(b) = std::fs::read(p) {
                fonts.push(b);
            }
        }
        let web = r.join("tests/golden/fonts");
        files(&web, &["ttf", "otf", "woff", "woff2"], &mut fonts);
        // unpacked too, so that mutations reach what compression hides
        for f in fonts.clone() {
            if f.starts_with(b"wOF") {
                fonts.extend(cs_font::woff::unpack(f));
            }
        }
        let mut media = Vec::new();
        files(
            &r.join("tests/fixtures/media"),
            &["wav", "flac", "mp3", "ogg", "opus", "webm", "mp4", "ivf"],
            &mut media,
        );
        Seeds {
            html,
            js,
            css,
            images,
            webp,
            streams,
            fonts,
            media,
        }
    })
}

/// Text tokens for mutating markup, style and script.
const TEXT_TOKENS: &[&[u8]] = &[
    b"<",
    b">",
    b"</",
    b"<!--",
    b"-->",
    b"&",
    b"&#x",
    b";",
    b"\"",
    b"'",
    b"=",
    b"{",
    b"}",
    b"(",
    b")",
    b"[",
    b"]",
    b"<table>",
    b"<td>",
    b"<select>",
    b"<template>",
    b"<svg>",
    b"<math>",
    b"<script>",
    b"</script>",
    b"<style>",
    b"<b>",
    b"<p>",
    b"@media",
    b"var(",
    b"calc(",
    b"!important",
    b"\\",
    b"/*",
    b"*/",
    b"function",
    b"=>",
    b"yield",
    b"await",
    b"class",
    b"`",
    b"${",
    b"...",
    b"?.",
    b"??",
    b"\\u{",
    b"(?<",
    b"0x",
    b"1e999",
    b"\0",
    b"\r",
    b"\xef\xbb\xbf",
    b"\xe2\x80\xae",
    b"\xf4\x8f\xbf\xbf",
    b"\xed\xa0\x80",
    b"\xff",
];

fn mixed(rng: &mut Rng, grammar: fn(&mut Rng) -> String, seeds: &[Vec<u8>]) -> Vec<u8> {
    match rng.below(8) {
        0..=3 => grammar(rng).into_bytes(),
        4 | 5 if !seeds.is_empty() => {
            let mut d = rng.pick(seeds).clone();
            mutate(&mut d, rng, TEXT_TOKENS, seeds);
            d
        }
        _ => {
            let mut d = grammar(rng).into_bytes();
            mutate(&mut d, rng, TEXT_TOKENS, seeds);
            d
        }
    }
}

fn text(d: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(d)
}

// ------------------------------------------------------------ JavaScript

fn gen_js(rng: &mut Rng) -> Vec<u8> {
    mixed(rng, |r| js::program(r, false), &seeds().js)
}

fn run_js_parse(d: &[u8]) -> Result<(), String> {
    let s = text(d);
    let _ = kelp::parser::parse(&s);
    Ok(())
}

fn new_vm() -> kelp::Vm {
    let mut vm = kelp::Vm::new();
    vm.host.console = Box::new(|_, _| {});
    // instructions, not time: the same input always stops at the same place
    vm.budget = Some(2_000_000);
    vm.over_memory = Some(cs_mem::over_budget);
    vm.would_exceed = Some(cs_mem::would_exceed);
    vm
}

fn run_js(d: &[u8]) -> Result<(), String> {
    let s = text(d);
    let mut vm = new_vm();
    let _ = vm.eval_script(&s, "fuzz.js", false);
    vm.budget = Some(2_000_000);
    vm.run_jobs();
    Ok(())
}

/// Run `src` and say what it did: console lines, an uncaught exception,
/// the final values of the program's variables.
fn observe(src: &str, stress: Option<usize>) -> (String, u64) {
    use std::cell::RefCell;
    use std::rc::Rc;
    let log = Rc::new(RefCell::new(Vec::<String>::new()));
    let mut vm = new_vm();
    if let Some(n) = stress {
        vm.heap.set_stress(n);
    }
    let l = log.clone();
    vm.host.console = Box::new(move |level, text| l.borrow_mut().push(format!("{level} {text}")));
    if vm.eval_script(src, "gc.js", false).is_err() {
        log.borrow_mut().push("uncaught".into());
    }
    vm.budget = Some(2_000_000);
    vm.run_jobs();
    vm.budget = Some(2_000_000);
    let summary = "[a, b, c, o, s, n, arr, m, x].map((v) => { try { return typeof v + ':' + String(v).slice(0, 200); } catch (e) { return 'E'; } }).join('|')";
    match vm.eval_script(summary, "summary.js", true) {
        Ok(kelp::value::Value::Str(r)) => log.borrow_mut().push(r.to_string()),
        _ => log.borrow_mut().push("no summary".into()),
    }
    let out = log.borrow().join("\n");
    (out, vm.stats.steps)
}

fn run_js_gc(d: &[u8]) -> Result<(), String> {
    // weak references and finalizers may see collections: not compared
    let s = text(d)
        .replace("WeakRef", "Object")
        .replace("FinalizationRegistry", "Object");
    let (plain, steps) = observe(&s, None);
    if plain.contains("Script ran too long") || plain.contains("Out of memory") {
        return Ok(()); // stopped by a limit: where it stopped may differ
    }
    // a collection every 7 allocations walks the whole heap each time: a
    // long program would take minutes, so only short ones are compared
    if steps > 200_000 {
        return Ok(());
    }
    let (stressed, _) = observe(&s, Some(7));
    if plain != stressed {
        let at = plain
            .bytes()
            .zip(stressed.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let lo = at.saturating_sub(60);
        let cut = |t: &str| {
            String::from_utf8_lossy(&t.as_bytes()[lo.min(t.len())..(at + 60).min(t.len())])
                .into_owned()
        };
        return Err(format!(
            "gc changes output: {:?} / with collections: {:?}",
            cut(&plain),
            cut(&stressed)
        ));
    }
    Ok(())
}

// ----------------------------------------------------------------- regex

fn gen_regex(rng: &mut Rng) -> Vec<u8> {
    let mut d = data::regex(rng).into_bytes();
    if rng.chance(1, 4) {
        mutate(
            &mut d,
            rng,
            &[b"(", b")", b"[", b"]", b"\\", b"{", b"}", b"|", b"*", b"?"],
            &[],
        );
    }
    d
}

fn run_regex(d: &[u8]) -> Result<(), String> {
    let s = text(d);
    let mut parts = s.splitn(3, '\0');
    let pat: Vec<u16> = parts.next().unwrap_or("").encode_utf16().collect();
    let flags: Vec<u16> = parts.next().unwrap_or("").encode_utf16().collect();
    let subject: Vec<u16> = parts.next().unwrap_or("").encode_utf16().collect();
    let Some(flags) = kelp::regex::Flags::parse(&flags) else {
        return Ok(());
    };
    let Ok(re) = kelp::regex::Regex::new(&pat, flags) else {
        return Ok(());
    };
    let mut start = 0;
    for _ in 0..8 {
        if start > subject.len() {
            break;
        }
        match re.exec(&subject, start) {
            Ok(Some(caps)) => {
                for (i, c) in caps.iter().enumerate() {
                    if let Some((a, b)) = c {
                        if a > b || *b > subject.len() {
                            return Err(format!(
                                "capture out of bounds: group {i} at {a}..{b} in {}",
                                subject.len()
                            ));
                        }
                    }
                }
                let Some(Some((a, b))) = caps.first() else {
                    return Err("capture out of bounds: no match range".into());
                };
                if *a < start {
                    return Err(format!(
                        "capture out of bounds: match at {a} before start {start}"
                    ));
                }
                start = if b > a { *b } else { b + 1 };
            }
            Ok(None) | Err(_) => break,
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ JSON

fn gen_json(rng: &mut Rng) -> Vec<u8> {
    let mut d = data::json(rng).into_bytes();
    if rng.chance(1, 4) {
        mutate(
            &mut d,
            rng,
            &[b"[", b"]", b"{", b"}", b"\"", b",", b":", b"\\u", b"1e"],
            &[],
        );
    }
    d
}

fn run_json(d: &[u8]) -> Result<(), String> {
    let s = text(d);
    let mut vm = new_vm();
    let src = format!(
        "var r = 'ok'; try {{ var v = JSON.parse({}); var t = JSON.stringify(v); \
         if (t !== undefined && JSON.stringify(JSON.parse(t)) !== t) r = 'unstable ' + t.slice(0, 200); }} \
         catch (e) {{ if (!(e instanceof SyntaxError) && !(e instanceof RangeError)) r = 'threw ' + e; }} r",
        js::js_string(&s)
    );
    match vm.eval_script(&src, "json.js", true) {
        Ok(kelp::value::Value::Str(r)) if r.to_string() == "ok" => Ok(()),
        Ok(kelp::value::Value::Str(r)) => Err(format!("json: {r}")),
        _ => Ok(()), // the budget ran out, or memory
    }
}

// ------------------------------------------------------------------ HTML

fn gen_html(rng: &mut Rng) -> Vec<u8> {
    mixed(rng, |r| html::fragment(r, 8), &seeds().html)
}

fn run_html(d: &[u8]) -> Result<(), String> {
    let s = text(d);
    let doc = cs_html::parse_document(&s, true);
    // A document with a `plaintext` element cannot round-trip: its
    // serialization is raw text, so the end tag `</plaintext>` reparses as
    // text (HTML spec, serializing HTML fragments). Parse and serialize,
    // but skip the stability check.
    let has_plaintext = doc
        .nodes
        .iter()
        .enumerate()
        .any(|(i, _)| doc.tag(cs_dom::NodeId(i as u32)) == Some("plaintext"));
    // Likewise a `form` inside a `form`: the parser can build one when the
    // outer form is out of scope at its end tag (`<form><marquee></form>
    // <form>`), but a `form` start tag is ignored while the form element
    // pointer is set, so the serialization reparses without the inner form
    // (HTML spec, "in body" insertion mode, `form` start tag).
    let nested_form = (0..doc.nodes.len() as u32).map(cs_dom::NodeId).any(|n| {
        doc.tag(n) == Some("form") && {
            let mut p = doc.parent(n);
            let mut found = false;
            while let Some(a) = p {
                if doc.tag(a) == Some("form") {
                    found = true;
                    break;
                }
                p = doc.parent(a);
            }
            found
        }
    });
    let once = cs_html::serialize::outer_html(&doc, cs_dom::ROOT);
    // the serialization is not always the input's tree, but serializing
    // what it parses to must be stable after one more round
    let doc2 = cs_html::parse_document(&once, true);
    let twice = cs_html::serialize::outer_html(&doc2, cs_dom::ROOT);
    let doc3 = cs_html::parse_document(&twice, true);
    let thrice = cs_html::serialize::outer_html(&doc3, cs_dom::ROOT);
    if !has_plaintext && !nested_form && thrice != twice {
        let at = twice
            .bytes()
            .zip(thrice.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let lo = at.saturating_sub(40);
        let near = |t: &str| {
            String::from_utf8_lossy(&t.as_bytes()[lo.min(t.len())..(at + 40).min(t.len())])
                .into_owned()
        };
        // the nearest open tag before the difference, so that different
        // causes get different signatures (the text before the first ':')
        let head = String::from_utf8_lossy(&twice.as_bytes()[..at.min(twice.len())]).into_owned();
        let mut tag = String::from("text");
        let mut rest = head.as_str();
        while let Some(i) = rest.rfind('<') {
            let t = &rest[i + 1..];
            let end = t
                .find(|c: char| !c.is_ascii_alphanumeric())
                .unwrap_or(t.len());
            if end > 0 {
                tag = t[..end].to_ascii_lowercase();
                break;
            }
            rest = &rest[..i];
        }
        return Err(format!(
            "html reparse unstable near {tag}: at byte {at}: {:?} / {:?}",
            near(&twice),
            near(&thrice)
        ));
    }
    // fragments, in a few contexts
    let mut doc = cs_html::parse_document(
        "<body><table><tr></tr></table><select></select><svg></svg>",
        false,
    );
    let ctxs: Vec<cs_dom::NodeId> = (0..doc.nodes.len() as u32)
        .map(cs_dom::NodeId)
        .filter(|&n| doc.element(n).is_some())
        .collect();
    for c in ctxs {
        let _ = cs_html::parse_fragment(&mut doc, c, &s);
    }
    Ok(())
}

// ------------------------------------------------------------------- CSS

fn gen_css(rng: &mut Rng) -> Vec<u8> {
    mixed(rng, css::stylesheet, &seeds().css)
}

fn run_css(d: &[u8]) -> Result<(), String> {
    let s = text(d);
    fn walk(rules: &[cs_css::parser::Rule]) {
        for r in rules {
            match r {
                cs_css::parser::Rule::Style { prelude, decls, .. } => {
                    let _ = cs_css::selector::parse_selector_list(prelude);
                    for dcl in decls.iter() {
                        let v: String = cs_css::parser::to_css(&dcl.value);
                        let _ = cs_css::cascade::supports_declaration(&dcl.name, &v);
                    }
                }
                cs_css::parser::Rule::Media { rules, .. }
                | cs_css::parser::Rule::Supports { rules, .. }
                | cs_css::parser::Rule::Layer { rules, .. }
                | cs_css::parser::Rule::Container { rules, .. }
                | cs_css::parser::Rule::Scope { rules, .. } => walk(rules),
                _ => {}
            }
        }
    }
    walk(&cs_css::parser::parse_stylesheet(&s));
    let cvs = cs_css::parser::parse_component_values(&s);
    let _ = cs_css::selector::parse_selector_list(&cvs);
    Ok(())
}

// ------------------------------------------------------------ the engine

fn gen_layout(rng: &mut Rng) -> Vec<u8> {
    let strip = |d: Vec<u8>| {
        // no scripts: this target is the style and layout path
        String::from_utf8_lossy(&d)
            .replace("<script", "<x-script")
            .into_bytes()
    };
    match rng.below(3) {
        0 => {
            let mut s = format!("<!DOCTYPE html><style>{}</style>", css::stylesheet(rng));
            s.push_str(&html::fragment(rng, 8));
            strip(s.into_bytes())
        }
        _ => strip(mixed(rng, |r| html::fragment(r, 8), &seeds().html)),
    }
}

fn gen_page(rng: &mut Rng) -> Vec<u8> {
    if rng.chance(1, 4) && !seeds().html.is_empty() {
        let mut d = rng.pick(&seeds().html).clone();
        mutate(&mut d, rng, TEXT_TOKENS, &seeds().html);
        d
    } else {
        html::page(rng).into_bytes()
    }
}

fn gen_policy(rng: &mut Rng) -> Vec<u8> {
    let mut d = policy::page(rng, 3).into_bytes();
    if rng.chance(1, 4) {
        mutate(&mut d, rng, TEXT_TOKENS, &[]);
    }
    d
}

/// Load `d` as a page in the native engine, let it run briefly, and check
/// that it saved no file and that no box has a coordinate or size that is
/// not finite.
fn load(d: &[u8], wait_ms: u64) -> Result<(), String> {
    let path = std::env::temp_dir().join(format!("cs-fuzz-{}.html", std::process::id()));
    std::fs::write(&path, d).map_err(|e| format!("io: {e}"))?;
    let url = format!("file://{}", path.display());
    let vp = cs_api::Viewport {
        width: 800,
        height: 600,
        scale: 1.0,
    };
    let loaded = cs_native::load_settled(
        &url,
        vp,
        std::time::Duration::from_millis(wait_ms),
        std::time::Duration::from_millis(10),
        std::sync::Arc::new(cs_font::FontDb::system()),
    );
    let _ = std::fs::remove_file(&path);
    let loaded = loaded?;
    if let Some(url) = loaded.saved.first() {
        return Err(format!("a page saved a file unasked: {url}"));
    }
    let dump = loaded.dump;
    for line in dump.lines() {
        if let Some(i) = line.rfind('[') {
            let rect = &line[i..];
            if rect.contains("NaN") || rect.contains("inf") {
                return Err(format!("layout non-finite box: {}", line.trim()));
            }
        }
    }
    Ok(())
}

fn gen_svg(rng: &mut Rng) -> Vec<u8> {
    match rng.below(8) {
        0..=4 => svg::document(rng).into_bytes(),
        5 => {
            // path data alone, in a shape
            let d = svg::path_data(rng);
            format!("<body style='margin:0'><svg width=100 height=100><path d='{d}' stroke=red fill=blue></path></svg>")
                .into_bytes()
        }
        _ => {
            let mut d = svg::document(rng).into_bytes();
            mutate(&mut d, rng, TEXT_TOKENS, &[]);
            d
        }
    }
}

/// Lay out and paint an SVG document (at two scales, scrolled), and check
/// every box and every polygon of every scene is finite and bounded.
fn run_svg(d: &[u8]) -> Result<(), String> {
    use cs_css::{Cascade, ElementState, MediaContext};
    let s = text(d);
    let doc = cs_html::parse_document(&s, false);
    let media = MediaContext {
        width: 800.0,
        height: 600.0,
        dpr: 1.0,
        dark: false,
    };
    let mut cascade = Cascade::new();
    for st in doc.elements_by_tag(cs_dom::ROOT, "style") {
        cascade.add_author_sheet(&doc.text_content(st), &|u| u.to_string(), &media);
    }
    let styles = cascade.compute(&doc, &media, &ElementState::default());
    // the reference fonts (when the machine has them), so text is drawn
    static FONTS: std::sync::OnceLock<cs_font::FontDb> = std::sync::OnceLock::new();
    let fonts = FONTS.get_or_init(cs_font::FontDb::reference);
    let layout = cs_layout::layout(
        &doc,
        &styles,
        fonts,
        &|_| cs_layout::ImageState::Broken,
        800.0,
        600.0,
    );
    let mut bad = None;
    layout.walk(&mut |f| {
        let r = f.rect;
        if bad.is_none()
            && !(r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite())
        {
            bad = Some(format!("non-finite box {r:?} ({:?})", f.node));
        }
        if let cs_layout::FragKind::Svg(scene) = &f.kind {
            if scene.items.len() > cs_layout::svg::MAX_ELEMENTS * 2 {
                bad = Some(format!("{} items", scene.items.len()));
            }
            for it in &scene.items {
                for p in &it.polys {
                    if p.iter().any(|&(x, y)| {
                        !x.is_finite()
                            || !y.is_finite()
                            || x.abs() > cs_layout::svg::MAX_COORD as f32
                            || y.abs() > cs_layout::svg::MAX_COORD as f32
                    }) {
                        bad = Some("a polygon with a coordinate out of range".to_string());
                    }
                }
            }
        }
    });
    if let Some(b) = bad {
        return Err(b);
    }
    for (w, h, scale, scroll) in [(300u32, 200u32, 1.0f32, 0.0f32), (200, 150, 2.0, 40.0)] {
        let mut frame = cs_api::Frame::new(w, h);
        let none = |_: &str| None;
        let images = |_: cs_dom::NodeId| None;
        let o = cs_paint::PaintOptions {
            fonts,
            scale,
            scroll_x: 0.0,
            scroll_y: scroll,
            images: &images,
            backgrounds: &none,
            focus: None,
            marks: cs_paint::Marks::default(),
            highlights: &[],
            current_highlight: &[],
            frames: None,
            media: &|_| None,
        };
        cs_paint::paint(&layout, &mut frame, &o);
    }
    // the same markup as an SVG file (an image): parsed as XML, styled,
    // drawn at a few sizes; the intrinsic size is finite and positive
    if let Some(at) = s.find("<svg") {
        if let Some(img) = cs_paint::SvgImage::parse(s[at..].as_bytes()) {
            let (w, h) = (img.width, img.height);
            if !(w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0) {
                return Err(format!("SVG image size {w}x{h}"));
            }
            for (w, h) in [(64u32, 48u32), (1, 300), (5000, 5000)] {
                if let Some(r) = img.render(fonts, w, h) {
                    if r.rgba.len() != r.width as usize * r.height as usize * 4 {
                        return Err("an SVG rendering of the wrong size".to_string());
                    }
                }
            }
        }
    }
    Ok(())
}

fn run_layout(d: &[u8]) -> Result<(), String> {
    load(d, 1500)
}

fn run_page(d: &[u8]) -> Result<(), String> {
    load(d, 400)
}

// ---------------------------------------------------------- binary data

fn gen_image(rng: &mut Rng) -> Vec<u8> {
    let s = &seeds().images;
    if s.is_empty() {
        return Vec::new();
    }
    let mut d = rng.pick(s).clone();
    mutate(
        &mut d,
        rng,
        &[
            b"IHDR",
            b"IDAT",
            b"IEND",
            b"PLTE",
            b"tRNS",
            b"\xff\xd8",
            b"\xff\xc0",
            b"\xff\xc2",
            b"\xff\xda",
            b"\xff\xdd",
            b"GIF89a",
            b"NETSCAPE2.0",
            b"BM",
        ],
        &[],
    );
    d
}

fn run_image(d: &[u8]) -> Result<(), String> {
    let dims = cs_codec::image_dimensions(d);
    if let Ok(img) = cs_codec::decode_image(d) {
        if (img.width as usize) * (img.height as usize) * 4 != img.data.len() {
            return Err(format!(
                "image size mismatch: {}x{} with {} bytes",
                img.width,
                img.height,
                img.data.len()
            ));
        }
        if let Ok((w, h)) = dims {
            if (w, h) != (img.width, img.height) {
                return Err(format!(
                    "image dimensions disagree: header {w}x{h}, decoded {}x{}",
                    img.width, img.height
                ));
            }
        }
    }
    if cs_codec::gif::is_gif(d) {
        let _ = cs_codec::gif::decode_frames(d, 8);
    }
    if cs_codec::webp::is_webp(d) {
        let _ = cs_codec::webp::decode_frames(d, 8);
    }
    Ok(())
}

/// The chunks of a RIFF/WEBP file (tag, body), sizes trusted as far as
/// the data goes.
fn webp_chunks(d: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let mut out = Vec::new();
    let mut p = 12;
    while p + 8 <= d.len() {
        let tag = [d[p], d[p + 1], d[p + 2], d[p + 3]];
        let n = u32::from_le_bytes([d[p + 4], d[p + 5], d[p + 6], d[p + 7]]) as usize;
        let body = d[p + 8..(p + 8 + n).min(d.len())].to_vec();
        p += 8 + n + (n & 1);
        if tag == *b"ANMF" && body.len() > 16 {
            // the frame's own chunks, as if they were top-level
            let mut inner = b"RIFF\0\0\0\0WEBP".to_vec();
            inner.extend_from_slice(&body[16..]);
            out.extend(webp_chunks(&inner));
        }
        out.push((tag, body));
    }
    out
}

fn put_chunk(out: &mut Vec<u8>, tag: &[u8], body: &[u8]) {
    out.extend_from_slice(tag);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    if body.len() & 1 == 1 {
        out.push(0);
    }
}

fn riff(chunks: &[u8]) -> Vec<u8> {
    let mut d = b"RIFF".to_vec();
    d.extend_from_slice(&(chunks.len() as u32 + 4).to_le_bytes());
    d.extend_from_slice(b"WEBP");
    d.extend_from_slice(chunks);
    d
}

fn u24(out: &mut Vec<u8>, v: usize) {
    out.extend_from_slice(&(v as u32).to_le_bytes()[..3]);
}

/// WebP inputs: a seed mutated whole; a seed with one chunk's payload
/// mutated and the sizes fixed up, so the damage reaches the VP8/VP8L/ALPH
/// decoders; or a new extended file assembled from the seeds' image
/// chunks, with random canvas, frame rectangles, flags and alpha headers.
fn gen_webp(rng: &mut Rng) -> Vec<u8> {
    const TOKENS: &[&[u8]] = &[
        b"RIFF",
        b"WEBP",
        b"VP8 ",
        b"VP8L",
        b"VP8X",
        b"ALPH",
        b"ANIM",
        b"ANMF",
        b"\x9d\x01\x2a",
        b"\x2f",
    ];
    let s = &seeds().webp;
    if s.is_empty() {
        return Vec::new();
    }
    let seed = rng.pick(s).clone();
    let chunks = webp_chunks(&seed);
    match rng.below(3) {
        0 => {
            let mut d = seed;
            mutate(&mut d, rng, TOKENS, s);
            d
        }
        1 => {
            let k = rng.below(chunks.len().max(1));
            let mut body = Vec::new();
            for (i, (tag, b)) in chunks.iter().enumerate() {
                if tag == b"ANMF" {
                    continue;
                }
                let mut b = b.clone();
                if i == k {
                    mutate(&mut b, rng, &[], &[]);
                }
                put_chunk(&mut body, tag, &b);
                if tag == b"VP8 " || tag == b"VP8L" {
                    break;
                }
            }
            riff(&body)
        }
        _ => {
            let images: Vec<_> = chunks
                .iter()
                .chain(webp_chunks(rng.pick(s)).iter())
                .filter(|(t, _)| t == b"VP8 " || t == b"VP8L")
                .cloned()
                .collect();
            let alphas: Vec<_> = chunks
                .iter()
                .filter(|(t, _)| t == b"ALPH")
                .cloned()
                .collect();
            if images.is_empty() {
                return seed;
            }
            let (cw, ch) = (rng.range(1, 80), rng.range(1, 80));
            let animated = rng.chance(2, 3);
            let mut body = Vec::new();
            let mut x = vec![if animated { 0x12 } else { 0x10 }, 0, 0, 0];
            u24(&mut x, cw - 1);
            u24(&mut x, ch - 1);
            put_chunk(&mut body, b"VP8X", &x);
            let frame = |rng: &mut Rng, out: &mut Vec<u8>| {
                let (tag, img) = rng.pick(&images).clone();
                if tag == *b"VP8 " && (rng.chance(1, 2)) {
                    let mut a = if !alphas.is_empty() && rng.chance(1, 2) {
                        rng.pick(&alphas).1.clone()
                    } else {
                        let mut a = vec![rng.below(256) as u8];
                        a.extend((0..rng.small() * 50).map(|_| rng.below(256) as u8));
                        a
                    };
                    if rng.chance(1, 3) && !a.is_empty() {
                        a[0] = rng.below(256) as u8;
                    }
                    put_chunk(out, b"ALPH", &a);
                }
                put_chunk(out, &tag, &img);
            };
            if animated {
                put_chunk(&mut body, b"ANIM", &[0, 0, 0, 0, 0, 0]);
                for _ in 0..rng.range(1, 5) {
                    let mut f = Vec::new();
                    u24(&mut f, rng.below(cw / 2 + 1));
                    u24(&mut f, rng.below(ch / 2 + 1));
                    u24(&mut f, rng.range(1, cw + 1) - 1);
                    u24(&mut f, rng.range(1, ch + 1) - 1);
                    u24(&mut f, rng.below(1000));
                    f.push(rng.below(4) as u8);
                    frame(rng, &mut f);
                    put_chunk(&mut body, b"ANMF", &f);
                }
            } else {
                frame(rng, &mut body);
            }
            let mut d = riff(&body);
            if rng.chance(1, 3) {
                mutate(&mut d, rng, TOKENS, s);
            }
            d
        }
    }
}

fn run_webp(d: &[u8]) -> Result<(), String> {
    run_image(d)?;
    let dims = cs_codec::webp::dimensions(d);
    let still = cs_codec::webp::decode(d);
    let Ok(frames) = cs_codec::webp::decode_frames(d, 8) else {
        return Ok(());
    };
    if frames.len() > 8 {
        return Err(format!("{} frames, at most 8 asked", frames.len()));
    }
    for (i, f) in frames.iter().enumerate() {
        let (w, h) = (f.image.width, f.image.height);
        if (w as usize) * (h as usize) * 4 != f.image.data.len() {
            return Err(format!(
                "frame {i}: {w}x{h} with {} bytes",
                f.image.data.len()
            ));
        }
        if let Ok(dm) = dims {
            if dm != (w, h) {
                return Err(format!("frame {i} is {w}x{h}, the header says {dm:?}"));
            }
        }
    }
    match (still, frames.first()) {
        (Ok(img), Some(f)) if img != f.image => Err("the still image is not frame 1".into()),
        (Err(e), Some(_)) => Err(format!("frames decode but the still image fails: {e}")),
        (Ok(_), None) => Err("a still image but no frames".into()),
        _ => Ok(()),
    }
}

mod media;
use media::{gen_feed, gen_media, gen_sound, gen_video, run_feed, run_media, run_packets};

/// Two sizes, two rates and pixels, which are samples too.
fn gen_encode(rng: &mut Rng) -> Vec<u8> {
    let mut d = vec![
        rng.range(1, 70) as u8,
        rng.range(1, 70) as u8,
        rng.below(256) as u8,
        rng.below(256) as u8,
    ];
    let n = rng.range(1, 60_000);
    // noise, flat areas and a mix
    while d.len() < n {
        let v = rng.next().to_le_bytes();
        match rng.below(3) {
            0 => d.extend(v),
            1 => d.extend([v[0]; 200]),
            _ => {
                let from = rng.below(d.len());
                d.extend_from_within(from..(from + 800).min(d.len()));
            }
        }
    }
    d
}

fn run_encode(d: &[u8]) -> Result<(), String> {
    use cs_media::audio::opus::OpusEncoder;
    use cs_media::video::vp8::{Vp8Decoder, Vp8Encoder};
    use cs_media::video::{Decoder, Frame};
    let Some((&[w, h, rate, sound_rate], data)) = d.split_first_chunk::<4>() else {
        return Ok(());
    };
    let (w, h) = (w.max(1) as usize, h.max(1) as usize);
    let mut enc = Vp8Encoder::new(rate as u32 * 8000);
    let mut dec = Vp8Decoder::default();
    let mut sound = OpusEncoder::new(1 + (w & 1), sound_rate as u32 * 2000);
    let track = |kind, codec, extra| cs_media::Track {
        kind,
        codec,
        extra,
        delay_us: 0,
        preroll_us: 0,
    };
    let (width, height) = (w as u32, h as u32);
    let (rate, channels) = (48000, 1 + (w as u32 & 1));
    let tracks = [
        track(
            cs_media::Kind::Video { width, height },
            cs_media::Codec::Vp8,
            Vec::new(),
        ),
        track(
            cs_media::Kind::Audio { rate, channels },
            cs_media::Codec::Opus,
            sound.head(),
        ),
    ];
    let mut file = cs_media::mux::WebmWriter::new(&tracks).map_err(|e| e.to_string())?;
    let mut count = 0;
    for (i, px) in data.chunks_exact(w * h * 4).take(12).enumerate() {
        let src = Frame::from_rgba(w, h, px);
        let at = (i as i64 * 33_333, 33_333);
        let e = enc.encode(&src, 0.033, i == 5).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        dec.decode(&e.data, &mut out).map_err(|e| e.to_string())?;
        let shown = enc.shown().map(|f| f.packed());
        if out.len() != 1 || Some(out[0].packed()) != shown {
            return Err(format!("picture {i} is not what the encoder expects"));
        }
        file.push(0, at, e.key, &e.data)
            .map_err(|e| e.to_string())?;
        // any bits are a number, a huge or an odd one too
        let samples = px.as_chunks::<4>().0.iter().take(1920);
        let pcm: Vec<f32> = samples.map(|b| f32::from_le_bytes(*b)).collect();
        let packet = sound.encode(&pcm);
        file.push(1, at, true, &packet).map_err(|e| e.to_string())?;
        count += 2;
    }
    if count == 0 {
        return Ok(());
    }
    let file = file.finish();
    let source = Box::new(cs_media::Memory(file.into()));
    let mut d = cs_media::demux::open(source).map_err(|e| e.to_string())?;
    let mut hear = cs_media::audio::Stream::new(&tracks[1], None).map_err(|e| e.to_string())?;
    while let Some(p) = d.next().map_err(|e| e.to_string())? {
        count -= 1;
        if p.track == 1 {
            let mut pcm = Vec::new();
            hear.decode(&p, &mut pcm).map_err(|e| e.to_string())?;
        }
    }
    match count {
        0 => Ok(()),
        _ => Err(format!("{count} packets are missing")),
    }
}

fn gen_inflate(rng: &mut Rng) -> Vec<u8> {
    let mut d = rng.pick(&seeds().streams).clone();
    mutate(&mut d, rng, &[], &seeds().streams);
    d
}

fn run_inflate(d: &[u8]) -> Result<(), String> {
    let _ = cs_codec::zlib::decompress(d);
    let _ = cs_codec::inflate::decompress(d);
    let _ = cs_codec::gzip::decompress(d);
    let _ = cs_codec::brotli::decompress_limited(d, 1 << 26);
    Ok(())
}

fn gen_font(rng: &mut Rng) -> Vec<u8> {
    let s = &seeds().fonts;
    if s.is_empty() {
        return Vec::new();
    }
    let mut d = rng.pick(s).clone();
    mutate(
        &mut d,
        rng,
        &[
            b"glyf",
            b"loca",
            b"cmap",
            b"head",
            b"hhea",
            b"hmtx",
            b"CFF ",
            b"CFF2",
            b"fvar",
            b"gvar",
            b"HVAR",
            b"kern",
            b"GPOS",
            b"GSUB",
            b"GDEF",
            b"COLR",
            b"CPAL",
            b"CBDT",
            b"CBLC",
            b"sbix",
            b"liga",
            b"kern",
            b"DFLT",
            b"maxp",
            b"\x00\x01\x00\x00",
            b"ttcf",
        ],
        &[],
    );
    d
}

fn run_font(d: &[u8]) -> Result<(), String> {
    let _ = cs_font::ttf::Font::face_count(d);
    let font = cs_font::woff::unpack(d.to_vec())
        .and_then(|data| cs_font::ttf::Font::parse(data.into(), 0));
    if let Some(f) = font {
        let v = f.instance(&[(*b"wght", 650.0), (*b"SOFT", 30.0)]);
        for g in 0..8 {
            let _ = (v.outline(g), v.advance(g));
        }
        for c in ['a', 'W', 'é', '中', '\u{1F600}', ' ', '\u{0}', '\u{FFFF}'] {
            let g = f.glyph_index(c);
            let _ = (f.advance(g), f.left_side_bearing(g), f.kerning(g, g));
            let _ = f.outline(g);
        }
        for g in [0u16, 1, 2, 3, 100, 1000, 30000, 65535] {
            let _ = f.outline(g);
            let _ = f.advance(g);
        }
        shape_with(f)?;
    }
    Ok(())
}

/// Shape some text in `font` and draw it: every glyph has its place in the
/// text.
fn shape_with(font: cs_font::ttf::Font) -> Result<(), String> {
    use cs_font::{FontDb, FontSpec, WebFace, WebState};
    static NONE: std::sync::OnceLock<std::sync::Arc<FontDb>> = std::sync::OnceLock::new();
    let none = NONE.get_or_init(|| FontDb::from_dirs(&[]).into());
    let db = FontDb::with_web_faces(none.clone(), vec![WebFace::new("F")]);
    db.set_web_state(0, WebState::Ready(font.into()));
    for text in [
        "office AVATAR To. 3⁄4 -> => home arrow_back",
        "ABCDEFGHIJKLMNOPQRST😀👍🏽",
        "e\u{301}a\u{308}\u{304} q\u{307}\u{323} f\u{200c}i f\u{200d}i",
        "क्षत्रिय र्कि ि কো র্কি ਪ੍ਰਿ કો ସ୍ୱା கொ స్వ ಕೋ പ്രി ស្ត្រី កៀ မြန် င်္ဂ",
        "ශ්\u{200d}රී කෝ བསྒྲུབས ꦏꦿꦺꦴ ꦱ꧀ꦠꦿꦶ ᬓ᭄ᬱᭀ ᨾᩮᩬᩥ ᠮᠣᠩ ߞߊ߲߬",
        "السلام لا إله שלום",
    ] {
        for size in [16.0, 1e6] {
            let run = db.shape(text, &FontSpec::new("F", size));
            if let Some(g) = run
                .glyphs
                .iter()
                .find(|g| g.cluster >= text.len() || !g.x.is_finite() || !g.offset.0.is_finite())
            {
                return Err(format!("{g:?} in {text:?} at {size} px"));
            }
            for g in run.glyphs.iter().take(24) {
                let Some(image) = db.glyph(g.face, g.gid, size, 0.0, g.synth) else {
                    continue;
                };
                let n = image.coverage.len();
                if n != (image.width * image.height) as usize
                    || n > 0 && image.colors.is_some() && image.color_at(n - 1, [0; 3]).is_none()
                {
                    return Err(format!("the image of {g:?} at {size} px"));
                }
            }
        }
    }
    Ok(())
}

/// Text of a few scripts, some of it long and dull.
fn gen_shape(rng: &mut Rng) -> Vec<u8> {
    const RANGES: &[(u32, u32)] = &[
        (0x20, 0x7F),
        (0xA0, 0x24F),
        (0x300, 0x36F),
        (0x590, 0x5FF),
        (0x600, 0x6FF),
        (0x700, 0x74F),
        (0x7C0, 0x7FF),
        (0x900, 0x97F),
        (0x980, 0x9FF),
        (0xA00, 0xA7F),
        (0xA80, 0xAFF),
        (0xB00, 0xB7F),
        (0xB80, 0xBFF),
        (0xC00, 0xC7F),
        (0xC80, 0xCFF),
        (0xD00, 0xD7F),
        (0xD80, 0xDFF),
        (0xE00, 0xE7F),
        (0xF00, 0xFFF),
        (0x1000, 0x109F),
        (0x1100, 0x11FF),
        (0x1780, 0x17FF),
        (0x1800, 0x18AA),
        (0x1A20, 0x1AAD),
        (0x1B00, 0x1B7F),
        (0x200B, 0x200F),
        (0x2028, 0x202E),
        (0x2060, 0x206F),
        (0x3000, 0x30FF),
        (0xA980, 0xA9DF),
        (0xAC00, 0xD7A3),
        (0xFE00, 0xFE0F),
        (0x13000, 0x13455),
        (0x1F1E6, 0x1F64F),
    ];
    /// Halants, nuktas, joiners and letters that syllables turn on.
    const JOINTS: &str = "\u{94D}\u{930}\u{93F}\u{93C}\u{9CD}\u{9B0}\u{9C7}\u{A4D}\u{A30}\u{ACD}\u{AB0}\u{B4D}\u{B30}\u{B47}\u{BCD}\u{BC6}\u{C4D}\u{C30}\u{CCD}\u{CB0}\u{D4D}\u{D30}\u{D4E}\u{D46}\u{17D2}\u{179A}\u{17C1}\u{1039}\u{103A}\u{1004}\u{1031}\u{103C}\u{DCA}\u{DBB}\u{DD9}\u{F71}\u{FB2}\u{A9C0}\u{A9BA}\u{A9BF}\u{1B44}\u{1B3E}\u{1A60}\u{1A6E}\u{180B}\u{180E}\u{13430}\u{13437}\u{200C}\u{200D}\u{25CC}\u{644}\u{627} ";
    let joints: Vec<char> = JOINTS.chars().collect();
    let mut text = String::new();
    for _ in 0..1 + rng.small() {
        let range = *rng.pick(RANGES);
        let near: Vec<char> = (joints.iter().copied())
            .filter(|&c| (range.0..=range.1).contains(&(c as u32)) || c >= '\u{200C}')
            .collect();
        let times = if rng.chance(1, 40) { 3000 } else { 1 };
        let mut part = String::new();
        for _ in 0..1 + rng.small() {
            let c = rng.range(range.0 as usize, range.1 as usize + 1) as u32;
            part.extend(char::from_u32(c));
            if !near.is_empty() && rng.chance(1, 2) {
                part.push(*rng.pick(&near));
            }
        }
        text.push_str(&part.repeat(times / part.len().max(1) + 1));
    }
    text.into_bytes()
}

fn run_shape(d: &[u8]) -> Result<(), String> {
    use cs_font::{bidi, linebreak, FontDb, FontSpec, WebFace, WebState};
    static DB: OnceLock<(FontDb, FontSpec)> = OnceLock::new();
    let (db, spec) = DB.get_or_init(|| {
        let mut data = Vec::new();
        files(&repo().join("tests/golden/fonts"), &["woff2"], &mut data);
        let fonts: Vec<_> = (data.into_iter())
            .filter_map(|f| cs_font::ttf::Font::parse(cs_font::woff::unpack(f)?.into(), 0))
            .collect();
        let name = |i: usize| format!("F{i}");
        let faces = (0..fonts.len()).map(|i| WebFace::new(&name(i))).collect();
        let mut spec = FontSpec::new("F0", 16.0);
        spec.families = (0..fonts.len()).map(name).collect();
        let db = FontDb::with_web_faces(FontDb::from_dirs(&[]).into(), faces);
        for (i, font) in fonts.into_iter().enumerate() {
            db.set_web_state(i, WebState::Ready(font.into()));
        }
        (db, spec)
    });
    let text = &*String::from_utf8_lossy(d);
    let breaks = linebreak::breaks(text, linebreak::Rules::default());
    if !(breaks.is_sorted() && breaks.iter().all(|&b| text.is_char_boundary(b))) {
        return Err(format!("breaks {breaks:?} in {text:?}"));
    }
    for rtl in [false, true] {
        let _ = cs_font::arabic::visual_line(text, rtl);
        let line = db.shape_line(text, spec, rtl);
        let (_, runs) = bidi::levels(text, Some(rtl));
        let ends = runs.iter().skip(1).map(|r| r.0).chain([text.len()]);
        let (mut glyphs, mut width) = (0, 0.0);
        for (&(from, level), to) in runs.iter().zip(ends) {
            let run = db.shape_run(&text[from..to], spec, level % 2 == 1);
            let good = |g: &cs_font::ShapedGlyph| {
                text[from..to].is_char_boundary(g.cluster)
                    && g.cluster < to - from
                    && g.x.is_finite()
                    && g.offset.0.is_finite()
            };
            let sorted = run.glyphs.is_sorted_by_key(|g| g.cluster);
            if !sorted || !run.glyphs.iter().all(good) {
                let at: Vec<_> = run.glyphs.iter().map(|g| g.cluster).collect();
                return Err(format!("glyphs at {at:?} in {:?}", &text[from..to]));
            }
            glyphs += run.glyphs.len();
            width += run.width;
        }
        if line.glyphs.len() != glyphs || (line.width - width).abs() > 1.0 + width.abs() / 1e3 {
            return Err(format!("the line differs from its runs: {text:?}"));
        }
    }
    Ok(())
}

// --------------------------------------------------------------- network

fn gen_vtt(rng: &mut Rng) -> Vec<u8> {
    const PARTS: &[&[u8]] = &[
        b"\n",
        b"\n\n",
        b"\r\n",
        b"\r",
        b" --> ",
        b"-->",
        b"00:01.000",
        b"00:02.500",
        b"1:59:59.999",
        b"99999999999:00:00.000",
        b"00:60.000",
        b" line:0",
        b" line:-1",
        b" line:50%,end",
        b" line:1e9",
        b" position:10%,line-left",
        b" position:101%",
        b" size:33.3%",
        b" align:start",
        b" vertical:rl",
        b" region:a",
        b"NOTE ",
        b"STYLE",
        b"<b>",
        b"</b>",
        b"<i.loud>",
        b"<v Bob>",
        b"<00:01.500>",
        b"<rt>",
        b"</rt>",
        b"</",
        b"<",
        b">",
        b"&amp;",
        b"&",
        b"&nbsp;",
        b"text",
        "\u{5e9}\u{4e2d}".as_bytes(),
        b"\0",
        b"\xff",
    ];
    let mut d = b"WEBVTT\n\n".to_vec();
    for i in 0..rng.below(6) {
        d.extend(format!("{i}\n00:0{i}.000 --> 00:0{}.000", i + 1).bytes());
        for _ in 0..rng.below(12) {
            d.extend(PARTS[rng.below(PARTS.len())]);
        }
        d.extend(b"\n\n");
    }
    if rng.chance(1, 2) {
        mutate(&mut d, rng, PARTS, &[]);
    }
    d
}

fn run_vtt(d: &[u8]) -> Result<(), String> {
    use cs_media::webvtt;
    let percent = |v: f64| (0.0..=100.0).contains(&v);
    for c in webvtt::parse(d).unwrap_or_default() {
        let times = c.start >= 0.0 && c.end >= 0.0 && c.start.is_finite() && c.end.is_finite();
        let line = c.line.is_none_or(|l| c.snap && l.is_finite() || percent(l));
        if !times || !line || !percent(c.size) || !c.position.is_none_or(percent) {
            return Err(format!("out of range: {c:?}"));
        }
        let lines = webvtt::spans(&c.text);
        let shown: usize = lines.iter().flatten().map(|s| s.text.len()).sum();
        if shown > c.text.len() || lines.len() > 1 + c.text.matches('\n').count() {
            return Err(format!("more text than there was: {c:?}"));
        }
    }
    Ok(())
}

fn gen_url(rng: &mut Rng) -> Vec<u8> {
    let mut d = data::url(rng).into_bytes();
    if rng.chance(1, 3) {
        mutate(
            &mut d,
            rng,
            &[
                b"://", b"@", b":", b"#", b"?", b"%", b"%00", b"..", b"//", b"[::1]", b"xn--",
                b"\\",
            ],
            &[],
        );
    }
    d
}

fn run_url(d: &[u8]) -> Result<(), String> {
    use cs_net::url::Url;
    let s = text(d);
    let base = Url::parse("https://example.com/a/b?c#d").expect("base");
    let _ = Url::parse(&s);
    if let Ok(u) = Url::parse_with_base(&s, Some(&base)) {
        let t = u.to_string();
        let again = Url::parse(&t).map(|x| x.to_string());
        if again.as_deref().ok() != Some(t.as_str()) {
            return Err(format!("url round trip: {s:?} -> {t:?} -> {again:?}"));
        }
    }
    let _ = cs_net::url::percent_decode(&s);
    let _ = cs_net::url::form_decode(&s);
    Ok(())
}

/// Lines: type, value, min, max, step.
fn gen_form(rng: &mut Rng) -> Vec<u8> {
    const TYPES: &[&str] = &[
        "text",
        "email",
        "url",
        "number",
        "range",
        "date",
        "month",
        "week",
        "time",
        "datetime-local",
        "color",
    ];
    const VALUES: &[&str] = &[
        "",
        "0",
        "-0",
        "1",
        "0.1",
        "-3.5",
        "1e20",
        "1e308",
        "5e-324",
        "2026-12-24",
        "0001-01-01",
        "275760-09-13",
        "2026-W53",
        "2026-12",
        "23:59:59.999",
        "2026-12-24T12:00",
        "#abcdef",
        "a@b.example",
        "http://a/",
        "any",
        "999999999999999999999",
    ];
    let mut d = rng.pick(TYPES).to_string();
    for _ in 0..4 {
        d.push('\n');
        d.push_str(rng.pick(VALUES));
    }
    let mut d = d.into_bytes();
    if rng.chance(1, 2) {
        mutate(
            &mut d,
            rng,
            &[b"-", b":", b"e", b".", b"W", b"T", b"9999999999", b"\n"],
            &[],
        );
    }
    d
}

fn run_form(d: &[u8]) -> Result<(), String> {
    use cs_dom::forms::{as_number, from_number};
    let s = text(d);
    let mut lines = s.split('\n');
    let ty = lines.next().unwrap_or("");
    let value = lines.next().unwrap_or("");
    let mut doc = cs_html::parse_document("<form><input></form>", true);
    let input = doc.elements_by_tag(doc.root(), "input")[0];
    doc.set_attr(input, "type", ty);
    doc.set_attr(input, "value", value);
    doc.set_attr(input, "required", "");
    for name in ["min", "max", "step"] {
        if let Some(v) = lines.next().filter(|v| !v.is_empty()) {
            doc.set_attr(input, name, v);
        }
    }
    let once = doc.sanitize_input(input, value);
    let twice = doc.sanitize_input(input, &once);
    if once != twice {
        return Err(format!("cleaned again: {value:?} -> {once:?} -> {twice:?}"));
    }
    let ty = doc.input_type(input);
    if let Some(x) = as_number(ty, value) {
        if let Some(t) = from_number(ty, x) {
            let again = as_number(ty, &t);
            if again != Some(x) {
                return Err(format!(
                    "{ty} round trip: {value:?} -> {x} -> {t:?} -> {again:?}"
                ));
            }
        }
    }
    let _ = doc.validity(input);
    let _ = doc.validation_message(input);
    for by in [1.0, -1.0, 1e12, -1e12] {
        if let Some(v) = doc.stepped(input, by) {
            let _ = doc.sanitize_input(input, &v);
        }
    }
    Ok(())
}

fn gen_cookie(rng: &mut Rng) -> Vec<u8> {
    let mut d = data::cookie(rng).into_bytes();
    if rng.chance(1, 3) {
        mutate(
            &mut d,
            rng,
            &[
                b";",
                b"=",
                b"Domain=",
                b"Path=",
                b"Expires=",
                b"\r\n",
                b"\0",
            ],
            &[],
        );
    }
    d
}

fn run_cookie(d: &[u8]) -> Result<(), String> {
    use cs_net::url::Url;
    let s = text(d);
    let mut jar = cs_net::cookies::CookieJar::new();
    for u in [
        "https://example.com/a/b",
        "http://sub.example.com/",
        "http://127.0.0.1/",
    ] {
        let url = Url::parse(u).expect("url");
        for header in s.split('\n') {
            jar.set_from_header(&url, header, false);
            jar.set_from_header(&url, header, true);
        }
    }
    for u in [
        "https://example.com/a/b",
        "http://sub.example.com/",
        "http://127.0.0.1/x",
        "https://example.com/",
    ] {
        let url = Url::parse(u).expect("url");
        for script in [false, true] {
            if let Some(h) = jar.header_for(&url, script) {
                if h.contains(['\r', '\n', '\0']) {
                    return Err(format!("cookie header with a control character: {h:?}"));
                }
            }
        }
    }
    Ok(())
}

fn gen_http(rng: &mut Rng) -> Vec<u8> {
    let mut d = data::http(rng);
    if rng.chance(1, 3) {
        mutate(
            &mut d,
            rng,
            &[
                b"\r\n",
                b": ",
                b"chunked",
                b"Content-Length: ",
                b"0\r\n\r\n",
                b"gzip",
            ],
            &[],
        );
    }
    d
}

fn run_http(d: &[u8]) -> Result<(), String> {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| format!("io: {e}"))?;
    let addr = listener.local_addr().map_err(|e| format!("io: {e}"))?;
    let body = d.to_vec();
    let server = std::thread::spawn(move || {
        // answer every request on every connection (redirects come back)
        listener.set_nonblocking(false).ok();
        for _ in 0..4 {
            let Ok((mut s, _)) = listener.accept() else {
                break;
            };
            s.set_read_timeout(Some(std::time::Duration::from_millis(500)))
                .ok();
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let _ = s.write_all(&body);
            let _ = s.shutdown(std::net::Shutdown::Both);
            if buf.starts_with(b"STOP") {
                break;
            }
        }
    });
    let mut client = cs_net::http::Client::new();
    client.timeout = std::time::Duration::from_secs(2);
    let url = cs_net::url::Url::parse(&format!("http://{addr}/")).expect("url");
    if let Ok(r) = client.fetch(cs_net::http::Request::get(url)) {
        let _ = (r.ok(), r.mime(), r.text(), r.content_type());
    }
    // wake the server if it waits for another connection
    for _ in 0..4 {
        if let Ok(mut s) = std::net::TcpStream::connect(addr) {
            let _ = s.write_all(b"STOP");
        }
        if server.is_finished() {
            break;
        }
    }
    let _ = server.join();
    Ok(())
}

// -------------------------------------------------------------- terminal

/// Lines: an address, then the rules of a list.
fn gen_filters(rng: &mut Rng) -> Vec<u8> {
    const PIECES: &[&str] = &[
        "||", "|", "^", "*", "/", ".", "-", "?", "=", "&", "ads", "example", "com", "banner", "x",
        "ab", "%20", "é", "\u{130}", ":8080", "https://",
    ];
    const OPTIONS: &[&str] = &[
        "third-party",
        "~third-party",
        "script",
        "~image",
        "domain=ads.com|~x.ads.com",
        "domain=",
        "match-case",
        "important",
        "document",
        "all",
        "popup",
        "redirect=x",
    ];
    let word =
        |rng: &mut Rng| -> String { (0..rng.range(1, 7)).map(|_| *rng.pick(PIECES)).collect() };
    let mut d = format!("https://{}\n", word(rng));
    for _ in 0..rng.range(1, 30) {
        match rng.below(8) {
            0 => d.push_str("@@"),
            1 => d.push_str("0.0.0.0 "),
            _ => {}
        }
        d.push_str(&word(rng));
        if rng.chance(1, 4) {
            d.push('$');
            d.push_str(rng.pick(OPTIONS));
        }
        d.push('\n');
    }
    let mut d = d.into_bytes();
    if rng.chance(1, 3) {
        mutate(
            &mut d,
            rng,
            &[b"$", b",", b"@@", b"##", b"\n", b"*", b"^"],
            &[],
        );
    }
    d
}

fn run_filters(d: &[u8]) -> Result<(), String> {
    use cs_block::{Filter, Kind, Query};
    let s = text(d);
    let (address, list) = s.split_once('\n').unwrap_or((&s, ""));
    let Ok(url) = cs_net::url::Url::parse(address) else {
        let _ = Filter::new([list]);
        return Ok(());
    };
    let address = url.to_string();
    let blocks = |list: &str, third| {
        let q = Query::new(&address, url.host_str(), Kind::Script, third, "ads.com");
        Filter::new([list]).blocks(&q, || Query::page("https://ads.com/", "ads.com"))
    };
    // without exceptions, a part of a list blocks nothing that all of it lets by
    let plain: Vec<&str> = list.lines().filter(|l| !l.starts_with("@@")).collect();
    for third in [false, true] {
        let _ = blocks(list, third);
        let all = blocks(&plain.join("\n"), third);
        for half in [&plain[..plain.len() / 2], &plain[plain.len() / 2..]] {
            if blocks(&half.join("\n"), third) && !all {
                return Err(format!("{address}: blocked by part of {plain:?} only"));
            }
        }
    }
    Ok(())
}

fn gen_term(rng: &mut Rng) -> Vec<u8> {
    let mut d = data::term(rng);
    if rng.chance(1, 3) {
        mutate(
            &mut d,
            rng,
            &[b"\x1b", b"\x1b[", b";", b"~", b"\x07", b"\x1b\\"],
            &[],
        );
    }
    d
}

fn run_term(d: &[u8]) -> Result<(), String> {
    use cs_term::input::InputParser;
    let mut p = InputParser::new();
    let mut whole = p.feed(d);
    whole.extend(p.flush_pending());
    // the same bytes, one at a time and in threes
    for step in [1, 3] {
        let mut p = InputParser::new();
        let mut events = Vec::new();
        for c in d.chunks(step) {
            events.extend(p.feed(c));
        }
        events.extend(p.flush_pending());
        let (a, b) = (format!("{whole:?}"), format!("{events:?}"));
        if a != b {
            return Err(format!(
                "term split changes keys: in {step}s: {b:.300} / whole: {a:.300}"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gc_oracle_sees_output_and_values() {
        let src = "var a = 1, b = 'b', c, o, s, n, arr = [], m, x; \
                   for (let i = 0; i < 2000; i++) arr.push({ i }); console.log('hi', arr.length);";
        let (plain, _) = observe(src, None);
        assert!(plain.contains("log hi 2000"), "{plain}");
        assert!(
            plain.contains("number:1|string:b|undefined:undefined"),
            "{plain}"
        );
        assert_eq!(plain, observe(src, Some(7)).0);
        assert!(run_js_gc(src.as_bytes()).is_ok());
    }

    #[test]
    fn a_layout_input_leaves_no_file_behind() {
        let path = std::env::temp_dir().join(format!("cs-fuzz-{}.html", std::process::id()));
        assert!(run_page(b"<p>hello</p>").is_ok());
        assert!(
            !path.exists(),
            "{} was left in the temp dir",
            path.display()
        );
    }
}

/// A valid module that exports `f` (returns 42), the seed for `wasm` inputs.
const WASM_SEED: &[u8] = b"\0asm\x01\0\0\0\x01\x05\x01\x60\x00\x01\x7f\x03\x02\x01\x00\x07\x05\x01\x01\x66\x00\x00\x0a\x06\x01\x04\x00\x41\x2a\x0b";

fn gen_wasm(rng: &mut Rng) -> Vec<u8> {
    let mut d = if rng.chance(1, 4) {
        let n = rng.below(120);
        (0..n).map(|_| rng.next() as u8).collect()
    } else {
        WASM_SEED.to_vec()
    };
    if rng.chance(3, 4) {
        mutate(
            &mut d,
            rng,
            &[
                b"\x00", b"\x01", b"\x03", b"\x05", b"\x07", b"\x0a", b"\x0b", b"\x41", b"\x60",
                b"\x7f",
            ],
            &[],
        );
    }
    d
}

fn run_wasm(d: &[u8]) -> Result<(), String> {
    use kelp::wasm::exec::{self, Imports, NoHost};
    use kelp::wasm::types::ExportDesc;
    use std::rc::Rc;
    // Decoding and validation must never panic. Modules that validate are
    // instantiated (without imports, and not with big memories or tables,
    // which the memory budget is for) and their exported functions run with
    // a step limit. A trap or the limit is a normal result; a panic is a finding.
    let Ok(module) = kelp::wasm::parse_and_validate(d) else {
        return Ok(());
    };
    if !module.imports.is_empty()
        || module.memories.iter().any(|m| m.limits.min > 16)
        || module.tables.iter().any(|t| t.limits.min > 1024)
    {
        return Ok(());
    }
    let module = Rc::new(module);
    let Ok(inst) = exec::instantiate(module.clone(), Imports::default(), &mut NoHost) else {
        return Ok(());
    };
    let funcs: Vec<_> = module
        .exports
        .iter()
        .filter_map(|e| match e.desc {
            ExportDesc::Func(i) => inst.borrow().funcs.get(i as usize).cloned(),
            _ => None,
        })
        .collect();
    for f in funcs {
        let args: Vec<exec::Val> = f
            .ty()
            .params
            .iter()
            .map(|t| exec::Val::default_for(*t))
            .collect();
        let _ = exec::call_func_ref_with_limit(&f, &args, &mut NoHost, 100_000);
    }
    Ok(())
}
