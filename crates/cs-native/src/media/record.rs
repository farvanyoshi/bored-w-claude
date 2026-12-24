//! `MediaRecorder`: what a canvas or a media element shows, and the sound of
//! a media element, encoded to WebM (VP8 and Opus) on a thread of its own.
//!
//! The page's thread takes a picture when one is due, and only if it is a
//! new one. When the encoder can't keep up, pictures are left out.

use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use cs_audio::{Tap, RATE};
use cs_dom::NodeId;
use cs_media::audio::opus::OpusEncoder;
use cs_media::mux::WebmWriter;
use cs_media::video::{vp8::Vp8Encoder, Frame};
use cs_media::{Codec, Kind, Track};
use cs_paint::Raster;

use crate::page::Page;

/// Recordings a page may have at once.
const MAX_RECORDERS: usize = 8;
/// What a recording may hold before the page takes it.
const MAX_BYTES: usize = 256 << 20;
/// Pictures that wait for the encoder.
const MAX_WAITING: usize = 3;
/// Pictures a second, at most.
const MAX_RATE: f64 = 30.0;
/// A picture that doesn't change is written again after this.
const REPEAT: Duration = Duration::from_secs(1);
/// Silence is filled in when the sound falls behind by this many frames.
const GAP: i64 = RATE as i64 / 10;

/// What to record, and how.
pub(crate) struct Plan {
    /// A canvas or a video.
    pub video: Option<NodeId>,
    /// A media element.
    pub audio: Option<NodeId>,
    /// Pictures a second.
    pub rate: f64,
    pub video_bits: u32,
    pub audio_bits: u32,
}

enum Message {
    /// At a time in microseconds.
    Picture(Arc<Raster>, i64),
    Sound(Vec<f32>),
    /// The page wants what there is; whether that is the end, and when.
    Part(bool, i64),
}

/// What the encoder's thread made.
#[derive(Default)]
struct Output {
    parts: VecDeque<Vec<u8>>,
    waiting: usize,
    failure: Option<String>,
}

type SharedOutput = Arc<Mutex<Output>>;

fn lock(o: &SharedOutput) -> std::sync::MutexGuard<'_, Output> {
    o.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) struct Recorder {
    plan: Plan,
    to: Sender<Message>,
    output: SharedOutput,
    tap: Option<Tap>,
    /// Time recorded before `since`; `since` is `None` during a pause.
    before: Duration,
    since: Option<Instant>,
    next: Instant,
    /// The picture that was sent last, and when.
    last: Option<(Weak<Raster>, Instant)>,
    /// Frames of sound so far.
    sound: i64,
    stopped: bool,
}

/// The recordings of a page.
#[derive(Default)]
pub(crate) struct Recorders {
    list: Vec<(u32, Recorder)>,
    count: u32,
}

impl Recorders {
    pub fn next_due(&self) -> Option<Instant> {
        let on = self.list.iter().filter(|r| r.1.since.is_some());
        on.map(|r| r.1.next).min()
    }

    fn get(&mut self, id: u32) -> Option<&mut Recorder> {
        self.list.iter_mut().find(|r| r.0 == id).map(|r| &mut r.1)
    }

    pub fn pause(&mut self, id: u32, on: bool) {
        let Some(r) = self.get(id).filter(|r| !r.stopped) else {
            return;
        };
        let now = Instant::now();
        if on {
            r.before = r.time(now);
            r.since = None;
        } else if r.since.is_none() {
            r.since = Some(now);
            r.next = now;
            if let Some(t) = &r.tap {
                t.take();
            }
        }
    }

    /// The next part that was asked for, if it is ready, or why there will
    /// be none.
    pub fn take(&mut self, id: u32) -> Result<Option<Vec<u8>>, String> {
        let Some(r) = self.get(id) else {
            return Err("the recording is over".into());
        };
        let mut o = lock(&r.output);
        if let Some(why) = o.failure.take() {
            drop(o);
            self.list.retain(|r| r.0 != id);
            return Err(why);
        }
        let part = o.parts.pop_front();
        let over = r.stopped && part.is_some() && o.parts.is_empty();
        let over = over && Arc::strong_count(&r.output) == 1;
        drop(o);
        if over {
            self.list.retain(|r| r.0 != id);
        }
        Ok(part)
    }
}

impl Recorder {
    fn new(plan: Plan, tap: Option<Tap>) -> Recorder {
        let (to, from) = channel();
        let output = SharedOutput::default();
        let mut writer = Encoding::new(&plan, output.clone());
        let started = std::thread::Builder::new()
            .name("record".into())
            .spawn(move || {
                let failure = match cs_player::contained(|| writer.run(from)) {
                    Ok(Ok(())) => return,
                    Ok(Err(e)) => e.to_string(),
                    Err(why) => why,
                };
                lock(&writer.output).failure = Some(failure);
            });
        if let Err(e) = started {
            lock(&output).failure = Some(e.to_string());
        }
        let now = Instant::now();
        Recorder {
            plan,
            to,
            output,
            tap,
            before: Duration::ZERO,
            since: Some(now),
            next: now,
            last: None,
            sound: 0,
            stopped: false,
        }
    }

    fn time(&self, now: Instant) -> Duration {
        self.before + self.since.map_or(Duration::ZERO, |t| now - t)
    }

    /// (A thread that is gone has left a failure.)
    fn send(&self, m: Message) {
        let _ = self.to.send(m);
    }

    /// Hand over the sound since the last time. `None`: silence.
    fn send_sound(&mut self, now: Instant, pcm: Option<Vec<f32>>) {
        let pcm = pcm.unwrap_or_default();
        let due = (self.time(now).as_secs_f64() * RATE as f64) as i64;
        let missing = due - self.sound - pcm.len() as i64 / 2;
        if missing > GAP {
            self.sound += missing;
            self.send(Message::Sound(vec![0.0; missing as usize * 2]));
        }
        if !pcm.is_empty() {
            self.sound += pcm.len() as i64 / 2;
            self.send(Message::Sound(pcm));
        }
    }
}

impl Page {
    pub(crate) fn record(&mut self, plan: Plan) -> Result<u32, String> {
        if self.media.recorders.list.len() >= MAX_RECORDERS {
            return Err("There are too many recordings.".into());
        }
        let tap = plan.audio.map(|_| Tap::default());
        if let (Some(n), Some(t)) = (plan.audio, &tap) {
            if let Some(e) = self.media_element(n) {
                e.record(t.clone());
            }
        }
        let r = &mut self.media.recorders;
        r.count += 1;
        r.list.push((r.count, Recorder::new(plan, tap)));
        Ok(r.count)
    }

    /// Ask for what was recorded so far, or for the rest.
    pub(crate) fn record_part(&mut self, id: u32, last: bool) {
        self.tick_recorder(id, last);
        let now = Instant::now();
        if let Some(r) = self.media.recorders.get(id).filter(|r| !r.stopped) {
            let at = r.time(now).as_micros() as i64;
            r.send(Message::Part(last, at));
            if last {
                r.stopped = true;
                r.since = None;
                r.tap = None;
            }
        }
    }

    pub(crate) fn tick_recorders(&mut self, now: Instant) {
        let list = &self.media.recorders.list;
        let due = list
            .iter()
            .filter(|r| r.1.since.is_some() && r.1.next <= now);
        for id in due.map(|r| r.0).collect::<Vec<_>>() {
            self.tick_recorder(id, false);
        }
    }

    /// Take a picture and the sound since the last one. With `always`, a
    /// picture that didn't change, too.
    fn tick_recorder(&mut self, id: u32, always: bool) {
        let now = Instant::now();
        let Some(r) = self.media.recorders.get(id) else {
            return;
        };
        if r.since.is_none() {
            return;
        }
        let (video, audio) = (r.plan.video, r.plan.audio);
        let every = 1.0 / r.plan.rate.clamp(0.1, MAX_RATE);
        r.next = (r.next + Duration::from_secs_f64(every)).max(now);
        // what the page may not read isn't recorded
        let picture = video.and_then(|n| {
            if self.doc.is(n, "canvas") {
                return self.canvases.clean_raster(n);
            }
            let (picture, _, tainted) = self.media_picture(n)?;
            (!tainted).then_some(picture)
        });
        let readable = audio.is_some_and(|n| {
            let e = self.media_element(n);
            e.is_some_and(|e| e.is_clean())
        });
        let Some(r) = self.media.recorders.get(id) else {
            return;
        };
        if let Some(t) = r.tap.clone() {
            let pcm = t.take();
            r.send_sound(now, readable.then_some(pcm));
        }
        let Some(picture) = picture else { return };
        let this = Arc::downgrade(&picture);
        let old = r
            .last
            .as_ref()
            .is_some_and(|(last, at)| last.ptr_eq(&this) && now - *at < REPEAT && !always);
        if old {
            return;
        }
        {
            let mut o = lock(&r.output);
            if o.waiting >= MAX_WAITING && !always {
                return;
            }
            o.waiting += 1;
        }
        r.last = Some((this, now));
        r.send(Message::Picture(picture, r.time(now).as_micros() as i64));
    }
}

/// The thread's side.
struct Encoding {
    output: SharedOutput,
    video: Option<Vp8Encoder>,
    audio: Option<OpusEncoder>,
    writer: Option<WebmWriter>,
    /// The last picture, which waits for its length: time, key, data.
    last: Option<(i64, bool, Vec<u8>)>,
    /// Samples that don't fill a packet yet.
    pcm: Vec<f32>,
    packets: i64,
    /// Sound from before the first picture, which says how large it is.
    early: Vec<Vec<u8>>,
}

impl Encoding {
    fn new(plan: &Plan, output: SharedOutput) -> Encoding {
        Encoding {
            output,
            video: plan.video.map(|_| Vp8Encoder::new(plan.video_bits)),
            audio: plan.audio.map(|_| OpusEncoder::new(2, plan.audio_bits)),
            writer: None,
            last: None,
            pcm: Vec::new(),
            packets: 0,
            early: Vec::new(),
        }
    }

    fn run(&mut self, from: Receiver<Message>) -> cs_media::Result<()> {
        if self.video.is_none() {
            self.open(None)?;
        }
        for m in from {
            match m {
                Message::Picture(p, at) => {
                    let done = self.picture(&p, at);
                    drop(p);
                    lock(&self.output).waiting -= 1;
                    done?;
                }
                Message::Sound(pcm) => {
                    self.pcm.extend(pcm);
                    self.sound(false)?;
                }
                Message::Part(last, at) => {
                    if last {
                        self.sound(true)?;
                        self.end_picture(at)?;
                    }
                    let part = match &mut self.writer {
                        Some(w) if !last => w.take(),
                        w => w.take().map_or(Vec::new(), WebmWriter::finish),
                    };
                    lock(&self.output).parts.push_back(part);
                    if last {
                        return Ok(());
                    }
                }
            }
            let waiting = self.writer.as_ref().map_or(0, |w| w.len());
            let waiting = waiting + lock(&self.output).parts.iter().map(Vec::len).sum::<usize>();
            if waiting > MAX_BYTES {
                return Err(cs_media::Error::Io("the recording is too large".into()));
            }
        }
        Ok(())
    }

    /// Begin the file, when the size of the pictures is known.
    fn open(&mut self, size: Option<(u32, u32)>) -> cs_media::Result<()> {
        let track = |kind, codec, extra| Track {
            kind,
            codec,
            extra,
            delay_us: 0,
            preroll_us: 0,
        };
        let mut tracks = Vec::new();
        if let Some((width, height)) = size {
            let kind = Kind::Video { width, height };
            tracks.push(track(kind, Codec::Vp8, Vec::new()));
        }
        if let Some(a) = &self.audio {
            let kind = Kind::Audio {
                rate: RATE,
                channels: 2,
            };
            tracks.push(Track {
                delay_us: DELAY_US,
                preroll_us: 80_000,
                ..track(kind, Codec::Opus, a.head())
            });
        }
        self.writer = Some(WebmWriter::new(&tracks)?);
        for p in std::mem::take(&mut self.early) {
            self.packet(p)?;
        }
        Ok(())
    }

    fn picture(&mut self, p: &Raster, at: i64) -> cs_media::Result<()> {
        if self.writer.is_none() {
            self.open(Some((p.width, p.height)))?;
        }
        let mut long = 1.0 / MAX_RATE;
        if let Some((before, ..)) = &self.last {
            long = (at - before) as f64 / 1e6;
        }
        self.end_picture(at)?;
        let (w, h) = (p.width as usize, p.height as usize);
        let frame = match p.rgba.iter().skip(3).step_by(4).all(|&a| a == 255) {
            true => Frame::from_rgba(w, h, &p.rgba),
            false => Frame::from_rgba(w, h, &on_black(&p.rgba)),
        };
        if let Some(enc) = &mut self.video {
            let e = enc.encode(&frame, long, false)?;
            self.last = Some((at, e.key, e.data));
        }
        Ok(())
    }

    /// Write the last picture, which was shown until `now`.
    fn end_picture(&mut self, now: i64) -> cs_media::Result<()> {
        if let (Some((at, key, data)), Some(w)) = (self.last.take(), &mut self.writer) {
            w.push(0, (at, now - at), key, &data)?;
        }
        Ok(())
    }

    /// Encode the samples there are; the last ones with silence after them.
    fn sound(&mut self, end: bool) -> cs_media::Result<()> {
        const PACKET: usize = OpusEncoder::FRAME * 2;
        let Some(enc) = &mut self.audio else {
            return Ok(());
        };
        let whole = self.pcm.len() / PACKET * PACKET;
        let take = if end { self.pcm.len() } else { whole };
        let mut packets: Vec<_> = self.pcm[..take]
            .chunks(PACKET)
            .map(|p| enc.encode(p))
            .collect();
        if end && take > 0 {
            // the encoder holds the last samples back
            packets.push(enc.encode(&[]));
        }
        self.pcm.drain(..take);
        for p in packets {
            self.packet(p)?;
        }
        Ok(())
    }

    fn packet(&mut self, data: Vec<u8>) -> cs_media::Result<()> {
        let Some(w) = &mut self.writer else {
            self.early.push(data);
            return Ok(());
        };
        let at = self.packets * 20_000 - DELAY_US;
        self.packets += 1;
        w.push(self.video.is_some() as usize, (at, 20_000), true, &data)
    }
}

const DELAY_US: i64 = OpusEncoder::DELAY as i64 * 1_000_000 / RATE as i64;

/// What shows through is black.
fn on_black(rgba: &[u8]) -> Vec<u8> {
    let mut out = rgba.to_vec();
    for p in out.chunks_exact_mut(4) {
        let a = p[3] as u32;
        for c in &mut p[..3] {
            *c = (*c as u32 * a / 255) as u8;
        }
    }
    out
}
