//! Encodes raw RGBA pictures on standard input to a WebM file with VP8 on
//! standard output, or raw 48 kHz `f32le` samples to one with Opus, for
//! comparing with other encoders.
//!
//! `cargo run --release -p cs-media --example encode -- WIDTH HEIGHT FPS KBITS`
//! `cargo run --release -p cs-media --example encode -- CHANNELS KBITS`

use cs_media::audio::opus::OpusEncoder;
use cs_media::video::{vp8::Vp8Encoder, Frame};
use cs_media::{mux::WebmWriter, Codec, Kind, Track};
use std::io::{Read, Write};

fn main() {
    let args = std::env::args().skip(1);
    let args: Vec<u32> = args.map(|a| a.parse().expect("a number")).collect();
    if let [channels, kbits] = args[..] {
        return sound(channels, kbits);
    }
    let [width, height, fps, kbits] = args[..] else {
        panic!("WIDTH HEIGHT FPS KBITS");
    };
    let track = Track {
        kind: Kind::Video { width, height },
        codec: Codec::Vp8,
        extra: Vec::new(),
        delay_us: 0,
        preroll_us: 0,
    };
    let mut file = WebmWriter::new(&[track]).expect("a track");
    let mut enc = Vp8Encoder::new(kbits * 1000);
    let mut rgba = vec![0; width as usize * height as usize * 4];
    let (mut n, mut time) = (0, std::time::Duration::ZERO);
    while std::io::stdin().read_exact(&mut rgba).is_ok() {
        let start = std::time::Instant::now();
        let frame = Frame::from_rgba(width as usize, height as usize, &rgba);
        let e = enc.encode(&frame, 1.0 / fps as f64, false).expect("encode");
        time += start.elapsed();
        let us = |n: i64| n * 1_000_000 / fps as i64;
        file.push(0, (us(n), us(1)), e.key, &e.data).expect("write");
        n += 1;
    }
    eprintln!("{n} pictures in {time:?}");
    std::io::stdout().write_all(&file.finish()).expect("write");
}

fn sound(channels: u32, kbits: u32) {
    let mut enc = OpusEncoder::new(channels as usize, kbits * 1000);
    let track = Track {
        kind: Kind::Audio {
            rate: 48000,
            channels,
        },
        codec: Codec::Opus,
        extra: enc.head(),
        delay_us: OpusEncoder::DELAY as i64 * 1_000_000 / 48000,
        preroll_us: 80_000,
    };
    let delay = track.delay_us;
    let mut file = WebmWriter::new(&[track]).expect("a track");
    let mut bytes = Vec::new();
    std::io::stdin().read_to_end(&mut bytes).expect("read");
    let pcm: Vec<f32> = bytes
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    let start = std::time::Instant::now();
    for (n, frame) in pcm
        .chunks(OpusEncoder::FRAME * channels as usize)
        .enumerate()
    {
        let packet = enc.encode(frame);
        let at = n as i64 * 20_000 - delay;
        file.push(0, (at, 20_000), true, &packet).expect("write");
    }
    eprintln!("{} samples in {:?}", pcm.len(), start.elapsed());
    std::io::stdout().write_all(&file.finish()).expect("write");
}
