use cs_audio::{Mixer, CHANNELS, RATE, ROOM};
use std::time::{Duration, Instant};

#[test]
fn voices_are_added_up() {
    let m = Mixer::manual();
    let (a, b) = (m.voice(), m.voice());
    assert_eq!(a.push(&[0.25; 2 * 100]), 100);
    assert_eq!(b.push(&[0.5; 2 * 50]), 50);
    // paused voices are silent and stay where they are
    assert!(m.advance(10).iter().all(|&s| s == 0.0));
    assert_eq!(a.heard(), 0);
    a.set_playing(true);
    b.set_playing(true);
    b.set_volume(0.5);
    let out = m.advance(80);
    assert_eq!(out.len(), 80 * CHANNELS);
    assert!(out[..100].iter().all(|&s| s == 0.5));
    // b has run out, which does not move its clock
    assert!(out[100..].iter().all(|&s| s == 0.25));
    assert_eq!((a.heard(), b.heard()), (80, 50));
    a.clear();
    assert_eq!((a.heard(), a.queued(), a.room()), (0, 0, ROOM));
    // too loud is cut off, and nonsense is silent
    a.push(&[0.9, f32::NAN]);
    b.set_volume(1.0);
    b.push(&[0.9, 0.1]);
    assert_eq!(m.advance(1), [1.0, 0.0]);
}

#[test]
fn a_voice_holds_a_limited_amount() {
    let v = Mixer::manual().voice();
    assert_eq!(v.push(&vec![0.0; 4 * ROOM]), ROOM);
    assert_eq!(v.push(&[0.0; 2]), 0);
}

/// With whatever this machine has: a device, or the silent clock.
#[test]
fn the_global_mixer_keeps_time() {
    std::env::set_var("CELLSURF_AUDIO", "off");
    let v = Mixer::global().voice();
    v.push(&vec![0.0; ROOM * CHANNELS]);
    v.set_playing(true);
    let start = Instant::now();
    let mut last = 0;
    while v.heard() < RATE as u64 / 4 {
        assert!(start.elapsed() < Duration::from_secs(5), "too slow");
        assert!(v.heard() >= last, "went backwards");
        last = v.heard();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(start.elapsed() > Duration::from_millis(230), "too fast");
    v.set_playing(false);
}
