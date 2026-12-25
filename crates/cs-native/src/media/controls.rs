//! The user at a media element's controls: the mouse on the bar that
//! `cs-paint` draws (`cs_paint::media_parts`), and keys while the element
//! has the focus.

use std::time::{Duration, Instant};

use cs_api::{Key, KeyInput};
use cs_dom::NodeId;
use cs_paint::{media_parts, MediaControls};

use super::{Element, Store, CURRENT, NOTHING};
use crate::page::Page;

/// The controls of a playing video hide after this long without the mouse.
const REST: Duration = Duration::from_secs(3);
/// Seconds that an arrow key skips.
const SKIP: f64 = 5.0;

/// Something that is dragged.
#[derive(Clone, Copy, PartialEq)]
enum Slider {
    Progress,
    Volume,
}

#[derive(Default)]
pub(super) struct Ui {
    drag: Option<(NodeId, Slider)>,
    /// Where the button went up, for the click that follows; `None` after
    /// a drag.
    click: Option<(f32, f32)>,
    /// The button that went up had dragged something: no click.
    dragged: bool,
    /// The width of a character in text mode (CSS px).
    cell: Option<f32>,
    /// The element with the focus.
    focus: Option<NodeId>,
}

impl Ui {
    /// When controls hide next.
    pub fn due(&self, all: &Store) -> Option<Instant> {
        let hiding = all.elements.values().filter(|e| e.bar && e.hides());
        let hide = hiding.filter_map(|e| Some(e.pointed? + REST));
        let notices = all.elements.values().filter_map(Element::notice_ends);
        hide.chain(notices).min()
    }
}

impl Element {
    /// May its controls hide by now or later?
    fn hides(&self) -> bool {
        self.video && !self.paused
    }

    fn shows_controls(&self, now: Instant) -> bool {
        !self.hides() || self.pointed.is_some_and(|t| t + REST > now)
    }
}

impl Page {
    pub(crate) fn has_media_controls(&self, n: NodeId) -> bool {
        self.media.elements.contains_key(&n) && self.doc.attr(n, "controls").is_some()
    }

    /// What the controls of `n` show, or why it can't be played.
    pub(crate) fn media_controls(&self, n: NodeId) -> Option<MediaControls> {
        let e = self.media.elements.get(&n)?;
        let controls = self.doc.attr(n, "controls").is_some();
        let failed = e.why.is_some() && e.picture.is_none();
        let captions = e.captions_shown();
        if !controls && !(failed && e.video) && captions.is_empty() {
            return None;
        }
        Some(MediaControls {
            captions,
            tracks: e.captions.tracks,
            shown: controls && e.bar,
            audio: !e.video,
            playing: !e.paused,
            waiting: e.ready <= CURRENT,
            time: e.time(),
            duration: e.duration,
            buffered: e.buffered(),
            volume: if e.muted { 0.0 } else { e.volume },
            sound: e.audio != Some(false),
            focused: self.media.ui.focus == Some(n),
            problem: e.why.clone().filter(|_| failed),
        })
    }

    pub(super) fn tick_controls(&mut self, now: Instant) {
        for (n, e) in &mut self.media.elements {
            self.paint_dirty |= e.drop_notice(now);
            let bar = e.shows_controls(now);
            if bar != e.bar {
                e.bar = bar;
                self.paint_dirty |= self.doc.attr(*n, "controls").is_some();
            }
        }
    }

    /// The focus and the size of a character, for painting.
    pub(crate) fn media_look(&mut self, focus: Option<NodeId>, cell: Option<f32>) {
        self.media.ui.focus = focus;
        self.media.ui.cell = cell;
    }

    /// The window's point (`x`, `y`) (CSS px) in the content box of `n`,
    /// and that box's size.
    fn media_point(&mut self, n: NodeId, x: f32, y: f32) -> Option<(f32, f32, f32, f32)> {
        let [bx, by, w, h] = *self.media.visible.get(&n)?;
        let (geometry, layout) = self.geometry();
        let f = geometry.first(layout, n)?;
        let edge = |i: usize| f.border[i] + f.padding[i];
        let (top, right, bottom, left) = (edge(0), edge(1), edge(2), edge(3));
        Some((
            x - bx - left,
            y - by - top,
            (w - left - right).max(0.0),
            (h - top - bottom).max(0.0),
        ))
    }

    /// The mouse moved to (`x`, `y`) over `over`.
    pub(crate) fn media_mouse_move(&mut self, over: Option<NodeId>, x: f32, y: f32) {
        if let Some((n, slider)) = self.media.ui.drag {
            self.media_slide(n, slider, x, y);
        }
        if let Some(e) = over.and_then(|n| self.media.elements.get_mut(&n)) {
            e.pointed = Some(Instant::now());
        }
    }

    pub(crate) fn media_mouse_down(&mut self, n: NodeId, x: f32, y: f32) {
        if !self.has_media_controls(n) {
            return;
        }
        let Some((px, py, w, h)) = self.media_point(n, x, y) else {
            return;
        };
        let Some(c) = self.media_controls(n) else {
            return;
        };
        let p = media_parts(&c, w, h, self.media.ui.cell);
        let on = |r: Option<cs_gfx::RectF>| {
            r.is_some_and(|r| {
                px >= r.x - 6.0 && px < r.right() + 6.0 && py >= r.y && py < r.bottom()
            })
        };
        let slider = if on(p.progress) {
            Slider::Progress
        } else if on(p.volume) {
            Slider::Volume
        } else {
            return;
        };
        self.media.ui.drag = Some((n, slider));
        self.media_slide(n, slider, x, y);
    }

    /// The button went up; a click may follow.
    pub(crate) fn media_mouse_up(&mut self, x: f32, y: f32) {
        let dragged = self.media.ui.drag.take().is_some();
        self.media.ui.dragged = dragged;
        self.media.ui.click = (!dragged).then_some((x, y));
    }

    fn media_slide(&mut self, n: NodeId, slider: Slider, x: f32, y: f32) {
        let Some((px, _, w, h)) = self.media_point(n, x, y) else {
            return;
        };
        let Some(c) = self.media_controls(n) else {
            return;
        };
        let p = media_parts(&c, w, h, self.media.ui.cell);
        let part = match slider {
            Slider::Progress => p.progress,
            Slider::Volume => p.volume,
        };
        let Some(r) = part.filter(|r| r.w > 0.0) else {
            return;
        };
        let at = ((px - r.x) / r.w).clamp(0.0, 1.0) as f64;
        match slider {
            Slider::Progress => {
                if let (Some(d), Some(e)) = (c.duration, self.media.elements.get_mut(&n)) {
                    if d.is_finite() {
                        e.seek(at * d);
                    }
                }
            }
            Slider::Volume => {
                self.media_volume(n, at);
                self.media_mute(n, at == 0.0);
            }
        }
        self.paint_dirty = true;
    }

    /// The default action of a click on `n`.
    pub(crate) fn media_click(&mut self, n: NodeId) {
        let click = self.media.ui.click.take();
        if std::mem::take(&mut self.media.ui.dragged) || !self.has_media_controls(n) {
            return;
        }
        let at = click.and_then(|(x, y)| self.media_point(n, x, y));
        let (Some((x, y, w, h)), Some(c)) = (at, self.media_controls(n)) else {
            return self.media_toggle(n);
        };
        let p = media_parts(&c, w, h, self.media.ui.cell);
        let inside = |r: cs_gfx::RectF| x >= r.x && x < r.right() && y >= r.y && y < r.bottom();
        if p.mute.is_some_and(inside) {
            self.media_mute(n, c.volume > 0.0);
        } else if p.captions.is_some_and(inside) {
            if let Some(e) = self.media.elements.get_mut(&n) {
                e.event("\0captions");
            }
        } else if !inside(p.bar) || inside(p.play) {
            self.media_toggle(n);
        }
    }

    fn media_toggle(&mut self, n: NodeId) {
        let Some(e) = self.media.elements.get_mut(&n) else {
            return;
        };
        e.pointed = Some(Instant::now());
        if e.paused {
            // (the user may start what the page may not)
            let _ = self.media_play(n, true);
        } else {
            e.pause();
        }
        self.paint_dirty = true;
    }

    /// A key while `n` has the focus; false if it means nothing here.
    pub(crate) fn media_key(&mut self, n: NodeId, k: &KeyInput) -> bool {
        if !self.has_media_controls(n) || k.mods.ctrl || k.mods.alt || k.mods.meta {
            return false;
        }
        let Some(e) = self.media.elements.get_mut(&n) else {
            return false;
        };
        e.pointed = Some(Instant::now());
        let (volume, muted) = (e.volume, e.muted);
        let to = |e: &Element, d: f64| e.time() + d;
        match k.key {
            Key::Char(' ' | 'k') | Key::Enter => self.media_toggle(n),
            Key::Char('m') => self.media_mute(n, !muted),
            Key::Char('c') if e.captions.tracks.is_some() => e.event("\0captions"),
            Key::Left | Key::Right | Key::Home | Key::End if e.ready > NOTHING => {
                let t = match k.key {
                    Key::Left => to(e, -SKIP),
                    Key::Right => to(e, SKIP),
                    Key::Home => 0.0,
                    _ => e.duration.unwrap_or(0.0),
                };
                e.seek(t);
            }
            Key::Up | Key::Down => {
                let step = if k.key == Key::Up { 0.1 } else { -0.1 };
                self.media_volume(n, ((volume + step) * 10.0).round().clamp(0.0, 10.0) / 10.0);
                if step > 0.0 {
                    self.media_mute(n, false);
                }
            }
            _ => return false,
        }
        self.paint_dirty = true;
        true
    }
}
