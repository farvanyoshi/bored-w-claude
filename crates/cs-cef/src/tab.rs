//! A Chromium tab implementing [`cs_api::Tab`].

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use cef::*;
use cs_api::{
    DialogResponse, KeyInput, MouseButton, MouseInput, MouseKind, Rect as CsRect, Tab, TabEvent,
    TextCells, TextRun, Viewport,
};

use crate::bridge;
use crate::client::{Shared, TabShared};
use crate::keys;
use crate::textmode;

pub struct CefTab {
    shared: Shared,
    next_eval: u64,
    buttons: u32,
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
    let html = format!(
        "<body style='font:16px sans-serif;margin:3em;color:#333'>\
         <h2>Could not load page</h2><p><code>{}</code></p><p>{} (error {})</p></body>",
        esc(url),
        esc(text),
        code
    );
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
        }
    }

    fn browser(&self) -> Option<Browser> {
        self.shared.borrow().browser.clone()
    }

    fn host(&self) -> Option<BrowserHost> {
        self.browser().and_then(|b| b.host())
    }

    fn main_frame(&self) -> Option<cef::Frame> {
        self.browser().and_then(|b| b.main_frame())
    }

    fn run_js(&self, code: &str) {
        if let Some(f) = self.main_frame() {
            f.execute_java_script(
                Some(&CefString::from(code)),
                Some(&CefString::from("cellsurf://bridge")),
                1,
            );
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

    fn navigate(&mut self, url: &str) {
        match self.main_frame() {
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
        let button = |b: MouseButton| match b {
            MouseButton::Left => Some(MouseButtonType::LEFT),
            MouseButton::Middle => Some(MouseButtonType::MIDDLE),
            MouseButton::Right => Some(MouseButtonType::RIGHT),
            _ => None,
        };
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
                // Chromium: positive delta scrolls up/left; 120 = one notch.
                host.send_mouse_wheel_event(Some(&me), -dx * 120, -dy * 120);
            }
        }
    }

    fn key(&mut self, ev: &KeyInput) {
        let Some(host) = self.host() else { return };
        match keys::key_events(ev) {
            Some(events) => {
                for e in events {
                    host.send_key_event(Some(&e));
                }
            }
            None => {
                if let cs_api::Key::Char(c) = ev.key {
                    let mut b = [0u8; 4];
                    host.ime_commit_text(Some(&CefString::from(&*c.encode_utf8(&mut b))), None, 0);
                }
            }
        }
    }

    fn insert_text(&mut self, text: &str) {
        if let Some(host) = self.host() {
            host.ime_commit_text(Some(&CefString::from(text)), None, 0);
        }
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
        let token = self.shared.borrow().token.clone();
        self.run_js(&bridge::eval_snippet(&token, id, code));
        id
    }

    fn request_hints(&mut self) {
        let token = self.shared.borrow().token.clone();
        self.run_js(&bridge::hints_snippet(&token));
    }

    fn respond_dialog(&mut self, id: u64, response: DialogResponse) {
        let cb = self.shared.borrow_mut().dialogs.remove(&id);
        if let Some(cb) = cb {
            match response {
                DialogResponse::Accept(text) => {
                    let t = text.unwrap_or_default();
                    cb.cont(1, Some(&CefString::from(t.as_str())));
                }
                DialogResponse::Cancel => cb.cont(0, None),
            }
        }
    }

    fn frame(&self) -> cs_api::FrameGuard<'_> {
        Box::new(std::cell::Ref::map(self.shared.borrow(), |s| &s.frame))
    }

    fn take_damage(&mut self) -> Vec<CsRect> {
        std::mem::take(&mut self.shared.borrow_mut().damage)
    }

    fn poll_events(&mut self) -> Vec<TabEvent> {
        std::mem::take(&mut self.shared.borrow_mut().events)
    }

    fn set_text_cells(&mut self, cells: Option<TextCells>) {
        let script = {
            let mut sh = self.shared.borrow_mut();
            if sh.text_cells == cells {
                return;
            }
            sh.text_cells = cells;
            sh.show_text(Vec::new());
            textmode::snippet(&sh.token, cells)
        };
        self.run_js(&script);
    }

    fn text_runs(&self) -> Arc<Vec<TextRun>> {
        self.shared.borrow().text.clone()
    }

    fn close(&mut self) {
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
pub(crate) fn new_shared(
    viewport: Viewport,
    url: &str,
    token: String,
    download_dir: std::path::PathBuf,
) -> Shared {
    Rc::new(RefCell::new(TabShared::new(
        viewport,
        url,
        token,
        download_dir,
    )))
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
    }
}
