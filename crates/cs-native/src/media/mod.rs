//! `<video>` and `<audio>`: the state HTML gives a media element, around a
//! [`cs_player::Player`] that downloads, decodes and keeps time.
//!
//! * [`Store`] has the page's elements. [`Page::tick_media`] moves them to
//!   the present: it takes over pictures and queues events, which the tab
//!   hands to the page's scripts (`media.js` builds the interface).
//! * [`load`] fetches the bytes, [`controls`] is what the user does with
//!   the controls that `cs-paint` draws.
//! * **Sound needs a click.** Until the user has clicked or typed in the
//!   page, only videos that are muted or have no sound may start by
//!   themselves.
//! * **Limits.** At most [`MAX_PLAYERS`] files are open; past that the ones
//!   paused longest are closed, and opened again where they were when they
//!   are to play. Pictures nobody can see are not decoded.

mod captions;
mod controls;
mod load;
mod record;
mod source;

pub(crate) use captions::caption;
pub(crate) use record::Plan;

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cs_api::Waker;
use cs_dom::{NodeId, ROOT};
use cs_media::Codec;
use cs_net::http::Client;
use cs_net::url::Url;
use cs_paint::Raster;
use cs_player::{Failure, Options, Player};

use crate::csp::Use;
use crate::fetch::Credentials;
use crate::page::{Img, Page};

/// Files open at once.
const MAX_PLAYERS: usize = 16;
/// Media elements a page may have; more of them do nothing.
const MAX_ELEMENTS: usize = 2000;
/// Events of one element that wait for the page.
const MAX_EVENTS: usize = 1000;
/// `timeupdate` comes this often.
const UPDATE: Duration = Duration::from_millis(250);
/// How long pictures are decoded at full size after a canvas took one.
const DRAWN: Duration = Duration::from_secs(2);

// `networkState`
pub(crate) const EMPTY: u8 = 0;
pub(crate) const IDLE: u8 = 1;
pub(crate) const LOADING: u8 = 2;
pub(crate) const NO_SOURCE: u8 = 3;

// `readyState`
const NOTHING: u8 = 0;
const METADATA: u8 = 1;
const CURRENT: u8 = 2;
const ENOUGH: u8 = 4;

// `MediaError.code`
const NETWORK_ERROR: u8 = 2;
const DECODE_ERROR: u8 = 3;
const NOT_SUPPORTED: u8 = 4;

/// What it takes to open a file.
#[derive(Clone)]
pub(crate) struct Tools {
    pub client: Arc<Client>,
    pub waker: Waker,
}

/// An open file.
struct Live {
    player: Player,
    link: load::Link,
    /// For who is closed first.
    used: Instant,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.link.cancel.cancel();
    }
}

/// One `<video>` or `<audio>`.
pub(crate) struct Element {
    video: bool,
    live: Option<Live>,
    pub network: u8,
    pub ready: u8,
    pub paused: bool,
    pub ended: bool,
    pub seeking: bool,
    pub rate: f64,
    pub default_rate: f64,
    pub volume: f64,
    pub muted: bool,
    /// `None`: not known.
    pub duration: Option<f64>,
    /// Code and message.
    pub error: Option<(u8, String)>,
    /// What just went wrong.
    failing: Option<(u8, String)>,
    /// Why there is nothing to play, for the user.
    why: Option<String>,
    pub current_src: String,
    /// The `MediaSource` it plays.
    pub feed: Option<u32>,
    /// The `<source>` elements that were tried, and the one in use.
    tried: Vec<NodeId>,
    source: Option<NodeId>,
    /// Is there sound? `None` before the metadata.
    pub audio: Option<bool>,
    /// The size of the picture.
    pub size: Option<(u32, u32)>,
    picture: Option<Arc<Raster>>,
    /// The poster is shown until something plays or seeks.
    poster: bool,
    /// The time while no file is open, or where to start.
    at: f64,
    /// No script or user has taken over from `autoplay`.
    autoplaying: bool,
    /// Data may be fetched (`preload="none"` waits for `play()`).
    wanted: bool,
    loaded: bool,
    connected: bool,
    running: bool,
    updated: Instant,
    due: Option<Instant>,
    drawn: Option<Instant>,
    /// Where recordings get the sound from.
    taps: Vec<cs_audio::Tap>,
    /// When the pointer was last over it, for the controls.
    pointed: Option<Instant>,
    /// Counts what makes the promises of `play()` so far fail.
    pub epoch: u32,
    /// The controls are shown.
    bar: bool,
    captions: captions::Captions,
    events: VecDeque<&'static str>,
}

impl Element {
    /// May the page read its pictures and sound?
    pub fn is_clean(&self) -> bool {
        let link = self.live.as_ref().map(|l| &l.link);
        link.is_none_or(|l| !l.tainted.load(Ordering::Relaxed))
    }

    fn record(&mut self, tap: cs_audio::Tap) {
        if let Some(l) = &self.live {
            l.player.add_tap(&tap);
        }
        self.taps.push(tap);
    }

    fn new(video: bool, muted: bool) -> Element {
        Element {
            video,
            live: None,
            network: EMPTY,
            ready: NOTHING,
            paused: true,
            ended: false,
            seeking: false,
            rate: 1.0,
            default_rate: 1.0,
            volume: 1.0,
            muted,
            duration: None,
            error: None,
            failing: None,
            why: None,
            current_src: String::new(),
            feed: None,
            tried: Vec::new(),
            source: None,
            audio: None,
            size: None,
            picture: None,
            poster: true,
            at: 0.0,
            autoplaying: true,
            wanted: false,
            loaded: false,
            connected: false,
            running: false,
            updated: Instant::now(),
            due: None,
            drawn: None,
            taps: Vec::new(),
            pointed: None,
            epoch: 0,
            bar: true,
            captions: Default::default(),
            events: VecDeque::new(),
        }
    }

    fn event(&mut self, ty: &'static str) {
        if self.events.len() < MAX_EVENTS {
            self.events.push_back(ty);
        }
    }

    /// Can the user hear it (if it has sound)?
    fn audible(&self) -> bool {
        !self.muted && self.volume > 0.0
    }

    pub fn time(&self) -> f64 {
        match &self.live {
            Some(l) if self.ready > NOTHING => l.player.time(),
            _ => self.at,
        }
    }

    /// What a video shows.
    pub fn raster(&self) -> Option<Arc<Raster>> {
        self.picture.clone()
    }

    pub fn shows_poster(&self) -> bool {
        self.poster
    }

    pub fn buffered(&self) -> Vec<(f64, f64)> {
        let live = self.live.as_ref();
        live.map(|l| l.player.buffered()).unwrap_or_default()
    }

    fn apply_volume(&self) {
        if let Some(l) = &self.live {
            let v = if self.muted { 0.0 } else { self.volume };
            l.player.set_volume(v);
        }
    }

    /// Back to the state without a file.
    fn empty(&mut self) {
        self.epoch += 1;
        self.live = None;
        self.feed = None;
        self.source = None;
        self.error = None;
        self.failing = None;
        self.why = None;
        self.loaded = false;
        self.running = false;
        self.due = None;
        self.events.clear();
        if self.network != EMPTY {
            self.event("emptied");
            self.network = EMPTY;
            self.ready = NOTHING;
            self.paused = true;
            self.seeking = false;
            if self.at != 0.0 {
                self.event("timeupdate");
            }
        }
        self.at = 0.0;
        self.cues_changed();
        self.ended = false;
        self.duration = None;
        self.audio = None;
        self.size = None;
        self.picture = None;
        self.poster = true;
        self.autoplaying = true;
        self.wanted = false;
        self.rate = self.default_rate;
        self.current_src.clear();
        self.tried.clear();
    }

    pub fn pause(&mut self) {
        self.autoplaying = false;
        if self.paused {
            return;
        }
        self.at = self.time();
        self.paused = true;
        self.epoch += 1;
        self.event("timeupdate");
        self.event("pause");
        if let Some(l) = &mut self.live {
            l.player.set_playing(false);
            l.used = Instant::now();
        }
    }

    pub fn seek(&mut self, to: f64) {
        self.poster = false;
        if self.ready == NOTHING {
            self.at = to.max(0.0);
            return;
        }
        let to = to.clamp(0.0, self.duration.unwrap_or(f64::MAX));
        self.at = to;
        self.ended = false;
        self.seeking = true;
        self.event("seeking");
        if let Some(l) = &self.live {
            l.player.seek(to);
        }
    }

    /// Something was decoded, or time went on. Returns whether it looks
    /// different, and whether its size changed.
    fn update(&mut self, now: Instant) -> (bool, bool) {
        let Some(live) = &self.live else {
            return (false, false);
        };
        let st = live.player.tick();
        let (mut shown, mut sized) = (false, false);
        let length = st.info.as_ref().map(|i| i.duration);
        if let Some(length) = length.filter(|_| self.feed.is_some() && self.ready > NOTHING) {
            if self.duration != length {
                self.duration = length;
                self.event("durationchange");
            }
        }
        if let Some(info) = st.info.filter(|_| self.ready == NOTHING) {
            self.ready = METADATA;
            self.duration = info.duration;
            self.audio = Some(info.audio);
            self.event("durationchange");
            if self.size != info.video.filter(|_| self.video) {
                self.size = info.video;
                self.event("resize");
                sized = true;
            }
            self.event("loadedmetadata");
            self.cues_changed();
            if self.at > 0.0 {
                let to = self.at;
                self.seek(to);
                return (true, sized);
            }
        }
        if let Some(p) = st.picture.filter(|_| self.video) {
            self.picture = Some(Arc::new(Raster {
                width: p.width,
                height: p.height,
                rgba: match Arc::try_unwrap(p) {
                    Ok(p) => p.rgba,
                    Err(p) => p.rgba.clone(),
                },
                svg: None,
                id: Default::default(),
            }));
            shown = true;
        }
        if let Some(f) = st.failure {
            let (code, why) = match f {
                Failure::Network(why) if self.ready > NOTHING => (NETWORK_ERROR, why),
                Failure::Decode(why) if self.ready > NOTHING => (DECODE_ERROR, why),
                Failure::Network(why) | Failure::Decode(why) | Failure::Unsupported(why) => {
                    (NOT_SUPPORTED, why)
                }
            };
            self.at = st.time;
            self.live = None;
            self.running = false;
            self.due = None;
            self.failing = Some((code, why));
            return (true, sized);
        }
        if self.ready == NOTHING {
            return (false, false);
        }
        if self.seeking && !st.seeking {
            self.seeking = false;
            self.event("timeupdate");
            self.event("seeked");
            self.cues_changed();
        }
        let ready = if st.seeking && !self.seeking {
            // the player starts over for a new speed, say: nobody's business
            self.ready
        } else if st.seeking {
            self.ready.min(CURRENT)
        } else if st.ready {
            ENOUGH
        } else {
            self.ready.min(CURRENT)
        };
        if ready > self.ready {
            if !std::mem::replace(&mut self.loaded, true) {
                self.event("loadeddata");
                self.event("progress");
                self.event("suspend");
                self.network = IDLE;
            }
            self.event("canplay");
            self.event("canplaythrough");
            if !self.paused {
                self.event("playing");
            }
        } else if ready < self.ready && !self.paused && !self.ended {
            self.event("timeupdate");
            self.event("waiting");
        }
        self.ready = ready;
        self.running = st.running;
        if st.running && now >= self.updated + UPDATE {
            self.updated = now;
            self.event("timeupdate");
            shown |= !self.video; // the controls show the time
        }
        if !self.seeking {
            self.captions_at(st.time);
        }
        self.due = st.running.then(|| {
            let picture = st.next.map(|s| Duration::from_secs_f64(s.min(3600.0)));
            let soon = picture.into_iter().chain(self.captions_due()).min();
            let update = self.updated + UPDATE;
            soon.map_or(update, |s| update.min(now + s))
        });
        (shown, sized)
    }
}

/// The media elements of a page.
#[derive(Default)]
pub(crate) struct Store {
    elements: HashMap<NodeId, Element>,
    /// The user has clicked or typed in the page: it may make sound.
    pub activated: bool,
    /// Why files could not be played, for the console.
    warnings: Vec<String>,
    /// Elements that may be played by now.
    fresh: bool,
    /// The visible elements, as of (layout, scroll position).
    visible: HashMap<NodeId, [f32; 4]>,
    visible_at: Option<(u64, [f32; 4])>,
    ui: controls::Ui,
    pub recorders: record::Recorders,
    pub sources: source::Sources,
}

/// The mixer sound goes to: in tests one without a device, that the test
/// moves.
fn mixer() -> cs_audio::Mixer {
    #[cfg(test)]
    return TEST_MIXER.with(|m| m.clone());
    #[cfg(not(test))]
    cs_audio::Mixer::global().clone()
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_MIXER: cs_audio::Mixer = cs_audio::Mixer::manual();
}

/// `canPlayType`: "probably", "maybe" or "".
pub(crate) fn can_play(ty: &str) -> &'static str {
    let mut parts = ty.split(';').map(str::trim);
    let kind = parts.next().unwrap_or("").to_ascii_lowercase();
    let codecs = parts.find_map(|p| {
        let (k, v) = p.split_once('=')?;
        let v = v.trim().trim_matches(['"', '\'']);
        k.trim().eq_ignore_ascii_case("codecs").then_some(v)
    });
    const VIDEO: [Codec; 3] = [Codec::Vp8, Codec::Vp9, Codec::Av1];
    const AUDIO: [Codec; 4] = [Codec::Opus, Codec::Vorbis, Codec::Flac, Codec::Mp3];
    let (sure, allowed): (bool, &[&[Codec]]) = match kind.as_str() {
        "video/webm" => (false, &[&VIDEO, &AUDIO[..2]]),
        "audio/webm" => (false, &[&AUDIO[..2]]),
        "video/mp4" | "video/x-m4v" => (false, &[&VIDEO[1..], &AUDIO[..1], &AUDIO[2..]]),
        "audio/mp4" | "audio/x-m4a" => (false, &[&AUDIO[..1], &AUDIO[2..]]),
        "audio/ogg" | "application/ogg" => (false, &[&AUDIO[..3]]),
        "audio/mpeg" | "audio/mp3" => (true, &[&AUDIO[3..]]),
        "audio/flac" | "audio/x-flac" => (true, &[&AUDIO[2..3]]),
        "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => match codecs {
            None => return "maybe",
            Some(c) => return if c.trim() == "1" { "probably" } else { "" },
        },
        "video/ogg" => return "", // Theora
        _ => return "",
    };
    let Some(codecs) = codecs else {
        return if sure { "probably" } else { "maybe" };
    };
    let known = |c: &str| {
        let c = c.trim().to_ascii_lowercase();
        let codec = match c.as_str() {
            "vp8" | "vp8.0" => Codec::Vp8,
            "vp9" | "vp9.0" => Codec::Vp9,
            "opus" => Codec::Opus,
            "vorbis" => Codec::Vorbis,
            "flac" => Codec::Flac,
            "mp3" | "mp4a.69" | "mp4a.6b" => Codec::Mp3,
            c if c.starts_with("vp08") => Codec::Vp8,
            // profile 0 and 1 have 8 bits
            c if c.starts_with("vp09.00") || c.starts_with("vp09.01") => Codec::Vp9,
            "av1" => Codec::Av1,
            // the fourth part is how many bits a pixel has
            c if c.starts_with("av01.") => match c.split('.').nth(3) {
                Some("08" | "10") => Codec::Av1,
                _ => return false,
            },
            _ => return false,
        };
        allowed.iter().any(|a| a.contains(&codec))
    };
    if codecs.split(',').all(known) {
        "probably"
    } else {
        ""
    }
}

impl Store {
    pub fn get(&self, n: NodeId) -> Option<&Element> {
        self.elements.get(&n)
    }

    /// The size a video has by itself.
    pub fn size(&self, n: NodeId) -> Option<(u32, u32)> {
        self.elements.get(&n)?.size
    }

    pub fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    /// When [`Page::tick_media`] is needed next.
    pub fn next_due(&self) -> Option<Instant> {
        if self.fresh || self.elements.values().any(|e| !e.events.is_empty()) {
            return Some(Instant::now());
        }
        let due = self.elements.values().filter_map(|e| e.due);
        due.chain(self.ui.due(self))
            .chain(self.recorders.next_due())
            .min()
    }

    /// Events for scripts, in order for each element.
    pub fn take_events(&mut self) -> Vec<(NodeId, &'static str)> {
        let mut out = Vec::new();
        for (&n, e) in &mut self.elements {
            out.extend(e.events.drain(..).map(|ty| (n, ty)));
        }
        out
    }

    /// The user has done something: sound is welcome from now on.
    pub fn activate(&mut self) {
        self.activated = true;
    }

    /// Close the players that were paused longest until another one fits.
    fn make_room(&mut self) -> bool {
        while self.elements.values().filter(|e| e.live.is_some()).count() >= MAX_PLAYERS {
            let live = |e: &Element| e.live.as_ref().map(|l| l.used);
            let idle = self.elements.values_mut().filter(|e| e.paused);
            let Some(e) = idle.filter(|e| live(e).is_some()).min_by_key(|e| live(e)) else {
                return false;
            };
            e.at = e.time();
            e.live = None;
            e.running = false;
            e.due = None;
        }
        true
    }
}

impl Page {
    /// The state of the media element `n`, made when first asked for.
    pub(crate) fn media_element(&mut self, n: NodeId) -> Option<&mut Element> {
        let video = self.doc.is(n, "video");
        if !video && !self.doc.is(n, "audio") {
            return None;
        }
        let muted = self.doc.attr(n, "muted").is_some();
        let all = &mut self.media.elements;
        if all.len() >= MAX_ELEMENTS && !all.contains_key(&n) {
            return None;
        }
        Some(all.entry(n).or_insert_with(|| Element::new(video, muted)))
    }

    /// `n` is in the document: load what it names, unless that happened.
    pub(crate) fn media_seen(&mut self, n: NodeId) {
        if let Some(e) = self.media_element(n) {
            e.connected = true;
            if matches!(e.network, EMPTY | NO_SOURCE) && e.error.is_none() {
                self.media.fresh = true;
            }
        }
    }

    /// A script set or removed an attribute.
    pub(crate) fn media_attr_changed(&mut self, n: NodeId, name: &str) {
        match name {
            "src" if self.doc.attr(n, "src").is_some() => self.media_load(n),
            "autoplay" | "preload" => self.media.fresh = true,
            "controls" => self.layout_dirty = true,
            _ => {}
        }
    }

    /// `load()`: start over with what the element names now.
    pub(crate) fn media_load(&mut self, n: NodeId) {
        let Some(e) = self.media_element(n) else {
            return;
        };
        e.empty();
        self.media.fresh = true;
        self.layout_dirty = true;
    }

    /// The next thing `n` could play: its `src`, or else a `<source>` that
    /// wasn't tried yet and may be of a kind we know.
    fn next_source(&mut self, n: NodeId) -> Option<(String, Option<NodeId>)> {
        if let Some(src) = self.doc.attr(n, "src") {
            let tried = self.media.elements.get(&n)?.error.is_some();
            return (!tried).then(|| (src.to_string(), None));
        }
        let children: Vec<NodeId> = self.doc.children(n).collect();
        for c in children {
            if !self.doc.is(c, "source") {
                continue;
            }
            let e = self.media.elements.get_mut(&n)?;
            if e.tried.contains(&c) {
                continue;
            }
            e.tried.push(c);
            // (an empty `type` says nothing: players set one)
            let ty = self.doc.attr(c, "type").filter(|t| !t.trim().is_empty());
            let playable = ty.is_none_or(|t| !can_play(t).is_empty());
            match self.doc.attr(c, "src") {
                Some(src) if playable && !src.trim().is_empty() => {
                    return Some((src.to_string(), Some(c)))
                }
                _ => {
                    // (its `error` event goes to the `<source>`)
                    self.media.fresh = true;
                }
            }
        }
        None
    }

    /// Open the file of `n`, if it names one we haven't tried and wants it.
    fn media_open(&mut self, n: NodeId, tools: &Tools) {
        let Some(e) = self.media.elements.get(&n) else {
            return;
        };
        if e.live.is_some() || e.error.is_some() {
            return;
        }
        let first = e.current_src.is_empty();
        if first {
            let Some((src, source)) = self.next_source(n) else {
                let named = self.doc.attr(n, "src").is_some()
                    || self.doc.children(n).any(|c| self.doc.is(c, "source"));
                if let Some(e) = self.media.elements.get_mut(&n) {
                    if named && e.network != NO_SOURCE {
                        self.layout_dirty = true;
                    }
                    e.network = if named { NO_SOURCE } else { e.network };
                }
                return;
            };
            let Some(e) = self.media.elements.get_mut(&n) else {
                return;
            };
            e.source = source;
            e.network = LOADING;
            e.event("loadstart");
            match self.base.join(src.trim()) {
                Ok(u) if !src.trim().is_empty() => e.current_src = u.to_string(),
                _ => {
                    e.current_src = src;
                    return self.media_failed(n, NOT_SUPPORTED, "the address is empty or invalid");
                }
            }
        }
        // `preload="none"`: not before it is to play
        let lazy = self
            .doc
            .attr(n, "preload")
            .is_some_and(|p| p.eq_ignore_ascii_case("none"));
        let autoplay = self.doc.attr(n, "autoplay").is_some();
        let Some(e) = self.media.elements.get_mut(&n) else {
            return;
        };
        if lazy && !autoplay && !e.wanted {
            if first {
                e.network = IDLE;
                e.event("suspend");
            }
            return;
        }
        let Ok(url) = Url::parse(&e.current_src) else {
            return self.media_failed(n, NOT_SUPPORTED, "the address is invalid");
        };
        let source = e.feed;
        let source = source.or(self.media.sources.at(&e.current_src));
        if !self.media.make_room() {
            return self.media_failed(n, NETWORK_ERROR, "too many files play at once");
        }
        let cors = self.doc.attr(n, "crossorigin").map(|v| {
            if v.eq_ignore_ascii_case("use-credentials") {
                Credentials::Include
            } else {
                Credentials::SameOrigin
            }
        });
        let link = load::Link::default();
        let started = Instant::now();
        let options = Options {
            mixer: mixer(),
            clock: Arc::new(move || started.elapsed().as_secs_f64()),
            wake: tools.waker.clone(),
        };
        let mut first = false;
        let player = if let Some(id) = source {
            let feed = if self
                .media
                .elements
                .get(&n)
                .is_some_and(|e| e.feed.is_some())
            {
                self.media.sources.feed(id)
            } else if let Err(why) = self.csp.allows(Use::Media, &self.origin, &url, false) {
                return self.media_failed(n, NOT_SUPPORTED, &why);
            } else {
                first = true;
                self.media.sources.attach(id, n)
            };
            let Some(feed) = feed else {
                return self.media_failed(n, NOT_SUPPORTED, "another element plays it");
            };
            Player::of_feed(feed, options)
        } else {
            let loader = load::Load {
                client: tools.client.clone(),
                page: self.origin.clone(),
                csp: self.csp.clone(),
                url,
                cors,
                link: link.clone(),
            };
            Player::new(Box::new(loader), options)
        };
        let Some(e) = self.media.elements.get_mut(&n) else {
            return;
        };
        e.feed = source;
        if first {
            e.event("\0open");
        }
        player.set_speed(e.rate);
        player.set_playing(!e.paused);
        if e.ready > NOTHING {
            // opened again
            player.seek(e.at);
        }
        for t in &e.taps {
            player.add_tap(t);
        }
        e.live = Some(Live {
            player,
            link,
            used: started,
        });
        e.apply_volume();
        e.network = LOADING;
    }

    /// The file of `n` can't be played: try the next one, or give up.
    fn media_failed(&mut self, n: NodeId, code: u8, why: &str) {
        let Some(e) = self.media.elements.get_mut(&n) else {
            return;
        };
        if self.media.warnings.len() < 100 {
            let what = if e.video { "video" } else { "audio" };
            self.media
                .warnings
                .push(format!("Failed to play {what}: {why} ({})", e.current_src));
        }
        e.live = None;
        e.why = Some(why.to_string());
        self.layout_dirty = true;
        if e.ready == NOTHING && e.source.is_some() {
            // the next `<source>`
            e.error = None;
            e.current_src.clear();
            e.network = NO_SOURCE;
            self.media.fresh = true;
            let more = self.doc.children(n).any(|c| {
                self.doc.is(c, "source")
                    && !self
                        .media
                        .elements
                        .get(&n)
                        .is_some_and(|e| e.tried.contains(&c))
            });
            if more {
                return;
            }
            // HTML waits for another `<source>`; the controls show why
            if let Some(e) = self.media.elements.get_mut(&n) {
                e.event("\0failed");
            }
            return;
        }
        e.error = Some((code, why.to_string()));
        e.network = if e.ready == NOTHING { NO_SOURCE } else { IDLE };
        e.event("error");
    }

    /// `play()`; the error is a DOMException's name and message.
    pub(crate) fn media_play(
        &mut self,
        n: NodeId,
        user: bool,
    ) -> Result<(), (&'static str, &'static str)> {
        let activated = self.media.activated || user;
        let Some(e) = self.media_element(n) else {
            return Ok(());
        };
        if !activated && e.audible() && e.audio != Some(false) {
            return Err((
                "NotAllowedError",
                "play() failed because the user didn't interact with the document first.",
            ));
        }
        if e.error.is_some() {
            return Err((
                "NotSupportedError",
                "Failed to load because no supported source was found.",
            ));
        }
        e.wanted = true;
        e.autoplaying = false;
        if e.network == EMPTY {
            e.network = NO_SOURCE; // it looks for one now
        }
        self.start_media(n);
        self.media.fresh = true;
        Ok(())
    }

    fn start_media(&mut self, n: NodeId) {
        let Some(e) = self.media.elements.get_mut(&n) else {
            return;
        };
        if e.ended || (e.duration.is_some() && e.ready > NOTHING && Some(e.time()) >= e.duration) {
            e.seek(0.0);
        }
        if !e.paused {
            return;
        }
        e.paused = false;
        e.autoplaying = false;
        e.poster = false;
        e.event("play");
        e.event(if e.ready > CURRENT {
            "playing"
        } else {
            "waiting"
        });
        if let Some(l) = &e.live {
            l.player.set_playing(true);
        }
        self.paint_dirty = true;
    }

    pub(crate) fn media_mute(&mut self, n: NodeId, muted: bool) {
        let activated = self.media.activated;
        let Some(e) = self.media_element(n) else {
            return;
        };
        if e.muted == muted {
            return;
        }
        e.muted = muted;
        e.event("volumechange");
        // it was let start because it was silent
        if !muted && !activated && !e.paused && e.audio != Some(false) {
            e.pause();
        }
        e.apply_volume();
        self.paint_dirty = true;
    }

    pub(crate) fn media_volume(&mut self, n: NodeId, volume: f64) {
        if let Some(e) = self.media_element(n) {
            if e.volume != volume {
                e.volume = volume;
                e.event("volumechange");
                e.apply_volume();
                self.paint_dirty = true;
            }
        }
    }

    pub(crate) fn media_rate(&mut self, n: NodeId, rate: f64) {
        if let Some(e) = self.media_element(n) {
            if e.rate != rate {
                e.rate = rate;
                e.event("ratechange");
                if let Some(l) = &e.live {
                    l.player.set_speed(rate);
                }
            }
        }
    }

    /// The pixels a canvas may draw of video `n`, and whether the page may
    /// read them. From then on they are decoded at their full size.
    pub(crate) fn media_picture(&mut self, n: NodeId) -> Option<(Arc<Raster>, (u32, u32), bool)> {
        let e = self.media.elements.get_mut(&n)?;
        let size = e.size?;
        if e.ready < CURRENT {
            return None;
        }
        e.drawn = Some(Instant::now());
        let tainted = match &e.live {
            Some(l) => {
                l.player.set_target(None);
                l.player.set_pictures(true);
                l.link.tainted.load(Ordering::Relaxed)
            }
            None => true,
        };
        Some((e.picture.clone()?, size, tainted))
    }

    /// Where the visible media elements are, in the window's CSS px.
    fn media_in_view(&mut self, vw: f32, vh: f32) {
        let at = (self.moves, [self.scroll_x, self.scroll_y, vw, vh]);
        if self.media.visible_at == Some(at) {
            return;
        }
        let nodes: Vec<NodeId> = self.media.elements.keys().copied().collect();
        let (x, y) = (self.scroll_x, self.scroll_y);
        let mut visible = HashMap::new();
        let (geometry, _) = self.geometry();
        for n in nodes {
            for r in geometry.rects(n) {
                let [rx, ry, w, h] = r.rect;
                let (rx, ry) = if r.fixed { (rx, ry) } else { (rx - x, ry - y) };
                if w > 0.0 && h > 0.0 && rx < vw && ry < vh && rx + w > 0.0 && ry + h > 0.0 {
                    visible.insert(n, [rx, ry, w, h]);
                }
            }
        }
        self.media.visible = visible;
        self.media.visible_at = Some(at);
    }

    /// Bring the media elements up to the present. `active`: the page is on
    /// the screen, `vw` by `vh` CSS px large at `scale`.
    pub(crate) fn tick_media(&mut self, tools: &Tools, active: bool, scale: f32, vw: f32, vh: f32) {
        self.tick_recorders(Instant::now());
        if self.media.elements.is_empty() {
            // (a flag left standing would keep the tab awake for good)
            self.media.fresh = false;
            return;
        }
        let mut nodes: Vec<NodeId> = self.media.elements.keys().copied().collect();
        nodes.sort_unstable(); // (the first one gets a `MediaSource`)
                               // removed from the document: it stops
        for &n in &nodes {
            let inside = self.doc.is_ancestor(ROOT, n);
            if let Some(e) = self.media.elements.get_mut(&n) {
                if std::mem::replace(&mut e.connected, inside) && !inside {
                    e.pause();
                }
            }
        }
        let store = &mut self.media;
        store.sources.close_unused(&mut store.elements);
        if std::mem::take(&mut self.media.fresh) {
            for &n in &nodes {
                self.media_open(n, tools);
            }
            self.media.sources.drop_revoked();
        }
        if active {
            self.media_in_view(vw, vh);
        }
        let now = Instant::now();
        let mut failed = Vec::new();
        for &n in &nodes {
            let autoplay = self.doc.attr(n, "autoplay").is_some();
            let looped = self.doc.attr(n, "loop").is_some();
            let activated = self.media.activated;
            let rect = self.media.visible.get(&n).filter(|_| active).copied();
            let Some(e) = self.media.elements.get_mut(&n) else {
                continue;
            };
            e.taps.retain(cs_audio::Tap::is_shared);
            if let Some(l) = &e.live {
                let drawn = e.drawn.is_some_and(|t| t + DRAWN > now);
                // (the first picture is decoded in any case)
                let wanted = rect.is_some() || drawn || !e.loaded;
                l.player.set_pictures(e.video && wanted);
                if let Some([_, _, w, h]) = rect.filter(|_| !drawn) {
                    let px = |v: f32| (v * scale).ceil().clamp(1.0, 16384.0) as u32;
                    l.player.set_target(Some((px(w), px(h))));
                }
            }
            let (shown, sized) = e.update(now);
            self.layout_dirty |= sized;
            self.paint_dirty |= (shown && rect.is_some()) || sized;
            if let Some((code, why)) = e.failing.take() {
                failed.push((n, code, why));
                continue;
            }
            // `autoplay`
            let may = activated || !e.audible() || e.audio == Some(false);
            if autoplay && e.autoplaying && e.paused && e.ready == ENOUGH {
                e.autoplaying = false;
                if may {
                    self.start_media(n);
                }
                continue;
            }
            let over = e.live.as_ref().is_some_and(|l| {
                !e.paused && !e.ended && !e.seeking && e.ready == ENOUGH && l.player.is_over()
            });
            if over {
                if looped {
                    e.seek(0.0);
                } else {
                    e.at = e.time();
                    if e.duration.is_none() {
                        e.duration = Some(e.at);
                        e.event("durationchange");
                    }
                    e.ended = true;
                    e.event("timeupdate");
                    e.paused = true;
                    e.event("pause");
                    e.event("ended");
                    if let Some(l) = &e.live {
                        l.player.set_playing(false);
                    }
                }
                self.paint_dirty = true;
            }
        }
        for (n, code, why) in failed {
            self.media_failed(n, code, &why);
        }
        self.tick_controls(now);
    }

    /// The poster of video `n` as an image, if it has one that loaded.
    pub(crate) fn poster(&self, n: NodeId) -> Option<Arc<Raster>> {
        match self.images.get(&self.img_nodes.get(&n)?.0)? {
            Img::Loaded(r) => Some(r.clone()),
            _ => None,
        }
    }
}
