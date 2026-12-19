//! The socket-message UAPI and the deadline clock that `frame.rs` needs. The
//! spawner re-exports it from `sys.rs`; the root controller uses it alone.
use std::ffi::{c_int, c_uint, c_void};

pub const SOL_SOCKET: c_int = 1;
pub const SCM_RIGHTS: c_int = 1;
pub const MSG_NOSIGNAL: c_int = 0x4000;
pub const MSG_CMSG_CLOEXEC: c_int = 0x40000000;
pub const MSG_CTRUNC: c_int = 8;
#[repr(C)]
pub struct Iovec {
    pub base: *mut c_void,
    pub len: usize,
}
#[repr(C)]
pub struct MsgHdr {
    pub name: *mut c_void,
    pub namelen: c_uint,
    pub iov: *mut Iovec,
    pub iovlen: usize,
    pub control: *mut c_void,
    pub controllen: usize,
    pub flags: c_int,
}
#[repr(C)]
pub struct CmsgHdr {
    pub len: usize,
    pub level: c_int,
    pub kind: c_int,
}
unsafe extern "C" {
    pub fn sendmsg(fd: c_int, message: *const MsgHdr, flags: c_int) -> isize;
    pub fn recvmsg(fd: c_int, message: *mut MsgHdr, flags: c_int) -> isize;
}
/// The install-only component has no runtime clock dependency. These are
/// kernel-I/O watchdogs, never desktop behaviour or fixture assertion time.
#[allow(clippy::disallowed_methods)]
pub fn watchdog() -> std::time::Instant {
    std::time::Instant::now()
}
