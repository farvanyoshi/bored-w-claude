//! # cs-audio — sound output
//!
//! * [`Mixer`] — adds up what every [`Voice`] plays and hands it to the
//!   speakers. The device is open only while something plays.
//! * [`Voice`] — one source of sound (a media element). It takes stereo
//!   samples at [`RATE`] and knows how many of them have been heard, which
//!   is the clock that video follows.
//! * [`Convert`] — any sample rate and channel count into that format, at
//!   any speed without changing the pitch
//!
//! Without a device (or with `CELLSURF_AUDIO=off`) sound goes nowhere, at
//! the right speed.

mod convert;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod mac;

pub use convert::Convert;

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

/// Frames per second of everything that is played.
pub const RATE: u32 = 48_000;
/// Samples in a frame: left and right.
pub const CHANNELS: usize = 2;
/// Most frames a voice holds before they are played: half a second.
pub const ROOM: usize = RATE as usize / 2;

/// Frames mixed at a time: 10 ms.
const PERIOD: usize = RATE as usize / 100;
/// How far ahead of the speakers a device is kept.
const AHEAD: Duration = Duration::from_millis(50);
/// How long the device stays open with nothing to play.
const LINGER: Duration = Duration::from_secs(2);

/// Somewhere to play sound.
pub trait Sink {
    /// Play stereo samples, waiting until there is room for them.
    fn write(&mut self, pcm: &[f32]) -> io::Result<()>;
    /// Frames written but not heard yet.
    fn delay(&mut self) -> usize;
}

/// Keeps time like a device would, silently.
struct Silent {
    start: Instant,
    written: u64,
}

impl Silent {
    fn new() -> Silent {
        Silent {
            start: Instant::now(),
            written: 0,
        }
    }
}

impl Sink for Silent {
    fn write(&mut self, pcm: &[f32]) -> io::Result<()> {
        let ahead = self.delay();
        if ahead == 0 {
            // late, or the first write
            *self = Silent::new();
        } else if let Some(wait) = time(ahead as u64).checked_sub(AHEAD) {
            std::thread::sleep(wait);
        }
        self.written += (pcm.len() / CHANNELS) as u64;
        Ok(())
    }
    fn delay(&mut self) -> usize {
        self.written.saturating_sub(frames(self.start.elapsed())) as usize
    }
}

/// How long `n` frames take.
fn time(n: u64) -> Duration {
    Duration::from_nanos(n * 1_000_000_000 / RATE as u64)
}

fn frames(d: Duration) -> u64 {
    (d.as_secs_f64() * RATE as f64) as u64
}

/// How this process opens the speakers, if not by itself.
static ELSEWHERE: OnceLock<fn() -> Option<Box<dyn Sink>>> = OnceLock::new();

/// Play sound with what `open` gives instead of this computer's device. Only
/// the first call counts.
pub fn play_elsewhere(open: fn() -> Option<Box<dyn Sink>>) {
    let _ = ELSEWHERE.set(open);
}

/// The speakers, or silence that takes as long.
pub fn open_device() -> Box<dyn Sink> {
    if let Some(open) = ELSEWHERE.get() {
        return open().unwrap_or_else(|| Box::new(Silent::new()));
    }
    let off = std::env::var("CELLSURF_AUDIO").is_ok_and(|v| v == "off");
    #[cfg(target_os = "linux")]
    if !off {
        if let Some(s) = linux::open() {
            return s;
        }
    }
    #[cfg(target_os = "macos")]
    if !off {
        if let Some(s) = mac::open() {
            return s;
        }
    }
    let _ = off;
    Box::new(Silent::new())
}

/// What a voice shares with the mixer.
struct State {
    queue: VecDeque<f32>,
    playing: bool,
    volume: f32,
    /// Frames taken from the queue since the last `clear`.
    taken: u64,
    /// When the last of them were taken, and how many frames were ahead of
    /// the end of them then.
    mark: Option<(Instant, u64)>,
    /// The largest answer `heard` gave: a device may revise its delay, but
    /// time must not go back.
    heard: u64,
    taps: Vec<Weak<Mutex<VecDeque<f32>>>>,
}

/// Seconds of sound a [`Tap`] keeps for who doesn't come to take it.
const TAP_SECONDS: usize = 4;

/// Gets a copy of the sound of a voice while it is played, before the
/// volume, for a recording.
#[derive(Clone, Default)]
pub struct Tap(Arc<Mutex<VecDeque<f32>>>);

impl Tap {
    /// The stereo samples since the last time.
    pub fn take(&self) -> Vec<f32> {
        lock(&self.0).drain(..).collect()
    }

    /// Is there another clone?
    pub fn is_shared(&self) -> bool {
        Arc::strong_count(&self.0) > 1
    }

    fn put(&self, pcm: impl Iterator<Item = f32>) {
        let mut q = lock(&self.0);
        q.extend(pcm);
        let over = q
            .len()
            .saturating_sub(TAP_SECONDS * RATE as usize * CHANNELS);
        q.drain(..over);
    }
}

/// One source of sound.
pub struct Voice {
    state: Arc<Mutex<State>>,
    mixer: Arc<Shared>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Voice {
    /// Queue stereo samples; returns how many frames fitted.
    pub fn push(&self, pcm: &[f32]) -> usize {
        let mut s = lock(&self.state);
        let room = ROOM.saturating_sub(s.queue.len() / CHANNELS);
        let n = room.min(pcm.len() / CHANNELS);
        s.queue.extend(&pcm[..n * CHANNELS]);
        n
    }

    /// Frames that can be queued now.
    pub fn room(&self) -> usize {
        ROOM.saturating_sub(self.queued())
    }

    /// Frames waiting to be played.
    pub fn queued(&self) -> usize {
        lock(&self.state).queue.len() / CHANNELS
    }

    pub fn set_playing(&self, on: bool) {
        lock(&self.state).playing = on;
        if on {
            // taking the lock orders this with the mixer going to sleep
            drop(lock(&self.mixer.voices));
            self.mixer.wake.notify_all();
        }
    }

    /// 0 is silent, 1 is as recorded.
    pub fn set_volume(&self, volume: f32) {
        lock(&self.state).volume = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
    }

    /// Copy what is played from now on to `tap`, as long as somebody
    /// has that.
    pub fn add_tap(&self, tap: &Tap) {
        lock(&self.state).taps.push(Arc::downgrade(&tap.0));
    }

    /// Forget what is queued and start counting again.
    pub fn clear(&self) {
        let mut s = lock(&self.state);
        s.queue.clear();
        s.taken = 0;
        s.mark = None;
        s.heard = 0;
    }

    /// How many frames have been heard since the start or `clear`.
    pub fn heard(&self) -> u64 {
        let mut s = lock(&self.state);
        let ahead = s
            .mark
            .map_or(0, |(at, ahead)| ahead.saturating_sub(frames(at.elapsed())));
        s.heard = s.heard.max(s.taken.saturating_sub(ahead));
        s.heard
    }
}

struct Shared {
    voices: Mutex<Vec<Weak<Mutex<State>>>>,
    wake: Condvar,
}

impl Shared {
    /// Add up the next `out` samples; false if no voice is playing.
    fn mix(&self, out: &mut [f32], ahead: usize, now: Instant) -> bool {
        out.fill(0.0);
        let mut any = false;
        lock(&self.voices).retain(|v| {
            let Some(v) = v.upgrade() else {
                return false;
            };
            let mut s = lock(&v);
            if s.playing {
                any = true;
                let n = s.queue.len().min(out.len());
                let volume = s.volume;
                let s = &mut *s;
                s.taps.retain(|t| {
                    let tap = t.upgrade().map(Tap);
                    tap.map(|t| t.put(s.queue.iter().take(n).copied()))
                        .is_some()
                });
                for (o, v) in out.iter_mut().zip(s.queue.drain(..n)) {
                    *o += v * volume;
                }
                if n > 0 {
                    s.taken += (n / CHANNELS) as u64;
                    s.mark = Some((now, (ahead + n / CHANNELS) as u64));
                }
            }
            true
        });
        for o in out {
            *o = if o.is_finite() {
                o.clamp(-1.0, 1.0)
            } else {
                0.0
            };
        }
        any
    }

    fn any_playing(voices: &[Weak<Mutex<State>>]) -> bool {
        voices
            .iter()
            .any(|v| v.upgrade().is_some_and(|v| lock(&v).playing))
    }

    /// The mixer's thread.
    fn run(&self) {
        let mut buf = [0f32; PERIOD * CHANNELS];
        loop {
            let mut voices = lock(&self.voices);
            while !Self::any_playing(&voices) {
                voices = self
                    .wake
                    .wait(voices)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            drop(voices);
            let mut sink = open_device();
            let mut quiet = Instant::now();
            loop {
                let ahead = sink.delay();
                if self.mix(&mut buf, ahead, Instant::now()) {
                    quiet = Instant::now();
                } else if quiet.elapsed() > LINGER {
                    break;
                }
                if sink.write(&buf).is_err() {
                    // unplugged, say: go on without sound until the next
                    // time something plays
                    sink = Box::new(Silent::new());
                }
            }
        }
    }
}

/// Plays voices together. Clones are the same mixer.
#[derive(Clone)]
pub struct Mixer {
    shared: Arc<Shared>,
}

impl Mixer {
    /// A mixer without a device: [`Mixer::advance`] moves its time.
    pub fn manual() -> Mixer {
        Mixer {
            shared: Arc::new(Shared {
                voices: Mutex::new(Vec::new()),
                wake: Condvar::new(),
            }),
        }
    }

    /// The process's mixer. Its thread starts with the first use and sleeps
    /// while nothing plays.
    pub fn global() -> &'static Mixer {
        static MIXER: OnceLock<Mixer> = OnceLock::new();
        MIXER.get_or_init(|| {
            let m = Mixer::manual();
            let shared = m.shared.clone();
            let thread = std::thread::Builder::new().name("audio".into());
            // without a thread voices never advance; nothing better to do
            let _ = thread.spawn(move || shared.run());
            m
        })
    }

    /// A new voice: paused, at full volume.
    pub fn voice(&self) -> Voice {
        let state = Arc::new(Mutex::new(State {
            queue: VecDeque::new(),
            playing: false,
            volume: 1.0,
            taken: 0,
            mark: None,
            heard: 0,
            taps: Vec::new(),
        }));
        lock(&self.shared.voices).push(Arc::downgrade(&state));
        Voice {
            state,
            mixer: self.shared.clone(),
        }
    }

    /// Play `frames` at once and return them, for tests.
    pub fn advance(&self, frames: usize) -> Vec<f32> {
        let mut out = vec![0.0; frames * CHANNELS];
        self.shared.mix(&mut out, 0, Instant::now());
        for v in lock(&self.shared.voices).iter() {
            if let Some(v) = v.upgrade() {
                lock(&v).mark = None;
            }
        }
        out
    }
}
