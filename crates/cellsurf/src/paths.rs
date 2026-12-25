//! Where cellsurf keeps its files (~/.cellsurf by default).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The user's home directory; without one, a new private directory for
/// this run (a fixed name in `/tmp` could be somebody else's).
pub fn home() -> &'static Path {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let set = std::env::var_os("HOME").filter(|h| !h.is_empty());
        set.map(PathBuf::from)
            .or_else(home_from_passwd)
            .or_else(|| temp_dir().ok())
            .unwrap_or_else(|| "/nonexistent".into())
    })
}

fn home_from_passwd() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: called once, before other threads look at the user database;
    // the entry is copied before anything else can overwrite it.
    unsafe {
        let entry = libc::getpwuid(libc::getuid());
        if entry.is_null() || (*entry).pw_dir.is_null() {
            return None;
        }
        let dir = std::ffi::CStr::from_ptr((*entry).pw_dir).to_bytes();
        let dir = PathBuf::from(std::ffi::OsStr::from_bytes(dir));
        dir.is_dir().then_some(dir)
    }
}

/// A new empty directory that only this user can enter.
fn temp_dir() -> std::io::Result<PathBuf> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let template = std::env::temp_dir().join("cellsurf-XXXXXX");
    let mut name = template.as_os_str().as_bytes().to_vec();
    name.push(0);
    // SAFETY: `name` is a writable string with a NUL at its end.
    if unsafe { libc::mkdtemp(name.as_mut_ptr().cast()) }.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    name.pop();
    Ok(std::ffi::OsString::from_vec(name).into())
}

pub fn data_dir() -> PathBuf {
    match std::env::var_os("CELLSURF_HOME") {
        Some(d) => PathBuf::from(d),
        None => home().join(".cellsurf"),
    }
}

/// Make the data directory, for this user's eyes only: it holds the history,
/// cookies and what sites stored. One that `CELLSURF_HOME` names and that
/// exists is left as it is.
pub fn prepare_data_dir() {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let dir = data_dir();
    if let Some(parent) = dir.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
    if std::env::var_os("CELLSURF_HOME").is_none() {
        // (earlier versions left it open to others)
        let shared = |m: &std::fs::Metadata| m.is_dir() && m.permissions().mode() & 0o077 != 0;
        if std::fs::symlink_metadata(&dir).is_ok_and(|m| shared(&m)) {
            let _ = std::fs::set_permissions(&dir, PermissionsExt::from_mode(0o700));
        }
    }
}

/// Where the native engine keeps cookies and what sites stored: all that
/// its process may open of the data directory.
pub fn native_dir() -> PathBuf {
    use std::os::unix::fs::DirBuilderExt;
    let dir = data_dir().join("native");
    if !dir.exists() {
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
        // up to 0.2.0 they were next to the user's other files
        for name in ["storage", "cookies", "https-only"] {
            let old = data_dir().join(format!("native-{name}"));
            let _ = std::fs::rename(old, dir.join(name));
        }
    }
    dir
}

/// Where Chromium is installed.
#[cfg(feature = "cef")]
pub fn chromium_dir() -> PathBuf {
    std::env::var_os("CELLSURF_CHROMIUM")
        .map(PathBuf::from)
        .unwrap_or_else(|| data_dir().join("chromium"))
}

pub fn download_dir() -> PathBuf {
    home().join("Downloads")
}

/// Every directory that cellsurf and Chromium write to.
#[cfg(target_os = "linux")]
pub fn writable(args: &crate::args::Args) -> Vec<PathBuf> {
    let mut dirs = vec![data_dir(), download_dir(), std::env::temp_dir()];
    // (not made in the data directory before there is a Chromium)
    #[cfg(feature = "cef")]
    dirs.extend(Some(chromium_dir()).filter(|d| !d.starts_with(data_dir())));
    dirs.extend(args.profile.as_ref().map(PathBuf::from));
    for d in &dirs {
        let _ = std::fs::create_dir_all(d);
    }
    let files = [
        &args.dump_png,
        &args.dump_console,
        &args.dump_boxes,
        &args.dump_text,
        &args.dump_layout,
    ];
    dirs.extend(files.into_iter().flatten().map(|f| {
        let dir = Path::new(f).parent().unwrap_or(Path::new("/"));
        Path::new(".").join(dir)
    }));
    dirs
}

/// `path` as people write it: `~` for the home directory.
pub fn tidy(path: &str) -> String {
    match Path::new(path).strip_prefix(home()) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.to_string(),
    }
}

/// Is the Chromium profile at `dir` locked by a running process?
#[cfg_attr(not(feature = "cef"), allow(dead_code))]
fn profile_in_use(dir: &Path) -> bool {
    // Chromium's SingletonLock is a symlink to "<hostname>-<pid>".
    match std::fs::read_link(dir.join("SingletonLock")) {
        Ok(target) => {
            let t = target.to_string_lossy();
            match t.rsplit('-').next().and_then(|p| p.parse::<i32>().ok()) {
                Some(pid) => unsafe { libc::kill(pid, 0) == 0 },
                None => true,
            }
        }
        Err(_) => false,
    }
}

/// The Chromium profile to use. A persistent profile is shared between
/// runs; if another cellsurf is using it, fall back to a temporary one.
#[cfg_attr(not(feature = "cef"), allow(dead_code))]
pub fn cef_profile(explicit: Option<&str>, temp: bool) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        return Ok(PathBuf::from(p));
    }
    let persistent = data_dir().join("cef-profile");
    if !temp && !profile_in_use(&persistent) {
        return Ok(persistent);
    }
    let tmp = temp_dir().map_err(|e| format!("can't make a temporary profile: {e}"))?;
    TEMP_PROFILE.with(|t| *t.borrow_mut() = Some(tmp.clone()));
    Ok(tmp)
}

thread_local! {
    static TEMP_PROFILE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Remove the temporary profile, if one was created.
pub fn cleanup_temp_profile() {
    TEMP_PROFILE.with(|t| {
        if let Some(p) = t.borrow_mut().take() {
            let _ = std::fs::remove_dir_all(p);
        }
    });
}

/// Point stdout and stderr at `log` (appending). Returns a handle to the
/// original stderr for reporting fatal errors after the UI is gone.
pub fn redirect_stdio(log: &Path) -> Option<std::fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    if let Some(dir) = log.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .ok()?;
    unsafe {
        let orig = libc::dup(2);
        libc::dup2(file.as_raw_fd(), 1);
        libc::dup2(file.as_raw_fd(), 2);
        if orig >= 0 {
            Some(std::fs::File::from_raw_fd(orig))
        } else {
            None
        }
    }
}

/// As [`redirect_stdio`], into a file that has no name: for private browsing,
/// whose log would name addresses.
pub fn redirect_nowhere() -> Option<std::fs::File> {
    let dir = temp_dir().ok()?;
    let orig = redirect_stdio(&dir.join("log"));
    let _ = std::fs::remove_dir_all(dir);
    orig
}

/// Print a message on the original stderr (see [`redirect_stdio`]).
pub fn report(stderr: &Option<std::fs::File>, msg: &str) {
    use std::io::Write;
    match stderr {
        Some(f) => {
            let mut f: &std::fs::File = f;
            let _ = writeln!(f, "{msg}");
        }
        None => eprintln!("{msg}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_temporary_directory_is_private_and_new() {
        let (a, b) = (temp_dir().unwrap(), temp_dir().unwrap());
        assert_ne!(a, b);
        for d in [&a, &b] {
            let mode = std::fs::metadata(d).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
            std::fs::remove_dir(d).unwrap();
        }
    }

    #[test]
    fn the_user_database_knows_a_home() {
        assert!(home_from_passwd().is_none_or(|d| d.is_absolute()));
    }
}
