//! What the kernel is told to refuse, whatever happens to this program.
//!
//! * [`write_only_below`]: the whole browser and all it starts can make,
//!   change and remove files in its own directories only. Chromium's
//!   sandbox holds the processes that run pages, but not the ones that talk
//!   to servers. If one of those was taken over, it could still change what
//!   the user's other programs run at their next start (`~/.bashrc`).
//! * [`lock_up`]: the page process opens nothing but a few directories, and
//!   may make only the system calls it needs.
//! * [`lock_up_drawing`]: the same for the Chromium process that draws WebGL,
//!   which Chromium's sandbox can't hold.
//!
//! Files are Landlock's part (Linux 5.13 and later), system calls seccomp's.
//! Both hold for the thread that asks and all it starts from then on, and
//! can't be undone.

use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const EXECUTE: u64 = 1;
const WRITE_FILE: u64 = 1 << 1;
const READ_FILE: u64 = 1 << 2;
const READ_DIR: u64 = 1 << 3;
const REMOVE_DIR: u64 = 1 << 4;
const REMOVE_FILE: u64 = 1 << 5;
const MAKE_DIR: u64 = 1 << 7;
const MAKE_FILE: u64 = 1 << 8;
const REFER: u64 = 1 << 13;
const TRUNCATE: u64 = 1 << 14;
const IOCTL_DEVICE: u64 = 1 << 15;

/// To read what is there.
pub(crate) const READ: u64 = READ_FILE | READ_DIR;
/// To keep files in a directory.
pub(crate) const KEEP: u64 =
    READ | WRITE_FILE | TRUNCATE | REMOVE_FILE | REMOVE_DIR | MAKE_FILE | MAKE_DIR | REFER;

/// `struct landlock_ruleset_attr`
#[repr(C)]
#[derive(Default)]
struct Ruleset {
    files: u64,
    /// Binding (1) and connecting (2) TCP sockets.
    net: u64,
    /// Not to reach abstract Unix sockets (1) and signals (2) of others.
    scoped: u64,
}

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

/// The version of Landlock that the kernel has, below 1 if none.
fn landlock_version() -> i32 {
    const VERSION: usize = 1;
    landlock(libc::SYS_landlock_create_ruleset, [0, 0, VERSION, 0])
}

/// Refuse `rights` to files, except for those given for each path and what
/// is below it; with `alone`, connections and signals too. Returns whether
/// the kernel can do that; where it can't, nothing changes.
fn restrict(rights: u64, allowed: &[(PathBuf, u64)], alone: bool) -> bool {
    let version = landlock_version();
    if version < 1 {
        return false;
    }
    // as far as this kernel knows them
    let mut known = REFER - 1;
    for (since, right) in [(2, REFER), (3, TRUNCATE), (5, IOCTL_DEVICE)] {
        if version >= since {
            known |= right;
        }
    }
    let rules = Ruleset {
        files: rights & known,
        net: if alone && version >= 4 { 3 } else { 0 },
        scoped: if alone && version >= 6 { 3 } else { 0 },
    };
    let ptr = std::ptr::from_ref(&rules) as usize;
    // (the size of the struct as the kernel's version has it)
    let size = match version {
        ..4 => 8,
        4 | 5 => 16,
        _ => 24,
    };
    let set = landlock(libc::SYS_landlock_create_ruleset, [ptr, size, 0, 0]);
    if set < 0 {
        return false;
    }
    // SAFETY: a new descriptor that nobody else has.
    let set = unsafe { File::from_raw_fd(set) };
    let ruleset = set.as_raw_fd() as usize;
    for (path, allowed) in allowed {
        let opened = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH)
            .open(path);
        let Ok(at) = opened else { continue };
        let mut allowed = allowed & rules.files;
        if !at.metadata().is_ok_and(|m| m.is_dir()) {
            allowed &= EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE | IOCTL_DEVICE;
        }
        let rule = PathBeneath {
            allowed,
            dir: at.as_raw_fd(),
        };
        let ptr = std::ptr::from_ref(&rule) as usize;
        landlock(libc::SYS_landlock_add_rule, [ruleset, 1, ptr, 0]);
    }
    no_new_rights() && landlock(libc::SYS_landlock_restrict_self, [ruleset, 0, 0, 0]) == 0
}

/// Promise that nothing started from here gains rights, which Landlock and
/// seccomp ask for.
fn no_new_rights() -> bool {
    // SAFETY: no pointers.
    unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0 }
}

/// From now on this thread and everything it starts can write below `dirs`
/// only. To be called before there are other threads. Returns whether the
/// kernel can do that.
///
/// A feature that writes elsewhere has to have its directory named in
/// `cellsurf/src/paths.rs`.
pub fn write_only_below(dirs: &[PathBuf]) -> bool {
    // everything that makes or removes files
    let rights = WRITE_FILE | (REFER - REMOVE_DIR) | REFER | TRUNCATE;
    // devices and process settings: there the usual rights decide
    let mut allowed: Vec<(PathBuf, u64)> = ["/dev", "/proc"]
        .map(|d| (d.into(), WRITE_FILE | TRUNCATE))
        .into();
    allowed.push(("/dev/shm".into(), !0));
    allowed.extend(dirs.iter().map(|d| (d.clone(), !0)));
    restrict(rights, &allowed, false)
}

/// Make this the page process: from now on this thread and those it starts
/// open only the paths in `files`, with the rights given ([`READ`],
/// [`KEEP`]), and make only the system calls of a program that computes and
/// talks over the sockets it was given. Returns which of the two holds.
/// To be called before there are other threads.
pub(crate) fn lock_up(files: &[(PathBuf, u64)]) -> (bool, bool) {
    let every = IOCTL_DEVICE | (IOCTL_DEVICE - 1);
    let files = restrict(every, files, true);
    let calls = no_new_rights() && install(&program());
    (files, calls)
}

/// Make this the process that draws WebGL for the Chromium engine, or the one
/// it is forked from: from now on it reads Chromium in `chromium`, this
/// program, the system's libraries, what the system says about its processors
/// and PCI devices, and `/proc`, writes no file, and makes only
/// the system calls that drawing takes. Returns whether all of it holds;
/// if not, the process must not go on. To be called before there are other
/// threads.
///
/// Chromium draws WebGL in software with SwiftShader, which turns pages'
/// shaders into machine code and starts threads before Chromium's own sandbox
/// is set up, so that Chromium leaves it out.
pub fn lock_up_drawing(chromium: &Path) -> bool {
    // a display is out of reach from here, and with these set SwiftShader's
    // host library (ANGLE) tries to reach one
    std::env::remove_var("DISPLAY");
    std::env::remove_var("WAYLAND_DISPLAY");
    let every = IOCTL_DEVICE | (IOCTL_DEVICE - 1);
    let mut files: Vec<(PathBuf, u64)> = [
        "/usr/lib",
        "/usr/lib64",
        "/usr/local/lib",
        "/lib",
        "/lib64",
        "/etc/ld.so.cache",
        "/proc",
        "/sys/devices/system/cpu",
        "/dev/urandom",
    ]
    .map(|p| (p.into(), READ))
    .into();
    files.push((chromium.into(), READ));
    files.extend(std::env::current_exe().map(|exe| (exe, READ)));
    // Chromium asks libpci, where there is one, which graphics cards the
    // machine has, and libpci ends the process if it can't list them
    const PCI: &str = "/sys/bus/pci/devices";
    files.push((PCI.into(), READ));
    let cards = std::fs::read_dir(PCI).into_iter().flatten().flatten();
    // (each a link to the device's own directory)
    files.extend(cards.filter_map(|card| Some((card.path().canonicalize().ok()?, READ))));
    can_lock_up_drawing()
        && restrict(every, &files, true)
        && no_new_rights()
        && install(&drawing_program())
}

/// Does this kernel have what [`lock_up_drawing`] needs?
pub fn can_lock_up_drawing() -> bool {
    ARCH.is_some() && landlock_version() >= 1
}

// ------------------------------------------------------------- seccomp

#[cfg(target_arch = "x86_64")]
const ARCH: Option<u32> = Some(0xc000_003e);
#[cfg(target_arch = "aarch64")]
const ARCH: Option<u32> = Some(0xc000_00b7);
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const ARCH: Option<u32> = None;

const ALLOW: u32 = 0x7fff_0000;
const KILL: u32 = 0x8000_0000;
const fn error(code: i32) -> u32 {
    0x0005_0000 | code as u32
}

/// What an argument of a system call has to be.
enum Test {
    /// These bits and no others.
    Only(u32),
    /// All of these bits.
    Has(u32),
    /// One of these.
    OneOf(&'static [u32]),
    /// No pointer: all 64 bits are zero.
    Null,
    /// Not all of these bits at once.
    NotAll(u32),
}

/// Calls that are allowed whatever their arguments: memory, threads, time,
/// open files and sockets, and paths, which Landlock judges.
const CALLS: &[libc::c_long] = &[
    libc::SYS_futex,
    libc::SYS_read,
    libc::SYS_write,
    libc::SYS_recvfrom,
    libc::SYS_sendto,
    libc::SYS_madvise,
    libc::SYS_munmap,
    libc::SYS_mremap,
    libc::SYS_brk,
    libc::SYS_clock_gettime,
    libc::SYS_clock_nanosleep,
    libc::SYS_nanosleep,
    libc::SYS_gettimeofday,
    libc::SYS_readv,
    libc::SYS_writev,
    libc::SYS_pread64,
    libc::SYS_pwrite64,
    libc::SYS_recvmsg,
    libc::SYS_sendmsg,
    libc::SYS_shutdown,
    libc::SYS_getsockopt,
    libc::SYS_getsockname,
    libc::SYS_getpeername,
    libc::SYS_ppoll,
    libc::SYS_close,
    libc::SYS_lseek,
    libc::SYS_fstat,
    libc::SYS_newfstatat,
    libc::SYS_statx,
    libc::SYS_openat,
    libc::SYS_getdents64,
    libc::SYS_mkdirat,
    libc::SYS_unlinkat,
    libc::SYS_renameat,
    libc::SYS_renameat2,
    libc::SYS_ftruncate,
    libc::SYS_fsync,
    libc::SYS_fdatasync,
    libc::SYS_flock,
    libc::SYS_getrandom,
    libc::SYS_getpid,
    libc::SYS_gettid,
    libc::SYS_sched_yield,
    libc::SYS_sched_getaffinity,
    libc::SYS_set_robust_list,
    libc::SYS_rseq,
    libc::SYS_membarrier,
    libc::SYS_sigaltstack,
    libc::SYS_rt_sigaction,
    libc::SYS_rt_sigprocmask,
    libc::SYS_rt_sigreturn,
    libc::SYS_restart_syscall,
    libc::SYS_exit,
    libc::SYS_exit_group,
    // the same calls under their older names
    #[cfg(target_arch = "x86_64")]
    libc::SYS_poll,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_open,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_mkdir,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_unlink,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_rename,
];

/// Calls that are allowed if this argument passes this test, else the error
/// is `EPERM`.
fn judged() -> Vec<(libc::c_long, u32, Test)> {
    // code can be read and written, but not made
    let data = Test::Only((libc::PROT_READ | libc::PROT_WRITE) as u32);
    let data_too = Test::Only((libc::PROT_READ | libc::PROT_WRITE) as u32);
    vec![
        (libc::SYS_mmap, 2, data),
        (libc::SYS_mprotect, 2, data_too),
        // threads, not processes
        (libc::SYS_clone, 0, Test::Has(libc::CLONE_THREAD as u32)),
        // to itself (`abort`)
        (libc::SYS_tgkill, 0, Test::OneOf(&[])),
        // blocking or not
        (libc::SYS_ioctl, 1, Test::OneOf(&[libc::FIONBIO as u32])),
        // not who is to get signals about a file
        (
            libc::SYS_fcntl,
            1,
            Test::OneOf(&[
                libc::F_GETFD as u32,
                libc::F_SETFD as u32,
                libc::F_GETFL as u32,
                libc::F_SETFL as u32,
                libc::F_DUPFD_CLOEXEC as u32,
            ]),
        ),
        // connected pairs only. (A datagram socket could write to any Unix
        // socket that has a name.)
        (
            libc::SYS_socketpair,
            0,
            Test::OneOf(&[libc::AF_UNIX as u32]),
        ),
        (
            libc::SYS_socketpair,
            1,
            Test::OneOf(&[(libc::SOCK_STREAM | libc::SOCK_CLOEXEC) as u32]),
        ),
        // timeouts and "no delay"
        (
            libc::SYS_setsockopt,
            2,
            Test::OneOf(&[
                libc::TCP_NODELAY as u32,
                libc::SO_RCVTIMEO as u32,
                libc::SO_SNDTIMEO as u32,
            ]),
        ),
        // names for threads and memory
        (
            libc::SYS_prctl,
            0,
            Test::OneOf(&[libc::PR_SET_NAME as u32, libc::PR_SET_VMA as u32]),
        ),
        // read its own limits, don't set any
        (libc::SYS_prlimit64, 0, Test::OneOf(&[0])),
        (libc::SYS_prlimit64, 2, Test::Null),
    ]
}

/// What drawing with Chromium takes on top of [`CALLS`], whatever the
/// arguments: found by tracing it on real 3D sites.
const DRAWING_CALLS: &[libc::c_long] = &[
    libc::SYS_capset,
    libc::SYS_chdir,
    libc::SYS_dup,
    libc::SYS_epoll_create1,
    libc::SYS_epoll_ctl,
    libc::SYS_epoll_pwait,
    libc::SYS_eventfd2,
    libc::SYS_faccessat,
    libc::SYS_getcwd,
    libc::SYS_geteuid,
    libc::SYS_memfd_create,
    libc::SYS_pipe2,
    libc::SYS_pkey_alloc,
    libc::SYS_readlinkat,
    libc::SYS_statfs,
    libc::SYS_sysinfo,
    libc::SYS_uname,
    // the zygote waits for the processes it forked
    libc::SYS_wait4,
    libc::SYS_waitid,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_access,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_epoll_wait,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_readlink,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_stat,
];

/// The calls of the drawing process that depend on their arguments.
fn drawing_judged() -> Vec<(libc::c_long, u32, Test)> {
    // SwiftShader writes code and then runs it, never both at once
    let changeable = || Test::NotAll((libc::PROT_WRITE | libc::PROT_EXEC) as u32);
    const NAMESPACES: i32 = libc::CLONE_NEWNS
        | libc::CLONE_NEWCGROUP
        | libc::CLONE_NEWUTS
        | libc::CLONE_NEWIPC
        | libc::CLONE_NEWUSER
        | libc::CLONE_NEWPID
        | libc::CLONE_NEWNET
        | 0x80; // CLONE_NEWTIME
    let mut judged = vec![
        (libc::SYS_mmap, 2, changeable()),
        (libc::SYS_mprotect, 2, changeable()),
        (libc::SYS_pkey_mprotect, 2, changeable()),
        // threads, and the zygote's children
        (libc::SYS_clone, 0, Test::Only(!NAMESPACES as u32)),
        (libc::SYS_ioctl, 1, Test::OneOf(&[libc::FIONBIO as u32])),
        // not who is to get signals about a file
        (
            libc::SYS_fcntl,
            1,
            Test::OneOf(&[
                libc::F_GETFD as u32,
                libc::F_SETFD as u32,
                libc::F_GETFL as u32,
                libc::F_SETFL as u32,
                libc::F_DUPFD as u32,
                libc::F_DUPFD_CLOEXEC as u32,
                libc::F_ADD_SEALS as u32,
                libc::F_GET_SEALS as u32,
            ]),
        ),
        // connected pairs only, as in `judged`
        (
            libc::SYS_socketpair,
            0,
            Test::OneOf(&[libc::AF_UNIX as u32]),
        ),
        (
            libc::SYS_socketpair,
            1,
            Test::OneOf(&[
                libc::SOCK_STREAM as u32,
                (libc::SOCK_STREAM | libc::SOCK_CLOEXEC) as u32,
                libc::SOCK_SEQPACKET as u32,
                (libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC) as u32,
            ]),
        ),
        (
            libc::SYS_setsockopt,
            2,
            Test::OneOf(&[libc::SO_PASSCRED as u32]),
        ),
        (
            libc::SYS_prctl,
            0,
            Test::OneOf(&[
                libc::PR_SET_NAME as u32,
                libc::PR_GET_NAME as u32,
                libc::PR_SET_VMA as u32,
            ]),
        ),
        // its own limits
        (libc::SYS_prlimit64, 0, Test::OneOf(&[0])),
    ];
    // The zygote ends a process of its own that hangs. Since version 6,
    // Landlock keeps signals from reaching anything else; before that, none
    // are sent.
    if landlock_version() >= 6 {
        judged.push((libc::SYS_kill, 1, Test::OneOf(&[libc::SIGKILL as u32])));
    }
    judged
}

fn program() -> Vec<libc::sock_filter> {
    filter(&[CALLS], &judged())
}

fn drawing_program() -> Vec<libc::sock_filter> {
    filter(&[CALLS, DRAWING_CALLS], &drawing_judged())
}

/// The filter, as a program for the kernel (`struct sock_filter`): the calls
/// in `calls` and those of `judged` that pass their tests are made, any other
/// is refused.
fn filter(
    calls: &[&[libc::c_long]],
    judged: &[(libc::c_long, u32, Test)],
) -> Vec<libc::sock_filter> {
    let Some(arch) = ARCH else { return Vec::new() };
    let op = |code: u32, jt: u8, jf: u8, k: u32| libc::sock_filter {
        code: code as u16,
        jt,
        jf,
        k,
    };
    // offsets in `struct seccomp_data`; of the 64-bit arguments the lower
    // half, which is all the kernel looks at in these (but for pointers)
    let load = |at: u32| op(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0, at);
    let answer = |v: u32| op(libc::BPF_RET | libc::BPF_K, 0, 0, v);
    let jump =
        |test: u32, k: u32, jt: u8, jf: u8| op(libc::BPF_JMP | test | libc::BPF_K, jt, jf, k);
    const EQ: u32 = libc::BPF_JEQ;
    let mut p = vec![load(4), jump(EQ, arch, 1, 0), answer(KILL), load(0)];
    for &call in calls.iter().copied().flatten() {
        p.extend([jump(EQ, call as u32, 0, 1), answer(ALLOW)]);
    }
    for (i, (call, ..)) in judged.iter().enumerate() {
        if i > 0 && judged[i - 1].0 == *call {
            continue; // (part of the one before)
        }
        let mut body = Vec::new();
        for (_, arg, test) in judged.iter().filter(|j| j.0 == *call) {
            body.push(load(16 + 8 * arg));
            let own = [std::process::id()];
            match test {
                Test::Only(bits) => body.push(jump(libc::BPF_JSET, !bits, 0, 1)),
                Test::Has(bits) => body.push(jump(libc::BPF_JSET, *bits, 1, 0)),
                Test::NotAll(bits) => body.extend([
                    op(libc::BPF_ALU | libc::BPF_AND | libc::BPF_K, 0, 0, *bits),
                    jump(EQ, *bits, 0, 1),
                ]),
                Test::Null => {
                    body.extend([jump(EQ, 0, 0, 2), load(16 + 8 * arg + 4), jump(EQ, 0, 1, 0)])
                }
                Test::OneOf(all) => {
                    let all = if all.is_empty() { &own[..] } else { all };
                    for (n, &v) in all.iter().enumerate() {
                        body.push(jump(EQ, v, (all.len() - n) as u8, 0));
                    }
                }
            }
            body.push(answer(error(libc::EPERM)));
        }
        body.push(answer(ALLOW));
        p.push(jump(EQ, *call as u32, 0, body.len() as u8));
        p.append(&mut body);
    }
    // the C library then uses `clone`, whose flags can be read
    p.extend([
        jump(EQ, libc::SYS_clone3 as u32, 0, 1),
        answer(error(libc::ENOSYS)),
        answer(error(libc::EPERM)),
    ]);
    p
}

fn install(program: &[libc::sock_filter]) -> bool {
    if program.is_empty() {
        return false;
    }
    let p = libc::sock_fprog {
        len: program.len() as u16,
        filter: program.as_ptr().cast_mut(),
    };
    // SAFETY: the kernel copies the program, which it only reads.
    unsafe {
        libc::prctl(
            libc::PR_SET_SECCOMP,
            libc::SECCOMP_MODE_FILTER,
            std::ptr::from_ref(&p),
        ) == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn writing_stays_in_the_given_directories() {
        let dir = std::env::temp_dir().join(format!("cs-remote-jail-{}", std::process::id()));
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

    /// Nothing that a page process could do on the orders of a page gets it
    /// further.
    #[test]
    fn a_locked_up_thread_can_do_little() {
        use std::net::{TcpListener, TcpStream};
        use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
        let dir = std::env::temp_dir().join(format!("cs-remote-lock-{}", std::process::id()));
        for d in ["own", "fonts", "home"] {
            fs::create_dir_all(dir.join(d)).unwrap();
            fs::write(dir.join(d).join("x"), d).unwrap();
        }
        let named = UnixListener::bind(dir.join("home/bus")).unwrap();
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let given = TcpStream::connect(addr).unwrap();
        let d = dir.clone();
        let locked = std::thread::spawn(move || {
            let at = |f: &str| d.join(f);
            let (files, calls) = lock_up(&[(at("own"), KEEP), (at("fonts"), READ)]);
            if calls {
                // connections and other programs
                assert!(TcpStream::connect(addr).is_err());
                assert!(TcpListener::bind("127.0.0.1:0").is_err());
                assert!(UnixStream::connect(at("home/bus")).is_err());
                assert!(UnixDatagram::pair().is_err() && UnixDatagram::unbound().is_err());
                assert!(std::process::Command::new("/bin/true").status().is_err());
                // SAFETY: calls that are refused; what the pointers are to
                // is not looked at.
                unsafe {
                    let null = std::ptr::null_mut::<libc::c_void>();
                    assert_eq!(libc::kill(libc::getppid(), 0), -1);
                    assert_eq!(libc::syscall(libc::SYS_tgkill, 1, 1, 0), -1);
                    assert_eq!(libc::ptrace(libc::PTRACE_ATTACH, 1, null, null), -1);
                    assert_eq!(
                        libc::syscall(libc::SYS_process_vm_readv, 1, 0, 0, 0, 0, 0),
                        -1
                    );
                    assert_eq!(libc::syscall(libc::SYS_execve, 0, 0, 0), -1);
                    assert_eq!(libc::fork(), -1);
                    assert_eq!(libc::prctl(libc::PR_SET_DUMPABLE, 1), -1);
                    // no new code
                    let prot = libc::PROT_READ | libc::PROT_EXEC;
                    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
                    assert_eq!(libc::mmap(null, 4096, prot, flags, -1, 0), libc::MAP_FAILED);
                    let page = libc::mmap(null, 4096, libc::PROT_READ, flags, -1, 0);
                    assert_ne!(page, libc::MAP_FAILED);
                    assert_eq!(libc::mprotect(page, 4096, prot), -1);
                    assert_eq!(libc::ioctl(0, libc::TIOCSTI, c"x".as_ptr()), -1);
                }
                // what it needs works
                std::io::Write::write_all(&mut &given, b"hi").unwrap();
                given.set_nonblocking(true).unwrap();
                assert!(UnixStream::pair().is_ok());
                assert_eq!(std::thread::spawn(|| 5).join().unwrap(), 5);
            }
            if files {
                for f in ["home/x", "home", ".", "/etc/passwd", "/proc/self/environ"] {
                    let e = File::open(at(f)).unwrap_err();
                    assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied, "{f}");
                }
                assert!(fs::write(at("home/y"), "").is_err());
                assert!(fs::remove_file(at("home/x")).is_err());
                assert!(fs::rename(at("own/x"), at("home/x")).is_err());
                assert!(fs::write(at("fonts/x"), "").is_err());
                // a link to elsewhere gives nothing
                assert!(std::os::unix::fs::symlink(at("home/x"), at("own/l")).is_err());
                assert!(fs::hard_link(at("home/x"), at("own/l")).is_err());
                assert_eq!(fs::read(at("fonts/x")).unwrap(), b"fonts");
                fs::create_dir(at("own/d")).unwrap();
                fs::write(at("own/d/y"), "y").unwrap();
                fs::rename(at("own/d/y"), at("own/x")).unwrap();
            }
            (files, calls)
        });
        let (files, calls) = locked.join().unwrap();
        // (every system that this is tested on has seccomp)
        assert!(calls);
        if files {
            assert_eq!(fs::read(dir.join("own/x")).unwrap(), b"y");
        }
        drop(named);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The process that draws WebGL starts threads and forks, but reaches
    /// no further than the one that runs pages.
    #[test]
    fn what_draws_webgl_can_do_little() {
        let home = std::env::temp_dir().join(format!("cs-remote-draws-{}", std::process::id()));
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("x"), "mine").unwrap();
        let chromium = home.join("chromium");
        fs::create_dir_all(&chromium).unwrap();
        fs::write(chromium.join("x"), "theirs").unwrap();
        let (h, c) = (home.clone(), chromium.clone());
        let mut other = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let outsider = other.id() as i32;
        // (asked here: a locked up thread can't)
        let signals_scoped = landlock_version() >= 6;
        let locked = std::thread::spawn(move || {
            assert!(can_lock_up_drawing(), "this kernel has Landlock");
            assert!(lock_up_drawing(&c));
            // what it needs
            assert_eq!(fs::read(c.join("x")).unwrap(), b"theirs");
            assert!(fs::read("/proc/self/status").is_ok());
            assert_eq!(std::thread::spawn(|| 5).join().unwrap(), 5);
            // (libpci ends the process if it can't)
            for card in fs::read_dir("/sys/bus/pci/devices").into_iter().flatten() {
                assert!(fs::read(card.unwrap().path().join("vendor")).is_ok());
            }
            // files
            for f in [h.join("x"), "/etc/passwd".into()] {
                let e = File::open(&f).unwrap_err();
                assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied, "{f:?}");
            }
            assert!(fs::write(h.join("y"), "").is_err());
            assert!(fs::write(c.join("x"), "").is_err());
            assert!(fs::write("/dev/shm/cs-remote-draws", "").is_err());
            // connections, programs, other processes, namespaces
            assert!(std::net::TcpListener::bind("127.0.0.1:0").is_err());
            assert!(std::os::unix::net::UnixDatagram::pair().is_err());
            assert!(std::process::Command::new("/bin/true").status().is_err());
            // SAFETY: calls that are refused, but for `fork`, whose child
            // only exits.
            unsafe {
                let null = std::ptr::null_mut::<libc::c_void>();
                assert_eq!(libc::syscall(libc::SYS_socket, 1, 1, 0), -1);
                assert_eq!(libc::syscall(libc::SYS_execve, 0, 0, 0), -1);
                assert_eq!(libc::kill(libc::getpid(), 0), -1);
                assert_eq!(libc::syscall(libc::SYS_tgkill, 1, 1, 0), -1);
                assert_eq!(libc::ptrace(libc::PTRACE_ATTACH, 1, null, null), -1);
                assert_eq!(libc::unshare(libc::CLONE_NEWUSER), -1);
                let flags = libc::CLONE_NEWUSER | libc::SIGCHLD;
                assert_eq!(libc::syscall(libc::SYS_clone, flags, 0, 0, 0, 0), -1);
                // code that can be changed
                let all = libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC;
                let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
                assert_eq!(libc::mmap(null, 4096, all, flags, -1, 0), libc::MAP_FAILED);
                // SwiftShader writes code, then runs it
                let page = libc::mmap(null, 4096, libc::PROT_READ | libc::PROT_WRITE, flags, -1, 0);
                assert_ne!(page, libc::MAP_FAILED);
                let run = libc::PROT_READ | libc::PROT_EXEC;
                assert_eq!(libc::mprotect(page, 4096, run), 0);
                assert_eq!(libc::mprotect(page, 4096, all), -1);
                // the zygote forks it
                let child = libc::fork();
                if child == 0 {
                    libc::_exit(0);
                }
                let mut status = 1;
                assert_eq!(libc::waitpid(child, &mut status, 0), child);
                assert_eq!(status, 0);
                // and ends one that hangs, where that reaches no further
                assert_eq!(libc::kill(outsider, libc::SIGKILL), -1);
                if signals_scoped {
                    let child = libc::fork();
                    if child == 0 {
                        libc::sleep(60);
                        libc::_exit(0);
                    }
                    assert_eq!(libc::kill(child, libc::SIGKILL), 0);
                    assert_eq!(libc::waitpid(child, &mut status, 0), child);
                }
            }
        });
        let done = locked.join();
        let running = other.try_wait().unwrap().is_none();
        let _ = other.kill();
        let _ = other.wait();
        assert!(running, "a process outside was ended");
        fs::remove_dir_all(&home).unwrap();
        done.unwrap();
    }

    /// Nor does it reach the limits of the user's other programs, which could
    /// end them.
    #[test]
    fn limits_can_be_read_but_not_set() {
        let mut other = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let pid = other.id() as i32;
        let done = std::thread::spawn(move || {
            assert!(lock_up(&[]).1);
            let map = |at: usize| {
                let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
                // SAFETY: new memory at a place of the kernel's choice, or at
                // an address that nothing here uses.
                unsafe {
                    let prot = libc::PROT_READ | libc::PROT_WRITE;
                    let fixed = if at == 0 {
                        0
                    } else {
                        libc::MAP_FIXED_NOREPLACE
                    };
                    let p = libc::mmap(at as _, 4096, prot, flags | fixed, -1, 0);
                    assert_ne!(p, libc::MAP_FAILED);
                    p.cast::<[u64; 2]>().write([7, 7]);
                    p as usize
                }
            };
            // (the second has a lower half of zeros)
            for new in [map(0), map(1 << 33)] {
                for whose in [0, pid] {
                    // SAFETY: `new` is a `struct rlimit64`.
                    let r = unsafe {
                        libc::syscall(libc::SYS_prlimit64, whose, libc::RLIMIT_NOFILE, new, 0)
                    };
                    assert_eq!(r, -1, "{whose} {new:x}");
                }
            }
            let mut own = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // SAFETY: the pointer is to a local that outlives the call.
            let read = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut own) };
            assert!(read == 0 && own.rlim_cur > 7);
        })
        .join();
        let _ = other.kill();
        let _ = other.wait();
        done.unwrap();
    }
}
