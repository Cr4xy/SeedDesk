//! Exact descriptor custody supplied by the Rust-test runtime, never a host path.

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

const REQUEST_ENV: &str = "SEEDDESK_TEST_FILESYSTEM_REQUEST_FD";
pub(crate) const PATH_ENV: &str = "SEEDDESK_SEALED_TEST_FILESYSTEM";
pub(crate) const MAX_FILE_BYTES: libc::rlim_t = 8 * 1024 * 1024;

pub(crate) struct Fixture {
    pub tree: File,
    pub target: std::ffi::CString,
}

pub(crate) fn path() -> io::Result<PathBuf> {
    let home = crate::account_home()
        .ok_or_else(|| io::Error::other("no account home for a filesystem fixture"))?
        .canonicalize()?;
    if !home.is_absolute()
        || ["/tmp", "/var/tmp", "/run", "/proc", "/sys", "/dev"]
            .iter()
            .any(|private| home.starts_with(private))
    {
        return Err(io::Error::other(
            "the filesystem fixture needs a nonprivate account home",
        ));
    }
    Ok(home.join(".seeddesk-test-filesystem"))
}

pub(crate) fn request() -> io::Result<Fixture> {
    let descriptor = std::env::var(REQUEST_ENV)
        .ok()
        .and_then(|number| number.parse::<i32>().ok())
        .filter(|number| *number > 2)
        .ok_or_else(|| {
            io::Error::other(
                "no per-test filesystem request socket; run through the Rust-test runtime",
            )
        })?;
    // The inherited socket is custody of this test process. Keep a CLOEXEC
    // duplicate for the request and prevent the original reaching sealed execs.
    let socket = unsafe {
        if libc::fcntl(descriptor, libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
            return Err(io::Error::last_os_error());
        }
        let duplicate = libc::fcntl(descriptor, libc::F_DUPFD_CLOEXEC, 3);
        if duplicate < 0 {
            return Err(io::Error::last_os_error());
        }
        OwnedFd::from_raw_fd(duplicate)
    };
    // The anonymous endpoint must still name the runtime that directly owns
    // this test. It accepts neither a pathname nor a connectable socket.
    let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of_val(&peer) as libc::socklen_t;
    let mut kind = 0_i32;
    let mut kind_length = std::mem::size_of_val(&kind) as libc::socklen_t;
    unsafe {
        if libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut peer as *mut libc::ucred).cast(),
            &mut length,
        ) < 0
            || libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_TYPE,
                (&mut kind as *mut i32).cast(),
                &mut kind_length,
            ) < 0
        {
            return Err(io::Error::last_os_error());
        }
        if peer.pid != libc::getppid() || peer.uid != libc::getuid() || kind != libc::SOCK_SEQPACKET
        {
            return Err(io::Error::other(
                "filesystem request endpoint is not this test's owning runtime",
            ));
        }
    }
    let mut reply = [0_u8; 1024];
    // usize storage gives cmsghdr the alignment it requires.
    let mut control = [0_usize; 8];
    let mut vector = libc::iovec {
        iov_base: reply.as_mut_ptr().cast(),
        iov_len: reply.len(),
    };
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut vector;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = std::mem::size_of_val(&control);
    // Only a fixed allocation request crosses this anonymous, per-test socket.
    // No path or filesystem metadata is ever accepted from the test.
    let length = unsafe {
        let request = b"filesystem-v1";
        if libc::send(
            socket.as_raw_fd(),
            request.as_ptr().cast(),
            request.len(),
            libc::MSG_NOSIGNAL,
        ) != request.len() as isize
        {
            return Err(io::Error::last_os_error());
        }
        libc::recvmsg(socket.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC)
    };
    if length < 0 {
        return Err(io::Error::last_os_error());
    }
    let header = unsafe { libc::CMSG_FIRSTHDR(&message) };
    if header.is_null() {
        return Err(io::Error::other(format!(
            "filesystem fixture refused: {}",
            String::from_utf8_lossy(&reply[..length as usize])
        )));
    }
    let received = unsafe {
        if (*header).cmsg_level != libc::SOL_SOCKET
            || (*header).cmsg_type != libc::SCM_RIGHTS
            || (*header).cmsg_len != libc::CMSG_LEN(std::mem::size_of::<i32>() as u32) as usize
        {
            return Err(io::Error::other("invalid filesystem custody reply"));
        }
        File::from_raw_fd(libc::CMSG_DATA(header).cast::<i32>().read_unaligned())
    };
    if length != 2
        || &reply[..2] != b"ok"
        || message.msg_flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC) != 0
        || !unsafe { libc::CMSG_NXTHDR(&message, header) }.is_null()
    {
        return Err(io::Error::other("invalid filesystem custody envelope"));
    }
    let metadata = received.metadata()?;
    if !metadata.is_dir()
        || metadata.mode() & 0o7777 != 0o700
        || metadata.uid() != unsafe { libc::getuid() }
        // descriptor-path: in-process lists the directory this process received
        || std::fs::read_dir(format!("/proc/self/fd/{}", received.as_raw_fd()))?
            .next()
            .is_some()
    {
        return Err(io::Error::other(
            "filesystem custody is not a fresh owned 0700 directory",
        ));
    }
    Ok(Fixture {
        tree: received,
        target: crate::path_cstring(&path()?)?,
    })
}
