//! System calls that the standard library has no function for.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;

/// Room for one file descriptor, aligned like the header it starts with.
type Control = [u64; 3];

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
    // of `control`, so the header and the descriptor are written inside it.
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

/// The next file descriptor that comes from the other end of `from`.
pub(crate) fn recv_fd(from: &UnixStream) -> io::Result<OwnedFd> {
    let mut byte = [0u8];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    let mut control: Control = [0; 3];
    loop {
        // SAFETY: as in `send_fd`. Without the padding that `CMSG_SPACE`
        // counts there is room for one descriptor only. The kernel closes
        // the others, and the one that arrived belongs to nobody else.
        unsafe {
            let mut msg: libc::msghdr = std::mem::zeroed();
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = control.as_mut_ptr().cast();
            msg.msg_controllen = libc::CMSG_LEN(4) as _;
            let n = libc::recvmsg(from.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC);
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            let c = libc::CMSG_FIRSTHDR(&msg);
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            if c.is_null()
                || (*c).cmsg_level != libc::SOL_SOCKET
                || (*c).cmsg_type != libc::SCM_RIGHTS
                || ((*c).cmsg_len as usize) < libc::CMSG_LEN(4) as usize
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let fd = libc::CMSG_DATA(c).cast::<i32>().read_unaligned();
            return Ok(OwnedFd::from_raw_fd(fd));
        }
    }
}

/// Leave the terminal, and close every file but the first three: what the
/// shell had open when it started this process, the terminal among it. No
/// key or escape sequence can then be faked. To be called before anything
/// is opened.
pub(crate) fn let_go() {
    // SAFETY: no pointers, and nothing here uses those descriptors.
    unsafe {
        libc::setsid();
        if libc::syscall(libc::SYS_close_range, 3, u32::MAX, 0) != 0 {
            // (Linux before 5.9)
            (3..4096).for_each(|fd| {
                libc::close(fd);
            });
        }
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
    use std::io::{Read, Write};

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
}
