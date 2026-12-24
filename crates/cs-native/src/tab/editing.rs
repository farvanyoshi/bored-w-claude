//! Selecting text in the page with the mouse and the keyboard, copying it,
//! and typing into text fields and editable content.

use std::time::{Duration, Instant};

use cs_api::{Key, KeyInput, Motion, MouseInput};
use cs_css::style::UserSelect;
use cs_dom::{NodeId, Point, ROOT};

use super::{is_text_input_type, TabCore};
use crate::fields;
use crate::page::value_of;
use crate::selection::{self, editing_host, Flow, Places, Step};

/// How often the page scrolls while a selection is dragged past its edge.
const DRAG_SCROLL: Duration = Duration::from_millis(50);

/// Selecting with the button held down.
struct Drag {
    /// The field the selection is in, else the page.
    field: Option<NodeId>,
    /// By characters (1), words (2) or paragraphs (3).
    unit: u32,
    /// What the click selected: that stays selected.
    from: Origin,
    /// The pointer moved to where something else is selected.
    moved: bool,
    /// Where the pointer is, and when to scroll next.
    x: f32,
    y: f32,
    scroll_at: Option<Instant>,
}

#[derive(Clone, Copy)]
enum Origin {
    Page(Point, Point),
    Field(usize, usize),
}

/// The selections scripts were told of last.
#[derive(Clone, PartialEq, Default)]
struct Seen {
    page: Option<(Point, Point)>,
    field: Option<(NodeId, usize, usize)>,
}

#[derive(Default)]
pub(super) struct Selecting {
    drag: Option<Drag>,
    /// The column of a caret that goes up and down.
    goal: Option<f32>,
    seen: Seen,
    /// The caret moved: scroll it into view.
    follow: bool,
    /// The keyboard moves a caret through the page.
    pub caret_mode: bool,
}

fn motion(k: &KeyInput) -> Option<(Step, bool)> {
    let word = k.mods.ctrl || k.mods.alt;
    Some(match k.key {
        Key::Left if word => (Step::Word, false),
        Key::Right if word => (Step::Word, true),
        Key::Left => (Step::Character, false),
        Key::Right => (Step::Character, true),
        Key::Up if word => (Step::Paragraph, false),
        Key::Down if word => (Step::Paragraph, true),
        Key::Up => (Step::Line, false),
        Key::Down => (Step::Line, true),
        Key::Home if k.mods.ctrl => (Step::Document, false),
        Key::End if k.mods.ctrl => (Step::Document, true),
        Key::Home => (Step::LineEdge, false),
        Key::End => (Step::LineEdge, true),
        Key::Char('e') if k.mods.ctrl => (Step::LineEdge, true),
        _ => return None,
    })
}

/// The `inputType` of a key that deletes.
fn deletion(k: &KeyInput) -> Option<&'static str> {
    let word = k.mods.ctrl || k.mods.alt;
    Some(match k.key {
        Key::Backspace if word => "deleteWordBackward",
        Key::Backspace => "deleteContentBackward",
        Key::Delete if word => "deleteWordForward",
        Key::Delete => "deleteContentForward",
        Key::Char('w') if k.mods.ctrl => "deleteWordBackward",
        Key::Char('u') if k.mods.ctrl => "deleteSoftLineBackward",
        Key::Char('k') if k.mods.ctrl => "deleteSoftLineForward",
        _ => return None,
    })
}

fn plain_char(k: &KeyInput) -> Option<char> {
    match k.key {
        Key::Char(c) if !k.mods.ctrl && !k.mods.alt && !k.mods.meta => Some(c),
        _ => None,
    }
}

/// Ctrl-Z, and Ctrl-Shift-Z or Ctrl-Y: is it "redo"?
fn undo_key(k: &KeyInput) -> Option<bool> {
    match k.key {
        Key::Char('z' | 'Z') if k.mods.ctrl => Some(k.mods.shift || k.key == Key::Char('Z')),
        Key::Char('y') if k.mods.ctrl => Some(true),
        _ => None,
    }
}

impl TabCore {
    // -------------------------------------------------------- what is where

    /// [`motion`] in `n`, where the left arrow goes on if text starts on the
    /// right.
    fn motion(&self, n: NodeId, k: &KeyInput) -> Option<(Step, bool)> {
        let (by, forward) = motion(k)?;
        let styles = self.page.as_ref().and_then(|p| p.styles.as_ref());
        let rtl = styles.and_then(|s| s.get(n)).is_some_and(|s| s.rtl);
        let turned = rtl && matches!(k.key, Key::Left | Key::Right);
        Some((by, forward != turned))
    }

    /// A field with text that can be selected (it may be read-only).
    pub(super) fn is_text_field(&self, n: NodeId) -> bool {
        let Some(p) = self.page.as_ref() else {
            return false;
        };
        p.doc.attr(n, "disabled").is_none()
            && (p.doc.is(n, "textarea")
                || p.doc.is(n, "input")
                    && is_text_input_type(&self.input_type(n))
                    && !matches!(&*self.input_type(n), "color" | "range"))
    }

    fn focused_field(&self) -> Option<NodeId> {
        self.focus.filter(|&f| self.is_text_field(f))
    }

    /// Editing rich text takes scripts (`edit.js`). (Not [`TabCore::js_on`]:
    /// this is also asked while a script moves the focus.)
    fn can_edit(&self) -> bool {
        self.javascript_enabled() && self.page.as_ref().is_some_and(|p| p.sandbox.scripts)
    }

    /// The editable content with the focus.
    fn focused_host(&self) -> Option<NodeId> {
        let p = self.page.as_ref()?;
        let on = |&f: &NodeId| self.can_edit() && editing_host(&p.doc, f) == Some(f);
        self.focus.filter(on).or_else(|| {
            // `designMode`: the whole document, without a focus
            let at = p.doc.selection.as_ref().filter(|_| p.doc.design_mode)?;
            editing_host(&p.doc, at.focus().node).filter(|_| self.can_edit())
        })
    }

    /// Does typing go into `n`?
    pub(super) fn takes_text(&self, n: NodeId) -> bool {
        let host = |p: &crate::page::Page| editing_host(&p.doc, n) == Some(n);
        self.is_text_control(n) || self.can_edit() && self.page.as_ref().is_some_and(host)
    }

    fn select_page(&mut self, anchor: Point, focus: Point) {
        if let Some(p) = self.page.as_mut() {
            p.doc.select(anchor, focus);
            p.paint_dirty = true;
        }
    }

    /// Put the selection where a newly focused element needs it.
    pub(super) fn focus_selection(&mut self, n: NodeId) {
        if self.is_text_field(n) {
            let Some(p) = self.page.as_mut() else { return };
            p.doc.selection = None;
            if !p.fields.marks.contains_key(&n) {
                let end = value_of(&p.doc, n).len();
                fields::select(p, n, end, end);
            }
        } else if self.focused_host() == Some(n) {
            let Some(p) = self.page.as_mut() else { return };
            let inside = |q: Point| q.node == n || p.doc.is_ancestor(n, q.node);
            let has = p.doc.selection.as_ref();
            if !has.is_some_and(|s| inside(s.anchor()) && inside(s.focus())) {
                let at = p.styles.as_ref().and_then(|st| {
                    let flow = Flow::new(&p.doc, st, n, &[Point::new(n, 0)]);
                    (!flow.items.is_empty()).then(|| flow.point(flow.first_stop()))
                });
                let at = at.unwrap_or(Point::new(n, 0));
                p.doc.select(at, at);
            }
        }
    }

    // -------------------------------------------------------- the mouse

    /// The left button went down on `h` (scripts let it, and the focus is
    /// where it belongs).
    pub(super) fn press_text(&mut self, h: Option<NodeId>, ev: &MouseInput) {
        self.selecting.drag = None;
        self.selecting.goal = None;
        let unit = ev.click_count.clamp(1, 3);
        if !self.is_hidden() {
            self.lay_out();
        }
        let field = self.focused_field().filter(|&f| Some(f) == h);
        let from = match (field, h) {
            (Some(f), _) => self.press_field(f, unit, ev),
            (None, Some(h)) => self.press_page(h, unit, ev),
            _ => None,
        };
        self.selecting.drag = from.map(|from| Drag {
            field,
            unit,
            from,
            moved: false,
            x: ev.x,
            y: ev.y,
            scroll_at: None,
        });
    }

    fn press_field(&mut self, f: NodeId, unit: u32, ev: &MouseInput) -> Option<Origin> {
        let at = self.field_at(f, ev.x, ev.y)?;
        let p = self.page.as_mut()?;
        let (a, b) = match unit {
            1 if ev.mods.shift => (fields::mark(p, f).anchor, at),
            1 => (at, at),
            _ => field_unit(&value_of(&p.doc, f), at, unit),
        };
        fields::select(p, f, a, b);
        Some(match unit {
            1 => Origin::Field(a, a),
            _ => Origin::Field(a, b),
        })
    }

    /// The place in the value of a field under (`x`, `y`) device pixels.
    fn field_at(&self, f: NodeId, x: f32, y: f32) -> Option<usize> {
        let p = self.page.as_ref()?;
        let fonts = self.fonts();
        let fonts = p.fonts.current(&fonts);
        let (t, left, top) = fields::text(p, &fonts, f)?;
        let (dx, dy) = self.doc_point(x, y);
        let scroll = t.limit(fields::mark(p, f).scroll);
        Some(t.at(dx - left + scroll.0, dy - top + scroll.1))
    }

    fn press_page(&mut self, h: NodeId, unit: u32, ev: &MouseInput) -> Option<Origin> {
        let target = self.event_target(Some(h))?;
        let p = self.page.as_ref()?;
        // (controls keep the selection: a button may act on it)
        let control = std::iter::once(target)
            .chain(p.doc.ancestors(target))
            .any(|n| {
                matches!(
                    p.doc.tag(n),
                    Some("button" | "input" | "select" | "textarea" | "video" | "audio")
                )
            });
        let style = p.styles.as_ref().and_then(|s| s.get(target));
        let editable = editing_host(&p.doc, target).is_some();
        let refuses = style.is_some_and(|s| s.user_select == UserSelect::None);
        if control || refuses && !editable {
            return None;
        }
        if self.js_wants("selectstart") {
            let go = self.js_task(|js| js.simple(Some(target), "selectstart", true, true));
            if go == Some(false) {
                return None;
            }
        }
        let (x, y) = self.doc_point(ev.x, ev.y);
        let p = self.page.as_ref()?;
        let at = selection::point_at(p, x, y)?;
        let old = p.doc.selection.as_ref().map(|s| s.anchor());
        let old = old.filter(|a| ev.mods.shift && p.doc.is_connected(a.node));
        let (a, b) = match (unit, old) {
            (1, Some(anchor)) => (anchor, at),
            (1, None) => (at, at),
            _ => self.page_unit(at, unit)?,
        };
        self.select_page(a, b);
        Some(match unit {
            1 => Origin::Page(a, a),
            _ => Origin::Page(a, b),
        })
    }

    /// The word or the paragraph at a point.
    fn page_unit(&self, at: Point, unit: u32) -> Option<(Point, Point)> {
        let p = self.page.as_ref()?;
        let styles = p.styles.as_ref()?;
        let block = selection::block_of(&p.doc, styles, at.node);
        let flow = Flow::new(&p.doc, styles, block, &[at]);
        let i = flow.marks[0];
        let (a, b) = match unit {
            2 => flow.word(i),
            _ => flow.paragraph(i),
        };
        Some((flow.point_after(a), flow.point(b)))
    }

    /// The pointer moved with the button held down.
    pub(super) fn drag_text(&mut self, x: f32, y: f32) {
        let Some(d) = self.selecting.drag.as_mut() else {
            return;
        };
        (d.x, d.y) = (x, y);
        let (field, unit, from) = (d.field, d.unit, d.from);
        let (_, vh) = self.css_size();
        let v = y / self.scale();
        let past = v <= 1.0 || v >= vh - 1.0;
        if let Some(d) = self.selecting.drag.as_mut() {
            let now = Instant::now();
            d.scroll_at = past.then(|| d.scroll_at.unwrap_or(now + DRAG_SCROLL));
        }
        let changed = match (field, from) {
            (Some(f), Origin::Field(a, b)) => self.drag_field(f, unit, (a, b)),
            (_, Origin::Page(a, b)) => self.drag_page(unit, (a, b)),
            _ => None,
        };
        if let (Some(true), Some(d)) = (changed, self.selecting.drag.as_mut()) {
            d.moved = true;
        }
    }

    fn drag_field(&mut self, f: NodeId, unit: u32, (a, b): (usize, usize)) -> Option<bool> {
        let d = self.selecting.drag.as_ref()?;
        let at = self.field_at(f, d.x, d.y)?;
        let p = self.page.as_mut()?;
        let (s, e) = field_unit(&value_of(&p.doc, f), at, unit);
        let (anchor, caret) = if s < a { (b, s) } else { (a, e.max(b)) };
        let old = fields::mark(p, f);
        if (old.anchor, old.caret) == (anchor, caret) {
            return Some(false);
        }
        fields::select(p, f, anchor, caret);
        Some(true)
    }

    fn drag_page(&mut self, unit: u32, (a, b): (Point, Point)) -> Option<bool> {
        let d = self.selecting.drag.as_ref()?;
        let (w, h) = self.css_size();
        let (x, y) = self.doc_point(d.x, d.y);
        let p = self.page.as_ref()?;
        if !p.doc.is_connected(a.node) || !p.doc.is_connected(b.node) {
            return None;
        }
        // the text on show nearest to the pointer
        let x = x.clamp(p.scroll_x, p.scroll_x + w);
        let y = y.clamp(p.scroll_y, p.scroll_y + h - 0.5);
        let at = match editing_host(&p.doc, a.node) {
            Some(host) => Places::new(p)?.nearest_in_host(x, y, Some(host), host),
            None => selection::point_at(p, x, y)?,
        };
        let (s, e) = match unit {
            1 => (at, at),
            _ => self.page_unit(at, unit)?,
        };
        let before = |x: Point, y: Point| p.doc.cmp_points(x, y) == Some(std::cmp::Ordering::Less);
        let (anchor, focus) = match (before(s, a), before(e, b)) {
            (true, _) => (b, s),
            (false, true) => (a, b),
            _ => (a, e),
        };
        let old = p.doc.selection.as_ref();
        if old.is_some_and(|o| (o.anchor(), o.focus()) == (anchor, focus)) {
            return Some(false);
        }
        self.select_page(anchor, focus);
        Some(true)
    }

    /// The button was let go; true if that ended a drag that selected
    /// something (so it isn't a click on a link).
    pub(super) fn release_text(&mut self) -> bool {
        let drag = self.selecting.drag.take();
        drag.is_some_and(|d| d.moved) && !self.selected_text().is_empty()
    }

    /// Scroll on while the pointer is held past the edge of the page.
    pub(super) fn drag_scroll(&mut self) {
        let now = Instant::now();
        let Some(d) = self.selecting.drag.as_mut() else {
            return;
        };
        if !d.scroll_at.is_some_and(|t| t <= now) {
            return;
        }
        d.scroll_at = Some(now + DRAG_SCROLL);
        let (x, y, field) = (d.x, d.y, d.field);
        let (_, vh) = self.css_size();
        let v = y / self.scale();
        let step = match v <= 1.0 {
            true => -(20.0 + (-v).clamp(0.0, 60.0)),
            false => 20.0 + (v - vh).clamp(0.0, 60.0),
        };
        if field.is_none() {
            let from = self.selection_point().map(|p| p.node);
            self.scroll_from(from, 0.0, step);
        }
        self.drag_text(x, y);
    }

    pub(super) fn selecting_wakeup(&self) -> Option<Instant> {
        self.selecting.drag.as_ref().and_then(|d| d.scroll_at)
    }

    // -------------------------------------------------------- the selection

    /// The end of the page's selection that moves.
    fn selection_point(&self) -> Option<Point> {
        let p = self.page.as_ref()?;
        let at = p.doc.selection.as_ref()?.focus();
        p.doc.is_connected(at.node).then_some(at)
    }

    /// The selected text: in the frame or the field with the focus, else in
    /// the page.
    pub fn selected_text(&self) -> String {
        if let Some(n) = self.focused_kid() {
            let t = self.kid(n).map(|k| k.core.selected_text());
            if let Some(t) = t.filter(|t| !t.is_empty()) {
                return t;
            }
        }
        let Some(p) = self.page.as_ref() else {
            return String::new();
        };
        if let Some(f) = self.focused_field() {
            let r = fields::mark(p, f).range();
            // (nobody can copy a password)
            if r.is_empty() || self.input_type(f) == "password" && !p.doc.is(f, "textarea") {
                return String::new();
            }
            return value_of(&p.doc, f)[r].to_string();
        }
        match p.selected_points() {
            Some((a, b)) if a != b => selection::text_between(p, a, b),
            _ => String::new(),
        }
    }

    /// Tell scripts that the selection changed, and show it. Before each
    /// painting.
    pub(super) fn notice_selection(&mut self) {
        // (a listener may change it again)
        for _ in 0..2 {
            let field = self.focused_field();
            let Some(p) = self.page.as_mut() else { return };
            let now = Seen {
                page: p.selected_points().map(|_| {
                    let s = p.doc.selection.as_ref().expect("there is one");
                    (s.anchor(), s.focus())
                }),
                field: field.map(|f| {
                    let m = fields::mark(p, f);
                    (f, m.anchor, m.caret)
                }),
            };
            if now == self.selecting.seen {
                return;
            }
            p.paint_dirty = true;
            let old = std::mem::replace(&mut self.selecting.seen, now.clone());
            if now.page != old.page && self.js_wants("selectionchange") {
                self.js_task(|js| js.simple(Some(ROOT), "selectionchange", false, false));
            }
            if let Some((f, a, b)) = now.field.filter(|_| now.field != old.field) {
                let same = old.field.is_some_and(|o| o.0 == f);
                if a != b && self.js_wants("select") {
                    self.js_task(|js| js.simple(Some(f), "select", true, false));
                }
                if (same || a != b) && self.js_wants("selectionchange") {
                    self.js_task(|js| js.simple(Some(f), "selectionchange", true, false));
                }
            }
        }
    }

    /// After layout: scroll the text of the focused field, or the page, so
    /// that a caret that moved shows.
    pub(super) fn follow_caret(&mut self) {
        let follow = std::mem::take(&mut self.selecting.follow);
        let field = self.focused_field();
        let fonts = self.fonts();
        let Some(p) = self.page.as_mut() else { return };
        if let Some(f) = field {
            let fonts = p.fonts.current(&fonts);
            fields::reveal(p, &fonts, f);
            if follow {
                self.scroll_into_view(f);
            }
            return;
        }
        if !follow {
            return;
        }
        let Some(at) = self.selection_point() else {
            return;
        };
        let rect = |t: &TabCore| {
            let p = t.page.as_ref()?;
            Places::new(p)?.caret_at(at)
        };
        let Some(r) = rect(self) else { return };
        // the scrolled boxes around it, then the page
        let Some(p) = self.page.as_mut() else { return };
        let around: Vec<NodeId> = p.doc.ancestors(at.node).collect();
        for n in around {
            let Some(i) = p.layout.scroll_info(n) else {
                continue;
            };
            let Some((_, top)) = selection::corner(&p.layout, (p.scroll_x, p.scroll_y), n) else {
                continue;
            };
            let Some(b) = p.element_rect(n) else { continue };
            // (the corner has moved up by what it is scrolled)
            let d = match (r.y - top, r.bottom() - top - b.h) {
                (up, _) if up < 0.0 => up,
                (_, down) if down > 0.0 => down,
                _ => 0.0,
            };
            if d != 0.0 && i.user.1 {
                p.scroll_element(n, i.offset.0 as f64, (i.offset.1 + d) as f64);
                break;
            }
        }
        let Some(r) = rect(self) else { return };
        let (vw, vh) = self.css_size();
        let Some(p) = self.page.as_mut() else { return };
        if r.y < p.scroll_y {
            p.scroll_y = r.y - 4.0;
        } else if r.bottom() > p.scroll_y + vh {
            p.scroll_y = r.bottom() - vh + 4.0;
        } else {
            return;
        }
        p.clamp_scroll(vw, vh);
        p.paint_dirty = true;
    }

    // -------------------------------------------------------- the keyboard

    /// What a key does to the selection, or to the text with the focus;
    /// false when it does neither.
    pub(super) fn text_key(&mut self, k: &KeyInput) -> bool {
        match k.key {
            Key::Char('c') if k.mods.ctrl => return self.copy(false),
            Key::Char('x') if k.mods.ctrl => return self.copy(true),
            _ => {}
        }
        if let Some(f) = self.focused_field() {
            return self.field_key(f, k);
        }
        if let Some(host) = self.focused_host() {
            return self.host_key(host, k);
        }
        if k.mods.ctrl && k.key == Key::Char('a') {
            self.select_all();
            return true;
        }
        // Shift with an arrow extends a selection
        match motion(k) {
            Some((by, forward)) if k.mods.shift && self.selection_point().is_some() => {
                self.move_point(by, forward, true, 1);
                true
            }
            _ => false,
        }
    }

    fn select_all(&mut self) {
        let host = self.focused_host();
        let Some(p) = self.page.as_ref() else { return };
        let Some(root) = host.or(p.doc.body()) else {
            return;
        };
        let end = Point::new(root, p.doc.length(root));
        self.select_page(Point::new(root, 0), end);
    }

    /// Move the end of the page's selection, and its start too unless
    /// `extend`.
    fn move_point(&mut self, by: Step, forward: bool, extend: bool, times: usize) {
        if !self.is_hidden() {
            self.lay_out();
        }
        let mut goal = self.selecting.goal.take();
        let Some(p) = self.page.as_ref() else { return };
        let Some((start, end)) = p.selected_points() else {
            return;
        };
        let sel = p.doc.selection.as_ref().expect("there is one");
        let (anchor, mut at) = (sel.anchor(), sel.focus());
        if !extend && start != end && matches!(by, Step::Character) {
            // a selection collapses to its end
            at = if forward { end } else { start };
        } else {
            for _ in 0..times {
                at = selection::step_from(p, at, by, forward, &mut goal).unwrap_or(at);
            }
        }
        self.selecting.goal = goal;
        self.select_page(if extend { anchor } else { at }, at);
        self.selecting.follow = true;
    }

    /// Keyboard selection by the shell: a caret in the page.
    pub fn caret_mode(&mut self, on: bool) {
        if let Some(n) = self.focused_kid() {
            self.with_kid(n, |c| c.caret_mode(on));
            return;
        }
        self.selecting.caret_mode = on;
        self.mark_paint();
        if !on || self.selection_point().is_some() {
            return;
        }
        // at the first text on show
        let Some(p) = self.page.as_ref() else { return };
        if let Some(at) = selection::first_shown(p, self.css_size()) {
            self.select_page(at, at);
        }
    }

    pub fn move_caret(&mut self, by: Motion, forward: bool, extend: bool) {
        if let Some(n) = self.focused_kid() {
            self.with_kid(n, |c| c.move_caret(by, forward, extend));
            return;
        }
        let (by, times) = match by {
            Motion::Character => (Step::Character, 1),
            Motion::Word => (Step::Word, 1),
            Motion::Line => (Step::Line, 1),
            Motion::LineEdge => (Step::LineEdge, 1),
            Motion::Paragraph => (Step::Paragraph, 1),
            Motion::Page => (Step::Line, 10),
            Motion::Document => (Step::Document, 1),
        };
        self.move_point(by, forward, extend, times);
    }

    pub fn clear_selection(&mut self) {
        if let Some(n) = self.focused_kid() {
            self.with_kid(n, |c| c.clear_selection());
        }
        if let Some(p) = self.page.as_mut() {
            p.doc.selection = None;
            p.paint_dirty = true;
        }
    }

    // -------------------------------------------------------- the clipboard

    /// Copy or cut what is selected; false if nothing is.
    fn copy(&mut self, cut: bool) -> bool {
        let text = self.selected_text();
        let field = self.focused_field();
        let ty = if cut { "cut" } else { "copy" };
        // (without a listener there is nothing to ask the page)
        let own = match self.js_wants(ty) {
            true => self.js_task(|js| js.clipboard(field, ty, &text)).flatten(),
            false => None,
        };
        let out = own.clone().unwrap_or(text);
        if out.is_empty() {
            return own.is_some();
        }
        cs_api::push_copy(&mut self.events, out);
        if cut && own.is_none() {
            if let Some(f) = field {
                let r = self.page.as_ref().map(|p| fields::mark(p, f).range());
                self.change_field(f, "deleteByCut", None, r.unwrap_or_default());
            } else if let Some(h) = self.focused_host() {
                self.edit_host(h, "deleteByCut", None);
            }
        }
        true
    }

    /// Text the user pasted.
    pub(super) fn paste(&mut self, text: &str) {
        let field = self.focused_field();
        let Some(target) = field.or(self.focused_host()).or(self.focus) else {
            return;
        };
        if self.js_wants("paste") {
            let done = self.js_task(|js| js.clipboard(Some(target), "paste", text));
            if done.flatten().is_some() {
                return;
            }
        }
        // (the listener may have moved the focus)
        let Some(f) = self.focused_field() else {
            if let Some(h) = self.focused_host() {
                self.edit_host(h, "insertFromPaste", Some(text));
            }
            return;
        };
        let textarea = self.page.as_ref().is_some_and(|p| p.doc.is(f, "textarea"));
        let text = match textarea {
            true => text.replace("\r\n", "\n").replace('\r', "\n"),
            false => text.replace("\r\n", " ").replace(['\r', '\n'], " "),
        };
        let r = self.page.as_ref().map(|p| fields::mark(p, f).range());
        self.change_field(f, "insertFromPaste", Some(&text), r.unwrap_or_default());
    }

    // -------------------------------------------------------- editable content

    fn edit_host(&mut self, host: NodeId, ty: &str, data: Option<&str>) {
        if !self.is_hidden() {
            self.lay_out();
        }
        self.selecting.goal = None;
        self.js_task(|js| js.edit(host, ty, data));
        self.selecting.follow = true;
    }

    fn host_key(&mut self, host: NodeId, k: &KeyInput) -> bool {
        let format = match k.key {
            Key::Char('b') if k.mods.ctrl => Some("formatBold"),
            Key::Char('i') if k.mods.ctrl => Some("formatItalic"),
            _ => None,
        };
        let undo = undo_key(k).map(|redo| match redo {
            true => "historyRedo",
            false => "historyUndo",
        });
        if let Some(c) = plain_char(k) {
            self.edit_host(host, "insertText", Some(c.encode_utf8(&mut [0; 4])));
        } else if let Some(ty) = format.or(undo).or(deletion(k)) {
            self.edit_host(host, ty, None);
        } else if k.key == Key::Enter {
            let ty = match k.mods.shift {
                true => "insertLineBreak",
                false => "insertParagraph",
            };
            self.edit_host(host, ty, None);
        } else if let Some((by, forward)) = self.motion(host, k) {
            self.move_point(by, forward, k.mods.shift, 1);
        } else if matches!(k.key, Key::PageUp | Key::PageDown) {
            self.move_point(Step::Line, k.key == Key::PageDown, k.mods.shift, 10);
        } else if k.key == Key::Char('a') && k.mods.ctrl {
            self.select_all();
        } else {
            return false;
        }
        true
    }

    // -------------------------------------------------------- text fields

    fn field_key(&mut self, f: NodeId, k: &KeyInput) -> bool {
        let editable = self.is_text_control(f);
        let Some(p) = self.page.as_ref() else {
            return false;
        };
        let textarea = p.doc.is(f, "textarea");
        let v = value_of(&p.doc, f);
        let m = fields::mark(p, f);
        let r = m.range();
        if let Some(c) = plain_char(k).filter(|_| editable) {
            self.change_field(f, "insertText", Some(c.encode_utf8(&mut [0; 4])), r);
        } else if let Some(ty) = deletion(k).filter(|_| editable) {
            let to = match (r.is_empty(), ty) {
                (false, _) => r,
                (_, "deleteContentBackward") => prev(&v, m.caret)..m.caret,
                (_, "deleteContentForward") => m.caret..next(&v, m.caret),
                (_, "deleteWordBackward") => fields::word_step(&v, m.caret, false)..m.caret,
                (_, "deleteWordForward") => m.caret..fields::word_step(&v, m.caret, true),
                (_, "deleteSoftLineBackward") => self.field_edge(f, m.caret, false)..m.caret,
                _ => m.caret..self.field_edge(f, m.caret, true),
            };
            if !to.is_empty() {
                self.change_field(f, ty, None, to);
            }
        } else if let Some(redo) = undo_key(k).filter(|_| editable) {
            self.undo_field(f, redo);
        } else if k.key == Key::Enter {
            if textarea && editable {
                self.change_field(f, "insertLineBreak", Some("\n"), r);
            } else if !textarea {
                let form = self.form_of(f);
                self.request_submit(form, None);
            }
        } else if k.key == Key::Char('a') && k.mods.ctrl {
            self.select_field(f, 0, v.len());
        } else if let Some((by, forward)) = self.motion(f, k) {
            self.move_in_field(f, by, forward, k.mods.shift, 1);
        } else if textarea && matches!(k.key, Key::PageUp | Key::PageDown) {
            self.move_in_field(f, Step::Line, k.key == Key::PageDown, k.mods.shift, 10);
        } else {
            return false;
        }
        true
    }

    fn select_field(&mut self, f: NodeId, anchor: usize, caret: usize) {
        self.selecting.goal = None;
        if let Some(p) = self.page.as_mut() {
            fields::select(p, f, anchor, caret);
        }
        self.selecting.follow = true;
    }

    /// The start or the end of the line at `at`.
    fn field_edge(&self, f: NodeId, at: usize, end: bool) -> usize {
        let text = |p: &crate::page::Page| {
            let fonts = p.fonts.current(&self.fonts());
            fields::text(p, &fonts, f)
        };
        match self.page.as_ref().and_then(text) {
            Some((t, ..)) => t.line_edge(at, end),
            None => at,
        }
    }

    fn move_in_field(&mut self, f: NodeId, by: Step, forward: bool, extend: bool, times: usize) {
        if !self.is_hidden() {
            self.lay_out();
        }
        let mut goal = self.selecting.goal.take();
        let Some(p) = self.page.as_ref() else { return };
        let v = value_of(&p.doc, f);
        let m = fields::mark(p, f);
        let r = m.range();
        let mut at = m.caret;
        let edge = if forward { v.len() } else { 0 };
        let mut kept = None;
        match by {
            Step::Character if !extend && !r.is_empty() => {
                at = if forward { r.end } else { r.start };
            }
            Step::Character if forward => at = next(&v, at),
            Step::Character => at = prev(&v, at),
            Step::Word => at = fields::word_step(&v, at, forward),
            Step::LineEdge => at = self.field_edge(f, at, forward),
            Step::Paragraph | Step::ParagraphEdge => {
                at = match forward {
                    true => v[at..].find('\n').map_or(edge, |i| (at + i + 1).min(edge)),
                    false => v[..at]
                        .trim_end_matches('\n')
                        .rfind('\n')
                        .map_or(0, |i| i + 1),
                }
            }
            Step::Document => at = edge,
            Step::Line => {
                let fonts = p.fonts.current(&self.fonts());
                if let Some((t, ..)) = fields::text(p, &fonts, f) {
                    let x = *goal.get_or_insert(t.caret(at).0);
                    for _ in 0..times {
                        at = t.line_step(at, forward, x).unwrap_or(edge);
                    }
                    kept = goal;
                }
            }
        }
        self.select_field(f, if extend { m.anchor } else { at }, at);
        self.selecting.goal = kept;
    }

    fn undo_field(&mut self, f: NodeId, redo: bool) {
        let ty = if redo { "historyRedo" } else { "historyUndo" };
        if !self.before_input(f, None, ty) {
            return;
        }
        let Some((v, m)) = self.page.as_mut().and_then(|p| fields::undo(p, f, redo)) else {
            return;
        };
        self.set_value(f, v);
        self.select_field(f, m.anchor, m.caret);
        self.js_task(|js| js.input(f, None, ty));
    }

    /// The `beforeinput` event; false when a listener canceled it.
    fn before_input(&mut self, f: NodeId, data: Option<&str>, ty: &str) -> bool {
        !self.js_wants("beforeinput")
            || self.js_task(|js| js.before_input(f, data, ty)) != Some(false)
    }

    /// Replace a part of a field's value as the user asked: with the events
    /// for it, and what can be undone.
    fn change_field(
        &mut self,
        f: NodeId,
        ty: &str,
        data: Option<&str>,
        range: std::ops::Range<usize>,
    ) {
        let shown = data.filter(|_| ty != "insertLineBreak");
        if !self.is_text_control(f) || !self.before_input(f, shown, ty) {
            return;
        }
        let Some(p) = self.page.as_mut() else { return };
        let old = value_of(&p.doc, f);
        // (a listener may have changed it)
        let cut = |i: usize| {
            (0..=i.min(old.len()))
                .rev()
                .find(|&i| old.is_char_boundary(i))
        };
        let end = cut(range.end).unwrap_or(0);
        let start = cut(range.start).unwrap_or(0).min(end);
        let mut text = data.unwrap_or_default().to_string();
        let max = p.doc.attr(f, "maxlength").and_then(|m| m.parse().ok());
        if let Some(max) = max {
            let rest = cs_dom::utf16_len(&old) - cs_dom::utf16_len(&old[start..end]);
            let room = usize::saturating_sub(max, rest);
            text.truncate(cs_dom::byte_at(&text, room));
        }
        if text.is_empty() && start == end {
            return;
        }
        let typing = ty == "insertText";
        fields::remember(p, f, typing);
        let mut v = old;
        v.replace_range(start..end, &text);
        let at = start + text.len();
        self.set_value(f, v);
        self.select_field(f, at, at);
        if let Some(p) = self.page.as_mut().filter(|_| typing) {
            fields::typed(p, f, at);
        }
        if self.js_on() {
            let shown = shown.map(|_| text.as_str());
            self.js_task(|js| js.input(f, shown, ty));
        }
    }
}

fn prev(s: &str, i: usize) -> usize {
    s[..i].char_indices().last().map_or(0, |(j, _)| j)
}

fn next(s: &str, i: usize) -> usize {
    s[i..].chars().next().map_or(i, |c| i + c.len_utf8())
}

/// The word or the line of a field's value around `at`; just `at` for a
/// single click.
fn field_unit(v: &str, at: usize, unit: u32) -> (usize, usize) {
    match unit {
        1 => (at, at),
        2 => {
            // (after the last character: what it belongs to)
            let on = if at == v.len() { prev(v, at) } else { at };
            let r = fields::word(v, on);
            (r.start, r.end)
        }
        _ => {
            let start = v[..at].rfind('\n').map_or(0, |i| i + 1);
            (start, v[at..].find('\n').map_or(v.len(), |i| at + i))
        }
    }
}
