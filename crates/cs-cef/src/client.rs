//! The CEF `Client` and all per-browser handlers. Every handler holds the
//! tab's [`Shared`] state; callbacks only record what happened (pixels,
//! events) and never call back into CEF while holding the borrow.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use cef::*;
use cs_api::{
    CursorShape, DialogKind, DialogRequest, DownloadInfo, Frame as CsFrame, LogLevel,
    Rect as CsRect, TabEvent, TextCells, TextRun, Viewport,
};

/// State shared between a tab and its CEF handlers (main thread only).
pub struct TabShared {
    pub viewport: Viewport,
    /// Pristine view pixels (as painted by Chromium).
    pub view: CsFrame,
    /// What the shell sees: view + popup widget composited.
    pub frame: CsFrame,
    pub popup_rect: CsRect,
    pub popup_visible: bool,
    pub popup: CsFrame,
    pub damage: Vec<CsRect>,
    pub events: Vec<TabEvent>,
    pub browser: Option<Browser>,
    pub url: String,
    pub title: String,
    pub closed: bool,
    pub token: String,
    pub dialogs: HashMap<u64, JsdialogCallback>,
    pub next_dialog: u64,
    pub painted: bool,
    pub download_dir: std::path::PathBuf,
    /// Zoom factor. Chromium keeps zoom per host, so it is applied again at
    /// every navigation.
    pub zoom: f32,
    pub active: bool,
    /// A navigation asked for before Chromium had created the browser.
    pub pending_url: Option<String>,
    /// The tab shows our error page for `url`.
    pub error_page: bool,
    /// Text mode: the grid, and the page's text.
    pub text_cells: Option<TextCells>,
    pub text: Arc<Vec<TextRun>>,
}

pub type Shared = Rc<RefCell<TabShared>>;

impl TabShared {
    pub fn new(
        viewport: Viewport,
        url: &str,
        token: String,
        download_dir: std::path::PathBuf,
    ) -> TabShared {
        TabShared {
            viewport,
            view: CsFrame::new(viewport.width, viewport.height),
            frame: CsFrame::new(viewport.width, viewport.height),
            popup_rect: CsRect::default(),
            popup_visible: false,
            popup: CsFrame::default(),
            damage: vec![CsRect::new(
                0,
                0,
                viewport.width as i32,
                viewport.height as i32,
            )],
            events: Vec::new(),
            browser: None,
            url: url.to_string(),
            title: String::new(),
            closed: false,
            token,
            dialogs: HashMap::new(),
            next_dialog: 1,
            painted: false,
            download_dir,
            zoom: 1.0,
            active: true,
            pending_url: None,
            error_page: false,
            text_cells: None,
            text: Arc::default(),
        }
    }

    /// New text to show (text mode).
    pub fn show_text(&mut self, runs: Vec<TextRun>) {
        self.text = Arc::new(runs);
        let all = self.frame.bounds();
        self.damage.push(all);
    }

    /// Rebuild `frame` = `view` (+ popup) inside `r`.
    fn compose(&mut self, r: CsRect) {
        let r = r.intersect(&self.frame.bounds());
        if r.is_empty() {
            return;
        }
        let part = self.view.crop(r);
        self.frame.blit(&part, r.x, r.y);
        if self.popup_visible && !self.popup.pixels.is_empty() {
            let pr = self.popup_rect;
            let overlap = pr.intersect(&r);
            if !overlap.is_empty() {
                let sub = self.popup.crop(overlap.translate(-pr.x, -pr.y));
                self.frame.blit(&sub, overlap.x, overlap.y);
            }
        }
        self.damage.push(r);
    }
}

fn s(v: Option<&CefString>) -> String {
    v.map(|s| s.to_string()).unwrap_or_default()
}

/// `dir/name`, or `dir/stem (n).ext` when that is taken: Chromium would
/// overwrite the file.
fn unused_path(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let first = dir.join(name);
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    std::iter::once(first)
        .chain((1..).map(|n| dir.join(format!("{stem} ({n}){ext}"))))
        .find(|p| !p.exists())
        .unwrap()
}

fn cursor_shape(t: CursorType) -> CursorShape {
    match t {
        CursorType::HAND => CursorShape::Pointer,
        CursorType::IBEAM | CursorType::VERTICALTEXT => CursorShape::Text,
        CursorType::CROSS | CursorType::CELL => CursorShape::Crosshair,
        CursorType::WAIT => CursorShape::Wait,
        CursorType::PROGRESS => CursorShape::Progress,
        CursorType::HELP => CursorShape::Help,
        CursorType::MOVE | CursorType::MIDDLEPANNING => CursorShape::Move,
        CursorType::NOTALLOWED | CursorType::NODROP => CursorShape::NotAllowed,
        CursorType::EASTRESIZE
        | CursorType::WESTRESIZE
        | CursorType::EASTWESTRESIZE
        | CursorType::COLUMNRESIZE => CursorShape::ResizeEW,
        CursorType::NORTHRESIZE
        | CursorType::SOUTHRESIZE
        | CursorType::NORTHSOUTHRESIZE
        | CursorType::ROWRESIZE => CursorShape::ResizeNS,
        CursorType::NORTHEASTRESIZE
        | CursorType::SOUTHWESTRESIZE
        | CursorType::NORTHEASTSOUTHWESTRESIZE => CursorShape::ResizeNESW,
        CursorType::NORTHWESTRESIZE
        | CursorType::SOUTHEASTRESIZE
        | CursorType::NORTHWESTSOUTHEASTRESIZE => CursorShape::ResizeNWSE,
        CursorType::GRAB => CursorShape::Grab,
        CursorType::GRABBING => CursorShape::Grabbing,
        CursorType::ZOOMIN => CursorShape::ZoomIn,
        CursorType::ZOOMOUT => CursorShape::ZoomOut,
        CursorType::NONE => CursorShape::None,
        _ => CursorShape::Default,
    }
}

wrap_render_handler! {
    pub struct OsrRenderHandler {
        shared: Shared,
    }

    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(rect) = rect {
                let vp = self.shared.borrow().viewport;
                rect.x = 0;
                rect.y = 0;
                rect.width = vp.css_width() as i32;
                rect.height = vp.css_height() as i32;
            }
        }

        fn screen_info(&self, _browser: Option<&mut Browser>, screen_info: Option<&mut ScreenInfo>) -> ::std::os::raw::c_int {
            let Some(info) = screen_info else { return 0 };
            let vp = self.shared.borrow().viewport;
            let r = Rect { x: 0, y: 0, width: vp.css_width() as i32, height: vp.css_height() as i32 };
            info.device_scale_factor = vp.scale;
            info.depth = 24;
            info.depth_per_component = 8;
            info.rect = r.clone();
            info.available_rect = r;
            1
        }

        fn screen_point(
            &self,
            _browser: Option<&mut Browser>,
            view_x: ::std::os::raw::c_int,
            view_y: ::std::os::raw::c_int,
            screen_x: Option<&mut ::std::os::raw::c_int>,
            screen_y: Option<&mut ::std::os::raw::c_int>
        ) -> ::std::os::raw::c_int {
            if let (Some(x), Some(y)) = (screen_x, screen_y) {
                *x = view_x;
                *y = view_y;
                return 1;
            }
            0
        }

        fn on_popup_show(&self, _browser: Option<&mut Browser>, show: ::std::os::raw::c_int) {
            let mut sh = self.shared.borrow_mut();
            sh.popup_visible = show != 0;
            if show == 0 {
                let r = sh.popup_rect;
                sh.popup = CsFrame::default();
                sh.compose(r);
            }
        }

        fn on_popup_size(&self, _browser: Option<&mut Browser>, rect: Option<&Rect>) {
            if let Some(r) = rect {
                let mut sh = self.shared.borrow_mut();
                let sc = sh.viewport.scale;
                let old = sh.popup_rect;
                sh.popup_rect = CsRect::new(
                    (r.x as f32 * sc).round() as i32,
                    (r.y as f32 * sc).round() as i32,
                    (r.width as f32 * sc).round() as i32,
                    (r.height as f32 * sc).round() as i32,
                );
                sh.compose(old);
            }
        }

        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            type_: PaintElementType,
            dirty_rects: Option<&[Rect]>,
            buffer: *const u8,
            width: ::std::os::raw::c_int,
            height: ::std::os::raw::c_int
        ) {
            if buffer.is_null() || width <= 0 || height <= 0 {
                return;
            }
            let (w, h) = (width as u32, height as u32);
            // SAFETY: CEF guarantees `buffer` holds width*height*4 bytes for
            // the duration of this call.
            let pixels = unsafe { std::slice::from_raw_parts(buffer, (w * h * 4) as usize) };
            let mut sh = self.shared.borrow_mut();
            sh.painted = true;
            if type_ == PaintElementType::POPUP {
                let mut f = CsFrame::new(w, h);
                f.copy_from_bgra(pixels, w, h, f.bounds());
                sh.popup = f;
                let r = CsRect::new(sh.popup_rect.x, sh.popup_rect.y, w as i32, h as i32);
                sh.popup_rect = r;
                sh.compose(r);
                return;
            }
            if sh.view.width != w || sh.view.height != h {
                sh.view.resize(w, h);
                sh.frame.resize(w, h);
                let full = sh.view.bounds();
                sh.view.copy_from_bgra(pixels, w, h, full);
                sh.compose(full);
                return;
            }
            let rects: Vec<CsRect> = match dirty_rects {
                Some(rs) if !rs.is_empty() => rs.iter().map(|r| CsRect::new(r.x, r.y, r.width, r.height)).collect(),
                _ => vec![sh.view.bounds()],
            };
            for r in rects {
                sh.view.copy_from_bgra(pixels, w, h, r);
                sh.compose(r);
            }
        }

        fn on_virtual_keyboard_requested(&self, _browser: Option<&mut Browser>, input_mode: TextInputMode) {
            let editable = input_mode != TextInputMode::NONE;
            self.shared.borrow_mut().events.push(TabEvent::EditableFocus(editable));
        }
    }
}

wrap_display_handler! {
    pub struct OsrDisplayHandler {
        shared: Shared,
    }

    impl DisplayHandler {
        fn on_address_change(&self, browser: Option<&mut Browser>, frame: Option<&mut Frame>, url: Option<&CefString>) {
            let main = frame.map(|f| f.is_main() != 0).unwrap_or(true);
            if main {
                let shown = s(url);
                let failed = crate::tab::failed_url(&shown);
                let zoom = {
                    let mut sh = self.shared.borrow_mut();
                    sh.error_page = failed.is_some();
                    let u = failed.unwrap_or(shown);
                    sh.url = u.clone();
                    sh.events.push(TabEvent::UrlChanged(u));
                    sh.zoom
                };
                if let Some(h) = browser.and_then(|b| b.host()) {
                    crate::tab::apply_zoom(&h, zoom);
                }
            }
        }

        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            let t = s(title);
            let mut sh = self.shared.borrow_mut();
            sh.title = t.clone();
            sh.events.push(TabEvent::TitleChanged(t));
        }

        fn on_status_message(&self, _browser: Option<&mut Browser>, value: Option<&CefString>) {
            let v = s(value);
            self.shared.borrow_mut().events.push(TabEvent::StatusText(if v.is_empty() { None } else { Some(v) }));
        }

        fn on_console_message(
            &self,
            _browser: Option<&mut Browser>,
            level: LogSeverity,
            message: Option<&CefString>,
            source: Option<&CefString>,
            line: ::std::os::raw::c_int
        ) -> ::std::os::raw::c_int {
            let msg = s(message);
            let mut sh = self.shared.borrow_mut();
            if let Some(rest) = msg.strip_prefix(sh.token.as_str()) {
                if let Some(runs) = crate::textmode::parse(rest) {
                    sh.show_text(runs);
                    return 1;
                }
                if let Some(ev) = crate::bridge::parse(rest) {
                    sh.events.push(ev);
                }
                return 1;
            }
            let level = if level == LogSeverity::ERROR || level == LogSeverity::FATAL {
                LogLevel::Error
            } else if level == LogSeverity::WARNING {
                LogLevel::Warn
            } else if level == LogSeverity::VERBOSE {
                LogLevel::Debug
            } else {
                LogLevel::Info
            };
            sh.events.push(TabEvent::Console { level, message: msg, source: s(source), line: line.max(0) as u32 });
            1
        }

        fn on_loading_progress_change(&self, _browser: Option<&mut Browser>, progress: f64) {
            self.shared.borrow_mut().events.push(TabEvent::Progress(progress as f32));
        }

        fn on_cursor_change(
            &self,
            _browser: Option<&mut Browser>,
            _cursor: ::std::os::raw::c_ulong,
            type_: CursorType,
            _custom_cursor_info: Option<&CursorInfo>
        ) -> ::std::os::raw::c_int {
            self.shared.borrow_mut().events.push(TabEvent::Cursor(cursor_shape(type_)));
            1
        }

        fn on_tooltip(&self, _browser: Option<&mut Browser>, text: Option<&mut CefString>) -> ::std::os::raw::c_int {
            let t = text.map(|t| t.to_string()).unwrap_or_default();
            if !t.is_empty() {
                self.shared.borrow_mut().events.push(TabEvent::StatusText(Some(t)));
            }
            1
        }
    }
}

wrap_load_handler! {
    pub struct OsrLoadHandler {
        shared: Shared,
    }

    impl LoadHandler {
        fn on_load_start(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _transition_type: TransitionType
        ) {
            let Some(f) = frame.filter(|f| f.is_main() != 0) else { return };
            let script = {
                let mut sh = self.shared.borrow_mut();
                if sh.text_cells.is_none() {
                    return;
                }
                sh.show_text(Vec::new());
                crate::textmode::snippet(&sh.token, sh.text_cells)
            };
            f.execute_java_script(Some(&CefString::from(script.as_str())), Some(&CefString::from("cellsurf://text")), 1);
        }

        fn on_loading_state_change(
            &self,
            _browser: Option<&mut Browser>,
            is_loading: ::std::os::raw::c_int,
            can_go_back: ::std::os::raw::c_int,
            can_go_forward: ::std::os::raw::c_int
        ) {
            self.shared.borrow_mut().events.push(TabEvent::LoadingState {
                loading: is_loading != 0,
                can_go_back: can_go_back != 0,
                can_go_forward: can_go_forward != 0,
            });
        }

        fn on_load_error(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            error_code: Errorcode,
            error_text: Option<&CefString>,
            failed_url: Option<&CefString>
        ) {
            let main = frame.as_ref().map(|f| f.is_main() != 0).unwrap_or(false);
            let code = error_code.get_raw();
            // ERR_ABORTED (-3): navigation replaced/cancelled — not an error.
            if !main || code == -3 {
                return;
            }
            let (url, text) = (s(failed_url), s(error_text));
            self.shared.borrow_mut().events.push(TabEvent::LoadError { url: url.clone(), code, text: text.clone() });
            if let Some(f) = frame {
                let page = crate::tab::error_page(&url, code, &text);
                f.load_url(Some(&CefString::from(page.as_str())));
            }
        }
    }
}

wrap_life_span_handler! {
    pub struct OsrLifeSpanHandler {
        shared: Shared,
    }

    impl LifeSpanHandler {
        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: ::std::os::raw::c_int,
            target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            target_disposition: WindowOpenDisposition,
            _user_gesture: ::std::os::raw::c_int,
            _popup_features: Option<&PopupFeatures>,
            _window_info: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _no_javascript_access: Option<&mut ::std::os::raw::c_int>
        ) -> ::std::os::raw::c_int {
            let url = s(target_url);
            if !url.is_empty() {
                let background = target_disposition == WindowOpenDisposition::NEW_BACKGROUND_TAB;
                self.shared.borrow_mut().events.push(TabEvent::OpenTab { url, background });
            }
            1 // cancel: the shell opens a tab of its own
        }

        fn on_after_created(&self, browser: Option<&mut Browser>) {
            let Some(b) = browser else { return };
            let (zoom, active, pending) = {
                let mut sh = self.shared.borrow_mut();
                sh.browser = Some(b.clone());
                (sh.zoom, sh.active, sh.pending_url.take())
            };
            // what the shell asked for before the browser existed
            if let Some(h) = b.host() {
                crate::tab::apply_zoom(&h, zoom);
                if !active {
                    h.was_hidden(1);
                }
            }
            if let (Some(url), Some(f)) = (pending, b.main_frame()) {
                f.load_url(Some(&CefString::from(url.as_str())));
            }
        }

        fn do_close(&self, _browser: Option<&mut Browser>) -> ::std::os::raw::c_int {
            0
        }

        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            let mut sh = self.shared.borrow_mut();
            sh.closed = true;
            sh.browser = None;
            sh.dialogs.clear();
        }
    }
}

wrap_jsdialog_handler! {
    pub struct OsrJsDialogHandler {
        shared: Shared,
    }

    impl JsdialogHandler {
        fn on_jsdialog(
            &self,
            _browser: Option<&mut Browser>,
            origin_url: Option<&CefString>,
            dialog_type: JsdialogType,
            message_text: Option<&CefString>,
            default_prompt_text: Option<&CefString>,
            callback: Option<&mut JsdialogCallback>,
            _suppress_message: Option<&mut ::std::os::raw::c_int>
        ) -> ::std::os::raw::c_int {
            let Some(cb) = callback else { return 0 };
            let kind = if dialog_type == JsdialogType::CONFIRM {
                DialogKind::Confirm
            } else if dialog_type == JsdialogType::PROMPT {
                DialogKind::Prompt { default: s(default_prompt_text) }
            } else {
                DialogKind::Alert
            };
            let mut sh = self.shared.borrow_mut();
            let id = sh.next_dialog;
            sh.next_dialog += 1;
            sh.dialogs.insert(id, cb.clone());
            sh.events.push(TabEvent::Dialog(DialogRequest { id, kind, message: s(message_text), origin: s(origin_url) }));
            1
        }

        fn on_before_unload_dialog(
            &self,
            _browser: Option<&mut Browser>,
            message_text: Option<&CefString>,
            _is_reload: ::std::os::raw::c_int,
            callback: Option<&mut JsdialogCallback>
        ) -> ::std::os::raw::c_int {
            let Some(cb) = callback else { return 0 };
            let mut sh = self.shared.borrow_mut();
            let id = sh.next_dialog;
            sh.next_dialog += 1;
            sh.dialogs.insert(id, cb.clone());
            let origin = sh.url.clone();
            sh.events.push(TabEvent::Dialog(DialogRequest { id, kind: DialogKind::BeforeUnload, message: s(message_text), origin }));
            1
        }
    }
}

wrap_context_menu_handler! {
    pub struct OsrContextMenuHandler {
        shared: Shared,
    }

    impl ContextMenuHandler {
        fn on_before_context_menu(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _params: Option<&mut ContextMenuParams>,
            model: Option<&mut MenuModel>
        ) {
            // The shell draws its own context menu.
            if let Some(m) = model {
                m.clear();
            }
        }
    }
}

wrap_find_handler! {
    pub struct OsrFindHandler {
        shared: Shared,
    }

    impl FindHandler {
        fn on_find_result(
            &self,
            _browser: Option<&mut Browser>,
            _identifier: ::std::os::raw::c_int,
            count: ::std::os::raw::c_int,
            _selection_rect: Option<&Rect>,
            active_match_ordinal: ::std::os::raw::c_int,
            final_update: ::std::os::raw::c_int
        ) {
            self.shared.borrow_mut().events.push(TabEvent::FindResult {
                active: active_match_ordinal.max(0) as u32,
                total: count.max(0) as u32,
                final_update: final_update != 0,
            });
        }
    }
}

wrap_request_handler! {
    pub struct OsrRequestHandler {
        shared: Shared,
    }

    impl RequestHandler {
        fn on_render_process_terminated(
            &self,
            _browser: Option<&mut Browser>,
            _status: TerminationStatus,
            error_code: ::std::os::raw::c_int,
            error_string: Option<&CefString>
        ) {
            let msg = format!("renderer exited ({error_code}): {}", s(error_string));
            self.shared.borrow_mut().events.push(TabEvent::Crashed(msg));
        }
    }
}

wrap_download_handler! {
    pub struct OsrDownloadHandler {
        shared: Shared,
    }

    impl DownloadHandler {
        fn can_download(
            &self,
            _browser: Option<&mut Browser>,
            _url: Option<&CefString>,
            _request_method: Option<&CefString>
        ) -> ::std::os::raw::c_int {
            1
        }

        fn on_before_download(
            &self,
            _browser: Option<&mut Browser>,
            _download_item: Option<&mut DownloadItem>,
            suggested_name: Option<&CefString>,
            callback: Option<&mut BeforeDownloadCallback>
        ) -> ::std::os::raw::c_int {
            let Some(cb) = callback else { return 0 };
            let dir = self.shared.borrow().download_dir.clone();
            let _ = std::fs::create_dir_all(&dir);
            let mut name = s(suggested_name).replace(['/', '\\'], "_");
            if name.is_empty() {
                name = "download".into();
            }
            let path = unused_path(&dir, &name);
            cb.cont(Some(&CefString::from(path.to_string_lossy().as_ref())), 0);
            1
        }

        fn on_download_updated(
            &self,
            _browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            _callback: Option<&mut DownloadItemCallback>
        ) {
            let Some(item) = download_item else { return };
            let info = DownloadInfo {
                id: item.id(),
                url: CefString::from(&item.url()).to_string(),
                path: CefString::from(&item.full_path()).to_string(),
                received: item.received_bytes(),
                total: item.total_bytes(),
                complete: item.is_complete() != 0,
                canceled: item.is_canceled() != 0,
            };
            self.shared.borrow_mut().events.push(TabEvent::Download(info));
        }
    }
}

wrap_client! {
    pub struct OsrClient {
        render: RenderHandler,
        display: DisplayHandler,
        load: LoadHandler,
        life_span: LifeSpanHandler,
        jsdialog: JsdialogHandler,
        context_menu: ContextMenuHandler,
        find: FindHandler,
        request: RequestHandler,
        download: DownloadHandler,
    }

    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> { Some(self.render.clone()) }
        fn display_handler(&self) -> Option<DisplayHandler> { Some(self.display.clone()) }
        fn load_handler(&self) -> Option<LoadHandler> { Some(self.load.clone()) }
        fn life_span_handler(&self) -> Option<LifeSpanHandler> { Some(self.life_span.clone()) }
        fn jsdialog_handler(&self) -> Option<JsdialogHandler> { Some(self.jsdialog.clone()) }
        fn context_menu_handler(&self) -> Option<ContextMenuHandler> { Some(self.context_menu.clone()) }
        fn find_handler(&self) -> Option<FindHandler> { Some(self.find.clone()) }
        fn request_handler(&self) -> Option<RequestHandler> { Some(self.request.clone()) }
        fn download_handler(&self) -> Option<DownloadHandler> { Some(self.download.clone()) }
    }
}

/// Build a client whose handlers all share `shared`.
pub fn make_client(shared: &Shared) -> Client {
    OsrClient::new(
        OsrRenderHandler::new(shared.clone()),
        OsrDisplayHandler::new(shared.clone()),
        OsrLoadHandler::new(shared.clone()),
        OsrLifeSpanHandler::new(shared.clone()),
        OsrJsDialogHandler::new(shared.clone()),
        OsrContextMenuHandler::new(shared.clone()),
        OsrFindHandler::new(shared.clone()),
        OsrRequestHandler::new(shared.clone()),
        OsrDownloadHandler::new(shared.clone()),
    )
}

#[cfg(test)]
mod tests {
    use super::unused_path;

    #[test]
    fn downloads_do_not_overwrite() {
        let dir = std::env::temp_dir().join(format!("cs-cef-dl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for want in ["a.tar.gz", "a.tar (1).gz", "a.tar (2).gz"] {
            let p = unused_path(&dir, "a.tar.gz");
            assert_eq!(p, dir.join(want));
            std::fs::write(p, "").unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
