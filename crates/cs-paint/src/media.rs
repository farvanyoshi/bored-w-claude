//! The controls of `<video controls>` and `<audio controls>`: a bar with
//! play, the progress, the time, and the volume. [`parts`] is where
//! everything is, for painting and for the mouse.

use cs_gfx::{Color, RectF};
use cs_layout::Fragment;

use crate::text_mode::Look;
use crate::{Caption, Painter, St};

/// What the controls of one element show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaControls {
    /// Hidden while a video plays and the pointer rests.
    pub shown: bool,
    /// An `<audio>`: the bar is all there is.
    pub audio: bool,
    pub playing: bool,
    /// It would play, but has to wait for the network.
    pub waiting: bool,
    /// Seconds.
    pub time: f64,
    pub duration: Option<f64>,
    /// Downloaded parts, in seconds.
    pub buffered: Vec<(f64, f64)>,
    /// 0 when muted.
    pub volume: f64,
    /// Is there sound to turn down?
    pub sound: bool,
    pub focused: bool,
    /// Subtitles, also without the bar.
    pub captions: Vec<Caption>,
    /// Is there a choice of them, and are they on?
    pub tracks: Option<bool>,
    /// Why it can't be played.
    pub problem: Option<String>,
}

/// The height of the bar in CSS px.
pub const BAR: f32 = 40.0;

/// Where the controls are, in CSS px from the content box's corner. Parts
/// that don't fit are `None`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Parts {
    pub bar: RectF,
    pub play: RectF,
    pub time: Option<RectF>,
    pub progress: Option<RectF>,
    /// The button for subtitles.
    pub captions: Option<RectF>,
    pub mute: Option<RectF>,
    pub volume: Option<RectF>,
}

/// The controls of a box `w` by `h` CSS px large. `cell` is the width of a
/// character in text mode.
pub fn parts(c: &MediaControls, w: f32, h: f32, cell: Option<f32>) -> Parts {
    let bh = BAR.min(h);
    let bar = RectF::new(0.0, h - bh, w, bh);
    let part = |x: f32, w: f32| RectF::new(x, bar.y, w, bh);
    let play = part(4.0, bh.min(w));
    let mut left = play.right();
    let mut right = w - 8.0;
    // what matters most gets room first
    let digits = clock_text(c).chars().count() as f32;
    let tw = digits * cell.unwrap_or(7.0) + 12.0;
    let time = (right - left > tw).then(|| part(left, tw));
    left = time.map_or(left, |t| t.right());
    let mute = (c.sound && right - left > 32.0 + 60.0).then(|| part(right - 32.0, 32.0));
    right = mute.map_or(right, |m| m.x);
    let volume = (mute.is_some() && right - left > 60.0 + 120.0).then(|| part(right - 60.0, 60.0));
    right = volume.map_or(right, |v| v.x - 12.0);
    let captions =
        (c.tracks.is_some() && right - left > 32.0 + 60.0).then(|| part(right - 32.0, 32.0));
    right = captions.map_or(right, |r| r.x - 4.0);
    let progress = (right - left > 24.0).then(|| part(left + 4.0, right - left - 4.0));
    Parts {
        bar,
        play,
        time,
        progress,
        captions,
        mute,
        volume,
    }
}

/// "1:02 / 3:45", or how things stand.
fn clock_text(c: &MediaControls) -> String {
    match c.duration.filter(|d| d.is_finite()) {
        Some(d) => format!("{} / {}", clock(c.time, d), clock(d, d)),
        None => clock(c.time, c.time),
    }
}

/// A time as long as `of` needs it: "0:05", "1:00:05".
fn clock(t: f64, of: f64) -> String {
    let s = t.clamp(0.0, 1e9) as u64;
    if of >= 3600.0 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

impl Painter<'_, '_> {
    pub(crate) fn media_controls(&mut self, f: &Fragment, cb: RectF, st: St) {
        let Some(c) = f.node.and_then(|n| (self.o.media)(n)) else {
            return;
        };
        let sc = self.o.scale;
        let cell = self.cell();
        let a = |v: f32| (v * st.alpha) as u8;
        self.canvas.push_clip(cb.round_out());
        if let Some(why) = &c.problem {
            if !c.audio {
                self.canvas.fill_rect(cb, Color::rgba(24, 24, 24, a(230.0)));
            }
            let lines = [if c.audio { "" } else { "Can't play this" }, why.as_str()];
            let h = 20.0 * sc;
            let mut y = cb.y + (cb.h - h * 2.0) / 2.0;
            for l in lines {
                let ink = if c.audio { 40 } else { 230 };
                let line = RectF::new(cb.x, y, cb.w, h);
                self.media_text(l, line, true, Color::rgba(ink, ink, ink, a(255.0)));
                y += h;
            }
            self.canvas.pop_clip();
            return;
        }
        let bar = if c.shown {
            BAR.min(cb.h / sc) * sc
        } else {
            0.0
        };
        let picture = RectF {
            h: cb.h - bar,
            ..cb
        };
        self.captions(&c.captions, picture, st.alpha);
        if !c.shown {
            self.canvas.pop_clip();
            return;
        }
        let p = parts(&c, cb.w / sc, cb.h / sc, cell.map(|(w, _)| w / sc));
        let dev = |r: RectF| RectF::new(cb.x + r.x * sc, cb.y + r.y * sc, r.w * sc, r.h * sc);
        let (back, ink) = if c.audio {
            (Color::rgba(241, 243, 244, a(255.0)), 32)
        } else {
            (Color::rgba(0, 0, 0, a(170.0)), 255)
        };
        let ink = |v: f32| Color::rgba(ink, ink, ink, a(v));
        if c.audio && cell.is_none() {
            let r = dev(p.bar);
            self.canvas.fill_rounded_rect(r, [r.h / 2.0; 4], back);
        } else {
            self.canvas.fill_rect(dev(p.bar), back);
        }
        // play, pause, or waiting
        let play = dev(p.play);
        if cell.is_some() {
            let s = match (c.playing, c.waiting) {
                (true, true) => "…",
                (true, false) => "‖",
                _ => "▶",
            };
            self.media_text(s, play, true, ink(255.0));
        } else {
            let (cx, cy) = (play.x + play.w / 2.0, play.y + play.h / 2.0);
            let r = 8.0 * sc;
            if c.playing && c.waiting {
                for i in -1..=1 {
                    let d = 4.0 * sc;
                    let dot = RectF::new(cx + i as f32 * 7.0 * sc - d / 2.0, cy - d / 2.0, d, d);
                    self.canvas.fill_rounded_rect(dot, [d / 2.0; 4], ink(255.0));
                }
            } else if c.playing {
                for x in [-0.65, 0.2] {
                    let bar = RectF::new(cx + x * r, cy - r * 0.8, r * 0.45, r * 1.6);
                    self.canvas.fill_rect(bar, ink(255.0));
                }
            } else {
                let from = cx - r * 0.55;
                self.triangle(from, cy, r * 1.4, r * 0.9, ink(255.0));
            }
        }
        if let Some(t) = p.time {
            self.media_text(&clock_text(&c), dev(t), true, ink(255.0));
        }
        let accent = Color::rgba(0, 117, 255, a(255.0));
        let accent = if c.audio {
            accent
        } else {
            Color::rgba(90, 170, 255, a(255.0))
        };
        if let Some(r) = p.progress {
            let of = c.duration.filter(|d| d.is_finite() && *d > 0.0);
            let at = |t: f64| of.map_or(0.0, |d| (t / d).clamp(0.0, 1.0) as f32);
            let r = dev(r);
            self.slider(r, at(c.time), ink(80.0), accent, |p, track| {
                for &(from, to) in &c.buffered {
                    let x = track.x + track.w * at(from);
                    let w = track.w * (at(to) - at(from));
                    let part = RectF::new(x, track.y, w, track.h);
                    p.canvas.fill_rect(part, ink(110.0));
                }
            });
        }
        if let Some(r) = p.captions {
            let on = c.tracks == Some(true);
            let r = dev(r);
            self.media_text("CC", r, on, ink(if on { 255.0 } else { 130.0 }));
            if on && cell.is_none() {
                let line = RectF::new(
                    r.x + r.w / 2.0 - 9.0 * sc,
                    r.y + r.h / 2.0 + 9.0 * sc,
                    18.0 * sc,
                    2.0 * sc,
                );
                self.canvas.fill_rect(line, ink(255.0));
            }
        }
        if let Some(m) = p.mute {
            let r = dev(m);
            if cell.is_some() {
                let s = if c.volume > 0.0 { "♪" } else { "×" };
                self.media_text(s, r, true, ink(255.0));
            } else {
                self.speaker(r, c.volume, ink(255.0));
            }
        }
        if let Some(v) = p.volume {
            let r = dev(v);
            self.slider(r, c.volume as f32, ink(80.0), ink(255.0), |_, _| {});
        }
        if c.focused {
            let r = dev(p.bar);
            let line = RectF::new(r.x, r.y, r.w, (2.0 * sc).round().max(1.0));
            self.canvas.fill_rect(line, accent);
        }
        self.canvas.pop_clip();
    }

    /// A thin track across `r` that is filled up to `at` (0 to 1).
    fn slider(
        &mut self,
        r: RectF,
        at: f32,
        track: Color,
        fill: Color,
        between: impl FnOnce(&mut Self, RectF),
    ) {
        let sc = self.o.scale;
        // in text mode at least one of a cell's halves
        let h = (4.0 * sc).max(self.cell().map_or(0.0, |(_, h)| h / 2.0));
        let line = RectF::new(r.x, r.y + (r.h - h) / 2.0, r.w, h);
        self.canvas.fill_rect(line, track);
        between(self, line);
        let done = RectF {
            w: line.w * at,
            ..line
        };
        self.canvas.fill_rect(done, fill);
        if self.cell().is_none() {
            let d = 12.0 * sc;
            let x = (line.x + done.w - d / 2.0).clamp(line.x - d / 2.0, line.right() - d / 2.0);
            let knob = RectF::new(x, r.y + (r.h - d) / 2.0, d, d);
            self.canvas.fill_rounded_rect(knob, [d / 2.0; 4], fill);
        }
    }

    /// One pointing right, from its left edge.
    fn triangle(&mut self, x: f32, cy: f32, w: f32, half: f32, c: Color) {
        let n = w.ceil().max(1.0) as i32;
        for i in 0..n {
            let h = half * (1.0 - i as f32 / n as f32);
            self.canvas
                .fill_rect(RectF::new(x + i as f32, cy - h, 1.0, 2.0 * h), c);
        }
    }

    fn speaker(&mut self, r: RectF, volume: f64, c: Color) {
        let sc = self.o.scale;
        let (x, cy) = (r.x + r.w / 2.0 - 8.0 * sc, r.y + r.h / 2.0);
        self.canvas
            .fill_rect(RectF::new(x, cy - 3.0 * sc, 4.0 * sc, 6.0 * sc), c);
        let n = (6.0 * sc).ceil() as i32;
        for i in 0..n {
            let h = (3.0 + 5.0 * i as f32 / n as f32) * sc;
            let x = x + 3.0 * sc + i as f32;
            self.canvas
                .fill_rect(RectF::new(x, cy - h, 1.0, 2.0 * h), c);
        }
        // waves, or a dash for none
        if volume <= 0.0 {
            let dash = RectF::new(x + 11.0 * sc, cy - sc, 6.0 * sc, 2.0 * sc);
            self.canvas.fill_rect(dash, c);
            return;
        }
        for (i, h) in [3.0, 6.0].into_iter().enumerate() {
            if i == 0 || volume > 0.5 {
                let x = x + (11.0 + 3.5 * i as f32) * sc;
                let wave = RectF::new(x, cy - h * sc, 1.5 * sc, 2.0 * h * sc);
                self.canvas.fill_rounded_rect(wave, [sc; 4], c);
            }
        }
    }

    /// One line of text in the middle of `r`.
    fn media_text(&mut self, s: &str, r: RectF, bold: bool, c: Color) {
        if let Some((cw, ch)) = self.cell() {
            let room = (r.w / cw) as usize;
            let s: String = s.chars().take(room).collect();
            let w = s.chars().count() as f32 * cw;
            let (x, y) = (r.x + (r.w - w) / 2.0, r.y + (r.h - ch) / 2.0);
            let look = Look {
                bold,
                ..Look::default()
            };
            self.put_text(&s, x, y, c, look);
            return;
        }
        let spec = cs_font::FontSpec {
            families: vec!["sans-serif".into()],
            size: 12.0 * self.o.scale,
            weight: 400,
            italic: false,
            ..cs_font::FontSpec::default()
        };
        let m = self.o.fonts.metrics(&spec);
        let w = self.o.fonts.measure(s, &spec);
        let x = r.x + ((r.w - w) / 2.0).max(0.0);
        let y = r.y + (r.h - m.ascent - m.descent) / 2.0 + m.ascent;
        self.canvas.draw_text(self.o.fonts, s, &spec, x, y, c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(clock(5.9, 100.0), "0:05");
        assert_eq!(clock(65.0, 100.0), "1:05");
        assert_eq!(clock(65.0, 4000.0), "0:01:05");
        assert_eq!(clock(f64::NAN, 1.0), "0:00");
    }

    #[test]
    fn small_boxes_keep_what_matters() {
        let c = MediaControls {
            sound: true,
            duration: Some(60.0),
            ..MediaControls::default()
        };
        let all = parts(&c, 640.0, 360.0, None);
        assert_eq!(all.bar, RectF::new(0.0, 320.0, 640.0, 40.0));
        assert!(all.volume.is_some());
        let mut x = 0.0;
        for r in [Some(all.play), all.time, all.progress, all.volume, all.mute] {
            let r = r.expect("fits");
            assert!(r.x >= x, "{all:?}");
            x = r.right();
        }
        assert!(x <= 640.0);
        let some = parts(&c, 200.0, 100.0, None);
        assert!(some.progress.is_some() && some.volume.is_none());
        let least = parts(&c, 50.0, 20.0, None);
        assert_eq!((least.time, least.progress, least.mute), (None, None, None));
        assert_eq!(least.play.h, 20.0);
    }
}
