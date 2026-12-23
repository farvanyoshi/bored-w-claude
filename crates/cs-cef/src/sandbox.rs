//! Chromium's sandbox: may its processes be confined on this machine?
//!
//! A renderer runs whatever a page sends. Confined, one that a page takes
//! over can't open files, start programs or reach the network; Chromium
//! does that with user namespaces and seccomp, or, where namespaces are
//! off, with a small setuid helper (`chrome-sandbox`). With neither it
//! aborts, so [`check`] looks first and explains.

/// Why pages can't be confined here, and what to do about it.
#[cfg(target_os = "linux")]
pub fn check() -> Result<(), String> {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return Err(
            "Chromium can't confine web pages when it runs as root. Start cellsurf as an \
             ordinary user, or use the native engine (--engine native). --no-sandbox runs \
             Chromium unconfined: only for pages you trust."
                .into(),
        );
    }
    if namespaces_work() {
        return Ok(());
    }
    let helper = helper();
    if is_helper(&helper) {
        std::env::set_var(VAR, &helper);
        return Ok(());
    }
    let (why, fix) = if limited_by_apparmor() {
        let exe = std::env::current_exe().unwrap_or_default();
        ("Ubuntu's AppArmor rule", allow_in_apparmor(&exe))
    } else {
        ("user namespaces are off", String::new())
    };
    Err(format!(
        "This system doesn't let ordinary programs make a sandbox ({why}), so Chromium can't \
         confine web pages.{fix} You can also use the native engine (--engine native). \
         --no-sandbox runs Chromium unconfined: only for pages you trust."
    ))
}

/// Where Chromium looks for the helper.
#[cfg(target_os = "linux")]
const VAR: &str = "CHROME_DEVEL_SANDBOX";

#[cfg(target_os = "linux")]
fn helper() -> std::path::PathBuf {
    if let Some(p) = std::env::var_os(VAR) {
        return p.into();
    }
    let exe = std::env::current_exe().unwrap_or_default();
    exe.with_file_name("chrome-sandbox")
}

/// Can pages be confined only with the setuid helper?
#[cfg(target_os = "linux")]
pub fn needs_helper() -> bool {
    is_helper(&helper()) && !namespaces_work()
}

/// Does Ubuntu (23.10 and later) keep programs it doesn't know from using
/// their user namespaces?
#[cfg(target_os = "linux")]
fn limited_by_apparmor() -> bool {
    std::fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
        .is_ok_and(|v| v.trim() == "1")
}

/// How to make cellsurf a program Ubuntu knows, as its own browsers are.
#[cfg(target_os = "linux")]
fn allow_in_apparmor(exe: &std::path::Path) -> String {
    let exe = exe.display().to_string().replace('\'', r"'\''");
    let file = "/etc/apparmor.d/cellsurf";
    format!(
        " To allow it for cellsurf, run this once:\n  \
         echo 'abi <abi/4.0>, profile cellsurf \"{exe}\" flags=(unconfined) {{ userns, }}' | \
         sudo tee {file} && sudo apparmor_parser -r {file}\n"
    )
}

/// Elsewhere there is nothing to check (macOS confines anybody's processes,
/// see macos.rs).
#[cfg(not(target_os = "linux"))]
pub fn check() -> Result<(), String> {
    Ok(())
}

/// Is `path` a setuid helper that only root can have put there?
#[cfg(target_os = "linux")]
fn is_helper(path: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_file() && m.uid() == 0 && m.mode() & 0o4111 == 0o4111)
}

/// Can this user make a user namespace and act as its administrator?
/// Tried in a child process. Making one is not enough: under Ubuntu's
/// AppArmor rule that works, but then everything in it is refused.
#[cfg(target_os = "linux")]
fn namespaces_work() -> bool {
    // SAFETY: the child calls only async-signal-safe functions (system
    // calls) and `_exit`, as it must when the parent has other threads.
    unsafe {
        let child = libc::fork();
        if child == 0 {
            let ok = libc::unshare(libc::CLONE_NEWUSER) == 0
                && libc::unshare(libc::CLONE_NEWPID | libc::CLONE_NEWNET) == 0;
            libc::_exit(if ok { 0 } else { 1 });
        }
        if child < 0 {
            return false;
        }
        let mut status = 0;
        while libc::waitpid(child, &mut status, 0) < 0 {
            if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return false;
            }
        }
        libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn only_a_root_owned_setuid_file_is_a_helper() {
        use std::os::unix::fs::PermissionsExt;
        let f = std::env::temp_dir().join(format!("cs-cef-helper-{}", std::process::id()));
        assert!(!is_helper(&f), "missing");
        std::fs::write(&f, "").unwrap();
        assert!(!is_helper(&f), "not setuid");
        std::fs::set_permissions(&f, PermissionsExt::from_mode(0o4755)).unwrap();
        let root = unsafe { libc::geteuid() } == 0;
        assert_eq!(is_helper(&f), root, "setuid, but whose?");
        let link = f.with_extension("link");
        std::os::unix::fs::symlink(&f, &link).unwrap();
        assert!(!is_helper(&link), "a link may be pointed elsewhere later");
        let _ = std::fs::remove_file(&f);
        let _ = std::fs::remove_file(&link);
    }

    #[test]
    fn root_is_refused() {
        if unsafe { libc::geteuid() } == 0 {
            assert!(check().unwrap_err().contains("root"));
        }
    }
}
