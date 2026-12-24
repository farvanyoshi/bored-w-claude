//! Whole files through the demuxers and decoders, against what the
//! reference decoders make of them. The files and their origin are in
//! `tests/fixtures/media` (see `tools/gen_media.sh`).

use cs_media::audio::{self, Stream};
use cs_media::demux::{self, Demuxer};
use cs_media::{mux, video, Codec, Kind, Memory};
use std::path::PathBuf;

fn read(name: &str) -> Vec<u8> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/media");
    std::fs::read(dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn open(name: &str) -> Box<dyn Demuxer> {
    demux::open(Box::new(Memory(read(name).into()))).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn track(d: &dyn Demuxer, audio: bool) -> usize {
    let is_audio = |k: Kind| matches!(k, Kind::Audio { .. });
    let mut tracks = d.tracks().iter();
    tracks.position(|t| is_audio(t.kind) == audio).unwrap()
}

struct Sound {
    channels: usize,
    rate: u32,
    /// The frame number of the first sample.
    from: i64,
    pcm: Vec<f32>,
}

/// The audio of a file, from `seek_us` on if given.
fn sound(name: &str, seek_us: Option<i64>) -> Sound {
    let mut d = open(name);
    if let Some(us) = seek_us {
        d.seek(us).unwrap();
    }
    let n = track(&*d, true);
    let mut s = Stream::new(&d.tracks()[n], d.duration_us()).unwrap();
    let (mut pcm, mut from) = (Vec::new(), None);
    while let Some(p) = d.next().unwrap() {
        if p.track != n {
            continue;
        }
        let before = pcm.len();
        let at = s
            .decode(&p, &mut pcm)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        if pcm.len() > before && from.is_none() {
            from = Some(at);
        }
    }
    Sound {
        channels: s.channels,
        rate: s.rate,
        from: from.expect("no samples"),
        pcm,
    }
}

/// How far `ours` is from `reference`, in decibels under its loudness.
fn snr(ours: &[f32], reference: &[f32]) -> f64 {
    let (mut signal, mut noise) = (0f64, 1e-30f64);
    for (&a, &b) in ours.iter().zip(reference) {
        signal += (b as f64).powi(2);
        noise += (a as f64 - b as f64).powi(2);
    }
    10.0 * (signal / noise).log10()
}

#[test]
fn lossless_audio_is_exact() {
    let wav = sound("s16.wav", None);
    assert_eq!((wav.channels, wav.rate, wav.from), (2, 48_000, 0));
    assert_eq!(wav.pcm.len(), 2 * 24_000);
    // the bytes of the WAV file, read by hand
    let raw = read("s16.wav");
    let raw = &raw[raw.len() - 4 * 24_000..];
    let by_hand = raw
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0);
    assert!(wav.pcm.iter().copied().eq(by_hand));
    for name in ["s16.flac", "s16.ogg", "s16.mp4"] {
        assert!(sound(name, None).pcm == wav.pcm, "{name} differs");
    }
    let wav = sound("s24.wav", None);
    assert_eq!((wav.channels, wav.rate, wav.pcm.len()), (1, 8_000, 4_000));
    assert!(sound("s24.flac", None).pcm == wav.pcm);
    let near = |name: &str, db: f64| {
        let r = snr(&sound(name, None).pcm, &wav.pcm);
        assert!(r > db, "{name}: {r:.1} dB");
    };
    near("f32.wav", 120.0);
    near("mulaw.wav", 35.0);
}

/// The references have 16 bits, which allows about 90 dB.
#[test]
fn lossy_audio_matches_the_reference_decoders() {
    for (name, channels, frames) in [
        ("stereo.mp3", 2, 22_050),
        ("mono22.mp3", 1, 11_025),
        ("stereo.ogg", 2, 22_050),
        ("six.ogg", 6, 14_400),
        ("celt.opus", 2, 24_000),
        ("silk.opus", 1, 24_000),
        ("hybrid.opus", 1, 24_000),
    ] {
        let (a, b) = (sound(name, None), sound(&format!("{name}.ref.flac"), None));
        assert_eq!((a.channels, a.from), (channels, 0), "{name}");
        // encoder padding is dropped at both ends
        assert_eq!(a.pcm.len(), channels * frames, "{name}");
        assert!(a.pcm.len() - b.pcm.len() <= 128 * channels, "{name}");
        let r = snr(&a.pcm, &b.pcm);
        assert!(r > 84.0, "{name}: {r:.1} dB");
    }
}

#[test]
fn the_container_does_not_change_the_sound() {
    for (name, copies) in [
        ("celt.opus", &["celt.webm", "celt.mp4"][..]),
        ("stereo.ogg", &["stereo.webm"]),
        ("stereo.mp3", &["stereo.mp4"]),
    ] {
        let a = sound(name, None);
        for copy in copies {
            let b = sound(copy, None);
            assert_eq!((b.channels, b.rate, b.from), (a.channels, a.rate, 0));
            let n = a.pcm.len().min(b.pcm.len());
            assert!(n + 256 >= a.pcm.len(), "{copy} is short");
            assert!(a.pcm[..n] == b.pcm[..n], "{copy} differs from {name}");
        }
    }
}

#[test]
fn seeking_lands_on_the_right_sample() {
    for (name, exact) in [
        ("s16.wav", true),
        ("s16.flac", true),
        ("s16.ogg", true),
        ("s16.mp4", true),
        ("stereo.mp3", false),
        ("mono22.mp3", false),
        ("stereo.ogg", false),
        ("stereo.webm", false),
        ("stereo.mp4", false),
        ("celt.opus", false),
        ("celt.webm", false),
        ("celt.mp4", false),
        ("clip-vp9.webm", false),
        ("clip-vp9.mp4", false),
        ("clip-vp9-frag.mp4", false),
    ] {
        let all = sound(name, None);
        let length = (all.pcm.len() / all.channels) as i64;
        for part in [0, 1, 2] {
            let want = length * part / 4;
            let us = want * 1_000_000 / all.rate as i64;
            let s = sound(name, Some(us));
            // the first sound of a fragment may start just after its video
            let late = if name.contains("frag") { 960 } else { 1 };
            assert!(s.from <= want + late, "{name}: at {}, not {want}", s.from);
            // what follows a seek may need a moment to settle
            let settle = if exact { 0 } else { all.rate as i64 / 12 };
            let at = want.max(s.from) + settle;
            let rest = &all.pcm[at as usize * all.channels..];
            // WebM has times in milliseconds, so allow for rounding
            let off = if late > 1 || name.ends_with("webm") {
                48
            } else {
                0
            };
            let r = (-off..=off)
                .map(|o| {
                    let part = &s.pcm[(at - s.from + o) as usize * s.channels..];
                    let short = rest.len().abs_diff(part.len()) / s.channels;
                    assert!(short <= 2 * off as usize, "{name} from {want}: {short}");
                    snr(part, rest)
                })
                .fold(f64::MIN, f64::max);
            let least = if exact { 200.0 } else { 30.0 };
            assert!(r > least, "{name} from {want}: {r:.1} dB");
        }
    }
}

/// 64-bit FNV-1a.
fn fnv(hash: u64, data: &[u8]) -> u64 {
    let step = |h: u64, &b: &u8| (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    data.iter().fold(hash, step)
}

/// How many pictures the file has, the size of the last and a digest of all.
fn pictures(name: &str) -> (usize, (usize, usize), u64) {
    let mut frames = Vec::new();
    if name.ends_with(".ivf") {
        let data = read(name);
        let codec = match &data[8..12] {
            b"VP90" => Codec::Vp9,
            b"AV01" => Codec::Av1,
            _ => Codec::Vp8,
        };
        let mut dec = video::for_codec(codec).unwrap();
        let mut rest = &data[32..];
        while let Some((head, body)) = rest.split_at_checked(12) {
            let size = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
            let (packet, next) = body.split_at(size as usize);
            dec.decode(packet, &mut frames).unwrap();
            rest = next;
        }
    } else {
        let mut d = open(name);
        let n = track(&*d, false);
        let mut dec = video::open(&d.tracks()[n]).unwrap();
        while let Some(p) = d.next().unwrap() {
            if p.track == n {
                dec.decode(&p.data, &mut frames).unwrap();
            }
        }
    }
    let last = frames.last().unwrap();
    let digest = frames
        .iter()
        .fold(0xcbf2_9ce4_8422_2325, |h, f| fnv(h, &f.packed()));
    (frames.len(), (last.width, last.height), digest)
}

/// Decoding video is exact. The digests were taken when every picture had
/// the MD5 that libvpx publishes with its test vectors, and every one of AV1
/// was the same as from libdav1d.
#[test]
fn video_is_bit_exact() {
    let mut wrong = String::new();
    for (name, count, size, digest) in [
        ("vp8-odd.ivf", 29, (176, 144), 0xae947b9068a7fbdf),
        ("vp8-tokens.ivf", 29, (176, 144), 0x959a54b05cfe9d13),
        ("vp8-segments.ivf", 1, (160, 160), 0x23cae3f08c15f41c),
        ("vp9-resize.ivf", 10, (352, 288), 0x045338a113e8d51f),
        ("vp9-show-existing.webm", 16, (352, 288), 0xb5c802ca627c030c),
        ("vp9-440.webm", 10, (160, 90), 0x2a2248e7f5f92497),
        ("vp9-444.webm", 10, (352, 288), 0x20eea713c57c2f3c),
        ("vp9-scaled.webm", 30, (160, 90), 0xcf0b4d23752bfa9e),
        ("clip-vp8.webm", 10, (96, 64), 0x18b0543eae77a83a),
        ("clip-vp9.webm", 10, (96, 64), 0x138bcea403b557d5),
        ("clip-vp9.mp4", 10, (96, 64), 0x138bcea403b557d5),
        ("clip-vp9-frag.mp4", 10, (96, 64), 0x138bcea403b557d5),
        ("clip-av1.webm", 10, (96, 64), 0xfbbb5d60392f9088),
        ("clip-av1.mp4", 10, (96, 64), 0xfbbb5d60392f9088),
        ("clip-av1-frag.mp4", 10, (96, 64), 0xfbbb5d60392f9088),
        ("av1-tools.ivf", 24, (208, 120), 0xff2bf8df77a29647),
        ("av1-superres.ivf", 12, (208, 120), 0xc070fd96d5e6509d),
        ("av1-scaled.ivf", 16, (128, 74), 0x416b0ab2cf09fc97),
        ("av1-tiles.ivf", 10, (208, 120), 0x9ee6c7590869439f),
        ("av1-screen.ivf", 8, (160, 96), 0x0d9641f932d85bd3),
        ("av1-exact.ivf", 1, (208, 120), 0x2b3d3b7b8f5d2a8c),
    ] {
        let got = pictures(name);
        if got != (count, size, digest) {
            wrong += &format!("(\"{name}\", {}, {:?}, {:#018x}),\n", got.0, got.1, got.2);
        }
    }
    assert!(wrong.is_empty(), "got\n{wrong}");
}

#[test]
fn video_seeks_to_a_key_frame() {
    for name in [
        "clip-vp8.webm",
        "clip-vp9.webm",
        "clip-vp9.mp4",
        "clip-vp9-frag.mp4",
        "clip-av1.webm",
        "clip-av1.mp4",
        "clip-av1-frag.mp4",
    ] {
        let mut d = open(name);
        let n = track(&*d, false);
        let mut dec = video::open(&d.tracks()[n]).unwrap();
        // pictures are 100 ms apart, every fifth is a key frame
        for (seek, at) in [(720_000, 500_000), (0, 0), (510_000, 500_000)] {
            d.seek(seek).unwrap();
            dec.reset();
            let p = loop {
                let p = d.next().unwrap().unwrap();
                if p.track == n {
                    break p;
                }
            };
            assert!(p.key, "{name}");
            let off = (p.pts.unwrap() - at).abs();
            assert!(off < 10_000, "{name}: {:?} after {seek}", p.pts);
            let mut frames = Vec::new();
            dec.decode(&p.data, &mut frames).unwrap();
            assert_eq!(frames.len(), 1);
        }
    }
}

/// xorshift64*.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as usize % n.max(1)
    }
}

/// Damaged and cut files give errors or odd output, never a panic or a
/// hang. `cs-fuzz` goes much further.
#[test]
fn damaged_files_are_survived() {
    let mut rng = Rng(0x5EED);
    for name in [
        "s24.wav",
        "s24.flac",
        "s16.ogg",
        "mono22.mp3",
        "stereo.ogg",
        "hybrid.opus",
        "celt.mp4",
        "clip-vp8.webm",
        "clip-vp9.webm",
        "clip-vp9.mp4",
        "clip-vp9-frag.mp4",
        "clip-av1.webm",
        "clip-av1.mp4",
        "clip-av1-frag.mp4",
    ] {
        let good = read(name);
        for round in 0..24 {
            let mut d = good.clone();
            if round % 4 == 0 {
                d.truncate(rng.below(d.len()));
            }
            for _ in 0..1 + rng.below(12) {
                // mostly the headers, where damage does most
                let reach = if round % 2 == 0 { 600 } else { usize::MAX };
                let at = rng.below(d.len().min(reach));
                if let Some(b) = d.get_mut(at) {
                    *b = rng.below(256) as u8;
                }
            }
            play(d);
        }
    }
}

fn play(data: Vec<u8>) {
    let Ok(mut d) = demux::open(Box::new(Memory(data.into()))) else {
        return;
    };
    let tracks = d.tracks().to_vec();
    let mut audio: Vec<_> = tracks.iter().map(|t| audio::open(t).ok()).collect();
    let mut video: Vec<_> = tracks.iter().map(|t| video::open(t).ok()).collect();
    for seek in [None, Some(300_000)] {
        if seek.is_some_and(|us| d.seek(us).is_err()) {
            return;
        }
        for _ in 0..500 {
            let Ok(Some(p)) = d.next() else { break };
            if let Some(a) = &mut audio[p.track] {
                let _ = a.decode(&p.data, &mut Vec::new());
            }
            if let Some(v) = &mut video[p.track] {
                let _ = v.decode(&p.data, &mut Vec::new());
            }
        }
    }
}

/// Packets of other files in a new WebM file, whole or in parts.
#[test]
fn webm_files_are_written() {
    let mut sources = [open("clip-vp8.webm"), open("celt.webm")];
    let mut tracks = Vec::new();
    let mut packets = Vec::new();
    for (i, d) in sources.iter_mut().enumerate() {
        let n = track(&**d, i == 1);
        tracks.push(d.tracks()[n].clone());
        while let Some(p) = d.next().unwrap() {
            if p.track == n {
                packets.push((i, p.pts.unwrap(), p.key, p.data));
            }
        }
    }
    packets.sort_by_key(|p| p.1);
    let write = |parts: bool| {
        let mut w = mux::WebmWriter::new(&tracks).unwrap();
        let mut file = Vec::new();
        for (track, at, key, data) in &packets {
            w.push(*track, (*at, 20_000), *key, data).unwrap();
            if parts && w.len() > 3000 {
                file.extend(w.take());
            }
        }
        file.extend(w.finish());
        demux::open(Box::new(Memory(file.into()))).unwrap()
    };
    let end = packets.last().unwrap().1 + 20_000;
    for parts in [false, true] {
        let mut d = write(parts);
        let long = d.duration_us();
        assert!(parts || (long.unwrap() - end).abs() <= 1000, "{long:?}");
        for (a, b) in d.tracks().iter().zip(&tracks) {
            assert_eq!((a.kind, &a.codec, &a.extra), (b.kind, &b.codec, &b.extra));
        }
        for (track, at, key, data) in &packets {
            let p = d.next().unwrap().unwrap();
            assert_eq!((p.track, p.key, &p.data), (*track, *key, data));
            assert!((p.pts.unwrap() - at).abs() <= 1000);
        }
        assert!(d.next().unwrap().is_none());
    }
    let mut other = tracks[0].clone();
    other.codec = Codec::Mp3;
    assert!(mux::WebmWriter::new(&[other]).is_err());
}
