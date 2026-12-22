//! Corrupted input must give an error or an image, never a panic, and must
//! not allocate without bound. Every fixture is mutated a few hundred times
//! with a fixed seed, so a failure reproduces exactly.

use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;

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

fn mutate(data: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut d = data.to_vec();
    match rng.below(6) {
        // flip a few bits
        0 => {
            for _ in 0..1 + rng.below(4) {
                let i = rng.below(d.len());
                d[i] ^= 1 << rng.below(8);
            }
        }
        // overwrite bytes with extreme values
        1 => {
            for _ in 0..1 + rng.below(8) {
                let i = rng.below(d.len());
                d[i] = [0, 1, 0x7f, 0x80, 0xff][rng.below(5)];
            }
        }
        // truncate
        2 => d.truncate(rng.below(d.len())),
        // delete a run
        3 => {
            let i = rng.below(d.len());
            let n = (1 + rng.below(16)).min(d.len() - i);
            d.drain(i..i + n);
        }
        // duplicate a run
        4 => {
            let i = rng.below(d.len());
            let n = (1 + rng.below(32)).min(d.len() - i);
            let run = d[i..i + n].to_vec();
            d.splice(i..i, run);
        }
        // a 32-bit field becomes huge (sizes, lengths, offsets)
        _ => {
            if d.len() >= 4 {
                let i = rng.below(d.len() - 3);
                d[i..i + 4].copy_from_slice(&[0xff, 0xff, 0xff, 0x7f]);
            }
        }
    }
    d
}

#[test]
fn mutated_fixtures_never_panic() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/codec");
    let words = fs::read(dir.join("words.br")).unwrap();
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            matches!(
                p.extension().and_then(|e| e.to_str()),
                Some("png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp")
            )
        })
        .collect();
    files.sort();
    assert!(files.len() >= 20, "fixtures missing");
    // CORRUPT_ROUNDS=20000 runs a longer campaign with the same sequence
    let rounds: usize = std::env::var("CORRUPT_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let mut rng = Rng(0x00C0_FFEE_D00D_F00D);
    let mut failures = Vec::new();
    let mut cases = 0;
    for path in &files {
        let data = fs::read(path).unwrap();
        for round in 0..rounds {
            let bad = mutate(&data, &mut rng);
            cases += 1;
            let r = catch_unwind(AssertUnwindSafe(|| {
                let _ = cs_codec::image_dimensions(&bad);
                let _ = cs_codec::decode_image(&bad);
                if cs_codec::gif::is_gif(&bad) {
                    let _ = cs_codec::gif::decode_frames(&bad, 8);
                }
                if cs_codec::webp::is_webp(&bad) {
                    let _ = cs_codec::webp::decode_frames(&bad, 8);
                }
            }));
            if r.is_err() {
                failures.push(format!(
                    "{} round {round}",
                    path.file_name().unwrap().to_string_lossy()
                ));
            }
        }
    }
    // the compressed-stream decoders, on mutated streams of their own
    let text: Vec<u8> = (0..20_000u32).map(|i| (i * i % 251) as u8).collect();
    let stream = cs_codec::zlib::compress(&text, 6);
    for round in 0..rounds * 10 {
        let bad = mutate(&stream, &mut rng);
        cases += 1;
        let r = catch_unwind(AssertUnwindSafe(|| {
            let _ = cs_codec::zlib::decompress(&bad);
            let _ = cs_codec::inflate::decompress(&bad);
            let _ = cs_codec::gzip::decompress(&bad);
        }));
        if r.is_err() {
            failures.push(format!("zlib stream round {round}"));
        }
        let bad = mutate(&words, &mut rng);
        cases += 1;
        let r = catch_unwind(|| cs_codec::brotli::decompress_limited(&bad, 1 << 24).is_ok());
        if r.is_err() {
            failures.push(format!("brotli stream round {round}"));
        }
    }
    let archive = fs::read(dir.join("pax.tar.bz2")).unwrap();
    let tar = cs_codec::bzip2::decompress(&archive).unwrap();
    for round in 0..rounds {
        let (bad, bad_tar) = (mutate(&archive, &mut rng), mutate(&tar, &mut rng));
        cases += 1;
        let r = catch_unwind(AssertUnwindSafe(|| {
            let _ = cs_codec::bzip2::decompress(&bad);
            let mut t = cs_codec::tar::Archive::new(&bad_tar[..]);
            while let Ok(Some(_)) = t.next_entry() {}
        }));
        if r.is_err() {
            failures.push(format!("archive round {round}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {cases} mutated inputs panicked, e.g. {:?}",
        failures.len(),
        &failures[..failures.len().min(10)]
    );
}
