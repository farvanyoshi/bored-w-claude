//! Whole files through a player, with a clock and a mixer that the test
//! moves.

use cs_audio::{Mixer, RATE};
use cs_player::{Failure, Feed, Loader, Opened, Options, Player, Refused, State, Stream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn file(name: &str) -> Vec<u8> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/media");
    std::fs::read(dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// A server.
#[derive(Clone)]
struct Server {
    data: Arc<Vec<u8>>,
    ranges: bool,
    says_size: bool,
    /// Connections break after this many bytes.
    breaks: usize,
    /// Bytes that may be sent so far.
    allowed: Arc<AtomicUsize>,
    asked: Arc<Mutex<Vec<u64>>>,
}

impl Server {
    fn new(data: Vec<u8>) -> Server {
        Server {
            data: data.into(),
            ranges: true,
            says_size: true,
            breaks: usize::MAX,
            allowed: Arc::new(usize::MAX.into()),
            asked: Arc::default(),
        }
    }
}

impl Loader for Server {
    fn open(&mut self, from: u64) -> Result<Opened, String> {
        self.asked.lock().unwrap().push(from);
        let start = if self.ranges { from } else { 0 };
        Ok(Opened {
            start,
            size: self.says_size.then_some(self.data.len() as u64),
            stream: Box::new(Sending {
                at: start as usize,
                left: self.breaks,
                server: self.clone(),
            }),
        })
    }
}

struct Sending {
    server: Server,
    at: usize,
    left: usize,
}

impl Stream for Sending {
    fn read(&mut self) -> Result<Option<Vec<u8>>, String> {
        let rest = &self.server.data[self.at.min(self.server.data.len())..];
        if rest.is_empty() {
            return Ok(None);
        }
        if self.left == 0 {
            return Err("reset".into());
        }
        let started = Instant::now();
        loop {
            let allowed = self.server.allowed.load(Ordering::SeqCst);
            let n = rest.len().min(1000).min(self.left);
            let n = n.min(allowed.saturating_sub(self.at));
            if n > 0 {
                self.at += n;
                self.left -= n;
                return Ok(Some(rest[..n].to_vec()));
            }
            if started.elapsed() > Duration::from_secs(20) {
                return Err("timed out".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

struct Test {
    player: Player,
    mixer: Mixer,
    /// Microseconds.
    clock: Arc<AtomicU64>,
    /// Pictures shown so far: the time when, and the colour in the middle.
    shown: Vec<(f64, [u8; 3])>,
}

fn test(server: Server) -> Test {
    test_with(|options| Player::new(Box::new(server), options))
}

fn test_with(player: impl FnOnce(Options) -> Player) -> Test {
    let clock = Arc::new(AtomicU64::new(0));
    let c = clock.clone();
    let mixer = Mixer::manual();
    let options = Options {
        mixer: mixer.clone(),
        clock: Arc::new(move || c.load(Ordering::SeqCst) as f64 / 1e6),
        wake: Arc::new(|| {}),
    };
    Test {
        player: player(options),
        mixer,
        clock,
        shown: Vec::new(),
    }
}

impl Test {
    fn tick(&mut self) -> State {
        let s = self.player.tick();
        if let Some(p) = &s.picture {
            let i = ((p.height / 2 * p.width + p.width / 2) * 4) as usize;
            let px = [p.rgba[i], p.rgba[i + 1], p.rgba[i + 2]];
            self.shown.push((s.time, px));
        }
        s
    }

    /// Tick until something is so.
    fn until(&mut self, what: &str, f: impl Fn(&State) -> bool) -> State {
        let started = Instant::now();
        loop {
            let s = self.tick();
            if f(&s) {
                return s;
            }
            if started.elapsed() > Duration::from_secs(20) {
                panic!("not {what}: {s:?}");
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Let 10 ms pass; returns the sound.
    fn step(&mut self) -> Vec<f32> {
        self.clock.fetch_add(10_000, Ordering::SeqCst);
        self.mixer.advance(RATE as usize / 100)
    }

    /// Play until the end; returns the sound.
    fn play_out(&mut self) -> Vec<f32> {
        let mut pcm = Vec::new();
        self.player.set_playing(true);
        for _ in 0..1000 {
            let s = self.until("running", |s| s.running || s.ended || s.failure.is_some());
            if !s.running {
                assert_eq!(s.failure, None);
                return pcm;
            }
            // pictures may be late: here time doesn't pass by itself
            let started = Instant::now();
            while self.tick().next.is_none() && started.elapsed() < Duration::from_millis(30) {
                std::thread::sleep(Duration::from_micros(200));
            }
            pcm.extend(self.step());
        }
        panic!("no end");
    }
}

const CLIPS: [&str; 6] = [
    "clip-vp8.webm",
    "clip-vp9.webm",
    "clip-vp9.mp4",
    "clip-vp9-frag.mp4",
    "clip-av1.webm",
    "clip-av1-frag.mp4",
];

fn loudness(pcm: &[f32]) -> f32 {
    (pcm.iter().map(|v| v * v).sum::<f32>() / pcm.len().max(1) as f32).sqrt()
}

#[test]
fn a_clip_plays_with_sound() {
    for name in CLIPS {
        let mut t = test(Server::new(file(name)));
        let s = t.until("ready", |s| s.ready);
        let info = s.info.unwrap();
        assert_eq!(info.video, Some((96, 64)), "{name}");
        assert!(info.audio);
        // (this one is written like a live stream)
        let long = info.duration.unwrap_or(1.0);
        assert!((long - 1.0).abs() < 0.05, "{name}");
        assert_eq!(info.duration.is_none(), name.contains("frag"));
        assert!(!s.running && !s.ended && !s.seeking);
        // the first picture shows before it plays
        assert_eq!(t.shown.len(), 1, "{name}");
        let pcm = t.play_out();
        let long = pcm.len() as f64 / 2.0 / RATE as f64;
        assert!((long - 1.0).abs() < 0.12, "{name}: {long} s");
        assert!(loudness(&pcm) > 0.01, "{name}: silent");
        // ten pictures, each at its time
        assert_eq!(t.shown.len(), 10, "{name}: {:?}", t.shown);
        for (i, (at, _)) in t.shown.iter().enumerate() {
            let want = i as f64 / 10.0;
            assert!((at - want).abs() < 0.03, "{name}: {i} at {at}");
        }
        assert!(t.tick().ended);
    }
}

#[test]
fn without_sound_the_clock_leads() {
    for name in CLIPS {
        let mut t = test(Server::new(file(name)));
        t.player.set_volume(0.0);
        let pcm = t.play_out();
        assert_eq!(loudness(&pcm), 0.0);
        assert_eq!(t.shown.len(), 10, "{name}: {:?}", t.shown);
        let long = pcm.len() as f64 / 2.0 / RATE as f64;
        assert!((long - 1.0).abs() < 0.12, "{name}: {long} s");
    }
}

#[test]
fn seeking_finds_the_picture() {
    let late = [0.003, 0.0, 0.007, 0.007, 0.0, 0.007];
    for (name, late) in CLIPS.into_iter().zip(late) {
        let mut t = test(Server::new(file(name)));
        t.play_out();
        let all = std::mem::take(&mut t.shown);
        t.player.set_playing(false);
        for to in [0.95, 0.35, 0.0, 0.5, 0.72, 0.1] {
            t.shown.clear();
            t.player.seek(to);
            let s = t.until("there", |s| s.ready && !s.seeking);
            assert!((s.time - to).abs() < 1e-3, "{name}: {} for {to}", s.time);
            assert!(!s.running && !s.ended);
            let shown = t.shown.last().unwrap_or_else(|| panic!("{name}: {to}"));
            assert_eq!(t.shown.len(), 1);
            // (the first pictures of these files are not quite at 0)
            assert_eq!(
                shown.1,
                all[((to - late) * 10.0 + 1e-6) as usize].1,
                "{name}: {to}"
            );
        }
        // many at once end at the last
        for i in 0..50 {
            t.player.seek(i as f64 / 60.0);
        }
        let s = t.until("there", |s| s.ready && !s.seeking);
        assert!((s.time - 49.0 / 60.0).abs() < 1e-3);
        // past the end
        t.player.set_playing(true);
        t.player.seek(5.0);
        t.until("ended", |s| s.ended);
        // and again
        t.player.seek(0.0);
        let pcm = t.play_out();
        assert!(pcm.len() > RATE as usize, "{name}: {}", pcm.len());
    }
}

#[test]
fn speed_and_mute_change_on_the_way() {
    let mut t = test(Server::new(file("clip-vp9.webm")));
    t.player.set_playing(true);
    let mut steps = 0;
    while t.until("running", |s| s.running).time < 0.3 {
        t.step();
        steps += 1;
    }
    assert!((30..=32).contains(&steps), "{steps}");
    t.player.set_speed(2.0);
    while t.until("running", |s| s.running).time < 0.7 {
        t.step();
        steps += 1;
    }
    assert!((48..=54).contains(&steps), "{steps}");
    t.player.set_volume(0.0);
    t.player.set_speed(0.5);
    let before = t.until("running", |s| s.running).time;
    assert!((0.68..0.76).contains(&before), "{before}");
    for _ in 0..20 {
        t.until("running", |s| s.running);
        t.step();
    }
    let s = t.tick();
    assert!((s.time - before - 0.1).abs() < 0.02, "{}", s.time);
}

#[test]
fn unseen_pictures_are_not_decoded() {
    for volume in [1.0, 0.0] {
        let mut t = test(Server::new(file("clip-vp9.webm")));
        t.player.set_volume(volume);
        t.until("ready", |s| s.ready);
        t.player.set_pictures(false);
        t.shown.clear();
        t.player.set_playing(true);
        while t.until("running", |s| s.running).time < 0.6 {
            t.step();
        }
        assert!(t.shown.len() <= 2, "{:?}", t.shown);
        t.shown.clear();
        t.player.set_pictures(true);
        t.play_out();
        assert!(t.shown.len() >= 3, "{:?}", t.shown);
        // all unseen
        t.player.set_pictures(false);
        t.player.seek(0.0);
        t.play_out();
    }
}

#[test]
fn sound_files_play() {
    for name in [
        "stereo.mp3",
        "stereo.ogg",
        "celt.opus",
        "s16.flac",
        "s24.wav",
    ] {
        let mut t = test(Server::new(file(name)));
        let s = t.until("ready", |s| s.ready);
        let info = s.info.unwrap();
        assert_eq!(info.video, None);
        let pcm = t.play_out();
        let long = pcm.len() as f64 / 2.0 / RATE as f64;
        let want = info.duration.unwrap();
        assert!((long - want).abs() < 0.1, "{name}: {long} s, not {want}");
        assert!(loudness(&pcm) > 0.01);
    }
}

#[test]
fn it_plays_while_it_downloads() {
    let data = file("clip-vp9.webm");
    let server = Server::new(data.clone());
    let allowed = server.allowed.clone();
    allowed.store(data.len() / 2, Ordering::SeqCst);
    let mut t = test(server);
    t.player.set_playing(true);
    let mut last = 0.0;
    // it runs dry
    for _ in 0..200 {
        let s = t.tick();
        assert!(s.failure.is_none());
        last = s.time;
        t.step();
        std::thread::sleep(Duration::from_millis(2));
    }
    let s = t.tick();
    assert!(!s.running && !s.ended && !s.ready, "{s:?}");
    assert!((0.1..0.9).contains(&last), "{last}");
    assert!(t.player.is_loading());
    let there = t.player.buffered();
    assert_eq!(there.len(), 1);
    assert!((there[0].1 - 0.5).abs() < 0.05, "{there:?}");
    // a seek to what isn't there can be taken back
    t.player.seek(0.95);
    std::thread::sleep(Duration::from_millis(20));
    t.player.seek(0.1);
    t.until("running", |s| s.running);
    allowed.store(usize::MAX, Ordering::SeqCst);
    t.play_out();
    assert_eq!(t.player.buffered().len(), 1);
}

#[test]
fn poor_servers_do() {
    let whole = |s: Server| {
        let mut t = test(s);
        t.play_out();
        assert_eq!(t.shown.len(), 10);
        t.player.seek(0.0);
        t.until("back", |s| !s.seeking);
    };
    let good = Server::new(file("clip-vp9.mp4"));
    whole(Server {
        ranges: false,
        ..good.clone()
    });
    whole(Server {
        ranges: false,
        says_size: false,
        ..good.clone()
    });
    whole(Server {
        breaks: 3000,
        ..good.clone()
    });
}

#[test]
fn failures_are_told_apart() {
    struct No;
    impl Loader for No {
        fn open(&mut self, _: u64) -> Result<Opened, String> {
            Err("404".into())
        }
    }
    let options = || Options {
        mixer: Mixer::manual(),
        clock: Arc::new(|| 0.0),
        wake: Arc::new(|| {}),
    };
    let wait = |p: Player| {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(20) {
            if let Some(f) = p.tick().failure {
                return f;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("no failure");
    };
    let f = wait(Player::new(Box::new(No), options()));
    assert_eq!(f, Failure::Network("404".into()));
    let page = Server::new(b"<!DOCTYPE html><p>Not a video".repeat(100));
    let f = wait(Player::new(Box::new(page), options()));
    assert!(matches!(f, Failure::Unsupported(_)), "{f:?}");
}

/// Damage anywhere must end in an end or a failure, not in a wait.
#[test]
fn damaged_files_end() {
    for name in CLIPS {
        let good = file(name);
        for i in 0..12u64 {
            let mut data = good.clone();
            let mut x = i * 7919 + 1;
            for _ in 0..20 {
                x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(99);
                let at = (x >> 20) as usize % data.len();
                data[at] = (x >> 50) as u8;
            }
            if i % 3 == 0 {
                data.truncate(data.len() * 2 / 3);
            }
            let mut t = test(Server::new(data));
            t.player.set_playing(true);
            for _ in 0..3000 {
                let s = t.until("on", |s| s.running || s.ended || s.failure.is_some());
                if !s.running {
                    break;
                }
                t.step();
            }
        }
    }
}

/// A player of a feed with one source buffer.
fn fed() -> (Test, Arc<Feed>, u32) {
    let feed = Arc::new(Feed::default());
    let id = feed.add().unwrap();
    (test_with(|o| Player::of_feed(feed.clone(), o)), feed, id)
}

#[test]
fn a_feed_plays() {
    for name in CLIPS {
        if name == "clip-vp9.mp4" {
            continue; // not in segments
        }
        let (mut t, feed, id) = fed();
        assert!(feed.buffered(id).is_empty());
        for piece in file(name).chunks(777) {
            feed.append(id, piece).unwrap();
        }
        feed.set_ended(true);
        let pcm = t.play_out();
        let long = pcm.len() as f64 / 2.0 / RATE as f64;
        assert!((long - 1.0).abs() < 0.12, "{name}: {long} s");
        assert!(loudness(&pcm) > 0.01, "{name}: silent");
        assert_eq!(t.shown.len(), 10, "{name}: {:?}", t.shown);
        let b = feed.buffered(id);
        assert_eq!(b.len(), 1, "{name}: {b:?}");
        assert!(b[0].0 < 0.03 && (b[0].1 - 1.0).abs() < 0.05, "{b:?}");
        // back again
        t.player.set_playing(false);
        t.player.seek(0.35);
        let s = t.until("there", |s| s.ready && !s.seeking);
        assert!((s.time - 0.35).abs() < 1e-3);
    }
}

#[test]
fn a_feed_waits_for_more() {
    let (mut t, feed, id) = fed();
    let all = file("clip-vp8.webm");
    feed.append(id, &all).unwrap();
    feed.set_offset(id, 1.0);
    t.player.set_playing(true);
    let mut seconds = 0.0;
    let started = Instant::now();
    let s = loop {
        let s = t.tick();
        if s.running {
            t.step();
            seconds += 0.01;
            assert!(seconds < 1.5);
        } else if seconds > 0.0 && t.player.is_loading() {
            break s;
        }
        assert!(started.elapsed() < Duration::from_secs(20), "{s:?}");
        std::thread::sleep(Duration::from_millis(1));
    };
    assert!(s.time > 0.7 && s.time < 1.1 && !s.ended, "{s:?}");
    // the second part goes on where the first stopped
    feed.append(id, &all).unwrap();
    feed.set_ended(true);
    let b = feed.buffered(id);
    assert!(b.len() == 1 && (b[0].1 - 2.0).abs() < 0.05, "{b:?}");
    let pcm = t.play_out();
    assert!(loudness(&pcm[pcm.len() / 2..]) > 0.01, "silent");
    let s = t.tick();
    assert!(s.ended && (s.time - 2.0).abs() < 0.1, "{s:?}");
    assert_eq!(t.shown.len(), 20, "{:?}", t.shown);
}

#[test]
fn a_feed_has_holes_and_replacements() {
    let (mut t, feed, id) = fed();
    let all = file("clip-vp8.webm");
    feed.append(id, &all).unwrap();
    // (it has begun with a length of one second)
    t.until("ready", |s| s.ready);
    feed.set_offset(id, 5.0);
    feed.append(id, &all).unwrap();
    let b = feed.buffered(id);
    assert_eq!(b.len(), 2, "{b:?}");
    assert!((b[1].0 - 5.0).abs() < 0.05, "{b:?}");
    // a seek into the hole waits until it is filled
    t.player.seek(3.2);
    let started = Instant::now();
    while !t.player.is_loading() {
        t.tick();
        assert!(started.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(t.tick().seeking);
    feed.set_offset(id, 3.0);
    feed.append(id, &all).unwrap();
    let s = t.until("there", |s| s.ready && !s.seeking);
    assert!((s.time - 3.2).abs() < 1e-3);
    // the same again over it changes nothing
    let before = feed.buffered(id);
    feed.append(id, &all).unwrap();
    assert_eq!(feed.buffered(id), before);
    feed.remove(id, 0.0, 4.5);
    let b = feed.buffered(id);
    assert_eq!(b.len(), 1, "{b:?}");
    // the window cuts
    feed.set_offset(id, 10.0);
    feed.set_window(id, 0.0, 10.5);
    feed.append(id, &all).unwrap();
    let b = feed.buffered(id);
    assert!(b[1].1 <= 10.51 && b[1].1 > 10.3, "{b:?}");
    // one after the other, whatever their times say
    let (_, feed, id) = fed();
    feed.set_sequence(id, true);
    feed.append(id, &all).unwrap();
    feed.append(id, &all).unwrap();
    let b = feed.buffered(id);
    assert!(b.len() == 1 && (b[0].1 - 2.0).abs() < 0.08, "{b:?}");
}

#[test]
fn a_feed_refuses_nonsense() {
    let (mut t, feed, id) = fed();
    let r = feed.append(id, b"<html>not media at all</html>");
    assert!(matches!(r, Err(Refused::Bad(_))), "{r:?}");
    assert!(feed.length().is_nan());
    assert!(t.tick().info.is_none());
    // a player that is dropped while it waits stops
    let (t, ..) = fed();
    drop(t);
    // far too much at once
    let (_, feed, id) = fed();
    let r = feed.room(1 << 30);
    assert_eq!(r, Err(Refused::Full));
    assert!(feed.buffered(id).is_empty());
}

#[test]
fn a_silent_video_doesnt_stop_because_decoding_is_behind() {
    let mut t = test(Server::new(file("clip-vp9.webm")));
    t.player.set_volume(0.0);
    t.until("ready", |s| s.ready);
    t.player.set_playing(true);
    let mut last = t.until("running", |s| s.running).time;
    // the clock goes faster than the decoder is given time for
    for _ in 0..4 {
        t.clock.fetch_add(150_000, Ordering::SeqCst);
        let s = t.tick();
        assert!(s.running && s.ready, "{s:?}");
        assert!(s.time >= last, "{s:?}");
        last = s.time;
    }
    t.play_out();
}
