//! Interoperability with CPython's `zlib`/`gzip` modules and PIL, both
//! ways. Opt-in: the tests do nothing unless `CS_CODEC_INTEROP=1`, so the
//! default `cargo test` needs neither Python nor PIL.
//!
//! ```text
//! CS_CODEC_INTEROP=1 cargo test --release -p cs-codec --test interop -- --nocapture
//! CS_CODEC_INTEROP=1 CS_CODEC_INTEROP_PNGS=DIR cargo test --release -p cs-codec --test interop
//! ```
//!
//! - Our DEFLATE, zlib and gzip output, at every level, inflates in CPython
//!   to the original bytes, with checksums verified and nothing left over.
//! - CPython's output at levels 1, 6 and 9 (plus strategies, small windows,
//!   flushes, gzip header fields and multi-member files) inflates in ours.
//! - Inputs: 0, 1, 255, 65,535, 65,536 and 1 MiB bytes of zeros, text and
//!   random data (fixed seed).
//! - PNGs from `png::encode_rgba` (what `--dump-png` and the iTerm2 encoder
//!   write) open, `verify()` and pixel-match in PIL; PNGs PIL saves in each
//!   8-bit mode decode in ours to the RGBA PIL reads back.
//! - With `CS_CODEC_INTEROP_PNGS=DIR`, every `*.png` in DIR (for example
//!   `cellsurf --dump-png` output) must open and verify in PIL and decode in
//!   ours to the same pixels.
//!
//! Python runs in isolated mode (`python3 -I`): no user site directory, no
//! `PYTHON*` variables, nothing imported from the current directory.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use cs_codec::png::{EncodeOptions, FilterStrategy};

/// True when the interop tests were asked for.
fn enabled(test: &str) -> bool {
    let on = std::env::var("CS_CODEC_INTEROP").is_ok_and(|v| v == "1");
    if !on {
        eprintln!("{test}: skipped (set CS_CODEC_INTEROP=1; needs python3 with PIL)");
    }
    on
}

/// A fresh scratch directory for one test (left behind if the test fails,
/// for inspection).
fn scratch(test: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("cs-codec-interop-{}-{test}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

/// Run `python3 -I -c SCRIPT ARGS…` and return what it printed; panics
/// with its standard error if it fails.
fn python(script: &str, args: &[&Path]) -> String {
    let out = Command::new("python3")
        .arg("-I")
        .arg("-c")
        .arg(script)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("cannot run python3: {e}"));
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "python3 failed ({}):\n{stdout}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

/// Check a Python checker's report: a `checked N` line, then one `FAIL …`
/// line per failure.
fn expect_clean(report: &str, want: usize, what: &str) {
    let checked: usize = report
        .lines()
        .find_map(|l| l.strip_prefix("checked "))
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or_else(|| panic!("{what}: no count in the report:\n{report}"));
    let fails: Vec<&str> = report.lines().filter(|l| l.starts_with("FAIL")).collect();
    assert!(
        fails.is_empty(),
        "{what}: {} of {checked} failed:\n{}",
        fails.len(),
        fails.join("\n")
    );
    assert_eq!(checked, want, "{what}: checked {checked}, expected {want}");
    eprintln!("{what}: {checked} checked, all match");
}

/// xorshift64*: small and deterministic.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn byte(&mut self) -> u8 {
        (self.next() >> 56) as u8
    }
}

const SIZES: [usize; 6] = [0, 1, 255, 65_535, 65_536, 1 << 20];

/// English-like text: compressible, but not trivially.
fn text(n: usize, rng: &mut Rng) -> Vec<u8> {
    const WORDS: [&str; 20] = [
        "the", "quick", "brown", "fox", "jumps", "over", "a", "lazy", "dog", "terminal", "browser",
        "cell", "pixel", "Huffman", "window", "<div>", "</p>", "&amp;", "naïve", "über",
    ];
    let mut s = Vec::with_capacity(n + 16);
    while s.len() < n {
        s.extend_from_slice(WORDS[(rng.next() % WORDS.len() as u64) as usize].as_bytes());
        s.push(match rng.next() % 16 {
            0 => b'\n',
            1 => b',',
            _ => b' ',
        });
    }
    s.truncate(n);
    s
}

/// Every (name, bytes) input: each size of zeros, text and random data.
fn inputs() -> Vec<(String, Vec<u8>)> {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut v = Vec::new();
    for n in SIZES {
        v.push((format!("zeros-{n}"), vec![0; n]));
        v.push((format!("text-{n}"), text(n, &mut rng)));
        v.push((format!("random-{n}"), (0..n).map(|_| rng.byte()).collect()));
    }
    v
}

/// Python: inflate each stream of the manifest (`kind \t stream \t
/// original`) and compare with the original.
const CHECK_STREAMS: &str = r#"
import sys, zlib, gzip
WBITS = {"deflate": -15, "zlib": 15, "gzip": 31}
bad, n = [], 0
for line in open(sys.argv[1], encoding="utf-8"):
    kind, comp, orig = line.rstrip("\n").split("\t")
    data = open(comp, "rb").read()
    want = open(orig, "rb").read()
    try:
        d = zlib.decompressobj(WBITS[kind])
        got = d.decompress(data) + d.flush()
        if not d.eof:
            raise ValueError("the stream does not end")
        if d.unused_data:
            raise ValueError("%d bytes after the end of the stream" % len(d.unused_data))
        if got != want:
            raise ValueError("%d bytes out, expected %d" % (len(got), len(want)))
        if kind == "gzip" and gzip.decompress(data) != want:
            raise ValueError("the gzip module reads it differently")
    except Exception as e:
        bad.append("%s %s: %s" % (kind, comp, e))
    n += 1
print("checked", n)
for b in bad:
    print("FAIL", b)
"#;

#[test]
fn our_deflate_zlib_and_gzip_inflate_in_cpython() {
    if !enabled("our_deflate_zlib_and_gzip_inflate_in_cpython") {
        return;
    }
    let dir = scratch("ours");
    let mut manifest = String::new();
    let mut count = 0;
    for (name, data) in inputs() {
        let orig = dir.join(format!("{name}.orig"));
        fs::write(&orig, &data).unwrap();
        for level in 0..=9u8 {
            for (kind, ext, bytes) in [
                (
                    "deflate",
                    "deflate",
                    cs_codec::deflate::compress(&data, level),
                ),
                ("zlib", "zlib", cs_codec::zlib::compress(&data, level)),
                ("gzip", "gz", cs_codec::gzip::compress(&data, level)),
            ] {
                let p = dir.join(format!("{name}.l{level}.{ext}"));
                fs::write(&p, &bytes).unwrap();
                manifest += &format!("{kind}\t{}\t{}\n", p.display(), orig.display());
                count += 1;
            }
        }
    }
    let m = dir.join("manifest.tsv");
    fs::write(&m, manifest).unwrap();
    let report = python(CHECK_STREAMS, &[&m]);
    expect_clean(&report, count, "our streams inflated by CPython");
    let _ = fs::remove_dir_all(&dir);
}

/// Python: compress each original of the manifest (`name \t original`)
/// into DIR in many ways; write `made.tsv` (`kind \t stream \t original`).
const MAKE_STREAMS: &str = r#"
import sys, os, io, zlib, gzip, struct
manifest, out = sys.argv[1], sys.argv[2]
EXT = {"deflate": "deflate", "zlib": "zlib", "gzip": "gz"}
WBITS = {"deflate": -15, "zlib": 15, "gzip": 31}
lines = []
def emit(name, kind, data, orig):
    p = os.path.join(out, "%s.%s" % (name, EXT[kind]))
    with open(p, "wb") as f:
        f.write(data)
    lines.append("%s\t%s\t%s" % (kind, p, orig))
def comp(data, level, wbits, strategy=zlib.Z_DEFAULT_STRATEGY, memlevel=8):
    c = zlib.compressobj(level, zlib.DEFLATED, wbits, memlevel, strategy)
    return c.compress(data) + c.flush()
def gzip_every_field(data):
    head = b"\x1f\x8b\x08" + bytes([2 | 4 | 8 | 16]) + struct.pack("<I", 0) + b"\x00\xff"
    extra = b"AB" + struct.pack("<H", 3) + b"xyz"
    head += struct.pack("<H", len(extra)) + extra + b"page.html\x00" + b"a comment\x00"
    head += struct.pack("<H", zlib.crc32(head) & 0xFFFF)
    tail = struct.pack("<II", zlib.crc32(data), len(data) & 0xFFFFFFFF)
    return head + comp(data, 6, -15) + tail
for line in open(manifest, encoding="utf-8"):
    name, orig = line.rstrip("\n").split("\t")
    data = open(orig, "rb").read()
    half = len(data) // 2
    for level in (1, 6, 9):
        for kind, w in WBITS.items():
            emit("%s.cpy-l%d" % (name, level), kind, comp(data, level, w), orig)
        emit("%s.cpy-l%d-module" % (name, level), "gzip", gzip.compress(data, compresslevel=level, mtime=0), orig)
    for s in ("Z_FILTERED", "Z_HUFFMAN_ONLY", "Z_RLE", "Z_FIXED"):
        emit("%s.cpy-%s" % (name, s), "deflate", comp(data, 6, -15, getattr(zlib, s)), orig)
    emit(name + ".cpy-window9", "zlib", comp(data, 9, 9), orig)
    emit(name + ".cpy-window9", "deflate", comp(data, 9, -9), orig)
    emit(name + ".cpy-memlevel1", "zlib", comp(data, 9, 15, memlevel=1), orig)
    c = zlib.compressobj(6, zlib.DEFLATED, 15)
    s = c.compress(data[:half]) + c.flush(zlib.Z_SYNC_FLUSH)
    s += c.compress(data[half:]) + c.flush(zlib.Z_FULL_FLUSH) + c.flush()
    emit(name + ".cpy-flushes", "zlib", s, orig)
    buf = io.BytesIO()
    with gzip.GzipFile(filename="page.html", mode="wb", fileobj=buf, compresslevel=6, mtime=1234567890) as g:
        g.write(data)
    emit(name + ".cpy-fname", "gzip", buf.getvalue(), orig)
    emit(name + ".cpy-members", "gzip", gzip.compress(data[:half], mtime=0) + gzip.compress(data[half:], mtime=0), orig)
    emit(name + ".cpy-every-field", "gzip", gzip_every_field(data), orig)
    assert gzip.decompress(gzip_every_field(data)) == data
with open(os.path.join(out, "made.tsv"), "w", encoding="utf-8") as f:
    f.write("\n".join(lines) + "\n")
print("made", len(lines))
"#;

/// Streams `MAKE_STREAMS` writes per input.
const STREAMS_PER_INPUT: usize = 3 * 4 + 4 + 3 + 1 + 3;

#[test]
fn cpython_streams_inflate_in_ours() {
    if !enabled("cpython_streams_inflate_in_ours") {
        return;
    }
    let dir = scratch("cpython");
    let all = inputs();
    let mut manifest = String::new();
    for (name, data) in &all {
        let orig = dir.join(format!("{name}.orig"));
        fs::write(&orig, data).unwrap();
        manifest += &format!("{name}\t{}\n", orig.display());
    }
    let m = dir.join("manifest.tsv");
    fs::write(&m, manifest).unwrap();
    let report = python(MAKE_STREAMS, &[&m, &dir]);
    let made = fs::read_to_string(dir.join("made.tsv")).unwrap();
    let mut fails = Vec::new();
    let mut n = 0;
    for line in made.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        let (kind, path, orig) = (f[0], f[1], f[2]);
        let data = fs::read(path).unwrap();
        let want = fs::read(orig).unwrap();
        let got = match kind {
            "deflate" => cs_codec::inflate::decompress(&data),
            "zlib" => cs_codec::zlib::decompress(&data),
            "gzip" => cs_codec::gzip::decompress(&data),
            k => panic!("unknown stream kind {k}"),
        };
        match got {
            Ok(g) if g == want => {}
            Ok(g) => fails.push(format!(
                "{path}: {} bytes out, expected {}",
                g.len(),
                want.len()
            )),
            Err(e) => fails.push(format!("{path}: {e}")),
        }
        n += 1;
    }
    assert!(
        fails.is_empty(),
        "{} of {n} CPython streams failed in ours:\n{}",
        fails.len(),
        fails.join("\n")
    );
    let want = all.len() * STREAMS_PER_INPUT;
    assert_eq!(n, want, "python reported: {report}");
    eprintln!("CPython streams inflated by ours: {n} checked, all match");
    let _ = fs::remove_dir_all(&dir);
}

/// Test pictures: (name, width, height, RGBA pixels).
fn pictures() -> Vec<(&'static str, u32, u32, Vec<u8>)> {
    let mut rng = Rng(42);
    let mut v = Vec::new();
    let sizes: [(&str, u32, u32); 7] = [
        ("dot", 1, 1),
        ("odd", 7, 3),
        ("row", 300, 1),
        ("column", 1, 300),
        ("noise", 64, 64),
        ("gradient", 255, 129),
        ("screen", 1280, 800),
    ];
    for (name, w, h) in sizes {
        let mut px = Vec::with_capacity(w as usize * h as usize * 4);
        for y in 0..h {
            for x in 0..w {
                let p: [u8; 4] = match name {
                    "dot" | "odd" | "noise" => [rng.byte(), rng.byte(), rng.byte(), rng.byte()],
                    "screen" if (y / 18) % 4 != 0 && (x / 9) % 7 != 0 => {
                        // a page: white with dark "text" stripes and some noise
                        let ink = (x * 7 + y * 3) % 11 < 3;
                        let c = if ink { 32 } else { 255 };
                        [c, c, c ^ (rng.byte() & 1), 255]
                    }
                    _ => [
                        (x * 255 / w.max(2)) as u8,
                        (y * 255 / h.max(2)) as u8,
                        ((x + y) % 256) as u8,
                        (255 - (x ^ y) % 256) as u8,
                    ],
                };
                px.extend_from_slice(&p);
            }
        }
        v.push((name, w, h, px));
    }
    v
}

/// Python: open, verify and load each PNG of the manifest (`png \t width
/// \t height \t mode \t expected-pixels`), comparing PIL's pixels.
const CHECK_PNGS: &str = r#"
import sys
from PIL import Image
bad, n = [], 0
for line in open(sys.argv[1], encoding="utf-8"):
    p, w, h, mode, exp = line.rstrip("\n").split("\t")
    try:
        with Image.open(p) as im:
            if im.format != "PNG":
                raise ValueError("format %r" % im.format)
            im.verify()
        with Image.open(p) as im:
            im.load()
            if im.size != (int(w), int(h)):
                raise ValueError("size %r" % (im.size,))
            if im.mode != mode:
                raise ValueError("mode %s, expected %s" % (im.mode, mode))
            if im.tobytes() != open(exp, "rb").read():
                raise ValueError("pixels differ")
    except Exception as e:
        bad.append("%s: %s" % (p, e))
    n += 1
print("checked", n)
for b in bad:
    print("FAIL", b)
"#;

#[test]
fn our_pngs_verify_in_pil() {
    if !enabled("our_pngs_verify_in_pil") {
        return;
    }
    let dir = scratch("png-ours");
    let options = [
        ("default", EncodeOptions::default()),
        // what --dump-png writes
        (
            "dump",
            EncodeOptions {
                level: 6,
                filter: FilterStrategy::Adaptive,
                alpha: false,
            },
        ),
        // what the iTerm2 encoder writes
        (
            "iterm2",
            EncodeOptions {
                level: 1,
                filter: FilterStrategy::Fast,
                alpha: false,
            },
        ),
        (
            "stored",
            EncodeOptions {
                level: 0,
                filter: FilterStrategy::None,
                alpha: true,
            },
        ),
        (
            "best",
            EncodeOptions {
                level: 9,
                filter: FilterStrategy::Adaptive,
                alpha: true,
            },
        ),
    ];
    let mut manifest = String::new();
    let mut count = 0;
    for (name, w, h, px) in pictures() {
        for (oname, opts) in options {
            let png = cs_codec::png::encode_rgba(w, h, &px, opts);
            let p = dir.join(format!("{name}-{oname}.png"));
            fs::write(&p, &png).unwrap();
            let (mode, want): (&str, Vec<u8>) = if opts.alpha {
                ("RGBA", px.clone())
            } else {
                (
                    "RGB",
                    px.chunks_exact(4)
                        .flat_map(|c| [c[0], c[1], c[2]])
                        .collect(),
                )
            };
            let e = dir.join(format!("{name}-{oname}.expected"));
            fs::write(&e, want).unwrap();
            manifest += &format!("{}\t{w}\t{h}\t{mode}\t{}\n", p.display(), e.display());
            count += 1;
        }
    }
    let m = dir.join("manifest.tsv");
    fs::write(&m, manifest).unwrap();
    let report = python(CHECK_PNGS, &[&m]);
    expect_clean(&report, count, "our PNGs in PIL");
    let _ = fs::remove_dir_all(&dir);
}

/// Python: save one picture in every 8-bit-or-less PNG flavour PIL writes,
/// then write what PIL reads back as RGBA next to each file; `made.tsv` is
/// `png \t width \t height \t rgba`.
const MAKE_PNGS: &str = r#"
import sys, os, random
from PIL import Image
out = sys.argv[1]
rng = random.Random(20261121)
w, h = 37, 23
px = []
for y in range(h):
    for x in range(w):
        if (x // 5 + y // 4) % 3 == 0:
            px.append((250, 250, 250, 255))
        else:
            px.append(tuple(rng.randrange(256) for _ in range(4)))
base = Image.new("RGBA", (w, h))
base.putdata(px)
rgb = base.convert("RGB")
pal = rgb.quantize(colors=200)
variants = [
    ("rgba", base, {}),
    ("rgb", rgb, {}),
    ("rgb-key", rgb, {"transparency": (250, 250, 250)}),
    ("l", base.convert("L"), {}),
    ("l-key", base.convert("L"), {"transparency": 250}),
    ("la", base.convert("LA"), {}),
    ("bilevel", base.convert("1"), {}),
    ("p", pal, {}),
    ("p-key", pal, {"transparency": 0}),
    ("p-alpha", pal, {"transparency": bytes((i * 37) % 256 for i in range(200))}),
    ("p4", rgb.quantize(colors=16), {"bits": 4}),
    ("p2", rgb.quantize(colors=4), {"bits": 2}),
    ("p1", rgb.quantize(colors=2), {"bits": 1}),
]
lines = []
for name, im, opts in variants:
    saves = [("l%d" % l, dict(opts, compress_level=l)) for l in (0, 1, 6, 9)]
    saves.append(("optimize", dict(opts, optimize=True)))
    for sname, o in saves:
        p = os.path.join(out, "%s-%s.png" % (name, sname))
        im.save(p, **o)
        with Image.open(p) as back:
            rgba = back.convert("RGBA")
        e = p[:-4] + ".rgba"
        with open(e, "wb") as f:
            f.write(rgba.tobytes())
        lines.append("%s\t%d\t%d\t%s" % (p, rgba.width, rgba.height, e))
with open(os.path.join(out, "made.tsv"), "w", encoding="utf-8") as f:
    f.write("\n".join(lines) + "\n")
print("made", len(lines))
"#;

/// Decode each `png \t width \t height \t rgba` line with ours and compare;
/// returns the failures and the number checked.
fn decode_and_compare(made: &str) -> (Vec<String>, usize) {
    let mut fails = Vec::new();
    let mut n = 0;
    for line in made.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        let (path, w, h, exp) = (f[0], f[1], f[2], f[3]);
        let want = fs::read(exp).unwrap();
        let size: (u32, u32) = (w.parse().unwrap(), h.parse().unwrap());
        match cs_codec::png::decode(&fs::read(path).unwrap()) {
            Ok(img) if (img.width, img.height) != size => fails.push(format!(
                "{path}: {}x{}, PIL says {w}x{h}",
                img.width, img.height
            )),
            Ok(img) if img.data != want => {
                let i = img.data.iter().zip(&want).position(|(a, b)| a != b);
                fails.push(format!("{path}: pixels differ (first at byte {i:?})"))
            }
            Ok(_) => {}
            Err(e) => fails.push(format!("{path}: {e}")),
        }
        n += 1;
    }
    (fails, n)
}

#[test]
fn pil_pngs_decode_in_ours() {
    if !enabled("pil_pngs_decode_in_ours") {
        return;
    }
    let dir = scratch("png-pil");
    let report = python(MAKE_PNGS, &[&dir]);
    let (fails, n) = decode_and_compare(&fs::read_to_string(dir.join("made.tsv")).unwrap());
    assert!(
        fails.is_empty(),
        "{} of {n} PIL PNGs differ in ours:\n{}",
        fails.len(),
        fails.join("\n")
    );
    assert_eq!(n, 13 * 5, "python reported: {report}");
    eprintln!("PIL PNGs decoded by ours: {n} checked, all match");
    let _ = fs::remove_dir_all(&dir);
}

/// Python: verify and load every `*.png` in DIR with PIL; write the RGBA
/// PIL reads into OUT and `made.tsv` as for `MAKE_PNGS`.
const CHECK_DIR: &str = r#"
import sys, os
from PIL import Image
src, out = sys.argv[1], sys.argv[2]
bad, lines = [], []
for name in sorted(os.listdir(src)):
    if not name.endswith(".png"):
        continue
    p = os.path.join(src, name)
    try:
        with Image.open(p) as im:
            if im.format != "PNG":
                raise ValueError("format %r" % im.format)
            im.verify()
        with Image.open(p) as im:
            rgba = im.convert("RGBA")
        e = os.path.join(out, name + ".rgba")
        with open(e, "wb") as f:
            f.write(rgba.tobytes())
        lines.append("%s\t%d\t%d\t%s" % (p, rgba.width, rgba.height, e))
    except Exception as e:
        bad.append("%s: %s" % (p, e))
with open(os.path.join(out, "made.tsv"), "w", encoding="utf-8") as f:
    f.write("".join(l + "\n" for l in lines))
print("checked", len(lines) + len(bad))
for b in bad:
    print("FAIL", b)
"#;

#[test]
fn given_pngs_verify_in_pil_and_ours() {
    if !enabled("given_pngs_verify_in_pil_and_ours") {
        return;
    }
    let Some(src) = std::env::var_os("CS_CODEC_INTEROP_PNGS") else {
        eprintln!("given_pngs_verify_in_pil_and_ours: skipped (no CS_CODEC_INTEROP_PNGS=DIR)");
        return;
    };
    let src = PathBuf::from(src);
    let pngs = fs::read_dir(&src)
        .unwrap_or_else(|e| panic!("{}: {e}", src.display()))
        .filter(|e| {
            e.as_ref()
                .is_ok_and(|e| e.path().extension().is_some_and(|x| x == "png"))
        })
        .count();
    assert!(pngs > 0, "no *.png in {}", src.display());
    let dir = scratch("png-given");
    let report = python(CHECK_DIR, &[&src, &dir]);
    expect_clean(&report, pngs, "given PNGs in PIL");
    let (fails, n) = decode_and_compare(&fs::read_to_string(dir.join("made.tsv")).unwrap());
    assert!(
        fails.is_empty(),
        "{} of {n} given PNGs differ between PIL and ours:\n{}",
        fails.len(),
        fails.join("\n")
    );
    eprintln!("given PNGs decoded by ours: {n} checked, all match PIL");
    let _ = fs::remove_dir_all(&dir);
}
