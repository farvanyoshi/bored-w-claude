//! Plays a second of a 440 Hz tone, to hear whether sound works.
//!
//! `cargo run --release -p cs-audio --example tone`

use cs_audio::{Mixer, CHANNELS, RATE};

fn main() {
    let v = Mixer::global().voice();
    v.set_playing(true);
    let w = 2.0 * std::f32::consts::PI * 440.0 / RATE as f32;
    let tone: Vec<f32> = (0..RATE as usize)
        .flat_map(|i| [0.2 * (i as f32 * w).sin(); CHANNELS])
        .collect();
    let mut rest = &tone[..];
    while v.heard() < RATE as u64 {
        rest = &rest[v.push(rest) * CHANNELS..];
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
