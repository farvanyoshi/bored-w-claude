//! Encodes raw RGBA pictures on standard input to a WebM file with VP8 on
//! standard output, for comparing with other encoders.
//!
//! `cargo run --release -p cs-media --example encode -- WIDTH HEIGHT FPS KBITS`

use cs_media::video::{vp8::Vp8Encoder, Frame};
use cs_media::{mux::WebmWriter, Codec, Kind, Track};
use std::io::{Read, Write};

fn main() {
    let args = std::env::args().skip(1);
    let args: Vec<u32> = args.map(|a| a.parse().expect("a number")).collect();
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
