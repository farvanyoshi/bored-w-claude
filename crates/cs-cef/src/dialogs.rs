//! Questions to the user: JavaScript dialogs, HTTP sign-ins and files to
//! upload. The shell shows each as a [`cs_api::DialogRequest`].

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use cef::*;
use cs_api::{DialogKind, DialogRequest, DialogResponse, TabEvent, Waker};

use crate::client::{Shared, TabShared};

/// Who waits for the answer to a dialog.
pub enum Pending {
    Js(JsdialogCallback),
    /// The user name first, then the password.
    SignIn {
        callback: AuthCallback,
        question: String,
        user: Option<String>,
    },
    Files {
        callback: FileDialogCallback,
        question: String,
        pick: Pick,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pick {
    File,
    Files,
    Folder,
    Save,
}

impl TabShared {
    /// Show a dialog; the answer goes to `pending`.
    pub fn ask(&mut self, kind: DialogKind, message: String, origin: String, pending: Pending) {
        let id = self.next_dialog;
        self.next_dialog += 1;
        self.dialogs.insert(id, pending);
        self.events.push(TabEvent::Dialog(DialogRequest {
            id,
            kind,
            message,
            origin,
        }));
    }
}

/// Give the user's answer to whoever asked.
pub fn respond(shared: &Shared, id: u64, response: DialogResponse) {
    let Some(pending) = shared.borrow_mut().dialogs.remove(&id) else {
        return;
    };
    let answer = match response {
        DialogResponse::Accept(text) => Some(text.unwrap_or_default()),
        DialogResponse::Cancel => None,
    };
    match (pending, answer) {
        (Pending::Js(cb), Some(t)) => cb.cont(1, Some(&CefString::from(t.as_str()))),
        (Pending::Js(cb), None) => cb.cont(0, None),
        (Pending::SignIn { callback, .. }, None) => callback.cancel(),
        (
            Pending::SignIn {
                callback,
                user: Some(user),
                ..
            },
            Some(password),
        ) => callback.cont(
            Some(&CefString::from(user.as_str())),
            Some(&CefString::from(password.as_str())),
        ),
        (
            Pending::SignIn {
                callback, question, ..
            },
            Some(user),
        ) => {
            let message = format!("{question}\nPassword for {user}:");
            let mut sh = shared.borrow_mut();
            let origin = sh.url.clone();
            let pending = Pending::SignIn {
                callback,
                question,
                user: Some(user),
            };
            sh.ask(DialogKind::Password, message, origin, pending);
        }
        (Pending::Files { callback, .. }, None) => callback.cancel(),
        (
            Pending::Files {
                callback,
                question,
                pick,
            },
            Some(typed),
        ) => match paths(&typed, pick, home().as_deref()) {
            Ok(files) => {
                let mut list = CefStringList::new();
                for f in &files {
                    list.append(&f.to_string_lossy());
                }
                callback.cont(Some(&mut list));
            }
            Err(e) => {
                let mut sh = shared.borrow_mut();
                let origin = sh.url.clone();
                let pending = Pending::Files {
                    callback,
                    question: question.clone(),
                    pick,
                };
                let kind = DialogKind::Prompt { default: typed };
                sh.ask(kind, format!("{e}\n{question}"), origin, pending);
            }
        },
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// The files that the user typed (or pasted: terminals quote or escape the
/// path of a file dropped on them).
fn paths(typed: &str, pick: Pick, home: Option<&Path>) -> Result<Vec<PathBuf>, String> {
    let names = match pick {
        Pick::Files if !Path::new(typed.trim()).exists() => typed.split(';').collect(),
        _ => vec![typed],
    };
    let mut out = Vec::new();
    for name in names.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
        let plain = |n: &str| match (n.strip_prefix("~/"), home) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => PathBuf::from(n),
        };
        let quoted = ['\'', '"']
            .iter()
            .find_map(|q| name.strip_prefix(*q)?.strip_suffix(*q));
        let path = match quoted {
            Some(inner) => plain(inner),
            None if !plain(name).exists() && name.contains('\\') => plain(&unescape(name)),
            None => plain(name),
        };
        let path = std::path::absolute(&path).unwrap_or(path);
        let ok = match pick {
            Pick::File | Pick::Files => path.is_file(),
            Pick::Folder => path.is_dir(),
            Pick::Save => !path.is_dir() && path.parent().is_some_and(Path::is_dir),
        };
        if !ok {
            let what = match pick {
                Pick::File | Pick::Files => "There is no such file",
                Pick::Folder => "There is no such folder",
                Pick::Save => "Cannot save there",
            };
            return Err(format!("{what}: {}", path.display()));
        }
        out.push(path);
    }
    if out.is_empty() {
        return Err("No file given.".into());
    }
    Ok(out)
}

/// Undo a shell's backslash escapes.
fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        out.extend(if c == '\\' { chars.next() } else { Some(c) });
    }
    out
}

fn s(v: Option<&CefString>) -> String {
    v.map(|s| s.to_string()).unwrap_or_default()
}

wrap_dialog_handler! {
    pub struct OsrDialogHandler {
        shared: Shared,
    }

    impl DialogHandler {
        fn on_file_dialog(
            &self,
            _browser: Option<&mut Browser>,
            mode: FileDialogMode,
            _title: Option<&CefString>,
            default_file_path: Option<&CefString>,
            accept_filters: Option<&mut CefStringList>,
            _accept_extensions: Option<&mut CefStringList>,
            _accept_descriptions: Option<&mut CefStringList>,
            callback: Option<&mut FileDialogCallback>
        ) -> ::std::os::raw::c_int {
            let Some(cb) = callback else { return 0 };
            let (pick, mut question) = if mode == FileDialogMode::OPEN_MULTIPLE {
                (Pick::Files, "Files to give this page, with ; between them".to_string())
            } else if mode == FileDialogMode::OPEN_FOLDER {
                (Pick::Folder, "Folder to give this page, with everything in it".to_string())
            } else if mode == FileDialogMode::SAVE {
                (Pick::Save, "Save as".to_string())
            } else {
                (Pick::File, "File to give this page".to_string())
            };
            let accept: Vec<String> = accept_filters
                .map(|l| std::mem::take(l).into_iter().take(12).collect())
                .unwrap_or_default();
            if !accept.is_empty() && pick != Pick::Save {
                question.push_str(&format!(" ({})", accept.join(" ")));
            }
            question.push(':');
            let mut sh = self.shared.borrow_mut();
            // only a name to save under may come from the page
            let default = match pick {
                Pick::Save => {
                    let name = s(default_file_path);
                    let name = name.rsplit(['/', '\\']).next().unwrap_or("");
                    let dir = &sh.env.download_dir;
                    crate::client::unused_path(dir, name).to_string_lossy().into_owned()
                }
                _ => String::new(),
            };
            let origin = sh.url.clone();
            let pending = Pending::Files { callback: cb.clone(), question: question.clone(), pick };
            sh.ask(DialogKind::Prompt { default }, question, origin, pending);
            1
        }
    }
}

struct SignIn {
    proxy: bool,
    host: String,
    realm: String,
    callback: AuthCallback,
}

/// Sign-ins asked for on Chromium's IO thread, for the main thread to show.
pub struct AuthQueue {
    waiting: Mutex<Vec<SignIn>>,
    waker: Waker,
}

impl AuthQueue {
    pub fn new(waker: Waker) -> AuthQueue {
        AuthQueue {
            waiting: Mutex::default(),
            waker,
        }
    }

    pub fn push(&self, proxy: bool, host: String, realm: String, callback: AuthCallback) {
        self.waiting.lock().unwrap().push(SignIn {
            proxy,
            host,
            realm,
            callback,
        });
        (self.waker)();
    }
}

/// Ask the user about the sign-ins that wait.
pub fn take_sign_ins(sh: &mut TabShared) {
    let queue: Arc<AuthQueue> = sh.auth.clone();
    let waiting = std::mem::take(&mut *queue.waiting.lock().unwrap());
    for w in waiting {
        let who = if w.proxy { "The proxy" } else { "The server" };
        let mut question = format!("{who} {} asks you to sign in.", w.host);
        if !w.realm.is_empty() {
            question.push_str(&format!("\nIt says: {}", w.realm));
        }
        let message = format!("{question}\nUser name:");
        let origin = sh.url.clone();
        let pending = Pending::SignIn {
            callback: w.callback,
            question,
            user: None,
        };
        let kind = DialogKind::Prompt {
            default: String::new(),
        };
        sh.ask(kind, message, origin, pending);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_paths() {
        let dir = std::env::temp_dir().join(format!("cs-cef-pick-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a b.txt"), dir.join("c;d.txt"));
        std::fs::write(&a, "").unwrap();
        std::fs::write(&b, "").unwrap();
        let get = |typed: &str, pick| paths(typed, pick, Some(&dir));
        let (a_name, b_name) = (a.to_str().unwrap(), b.to_str().unwrap());
        for typed in [
            a_name.to_string(),
            format!(" {a_name} "),
            format!("'{a_name}'"),
            a_name.replace(' ', "\\ "),
            "~/a b.txt".into(),
        ] {
            assert_eq!(get(&typed, Pick::File), Ok(vec![a.clone()]), "{typed}");
        }
        assert_eq!(get(b_name, Pick::Files), Ok(vec![b.clone()]));
        let twice = format!("{a_name}; ~/a b.txt;");
        assert_eq!(get(&twice, Pick::Files), Ok(vec![a.clone(), a.clone()]));
        assert_eq!(get("~/new", Pick::Save), Ok(vec![dir.join("new")]));
        assert!(get("~/no/new", Pick::Save).is_err());
        assert!(get("~/none", Pick::File).is_err());
        assert!(get(a_name, Pick::Folder).is_err());
        assert!(get(" ", Pick::File).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
