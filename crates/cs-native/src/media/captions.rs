//! Subtitles and captions. The tracks and their cues are in `media.js`,
//! which says what to show now and when that changes; this file shows it
//! and calls `media.js` when the time has come.

use std::time::{Duration, Instant};

use cs_dom::NodeId;
use cs_media::webvtt;
use cs_paint::{Caption, CaptionLine, CaptionRun};

use super::{Element, NOTHING};
use crate::page::Page;

/// How long the user is told which track is on.
const NOTICE: Duration = Duration::from_secs(2);
/// Characters of a cue that are shown.
const MAX_TEXT: usize = 1000;
/// Lines of a cue that are shown.
const MAX_LINES: usize = 12;

pub(super) struct Captions {
    /// `media.js` has tracks for it.
    followed: bool,
    /// Are there tracks to read, and is one on?
    pub tracks: Option<bool>,
    shown: Vec<Caption>,
    /// The time of the next change.
    next: f64,
    notice: Option<(Caption, Instant)>,
}

impl Default for Captions {
    fn default() -> Captions {
        Captions {
            followed: false,
            tracks: None,
            shown: Vec::new(),
            next: f64::INFINITY,
            notice: None,
        }
    }
}

/// A cue as `place` in media.js describes it.
pub(crate) fn caption(text: &str, v: [f64; 6]) -> Caption {
    let [left, width, line, counted, line_align, align] = v.map(|v| v as f32);
    let end = text
        .char_indices()
        .nth(MAX_TEXT)
        .map_or(text.len(), |c| c.0);
    let lines = webvtt::spans(&text[..end]).into_iter().take(MAX_LINES);
    let lines = lines.map(|l| {
        let runs = l.into_iter().map(|s| CaptionRun {
            text: s.text,
            bold: s.bold,
            italic: s.italic,
            underline: s.underline,
        });
        runs.collect()
    });
    let share = |v: f32| (v / 100.0).clamp(0.0, 1.0);
    Caption {
        lines: lines.collect(),
        left: share(left),
        width: share(width),
        align,
        line: if counted != 0.0 {
            CaptionLine::Row(line as i32)
        } else {
            CaptionLine::At(share(line), line_align)
        },
    }
}

impl Element {
    /// The cues may be others now: ask `media.js`.
    pub(super) fn cues_changed(&mut self) {
        if self.captions.followed {
            self.captions.next = f64::INFINITY;
            self.event("\0cues");
        }
    }

    /// The time is `now` in the file.
    pub(super) fn captions_at(&mut self, now: f64) {
        if now >= self.captions.next {
            self.cues_changed();
        }
    }

    /// How long until the cues change, while it plays.
    pub(super) fn captions_due(&self) -> Option<Duration> {
        let left = (self.captions.next - self.time()) / self.rate.max(0.01);
        left.is_finite()
            .then(|| Duration::from_secs_f64(left.clamp(0.0, 3600.0)))
    }

    /// What is written over the picture.
    pub(super) fn captions_shown(&self) -> Vec<Caption> {
        if !self.video {
            return Vec::new();
        }
        let notice = self.captions.notice.iter().map(|n| n.0.clone());
        let cues = &self.captions.shown;
        let cues = cues.iter().filter(|_| !self.poster && self.ready > NOTHING);
        notice.chain(cues.cloned()).collect()
    }

    /// When the notice goes.
    pub(super) fn notice_ends(&self) -> Option<Instant> {
        Some(self.captions.notice.as_ref()?.1)
    }

    /// Returns whether a notice was there and is gone.
    pub(super) fn drop_notice(&mut self, now: Instant) -> bool {
        let over = self.notice_ends().is_some_and(|t| now >= t);
        if over {
            self.captions.notice = None;
        }
        over
    }
}

impl Page {
    /// What `media.js` found for the time it is.
    pub(crate) fn media_captions(
        &mut self,
        n: NodeId,
        tracks: Option<bool>,
        next: f64,
        shown: Vec<Caption>,
        notice: Option<String>,
    ) {
        let Some(e) = self.media_element(n) else {
            return;
        };
        let c = &mut e.captions;
        c.followed = true;
        let changed = c.tracks != tracks || c.shown != shown || notice.is_some();
        (c.tracks, c.shown, c.next) = (tracks, shown, next);
        if let Some(text) = notice {
            let text = text.replace(['<', '&'], " ");
            let row = caption(&text, [0.0, 100.0, 0.0, 1.0, 0.0, 0.5]);
            c.notice = Some((row, Instant::now() + NOTICE));
        }
        self.paint_dirty |= changed;
    }

    /// A `<track>` came, or its file is another one.
    pub(crate) fn track_changed(&mut self, track: NodeId) {
        let media = self.doc.node(track).parent;
        if let Some(e) = media.and_then(|m| self.media_element(m)) {
            if e.events.back() != Some(&"\0tracks") {
                e.event("\0tracks");
            }
        }
    }
}
