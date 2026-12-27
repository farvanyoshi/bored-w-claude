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
fn zlib_deflate_and_brotli_streams() {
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
    for name in ["text", "words"] {
        let want = fs::read(d.join(format!("{name}.bin"))).unwrap();
        let br = fs::read(d.join(format!("{name}.br"))).unwrap();
        assert!(
            cs_codec::brotli::decompress(&br).unwrap() == want,
            "{name}.br"
        );
    }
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

#[test]
fn tar_xz_archives_from_cpython() {
    use std::io::Read;
    let big: Vec<u8> = (0..700usize)
        .flat_map(|i| std::iter::repeat_n((i * i % 256) as u8, i % 700))
        .collect();
    for name in ["gnu", "pax"] {
        let file = fs::read(dir().join(format!("{name}.tar.xz"))).unwrap();
        // two streams, one after the other, decode as one
        let twice = [&file[..], &file[..]].concat();
        let once = cs_codec::xz::decompress(&file).unwrap();
        assert!(cs_codec::xz::decompress(&twice).unwrap() == [&once[..], &once[..]].concat());

        let mut tar = cs_codec::tar::Archive::new(cs_codec::xz::Reader::new(&file, 3));
        let mut seen = Vec::new();
        while let Some(e) = tar.next_entry().unwrap() {
            let mut data = Vec::new();
            // leave the first file unread: the next entry must still be found
            if e.path != "top/Release/run" {
                tar.read_to_end(&mut data).unwrap();
            }
            seen.push((e.path, e.is_file, e.executable, e.size, data));
        }
        let long = format!("top/Resources/{}big", "long name/".repeat(20));
        let want = [
            ("top/Release/".to_string(), false, true, 0, vec![]),
            ("top/Release/run".into(), true, true, 3, vec![]),
            (long, true, false, big.len() as u64, big.clone()),
            ("top/include/empty".into(), true, false, 0, vec![]),
            ("top/LICENSE.txt".into(), true, false, 4, b"free".to_vec()),
        ];
        assert!(seen == want, "{name}");
        let cut = &file[..file.len() / 2];
        assert!(cs_codec::xz::decompress(cut).is_err());
    }
}

#[test]
fn long_xz_block_decodes_in_pieces() {
    let out = cs_codec::xz::decompress(&fs::read(dir().join("long.xz")).unwrap()).unwrap();
    assert_eq!(out.len(), 20_000_000);
    let at = |i: usize| ((i % 60_000).pow(2) >> 7) as u8;
    assert!(out.iter().enumerate().all(|(i, b)| *b == at(i)));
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

/// Largest and mean per-channel difference between two RGBA buffers.
fn diff(a: &[u8], b: &[u8]) -> (u8, f64) {
    let mut sum = 0u64;
    let mut max = 0u8;
    for (x, y) in a.iter().zip(b) {
        let d = x.abs_diff(*y);
        sum += d as u64;
        max = max.max(d);
    }
    (max, sum as f64 / a.len().max(1) as f64)
}

#[test]
fn webp_lossless_fixtures_match_dwebp_exactly() {
    for name in [
        "webp_ll",
        "webp_ll_fast",
        "webp_ll_alpha",
        "webp_ll_pal",
        "webp_ll_2col",
    ] {
        let data = fs::read(dir().join(format!("{name}.webp"))).unwrap();
        assert_eq!(cs_codec::sniff_image(&data), cs_codec::ImageFormat::Webp);
        let img = cs_codec::decode_image(&data).unwrap_or_else(|e| panic!("{name}: {e}"));
        let (w, h, want) = expected(name);
        assert_eq!((img.width, img.height), (w, h), "{name}");
        assert_eq!(cs_codec::image_dimensions(&data).unwrap(), (w, h), "{name}");
        if let Some(i) = img
            .data
            .chunks(4)
            .zip(want.chunks(4))
            .position(|(a, b)| a != b)
        {
            panic!(
                "{name}: first mismatch at pixel {i} ({:?} vs {:?})",
                &img.data[i * 4..i * 4 + 4],
                &want[i * 4..i * 4 + 4]
            );
        }
    }
}

#[test]
fn webp_lossy_fixtures_match_dwebp_within_tolerance() {
    for name in [
        "webp_lossy",
        "webp_lossy_q20",
        "webp_lossy_simple",
        "webp_lossy_hq",
        "webp_lossy_even",
        "webp_alpha",
        "webp_alpha_raw",
        "webp_alpha_fast",
    ] {
        let data = fs::read(dir().join(format!("{name}.webp"))).unwrap();
        let img = cs_codec::decode_image(&data).unwrap_or_else(|e| panic!("{name}: {e}"));
        let (w, h, want) = expected(name);
        assert_eq!((img.width, img.height), (w, h), "{name}");
        assert_eq!(cs_codec::image_dimensions(&data).unwrap(), (w, h), "{name}");
        let (max, mean) = diff(&img.data, &want);
        assert!(
            max <= 2 && mean <= 0.05,
            "{name}: max error {max}, mean {mean:.3}"
        );
        // alpha is coded losslessly: it must match exactly
        let alpha_same = img
            .data
            .chunks(4)
            .zip(want.chunks(4))
            .all(|(a, b)| a[3] == b[3]);
        assert!(alpha_same, "{name}: alpha differs");
    }
}

#[test]
fn webp_animation_frames_composite_like_libwebp() {
    for (name, (w, h), delays) in [
        ("webp_anim", (30, 20), vec![100, 200, 300]),
        ("webp_anim_dispose", (24, 16), vec![50, 60, 70]),
    ] {
        let data = fs::read(dir().join(format!("{name}.webp"))).unwrap();
        assert_eq!(cs_codec::image_dimensions(&data).unwrap(), (w, h));
        let frames = cs_codec::webp::decode_frames(&data, 10).unwrap();
        assert_eq!(
            frames.iter().map(|f| f.delay_ms).collect::<Vec<_>>(),
            delays,
            "{name}"
        );
        for (i, f) in frames.iter().enumerate() {
            let (ew, eh, want) = expected(&format!("{name}.{}", i + 1));
            assert_eq!((f.image.width, f.image.height), (ew, eh), "{name}");
            let (max, mean) = diff(&f.image.data, &want);
            assert!(
                max == 0,
                "{name} frame {}: max error {max}, mean {mean:.3}",
                i + 1
            );
        }
        // the still decode is the first frame
        let first = cs_codec::decode_image(&data).unwrap();
        assert_eq!(first.data, frames[0].image.data, "{name}");
        assert_eq!(cs_codec::webp::decode_frames(&data, 2).unwrap().len(), 2);
    }
}
