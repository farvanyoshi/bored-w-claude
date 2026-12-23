//! Confine this program, and all it starts, to writing its own files.
//!
//! Chromium's sandbox holds the processes that run pages, but not the ones
//! that talk to servers, and the native engine is a single process. If a
//! hostile page or server took one of those over, it could still change
//! what the user's other programs run at their next start (`~/.bashrc`,
//! `~/.config`). With Landlock (Linux 5.13 and later) the kernel says no:
//! files can be made, changed and removed in the given directories only.
//!
//! A feature that writes elsewhere has to have its directory named in
//! [`crate::paths::writable`].

use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::PathBuf;

const WRITE_FILE: u64 = 1 << 1;
const REMOVE_DIR: u64 = 1 << 4;
const REFER: u64 = 1 << 13;
const TRUNCATE: u64 = 1 << 14;

/// `struct landlock_path_beneath_attr`
#[repr(C, packed)]
struct PathBeneath {
    allowed: u64,
    dir: i32,
}

/// The kernel's answer: a file descriptor or a version, or -1.
fn landlock(call: libc::c_long, args: [usize; 4]) -> i32 {
    // SAFETY: the callers pass what the kernel's documentation asks for;
    // the pointers among the arguments outlive the call.
    unsafe { libc::syscall(call, args[0], args[1], args[2], args[3]) as i32 }
}

/// From now on this thread and everything it starts can write below `dirs`
/// only. To be called before there are other threads. Returns whether the
/// kernel can do that; where it can't, nothing changes.
pub fn write_only_below(dirs: &[PathBuf]) -> bool {
    const VERSION: usize = 1;
    let version = landlock(libc::SYS_landlock_create_ruleset, [0, 0, VERSION, 0]);
    if version < 1 {
        return false;
    }
    // everything that makes or removes files, as far as this kernel knows it
    let mut rights: u64 = WRITE_FILE | (REFER - REMOVE_DIR);
    if version >= 2 {
        rights |= REFER;
    }
    if version >= 3 {
        rights |= TRUNCATE;
    }
    let ptr = std::ptr::from_ref(&rights) as usize;
    let rules = landlock(libc::SYS_landlock_create_ruleset, [ptr, 8, 0, 0]);
    if rules < 0 {
        return false;
    }
    // SAFETY: a new descriptor that nobody else has.
    let rules = unsafe { File::from_raw_fd(rules) };
    let allow = |dir: &str, allowed: u64| {
        let Ok(d) = File::open(dir) else { return };
        let rule = PathBeneath {
            allowed: allowed & rights,
            dir: d.as_raw_fd(),
        };
        let ptr = std::ptr::from_ref(&rule) as usize;
        let ruleset = rules.as_raw_fd() as usize;
        landlock(libc::SYS_landlock_add_rule, [ruleset, 1, ptr, 0]);
    };
    // devices and process settings: there the usual rights decide
    for dir in ["/dev", "/proc"] {
        allow(dir, WRITE_FILE | TRUNCATE);
    }
    allow("/dev/shm", !0);
    for dir in dirs.iter().filter_map(|d| d.to_str()) {
        allow(dir, !0);
    }
    // SAFETY: no pointers. (Landlock wants the promise that nothing started
    // from here gains rights.)
    let promised = unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } == 0;
    let ruleset = rules.as_raw_fd() as usize;
    promised && landlock(libc::SYS_landlock_restrict_self, [ruleset, 0, 0, 0]) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn writing_stays_in_the_given_directories() {
        let dir = std::env::temp_dir().join(format!("cellsurf-confine-{}", std::process::id()));
        let (own, other) = (dir.join("own"), dir.join("other"));
        fs::create_dir_all(own.join("sub")).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("rc"), "mine").unwrap();
        let (a, b) = (own.clone(), other.clone());
        // (it holds for the thread)
        let confined = std::thread::spawn(move || {
            if !write_only_below(std::slice::from_ref(&a)) {
                return false; // an old kernel
            }
            fs::write(a.join("sub/x"), "x").unwrap();
            fs::rename(a.join("sub/x"), a.join("y")).unwrap();
            fs::write("/dev/null", "x").unwrap();
            assert_eq!(fs::read(b.join("rc")).unwrap(), b"mine");
            assert!(fs::write(b.join("new"), "x").is_err());
            assert!(fs::OpenOptions::new()
                .append(true)
                .open(b.join("rc"))
                .is_err());
            assert!(fs::rename(a.join("y"), b.join("rc")).is_err());
            assert!(fs::remove_file(b.join("rc")).is_err());
            assert!(fs::create_dir(b.join("d")).is_err());
            assert!(std::os::unix::fs::symlink("/", b.join("l")).is_err());
            let rc = b.join("rc").display().to_string();
            let sh = std::process::Command::new("sh")
                .args(["-c", "echo x >> \"$0\"", &rc])
                .stderr(std::process::Stdio::null())
                .status();
            assert!(!sh.unwrap().success(), "nor can a program it starts");
            true
        });
        if confined.join().unwrap() {
            assert_eq!(fs::read(other.join("rc")).unwrap(), b"mine");
            assert_eq!(fs::read_dir(&other).unwrap().count(), 1);
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
