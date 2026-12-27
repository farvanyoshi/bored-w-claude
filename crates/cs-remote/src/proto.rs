//! What the two processes say to each other.

use std::io;
use std::path::PathBuf;

use cs_api::*;
use cs_block::Kind;
use cs_net::host::Entry;
use cs_net::http::{ErrorKind, NetError};
use cs_net::Space;

use crate::wire::{wire_enum, wire_struct, Bytes, Wire};

/// The first message to a page process.
pub(crate) struct Setup {
    pub download_dir: PathBuf,
    pub user_agent: Option<String>,
    pub disable_javascript: bool,
    pub storage_dir: Option<PathBuf>,
    pub cookie_file: Option<PathBuf>,
    pub location: Option<(f64, f64)>,
    pub file_access: bool,
    pub memory: usize,
    pub confined: bool,
}

/// From the shell to the page process.
pub(crate) enum ToPage {
    Open {
        tab: u32,
        url: String,
        viewport: Viewport,
        private: bool,
    },
    Tab(u32, Do),
    Permission {
        origin: String,
        what: Permission,
        allowed: Option<bool>,
    },
    /// The answer to [`FromPage::Ask`].
    Answer(DialogResponse),
    /// Reply with [`FromPage::Text`]: the text dump of the page's layout.
    Layout {
        url: String,
        viewport: Viewport,
        ms: u64,
    },
    Quit,
}

/// What to do in one tab: the methods of [`Tab`].
pub(crate) enum Do {
    Navigate(String),
    Back,
    Forward,
    Reload(bool),
    Stop,
    Resize(Viewport),
    Active(bool),
    Mouse(MouseInput),
    Key(KeyInput),
    Insert(String),
    CaretMode(bool),
    MoveCaret {
        by: Motion,
        forward: bool,
        extend: bool,
    },
    ClearSelection,
    Zoom(f32),
    Find {
        query: String,
        forward: bool,
        next: bool,
    },
    StopFind(bool),
    /// The result comes with this id.
    Eval(u64, String),
    /// A login the user picked: the origin it is for, name and password.
    FillLogin(u64, String, String, String),
    ScrollToEdge(bool),
    Hints,
    Respond(u64, DialogResponse),
    /// The size of a cell, in text mode.
    TextCells(Option<(u32, u32)>),
    /// The last [`FromPage::Frame`] was taken: the next one may come.
    Seen,
    /// Reply with [`FromPage::Text`], with this id.
    SelectedText(u64),
    Close,
}

/// From the page process to the shell.
pub(crate) enum FromPage {
    State {
        tab: u32,
        url: String,
        title: String,
        failed: bool,
        zoom: f32,
    },
    Events(u32, Vec<TabEvent>),
    /// These parts of the picture changed. Their pixels follow, row by row,
    /// outside the message.
    Frame {
        tab: u32,
        width: u32,
        height: u32,
        rects: Vec<Rect>,
        runs: Option<Vec<TextRun>>,
    },
    /// A script waits for the user's answer.
    Ask(DialogRequest),
    Text(u64, Result<String, String>),
    /// Part of the text dump that [`FromPage::Text`] ends.
    Part(String),
}

/// Parts of a picture in one [`FromPage::Frame`].
pub(crate) const MAX_RECTS: usize = 64;
/// Events in one [`FromPage::Events`].
pub(crate) const MAX_EVENTS: usize = 256;

/// What the page process may ask the broker for. Each request comes on a
/// socket of its own, on which the answer goes back.
pub(crate) enum Request {
    /// `Result<Space, Refused>`, then the socket.
    Connect {
        name: String,
        port: u16,
        from: Option<Space>,
    },
    /// `Result<bool, Failed>`, then the file.
    Open(PathBuf),
    /// `Result<Vec<Entry>, Failed>`
    List(PathBuf),
    /// `Result<PathBuf, Failed>`, then the file.
    Create(String),
    /// `bool`
    Discard(PathBuf),
    /// Is this request on the block lists? `bool`
    Blocks {
        url: String,
        kind: Kind,
        document: String,
        page: String,
    },
    /// Samples are to follow (see `ask.rs`).
    Sound,
}

/// Why there is no file.
pub(crate) struct Failed {
    /// The system's number for it, or 0.
    code: i32,
    text: String,
}

impl From<io::Error> for Failed {
    fn from(e: io::Error) -> Failed {
        let code = match e.kind() {
            io::ErrorKind::IsADirectory => libc::EISDIR,
            _ => e.raw_os_error().unwrap_or(0),
        };
        Failed {
            code,
            text: e.to_string(),
        }
    }
}

impl From<Failed> for io::Error {
    fn from(f: Failed) -> io::Error {
        match f.code {
            0 => io::Error::new(io::ErrorKind::Unsupported, f.text),
            code => io::Error::from_raw_os_error(code),
        }
    }
}

/// Why there is no connection.
pub(crate) struct Refused(u8, String);

impl From<NetError> for Refused {
    fn from(e: NetError) -> Refused {
        let kind = match e.kind {
            ErrorKind::Dns => 0,
            ErrorKind::Connect => 1,
            ErrorKind::Blocked => 2,
            _ => 3,
        };
        Refused(kind, e.message)
    }
}

impl From<Refused> for NetError {
    fn from(r: Refused) -> NetError {
        let kind = match r.0 {
            0 => ErrorKind::Dns,
            1 => ErrorKind::Connect,
            2 => ErrorKind::Blocked,
            _ => ErrorKind::Io,
        };
        NetError::new(kind, r.1)
    }
}

impl Wire for Refused {
    fn put(&self, out: &mut Vec<u8>) {
        self.0.put(out);
        self.1.put(out);
    }
    fn get(r: &mut Bytes) -> Option<Self> {
        Some(Refused(u8::get(r)?, String::get(r)?))
    }
}

wire_struct!(Setup {
    download_dir,
    user_agent,
    disable_javascript,
    storage_dir,
    cookie_file,
    location,
    file_access,
    memory,
    confined
});
wire_struct!(Entry {
    name,
    is_dir,
    is_link,
    is_file
});
wire_struct!(Failed { code, text });

wire_enum!(Space { 0 Public, 1 Local, 2 Loopback });
wire_enum!(Kind {
    0 Script, 1 Style, 2 Image, 3 Font, 4 Media, 5 Fetch, 6 WebSocket, 7 Frame, 8 Ping, 9 Other
});
wire_enum!(ToPage {
    0 Open { tab, url, viewport, private }, 1 Tab(t, d), 2 Permission { origin, what, allowed },
    3 Answer(r), 4 Layout { url, viewport, ms }, 5 Quit
});
wire_enum!(Do {
    0 Navigate(u), 1 Back, 2 Forward, 3 Reload(f), 4 Stop, 5 Resize(v), 6 Active(a), 7 Mouse(m),
    8 Key(k), 9 Insert(t), 10 CaretMode(on), 11 MoveCaret { by, forward, extend },
    12 ClearSelection, 13 Zoom(z), 14 Find { query, forward, next }, 15 StopFind(c),
    16 Eval(id, code), 17 ScrollToEdge(b), 18 Hints, 19 Respond(id, r), 20 TextCells(c), 21 Seen,
    22 SelectedText(id), 23 Close, 24 FillLogin(id, origin, user, password)
});
wire_enum!(FromPage {
    0 State { tab, url, title, failed, zoom }, 1 Events(tab, e),
    2 Frame { tab, width, height, rects, runs }, 3 Ask(d), 4 Text(id, t), 5 Part(t)
});
wire_enum!(Request {
    0 Connect { name, port, from }, 1 Open(p), 2 List(p), 3 Create(n), 4 Discard(p),
    5 Blocks { url, kind, document, page }, 6 Sound
});
