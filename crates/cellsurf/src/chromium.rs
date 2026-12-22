//! Gets Chromium ready for the `cef` engine: downloaded on first use.

use std::path::PathBuf;
use std::sync::Mutex;

use cs_cef::Progress;

/// Where Chromium is, once installed and loaded.
fn load(dir: PathBuf) -> Result<PathBuf, String> {
    cs_cef::load(&dir).map(|()| dir)
}

fn percent(p: Progress) -> Option<u64> {
    match p {
        Progress::Downloading(have, all) => Some(have * 100 / all),
        Progress::Unpacking => None,
    }
}

/// Before the screen is taken over: download Chromium if needed, telling
/// how far it is with `say`, and load it. With `sandbox`, a machine that
/// can't have one is told so before the download.
pub fn prepare(sandbox: bool, say: &dyn Fn(&str)) -> Result<PathBuf, String> {
    if sandbox {
        cs_cef::check_sandbox()?;
    }
    let root = crate::paths::chromium_dir();
    if let Some(dir) = cs_cef::installed(&root) {
        return load(dir);
    }
    say(&format!(
        "cellsurf: downloading the Chromium engine ({} MB, only this once) to {}\n\
         Ctrl-C stops it; the next start continues. `--engine native` starts without it.",
        cs_cef::download_size() / 1_000_000,
        root.display()
    ));
    let mut said = None;
    let dir = cs_cef::install(&root, &mut |p| {
        let tenth = percent(p).map(|n| n / 10);
        if said != Some(tenth) {
            said = Some(tenth);
            match tenth {
                Some(n) => say(&format!("  {}%", n * 10)),
                None => say("  unpacking"),
            }
        }
    })?;
    load(dir)
}

/// While browsing: like [`prepare`], but downloads in the background. Until
/// that is done this is an error that says how far it is.
pub fn ready(sandbox: bool) -> Result<PathBuf, String> {
    if sandbox {
        cs_cef::check_sandbox()?;
    }
    static DOWNLOAD: Mutex<Option<Result<Progress, String>>> = Mutex::new(None);
    let lock = || DOWNLOAD.lock().unwrap_or_else(|e| e.into_inner());
    let root = crate::paths::chromium_dir();
    if let Some(dir) = cs_cef::installed(&root) {
        return load(dir);
    }
    let mut state = lock();
    match state.take() {
        Some(Ok(p)) => {
            *state = Some(Ok(p));
            Err(match percent(p) {
                Some(n) => format!("downloading Chromium: {n}%, try again when it is done"),
                None => "unpacking Chromium, try again in a moment".into(),
            })
        }
        // reported once; the next attempt starts again
        Some(Err(e)) => Err(e),
        None => {
            let size = cs_cef::download_size();
            *state = Some(Ok(Progress::Downloading(0, size)));
            std::thread::spawn(move || {
                let done = cs_cef::install(&root, &mut |p| *lock() = Some(Ok(p)));
                *lock() = done.err().map(Err);
            });
            Err(format!(
                "downloading Chromium ({} MB), try again when it is done",
                size / 1_000_000
            ))
        }
    }
}
