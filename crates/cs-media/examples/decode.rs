//! Decodes a media file to raw samples (`f32le`) or pictures (`yuv420p`)
//! on standard output, for comparing with other decoders.
//!
//! `cargo run --release -p cs-media --example decode -- audio|video FILE [SEEK_SECONDS]`

use cs_media::{audio::Stream, demux, Kind, Memory};
use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (what, file) = (args[0].as_str(), &args[1]);
    let data = std::fs::read(file).expect("read the file");
    let mut d = demux::open(Box::new(Memory(data.into()))).expect("open");
    eprintln!("{:?} us", d.duration_us());
    for t in d.tracks() {
        eprintln!("{:?} {:?} delay {} us", t.kind, t.codec, t.delay_us);
    }
    let from = args
        .get(2)
        .map_or(0.0, |s| s.parse::<f64>().expect("seconds"));
    if from > 0.0 {
        d.seek((from * 1e6) as i64).expect("seek");
    }
    let audio = what == "audio";
    let track = d
        .tracks()
        .iter()
        .position(|t| matches!(t.kind, Kind::Audio { .. }) == audio)
        .expect("no such track");
    let t = d.tracks()[track].clone();
    let mut out = std::io::stdout().lock();
    let start = std::time::Instant::now();
    if audio {
        let mut dec = Stream::new(&t, d.duration_us()).expect("decoder");
        let mut written = 0;
        while let Some(p) = d.next().expect("next") {
            if p.track != track {
                continue;
            }
            let mut pcm = Vec::new();
            match dec.decode(&p, &mut pcm) {
                Ok(at) if written == 0 && !pcm.is_empty() => eprintln!("from frame {at}"),
                Ok(_) => {}
                Err(e) => eprintln!("{:?}: {e}", p.pts),
            }
            let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
            out.write_all(&bytes).expect("write");
            written += pcm.len() / dec.channels;
        }
        let s = start.elapsed().as_secs_f64();
        eprintln!("{written} frames in {s:.3} s");
    }
}
