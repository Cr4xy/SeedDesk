//! Version one, bounded binary framing shared by the spawner and the root
//! controller: a little-endian length header carrying any descriptors, then
//! the opaque body.
use crate::sys_socket as sys;
use std::{
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    os::unix::net::UnixStream,
};
pub const MAX_BODY: usize = 256 * 1024;
pub const MAX_FDS: usize = 64;

pub fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
pub const fn aligned(n: usize) -> usize {
    (n + std::mem::size_of::<usize>() - 1) & !(std::mem::size_of::<usize>() - 1)
}
pub struct Packet {
    pub body: Vec<u8>,
    pub fds: Vec<OwnedFd>,
}

pub fn ancillary(control: &[usize], message: &sys::MsgHdr) -> io::Result<Vec<OwnedFd>> {
    let mut fds = Vec::new();
    let mut offset = 0;
    let mut malformed = message.controllen > std::mem::size_of_val(control);
    while offset + std::mem::size_of::<sys::CmsgHdr>() <= message.controllen
        && message.controllen <= std::mem::size_of_val(control)
    {
        let cmsg = unsafe {
            &*control
                .as_ptr()
                .cast::<u8>()
                .add(offset)
                .cast::<sys::CmsgHdr>()
        };
        let head = aligned(std::mem::size_of::<sys::CmsgHdr>());
        if cmsg.len < head || cmsg.len > message.controllen - offset {
            malformed = true;
            break;
        }
        if cmsg.level == sys::SOL_SOCKET && cmsg.kind == sys::SCM_RIGHTS {
            let count = (cmsg.len - head) / std::mem::size_of::<RawFd>();
            for index in 0..count {
                let fd = unsafe {
                    *control
                        .as_ptr()
                        .cast::<u8>()
                        .add(offset + head)
                        .cast::<RawFd>()
                        .add(index)
                };
                fds.push(unsafe { OwnedFd::from_raw_fd(fd) });
            }
            malformed |= !(cmsg.len - head).is_multiple_of(std::mem::size_of::<RawFd>());
        } else {
            malformed = true;
        }
        offset += aligned(cmsg.len);
    }
    if malformed || message.flags & sys::MSG_CTRUNC != 0 || fds.len() > MAX_FDS {
        return Err(invalid("invalid spawner descriptors"));
    }
    Ok(fds)
}

pub fn send(stream: &mut UnixStream, body: &[u8], fds: &[RawFd]) -> io::Result<()> {
    if body.len() > MAX_BODY || fds.len() > MAX_FDS {
        return Err(invalid("oversized spawner message"));
    }
    send_raw(stream, &(body.len() as u32).to_le_bytes(), fds)?;
    stream.write_all(body)
}
/// Descriptor-bearing bytes for the fixed privileged compatibility protocol.
pub fn send_raw(stream: &mut UnixStream, bytes: &[u8], fds: &[RawFd]) -> io::Result<()> {
    if bytes.is_empty() || bytes.len() > MAX_BODY || fds.len() > MAX_FDS {
        return Err(invalid("oversized descriptor message"));
    }
    let mut vec = sys::Iovec {
        base: bytes.as_ptr().cast_mut().cast(),
        len: bytes.len(),
    };
    let mut control = [0usize; 36];
    let mut message = sys::MsgHdr {
        name: std::ptr::null_mut(),
        namelen: 0,
        iov: &raw mut vec,
        iovlen: 1,
        control: control.as_mut_ptr().cast(),
        controllen: 0,
        flags: 0,
    };
    if !fds.is_empty() {
        let length = aligned(std::mem::size_of::<sys::CmsgHdr>()) + std::mem::size_of_val(fds);
        message.controllen = aligned(length);
        unsafe {
            let cmsg = message.control.cast::<sys::CmsgHdr>();
            (*cmsg).len = length;
            (*cmsg).level = sys::SOL_SOCKET;
            (*cmsg).kind = sys::SCM_RIGHTS;
            std::ptr::copy_nonoverlapping(
                fds.as_ptr(),
                message
                    .control
                    .cast::<u8>()
                    .add(aligned(std::mem::size_of::<sys::CmsgHdr>()))
                    .cast(),
                fds.len(),
            );
        }
    }
    let n = unsafe { sys::sendmsg(stream.as_raw_fd(), &raw const message, sys::MSG_NOSIGNAL) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    if n == 0 || n as usize > bytes.len() {
        return Err(invalid("spawner header was not sent"));
    }
    stream.write_all(&bytes[n as usize..])
}
pub fn receive(stream: &mut UnixStream) -> io::Result<Packet> {
    let deadline = stream
        .read_timeout()?
        .map(|timeout| sys::watchdog() + timeout);
    fn read_exact(
        stream: &mut UnixStream,
        mut bytes: &mut [u8],
        deadline: Option<std::time::Instant>,
    ) -> io::Result<()> {
        while !bytes.is_empty() {
            if let Some(deadline) = deadline {
                let remaining = deadline
                    .checked_duration_since(sys::watchdog())
                    .filter(|duration| !duration.is_zero())
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::TimedOut, "spawner frame deadline expired")
                    })?;
                stream.set_read_timeout(Some(remaining))?;
            }
            match stream.read(bytes) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "truncated spawner frame",
                    ));
                }
                Ok(n) => bytes = &mut bytes[n..],
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    let mut header = [0u8; 4];
    let mut vec = sys::Iovec {
        base: header.as_mut_ptr().cast(),
        len: 4,
    };
    let mut control = [0usize; 36];
    let mut message = sys::MsgHdr {
        name: std::ptr::null_mut(),
        namelen: 0,
        iov: &raw mut vec,
        iovlen: 1,
        control: control.as_mut_ptr().cast(),
        controllen: std::mem::size_of_val(&control),
        flags: 0,
    };
    let n = unsafe { sys::recvmsg(stream.as_raw_fd(), &raw mut message, sys::MSG_CMSG_CLOEXEC) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "spawner connection ended",
        ));
    }
    let fds = ancillary(&control, &message)?;
    read_exact(stream, &mut header[n as usize..], deadline)?;
    let length = u32::from_le_bytes(header) as usize;
    if length > MAX_BODY {
        return Err(invalid("oversized spawner payload"));
    }
    let mut body = vec![0; length];
    read_exact(stream, &mut body, deadline)?;
    Ok(Packet { body, fds })
}
