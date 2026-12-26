//! What macOS is told to refuse the page process, whatever happens to it.
//!
//! The system's sandbox ("Seatbelt", which Chromium's processes run in as
//! well) goes by a profile that refuses all it doesn't name: files,
//! connections, starting programs, signals, and talk to the system's
//! services (`mach-lookup`), which could open files or start programs for
//! it. It holds for the whole process and can't be undone.

use std::collections::BTreeSet;
use std::ffi::{c_char, c_int, CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

/// To read what is there.
pub(crate) const READ: u64 = 1;
/// To keep files in a directory.
pub(crate) const KEEP: u64 = 2;

/// What the engine needs besides its files: the processor's kind and
/// number of cores, its own threads, and pairs of sockets, on which its
/// requests go. (Connecting such a socket is `network-outbound`.)
///
/// `deny default` doesn't cover `process-info*`: without a rule of its own a
/// process can read the arguments and the environment of the user's other
/// programs (`KERN_PROCARGS2`), where some keep passwords.
const PROFILE: &str = r#"(version 1)
(deny default)
(allow sysctl-read (sysctl-name-prefix "hw."))
(allow signal (target self))
(deny process-info*)
(allow process-info* (target self))
(allow system-socket (socket-domain AF_UNIX))
(deny syscall-unix)
"#;

/// The system calls that it may make, as far as the system knows them, so
/// that less of the kernel is within its reach. (`sysctl` works though it
/// isn't named; the rules above see to what it may read.)
const CALLS: &str = "
    __disable_threadsignal __pthread_canceled __pthread_kill
    __pthread_sigmask __semwait_signal __semwait_signal_nocancel
    abort_with_payload access bsdthread_create bsdthread_ctl
    bsdthread_terminate change_fdguard_np chmod close close_nocancel
    crossarch_trap csops csops_audittoken dup dup2 exit faccessat fchmod fcntl
    fcntl_nocancel fdatasync fgetxattr flock fstat64 fstatat64 fstatfs64 fsync
    fsync_nocancel ftruncate getattrlist getattrlistbulk getdirentries64
    getegid getentropy geteuid getfsstat64 getgid getpeername getpid
    getpriority getrlimit getrusage getsockname getsockopt gettimeofday getuid
    getxattr guarded_close_np guarded_open_np ioctl issetugid kdebug_trace64
    kdebug_trace_string kdebug_typefilter kevent kevent_id kevent_qos kqueue
    kqueue_workloop_ctl lseek lstat64 madvise mincore mkdir mlock mmap mprotect
    msync munlock munmap open open_nocancel openat openat_nocancel pathconf
    poll poll_nocancel pread pread_nocancel psynch_cvbroad psynch_cvclrprepost
    psynch_cvsignal psynch_cvwait psynch_mutexdrop psynch_mutexwait
    psynch_rw_rdlock psynch_rw_unlock psynch_rw_wrlock pwrite pwrite_nocancel
    read read_nocancel readlink readv readv_nocancel recvfrom recvfrom_nocancel
    recvmsg recvmsg_nocancel rename rmdir select select_nocancel sendmsg
    sendmsg_nocancel sendto sendto_nocancel setsockopt shutdown sigaction
    sigaltstack sigprocmask sigreturn socketpair stat64 statfs64 sysctlbyname
    thread_selfid ulock_wait ulock_wait2 ulock_wake umask unlink unlinkat
    work_interval_ctl workq_kernreturn write write_nocancel writev
    writev_nocancel";

/// Make this the page process: from now on it opens only the paths in
/// `files`, with the rights given ([`READ`], [`KEEP`]), and does nothing else
/// to the system. Returns whether files, and all else, are kept from it. To
/// be called before there are other threads.
pub(crate) fn lock_up(files: &[(PathBuf, u64)]) -> (bool, bool) {
    let done = match enter(files) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("page process: {e}");
            false
        }
    };
    (done, done)
}

/// The rules, and the paths that they name as parameters, which need no
/// quoting.
#[derive(Default)]
struct Rules {
    text: String,
    names: Vec<CString>,
}

impl Rules {
    fn allow(&mut self, what: &str, kind: &str, path: &Path) {
        let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
            return;
        };
        let name = format!("P{}", self.names.len() / 2);
        self.text += &format!("(allow {what} ({kind} (param \"{name}\")))\n");
        self.names.extend([CString::new(name).unwrap(), path]);
    }
}

/// Where `path` leads, with all directories and links on the way there: a
/// link may lead to another (`/usr/share/zoneinfo` does).
fn follow(path: &Path, way: &mut BTreeSet<PathBuf>, links: &mut u32) -> PathBuf {
    let mut at = PathBuf::from("/");
    way.insert(at.clone());
    for c in path.components() {
        match c {
            Component::ParentDir => {
                at.pop();
            }
            Component::Normal(name) => {
                let next = at.join(name);
                way.insert(next.clone());
                at = match next.read_link() {
                    Ok(to) if *links > 0 => {
                        *links -= 1;
                        follow(&at.join(to), way, links)
                    }
                    _ => next,
                };
            }
            _ => {}
        }
    }
    at
}

fn rules(files: &[(PathBuf, u64)]) -> Rules {
    let mut r = Rules {
        text: PROFILE.into(),
        names: Vec::new(),
    };
    for call in CALLS.split_whitespace() {
        r.text += &format!(
            "(when (defined? 'SYS_{call}) (allow syscall-unix (syscall-number SYS_{call})))\n"
        );
    }
    // the directories and links that lead there
    let mut way = BTreeSet::new();
    for (path, rights) in files {
        // (the system judges by the path without links)
        let Ok(real) = path.canonicalize() else {
            continue;
        };
        let kind = if real.is_dir() { "subpath" } else { "literal" };
        r.allow("file-read*", kind, &real);
        if rights & KEEP != 0 {
            let write = "file-write-create file-write-data file-write-unlink file-write-mode";
            r.allow(write, kind, &real);
        }
        follow(path, &mut way, &mut 32);
    }
    for p in way {
        // (of a directory not what is in it)
        let link = p.is_symlink();
        let what = if link {
            "file-read*"
        } else {
            "file-read-metadata"
        };
        r.allow(what, "literal", &p);
    }
    // a link could lead the shell, which may open more, to a file
    r.text += "(deny file-write-create (vnode-type SYMLINK))\n";
    r
}

fn enter(files: &[(PathBuf, u64)]) -> Result<(), String> {
    type Init =
        unsafe extern "C" fn(*const c_char, u64, *const *const c_char, *mut *mut c_char) -> c_int;
    let rules = rules(files);
    let text = CString::new(rules.text).map_err(|e| e.to_string())?;
    let mut names: Vec<*const c_char> = rules.names.iter().map(|n| n.as_ptr()).collect();
    names.push(std::ptr::null());
    // SAFETY: the function, which Chromium uses as well, has this signature
    // since macOS 10.9. The strings and the list, which a null pointer ends,
    // outlive the call, and `error` is null or a string that it made.
    unsafe {
        let f = libc::dlsym(libc::RTLD_DEFAULT, c"sandbox_init_with_parameters".as_ptr());
        if f.is_null() {
            return Err("this system has no sandbox".into());
        }
        let init: Init = std::mem::transmute(f);
        let mut error = std::ptr::null_mut();
        if init(text.as_ptr(), 0, names.as_ptr(), &mut error) == 0 {
            return Ok(());
        }
        let why = match error.is_null() {
            true => "unknown".into(),
            false => CStr::from_ptr(error).to_string_lossy(),
        };
        Err(format!("the sandbox can't be entered: {why}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::io::Write;
    use std::net::{TcpListener, TcpStream, UdpSocket};
    use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
    use std::process::Command;

    extern "C" {
        static bootstrap_port: u32;
        static mach_task_self_: u32;
        fn bootstrap_look_up(from: u32, name: *const c_char, port: *mut u32) -> c_int;
        fn task_for_pid(from: u32, pid: c_int, task: *mut u32) -> c_int;
    }

    /// Does the system let a program of the user talk to this service?
    fn finds(service: &CStr) -> bool {
        let mut port = 0;
        // SAFETY: the pointers are to a string and a local.
        unsafe { bootstrap_look_up(bootstrap_port, service.as_ptr(), &mut port) == 0 }
    }

    /// The arguments and the environment of another program of the user.
    fn environment_of(pid: c_int) -> bool {
        let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        let mut b = vec![0u8; 1 << 20];
        let mut n = b.len();
        // SAFETY: `name` and `b` are as long as said.
        unsafe {
            let (b, null) = (b.as_mut_ptr().cast(), std::ptr::null_mut());
            libc::sysctl(name.as_mut_ptr(), 3, b, &mut n, null, 0) == 0
        }
    }

    /// Names the process id of another program to the locked up one.
    const PID: &str = "CS_REMOTE_OTHER_PID";
    const PASTEBOARD: &CStr = c"com.apple.pasteboard.1";
    const LAUNCH: &CStr = c"com.apple.coreservices.launchservicesd";

    /// Nothing that a page process could do on the orders of a page gets it
    /// to the user's files or programs.
    #[test]
    fn a_locked_up_process_can_do_little() {
        // (the sandbox holds for the process, so this is one of its own)
        const IN: &str = "CS_REMOTE_LOCKED_IN";
        const OTHER: &str = "CS_REMOTE_OTHER";
        if std::env::var_os(OTHER).is_some() {
            return std::thread::sleep(std::time::Duration::from_secs(60));
        }
        if let Some(dir) = std::env::var_os(IN) {
            return locked(&PathBuf::from(dir));
        }
        let dir = std::env::temp_dir().join(format!("cs-remote-lock-{}", std::process::id()));
        for d in ["own", "fonts", "home"] {
            fs::create_dir_all(dir.join(d)).unwrap();
            fs::write(dir.join(d).join("x"), d).unwrap();
        }
        // what is refused below works for others
        let _named = UnixListener::bind(dir.join("home/bus")).unwrap();
        assert!(UnixStream::connect(dir.join("home/bus")).is_ok());
        assert!(finds(PASTEBOARD) && finds(LAUNCH));
        assert!(environment_of(std::process::id() as c_int));
        // (a program that is neither its parent nor its child)
        let mut other = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "jail::tests::a_locked_up_process_can_do_little"])
            .args(["--nocapture", "--test-threads=1"])
            .env(OTHER, "1")
            .spawn()
            .unwrap();
        assert!(environment_of(other.id() as c_int));
        let name = "jail::tests::a_locked_up_process_can_do_little";
        let done = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture", "--test-threads=1"])
            .env(IN, &dir)
            .env(PID, other.id().to_string())
            .output()
            .unwrap();
        other.kill().unwrap();
        other.wait().unwrap();
        let said = String::from_utf8_lossy(&done.stdout) + String::from_utf8_lossy(&done.stderr);
        assert!(done.status.success(), "{said}");
        assert!(said.contains("locked and tried"), "{said}");
        assert_eq!(fs::read(dir.join("own/x")).unwrap(), b"y");
        assert_eq!(fs::read_dir(dir.join("home")).unwrap().count(), 2);
        assert_eq!(fs::read(dir.join("home/x")).unwrap(), b"home");
        fs::remove_dir_all(&dir).unwrap();
    }

    fn locked(dir: &Path) {
        let at = |f: &str| dir.join(f);
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let given = TcpStream::connect(addr).unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        // SAFETY: no pointers.
        let parent = unsafe { libc::getppid() };
        let other = std::env::var(PID).unwrap().parse().unwrap();
        let zones = PathBuf::from("/usr/share/zoneinfo");
        let files = [(at("own"), KEEP), (at("fonts"), READ), (zones, READ)];
        assert_eq!(lock_up(&files), (true, true));

        // files
        for f in [
            "home/x",
            "home",
            ".",
            "/etc/passwd",
            "/",
            "/Users",
            "/dev/tty",
        ] {
            assert!(File::open(at(f)).is_err(), "{f} opened");
        }
        for f in ["home", ".", "/", "/Users", "/Applications"] {
            assert!(fs::read_dir(at(f)).is_err(), "{f} listed");
        }
        assert!(fs::write(at("home/y"), "").is_err());
        assert!(fs::write(at("home/x"), "").is_err());
        assert!(fs::remove_file(at("home/x")).is_err());
        assert!(fs::rename(at("own/x"), at("home/x")).is_err());
        assert!(fs::rename(at("home/x"), at("own/z")).is_err());
        assert!(fs::create_dir(at("home/d")).is_err());
        assert!(fs::write(at("fonts/x"), "").is_err());
        assert!(fs::write(std::env::temp_dir().join("cs-remote-z"), "").is_err());
        // a link to elsewhere gives nothing
        assert!(std::os::unix::fs::symlink(at("home/x"), at("own/l")).is_err());
        assert!(fs::hard_link(at("home/x"), at("own/l")).is_err());

        // programs, and those that run already
        assert!(Command::new("/usr/bin/true").status().is_err());
        assert!(Command::new(std::env::current_exe().unwrap())
            .status()
            .is_err());
        // SAFETY: a child, if there was one, would end at once; the others
        // take no pointers but to a local.
        unsafe {
            let child = libc::fork();
            if child == 0 {
                libc::_exit(0);
            }
            assert_eq!(child, -1, "a child was started");
            assert_eq!(libc::kill(parent, 0), -1);
            assert_eq!(libc::kill(parent, libc::SIGCONT), -1);
            let mut task = 0;
            assert_ne!(task_for_pid(mach_task_self_, parent, &mut task), 0);
        }
        for pid in [parent, other] {
            assert!(!environment_of(pid), "the environment of another program");
        }

        // the system's services, which would do it for this process
        assert!(!finds(PASTEBOARD) && !finds(LAUNCH));

        // connections
        assert!(TcpStream::connect(addr).is_err());
        assert!(TcpListener::bind("127.0.0.1:0").is_err());
        assert!(UdpSocket::bind("127.0.0.1:0").is_err());
        assert!(udp.send_to(b"x", addr).is_err());
        assert!(UnixStream::connect(at("home/bus")).is_err());
        let datagram = UnixDatagram::unbound();
        assert!(datagram.is_err() || datagram.unwrap().connect(at("home/bus")).is_err());

        // what it needs works
        (&given).write_all(b"hi").unwrap();
        given.set_nonblocking(true).unwrap();
        let (a, b) = UnixStream::pair().unwrap();
        crate::sys::send_fd(&a, &given).unwrap();
        crate::sys::recv_fd(&b).unwrap();
        assert_eq!(std::thread::spawn(|| 5).join().unwrap(), 5);
        assert!(std::thread::available_parallelism().is_ok());
        assert!(fs::read("/usr/share/zoneinfo/Europe/Paris").is_ok());
        assert_eq!(fs::read(at("fonts/x")).unwrap(), b"fonts");
        fs::create_dir(at("own/d")).unwrap();
        // (as cookies are saved)
        use std::os::unix::fs::OpenOptionsExt;
        let mut new = fs::OpenOptions::new();
        let new = new.write(true).create(true).truncate(true).mode(0o600);
        let mut file = new.open(at("own/d/y")).unwrap();
        file.write_all(b"y").unwrap();
        file.sync_all().unwrap();
        file.lock().unwrap();
        fs::rename(at("own/d/y"), at("own/x")).unwrap();
        println!("locked and tried");
    }
}
