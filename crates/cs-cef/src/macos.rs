//! What Chromium needs on macOS: an application object (an `NSApplication`
//! that tells whether it is handling an event, `CefAppProtocol`), and its
//! helper processes in their sandbox.

use std::ffi::{c_char, c_int, c_long, c_void, CStr, CString};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

type Id = *mut c_void;
type Sel = *const c_void;

#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn objc_getProtocol(name: *const c_char) -> Id;
    fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra: usize) -> Id;
    fn objc_registerClassPair(class: Id);
    fn class_addMethod(class: Id, name: Sel, f: *const c_void, types: *const c_char) -> i8;
    fn class_addProtocol(class: Id, protocol: Id) -> i8;
    fn sel_registerName(name: *const c_char) -> Sel;
    fn objc_msgSend();
}

static HANDLING: AtomicBool = AtomicBool::new(false);

extern "C" fn is_handling(_: Id, _: Sel) -> bool {
    HANDLING.load(Relaxed)
}

extern "C" fn set_handling(_: Id, _: Sel, on: bool) {
    HANDLING.store(on, Relaxed);
}

/// Create the application object. Chromium's library must be loaded: it
/// brings in AppKit and the protocols. Later calls do nothing.
pub fn set_up_application() {
    const NAME: &CStr = c"CellsurfApplication";
    // BOOL is `bool` on arm64 and `signed char` on x86-64
    let (getter, setter) = if cfg!(target_arch = "aarch64") {
        (c"B@:", c"v@:B")
    } else {
        (c"c@:", c"v@:c")
    };
    // SAFETY: the runtime functions are called as documented, with a class
    // that isn't registered yet, and `objc_msgSend` with the signatures of
    // +sharedApplication and -setActivationPolicy:.
    unsafe {
        let application = objc_getClass(c"NSApplication".as_ptr());
        if application.is_null() || !objc_getClass(NAME.as_ptr()).is_null() {
            return;
        }
        let class = objc_allocateClassPair(application, NAME.as_ptr(), 0);
        let sel = |s: &CStr| sel_registerName(s.as_ptr());
        class_addMethod(
            class,
            sel(c"isHandlingSendEvent"),
            is_handling as *const c_void,
            getter.as_ptr(),
        );
        class_addMethod(
            class,
            sel(c"setHandlingSendEvent:"),
            set_handling as *const c_void,
            setter.as_ptr(),
        );
        for name in [c"CrAppProtocol", c"CrAppControlProtocol", c"CefAppProtocol"] {
            let protocol = objc_getProtocol(name.as_ptr());
            if !protocol.is_null() {
                class_addProtocol(class, protocol);
            }
        }
        objc_registerClassPair(class);
        let send = objc_msgSend as unsafe extern "C" fn();
        let shared: extern "C" fn(Id, Sel) -> Id = std::mem::transmute(send);
        let app = shared(class, sel(c"sharedApplication"));
        // no Dock icon and no menu bar: NSApplicationActivationPolicyProhibited
        let policy: extern "C" fn(Id, Sel, c_long) -> c_int = std::mem::transmute(send);
        policy(app, sel(c"setActivationPolicy:"), 2);
    }
}

/// Confine this helper process as the browser process says in its arguments
/// and through a pipe (`--seatbelt-client`; nothing with `--no-sandbox`).
/// To be called before Chromium in `dir` is loaded.
pub fn enter_sandbox(dir: &Path, args: &cef::MainArgs) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    let lib = "Chromium Embedded Framework.framework/Libraries/libcef_sandbox.dylib";
    let path = CString::new(dir.join(lib).as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: the library is part of the Chromium that install.rs verified,
    // and the function has the signature of cef_sandbox_mac.h. What it
    // returns, and the library, stay until the process ends.
    let context = unsafe {
        let lib = libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if lib.is_null() {
            return Err(format!("no sandbox: {}", crate::loader::error()));
        }
        let f = libc::dlsym(lib, c"cef_sandbox_initialize".as_ptr());
        if f.is_null() {
            return Err(format!("no sandbox: {}", crate::loader::error()));
        }
        let start: extern "C" fn(c_int, *mut *mut c_char) -> *mut c_void = std::mem::transmute(f);
        start(args.argc, args.argv)
    };
    match context.is_null() {
        true => Err("a process of Chromium could not be confined".into()),
        false => Ok(()),
    }
}
