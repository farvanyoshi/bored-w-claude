//! Audio and video: whole files for the demuxers, and lists of packets for
//! the decoders, so that damage reaches both.
//!
//! A packet list is the track's codec (one byte) and settings, then the
//! packets, each with its length in front.

use super::seeds;
use crate::mutate::mutate;
use crate::rng::Rng;
use cs_media::{audio, demux, video, Codec, Kind, Memory, Pcm, Track};
use cs_player::Feed;
use std::sync::{Arc, OnceLock};

/// Most packets of an input that are decoded.
const PACKETS: usize = 400;
/// Most pixels decoded for an input: enough for any seed, and it keeps a
/// run of huge blank pictures from looking like a hang.
const PIXELS: usize = 60_000_000;

const CODECS: [Codec; 9] = [
    Codec::Pcm(Pcm::Int {
        bytes: 3,
        big_endian: false,
    }),
    Codec::Pcm(Pcm::MuLaw),
    Codec::Flac,
    Codec::Mp3,
    Codec::Vorbis,
    Codec::Opus,
    Codec::Vp8,
    Codec::Vp9,
    Codec::Av1,
];

/// A track taken out of its file.
#[derive(Clone)]
struct Clip {
    codec: u8,
    channels: u8,
    rate: u32,
    extra: Vec<u8>,
    packets: Vec<Vec<u8>>,
}

impl Clip {
    fn is_video(&self) -> bool {
        self.codec >= 6
    }

    fn write(&self) -> Vec<u8> {
        let mut d = vec![self.codec, self.channels];
        d.extend(self.rate.to_le_bytes());
        for p in std::iter::once(&self.extra).chain(&self.packets) {
            d.extend((p.len() as u32).to_le_bytes());
            d.extend(p);
        }
        d
    }

    fn read(d: &[u8]) -> Option<Clip> {
        let (head, mut rest) = d.split_first_chunk::<6>()?;
        let mut parts = Vec::new();
        while let Some((n, body)) = rest.split_first_chunk::<4>() {
            let n = u32::from_le_bytes(*n) as usize;
            let (p, next) = body.split_at(n.min(body.len()));
            parts.push(p.to_vec());
            rest = next;
        }
        if parts.is_empty() {
            return None;
        }
        Some(Clip {
            codec: head[0] % CODECS.len() as u8,
            channels: head[1],
            rate: u32::from_le_bytes([head[2], head[3], head[4], head[5]]),
            extra: parts.remove(0),
            packets: parts,
        })
    }

    fn track(&self) -> Track {
        Track {
            kind: if self.is_video() {
                Kind::Video {
                    width: 0,
                    height: 0,
                }
            } else {
                Kind::Audio {
                    rate: self.rate,
                    channels: self.channels as u32,
                }
            },
            codec: CODECS[self.codec as usize].clone(),
            extra: self.extra.clone(),
            delay_us: 0,
            preroll_us: 0,
        }
    }
}

/// The tracks of the seed files.
fn clips() -> &'static Vec<Clip> {
    static S: OnceLock<Vec<Clip>> = OnceLock::new();
    S.get_or_init(|| {
        let mut out = Vec::new();
        for f in &seeds().media {
            if f.starts_with(b"DKIF") {
                let mut packets = Vec::new();
                let mut rest = &f[32..];
                while let Some((head, body)) = rest.split_first_chunk::<12>() {
                    let n = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
                    let (p, next) = body.split_at(n.min(body.len()));
                    packets.push(p.to_vec());
                    rest = next;
                }
                out.push(Clip {
                    codec: match &f[8..12] {
                        b"AV01" => 8,
                        b"VP90" => 7,
                        _ => 6,
                    },
                    channels: 0,
                    rate: 0,
                    extra: Vec::new(),
                    packets,
                });
                continue;
            }
            let Ok(mut d) = demux::open(Box::new(Memory(f.clone().into()))) else {
                continue;
            };
            let mut lanes = Vec::new();
            for t in d.tracks() {
                let codec = CODECS.iter().position(|c| *c == t.codec);
                lanes.push(codec.map(|codec| {
                    let (rate, channels) = match t.kind {
                        Kind::Audio { rate, channels } => (rate, channels as u8),
                        Kind::Video { .. } => (0, 0),
                    };
                    out.push(Clip {
                        codec: codec as u8,
                        channels,
                        rate,
                        extra: t.extra.clone(),
                        packets: Vec::new(),
                    });
                    out.len() - 1
                }));
            }
            while let Ok(Some(p)) = d.next() {
                if let Some(i) = lanes[p.track] {
                    out[i].packets.push(p.data);
                }
            }
        }
        out.retain(|c| !c.packets.is_empty());
        out
    })
}

pub fn gen_media(rng: &mut Rng) -> Vec<u8> {
    const TOKENS: &[&[u8]] = &[
        b"RIFF",
        b"data",
        b"fmt ",
        b"fLaC",
        b"ID3",
        b"Xing",
        b"LAME",
        b"OggS",
        b"OpusHead",
        b"\x01vorbis",
        b"\x05vorbis",
        b"moov",
        b"moof",
        b"mdat",
        b"trak",
        b"stsz",
        b"stco",
        b"stsc",
        b"stts",
        b"elst",
        b"trun",
        b"sidx",
        b"\x1a\x45\xdf\xa3",
        b"\x18\x53\x80\x67",
        b"\x1f\x43\xb6\x75",
        b"\x1c\x53\xbb\x6b",
        b"\xa3",
        b"\xff\xfb",
        b"\xff\xf8",
        b"\x01\xff\xff\xff\xff\xff\xff\xff",
        b"\xff\xff\xff\xff",
        b"\x7f\xff\xff\xff",
        b"\0\0\0\0",
    ];
    let s = &seeds().media;
    if s.is_empty() {
        return Vec::new();
    }
    let mut d = rng.pick(s).clone();
    if rng.chance(1, 2) {
        // the headers, where a file's structure is
        let n = d.len().min(rng.range(64, 2048));
        let rest = d.split_off(n);
        mutate(&mut d, rng, TOKENS, &[]);
        d.extend(rest);
    } else {
        mutate(&mut d, rng, TOKENS, s);
    }
    d
}

/// Play the file from its start, then from two other places.
pub fn run_media(d: &[u8]) -> Result<(), String> {
    let source = Box::new(Memory(Arc::from(d)));
    let Ok(mut file) = demux::open(source) else {
        return Ok(());
    };
    let tracks = file.tracks().to_vec();
    let duration = file.duration_us();
    if duration.is_some_and(|d| d < 0) {
        return Err(format!("the duration is {duration:?}"));
    }
    let mut pixels = 0;
    for seek in [None, Some(duration.unwrap_or(900_000) / 2), Some(0)] {
        if seek.is_some_and(|us| file.seek(us).is_err()) {
            return Ok(());
        }
        let mut sounds: Vec<_> = tracks
            .iter()
            .map(|t| audio::Stream::new(t, duration).ok())
            .collect();
        let mut videos: Vec<_> = tracks.iter().map(|t| video::open(t).ok()).collect();
        for _ in 0..PACKETS {
            let Ok(Some(p)) = file.next() else { break };
            if p.track >= tracks.len() {
                return Err(format!("a packet of track {}", p.track));
            }
            if let Some(s) = &mut sounds[p.track] {
                let mut pcm = Vec::new();
                let _ = s.decode(&p, &mut pcm);
                check_samples(&pcm, s.channels)?;
            }
            if let Some(v) = &mut videos[p.track] {
                if pixels < PIXELS {
                    pixels += decode_video(&mut **v, &p.data)?;
                }
            }
        }
    }
    Ok(())
}

/// What a page does with a source buffer: steps of a byte (what), two
/// numbers of 16 bits, and data with its length in front.
pub fn gen_feed(rng: &mut Rng) -> Vec<u8> {
    let webm = |d: &&Vec<u8>| d.starts_with(b"\x1a\x45\xdf\xa3") || d.get(4..8) == Some(b"ftyp");
    let all: Vec<&Vec<u8>> = seeds().media.iter().filter(webm).collect();
    if all.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut step = |rng: &mut Rng, what: u8, data: &[u8]| {
        out.push(what);
        for _ in 0..4 {
            out.push(rng.below(256) as u8);
        }
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
    };
    for _ in 0..rng.range(1, 4) {
        let mut d = (*rng.pick(&all)).clone();
        if rng.chance(1, 2) {
            mutate(&mut d, rng, &[b"\x1f\x43\xb6\x75", b"moof", b"\xa3"], &[]);
        }
        let piece = rng.range(100, 20_000);
        for c in d.chunks(piece.max(d.len() / 50 + 1)) {
            step(rng, 0, c);
            if rng.chance(1, 5) {
                let what = rng.below(9) as u8;
                step(rng, what, &[]);
            }
        }
        let what = rng.range(1, 9) as u8;
        step(rng, what, &[]);
    }
    out
}

pub fn run_feed(mut d: &[u8]) -> Result<(), String> {
    let feed = Arc::new(Feed::default());
    let mut ids: Vec<u32> = feed.add().into_iter().collect();
    let mut to = 0;
    while let Some((head, rest)) = d.split_first_chunk::<9>() {
        let number = |i: usize| u16::from_le_bytes([head[i], head[i + 1]]) as f64 / 16384.0;
        let (x, y) = (number(1), number(3));
        let len = u32::from_le_bytes([head[5], head[6], head[7], head[8]]) as usize;
        let (data, rest) = rest.split_at(len.min(rest.len()));
        d = rest;
        let id = ids[to % ids.len()];
        match head[0] % 9 {
            0 => drop(feed.append(id, data)),
            1 => feed.set_offset(id, x * 2.0 - y),
            2 => feed.set_window(id, x.min(y), x.max(y) + 0.1),
            3 => feed.set_sequence(id, x > y),
            4 => feed.remove(id, x, x + y),
            5 => feed.abort(id),
            6 => feed.set_ended(x > y),
            7 => {
                ids.extend(feed.add());
                to += 1;
            }
            _ => feed.set_duration(Some(x)),
        }
        for &id in &ids {
            let parts = feed.buffered(id);
            let flat: Vec<f64> = parts.iter().flat_map(|p| [p.0, p.1]).collect();
            if !flat.is_sorted() || flat.iter().any(|v| !v.is_finite()) {
                return Err(format!("the parts are {parts:?}"));
            }
        }
    }
    feed.set_ended(true);
    let Ok(mut file) = feed.reader() else {
        return Ok(());
    };
    for seek in [0, 300_000, 5_000_000] {
        if file.seek(seek).is_err() {
            return Ok(());
        }
        let mut last = vec![i64::MIN; file.tracks().len()];
        while let Ok(Some(p)) = file.next() {
            let at = p.pts.unwrap_or(i64::MIN);
            match last.get_mut(p.track) {
                Some(l) if *l < at => *l = at,
                _ => return Err(format!("track {} at {at} after {last:?}", p.track)),
            }
        }
    }
    Ok(())
}

fn check_samples(pcm: &[f32], channels: usize) -> Result<(), String> {
    if pcm.len() % channels != 0 {
        return Err(format!("{} samples, {channels} channels", pcm.len()));
    }
    Ok(())
}

/// Returns the number of pixels decoded.
fn decode_video(v: &mut dyn video::Decoder, data: &[u8]) -> Result<usize, String> {
    let mut frames = Vec::new();
    let _ = v.decode(data, &mut frames);
    let mut pixels = 0;
    for f in frames {
        let mut want = 0;
        for i in 0..f.planes.len() {
            let (w, h) = f.plane_size(i);
            want += w * h;
        }
        let got = f.packed().len();
        if got != want || f.width == 0 || f.height == 0 {
            return Err(format!("{}x{} with {got} bytes", f.width, f.height));
        }
        pixels += f.width * f.height;
    }
    Ok(pixels)
}

fn gen_packets(rng: &mut Rng, video: bool) -> Vec<u8> {
    let all: Vec<&Clip> = clips().iter().filter(|c| c.is_video() == video).collect();
    if all.is_empty() {
        return Vec::new();
    }
    let mut c = (*rng.pick(&all)).clone();
    // start later, stop earlier
    if rng.chance(1, 3) {
        let n = rng.below(c.packets.len());
        c.packets.drain(..n);
    }
    c.packets.truncate(rng.range(1, 24));
    if rng.chance(1, 4) {
        // packets of another stream, often of another size or codec
        let o = rng.pick(&all);
        let at = rng.below(c.packets.len() + 1);
        let from = rng.below(o.packets.len());
        let more = o.packets[from..].iter().take(6).cloned();
        c.packets.splice(at..at, more);
    }
    if rng.chance(1, 4) {
        let (a, b) = (rng.below(c.packets.len()), rng.below(c.packets.len()));
        c.packets.swap(a, b);
    }
    for _ in 0..rng.range(1, 4) {
        let i = rng.below(c.packets.len());
        let p = &mut c.packets[i];
        if rng.chance(2, 3) {
            // a few bytes near the start: the frame's header
            for _ in 0..rng.range(1, 6) {
                let at = rng.below(p.len().min(24));
                if let Some(b) = p.get_mut(at) {
                    *b = rng.below(256) as u8;
                }
            }
        } else {
            mutate(p, rng, &[], &[]);
        }
    }
    if rng.chance(1, 5) {
        mutate(&mut c.extra, rng, &[], &[]);
    }
    if !video && rng.chance(1, 5) {
        c.channels = rng.range(1, 9) as u8;
    }
    c.write()
}

pub fn gen_sound(rng: &mut Rng) -> Vec<u8> {
    gen_packets(rng, false)
}

pub fn gen_video(rng: &mut Rng) -> Vec<u8> {
    gen_packets(rng, true)
}

pub fn run_packets(d: &[u8]) -> Result<(), String> {
    let Some(clip) = Clip::read(d) else {
        return Ok(());
    };
    let track = clip.track();
    let mut pixels = 0;
    if let Ok(mut v) = video::open(&track) {
        for (i, p) in clip.packets.iter().take(PACKETS).enumerate() {
            if pixels > PIXELS {
                break;
            }
            pixels += decode_video(&mut *v, p)?;
            if i == 12 {
                v.reset();
            }
        }
    }
    if let Ok(mut a) = audio::open(&track) {
        for p in clip.packets.iter().take(PACKETS) {
            let mut pcm = Vec::new();
            let _ = a.decode(p, &mut pcm);
            check_samples(&pcm, clip.channels as usize)?;
            if pcm.iter().any(|s| !s.is_finite()) {
                return Err("a sample is not finite".into());
            }
        }
    }
    Ok(())
}
