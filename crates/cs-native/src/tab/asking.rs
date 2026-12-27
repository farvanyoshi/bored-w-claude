//! What a page asks the user for: files, permissions, a sign-in. The shell
//! shows the question and answers later through [`Tab::respond_dialog`];
//! until then the question is kept here, so a page (or an answer that comes
//! too late) can only end a question that is still open. Scripts' own
//! dialogs wait for the answer instead (js/asking.rs).
//!
//! [`Tab::respond_dialog`]: cs_api::Tab::respond_dialog

use cs_mem::LeanSort;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use cs_api::{
    cert::CertProblem, Ask, DialogKind, DialogRequest, DialogResponse, LogLevel, Permission, Pick,
    TabEvent,
};
use cs_dom::{File, NodeId};
use cs_net::auth::{Challenge, Next};
use cs_net::host::host;
use cs_net::http::{BadCertificate, Response};
use cs_net::url::Url;

use super::{NavKind, PendingNav, TabCore};
use crate::frame::{Initiator, Tree, WinId, TOP};
use crate::page::Page;

/// What the tabs share: how to ask, and what the user has decided.
#[derive(Default)]
pub(crate) struct Asking {
    pub ask: RefCell<Option<Ask>>,
    pub decided: RefCell<HashMap<(String, Permission), bool>>,
    /// Latitude and longitude, for sites that may know.
    pub location: Option<(f64, f64)>,
}

/// What a page can ask for here; the rest is refused without a question.
const OFFERED: [Permission; 2] = [Permission::Location, Permission::Notifications];

impl Asking {
    /// May `page`, the one in window `win`, use `what`? None: ask the user.
    /// Only pages with a site to hold to a decision can: over https (or on
    /// this computer), and in frames only those of the tab's own site.
    pub fn state(&self, page: &Page, tree: &Tree, win: WinId, what: Permission) -> Option<bool> {
        let o = &page.origin;
        let sound = OFFERED.contains(&what)
            && !o.opaque
            && matches!(o.url.scheme.as_str(), "http" | "https")
            && o.url.is_potentially_trustworthy()
            && page.sandbox.modals
            && tree.around(win).iter().all(|a| a.same(o));
        if !sound {
            return Some(false);
        }
        let decided = self.decided.borrow();
        decided.get(&(o.serialized(), what)).copied()
    }

    pub fn decide(&self, origin: String, what: Permission, allowed: Option<bool>) {
        let mut d = self.decided.borrow_mut();
        match allowed {
            Some(a) => d.insert((origin, what), a),
            None => d.remove(&(origin, what)),
        };
    }
}

/// A question the user has yet to answer.
pub(super) enum Question {
    /// Asked by the page in the frame of this element, under its own number.
    Kid(NodeId, u64),
    Files(NodeId),
    /// The options offered for a `<select>`.
    Choose(NodeId, Vec<NodeId>),
    /// A date, time or colour field.
    Value(NodeId),
    Permission(Permission),
    SignIn(Box<SignIn>),
    /// Save this response under this name?
    Download(Box<(cs_net::http::Response, String)>),
}

/// The page to load again with a name and password.
pub(super) struct SignIn {
    url: Url,
    realm: String,
    post: Option<(Vec<u8>, String)>,
    from: Option<Initiator>,
}

/// The most a page is given at once.
const MAX_FILES: usize = 10_000;
/// Downloads that may wait for the user's answer in one page.
const MAX_OFFERED: usize = 4;
const MAX_FILE_BYTES: u64 = 64 << 20;

impl TabCore {
    pub(super) fn ask_user(
        &mut self,
        kind: DialogKind,
        message: String,
        origin: String,
        q: Question,
    ) {
        self.next_dialog += 1;
        self.questions.push((self.next_dialog, q));
        self.events.push(TabEvent::Dialog(DialogRequest {
            id: self.next_dialog,
            kind,
            message,
            origin,
        }));
    }

    pub(super) fn own_origin(&self) -> String {
        let p = self.page.as_ref();
        p.map(|p| p.origin.serialized()).unwrap_or_default()
    }

    /// Take back the questions that `gone` picks.
    pub(super) fn withdraw(&mut self, gone: impl Fn(&Question) -> bool) {
        let events = &mut self.events;
        self.questions.retain(|(id, q)| {
            let gone = gone(q);
            if gone {
                events.push(TabEvent::DialogGone(*id));
            }
            !gone
        });
    }

    /// Questions of frames that are no longer in the page.
    pub(super) fn withdraw_lost(&mut self) {
        if self.questions.is_empty() {
            return;
        }
        let kids: Vec<NodeId> = self.frames.kids.iter().map(|k| k.node).collect();
        self.withdraw(|q| matches!(q, Question::Kid(n, _) if !kids.contains(n)));
    }

    /// Pass on a question of the frame of `n`.
    pub(super) fn adopt_dialog(&mut self, n: NodeId, d: DialogRequest) {
        self.ask_user(d.kind, d.message, d.origin, Question::Kid(n, d.id));
    }

    pub(super) fn answer(&mut self, id: u64, response: DialogResponse) {
        let Some(i) = self.questions.iter().position(|(q, _)| *q == id) else {
            return;
        };
        match (self.questions.remove(i).1, response) {
            (Question::Kid(n, id), r) => {
                self.with_kid(n, |c| c.answer(id, r));
            }
            (Question::Files(n), DialogResponse::Files(paths)) => self.give_files(n, &paths),
            (Question::Files(n), _) => {
                self.js_task(|js| js.simple(Some(n), "cancel", true, false));
            }
            (Question::Choose(n, offered), DialogResponse::Chosen(picked)) => {
                self.chosen(n, &offered, &picked);
            }
            (Question::Value(n), DialogResponse::Accept(Some(value))) => {
                self.picked_value(n, &value);
            }
            (Question::Choose(..) | Question::Value(_), _) => {}
            (Question::Permission(what), r) => {
                let allowed = r != DialogResponse::Cancel;
                let origin = self.own_origin();
                self.shared.asking.decide(origin, what, Some(allowed));
                self.js_task(|js| js.permission_answered(what, allowed));
            }
            (Question::SignIn(s), DialogResponse::SignIn { user, password }) => {
                cs_net::lock(&self.shared.client.logins).add(&s.url, &s.realm, &user, &password);
                self.sign_in_again(*s, NavKind::Replace);
            }
            // (the server's page for strangers is there already)
            (Question::SignIn(_), _) => {}
            (Question::Download(file), DialogResponse::Accept(_)) => {
                let (r, name) = *file;
                if let Err(why) = self.save(&r, &name) {
                    let why = format!("download failed: {why}");
                    self.events.push(TabEvent::StatusText(Some(why)));
                }
            }
            (Question::Download(_), _) => {}
        }
    }

    // ------------------------------------------------------------ downloads

    /// A page asked for a file: nothing is written before the user says so.
    pub(super) fn offer_download(&mut self, r: cs_net::http::Response, name: &str) {
        let waiting = self.questions.iter();
        let waiting = waiting.filter(|(_, q)| matches!(q, Question::Download(_)));
        if waiting.count() >= MAX_OFFERED {
            return self.log(
                cs_api::LogLevel::Warn,
                "Blocked a download: too many are waiting for an answer.".into(),
            );
        }
        let name = cs_net::download::name_for(&r, name);
        let origin = self.own_origin();
        let mut from = r.url.origin();
        if from == "null" {
            from = "this page".into();
        }
        let message = format!(
            "Save \"{name}\" ({} bytes) from {from} in your download folder?",
            r.body.len()
        );
        let q = Question::Download(Box::new((r, name)));
        self.ask_user(DialogKind::Download, message, origin, q);
    }

    // ------------------------------------------------------------ permissions

    /// A script needs the user's leave for `what`.
    pub(super) fn ask_permission(&mut self, what: Permission) {
        let same = |q: &Question| matches!(q, Question::Permission(w) if *w == what);
        if self.questions.iter().any(|(_, q)| same(q)) {
            return;
        }
        let kind = DialogKind::Permission(vec![what]);
        let origin = self.own_origin();
        self.ask_user(kind, String::new(), origin, Question::Permission(what));
    }

    /// The user's decisions changed.
    pub(crate) fn permissions_changed(&mut self) {
        self.js_task(|js| js.permissions_changed());
        self.each_kid(|k| k.permissions_changed());
    }

    pub(super) fn notify(&mut self, title: String, body: String) {
        let allowed = self.page.as_ref().and_then(|p| {
            let f = &self.frames;
            let asking = &self.shared.asking;
            asking.state(p, &f.tree.borrow(), f.win, Permission::Notifications)
        });
        if allowed == Some(true) {
            let origin = self.own_origin();
            self.events.push(TabEvent::Notification {
                origin,
                title,
                body,
            });
        }
    }

    // ------------------------------------------------------------ files

    /// The user clicked the file control `n`, or a script did for them.
    pub(super) fn pick_files(&mut self, n: NodeId) {
        if !self.activated() {
            return self.log(
                LogLevel::Warn,
                "A file dialog opens only right after a click or a key press.".into(),
            );
        }
        let open = |q: &Question| matches!(q, Question::Files(_));
        let Some(p) = self.page.as_ref() else { return };
        if self.questions.iter().any(|(_, q)| open(q)) || p.doc.attr(n, "disabled").is_some() {
            return;
        }
        let pick = if p.doc.attr(n, "webkitdirectory").is_some() {
            Pick::Folder
        } else if p.doc.attr(n, "multiple").is_some() {
            Pick::Files
        } else {
            Pick::File
        };
        let accept = p.doc.attr(n, "accept").unwrap_or("");
        let accept = accept.chars().take(200).collect();
        let origin = p.origin.serialized();
        // one click, one question
        self.frames.tree.borrow_mut().spend_touch();
        self.ask_user(DialogKind::Files(pick), accept, origin, Question::Files(n));
    }

    fn give_files(&mut self, n: NodeId, paths: &[PathBuf]) {
        let files = match read_files(paths) {
            Ok(f) => f,
            Err(why) => {
                self.events.push(TabEvent::Notice(why));
                return;
            }
        };
        let Some(p) = self.page.as_mut() else { return };
        p.doc.files.insert(n, files);
        p.layout_dirty = true;
        p.style_dirty = true;
        for event in ["input", "change"] {
            self.js_task(|js| js.simple(Some(n), event, true, false));
        }
    }

    // ------------------------------------------------------------ sign-in

    /// Does the response `r` to `nav` ask for a sign-in? Then either the
    /// page is loaded again with what is known (`Err`), or the user is to
    /// be asked once the response is on show: call [`TabCore::ask_sign_in`]
    /// with what this returns.
    pub(super) fn challenged(
        &mut self,
        r: &Response,
        nav: &mut PendingNav,
    ) -> Result<Option<(Box<SignIn>, bool)>, ()> {
        if r.status != 401 {
            return Ok(None);
        }
        let c = Challenge::of(&r.headers);
        let Some(realm) = c.basic else {
            if let Some(o) = c.other {
                let o: String = o.chars().take(40).collect();
                self.log(
                    LogLevel::Warn,
                    format!("{} wants a sign-in of the kind {o}, which the native engine doesn't know (press E for Chromium).", r.url.origin()),
                );
            }
            return Ok(None);
        };
        let s = Box::new(SignIn {
            url: r.url.clone(),
            realm,
            // (a redirect turns it into a GET)
            post: nav.post.take().filter(|_| !r.redirected),
            from: nav.from.clone(),
        });
        let next = {
            let mut logins = cs_net::lock(&self.shared.client.logins);
            let next = logins.challenged(&s.url, &s.realm);
            match (next, nav.login.take()) {
                // from the address the user typed
                (Next::Ask, Some((user, password))) if s.url.origin() == nav.url.origin() => {
                    logins.add(&s.url, &s.realm, &user, &password);
                    Next::Retry
                }
                _ => next,
            }
        };
        if next == Next::Retry {
            self.sign_in_again(*s, nav.how.kind);
            return Err(());
        }
        Ok(Some((s, next == Next::AskAgain)))
    }

    pub(super) fn ask_sign_in(&mut self, s: Box<SignIn>, again: bool) {
        let kind = DialogKind::SignIn {
            proxy: false,
            again,
        };
        let realm = s.realm.chars().take(200).collect();
        let origin = s.url.origin();
        self.ask_user(kind, realm, origin, Question::SignIn(s));
    }

    fn sign_in_again(&mut self, s: SignIn, kind: NavKind) {
        self.nav_cache = cs_net::CacheMode::NoCache;
        self.start_nav(&s.url.to_string(), s.post, kind, None, s.from);
    }
}

/// Why the server's certificate was refused, for the user.
pub(super) fn cert_problem(b: BadCertificate) -> CertProblem {
    match b {
        BadCertificate::Expired => CertProblem::Expired,
        BadCertificate::NotYetValid => CertProblem::NotYetValid,
        BadCertificate::WrongName => CertProblem::WrongName,
        BadCertificate::UnknownIssuer => CertProblem::UnknownIssuer,
        BadCertificate::Revoked => CertProblem::Revoked,
        BadCertificate::Weak => CertProblem::Weak,
        BadCertificate::Other => CertProblem::Invalid,
    }
}

/// The files at `paths`; of a folder, all that are in it.
fn read_files(paths: &[PathBuf]) -> Result<Vec<File>, String> {
    let mut found = Vec::new();
    for p in paths {
        match host().open(p) {
            Err(e) if e.kind() == std::io::ErrorKind::IsADirectory => {
                let name = p.file_name().unwrap_or_default().to_string_lossy();
                list_folder(p, &name, &mut found)?;
            }
            _ => found.push((p.clone(), String::new())),
        }
    }
    if found.len() > MAX_FILES {
        return Err(format!("The page can't have more than {MAX_FILES} files"));
    }
    let mut left = MAX_FILE_BYTES;
    let mut out = Vec::new();
    for (path, relative) in found {
        out.push(read_file(&path, relative, &mut left)?);
    }
    Ok(out)
}

/// The regular files in `dir` and the folders in it, without following
/// links, each with its path from `name` on.
fn list_folder(dir: &Path, name: &str, out: &mut Vec<(PathBuf, String)>) -> Result<(), String> {
    let mut entries = host()
        .list(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    entries.lean_sort_by(|a, b| a.name.cmp(&b.name));
    for e in entries {
        let inner = format!("{name}/{}", e.name);
        if out.len() > MAX_FILES {
            break;
        } else if e.is_dir && !e.is_link && inner.matches('/').count() < 32 {
            list_folder(&dir.join(&e.name), &inner, out)?;
        } else if e.is_file {
            out.push((dir.join(&e.name), inner));
        }
    }
    Ok(())
}

fn read_file(path: &Path, relative: String, left: &mut u64) -> Result<File, String> {
    let failed = |e: std::io::Error| format!("{}: {e}", path.display());
    let file = host().open(path).map_err(failed)?;
    let meta = file.metadata().map_err(failed)?;
    if meta.len() > *left || cs_mem::would_exceed(meta.len() as usize * 2) {
        return Err(format!(
            "{} is too large for the native engine, which takes {} MiB: press E for Chromium",
            path.display(),
            MAX_FILE_BYTES >> 20
        ));
    }
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(file, *left), &mut bytes)
        .map_err(failed)?;
    *left -= bytes.len() as u64;
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let modified = meta.modified().ok();
    let modified = modified.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    Ok(File {
        id: NEXT.fetch_add(1, Ordering::Relaxed),
        mime: match cs_net::http::mime_from_path(&name) {
            "application/octet-stream" => String::new(),
            m => m.into(),
        },
        name: name.into_owned(),
        path: relative,
        modified: modified.map_or(0.0, |d| d.as_millis() as f64),
        bytes: bytes.into(),
    })
}

impl super::Frames {
    /// Is this page the tab's own, or in a frame of the same site?
    pub(super) fn of_tab(&self) -> bool {
        self.tree.borrow().same(self.win, TOP)
    }
}
