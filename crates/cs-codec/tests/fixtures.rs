//! Decode fixtures produced by tools/gen_fixtures.py (CPython zlib + a
//! hand-written PNG writer + ImageMagick for interlaced images).

use std::fs;
use std::path::PathBuf;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/codec")
}

#[test]
fn png_fixtures_match_expected_rgba() {
    let mut checked = 0;
    for entry in fs::read_dir(dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("png") {
            continue;
        }
        let expected = fs::read(path.with_extension("rgba")).unwrap();
        let w = u32::from_be_bytes(expected[0..4].try_into().unwrap());
        let h = u32::from_be_bytes(expected[4..8].try_into().unwrap());
        let img = cs_codec::png::decode(&fs::read(&path).unwrap())
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert_eq!((img.width, img.height), (w, h), "{}", path.display());
        assert!(
            img.data == expected[8..],
            "pixel mismatch in {}",
            path.display()
        );
        checked += 1;
    }
    assert!(checked >= 20, "only {checked} fixtures found");
}

#[test]
fn zlib_and_deflate_streams_from_cpython() {
    let d = dir();
    let text = fs::read(d.join("text.bin")).unwrap();
    for lvl in [1, 6, 9] {
        let z = fs::read(d.join(format!("text.l{lvl}.zlib"))).unwrap();
        assert_eq!(cs_codec::zlib::decompress(&z).unwrap(), text, "level {lvl}");
    }
    for s in ["huff", "rle", "fixed"] {
        let z = fs::read(d.join(format!("text.{s}.deflate"))).unwrap();
        assert_eq!(
            cs_codec::inflate::decompress(&z).unwrap(),
            text,
            "strategy {s}"
        );
    }
    let g = fs::read(d.join("text.gz")).unwrap();
    assert_eq!(cs_codec::gzip::decompress(&g).unwrap(), text);
    // our compressor should be in the same ballpark as zlib -6
    let ours = cs_codec::zlib::compress(&text, 6);
    let theirs = fs::read(d.join("text.l6.zlib")).unwrap();
    assert!(
        ours.len() < theirs.len() * 3 / 2,
        "ours {} vs zlib {}",
        ours.len(),
        theirs.len()
    );
}

fn expected(name: &str) -> (u32, u32, Vec<u8>) {
    let e = fs::read(dir().join(format!("{name}.rgba"))).unwrap();
    let w = u32::from_be_bytes(e[0..4].try_into().unwrap());
    let h = u32::from_be_bytes(e[4..8].try_into().unwrap());
    (w, h, e[8..].to_vec())
}

#[test]
fn jpeg_fixtures_match_libjpeg_within_tolerance() {
    for (name, max_mean, max_err) in [
        ("jpeg444", 1.5, 12),
        ("jpeg420", 3.0, 60),
        ("jpeg422", 3.0, 60),
        ("jpeggray", 1.5, 12),
        ("jpegprog", 3.0, 60),
        ("jpegprog444", 1.5, 12),
        ("jpegrst", 3.0, 60),
    ] {
        let path = dir().join(format!("{name}.jpg"));
        if !path.exists() {
            continue;
        }
        let data = fs::read(&path).unwrap();
        let img = cs_codec::jpeg::decode(&data).unwrap_or_else(|e| panic!("{name}: {e}"));
        let (w, h, want) = expected(name);
        assert_eq!((img.width, img.height), (w, h), "{name}");
        let mut sum = 0u64;
        let mut max = 0u8;
        for (a, b) in img.data.iter().zip(want.iter()) {
            let d = a.abs_diff(*b);
            sum += d as u64;
            max = max.max(d);
        }
        let mean = sum as f64 / img.data.len() as f64;
        assert!(
            mean <= max_mean && max as i32 <= max_err,
            "{name}: mean error {mean:.2}, max {max}"
        );
        assert_eq!(cs_codec::jpeg::dimensions(&data).unwrap(), (w, h));
    }
}

#[test]
fn gif_and_bmp_fixtures_match_exactly() {
    for (name, ext) in [
        ("gif_trans", "gif"),
        ("gif_plain", "gif"),
        ("bmp24", "bmp"),
        ("bmp32", "bmp"),
        ("bmp8", "bmp"),
        ("bmp1", "bmp"),
    ] {
        let data = fs::read(dir().join(format!("{name}.{ext}"))).unwrap();
        let img = cs_codec::decode_image(&data).unwrap_or_else(|e| panic!("{name}: {e}"));
        let (w, h, want) = expected(name);
        assert_eq!((img.width, img.height), (w, h), "{name}");
        // fully transparent pixels may differ in their (invisible) color
        let same = |a: &[u8], b: &[u8]| a == b || (a[3] == 0 && b[3] == 0);
        if let Some(i) = img
            .data
            .chunks(4)
            .zip(want.chunks(4))
            .position(|(a, b)| !same(a, b))
        {
            panic!(
                "{name}: first mismatch at pixel {i} ({:?} vs {:?})",
                &img.data[i * 4..i * 4 + 4],
                &want[i * 4..i * 4 + 4]
            );
        }
    }
    let frames =
        cs_codec::gif::decode_frames(&fs::read(dir().join("gif_anim.gif")).unwrap(), 10).unwrap();
    assert_eq!(frames.len(), 3);
    assert_eq!(
        frames.iter().map(|f| f.delay_ms).collect::<Vec<_>>(),
        vec![100, 200, 300]
    );
    assert_eq!(&frames[1].image.data[0..4], &[0, 255, 0, 255]);
    assert_eq!(&frames[2].image.data[0..4], &[0, 0, 255, 255]);
}
