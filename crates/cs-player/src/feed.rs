//! What a page hands over piece by piece (Media Source Extensions), in
//! place of a file: packets by track and time, which come in any order, can
//! be replaced and removed. The player reads them as a [`Demuxer`] and
//! waits where something is missing.

use crate::source::Input;
use crate::{lock, seconds, us, Us};
use cs_media::demux::{self, Demuxer};
use cs_media::segments::{Part, Segments};
use cs_media::{Error, Kind, Memory, Packet, Result, Track};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

/// Bytes a feed keeps; older pictures go first.
const KEEP: usize = 160 << 20;
/// What was played this long ago is only kept while there is room.
const BEHIND: Us = 10_000_000;
/// Source buffers a feed may have.
const MAX_BUFFERS: usize = 16;
/// Holes up to this size are played over.
const HOLE: Us = 125_000;
/// A feed may begin this late.
const LATE_START: Us = 500_000;

struct Stored {
    len: Us,
    key: bool,
    /// Packets of one run were encoded one after the other.
    run: u32,
    data: Vec<u8>,
}

struct TrackBuffer {
    track: Track,
    /// By presentation time (none of our codecs reorders pictures).
    packets: BTreeMap<Us, Stored>,
    /// The end of what was appended last, if more may follow it.
    end: Option<Us>,
    run: u32,
}

impl TrackBuffer {
    fn end_of(&self, at: Us) -> Us {
        at + self.packets.get(&at).map_or(0, |p| p.len)
    }

    /// Without holes: from, to.
    fn parts(&self) -> Vec<(Us, Us)> {
        let mut out: Vec<(Us, Us)> = Vec::new();
        for (&at, p) in &self.packets {
            match out.last_mut() {
                Some(l) if at <= l.1 + HOLE => l.1 = l.1.max(at + p.len),
                _ => out.push((at, at + p.len)),
            }
        }
        out
    }

    /// Drop the packets from `from` to before `to`, and those after them
    /// that need them. Returns the bytes.
    fn remove(&mut self, from: Us, to: Us) -> usize {
        if from >= to {
            return 0;
        }
        let mut gone: Vec<Us> = self.packets.range(from..to).map(|p| *p.0).collect();
        if !gone.is_empty() {
            let after = self.packets.range(to..).take_while(|p| !p.1.key);
            gone.extend(after.map(|p| *p.0));
        }
        let gone = gone.iter().filter_map(|at| self.packets.remove(at));
        gone.map(|p| p.data.len()).sum()
    }
}

struct Buffer {
    id: u32,
    segments: Segments,
    /// The set-up data its segments need.
    init: Vec<u8>,
    tracks: Vec<TrackBuffer>,
    /// What scripts can set.
    offset: Us,
    window: (Us, Us),
    /// `mode = "sequence"`: every segment follows the one before.
    sequence: bool,
    /// The end of the last segment of all tracks.
    group_end: Us,
}

#[derive(Default)]
struct State {
    buffers: Vec<Buffer>,
    count: u32,
    duration: Option<Us>,
    /// There is set-up data, or the page has said how long it is.
    told: bool,
    /// A player has read which tracks there are.
    read: bool,
    ended: bool,
    bytes: usize,
    /// Where the player is.
    at: Us,
}

/// Why something could not be appended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// There is no room, even without what was played already.
    Full,
    /// It isn't what a source buffer takes.
    Bad(String),
}

/// The media of one `MediaSource`.
#[derive(Default)]
pub struct Feed {
    state: Mutex<State>,
    changed: Condvar,
}

impl Feed {
    fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        let r = f(&mut lock(&self.state));
        self.changed.notify_all();
        r
    }

    fn buffer<T>(&self, id: u32, f: impl FnOnce(&mut Buffer) -> T) -> Option<T> {
        self.with(|s| s.buffers.iter_mut().find(|b| b.id == id).map(f))
    }

    /// A new source buffer; `None` if there are too many, or a player has
    /// begun without it.
    pub fn add(&self) -> Option<u32> {
        self.with(|s| {
            if s.read || s.buffers.len() >= MAX_BUFFERS {
                return None;
            }
            s.count += 1;
            s.buffers.push(Buffer {
                id: s.count,
                segments: Segments::default(),
                init: Vec::new(),
                tracks: Vec::new(),
                offset: 0,
                window: (0, Us::MAX),
                sequence: false,
                group_end: 0,
            });
            Some(s.count)
        })
    }

    pub fn drop_buffer(&self, id: u32) {
        self.with(|s| {
            s.buffers.retain(|b| b.id != id);
            s.count_bytes();
        });
    }

    /// Forget everything: nothing plays it any more.
    pub fn clear(&self) {
        self.with(|s| {
            let count = s.count;
            *s = State {
                count,
                ..State::default()
            };
        });
    }

    /// Seconds to add to the times of what is appended.
    pub fn set_offset(&self, id: u32, to: f64) {
        self.buffer(id, |b| {
            b.offset = (to.clamp(-1e9, 1e9) * 1e6) as Us;
            if b.sequence {
                b.group_end = b.offset;
                b.tracks.iter_mut().for_each(|t| t.end = None);
            }
        });
    }

    /// (The feed changes it, too, for a sequence.)
    pub fn offset(&self, id: u32) -> f64 {
        self.buffer(id, |b| b.offset).unwrap_or(0) as f64 / 1e6
    }

    /// Only this part of what is appended is kept, in seconds.
    pub fn set_window(&self, id: u32, from: f64, to: f64) {
        let to = if to.is_finite() { us(to) } else { Us::MAX };
        self.buffer(id, |b| b.window = (us(from), to));
    }

    pub fn set_sequence(&self, id: u32, on: bool) {
        self.buffer(id, |b| {
            b.sequence = on;
            b.tracks.iter_mut().for_each(|t| t.end = None);
        });
    }

    /// Forget the part of a segment that has arrived.
    pub fn abort(&self, id: u32) {
        self.buffer(id, |b| {
            b.segments.reset();
            for t in &mut b.tracks {
                t.end = None;
            }
        });
    }

    /// The length as scripts see it: not a number while it isn't known,
    /// or infinite.
    pub fn length(&self) -> f64 {
        let s = lock(&self.state);
        match s.duration {
            _ if !s.told => f64::NAN,
            Some(d) => seconds(d),
            None => f64::INFINITY,
        }
    }

    /// Where the last packet ends.
    pub fn end(&self) -> f64 {
        seconds(lock(&self.state).end())
    }

    /// `None`: not known, or without end.
    pub fn duration(&self) -> Option<f64> {
        lock(&self.state).duration.map(seconds)
    }

    pub fn set_duration(&self, to: Option<f64>) {
        self.with(|s| {
            s.duration = to.map(us);
            s.told = true;
        });
    }

    /// Whether more will come. What there is then is all.
    pub fn set_ended(&self, on: bool) {
        self.with(|s| {
            s.ended = on;
            if on {
                for b in &mut s.buffers {
                    // (one that breaks off keeps what there is of it)
                    let _ = crate::contained(|| b.finish());
                }
                s.count_bytes();
                s.duration = Some(s.end());
            }
        });
    }

    /// The parts a source buffer has, in seconds.
    pub fn buffered(&self, id: u32) -> Vec<(f64, f64)> {
        let s = lock(&self.state);
        let b = s.buffers.iter().find(|b| b.id == id);
        in_seconds(b.map_or(Vec::new(), |b| common(b.tracks.iter(), s.end_if_ended())))
    }

    /// Remove what is shown from `from` to `to`, in seconds.
    pub fn remove(&self, id: u32, from: f64, to: f64) {
        let to = if to.is_finite() { us(to) } else { Us::MAX };
        self.with(|s| {
            if let Some(b) = s.buffers.iter_mut().find(|b| b.id == id) {
                for t in &mut b.tracks {
                    t.remove(us(from), to);
                    t.end = None;
                }
            }
            s.count_bytes();
        });
    }

    /// Make room for `bytes` more.
    pub fn room(&self, bytes: usize) -> std::result::Result<(), Refused> {
        self.with(|s| {
            if s.bytes + bytes > KEEP {
                let before = s.at - BEHIND;
                for t in s.buffers.iter_mut().flat_map(|b| &mut b.tracks) {
                    // up to the key frame from which it goes on
                    let key = t.packets.range(..=before.max(0)).rev().find(|p| p.1.key);
                    let to = key.map_or(0, |p| *p.0);
                    t.remove(0, to);
                }
                s.count_bytes();
            }
            if s.bytes + bytes > KEEP || cs_mem::would_exceed(bytes * 2) {
                return Err(Refused::Full);
            }
            Ok(())
        })
    }

    /// What is there now, to read without a player and without waiting:
    /// [`Error::Interrupted`] where a player would wait.
    pub fn reader(self: &Arc<Self>) -> Result<Box<dyn Demuxer>> {
        let mut link = Link::new(self.clone());
        link.waits = false;
        Ok(Box::new(Reading::open(Arc::new(link))?))
    }

    /// Take a piece of a file: any number of bytes.
    pub fn append(&self, id: u32, data: &[u8]) -> std::result::Result<(), Refused> {
        self.room(data.len())?;
        self.with(|s| {
            let Some(b) = s.buffers.iter_mut().find(|b| b.id == id) else {
                return Ok(());
            };
            let bad = |e: Error| Refused::Bad(e.to_string());
            // (a bug that hostile bytes reach must not poison the page)
            let done = crate::contained(|| b.append(data));
            let length = done.map_err(Refused::Bad)?.map_err(bad)?;
            let begun = !b.init.is_empty();
            s.count_bytes();
            if !s.told {
                s.duration = length;
                s.told = begun;
            }
            let end = s.end();
            s.duration = s.duration.map(|d| d.max(end));
            Ok(())
        })
    }
}

impl State {
    fn count_bytes(&mut self) {
        let tracks = self.buffers.iter().flat_map(|b| &b.tracks);
        let packets = tracks.flat_map(|t| t.packets.values());
        self.bytes = packets.map(|p| p.data.len() + 64).sum();
    }

    fn end(&self) -> Us {
        let tracks = self.buffers.iter().flat_map(|b| &b.tracks);
        let ends = tracks.filter_map(|t| t.packets.last_key_value());
        ends.map(|(at, p)| at + p.len).max().unwrap_or(0)
    }

    fn end_if_ended(&self) -> Option<Us> {
        self.ended.then(|| self.end())
    }
}

fn in_seconds(parts: Vec<(Us, Us)>) -> Vec<(f64, f64)> {
    let f = |(a, b)| (seconds(a), seconds(b));
    parts.into_iter().map(f).collect()
}

/// The parts that all the tracks have. At the end of everything a track
/// may be a little shorter than the others.
fn common<'a>(tracks: impl Iterator<Item = &'a TrackBuffer>, end: Option<Us>) -> Vec<(Us, Us)> {
    let mut all: Option<Vec<(Us, Us)>> = None;
    for t in tracks {
        let mut parts = t.parts();
        if let (Some(l), Some(end)) = (parts.last_mut(), end) {
            l.1 = end;
        }
        all = Some(match all {
            None => parts,
            Some(a) => {
                let mut out = Vec::new();
                for &(from, to) in &a {
                    for &(f, t) in &parts {
                        let (f, t) = (f.max(from), t.min(to));
                        if f < t {
                            out.push((f, t));
                        }
                    }
                }
                out
            }
        });
    }
    all.unwrap_or_default()
}

impl Buffer {
    /// Returns the length that set-up data told, if some came.
    fn append(&mut self, data: &[u8]) -> Result<Option<Us>> {
        let mut told = None;
        for part in self.segments.push(data)? {
            match part {
                Part::Init(init) => {
                    let file = demux::open(Box::new(Memory(init.clone().into())))?;
                    told = file.duration_us().filter(|&d| d > 0);
                    self.set_up(file.tracks())?;
                    self.init = init;
                }
                Part::Media(m) => {
                    self.segment(&m)?;
                }
            }
        }
        Ok(told)
    }

    fn finish(&mut self) -> Result<()> {
        match self.segments.finish() {
            Some(Part::Media(m)) => self.segment(&m),
            _ => Ok(()),
        }
    }

    fn set_up(&mut self, tracks: &[Track]) -> Result<()> {
        if tracks.is_empty() {
            return Err(Error::Invalid("no tracks"));
        }
        if let Some(t) = tracks.iter().find(|t| !t.codec.is_supported()) {
            return Err(Error::Unsupported(t.codec.name().into()));
        }
        if self.tracks.is_empty() {
            let new = |t: &Track| TrackBuffer {
                track: t.clone(),
                packets: BTreeMap::new(),
                end: None,
                run: 0,
            };
            self.tracks = tracks.iter().map(new).collect();
            return Ok(());
        }
        // the decoders stay, so the codecs must, too
        let same = |(a, b): (&TrackBuffer, &Track)| {
            let audio = matches!(b.kind, Kind::Audio { .. });
            a.track.codec == b.codec && (!audio || a.track.kind == b.kind)
        };
        if tracks.len() != self.tracks.len() || !self.tracks.iter().zip(tracks).all(same) {
            return Err(Error::Unsupported("a change of codecs".into()));
        }
        for (a, b) in self.tracks.iter_mut().zip(tracks) {
            a.track = b.clone();
            a.end = None;
        }
        Ok(())
    }

    /// Take over the packets of a segment.
    fn segment(&mut self, data: &[u8]) -> Result<()> {
        if self.init.is_empty() {
            return Err(Error::Invalid("a segment without set-up data"));
        }
        let file = [&self.init[..], data].concat();
        let mut file = demux::open(Box::new(Memory(file.into())))?;
        let mut new: Vec<Vec<(Us, Packet)>> = self.tracks.iter().map(|_| Vec::new()).collect();
        while let Some(p) = file.next()? {
            let Some(list) = new.get_mut(p.track) else {
                continue;
            };
            let last = list.last().map(|l| l.0);
            let at = p.pts.unwrap_or(last.unwrap_or(0) + 20_000);
            // (two at the same time: the later one counts)
            if last.is_none_or(|l| at > l) {
                list.push((at, p));
            }
        }
        if self.sequence {
            let on = |(t, l): (&TrackBuffer, &Vec<(Us, Packet)>)| match (t.end, l.first()) {
                (Some(end), Some(p)) => (p.0 + self.offset - end).abs() <= HOLE,
                (None, Some(_)) => false,
                _ => true,
            };
            let first = new.iter().filter_map(|l| l.first()).map(|p| p.0).min();
            if let Some(first) = first.filter(|_| !self.tracks.iter().zip(&new).all(on)) {
                self.offset = self.group_end - first;
            }
        }
        let mut group_end = None;
        let (offset, window) = (self.offset, self.window);
        for (t, list) in self.tracks.iter_mut().zip(new) {
            let video = matches!(t.track.kind, Kind::Video { .. });
            let usual = if video { 33_333 } else { 20_000 };
            let mut len = usual;
            let times: Vec<Us> = list.iter().map(|p| p.0).skip(1).collect();
            for (i, (at, p)) in list.into_iter().enumerate() {
                if let Some(next) = times.get(i) {
                    len = next - at;
                }
                let at = at.saturating_add(offset);
                // (sound may begin before 0 by what decoders drop)
                let start = if window.0 == 0 { -200_000 } else { window.0 };
                if at < start || at.saturating_add(len) > window.1 {
                    t.end = None;
                    continue;
                }
                let follows = t.end.is_some_and(|e| (at - e).abs() <= HOLE);
                if !follows {
                    if !p.key {
                        // nothing to go on from
                        t.end = None;
                        continue;
                    }
                    t.run += 1;
                }
                // a hair of overlap comes from rounding
                let from = match t.end {
                    Some(e) if follows => e.min(at),
                    _ => at,
                };
                let own = t.run;
                let old: Vec<Us> = t
                    .packets
                    .range(from..at + len.max(1))
                    .filter(|p| p.1.run != own)
                    .map(|p| *p.0)
                    .collect();
                if let (Some(&a), Some(&b)) = (old.first(), old.last()) {
                    t.remove(a, b + 1);
                }
                let (key, run, data) = (p.key, t.run, p.data);
                t.packets.insert(
                    at,
                    Stored {
                        len,
                        key,
                        run,
                        data,
                    },
                );
                t.end = Some(t.end_of(at));
                group_end = group_end.max(t.end);
            }
        }
        self.group_end = group_end.unwrap_or(self.group_end);
        Ok(())
    }
}

/// One player's end of a feed.
pub(crate) struct Link {
    feed: Arc<Feed>,
    // (changed with the lock of the feed's state)
    quit: AtomicBool,
    interrupt: AtomicBool,
    waiting: AtomicBool,
    waits: bool,
}

impl Link {
    pub fn new(feed: Arc<Feed>) -> Link {
        Link {
            feed,
            quit: AtomicBool::new(false),
            interrupt: AtomicBool::new(false),
            waiting: AtomicBool::new(false),
            waits: true,
        }
    }

    /// Wait until `f` has an answer.
    fn wait<T>(&self, mut f: impl FnMut(&mut State) -> Option<T>) -> Result<T> {
        let mut s = lock(&self.feed.state);
        loop {
            self.waiting.store(false, Ordering::SeqCst);
            if self.interrupt.load(Ordering::SeqCst) || self.quit.load(Ordering::SeqCst) {
                return Err(Error::Interrupted);
            }
            if let Some(v) = f(&mut s) {
                return Ok(v);
            }
            if !self.waits {
                return Err(Error::Interrupted);
            }
            self.waiting.store(true, Ordering::SeqCst);
            let r = self.feed.changed.wait(s);
            s = r.unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Input for Link {
    fn quit(&self) {
        self.feed.with(|_| self.quit.store(true, Ordering::SeqCst));
    }
    fn interrupt(&self, on: bool) {
        self.feed
            .with(|_| self.interrupt.store(on, Ordering::SeqCst));
    }
    fn set_playing(&self, _: bool) {}
    fn buffered(&self, _: Option<f64>) -> Vec<(f64, f64)> {
        let s = lock(&self.feed.state);
        let tracks = s.buffers.iter().flat_map(|b| &b.tracks);
        in_seconds(common(tracks, s.end_if_ended()))
    }
    fn duration(&self) -> Option<Option<f64>> {
        Some(self.feed.duration())
    }
    fn is_waiting(&self) -> bool {
        self.waiting.load(Ordering::SeqCst)
    }
}

/// Where the player is in one track.
#[derive(Clone, Copy)]
struct Cursor {
    at: Us,
    /// When the last packet began.
    last: Us,
    /// The run of the last packet; `None` after a seek.
    run: Option<u32>,
}

impl Cursor {
    fn at(at: Us) -> Cursor {
        Cursor {
            at,
            last: Us::MIN,
            run: None,
        }
    }
}

pub(crate) struct Reading {
    link: Arc<Link>,
    tracks: Vec<Track>,
    /// Which source buffer has the track, and its number there.
    places: Vec<(u32, usize)>,
    cursors: Vec<Cursor>,
    duration: Option<Us>,
}

enum Found {
    Packet(Us),
    /// It may still come.
    Missing,
    /// Nothing comes after this.
    End,
}

impl Reading {
    /// Wait until every source buffer has set-up data.
    pub fn open(link: Arc<Link>) -> Result<Reading> {
        let (tracks, places, duration) = link.wait(|s| {
            if s.buffers.is_empty() || s.buffers.iter().any(|b| b.tracks.is_empty()) {
                return None;
            }
            let (mut tracks, mut places) = (Vec::new(), Vec::new());
            for b in &s.buffers {
                for (i, t) in b.tracks.iter().enumerate() {
                    tracks.push(t.track.clone());
                    places.push((b.id, i));
                }
            }
            s.read = true;
            Some((tracks, places, s.duration))
        })?;
        let cursors = vec![Cursor::at(0); tracks.len()];
        Ok(Reading {
            link,
            tracks,
            places,
            cursors,
            duration,
        })
    }
}

/// The packet that comes next for a player at `c`.
fn find(t: &TrackBuffer, c: Cursor, ended: bool) -> Found {
    let none = || {
        // (a later part doesn't help: there is a hole before it)
        let more = t.packets.range(c.at..).next().is_some();
        if ended && !more {
            Found::End
        } else {
            Found::Missing
        }
    };
    let Some(run) = c.run else {
        // from the last key frame at or before the time
        let parts = t.parts();
        let near = |p: &&(Us, Us)| {
            let late = if c.at < LATE_START { LATE_START } else { HOLE };
            p.0 <= c.at + late && c.at < p.1
        };
        let Some(&(from, _)) = parts.iter().find(near) else {
            return none();
        };
        let video = matches!(t.track.kind, Kind::Video { .. });
        // decoders of sound need a little time to settle
        let start = if video {
            c.at
        } else {
            c.at - t.track.preroll_us
        };
        let start = start.max(from);
        let key = t.packets.range(from..=start).rev().find(|p| p.1.key);
        return key.map_or_else(none, |p| Found::Packet(*p.0));
    };
    let Some((&at, p)) = t.packets.range((c.at - 1000).max(c.last + 1)..).next() else {
        return none();
    };
    if at > c.at + HOLE {
        return none();
    }
    if p.run == run || p.key {
        return Found::Packet(at);
    }
    // replaced while it was played: on with the next key frame
    let key = t.packets.range(at..).find(|p| p.1.key);
    key.map_or_else(none, |p| Found::Packet(*p.0))
}

impl Demuxer for Reading {
    fn tracks(&self) -> &[Track] {
        &self.tracks
    }
    fn duration_us(&self) -> Option<i64> {
        self.duration
    }

    fn next(&mut self) -> Result<Option<Packet>> {
        let (places, cursors) = (&self.places, &mut self.cursors);
        self.link.wait(|s| {
            // the track that is furthest behind
            let mut order: Vec<usize> = (0..places.len()).collect();
            order.sort_by_key(|&i| cursors[i].at);
            for i in order {
                let (id, n) = places[i];
                let b = s.buffers.iter().find(|b| b.id == id);
                let Some(t) = b.and_then(|b| b.tracks.get(n)) else {
                    continue; // removed
                };
                let at = match find(t, cursors[i], s.ended) {
                    Found::Packet(at) => at,
                    Found::Missing => return None,
                    Found::End => continue,
                };
                let p = t.packets.get(&at)?;
                cursors[i] = Cursor {
                    at: at + p.len,
                    last: at,
                    run: Some(p.run),
                };
                let packet = Packet {
                    track: i,
                    pts: Some(at),
                    key: p.key,
                    trim_end_us: 0,
                    data: p.data.clone(),
                };
                s.at = at;
                return Some(Some(packet));
            }
            Some(None)
        })
    }

    fn seek(&mut self, us: i64) -> Result<()> {
        self.cursors.fill(Cursor::at(us));
        lock(&self.link.feed.state).at = us;
        Ok(())
    }
}
