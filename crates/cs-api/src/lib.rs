//! # cs-api — the contract between the cellsurf shell and a page engine
//!
//! cellsurf has two interchangeable page engines:
//!
//! * `cs-cef`   — Chromium (CEF) in off-screen-rendering mode, full modern web.
//! * `cs-native` — our own from-scratch engine with the `kelp` JS engine.
//!
//! The shell (URL bar, tabs, modes, terminal I/O, image protocols) only ever
//! talks to an engine through the [`Engine`] and [`Tab`] traits defined here.
//! An engine renders a tab into an RGBA [`Frame`] the size of the terminal's
//! graphics viewport, reports which rectangles changed, and emits
//! [`TabEvent`]s (URL changed, hovered link, cursor shape, JS dialog, ...).
//! The shell feeds it [`MouseInput`]/[`KeyInput`] in viewport pixel space.

use std::path::PathBuf;
use std::time::Instant;

pub mod cert;
pub mod frame;
pub mod geom;
pub mod input;
pub mod login;
pub mod permission;
pub mod text;

pub use frame::Frame;
pub use geom::{Point, Rect, Size};
pub use input::{Key, KeyInput, Modifiers, MouseButton, MouseInput, MouseKind};
pub use permission::Permission;
pub use text::{TextCells, TextRun};

/// Size of the graphics viewport in *device* (terminal) pixels plus the
/// device-pixel ratio: how many terminal pixels one CSS pixel covers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
    /// Device pixels per CSS pixel (like `window.devicePixelRatio`).
    pub scale: f32,
}

impl Viewport {
    pub fn css_width(&self) -> u32 {
        ((self.width as f32) / self.scale).round().max(1.0) as u32
    }
    pub fn css_height(&self) -> u32 {
        ((self.height as f32) / self.scale).round().max(1.0) as u32
    }
}

/// Mouse pointer shape requested by the page (mapped to OSC 22 by the shell).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CursorShape {
    #[default]
    Default,
    Pointer,
    Text,
    Crosshair,
    Move,
    Wait,
    Progress,
    NotAllowed,
    Help,
    ResizeEW,
    ResizeNS,
    ResizeNESW,
    ResizeNWSE,
    Grab,
    Grabbing,
    ZoomIn,
    ZoomOut,
    None,
}

impl CursorShape {
    /// The X11 cursor-font / CSS name used by `OSC 22`.
    pub fn osc22_name(self) -> &'static str {
        match self {
            CursorShape::Default => "default",
            CursorShape::Pointer => "pointer",
            CursorShape::Text => "text",
            CursorShape::Crosshair => "crosshair",
            CursorShape::Move => "move",
            CursorShape::Wait => "wait",
            CursorShape::Progress => "progress",
            CursorShape::NotAllowed => "not-allowed",
            CursorShape::Help => "help",
            CursorShape::ResizeEW => "ew-resize",
            CursorShape::ResizeNS => "ns-resize",
            CursorShape::ResizeNESW => "nesw-resize",
            CursorShape::ResizeNWSE => "nwse-resize",
            CursorShape::Grab => "grab",
            CursorShape::Grabbing => "grabbing",
            CursorShape::ZoomIn => "zoom-in",
            CursorShape::ZoomOut => "zoom-out",
            CursorShape::None => "default",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

/// What a dialog asks. The shell writes the words of all but the script
/// dialogs, so a page can't pass its own question off as the browser's.
#[derive(Clone, Debug, PartialEq)]
pub enum DialogKind {
    /// JavaScript's `alert()`, `confirm()` and `prompt()`.
    Alert,
    Confirm,
    Prompt {
        default: String,
    },
    BeforeUnload,
    /// May the file that a page asked for be saved? `message` says which.
    Download,
    /// May the site use these?
    Permission(Vec<Permission>),
    /// A user name and password for the server or proxy named in
    /// [`DialogRequest::origin`]; `message` is the realm it gives.
    SignIn {
        proxy: bool,
        /// The last answer was wrong.
        again: bool,
    },
    /// Files for the page; `message` lists the types it asks for.
    Files(Pick),
    /// The options of a `<select>`; `message` is the field's label. Answered
    /// with [`DialogResponse::Chosen`].
    Choose {
        items: Vec<ChoiceItem>,
        multiple: bool,
    },
    /// A date, time or colour for a field; `message` is its label, and the
    /// values are written as HTML writes them (empty: none). Answered with
    /// [`DialogResponse::Accept`] and the value.
    Value {
        of: ValueKind,
        value: String,
        min: String,
        max: String,
    },
}

/// One line of a [`DialogKind::Choose`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChoiceItem {
    pub label: String,
    /// The `<optgroup>` it is in.
    pub group: Option<String>,
    pub disabled: bool,
    pub selected: bool,
}

/// What a [`DialogKind::Value`] picks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueKind {
    Date,
    Month,
    Week,
    Time,
    /// A local date and time.
    DateTime,
    Color,
}

/// What to choose in a file dialog.
#[derive(Clone, Debug, PartialEq)]
pub enum Pick {
    File,
    Files,
    Folder,
    /// Where to save, with a path to start from.
    Save(PathBuf),
}

#[derive(Clone, Debug, PartialEq)]
pub struct DialogRequest {
    pub id: u64,
    pub kind: DialogKind,
    pub message: String,
    /// The address or origin of whoever asks.
    pub origin: String,
}

#[derive(Clone, PartialEq)]
pub enum DialogResponse {
    /// OK pressed; for prompts carries the entered text.
    Accept(Option<String>),
    SignIn {
        user: String,
        password: String,
    },
    /// They exist (or can be written, for [`Pick::Save`]).
    Files(Vec<PathBuf>),
    /// The places of the chosen items of a [`DialogKind::Choose`].
    Chosen(Vec<usize>),
    Cancel,
}

/// Shows a script's dialog and waits for the answer: `confirm()` returns
/// it, so the page's script can't go on without. Set with
/// [`Engine::set_ask`]; called only for the tab in front.
pub type Ask = std::rc::Rc<dyn Fn(DialogRequest) -> DialogResponse>;

/// What a hint-mode target is.
#[derive(Clone, Debug, PartialEq)]
pub enum HintKind {
    Link,
    Input,
    Button,
    Other,
}

/// A clickable element for keyboard hint mode, in viewport device pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct HintTarget {
    pub rect: Rect,
    pub kind: HintKind,
    pub url: Option<String>,
    pub text: String,
}

/// Download progress notification.
#[derive(Clone, Debug, PartialEq)]
pub struct DownloadInfo {
    pub id: u32,
    pub url: String,
    pub path: String,
    pub received: i64,
    pub total: i64,
    pub complete: bool,
    pub canceled: bool,
}

/// Things a tab tells the shell. Drained with [`Tab::poll_events`].
#[derive(Clone, Debug, PartialEq)]
pub enum TabEvent {
    UrlChanged(String),
    TitleChanged(String),
    /// Hovered-link / status text (None clears it).
    StatusText(Option<String>),
    Cursor(CursorShape),
    LoadingState {
        loading: bool,
        can_go_back: bool,
        can_go_forward: bool,
    },
    /// Load progress 0.0..=1.0.
    Progress(f32),
    LoadError {
        url: String,
        code: i32,
        text: String,
    },
    Console {
        level: LogLevel,
        message: String,
        source: String,
        line: u32,
    },
    /// Result of [`Tab::eval_js`]: Ok(stringified value) or Err(exception text).
    JsResult {
        id: u64,
        result: Result<String, String>,
    },
    Dialog(DialogRequest),
    /// The question with this id is off (the page that asked is gone).
    DialogGone(u64),
    /// A desktop notification of a site that may send them.
    Notification {
        origin: String,
        title: String,
        body: String,
    },
    /// Something to tell the user about the page.
    Notice(String),
    /// The page wants a new tab (`target=_blank`, `window.open`, middle click).
    OpenTab {
        url: String,
        background: bool,
    },
    /// The page opened a tab that it stays connected to (`window.opener`).
    /// The engine made it already: take it with [`Engine::take_popup`].
    Popup {
        id: u64,
        background: bool,
    },
    /// Text for the clipboard: the user copied it, or the page did right
    /// after the user did something in it.
    Copy(String),
    /// An editable element gained (true) or lost (false) focus.
    EditableFocus(bool),
    FindResult {
        active: u32,
        total: u32,
        final_update: bool,
    },
    HintTargets(Vec<HintTarget>),
    Download(DownloadInfo),
    /// The page asked to close itself (`window.close()`).
    CloseRequested,
    /// The renderer died.
    Crashed(String),
}

/// Tell the shell to copy `text`. A page can ask thousands of times in a
/// moment, and only the last one counts.
pub fn push_copy(events: &mut Vec<TabEvent>, text: String) {
    events.retain(|e| !matches!(e, TabEvent::Copy(_)));
    events.push(TabEvent::Copy(text));
}

/// How far to move a caret ([`Tab::move_caret`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Character,
    Word,
    Line,
    /// To the start or the end of the line.
    LineEdge,
    Paragraph,
    /// Several lines.
    Page,
    Document,
}

/// One page/tab inside an engine.
pub trait Tab {
    /// Short engine name, e.g. `"cef"` or `"native"`.
    fn engine_name(&self) -> &'static str;
    fn url(&self) -> String;
    fn title(&self) -> String;
    /// The tab shows the engine's error page, not one from [`Tab::url`].
    fn failed(&self) -> bool {
        false
    }

    fn navigate(&mut self, url: &str);
    fn go_back(&mut self);
    fn go_forward(&mut self);
    fn reload(&mut self, ignore_cache: bool);
    fn stop(&mut self);

    /// Terminal resized or zoom density changed.
    fn resize(&mut self, viewport: Viewport);
    /// Active tabs get focus and render; inactive tabs may throttle.
    fn set_active(&mut self, active: bool);

    fn mouse(&mut self, ev: &MouseInput);
    fn key(&mut self, ev: &KeyInput);
    /// Bracketed paste / IME commit: insert text into the focused element.
    fn insert_text(&mut self, text: &str);

    /// The text selected in the page.
    fn selected_text(&self) -> String {
        String::new()
    }

    /// Keyboard selection: show a caret in the page (at the end of what is
    /// selected, or at the first text on show), or stop.
    fn caret_mode(&mut self, _on: bool) {}

    /// Move that caret; `extend` leaves the other end of the selection.
    fn move_caret(&mut self, _by: Motion, _forward: bool, _extend: bool) {}

    fn clear_selection(&mut self) {}

    /// Page zoom, 1.0 = 100%.
    fn set_zoom(&mut self, zoom: f32);
    fn zoom(&self) -> f32;

    fn find(&mut self, query: &str, forward: bool, find_next: bool);
    fn stop_find(&mut self, clear_selection: bool);

    /// Evaluate JavaScript in the page; the result arrives as
    /// [`TabEvent::JsResult`] with the returned id.
    fn eval_js(&mut self, code: &str) -> u64;
    /// Scroll to the top (`bottom = false`) or the bottom of the page.
    fn scroll_to_edge(&mut self, bottom: bool) {
        if bottom {
            self.eval_js("window.scrollTo(0,Math.max(document.body?document.body.scrollHeight:0,document.documentElement.scrollHeight));void 0");
        } else {
            self.eval_js("window.scrollTo(0,0);void 0");
        }
    }
    /// Ask for clickable elements; arrives as [`TabEvent::HintTargets`].
    fn request_hints(&mut self);
    fn respond_dialog(&mut self, id: u64, response: DialogResponse);

    /// Fill in a login that the user picked for `origin`, in the tab's own
    /// document (not in frames) and only if that still has that origin. The
    /// answer is a [`TabEvent::JsResult`] with the returned id, one of the
    /// words of [`login::fill_script`].
    fn fill_login(&mut self, origin: &str, user: &str, password: &str) -> u64 {
        self.eval_js(&login::fill_script(origin, user, password))
    }

    /// The current rendering of the viewport (device pixels, RGBA). The
    /// guard must be dropped before the engine is pumped again.
    fn frame(&self) -> FrameGuard<'_>;
    /// Rectangles of [`Tab::frame`] that changed since the last call. It
    /// and [`Tab::poll_events`] only report: [`Engine::pump`] does the work.
    fn take_damage(&mut self) -> Vec<Rect>;
    fn poll_events(&mut self) -> Vec<TabEvent>;

    /// Turn text mode on or off (see [`text`]): lay text out on this cell
    /// grid, keep it out of [`Tab::frame`] and report it in
    /// [`Tab::text_runs`]. A change of the runs is reported as damage.
    fn set_text_cells(&mut self, _cells: Option<TextCells>) {}
    /// The visible text in text mode, in painting order.
    fn text_runs(&self) -> std::sync::Arc<Vec<TextRun>> {
        std::sync::Arc::default()
    }

    /// Begin closing; the tab must not be used afterwards.
    fn close(&mut self);
}

/// Read access to a tab's frame (a plain reference or a `RefCell` guard).
pub type FrameGuard<'a> = Box<dyn std::ops::Deref<Target = Frame> + 'a>;

/// Wakes the shell's event loop from any thread.
pub type Waker = std::sync::Arc<dyn Fn() + Send + Sync>;

/// A page engine (owns global state such as a Chromium instance).
pub trait Engine {
    fn name(&self) -> &'static str;
    fn create_tab(&mut self, url: &str, viewport: Viewport) -> Result<Box<dyn Tab>, String>;
    /// A tab whose cookies and storage no other tab sees but private ones
    /// of this engine, and are gone when the last of those closes. What it
    /// opens ([`TabEvent::Popup`]) is private as well.
    fn create_private_tab(
        &mut self,
        _url: &str,
        _viewport: Viewport,
    ) -> Result<Box<dyn Tab>, String> {
        Err(format!("the {} engine has no private tabs", self.name()))
    }
    /// The user typed or picked `url`, and it is opened next. (Any other
    /// address may be one that a page led to.)
    fn chosen(&mut self, _url: &str) {}
    /// `url` is that of a tab the user had, which the shell opens again (of
    /// the last run, or closed, or of another engine). Only for an address
    /// that an engine showed: not one that a page names now.
    fn restored(&mut self, _url: &str) {}
    /// The tab a page opened, once per [`TabEvent::Popup`].
    fn take_popup(&mut self, _id: u64) -> Option<Box<dyn Tab>> {
        None
    }
    /// How scripts' dialogs are shown to the user. (An engine that can wait
    /// for the answer without holding up the shell needs no such way.)
    fn set_ask(&mut self, _ask: Ask) {}
    /// The user's standing decision on what the site `origin` may use; None
    /// takes it back. Pages that ask still get to the user as a
    /// [`TabEvent::Dialog`]; the shell knows its decisions.
    fn set_permission(&mut self, _origin: &str, _what: Permission, _allowed: Option<bool>) {}
    /// Do pending work (run the engine's message loop / tasks / timers).
    fn pump(&mut self);
    /// When the engine next needs [`Engine::pump`] to be called, if ever.
    fn next_wakeup(&self) -> Option<Instant>;
    /// Shut the engine down; no tabs may be used afterwards.
    fn shutdown(&mut self);
}
