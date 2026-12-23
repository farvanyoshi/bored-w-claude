//! A Chromium tab implementing [`cs_api::Tab`].

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use cef::*;
use cs_api::cert::CertProblem;
use cs_api::{
    DialogResponse, KeyInput, Motion, MouseButton, MouseInput, MouseKind, Rect as CsRect, Tab,
    TabEvent, TextCells, TextRun, Viewport,
};

use crate::bridge;
use crate::cdp;
use crate::client::{Env, Shared, Stage, TabShared};
use crate::dialogs;
use crate::hints;
use crate::keys;

pub struct CefTab {
    shared: Shared,
    next_eval: u64,
    buttons: u32,
    /// Keyboard selection shows only its caret, one selected character.
    caret_fresh: bool,
}

/// How every error page's address starts; the failed URL follows the `#`.
const ERROR_PAGE: &str = "data:text/html;charset=utf-8,%3C%21doctype%20html%3E%3Cmeta%20charset%3Dutf-8%3E%3Ctitle%3EError%3C%2Ftitle%3E";

/// A small HTML page shown when a navigation fails.
pub fn error_page(url: &str, code: i32, text: &str) -> String {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let what = match CertProblem::from_chromium(code) {
        Some(p) => p.page(&esc(url.split('/').nth(2).unwrap_or(url))),
        None => format!(
            "<h2>Could not load page</h2><p><code>{}</code></p><p>{} (error {code})</p>",
            esc(url),
            esc(text)
        ),
    };
    let html = format!("<body style='font:16px sans-serif;margin:3em;color:#333'>{what}</body>");
    format!(
        "{ERROR_PAGE}{}#{}",
        percent_encode(&html),
        percent_encode(url)
    )
}

/// The URL that failed, if `shown` is the address of an [`error_page`].
pub fn failed_url(shown: &str) -> Option<String> {
    let (_, url) = shown.strip_prefix(ERROR_PAGE)?.split_once('#')?;
    Some(bridge::percent_decode(url))
}

/// Chromium zoom levels are logarithmic: factor = 1.2^level.
pub fn apply_zoom(host: &BrowserHost, zoom: f32) {
    let level = (zoom as f64).ln() / 1.2f64.ln();
    if (host.zoom_level() - level).abs() > 1e-3 {
        host.set_zoom_level(level);
    }
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~ ".contains(&b) {
            out.push(if b == b' ' { ' ' } else { b as char });
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out.replace(' ', "%20")
}

impl CefTab {
    pub(crate) fn new(shared: Shared) -> CefTab {
        CefTab {
            shared,
            next_eval: 1,
            buttons: 0,
            caret_fresh: false,
        }
    }

    fn browser(&self) -> Option<Browser> {
        self.shared.borrow().browser.clone()
    }

    fn host(&self) -> Option<BrowserHost> {
        self.browser().and_then(|b| b.host())
    }

    /// Editing keys with Ctrl do nothing in Chromium on a Mac, which expects
    /// Cmd, a key that terminals keep for themselves.
    fn edit_command(&self, ev: &KeyInput) {
        let cs_api::Key::Char(c) = ev.key else { return };
        let frame = self.browser().and_then(|b| b.focused_frame());
        let Some(frame) = frame.filter(|_| ev.mods.ctrl && !ev.mods.alt) else {
            return;
        };
        match c {
            'a' => frame.select_all(),
            'c' => frame.copy(),
            'v' => frame.paste(),
            'x' => frame.cut(),
            'y' => frame.redo(),
            'z' if ev.mods.shift => frame.redo(),
            'z' => frame.undo(),
            _ => {}
        }
    }

    fn main_frame(&self) -> Option<cef::Frame> {
        self.browser().and_then(|b| b.main_frame())
    }

    /// The pointer during a drag that started in the page. Chromium gets no
    /// mouse events then, only what a window system would tell a drop target.
    fn drag(&mut self, host: &BrowserHost, ev: &MouseInput, me: &MouseEvent) -> bool {
        let (mut data, allowed, entered) = {
            let mut sh = self.shared.borrow_mut();
            let Some(d) = &mut sh.drag else { return false };
            let over = !matches!(ev.kind, MouseKind::Leave);
            let entered = std::mem::replace(&mut d.entered, over);
            (Clone::clone(&d.data), d.allowed, entered)
        };
        if matches!(ev.kind, MouseKind::Leave) {
            if entered {
                host.drag_target_drag_leave();
            }
            return true;
        }
        if !entered {
            host.drag_target_drag_enter(Some(&mut data), Some(me), allowed);
        }
        host.drag_target_drag_over(Some(me), allowed);
        if matches!(ev.kind, MouseKind::Up(MouseButton::Left)) {
            host.drag_target_drop(Some(me));
            let op = self.shared.borrow_mut().drag.take().map(|d| d.op);
            host.drag_source_ended_at(me.x, me.y, op.unwrap_or_default());
            host.drag_source_system_drag_ended();
        }
        true
    }

    fn commit_text(&self, text: &str) {
        // "no range": CEF ignores the call without one
        let none = Range {
            from: u32::MAX,
            to: u32::MAX,
        };
        if let Some(host) = self.host() {
            host.ime_commit_text(Some(&CefString::from(text)), Some(&none), 0);
        }
    }

    fn mouse_event(&self, ev: &MouseInput) -> MouseEvent {
        let scale = self.shared.borrow().viewport.scale.max(0.01);
        let mut m = keys::flags(&ev.mods);
        if ev.buttons & 1 != 0 {
            m |= keys::LEFT_BUTTON;
        }
        if ev.buttons & 2 != 0 {
            m |= keys::MIDDLE_BUTTON;
        }
        if ev.buttons & 4 != 0 {
            m |= keys::RIGHT_BUTTON;
        }
        MouseEvent {
            x: (ev.x / scale).floor() as i32,
            y: (ev.y / scale).floor() as i32,
            modifiers: m,
        }
    }
}

impl Tab for CefTab {
    fn engine_name(&self) -> &'static str {
        "cef"
    }

    fn url(&self) -> String {
        self.shared.borrow().url.clone()
    }

    fn title(&self) -> String {
        self.shared.borrow().title.clone()
    }

    fn failed(&self) -> bool {
        self.shared.borrow().error_page
    }

    fn navigate(&mut self, url: &str) {
        let blank = self.shared.borrow().stage == Stage::Blank;
        match self.main_frame().filter(|_| !blank) {
            Some(f) => {
                self.shared.borrow_mut().url = url.to_string();
                f.load_url(Some(&CefString::from(url)));
            }
            None => self.shared.borrow_mut().pending_url = Some(url.to_string()),
        }
    }

    fn go_back(&mut self) {
        if let Some(b) = self.browser() {
            b.go_back();
        }
    }

    fn go_forward(&mut self) {
        if let Some(b) = self.browser() {
            b.go_forward();
        }
    }

    fn reload(&mut self, ignore_cache: bool) {
        let failed = {
            let sh = self.shared.borrow();
            sh.error_page.then(|| sh.url.clone())
        };
        if let Some(url) = failed {
            return self.navigate(&url);
        }
        if let Some(b) = self.browser() {
            if ignore_cache {
                b.reload_ignore_cache();
            } else {
                b.reload();
            }
        }
    }

    fn stop(&mut self) {
        if let Some(b) = self.browser() {
            b.stop_load();
        }
    }

    fn resize(&mut self, viewport: Viewport) {
        let scale_changed = {
            let mut sh = self.shared.borrow_mut();
            let changed = sh.viewport.scale != viewport.scale;
            sh.viewport = viewport;
            changed
        };
        if let Some(h) = self.host() {
            if scale_changed {
                h.notify_screen_info_changed();
            }
            h.was_resized();
            h.invalidate(PaintElementType::VIEW);
        }
    }

    fn set_active(&mut self, active: bool) {
        self.shared.borrow_mut().active = active;
        if let Some(h) = self.host() {
            h.was_hidden(if active { 0 } else { 1 });
            h.set_focus(if active { 1 } else { 0 });
            if active {
                h.invalidate(PaintElementType::VIEW);
            }
        }
        if active {
            let mut sh = self.shared.borrow_mut();
            let b = sh.frame.bounds();
            sh.damage.push(b);
        }
    }

    fn mouse(&mut self, ev: &MouseInput) {
        let Some(host) = self.host() else { return };
        let me = self.mouse_event(ev);
        if self.drag(&host, ev, &me) {
            return;
        }
        let button = |b: MouseButton| match b {
            MouseButton::Left => Some(MouseButtonType::LEFT),
            MouseButton::Middle => Some(MouseButtonType::MIDDLE),
            MouseButton::Right => Some(MouseButtonType::RIGHT),
            _ => None,
        };
        if matches!(ev.kind, MouseKind::Down(_) | MouseKind::Up(_)) {
            self.shared.borrow_mut().user_acted = Some(Instant::now());
        }
        match ev.kind {
            MouseKind::Move => host.send_mouse_move_event(Some(&me), 0),
            MouseKind::Leave => host.send_mouse_move_event(Some(&me), 1),
            MouseKind::Down(b) => {
                if let Some(t) = button(b) {
                    self.buttons |= 1 << t.get_raw();
                    host.set_focus(1);
                    host.send_mouse_click_event(Some(&me), t, 0, ev.click_count.max(1) as i32);
                }
            }
            MouseKind::Up(b) => {
                if let Some(t) = button(b) {
                    self.buttons &= !(1 << t.get_raw());
                    host.send_mouse_click_event(Some(&me), t, 1, ev.click_count.max(1) as i32);
                }
            }
            MouseKind::Wheel { dx, dy } => {
                // Chromium: positive delta scrolls up/left.
                let scale = self.shared.borrow().viewport.scale;
                let css = |d: f32| -(d / scale).round() as i32;
                host.send_mouse_wheel_event(Some(&me), css(dx), css(dy));
            }
        }
    }

    fn key(&mut self, ev: &KeyInput) {
        let Some(host) = self.host() else { return };
        if ev.key != cs_api::Key::Escape {
            self.shared.borrow_mut().user_acted = Some(Instant::now());
        }
        if ev.key == cs_api::Key::Escape && host.is_fullscreen() != 0 {
            // browsers end full screen themselves; the page cannot refuse
            return host.exit_fullscreen(0);
        }
        // Chromium's own clipboard is not the terminal's
        if ev.mods.ctrl && matches!(ev.key, cs_api::Key::Char('c' | 'x')) {
            let text = self.selected_text();
            let cuts = self.shared.borrow().editable;
            if !text.is_empty() && (cuts || ev.key == cs_api::Key::Char('c')) {
                let mut sh = self.shared.borrow_mut();
                sh.key_copied = Some(text.clone());
                cs_api::push_copy(&mut sh.events, text);
            }
        }
        match keys::key_events(ev) {
            Some(events) => {
                for e in events {
                    host.send_key_event(Some(&e));
                }
                if cfg!(target_os = "macos") {
                    self.edit_command(ev);
                }
            }
            None => {
                if let cs_api::Key::Char(c) = ev.key {
                    let mut b = [0u8; 4];
                    self.commit_text(c.encode_utf8(&mut b));
                }
            }
        }
    }

    fn insert_text(&mut self, text: &str) {
        self.commit_text(text);
    }

    fn selected_text(&self) -> String {
        self.shared.borrow().selected.clone()
    }

    fn caret_mode(&mut self, on: bool) {
        self.caret_fresh = on && self.selected_text().is_empty();
        if on {
            cdp::run(&self.shared, cdp::Job::Caret(cdp::Caret::Show));
        }
    }

    fn move_caret(&mut self, by: Motion, forward: bool, extend: bool) {
        let fresh = std::mem::replace(&mut self.caret_fresh, !extend);
        let c = cdp::Caret::Move {
            by,
            forward,
            extend,
            fresh,
        };
        cdp::run(&self.shared, cdp::Job::Caret(c));
    }

    fn clear_selection(&mut self) {
        cdp::run(&self.shared, cdp::Job::Caret(cdp::Caret::Clear));
    }

    fn set_zoom(&mut self, zoom: f32) {
        let zoom = zoom.clamp(0.25, 5.0);
        self.shared.borrow_mut().zoom = zoom;
        if let Some(h) = self.host() {
            apply_zoom(&h, zoom);
        }
    }

    fn zoom(&self) -> f32 {
        self.shared.borrow().zoom
    }

    fn find(&mut self, query: &str, forward: bool, find_next: bool) {
        if let Some(h) = self.host() {
            h.find(
                Some(&CefString::from(query)),
                forward as i32,
                0,
                find_next as i32,
            );
        }
    }

    fn stop_find(&mut self, clear_selection: bool) {
        if let Some(h) = self.host() {
            h.stop_finding(clear_selection as i32);
        }
    }

    fn eval_js(&mut self, code: &str) -> u64 {
        let id = self.next_eval;
        self.next_eval += 1;
        cdp::eval(&self.shared, id, code);
        id
    }

    fn request_hints(&mut self) {
        hints::find(&self.shared);
    }

    fn respond_dialog(&mut self, id: u64, response: DialogResponse) {
        dialogs::respond(&self.shared, id, response);
    }

    fn frame(&self) -> cs_api::FrameGuard<'_> {
        Box::new(std::cell::Ref::map(self.shared.borrow(), |s| &s.frame))
    }

    fn take_damage(&mut self) -> Vec<CsRect> {
        std::mem::take(&mut self.shared.borrow_mut().damage)
    }

    fn poll_events(&mut self) -> Vec<TabEvent> {
        let mut sh = self.shared.borrow_mut();
        dialogs::take_sign_ins(&mut sh);
        drop(sh);
        hints::give_up_waiting(&self.shared);
        let mut sh = self.shared.borrow_mut();
        std::mem::take(&mut sh.events)
    }

    fn set_text_cells(&mut self, cells: Option<TextCells>) {
        {
            let mut sh = self.shared.borrow_mut();
            if sh.text_cells == cells {
                return;
            }
            sh.text_cells = cells;
            sh.show_text(Vec::new());
        }
        cdp::show_text(&self.shared);
    }

    fn text_runs(&self) -> Arc<Vec<TextRun>> {
        self.shared.borrow().text.clone()
    }

    fn close(&mut self) {
        self.shared.borrow_mut().closing = true;
        if let Some(h) = self.host() {
            h.close_browser(1);
        }
    }
}

impl Drop for CefTab {
    fn drop(&mut self) {
        if !self.shared.borrow().closed {
            self.close();
        }
    }
}

/// Create the shared state for a new tab.
pub(crate) fn new_shared(viewport: Viewport, url: &str, env: Rc<Env>) -> Shared {
    Rc::new(RefCell::new(TabShared::new(viewport, url, env)))
}

#[cfg(test)]
mod tests {
    use super::{error_page, failed_url};

    #[test]
    fn error_pages_name_the_failed_url() {
        let url = "https://a.b/c?d=é#e%20f";
        let page = error_page(url, -105, "ERR_NAME_NOT_RESOLVED");
        assert_eq!(failed_url(&page).as_deref(), Some(url));
        assert_eq!(failed_url("data:text/html,x#y"), None);
        assert_eq!(failed_url(url), None);
        let page = error_page(url, -202, "ERR_CERT_AUTHORITY_INVALID");
        assert_eq!(failed_url(&page).as_deref(), Some(url));
        assert!(page.contains("not%20safe") && page.contains("%3Cb%3Ea.b%3C%2Fb%3E"));
    }
}
