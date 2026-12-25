//! Gets Chromium ready for the `cef` engine. It is downloaded only when the
//! person asks for it (`--install-chromium`, which the installer can run).

use std::path::PathBuf;

use cs_cef::Progress;

/// What to tell someone who wants the `cef` engine and has no Chromium.
const MISSING: &str = "Chromium is not installed. Add it with `cellsurf --install-chromium`";

pub fn installed() -> bool {
    cs_cef::installed(&crate::paths::chromium_dir()).is_some()
}

/// Where Chromium is, once installed and loaded.
fn load(dir: PathBuf) -> Result<PathBuf, String> {
    cs_cef::load(&dir).map(|()| dir)
}

/// Chromium, loaded. With `sandbox`, a machine that can't have one is told so.
pub fn ready(sandbox: bool) -> Result<PathBuf, String> {
    let dir = cs_cef::installed(&crate::paths::chromium_dir()).ok_or(MISSING)?;
    if sandbox {
        cs_cef::check_sandbox()?;
    }
    load(dir)
}

/// `--install-chromium`: download it if needed, telling how far it is with
/// `say`, and see that it loads.
pub fn install(say: &dyn Fn(&str)) -> Result<(), String> {
    let root = crate::paths::chromium_dir();
    if let Some(dir) = cs_cef::installed(&root) {
        return load(dir).map(drop);
    }
    say(&format!(
        "cellsurf: downloading the Chromium engine ({} MB) to {}\n\
         Ctrl-C stops it; running this again continues.",
        cs_cef::download_size() / 1_000_000,
        root.display()
    ));
    let mut said = None;
    let dir = cs_cef::install(&root, &mut |p| {
        let tenth = match p {
            Progress::Downloading(have, all) => Some(have * 10 / all),
            Progress::Unpacking => None,
        };
        if said != Some(tenth) {
            said = Some(tenth);
            match tenth {
                Some(n) => say(&format!("  {}%", n * 10)),
                None => say("  unpacking"),
            }
        }
    })?;
    load(dir).map(drop)
}
