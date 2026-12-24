//! Questions to the user: JavaScript dialogs, HTTP sign-ins, files to
//! upload and permissions. The shell shows each as a
//! [`cs_api::DialogRequest`].

use std::sync::{Arc, Mutex};

use cef::*;
use cs_api::{DialogKind, DialogRequest, DialogResponse, Permission, Pick, TabEvent, Waker};

use crate::client::{Shared, TabShared};

/// Who waits for the answer to a dialog.
pub enum Pending {
    Js(JsdialogCallback),
    SignIn(AuthCallback),
    Files(FileDialogCallback),
    /// Camera, microphone or screen, as the bits to grant.
    Media(MediaAccessCallback, u32),
    /// Chromium's number for the request.
    Prompt(PermissionPromptCallback, u64),
    /// `permissions.js`, by way of Chromium's setting for the site.
    Page(Permission, String),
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

    /// Chromium no longer waits for these.
    pub fn withdraw(&mut self, gone: impl Fn(&Pending) -> bool) {
        let events = &mut self.events;
        self.dialogs.retain(|id, p| {
            let gone = gone(p);
            if gone {
                events.push(TabEvent::DialogGone(*id));
            }
            !gone
        });
    }
}

/// Give the user's answer to whoever asked.
pub fn respond(shared: &Shared, id: u64, response: DialogResponse) {
    let Some(pending) = shared.borrow_mut().dialogs.remove(&id) else {
        return;
    };
    match (pending, response) {
        (Pending::Js(cb), DialogResponse::Accept(text)) => {
            let text = CefString::from(text.unwrap_or_default().as_str());
            cb.cont(1, Some(&text));
        }
        (Pending::Js(cb), _) => cb.cont(0, None),
        (Pending::SignIn(cb), DialogResponse::SignIn { user, password }) => cb.cont(
            Some(&CefString::from(user.as_str())),
            Some(&CefString::from(password.as_str())),
        ),
        (Pending::SignIn(cb), _) => cb.cancel(),
        (Pending::Files(cb), DialogResponse::Files(files)) => {
            let mut list = CefStringList::new();
            for f in &files {
                list.append(&f.to_string_lossy());
            }
            cb.cont(Some(&mut list));
        }
        (Pending::Files(cb), _) => cb.cancel(),
        (Pending::Media(cb, bits), DialogResponse::Accept(_)) => cb.cont(bits),
        (Pending::Media(cb, _), _) => cb.cancel(),
        (Pending::Prompt(cb, _), DialogResponse::Accept(_)) => {
            cb.cont(PermissionRequestResult::ACCEPT)
        }
        (Pending::Prompt(cb, _), _) => cb.cont(PermissionRequestResult::DENY),
        (Pending::Page(what, origin), response) => {
            let allowed = matches!(response, DialogResponse::Accept(_));
            set_permission(&origin, what, Some(allowed));
        }
    }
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
            browser: Option<&mut Browser>,
            mode: FileDialogMode,
            _title: Option<&CefString>,
            default_file_path: Option<&CefString>,
            accept_filters: Option<&mut CefStringList>,
            _accept_extensions: Option<&mut CefStringList>,
            _accept_descriptions: Option<&mut CefStringList>,
            callback: Option<&mut FileDialogCallback>
        ) -> ::std::os::raw::c_int {
            let Some(cb) = callback else { return 0 };
            let origin = page_url(browser.as_deref());
            let mut sh = self.shared.borrow_mut();
            let pick = if mode == FileDialogMode::OPEN_MULTIPLE {
                Pick::Files
            } else if mode == FileDialogMode::OPEN_FOLDER {
                Pick::Folder
            } else if mode == FileDialogMode::SAVE {
                // only a name to save under may come from the page
                let name = s(default_file_path);
                let name = name.rsplit(['/', '\\']).next().unwrap_or("");
                Pick::Save(crate::client::unused_path(&sh.env.download_dir, name))
            } else {
                Pick::File
            };
            let accept: Vec<String> = accept_filters
                .map(|l| std::mem::take(l).into_iter().take(12).collect())
                .unwrap_or_default();
            sh.ask(DialogKind::Files(pick), accept.join(" "), origin, Pending::Files(cb.clone()));
            1
        }
    }
}

/// Chromium's bits for what [`Permission`] covers. A request with any other
/// is refused, as is a bit that a later Chromium adds.
const PROMPTS: [(u32, Permission); 12] = [
    (1 << 2, Permission::Camera),
    (1 << 4, Permission::Clipboard),
    (1 << 5, Permission::EmbeddedStorage),
    (1 << 8, Permission::Location),
    (1 << 12, Permission::Microphone),
    (1 << 13, Permission::Midi),
    (1 << 14, Permission::ManyDownloads),
    (1 << 15, Permission::Notifications),
    (1 << 20, Permission::EmbeddedStorage),
    (1 << 25, Permission::LocalNetwork),
    (1 << 26, Permission::LocalNetwork),
    (1 << 27, Permission::LocalNetwork),
];
const MEDIA: [(u32, Permission); 4] = [
    (1, Permission::Microphone),
    (2, Permission::Camera),
    (4, Permission::Screen),
    (8, Permission::Screen),
];

/// What `bits` ask for, if all of them are known.
fn wanted(bits: u32, table: &[(u32, Permission)]) -> Option<Vec<Permission>> {
    let mut out = Vec::new();
    let mut left = bits;
    for (bit, what) in table {
        if bits & bit != 0 {
            left &= !bit;
            if !out.contains(what) {
                out.push(*what);
            }
        }
    }
    (left == 0 && !out.is_empty()).then_some(out)
}

wrap_permission_handler! {
    pub struct OsrPermissionHandler {
        shared: Shared,
    }

    impl PermissionHandler {
        fn on_request_media_access_permission(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            callback: Option<&mut MediaAccessCallback>
        ) -> ::std::os::raw::c_int {
            let Some(cb) = callback else { return 0 };
            match wanted(requested_permissions, &MEDIA) {
                Some(what) => self.shared.borrow_mut().ask(
                    DialogKind::Permission(what),
                    String::new(),
                    s(requesting_origin),
                    Pending::Media(cb.clone(), requested_permissions),
                ),
                None => cb.cancel(),
            }
            1
        }

        fn on_show_permission_prompt(
            &self,
            _browser: Option<&mut Browser>,
            prompt_id: u64,
            requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            callback: Option<&mut PermissionPromptCallback>
        ) -> ::std::os::raw::c_int {
            let Some(cb) = callback else { return 0 };
            match wanted(requested_permissions, &PROMPTS) {
                // (what a page that copies while it loads leads to; no
                // decision, so that it can still ask after a click)
                Some(what) if what == [Permission::Clipboard] && !self.shared.borrow().acted() => {
                    cb.cont(PermissionRequestResult::DISMISS)
                }
                Some(what) => self.shared.borrow_mut().ask(
                    DialogKind::Permission(what),
                    String::new(),
                    s(requesting_origin),
                    Pending::Prompt(cb.clone(), prompt_id),
                ),
                None => cb.cont(PermissionRequestResult::DENY),
            }
            1
        }

        fn on_dismiss_permission_prompt(
            &self,
            _browser: Option<&mut Browser>,
            prompt_id: u64,
            _result: PermissionRequestResult
        ) {
            let mut sh = self.shared.borrow_mut();
            sh.withdraw(|p| matches!(p, Pending::Prompt(_, id) if *id == prompt_id));
        }
    }
}

/// The address of the page that is there. (The tab's may be that of one that
/// is still to come, and must not vouch for this one.)
pub fn page_url(browser: Option<&Browser>) -> String {
    let frame = browser.and_then(|b| b.main_frame());
    frame.map_or(String::new(), |f| CefString::from(&f.url()).to_string())
}

/// `permissions.js` in the page asks for `what`.
pub fn ask_for_page(shared: &Shared, what: &str) {
    let Some(what) = Permission::from_name(what) else {
        return;
    };
    let browser = shared.borrow().browser.clone();
    let url = page_url(browser.as_ref());
    let origin = url.split('/').take(3).collect::<Vec<_>>().join("/");
    let mut sh = shared.borrow_mut();
    let asked = |p: &Pending| matches!(p, Pending::Page(w, o) if *w == what && *o == origin);
    if !sh.dialogs.values().any(asked) {
        let pending = Pending::Page(what, origin.clone());
        sh.ask(
            DialogKind::Permission(vec![what]),
            String::new(),
            origin,
            pending,
        );
    }
}

/// Tell Chromium what holds for `origin` from now on. (Access to embedded
/// storage goes by pairs of sites, so for that it asks each time, and the
/// shell answers.)
pub fn set_permission(origin: &str, what: Permission, allowed: Option<bool>) {
    if let Some(profile) = request_context_get_global_context() {
        set_content_setting(&profile, origin, what, allowed);
    }
}

/// [`set_permission`] in one context.
pub(crate) fn set_content_setting(
    profile: &RequestContext,
    origin: &str,
    what: Permission,
    allowed: Option<bool>,
) {
    let types: &[ContentSettingTypes] = match what {
        Permission::Camera => &[ContentSettingTypes::MEDIASTREAM_CAMERA],
        Permission::Microphone => &[ContentSettingTypes::MEDIASTREAM_MIC],
        Permission::Location => &[ContentSettingTypes::GEOLOCATION],
        Permission::Notifications => &[ContentSettingTypes::NOTIFICATIONS],
        Permission::Clipboard => &[ContentSettingTypes::CLIPBOARD_READ_WRITE],
        Permission::Midi => &[ContentSettingTypes::MIDI_SYSEX],
        Permission::ManyDownloads => &[ContentSettingTypes::AUTOMATIC_DOWNLOADS],
        Permission::LocalNetwork => &[
            ContentSettingTypes::LOCAL_NETWORK_ACCESS,
            ContentSettingTypes::LOCAL_NETWORK,
            ContentSettingTypes::LOOPBACK_NETWORK,
        ],
        Permission::Screen | Permission::EmbeddedStorage => &[],
    };
    let value = match allowed {
        Some(true) => ContentSettingValues::ALLOW,
        Some(false) => ContentSettingValues::BLOCK,
        None => ContentSettingValues::DEFAULT,
    };
    let origin = CefString::from(origin);
    for t in types {
        profile.set_content_setting(Some(&origin), Some(&origin), *t, value);
    }
}

/// A sign-in that a server or proxy asks for.
#[derive(Clone, PartialEq)]
pub struct SignIn {
    pub proxy: bool,
    pub origin: String,
    pub realm: String,
}

/// Sign-ins asked for on Chromium's IO thread, for the main thread to show.
pub struct AuthQueue {
    waiting: Mutex<Vec<(SignIn, AuthCallback)>>,
    waker: Waker,
}

impl AuthQueue {
    pub fn new(waker: Waker) -> AuthQueue {
        AuthQueue {
            waiting: Mutex::default(),
            waker,
        }
    }

    pub fn push(&self, sign_in: SignIn, callback: AuthCallback) {
        self.waiting.lock().unwrap().push((sign_in, callback));
        (self.waker)();
    }
}

/// Ask the user about the sign-ins that wait.
pub fn take_sign_ins(sh: &mut TabShared) {
    let queue: Arc<AuthQueue> = sh.auth.clone();
    let waiting = std::mem::take(&mut *queue.waiting.lock().unwrap());
    for (w, callback) in waiting {
        let kind = DialogKind::SignIn {
            proxy: w.proxy,
            again: sh.last_sign_in.as_ref() == Some(&w),
        };
        let (realm, origin) = (w.realm.clone(), w.origin.clone());
        sh.last_sign_in = Some(w);
        sh.ask(kind, realm, origin, Pending::SignIn(callback));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_permissions_are_asked_for() {
        use Permission::*;
        assert_eq!(wanted(1 << 8, &PROMPTS), Some(vec![Location]));
        let both = (1 << 2) | (1 << 12);
        assert_eq!(wanted(both, &PROMPTS), Some(vec![Camera, Microphone]));
        assert_eq!(wanted(3 << 26, &PROMPTS), Some(vec![LocalNetwork]));
        // window management, alone and next to a known one
        assert_eq!(wanted(1 << 23, &PROMPTS), None);
        assert_eq!(wanted((1 << 23) | (1 << 8), &PROMPTS), None);
        assert_eq!(wanted(0, &PROMPTS), None);
        assert_eq!(wanted(3, &MEDIA), Some(vec![Microphone, Camera]));
        assert_eq!(wanted(16, &MEDIA), None);
    }
}
