//! Decodes a media file to raw samples (`f32le`) or pictures (`yuv420p`)
//! on standard output, for comparing with other decoders.
//!
//! `cargo run --release -p cs-media --example decode -- audio|video FILE [SEEK_SECONDS]`

use cs_media::{audio::Stream, demux, video, Codec, Kind, Memory};
use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (what, file) = (args[0].as_str(), &args[1]);
    let data = std::fs::read(file).expect("read the file");
    if data.starts_with(b"DKIF") {
        return ivf(&data);
    }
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
        return;
    }
    let mut dec = video::open(&t).expect("decoder");
    let (mut shown, mut time) = (0, std::time::Duration::ZERO);
    while let Some(p) = d.next().expect("next") {
        if p.track != track {
            continue;
        }
        let mut frames = Vec::new();
        let start = std::time::Instant::now();
        if let Err(e) = dec.decode(&p.data, &mut frames) {
            eprintln!("{:?}: {e}", p.pts);
        }
        time += start.elapsed();
        for f in frames {
            let raw = f.packed();
            eprintln!("picture {}x{} {}", f.width, f.height, raw.len());
            out.write_all(&raw).expect("write");
            shown += 1;
        }
    }
    let s = time.as_secs_f64();
    eprintln!("{shown} pictures in {s:.3} s, {:.0}/s", shown as f64 / s);
}

/// An IVF file, the format of the libvpx test vectors. Prints the size of
/// every picture, as those can change.
fn ivf(data: &[u8]) {
    let mut dec = video::for_codec(match &data[8..12] {
        b"AV01" => Codec::Av1,
        b"VP90" => Codec::Vp9,
        _ => Codec::Vp8,
    })
    .expect("decoder");
    let mut out = std::io::stdout().lock();
    let mut rest = &data[32..];
    while let Some((head, body)) = rest.split_at_checked(12) {
        let size = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let (packet, next) = body.split_at(size.min(body.len()));
        rest = next;
        let mut frames = Vec::new();
        if let Err(e) = dec.decode(packet, &mut frames) {
            eprintln!("error: {e}");
        }
        for f in frames {
            let raw = f.packed();
            eprintln!("picture {}x{} {}", f.width, f.height, raw.len());
            out.write_all(&raw).expect("write");
        }
    }
}
