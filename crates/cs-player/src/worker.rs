//! The decoding thread.

use crate::pixels::convert;
use crate::source::Input;
use crate::{lock, seconds, Failure, Info, Inner, Shared, Shot, Us};
use cs_audio::{Convert, RATE};
use cs_media::audio::Stream;
use cs_media::demux::Demuxer;
use cs_media::video::{self, Decoder, Frame};
use cs_media::{Error, Kind, Packet};
use std::collections::VecDeque;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

/// Sound decoded ahead, in frames; below `SOON` it goes before pictures.
const SOUND_AHEAD: usize = RATE as usize * 2 / 5;
const SOON: usize = RATE as usize / 5;
/// Pictures decoded ahead while playing, and while not.
const SHOTS: usize = 6;
const SHOTS_IDLE: usize = 2;
/// Bytes of packets of one track kept while looking for the other's.
const MAX_WAITING: usize = 32 << 20;
/// Pictures dropped in a row to catch up.
const MAX_DROPPED: u32 = 12;
/// Damaged packets in a row that are skipped.
const MAX_DAMAGED: u32 = 200;
/// The longest gap that is filled with silence, in seconds.
const MAX_GAP: i64 = 30;

fn failure(e: Error) -> Failure {
    match e {
        Error::Io(e) => Failure::Network(e),
        e => Failure::Decode(e.to_string()),
    }
}

/// One track's packets that were read but not decoded yet.
#[derive(Default)]
struct Waiting {
    packets: VecDeque<Packet>,
    bytes: usize,
}

impl Waiting {
    fn push(&mut self, p: Packet) {
        self.bytes += p.data.len();
        self.packets.push_back(p);
    }
    fn pop(&mut self) -> Option<Packet> {
        let p = self.packets.pop_front()?;
        self.bytes -= p.data.len();
        Some(p)
    }
}

struct Sound {
    track: usize,
    stream: Stream,
    convert: Convert,
    waiting: Waiting,
    /// The frame (at the track's rate) that comes next.
    next: i64,
    /// Converted samples the voice had no room for.
    left: Vec<f32>,
    damaged: u32,
}

struct Video {
    track: usize,
    decoder: Box<dyn Decoder>,
    waiting: Waiting,
    /// The newest picture that is not after the start of the run: shown
    /// when a later one proves that no better one comes.
    held: Option<(Us, Arc<Frame>)>,
    /// The last picture's time, and the time between two.
    last: Us,
    gap: Us,
    dropped: u32,
    damaged: u32,
    /// Skip packets until a key frame (they were skipped before it).
    need_key: bool,
}

struct Worker<'a> {
    shared: &'a Shared,
    file: Box<dyn Demuxer>,
    sound: Option<Sound>,
    video: Option<Video>,
    end_of_file: bool,
    /// Settings of this run, fixed when it starts.
    use_sound: bool,
    start: Us,
    /// Nothing was read yet: the file is at its start.
    fresh: bool,
}

/// What to do next.
enum Job {
    Go(Us),
    Sound,
    Silence,
    Picture,
}

pub(crate) fn run(
    shared: &Shared,
    input: &dyn Input,
    mut open: impl FnMut() -> cs_media::Result<Box<dyn Demuxer>>,
) -> Result<(), Failure> {
    let file = loop {
        match open() {
            Err(Error::Interrupted) => {
                if lock(&shared.inner).quit {
                    return Ok(());
                }
                input.interrupt(false);
            }
            Ok(file) => break file,
            // whatever it is, nothing of it can be played
            Err(e @ Error::Io(_)) => return Err(failure(e)),
            Err(e) => return Err(Failure::Unsupported(e.to_string())),
        }
    };
    // Sound that goes on after the end is padding. (A feed's end can move.)
    let end = match input.duration() {
        Some(_) => None,
        None => file.duration_us(),
    };
    let mut unsupported = None;
    let (mut sound, mut video, mut size) = (None, None, None);
    for (i, t) in file.tracks().iter().enumerate() {
        match t.kind {
            Kind::Audio { rate, channels } if sound.is_none() => match Stream::new(t, end) {
                Ok(stream) => {
                    sound = Some(Sound {
                        track: i,
                        stream,
                        convert: Convert::new(rate, channels as usize),
                        waiting: Waiting::default(),
                        next: 0,
                        left: Vec::new(),
                        damaged: 0,
                    })
                }
                Err(e) => unsupported = unsupported.or(Some(e)),
            },
            Kind::Video { width, height } if video.is_none() => match video::open(t) {
                Ok(decoder) => {
                    size = Some((width, height));
                    video = Some(Video {
                        track: i,
                        decoder,
                        waiting: Waiting::default(),
                        held: None,
                        last: 0,
                        gap: 40_000,
                        dropped: 0,
                        damaged: 0,
                        need_key: false,
                    })
                }
                Err(e) => unsupported = Some(e),
            },
            _ => {}
        }
    }
    if sound.is_none() && video.is_none() {
        let e = unsupported.unwrap_or(Error::Invalid("no sound or video in the file"));
        return Err(Failure::Unsupported(e.to_string()));
    }
    let info = Info {
        duration: file.duration_us().map(seconds),
        video: size,
        audio: sound.is_some(),
    };
    let mut w = Worker {
        shared,
        file,
        sound,
        video,
        end_of_file: false,
        use_sound: false,
        start: 0,
        fresh: true,
    };
    lock(&shared.inner).info = Some(info);
    shared.wake();
    loop {
        let Some(job) = w.next_job(input) else {
            return Ok(());
        };
        let r = match job {
            Job::Go(t) => w.go(t, input),
            Job::Sound => w.decode_sound(),
            Job::Silence => {
                w.push_silence();
                Ok(())
            }
            Job::Picture => w.decode_picture(),
        };
        match r {
            // `go` or `quit` is set
            Ok(()) | Err(Error::Interrupted) => {}
            Err(e) => return Err(failure(e)),
        }
        w.tell();
    }
}

impl Worker<'_> {
    /// Wait for something to do; `None` to quit.
    fn next_job(&mut self, input: &dyn Input) -> Option<Job> {
        let voice = &self.shared.voice;
        let mut s = lock(&self.shared.inner);
        loop {
            if s.quit {
                return None;
            }
            if let Some(t) = s.go {
                input.interrupt(false);
                return Some(Job::Go(t));
            }
            let queued = voice.queued();
            let sound = self.use_sound && !s.sound_done && queued < SOUND_AHEAD;
            let shots = if s.playing { SHOTS } else { SHOTS_IDLE };
            let picture =
                s.pictures && self.video.is_some() && !s.video_done && s.shots.len() < shots;
            let over = self.sound_ended();
            if sound && !over && (queued < SOON || !picture) {
                return Some(Job::Sound);
            }
            if picture {
                return Some(Job::Picture);
            }
            if sound {
                return Some(Job::Silence);
            }
            // the voice empties without telling anybody
            let more = self.use_sound && !s.sound_done && s.playing;
            s = if more {
                let wait = Duration::from_millis(40);
                let r = self.shared.work.wait_timeout(s, wait);
                r.unwrap_or_else(PoisonError::into_inner).0
            } else {
                let r = self.shared.work.wait(s);
                r.unwrap_or_else(PoisonError::into_inner)
            };
        }
    }

    fn sound_ended(&self) -> bool {
        let left = |s: &Sound| s.left.is_empty() && s.waiting.packets.is_empty();
        self.end_of_file && self.sound.as_ref().is_none_or(left)
    }

    /// Bring the clock up to date; wake the owner if something changed.
    fn tell(&self) {
        let mut s = lock(&self.shared.inner);
        let before = (s.settled, s.running, s.ended);
        self.shared.update(&mut s);
        let news = before != (s.settled, s.running, s.ended) || s.shots.iter().any(|s| !s.shown);
        // more than one picture ahead needs no telling
        let news = news && s.shots.len() < 3;
        drop(s);
        if news {
            self.shared.wake();
        }
    }

    /// Start a new run at `t`.
    fn go(&mut self, t: Us, input: &dyn Input) -> cs_media::Result<()> {
        if !(self.fresh && t == 0) {
            self.file.seek(t)?;
        }
        self.end_of_file = false;
        self.start = t;
        let mut s = lock(&self.shared.inner);
        if s.go != Some(t) {
            // another one came meanwhile
            return Ok(());
        }
        // (the same one may have come again)
        input.interrupt(false);
        self.use_sound = self.sound.is_some() && (s.audible || self.video.is_none());
        if let Some(a) = &mut self.sound {
            a.stream.reset();
            a.convert.reset();
            a.convert.set_speed(s.speed);
            a.waiting = Waiting::default();
            a.left.clear();
            a.next = frames(t, a.stream.rate);
        }
        if let Some(v) = &mut self.video {
            v.decoder.reset();
            v.waiting = Waiting::default();
            v.held = None;
            v.need_key = false;
            v.last = t;
        }
        // (the clock stops first: it belongs to the old run)
        s.running = false;
        self.shared.voice.set_playing(false);
        self.shared.voice.clear();
        *s = Inner {
            go: None,
            base: t,
            sound: self.use_sound,
            pushed: 0,
            sound_done: !self.use_sound,
            video_done: self.video.is_none(),
            shots: VecDeque::new(),
            video_end: t,
            settled: false,
            ended: false,
            ..std::mem::take(&mut *s)
        };
        Ok(())
    }

    /// The next packet of a track.
    fn packet(&mut self, sound: bool) -> cs_media::Result<Option<Packet>> {
        loop {
            let waiting = match (&mut self.sound, &mut self.video) {
                (Some(a), _) if sound => &mut a.waiting,
                (_, Some(v)) if !sound => &mut v.waiting,
                _ => return Ok(None),
            };
            if let Some(p) = waiting.pop() {
                return Ok(Some(p));
            }
            if self.end_of_file {
                return Ok(None);
            }
            self.fresh = false;
            let p = match self.file.next() {
                Ok(Some(p)) => p,
                Err(e @ (Error::Interrupted | Error::Io(_))) => return Err(e),
                // the rest of a damaged file is as good as not there
                Ok(None) | Err(_) => {
                    self.end_of_file = true;
                    continue;
                }
            };
            match (&mut self.sound, &mut self.video) {
                (Some(a), _) if a.track == p.track => {
                    if self.use_sound && a.waiting.bytes < MAX_WAITING {
                        a.waiting.push(p);
                    }
                }
                (_, Some(v)) if v.track == p.track => {
                    // while nobody looks, keep what it takes to go on: the
                    // packets from the last key frame
                    let drop = p.key && !lock(&self.shared.inner).pictures;
                    if drop || v.waiting.bytes > MAX_WAITING {
                        v.waiting = Waiting::default();
                        v.need_key = true;
                    }
                    if p.key || !v.need_key {
                        v.need_key = false;
                        v.waiting.push(p);
                    }
                }
                _ => {}
            }
        }
    }

    // ------------------------------------------------------------ sound

    fn decode_sound(&mut self) -> cs_media::Result<()> {
        if self.sound.as_ref().is_some_and(|a| !a.left.is_empty()) {
            self.push_sound(Vec::new());
            return Ok(());
        }
        let p = self.packet(true)?;
        let Some(a) = &mut self.sound else {
            return Ok(());
        };
        let Some(p) = p else {
            return Ok(()); // the end: `sound_ended`
        };
        let mut pcm = Vec::new();
        let at = match a.stream.decode(&p, &mut pcm) {
            Ok(at) => {
                a.damaged = 0;
                at
            }
            Err(e) => {
                a.damaged += 1;
                if a.damaged > MAX_DAMAGED {
                    return Err(e);
                }
                return Ok(());
            }
        };
        let (rate, channels) = (a.stream.rate as i64, a.stream.channels);
        let n = (pcm.len() / channels) as i64;
        if n == 0 {
            return Ok(());
        }
        // samples before where we start, or that overlap the last ones
        let early = (a.next - at).clamp(0, n);
        // a hole (WebM's times are rounded to milliseconds)
        let hole = at - a.next;
        let mut out = Vec::new();
        if hole > rate / 25 {
            let silence = vec![0.0; hole.min(MAX_GAP * rate) as usize * channels];
            a.convert.process(&silence, &mut out);
        }
        a.convert
            .process(&pcm[early as usize * channels..], &mut out);
        if at + n > a.next {
            a.next = at + n;
        }
        self.push_sound(out);
        Ok(())
    }

    /// Hand samples to the voice, after those it had no room for.
    fn push_sound(&mut self, new: Vec<f32>) {
        let Some(a) = &mut self.sound else { return };
        a.left.extend(new);
        let mut s = lock(&self.shared.inner);
        if s.go.is_none() {
            let n = self.shared.voice.push(&a.left);
            s.pushed += n as u64;
            a.left.drain(..n * cs_audio::CHANNELS);
        }
    }

    /// The sound is over: nothing more, or silence while the video goes on.
    fn push_silence(&mut self) {
        let mut s = lock(&self.shared.inner);
        let pushed = (s.pushed as f64 / RATE as f64 * s.speed * 1e6) as Us;
        let end = match &self.video {
            None => 0,
            Some(_) if s.video_done => s.video_end,
            Some(_) if s.pictures => Us::MAX,
            // nobody looks, so nobody knows
            Some(_) => self.file.duration_us().unwrap_or(0),
        };
        let left = end.saturating_sub(s.base + pushed);
        let left = (seconds(left) / s.speed * RATE as f64) as usize;
        if left > 0 {
            let silence = [0.0; RATE as usize / 10];
            let n = left.saturating_mul(cs_audio::CHANNELS).min(silence.len());
            let n = self.shared.voice.push(&silence[..n]);
            s.pushed += n as u64;
        } else {
            s.sound_done = true;
        }
    }

    // ------------------------------------------------------------ pictures

    fn decode_picture(&mut self) -> cs_media::Result<()> {
        let p = self.packet(false)?;
        let start = self.start;
        let Some(v) = &mut self.video else {
            return Ok(());
        };
        let Some(p) = p else {
            let held = v.held.take();
            let end = v.last + v.gap;
            if let Some((at, f)) = held {
                self.show(at, &f);
            }
            let mut s = lock(&self.shared.inner);
            s.video_done = true;
            s.video_end = end;
            return Ok(());
        };
        let mut frames = Vec::new();
        match v.decoder.decode(&p.data, &mut frames) {
            Ok(()) => v.damaged = 0,
            Err(e) => {
                v.damaged += 1;
                if v.damaged > MAX_DAMAGED {
                    return Err(e.into());
                }
            }
        }
        for f in frames {
            let Some(v) = &mut self.video else { break };
            let at = p.pts.unwrap_or(v.last + v.gap);
            if at > v.last && at - v.last < 1_000_000 {
                v.gap = at - v.last;
            }
            v.last = at;
            if at <= start {
                v.held = Some((at, f));
                continue;
            }
            if let Some((at, f)) = v.held.take() {
                self.show(at, &f);
            }
            if self.too_late(at) {
                continue;
            }
            self.show(at, &f);
        }
        Ok(())
    }

    /// Is the picture at `at` not worth showing, because its time is over?
    /// Then the packets up to the last key frame before now go too.
    fn too_late(&mut self, at: Us) -> bool {
        let s = lock(&self.shared.inner);
        let now = if s.running && s.sound {
            self.shared.time(&s)
        } else {
            return false;
        };
        let none_left = s.shots.iter().all(|s| s.shown);
        drop(s);
        let Some(v) = &mut self.video else {
            return false;
        };
        if at + v.gap >= now || !none_left || v.dropped >= MAX_DROPPED {
            v.dropped = 0;
            return false;
        }
        v.dropped += 1;
        if now - at > 1_000_000 {
            let due = |p: &Packet| p.key && p.pts.is_some_and(|t| t <= now);
            if let Some(i) = v.waiting.packets.iter().rposition(due) {
                for _ in 0..i {
                    v.waiting.pop();
                }
                v.decoder.reset();
            }
        }
        true
    }

    fn show(&self, at: Us, f: &Frame) {
        let target = lock(&self.shared.inner).target;
        if cs_mem::would_exceed(f.width * f.height * 4) {
            return;
        }
        let picture = Arc::new(convert(f, target));
        let mut s = lock(&self.shared.inner);
        if s.go.is_none() {
            s.shots.push_back(Shot {
                at,
                picture,
                shown: false,
            });
        }
    }
}

fn frames(t: Us, rate: u32) -> i64 {
    (t as i128 * rate as i128 / 1_000_000) as i64
}
