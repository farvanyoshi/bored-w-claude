//! System calls that the standard library has no function for.

use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;

/// Room for one file descriptor, aligned like the header it starts with.
type Control = [u64; 3];
/// Room for as many as fit in a message (Linux: 253; macOS: 2048 bytes).
type Many = [u64; 264];

/// macOS has no such flag for `recvmsg`.
#[cfg(target_os = "linux")]
const CLOEXEC: i32 = libc::MSG_CMSG_CLOEXEC;
#[cfg(target_os = "macos")]
const CLOEXEC: i32 = 0;

/// Give `fd` to the process at the other end of `to`.
pub(crate) fn send_fd(to: &UnixStream, fd: &impl AsRawFd) -> io::Result<()> {
    let mut byte = [1u8];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    let mut control: Control = [0; 3];
    // SAFETY: a zeroed `msghdr` is valid; the pointers in it are to locals
    // that outlive the call. `CMSG_SPACE(4)` is 24 on 64-bit Linux, the size
    // of `control`, and 16 on macOS, so the header and the descriptor are written inside it.
    let n = unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = libc::CMSG_SPACE(4) as _;
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN(4) as _;
        libc::CMSG_DATA(c)
            .cast::<i32>()
            .write_unaligned(fd.as_raw_fd());
        libc::sendmsg(to.as_raw_fd(), &msg, libc::MSG_NOSIGNAL)
    };
    match n {
        1 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// The next file descriptor that comes from the other end of `from`. If there
/// are more with it, they are closed.
pub(crate) fn recv_fd(from: &UnixStream) -> io::Result<OwnedFd> {
    let mut byte = [0u8];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    let mut control: Many = [0; 264];
    let mut got = Vec::new();
    // SAFETY: as in `send_fd`. All descriptors that a message can hold fit
    // in `control`. (If they didn't, macOS would leave the others open.)
    // Those that arrived belong to nobody else.
    unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        let n = loop {
            msg.msg_control = control.as_mut_ptr().cast();
            msg.msg_controllen = size_of::<Many>() as _;
            let n = libc::recvmsg(from.as_raw_fd(), &mut msg, CLOEXEC);
            let e = io::Error::last_os_error();
            if n >= 0 {
                break n;
            }
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        };
        let mut c = libc::CMSG_FIRSTHDR(&msg);
        while !c.is_null() {
            if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                let bytes = (*c).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                let first = libc::CMSG_DATA(c).cast::<i32>();
                for i in 0..bytes / 4 {
                    let fd = first.add(i).read_unaligned();
                    if CLOEXEC == 0 {
                        libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                    }
                    got.push(OwnedFd::from_raw_fd(fd));
                }
            }
            c = libc::CMSG_NXTHDR(&msg, c);
        }
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
    let first = got.into_iter().next();
    first.ok_or_else(|| io::ErrorKind::InvalidData.into())
}

/// macOS can lose a socket on its way if the sender closes its own copy
/// before it has arrived. So the sender waits for a word on `with`, which the
/// receiver gives with [`arrived`], or for the end of `with`.
pub(crate) fn wait_until_arrived(with: &UnixStream) {
    if cfg!(target_os = "macos") {
        let _ = (&*with).read(&mut [0]);
    }
}

pub(crate) fn arrived(with: &UnixStream) {
    if cfg!(target_os = "macos") {
        let _ = (&*with).write_all(&[1]);
    }
}

/// Let more than a few kilobytes be on their way, which is all that macOS
/// allows by itself.
pub(crate) fn room(socket: &UnixStream) {
    if cfg!(target_os = "macos") {
        let bytes: libc::c_int = 512 << 10;
        for what in [libc::SO_SNDBUF, libc::SO_RCVBUF] {
            // SAFETY: the pointer is to a local of the size given.
            unsafe {
                libc::setsockopt(
                    socket.as_raw_fd(),
                    libc::SOL_SOCKET,
                    what,
                    std::ptr::from_ref(&bytes).cast(),
                    size_of_val(&bytes) as _,
                )
            };
        }
    }
}

/// Leave the terminal, and close every file but the first three: what the
/// shell had open when it started this process, the terminal among it. No
/// key or escape sequence can then be faked. To be called before anything
/// is opened.
pub(crate) fn let_go() {
    // SAFETY: no pointers, and nothing here uses those descriptors.
    unsafe { libc::setsid() };
    close_all();
}

/// Close every file but the first three.
#[cfg(target_os = "linux")]
fn close_all() {
    // SAFETY: as above.
    unsafe {
        if libc::syscall(libc::SYS_close_range, 3, u32::MAX, 0) != 0 {
            // (Linux before 5.9)
            (3..4096).for_each(|fd| {
                libc::close(fd);
            });
        }
    }
}

#[cfg(target_os = "macos")]
fn close_all() {
    let Ok(open) = std::fs::read_dir("/dev/fd") else {
        return;
    };
    let number = |e: std::fs::DirEntry| e.file_name().to_str()?.parse::<i32>().ok();
    let open: Vec<i32> = open.flatten().filter_map(number).collect();
    for fd in open.into_iter().filter(|fd| *fd > 2) {
        // SAFETY: as above; the one of the directory is closed already.
        unsafe { libc::close(fd) };
    }
}

/// No image of the memory, which holds sign-ins, is left after a crash.
pub(crate) fn no_core_dump() {
    let none = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: the pointer is to a local that outlives the call.
    unsafe { libc::setrlimit(libc::RLIMIT_CORE, &none) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_descriptor_arrives() {
        let (a, b) = UnixStream::pair().unwrap();
        let (mut mine, theirs) = UnixStream::pair().unwrap();
        send_fd(&a, &theirs).unwrap();
        drop(theirs);
        let mut got = UnixStream::from(recv_fd(&b).unwrap());
        got.write_all(b"hi").unwrap();
        drop(got);
        let mut s = String::new();
        mine.read_to_string(&mut s).unwrap();
        assert_eq!(s, "hi");
        (&a).write_all(b"x").unwrap();
        assert!(recv_fd(&b).is_err(), "a byte without one");
        drop(a);
        assert!(recv_fd(&b).is_err(), "the end");
    }

    #[test]
    fn one_descriptor_is_taken_and_the_rest_closed() {
        let (a, b) = UnixStream::pair().unwrap();
        let (kept, theirs) = UnixStream::pair().unwrap();
        let two = [theirs.as_raw_fd(); 2];
        let mut byte = [1u8];
        let mut iov = libc::iovec {
            iov_base: byte.as_mut_ptr().cast(),
            iov_len: 1,
        };
        let mut control: Control = [0; 3];
        // SAFETY: as in `send_fd`; both descriptors fit in `control`.
        unsafe {
            let mut msg: libc::msghdr = std::mem::zeroed();
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = control.as_mut_ptr().cast();
            msg.msg_controllen = libc::CMSG_SPACE(8) as _;
            let c = libc::CMSG_FIRSTHDR(&msg);
            (*c).cmsg_level = libc::SOL_SOCKET;
            (*c).cmsg_type = libc::SCM_RIGHTS;
            (*c).cmsg_len = libc::CMSG_LEN(8) as _;
            libc::CMSG_DATA(c).cast::<[i32; 2]>().write_unaligned(two);
            assert_eq!(libc::sendmsg(a.as_raw_fd(), &msg, 0), 1);
        }
        drop(theirs);
        drop(recv_fd(&b).unwrap());
        // nobody has the other end any more
        kept.set_nonblocking(true).unwrap();
        assert_eq!((&kept).read(&mut byte).unwrap(), 0);
    }

    /// A page process can add descriptors to its messages, which the shell
    /// reads as bytes. (macOS doesn't close them, but the shell doesn't
    /// get them either: see the README.)
    #[test]
    #[cfg(target_os = "linux")]
    fn a_descriptor_that_nobody_asked_for_is_closed() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let (kept, theirs) = UnixStream::pair().unwrap();
        send_fd(&a, &theirs).unwrap();
        drop(theirs);
        b.read_exact(&mut [0]).unwrap();
        kept.set_nonblocking(true).unwrap();
        assert_eq!((&kept).read(&mut [0]).unwrap(), 0);
    }
}
