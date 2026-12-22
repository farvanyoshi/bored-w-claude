//! Where cellsurf keeps its files (~/.cellsurf by default).

use std::path::PathBuf;

pub fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("CELLSURF_HOME") {
        return PathBuf::from(d);
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    home.join(".cellsurf")
}

/// Where Chromium is installed.
#[cfg(feature = "cef")]
pub fn chromium_dir() -> PathBuf {
    std::env::var_os("CELLSURF_CHROMIUM")
        .map(PathBuf::from)
        .unwrap_or_else(|| data_dir().join("chromium"))
}

pub fn download_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    home.join("Downloads")
}

/// `path` as people write it: `~` for the home directory.
pub fn tidy(path: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    match path.strip_prefix(&home) {
        Some(rest) if !home.is_empty() && rest.starts_with('/') => format!("~{rest}"),
        _ => path.to_string(),
    }
}

/// Is the Chromium profile at `dir` locked by a running process?
#[cfg_attr(not(feature = "cef"), allow(dead_code))]
fn profile_in_use(dir: &std::path::Path) -> bool {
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
pub fn cef_profile(explicit: Option<&str>, temp: bool) -> PathBuf {
    if let Some(p) = explicit {
        return PathBuf::from(p);
    }
    let persistent = data_dir().join("cef-profile");
    if !temp && !profile_in_use(&persistent) {
        return persistent;
    }
    let tmp = std::env::temp_dir().join(format!("cellsurf-{}", std::process::id()));
    TEMP_PROFILE.with(|t| *t.borrow_mut() = Some(tmp.clone()));
    tmp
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
pub fn redirect_stdio(log: &std::path::Path) -> Option<std::fs::File> {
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
