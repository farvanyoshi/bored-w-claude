//! The controlling terminal: raw mode, size, I/O, signals and guaranteed
//! restoration of the user's terminal on exit, signal or panic.

use std::io;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::input::{Event, Response};

/// Terminal size in cells and (if the terminal reports it) pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WinSize {
    pub rows: u16,
    pub cols: u16,
    pub xpixel: u16,
    pub ypixel: u16,
}

struct RestoreState {
    fd: RawFd,
    termios: libc::termios,
    leave_seq: Vec<u8>,
}

static RESTORE: Mutex<Option<RestoreState>> = Mutex::new(None);
static SIG_PIPE_W: AtomicI32 = AtomicI32::new(-1);
static SIG_PIPE_R: AtomicI32 = AtomicI32::new(-1);
static GOT_WINCH: AtomicBool = AtomicBool::new(false);
static GOT_TERM: AtomicBool = AtomicBool::new(false);

/// The terminal device. Reads are non-blocking (VMIN=0, VTIME=0) once raw
/// mode is enabled; writes are blocking.
pub struct Tty {
    fd: RawFd,
    owns_fd: bool,
    orig: Option<libc::termios>,
}

impl Tty {
    /// Open `/dev/tty` (works even when stdin/stdout are redirected).
    pub fn open() -> io::Result<Tty> {
        let path = c"/dev/tty";
        let fd = unsafe {
            libc::open(
                path.as_ptr(),
                libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Tty {
            fd,
            owns_fd: true,
            orig: None,
        })
    }

    /// Use an existing file descriptor (e.g. a pty in tests).
    pub fn from_fd(fd: RawFd) -> Tty {
        Tty {
            fd,
            owns_fd: false,
            orig: None,
        }
    }

    pub fn fd(&self) -> RawFd {
        self.fd
    }

    pub fn is_tty(&self) -> bool {
        unsafe { libc::isatty(self.fd) == 1 }
    }

    /// Switch to raw mode. `leave_seq` is written (after restoring termios)
    /// on [`Tty::restore`], process exit via signal, or panic.
    pub fn enable_raw(&mut self, leave_seq: &[u8]) -> io::Result<()> {
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(self.fd, &mut t) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let orig = t;
        t.c_iflag &= !(libc::IGNBRK
            | libc::BRKINT
            | libc::PARMRK
            | libc::ISTRIP
            | libc::INLCR
            | libc::IGNCR
            | libc::ICRNL
            | libc::IXON);
        t.c_oflag &= !libc::OPOST;
        t.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ICANON | libc::ISIG | libc::IEXTEN);
        t.c_cflag &= !(libc::CSIZE | libc::PARENB);
        t.c_cflag |= libc::CS8;
        t.c_cc[libc::VMIN] = 0;
        t.c_cc[libc::VTIME] = 0;
        if unsafe { libc::tcsetattr(self.fd, libc::TCSAFLUSH, &t) } != 0 {
            return Err(io::Error::last_os_error());
        }
        self.orig = Some(orig);
        *RESTORE.lock().unwrap() = Some(RestoreState {
            fd: self.fd,
            termios: orig,
            leave_seq: leave_seq.to_vec(),
        });
        Ok(())
    }

    /// Update the sequence written when the terminal is restored.
    pub fn set_leave_sequence(&self, leave_seq: &[u8]) {
        if let Some(state) = RESTORE.lock().unwrap().as_mut() {
            state.leave_seq = leave_seq.to_vec();
        }
    }

    /// Write the leave sequence, and wait up to `timeout` until the
    /// terminal has acted on it (it answers a DA1 query after it). Mouse
    /// reports already on their way are read here, not by the shell.
    pub fn leave(&mut self, timeout: Duration) {
        let seq = match RESTORE.lock().unwrap().as_mut() {
            Some(state) => std::mem::take(&mut state.leave_seq),
            None => return,
        };
        let _ = self.write_all(&[&seq, &b"\x1b[c"[..]].concat());
        let deadline = Instant::now() + timeout;
        let mut parser = crate::InputParser::new();
        let mut buf = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || !self.wait_readable(Some(left)) {
                return;
            }
            buf.clear();
            if !self.read_available(&mut buf).is_ok_and(|n| n > 0) {
                return;
            }
            let done = |e: &Event| matches!(e, Event::Response(Response::DeviceAttributes(_)));
            if parser.feed(&buf).iter().any(done) {
                return;
            }
        }
    }

    /// Restore the original mode and write the leave sequence.
    pub fn restore(&mut self) {
        restore_terminal();
        self.orig = None;
    }

    pub fn size(&self) -> WinSize {
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        if unsafe { libc::ioctl(self.fd, libc::TIOCGWINSZ, &mut ws) } != 0 {
            return WinSize {
                rows: 24,
                cols: 80,
                xpixel: 0,
                ypixel: 0,
            };
        }
        WinSize {
            rows: ws.ws_row,
            cols: ws.ws_col,
            xpixel: ws.ws_xpixel,
            ypixel: ws.ws_ypixel,
        }
    }

    pub fn write_all(&self, mut buf: &[u8]) -> io::Result<()> {
        while !buf.is_empty() {
            let n = unsafe { libc::write(self.fd, buf.as_ptr().cast(), buf.len()) };
            if n < 0 {
                let e = io::Error::last_os_error();
                match e.kind() {
                    io::ErrorKind::Interrupted => continue,
                    io::ErrorKind::WouldBlock => {
                        poll_fds(
                            &mut [libc::pollfd {
                                fd: self.fd,
                                events: libc::POLLOUT,
                                revents: 0,
                            }],
                            Some(Duration::from_millis(50)),
                        );
                        continue;
                    }
                    _ => return Err(e),
                }
            }
            buf = &buf[n as usize..];
        }
        Ok(())
    }

    /// Read whatever is available (possibly nothing).
    pub fn read_available(&self, out: &mut Vec<u8>) -> io::Result<usize> {
        let mut total = 0;
        let mut chunk = [0u8; 4096];
        loop {
            let n = unsafe { libc::read(self.fd, chunk.as_mut_ptr().cast(), chunk.len()) };
            if n < 0 {
                let e = io::Error::last_os_error();
                match e.kind() {
                    io::ErrorKind::Interrupted => continue,
                    io::ErrorKind::WouldBlock => break,
                    _ => return Err(e),
                }
            }
            if n == 0 {
                break;
            }
            out.extend_from_slice(&chunk[..n as usize]);
            total += n as usize;
            if (n as usize) < chunk.len() {
                break;
            }
        }
        Ok(total)
    }

    /// Wait until the tty is readable or the timeout passes.
    pub fn wait_readable(&self, timeout: Option<Duration>) -> bool {
        let mut fds = [libc::pollfd {
            fd: self.fd,
            events: libc::POLLIN,
            revents: 0,
        }];
        poll_fds(&mut fds, timeout) > 0 && fds[0].revents & libc::POLLIN != 0
    }
}

impl Drop for Tty {
    fn drop(&mut self) {
        if self.orig.is_some() {
            self.restore();
        }
        if self.owns_fd {
            unsafe { libc::close(self.fd) };
        }
    }
}

/// Restore the terminal from any context (used by the panic hook).
pub fn restore_terminal() {
    let guard = RESTORE.lock();
    let mut guard = match guard {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(state) = guard.take() {
        let mut seq = &state.leave_seq[..];
        while !seq.is_empty() {
            let n = unsafe { libc::write(state.fd, seq.as_ptr().cast(), seq.len()) };
            if n > 0 {
                seq = &seq[n as usize..];
            } else if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                break;
            }
        }
        // FLUSH: unread mouse reports must not reach the shell
        unsafe { libc::tcsetattr(state.fd, libc::TCSAFLUSH, &state.termios) };
    }
}

static CONTAINED: std::sync::OnceLock<fn() -> bool> = std::sync::OnceLock::new();

/// Tell the panic hook how to recognise panics that will be caught (e.g.
/// inside a page's JavaScript): those leave the terminal alone.
pub fn set_contained_panic_check(f: fn() -> bool) {
    let _ = CONTAINED.set(f);
}

/// Install a panic hook that restores the terminal before printing.
pub fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !CONTAINED.get().is_some_and(|f| f()) {
            restore_terminal();
        }
        prev(info);
    }));
}

/// poll(2) wrapper; returns the number of ready fds (0 on timeout/EINTR).
pub fn poll_fds(fds: &mut [libc::pollfd], timeout: Option<Duration>) -> i32 {
    let ms = match timeout {
        None => -1,
        Some(d) => d.as_millis().min(i32::MAX as u128) as i32,
    };
    #[cfg(target_os = "macos")]
    if fds.iter().all(|f| (0..1024).contains(&f.fd)) {
        return select_fds(fds, ms);
    }
    let r = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
    r.max(0)
}

/// poll(2) in terms of select(2): on macOS, poll fails for /dev/tty. The
/// descriptors must be below `FD_SETSIZE`.
#[cfg(target_os = "macos")]
fn select_fds(fds: &mut [libc::pollfd], ms: i32) -> i32 {
    // SAFETY: the sets are initialized by FD_ZERO, the descriptors in range,
    // and every pointer is to a local.
    unsafe {
        let mut read: libc::fd_set = std::mem::zeroed();
        let mut write: libc::fd_set = std::mem::zeroed();
        libc::FD_ZERO(&mut read);
        libc::FD_ZERO(&mut write);
        let mut top = 0;
        for f in fds.iter_mut() {
            f.revents = 0;
            top = top.max(f.fd + 1);
            if f.events & libc::POLLIN != 0 {
                libc::FD_SET(f.fd, &mut read);
            }
            if f.events & libc::POLLOUT != 0 {
                libc::FD_SET(f.fd, &mut write);
            }
        }
        let mut tv = libc::timeval {
            tv_sec: (ms / 1000).into(),
            tv_usec: ms % 1000 * 1000,
        };
        let timeout = if ms < 0 {
            std::ptr::null_mut()
        } else {
            &raw mut tv
        };
        if libc::select(top, &mut read, &mut write, std::ptr::null_mut(), timeout) <= 0 {
            return 0;
        }
        let mut ready = 0;
        for f in fds.iter_mut() {
            if libc::FD_ISSET(f.fd, &read) {
                f.revents |= libc::POLLIN;
                // readable with nothing to read: the other end is gone
                let mut n: libc::c_int = 0;
                if libc::ioctl(f.fd, libc::FIONREAD, &mut n) != 0 || n == 0 {
                    f.revents |= libc::POLLHUP;
                }
            }
            if libc::FD_ISSET(f.fd, &write) {
                f.revents |= libc::POLLOUT;
            }
            ready += i32::from(f.revents != 0);
        }
        ready
    }
}

extern "C" fn on_signal(sig: libc::c_int) {
    if sig == libc::SIGWINCH {
        GOT_WINCH.store(true, Ordering::SeqCst);
    } else {
        GOT_TERM.store(true, Ordering::SeqCst);
    }
    let fd = SIG_PIPE_W.load(Ordering::SeqCst);
    if fd >= 0 {
        let b = [sig as u8];
        unsafe { libc::write(fd, b.as_ptr().cast(), 1) };
    }
}

/// A self-pipe that becomes readable on SIGWINCH / SIGTERM / SIGINT /
/// SIGHUP or when [`wake`] is called from another thread.
pub struct SignalPipe {
    pub read_fd: RawFd,
}

/// Create the pipe and install the signal handlers (idempotent).
pub fn install_signal_pipe() -> io::Result<SignalPipe> {
    let existing = SIG_PIPE_R.load(Ordering::SeqCst);
    if existing >= 0 {
        return Ok(SignalPipe { read_fd: existing });
    }
    let mut fds = [0 as RawFd; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    for &fd in &fds {
        unsafe {
            let fl = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
    SIG_PIPE_R.store(fds[0], Ordering::SeqCst);
    SIG_PIPE_W.store(fds[1], Ordering::SeqCst);
    for sig in [libc::SIGWINCH, libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
            sa.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
    }
    Ok(SignalPipe { read_fd: fds[0] })
}

/// Wake the main loop (safe from any thread).
pub fn wake() {
    let fd = SIG_PIPE_W.load(Ordering::SeqCst);
    if fd >= 0 {
        let b = [0u8];
        unsafe { libc::write(fd, b.as_ptr().cast(), 1) };
    }
}

impl SignalPipe {
    /// Drain the pipe; returns (resized, terminate_requested).
    pub fn drain(&self) -> (bool, bool) {
        let mut buf = [0u8; 64];
        while unsafe { libc::read(self.read_fd, buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
        (
            GOT_WINCH.swap(false, Ordering::SeqCst),
            GOT_TERM.swap(false, Ordering::SeqCst),
        )
    }
}
