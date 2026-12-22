//! Zstandard streams written by libzstd (through Node's `zlib`, levels 1 to
//! 22), and seeded mutations of them. `ZSTD_CORPUS=DIR` checks another
//! directory of the same form: `NAME.zst` files and a `manifest.tsv` with
//! each one's decompressed length and CRC-32.

use std::path::{Path, PathBuf};

use cs_codec::zstd::{decompress, decompress_limit};

fn corpus(dir: &Path) -> Vec<(String, Vec<u8>, usize, u32)> {
    let manifest = std::fs::read_to_string(dir.join("manifest.tsv")).unwrap();
    manifest
        .lines()
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let data = std::fs::read(dir.join(format!("{}.zst", f[0]))).unwrap();
            let crc = u32::from_str_radix(f[2], 16).unwrap();
            (f[0].to_string(), data, f[1].parse().unwrap(), crc)
        })
        .collect()
}

fn ours() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/zstd")
}

#[test]
fn libzstd_streams_decode() {
    let dirs = [
        Some(ours()),
        std::env::var_os("ZSTD_CORPUS").map(Into::into),
    ];
    for dir in dirs.into_iter().flatten() {
        let all = corpus(&dir);
        assert!(all.len() >= 12);
        for (name, data, len, crc) in all {
            let out = decompress(&data).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(out.len(), len, "{name}");
            assert_eq!(cs_codec::crc32::crc32(&out), crc, "{name}");
            if len > 0 {
                assert!(decompress_limit(&data, len - 1).is_err(), "{name}: limit");
            }
            assert!(decompress(&data[..data.len() - 1]).is_err(), "{name}: cut");
        }
    }
}

/// Any damage gives an error or some output within the limit, never a
/// panic. `CORRUPT_ROUNDS=n` runs more rounds per stream (default 300).
#[test]
fn mutated_streams_never_panic() {
    let rounds: usize = std::env::var("CORRUPT_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n.max(1) as u64) as usize
    };
    const LIMIT: usize = 1 << 20;
    for (name, data, ..) in corpus(&ours()) {
        // the entropy tables sit at the front of a block, so damage is
        // aimed there half the time
        for round in 0..rounds {
            let mut d = data.clone();
            for _ in 0..1 + next(3) {
                let span = if next(2) == 0 {
                    d.len().min(64)
                } else {
                    d.len()
                };
                let i = next(span);
                match next(4) {
                    0 => d[i] ^= 1 << next(8),
                    1 => d[i] = [0, 1, 0x7f, 0x80, 0xff][next(5)],
                    2 => d.truncate(i.max(1)),
                    _ => {
                        d.remove(i);
                    }
                }
                if d.is_empty() {
                    d.push(0);
                }
            }
            if let Ok(out) = decompress_limit(&d, LIMIT) {
                assert!(out.len() <= LIMIT, "{name} round {round}");
            }
        }
    }
}
