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
        assert!(img.data == expected[8..], "pixel mismatch in {}", path.display());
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
        assert_eq!(cs_codec::inflate::decompress(&z).unwrap(), text, "strategy {s}");
    }
    let g = fs::read(d.join("text.gz")).unwrap();
    assert_eq!(cs_codec::gzip::decompress(&g).unwrap(), text);
    // our compressor should be in the same ballpark as zlib -6
    let ours = cs_codec::zlib::compress(&text, 6);
    let theirs = fs::read(d.join("text.l6.zlib")).unwrap();
    assert!(ours.len() < theirs.len() * 3 / 2, "ours {} vs zlib {}", ours.len(), theirs.len());
}
