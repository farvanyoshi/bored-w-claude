//! # cs-player — plays one media file
//!
//! A [`Player`] has two threads: one downloads the file ([`Loader`]), one
//! decodes a little ahead of what is played. Whoever owns it calls
//! [`Player::tick`] to learn the time and the picture to show, and is woken
//! through [`Options::wake`] when something happened in between.
//!
//! Time follows the sound: it is what the listener has heard. A video
//! without sound, or with the sound off, follows [`Options::clock`], and
//! its sound isn't decoded.

mod feed;
mod pixels;
mod source;
mod worker;

pub use feed::{Feed, Refused};
pub use pixels::Picture;
pub use source::{Loader, Opened, Stream};

use cs_audio::{Mixer, Tap, Voice, RATE};
use cs_media::demux::{self, Demuxer};
use source::{Download, Input};
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Run `f`; a panic, from a bug that some file reaches, becomes an error.
pub fn contained<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    CONTAINED.with(|c| c.set(true));
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|p| {
        let why = p.downcast_ref::<String>().map(String::as_str);
        let why = why.or(p.downcast_ref::<&str>().copied());
        format!("internal error: {}", why.unwrap_or("unknown"))
    })
}

thread_local! {
    static CONTAINED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Is `f` of [`contained`] running on this thread? Its panics end only one
/// player or recording.
pub fn in_player() -> bool {
    CONTAINED.with(|c| c.get())
}

/// Microseconds.
type Us = i64;

fn us(seconds: f64) -> Us {
    (seconds.clamp(0.0, 1e9) * 1e6) as Us
}

fn seconds(us: Us) -> f64 {
    us as f64 / 1e6
}

/// What a player needs from outside.
pub struct Options {
    pub mixer: Mixer,
    /// Seconds on a clock that never goes back.
    pub clock: Arc<dyn Fn() -> f64 + Send + Sync>,
    /// Called from the player's threads: [`Player::tick`] has news.
    pub wake: Arc<dyn Fn() + Send + Sync>,
}

/// What the file is.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    /// Seconds, if the file says.
    pub duration: Option<f64>,
    /// Width and height of the picture.
    pub video: Option<(u32, u32)>,
    pub audio: bool,
}

/// Why playing failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The file could not be downloaded.
    Network(String),
    /// It is damaged.
    Decode(String),
    /// It is of a kind we can't play.
    Unsupported(String),
}

/// How things stand.
#[derive(Clone, Debug, Default)]
pub struct State {
    /// Known once the start of the file is there.
    pub info: Option<Info>,
    pub failure: Option<Failure>,
    /// Seconds.
    pub time: f64,
    /// On the way to a new time.
    pub seeking: bool,
    /// There is something to play here.
    pub ready: bool,
    /// Time goes on.
    pub running: bool,
    pub ended: bool,
    /// A new picture to show.
    pub picture: Option<Arc<Picture>>,
    /// Seconds until the next picture is due, or the end.
    pub next: Option<f64>,
}

/// Sound that has to be there before playing (re)starts, in frames.
const PREROLL: usize = RATE as usize / 8;

#[derive(Default)]
struct Inner {
    // what the owner wants
    quit: bool,
    /// Continue at this time.
    go: Option<Us>,
    playing: bool,
    audible: bool,
    /// The sound is recorded, whatever the volume.
    tapped: bool,
    pictures: bool,
    speed: f64,
    /// How large the picture is on the screen; `None`: keep its own size.
    target: Option<(u32, u32)>,

    // what the worker found out
    info: Option<Info>,
    failure: Option<Failure>,
    /// The time where the current run started.
    base: Us,
    /// Whether it follows the sound.
    sound: bool,
    /// Frames of sound handed to the voice since `base`.
    pushed: u64,
    sound_done: bool,
    video_done: bool,
    shots: VecDeque<Shot>,
    /// When the last picture ends.
    video_end: Us,

    // the clock
    /// Playable since the last `go`.
    settled: bool,
    running: bool,
    /// Without sound: since when time goes on from `base`.
    since: f64,
    ended: bool,
}

/// How far decoding may fall behind a silent video's clock before the
/// clock runs on, µs.
const BEHIND: Us = 200_000;

/// A picture and its time.
struct Shot {
    at: Us,
    picture: Arc<Picture>,
    shown: bool,
}

struct Shared {
    inner: Mutex<Inner>,
    /// The worker has something to do.
    work: Condvar,
    voice: Voice,
    options: Options,
    /// To tell a file that isn't there yet from a slow decoder.
    input: Arc<dyn Input>,
}

impl Shared {
    /// The time now, µs.
    fn time(&self, s: &Inner) -> Us {
        if let Some(t) = s.go {
            return t;
        }
        if s.sound {
            let heard = self.voice.heard() as f64 / RATE as f64;
            return s.base + (heard * s.speed * 1e6) as Us;
        }
        let now = if s.running {
            ((self.options.clock)() - s.since).max(0.0)
        } else {
            0.0
        };
        let t = s.base + (now * s.speed * 1e6) as Us;
        if !s.pictures {
            return t.min(self.end(s).unwrap_or(Us::MAX));
        }
        // never past what is decoded
        let last = s.shots.back().map_or(s.base, |l| l.at);
        t.min(if s.video_done {
            s.video_end.max(s.base)
        } else {
            last.max(s.base)
        })
    }

    /// When this run is over, if that is known.
    fn end(&self, s: &Inner) -> Option<Us> {
        let duration = s.info.as_ref().and_then(|i| i.duration);
        if s.sound && s.sound_done {
            Some(s.base + (s.pushed as f64 / RATE as f64 * s.speed * 1e6) as Us)
        } else if s.sound {
            None
        } else if s.video_done {
            Some(s.video_end)
        } else if !s.pictures {
            duration.map(us)
        } else {
            None
        }
    }

    /// Start or stop the clock, as there is something to play or not.
    fn update(&self, s: &mut Inner) {
        let t = self.time(s);
        let has_video = s.pictures && s.info.as_ref().is_some_and(|i| i.video.is_some());
        let sound = !s.sound || {
            let queued = self.voice.queued();
            s.sound_done || queued >= if s.running { 1 } else { PREROLL }
        };
        let picture = !has_video
            || s.video_done
            || match s.shots.back() {
                // sound doesn't wait for late pictures; without it time
                // goes as fast as they are decoded, and only data that
                // hasn't arrived is waited for
                _ if s.running && (s.sound || !self.input.is_waiting()) => true,
                Some(last) => s.sound || last.at > t,
                None => false,
            };
        let ready = s.info.is_some() && s.failure.is_none() && s.go.is_none() && sound && picture;
        s.settled |= ready;
        s.ended = s.settled
            && ready
            && if s.sound {
                s.sound_done && self.voice.queued() == 0 && self.voice.heard() >= s.pushed
            } else {
                self.end(s).is_some_and(|e| t >= e)
            };
        let run = s.playing && ready && !s.ended;
        if run != s.running {
            if !s.sound {
                let now = (self.options.clock)();
                if s.running {
                    // (not further than the pictures went)
                    s.base = t;
                }
                s.since = now;
            }
            s.running = run;
            self.voice.set_playing(run && s.sound);
        }
        // decoding can't keep up: the clock waits where it is, and doesn't
        // race ahead later. (Far behind is another matter: pictures that
        // nobody looked at are being caught up with.)
        let decoding = run && has_video && !s.sound && !s.video_done;
        if let Some(last) = s.shots.back().filter(|_| decoding) {
            let now = (self.options.clock)();
            let ahead = s.base + ((now - s.since) * s.speed * 1e6) as Us - last.at;
            if ahead > 0 && ahead < BEHIND {
                s.base = last.at.max(s.base);
                s.since = now;
            }
        }
    }

    fn wake(&self) {
        (self.options.wake)();
    }
}

/// Plays one file.
pub struct Player {
    shared: Arc<Shared>,
    input: Arc<dyn Input>,
}

impl Player {
    /// Start loading a file: paused at 0, audible, at normal speed.
    pub fn new(loader: Box<dyn Loader>, options: Options) -> Player {
        let d = Download::start(loader);
        Player::start(d.clone(), options, move || {
            demux::open(Box::new(source::Reading(d.clone())))
        })
    }

    /// Play what a page hands over.
    pub fn of_feed(feed: Arc<Feed>, options: Options) -> Player {
        let link = Arc::new(feed::Link::new(feed));
        Player::start(link.clone(), options, move || {
            Ok(Box::new(feed::Reading::open(link.clone())?))
        })
    }

    fn start(
        input: Arc<dyn Input>,
        options: Options,
        open: impl FnMut() -> cs_media::Result<Box<dyn Demuxer>> + Send + 'static,
    ) -> Player {
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner {
                go: Some(0),
                audible: true,
                pictures: true,
                speed: 1.0,
                ..Inner::default()
            }),
            work: Condvar::new(),
            voice: options.mixer.voice(),
            options,
            input: input.clone(),
        });
        let (s, d) = (shared.clone(), input.clone());
        let thread = std::thread::Builder::new()
            .name("media-decode".into())
            .stack_size(4 << 20);
        let r = thread.spawn(move || {
            let r = contained(|| worker::run(&s, &*d, open));
            let failure = match r {
                Ok(Ok(())) => return,
                Ok(Err(f)) => f,
                Err(why) => Failure::Decode(why),
            };
            let mut i = lock(&s.inner);
            i.failure = Some(failure);
            s.update(&mut i);
            drop(i);
            d.quit();
            s.wake();
        });
        if let Err(e) = r {
            lock(&shared.inner).failure = Some(Failure::Decode(e.to_string()));
        }
        Player { shared, input }
    }

    fn change<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> R {
        let mut s = lock(&self.shared.inner);
        let r = f(&mut s);
        self.shared.update(&mut s);
        if s.go.is_some() && s.info.is_some() {
            // (with the lock: the worker takes it back when it sees `go`)
            self.input.interrupt(true);
        }
        drop(s);
        self.shared.work.notify_all();
        r
    }

    pub fn set_playing(&self, on: bool) {
        self.change(|s| s.playing = on);
        self.input.set_playing(on);
    }

    /// Go to a time, in seconds.
    pub fn seek(&self, to: f64) {
        self.change(|s| s.go = Some(us(to)));
    }

    /// Continue where we are with other settings.
    fn restart(&self, s: &mut Inner) {
        if s.go.is_none() {
            s.go = Some(self.shared.time(s));
        }
    }

    /// 2 is twice as fast. The pitch stays.
    pub fn set_speed(&self, speed: f64) {
        let speed = speed.clamp(0.0625, 16.0);
        self.change(|s| {
            if s.speed != speed {
                self.restart(s);
                s.speed = speed;
            }
        });
    }

    /// 0 to 1. At 0 the sound of a video isn't decoded.
    pub fn set_volume(&self, volume: f64) {
        self.shared.voice.set_volume(volume as f32);
        self.set_audible(volume > 0.0, false);
    }

    /// Copy the sound to `tap`, for a recording. From now on it is decoded
    /// at volume 0, too.
    pub fn add_tap(&self, tap: &Tap) {
        self.shared.voice.add_tap(tap);
        self.set_audible(true, true);
    }

    fn set_audible(&self, audible: bool, tapped: bool) {
        self.change(|s| {
            s.tapped |= tapped;
            let audible = audible || s.tapped;
            if s.audible != audible {
                let info = s.info.as_ref();
                if info.is_none_or(|i| i.audio && i.video.is_some()) {
                    self.restart(s);
                }
                s.audible = audible;
            }
        });
    }

    /// Whether anybody sees the pictures. If not, only sound is decoded.
    pub fn set_pictures(&self, on: bool) {
        self.change(|s| {
            if s.pictures != on {
                if on && (!s.sound || s.sound_done) {
                    self.restart(s);
                }
                s.pictures = on;
            }
        });
    }

    /// The size of the picture on the screen, in pixels: larger ones are
    /// made smaller while they are decoded. `None` keeps their size.
    pub fn set_target(&self, size: Option<(u32, u32)>) {
        lock(&self.shared.inner).target = size;
    }

    /// The parts of the file that have arrived, in seconds.
    pub fn buffered(&self) -> Vec<(f64, f64)> {
        let s = lock(&self.shared.inner);
        let duration = s.info.as_ref().and_then(|i| i.duration);
        drop(s);
        self.input.buffered(duration)
    }

    /// Is the player waiting for the network?
    pub fn is_loading(&self) -> bool {
        self.input.is_waiting()
    }

    /// The time now, in seconds.
    pub fn time(&self) -> f64 {
        let s = lock(&self.shared.inner);
        let t = seconds(self.shared.time(&s));
        match s.info.as_ref().and_then(|i| i.duration) {
            Some(d) if s.ended => d,
            Some(d) => t.min(d),
            None => t,
        }
    }

    /// Has it played to the end?
    pub fn is_over(&self) -> bool {
        lock(&self.shared.inner).ended
    }

    /// Bring everything up to the present.
    pub fn tick(&self) -> State {
        let sh = &self.shared;
        let length = self.input.duration();
        let mut s = lock(&sh.inner);
        if let (Some(i), Some(d)) = (&mut s.info, length) {
            i.duration = d;
        }
        sh.update(&mut s);
        let t = sh.time(&s);
        let mut picture = None;
        let mut more = false;
        // (on the way to a new time the old picture stays)
        while s.go.is_none() && s.shots.len() > 1 && s.shots[1].at <= t {
            s.shots.pop_front();
            more = true;
        }
        if let Some(shot) = s.shots.front_mut() {
            // (the first after a seek may be a little later than asked)
            if !shot.shown {
                shot.shown = true;
                picture = Some(shot.picture.clone());
            }
        }
        let next = s
            .shots
            .get(1)
            .map(|n| n.at)
            .or(sh.end(&s))
            .filter(|_| s.running)
            .map(|at| (seconds(at - t) / s.speed).max(0.0));
        let duration = s.info.as_ref().and_then(|i| i.duration);
        let state = State {
            info: s.info.clone(),
            failure: s.failure.clone(),
            time: match duration {
                Some(d) if s.ended => d,
                Some(d) => seconds(t).min(d),
                None => seconds(t),
            },
            seeking: s.go.is_some() || !s.settled,
            ready: s.settled && (s.running || !s.playing || s.ended),
            running: s.running,
            ended: s.ended,
            picture,
            next,
        };
        drop(s);
        if more {
            sh.work.notify_all();
        }
        state
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        lock(&self.shared.inner).quit = true;
        self.shared.voice.set_playing(false);
        self.input.quit();
        self.shared.work.notify_all();
    }
}
