//! Web fonts: the fixtures of `tools/gen_fonts.py`, whose `expected.tsv`
//! holds what fontTools reads from them, and `@font-face` matching.

use std::path::PathBuf;
use std::sync::Arc;

use cs_font::ttf::{Font, Outline};
use cs_font::{woff, FontDb, FontSpec, WebFace, WebState};

fn read(name: &str) -> Vec<u8> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden/fonts");
    std::fs::read(dir.join(name)).unwrap()
}

fn load(name: &str) -> Font {
    let data = woff::unpack(read(name)).unwrap();
    Font::parse(data.into(), 0).unwrap()
}

/// Signed area of an outline and its bounds, curves flattened.
fn measure(o: &Outline) -> [f64; 5] {
    let mut area = 0.0;
    let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for c in &o.contours {
        let mut pts: Vec<(f64, f64, bool)> = Vec::new();
        for (i, p) in c.iter().enumerate() {
            let q = &c[(i + c.len() - 1) % c.len()];
            let (px, py) = (p.x as f64, p.y as f64);
            if !p.on && !q.on {
                pts.push(((px + q.x as f64) / 2.0, (py + q.y as f64) / 2.0, true));
            }
            pts.push((px, py, p.on));
        }
        let on = pts.iter().position(|p| p.2).unwrap();
        pts.rotate_left(on);
        pts.push(pts[0]);
        let mut from = pts[0];
        let mut ctrl = None;
        for &p in &pts[1..] {
            if !p.2 {
                ctrl = Some(p);
                continue;
            }
            let c = ctrl
                .take()
                .unwrap_or(((from.0 + p.0) / 2.0, (from.1 + p.1) / 2.0, true));
            let mut last = (from.0, from.1);
            for t in 1..=32 {
                let t = t as f64 / 32.0;
                let u = 1.0 - t;
                let at = |a, c, b| u * u * a + 2.0 * u * t * c + t * t * b;
                let q = (at(from.0, c.0, p.0), at(from.1, c.1, p.1));
                area += (last.0 * q.1 - q.0 * last.1) / 2.0;
                b = [b[0].min(q.0), b[1].min(q.1), b[2].max(q.0), b[3].max(q.1)];
                last = q;
            }
            from = p;
        }
    }
    if o.contours.is_empty() {
        b = [0.0; 4];
    }
    [area, b[0], b[1], b[2], b[3]]
}

#[test]
fn glyphs_match_fonttools() {
    let table = String::from_utf8(read("expected.tsv")).unwrap();
    let mut checked = 0;
    for line in table.lines().skip(1) {
        let f: Vec<&str> = line.split('\t').collect();
        let settings: Vec<([u8; 4], f32)> = f[1]
            .split(',')
            .filter_map(|s| s.split_once('='))
            .map(|(t, v)| (t.as_bytes().try_into().unwrap(), v.parse().unwrap()))
            .collect();
        let font = load(f[0]).instance(&settings);
        let want: Vec<f64> = f[3..].iter().map(|v| v.parse().unwrap()).collect();
        let gid = font.glyph_index(f[2].chars().next().unwrap());
        assert_ne!(gid, 0, "{line}");
        assert!((font.advance(gid) as f64 - want[0]).abs() <= 1.0, "{line}");
        let got = measure(&font.outline(gid).unwrap());
        let em = font.units_per_em as f64;
        // the area may be off by a line 1/1000 em thick around the bounds
        let slack = 2.0 * (want[4] - want[2] + want[5] - want[3]) * em / 1000.0 + 1.0;
        assert!((got[0] - want[1]).abs() < slack, "{line}: {got:?}");
        for (g, w) in got[1..].iter().zip(&want[2..]) {
            assert!((g - w).abs() < em / 500.0, "{line}: {got:?}");
        }
        checked += 1;
    }
    assert!(checked > 50, "only {checked} glyphs");
}

/// Texts that reach the features the test fonts have.
const TEXTS: &[&str] = &[
    "home menu search settings arrow_back_ios",
    "AVATAR To. Ye fi 3⁄4 e\u{301}a\u{308}y\u{323}\u{301} -> =>",
    "ABCDEFGHIJKLMNOPQRST 😀⭐👍🏽👩\u{200D}💻1\u{FE0F}\u{20E3}🇺🇸",
];

/// Where a font's layout, `cmap` and colour tables are.
fn layout_tables(font: &[u8]) -> Vec<std::ops::Range<usize>> {
    let word = |o: usize| u32::from_be_bytes(font[o..o + 4].try_into().unwrap()) as usize;
    (0..font[5] as usize)
        .map(|i| 12 + 16 * i)
        .filter(|&r| {
            let tables = [
                b"GSUB", b"GPOS", b"GDEF", b"cmap", b"COLR", b"CPAL", b"CBLC", b"CBDT", b"sbix",
            ];
            tables.contains(&font[r..r + 4].try_into().unwrap())
        })
        .map(|r| word(r + 8)..word(r + 8) + word(r + 12))
        .collect()
}

/// Cut and corrupted files: an error or a font, never a panic or a hang.
#[test]
fn corrupt_fonts_never_panic() {
    let files = [
        "script.woff2",
        "script-small.woff",
        "script-small.ttf",
        "sans-cff.otf",
        "sans-cff2.otf",
        "serif-variable.woff2",
        "icons.woff2",
        "latin-layout.woff2",
        "color-layers.woff2",
        "emoji-cbdt.woff2",
        "emoji-sbix.woff2",
    ];
    let bare = Arc::new(FontDb::from_dirs(&[]));
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    // CORRUPT_ROUNDS=20000 runs a longer campaign
    let rounds = std::env::var("CORRUPT_ROUNDS").map_or(400, |v| v.parse().unwrap());
    for name in files {
        let packed = read(name);
        let plain = woff::unpack(packed.clone()).unwrap();
        let layout = layout_tables(&plain);
        for round in 0..rounds {
            // damage the container, or the font inside
            let mut d = if round % 4 == 0 { &packed } else { &plain }.clone();
            let within = match layout.get(next(4)) {
                Some(table) if round % 4 != 0 => table.clone(),
                _ => 0..d.len(),
            };
            for _ in 0..1 + next(6) {
                let i = within.start + next(within.len());
                d[i] = [0, 1, 0x7F, 0x80, 0xFF, next(256) as u8][next(6)];
            }
            if next(8) == 0 {
                d.truncate(next(d.len()));
            }
            let Some(d) = woff::unpack(d) else { continue };
            let Some(font) = Font::parse(d.into(), 0) else {
                continue;
            };
            let bold = font.instance(&[(*b"wght", 777.0), (*b"SOFT", 50.0)]);
            for f in [&font, &bold] {
                for g in 0..f.num_glyphs.min(12) {
                    let _ = (f.outline(g), f.advance(g));
                }
            }
            let db = FontDb::with_web_faces(bare.clone(), vec![WebFace::new("F")]);
            db.set_web_state(0, WebState::Ready(Arc::new(font)));
            for text in TEXTS {
                let run = db.shape(text, &spec(&["F"], 777, false));
                assert!(run.glyphs.len() <= 64 * text.len().max(1024));
                assert!(run.glyphs.iter().all(|g| g.cluster < text.len()));
                for g in run.glyphs.iter().take(24) {
                    let Some(image) = db.glyph(g.face, g.gid, 20.0, 0.0, g.synth) else {
                        continue;
                    };
                    let n = (image.width * image.height) as usize;
                    assert_eq!(image.coverage.len(), n);
                    assert!(
                        n == 0 || image.colors.is_none() || image.color_at(n - 1, [9; 3]).is_some()
                    );
                }
            }
        }
    }
}

fn spec(families: &[&str], weight: u16, italic: bool) -> FontSpec {
    FontSpec {
        families: families.iter().map(|f| f.to_string()).collect(),
        size: 100.0,
        weight,
        italic,
        ..Default::default()
    }
}

/// A database of `faces`, no system fonts, and which face `text` wants.
fn wanted(faces: &[WebFace], spec: &FontSpec, text: &str) -> Vec<usize> {
    let db = FontDb::with_web_faces(Arc::new(FontDb::from_dirs(&[])), faces.to_vec());
    db.shape(text, spec);
    db.take_wanted()
}

#[test]
fn matching_picks_the_closest_face() {
    let face = |weight: u16, italic| WebFace {
        weights: Some((weight, weight)),
        italic,
        ..WebFace::new("F")
    };
    let pick = |weights: &[u16], want| {
        let faces: Vec<WebFace> = weights.iter().map(|&w| face(w, false)).collect();
        let got = wanted(&faces, &spec(&["f"], want, false), "x");
        weights[got[0]]
    };
    assert_eq!(pick(&[300, 500, 700], 400), 500);
    assert_eq!(pick(&[300, 700], 400), 300);
    assert_eq!(pick(&[600, 900], 450), 600);
    assert_eq!(pick(&[400, 600], 500), 400);
    assert_eq!(pick(&[200, 400], 300), 200);
    assert_eq!(pick(&[400, 900], 300), 400);
    assert_eq!(pick(&[400, 900], 600), 900);
    assert_eq!(pick(&[300, 400], 700), 400);
    // style counts for more than weight, width for more than style
    let mut wide = face(700, true);
    wide.stretch = (125.0, 125.0);
    let faces = [face(700, false), face(400, true), wide];
    assert_eq!(wanted(&faces, &spec(&["F"], 700, true), "x"), [1]);
}

#[test]
fn unicode_ranges_split_a_family() {
    let part = |ranges: &[(u32, u32)]| WebFace {
        ranges: ranges.to_vec(),
        ..WebFace::new("F")
    };
    let faces = [part(&[(0x30, 0x39)]), part(&[(0x41, 0x5A), (0x20, 0x20)])];
    let s = spec(&["F"], 400, false);
    assert_eq!(wanted(&faces, &s, "7"), [0]);
    assert_eq!(wanted(&faces, &s, "AB"), [1]);
    assert_eq!(wanted(&faces, &s, "A7"), [0, 1]);
    assert!(wanted(&faces, &s, "é").is_empty());
    assert!(wanted(&faces, &spec(&["G"], 400, false), "A").is_empty());
    // the last rule wins where ranges overlap
    let faces = [part(&[]), part(&[(0x41, 0x41)])];
    let db = FontDb::with_web_faces(Arc::new(FontDb::from_dirs(&[])), faces.to_vec());
    let font = Arc::new(load("script-small.ttf"));
    db.set_web_state(0, WebState::Ready(font.clone()));
    db.set_web_state(1, WebState::Loading);
    assert_eq!(db.shape("Wo", &s).glyphs.len(), 2);
    assert!(db.take_wanted().is_empty());
}

#[test]
fn loaded_faces_shape_text() {
    let mut face = WebFace::new("F");
    let shape = |face: &WebFace, file: &str, weight| {
        let db = FontDb::with_web_faces(Arc::new(FontDb::from_dirs(&[])), vec![face.clone()]);
        db.set_web_state(0, WebState::Ready(Arc::new(load(file))));
        let s = spec(&["F"], weight, false);
        let run = db.shape("HOSg", &s);
        let g = &run.glyphs[0];
        assert!(db.glyph(g.face, g.gid, 100.0, 0.0, g.synth).is_some());
        (run.width, db.metrics(&s), g.synth.bold)
    };
    let (regular, m, bold) = shape(&face, "sans-cff2.otf", 400);
    assert!(!bold && regular > 100.0);
    // `font-weight: auto` is all the font has
    let (heavy, _, bold) = shape(&face, "sans-cff2.otf", 900);
    assert!(!bold && heavy > regular + 1.0);
    face.weights = Some((400, 400));
    assert_eq!(shape(&face, "sans-cff2.otf", 900).0, regular);
    assert!(!shape(&face, "sans-cff.otf", 400).2);
    assert!(shape(&face, "sans-cff.otf", 900).2);
    // metric overrides
    face.size_adjust = 0.5;
    face.ascent = Some(2.0);
    let (half, n, _) = shape(&face, "sans-cff2.otf", 400);
    assert!((half * 2.0 - regular).abs() < 1.0, "{half} {regular}");
    assert!((n.ascent - 100.0).abs() < 1.0, "{n:?}");
    assert!((n.descent * 2.0 - m.descent).abs() < 1.0, "{n:?}");
}
