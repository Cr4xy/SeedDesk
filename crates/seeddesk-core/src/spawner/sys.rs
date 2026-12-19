//! Linux UAPI used by the standalone, dependency-free host component.
use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void};
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
compile_error!("the spawner supports x86_64 and aarch64 Linux");

pub const CLONE_NEWNS: c_int = 0x00020000;
pub const CLONE_PIDFD: u64 = 0x1000;
pub const CLONE_INTO_CGROUP: u64 = 0x200000000;
pub const O_PATH: c_int = 0x200000;
pub const O_RDWR: c_int = 2;
pub const O_CREAT: c_int = 0o100;
pub const O_EXCL: c_int = 0o200;
pub const O_NONBLOCK: c_int = 0o4000;
pub const O_NOFOLLOW: c_int = if cfg!(target_arch = "aarch64") {
    0x8000
} else {
    0x20000
};
pub const O_CLOEXEC: c_int = 0x80000;
pub const O_DIRECTORY: c_int = if cfg!(target_arch = "aarch64") {
    0x4000
} else {
    0x10000
};
pub const MS_RDONLY: c_ulong = 1;
pub const MS_NOSUID: c_ulong = 2;
pub const MS_NODEV: c_ulong = 4;
pub const MS_NOEXEC: c_ulong = 8;
pub const MS_REMOUNT: c_ulong = 32;
pub const MS_BIND: c_ulong = 4096;
pub const MS_REC: c_ulong = 16384;
pub const MS_SLAVE: c_ulong = 1 << 19;
pub const MS_SHARED: c_ulong = 1 << 20;
pub const UMOUNT_NOFOLLOW: c_int = 8;
pub const SIGCHLD: u64 = 17;
pub const SIGKILL: c_int = 9;
pub const WNOHANG: c_int = 1;
pub const POLLIN: i16 = 1;
pub const POLLHUP: i16 = 16;
pub const SOL_SOCKET: c_int = 1;
pub const SCM_RIGHTS: c_int = 1;
pub const MSG_NOSIGNAL: c_int = 0x4000;
pub const MSG_CMSG_CLOEXEC: c_int = 0x40000000;
pub const MSG_CTRUNC: c_int = 8;
pub const SYS_CLONE3: c_long = 435;
pub const SYS_PIDFD_SEND_SIGNAL: c_long = 424;
pub const SYS_OPEN_TREE: c_long = 428;
pub const SYS_MOVE_MOUNT: c_long = 429;
pub const SYS_PIDFD_OPEN: c_long = 434;
pub const SYS_CLOSE_RANGE: c_long = 436;
pub const SYS_EXECVEAT: c_long = if cfg!(target_arch = "x86_64") {
    322
} else {
    281
};
pub const SYS_SECCOMP: c_long = if cfg!(target_arch = "x86_64") {
    317
} else {
    277
};
pub const SYS_CAPSET: c_long = if cfg!(target_arch = "x86_64") {
    126
} else {
    91
};

#[repr(C)]
#[derive(Default)]
pub struct CloneArgs {
    pub flags: u64,
    pub pidfd: u64,
    pub child_tid: u64,
    pub parent_tid: u64,
    pub exit_signal: u64,
    pub stack: u64,
    pub stack_size: u64,
    pub tls: u64,
    pub set_tid: u64,
    pub set_tid_size: u64,
    pub cgroup: u64,
}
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
#[repr(C)]
pub struct PollFd {
    pub fd: c_int,
    pub events: i16,
    pub revents: i16,
}
#[repr(C)]
pub struct Credentials {
    pub pid: c_int,
    pub uid: c_uint,
    pub gid: c_uint,
}
#[repr(C)]
pub struct Rlimit {
    pub current: u64,
    pub maximum: u64,
}
#[repr(C)]
pub struct CapHeader {
    pub version: u32,
    pub pid: i32,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CapData {
    pub effective: u32,
    pub permitted: u32,
    pub inheritable: u32,
}
#[repr(C)]
pub struct Passwd {
    pub name: *mut c_char,
    pub passwd: *mut c_char,
    pub uid: c_uint,
    pub gid: c_uint,
    pub gecos: *mut c_char,
    pub directory: *mut c_char,
    pub shell: *mut c_char,
}
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Filter {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}
#[repr(C)]
pub struct FilterProgram {
    pub len: u16,
    pub filter: *const Filter,
}
#[repr(C)]
#[derive(Default)]
pub struct SeccompData {
    pub nr: i32,
    pub arch: u32,
    pub instruction: u64,
    pub args: [u64; 6],
}
#[repr(C)]
#[derive(Default)]
pub struct Notification {
    pub id: u64,
    pub pid: u32,
    pub flags: u32,
    pub data: SeccompData,
}
#[repr(C)]
pub struct Response {
    pub id: u64,
    pub val: i64,
    pub error: i32,
    pub flags: u32,
}

#[link(name = "c")]
unsafe extern "C" {
    pub fn syscall(number: c_long, ...) -> c_long;
    pub fn fork() -> c_int;
    pub fn getppid() -> c_int;
    pub fn _exit(code: c_int) -> !;
    pub fn unshare(flags: c_int) -> c_int;
    pub fn setns(fd: c_int, flags: c_int) -> c_int;
    pub fn mount(
        source: *const c_char,
        target: *const c_char,
        kind: *const c_char,
        flags: c_ulong,
        data: *const c_void,
    ) -> c_int;
    pub fn umount2(target: *const c_char, flags: c_int) -> c_int;
    pub fn openat(directory: c_int, name: *const c_char, flags: c_int, ...) -> c_int;
    pub fn unlinkat(directory: c_int, name: *const c_char, flags: c_int) -> c_int;
    pub fn fchdir(fd: c_int) -> c_int;
    pub fn fchown(fd: c_int, uid: c_uint, gid: c_uint) -> c_int;
    pub fn fchownat(
        fd: c_int,
        name: *const c_char,
        uid: c_uint,
        gid: c_uint,
        flags: c_int,
    ) -> c_int;
    pub fn initgroups(user: *const c_char, gid: c_uint) -> c_int;
    pub fn setresgid(real: c_uint, effective: c_uint, saved: c_uint) -> c_int;
    pub fn setresuid(real: c_uint, effective: c_uint, saved: c_uint) -> c_int;
    pub fn getresuid(real: *mut c_uint, effective: *mut c_uint, saved: *mut c_uint) -> c_int;
    pub fn getresgid(real: *mut c_uint, effective: *mut c_uint, saved: *mut c_uint) -> c_int;
    pub fn geteuid() -> c_uint;
    pub fn getpwnam(name: *const c_char) -> *mut Passwd;
    pub fn getpwuid(uid: c_uint) -> *mut Passwd;
    pub fn dup2(old: c_int, new: c_int) -> c_int;
    pub fn close(fd: c_int) -> c_int;
    pub fn linkat(
        source: c_int,
        name: *const c_char,
        destination: c_int,
        target: *const c_char,
        flags: c_int,
    ) -> c_int;
    pub fn renameat2(
        source: c_int,
        name: *const c_char,
        destination: c_int,
        target: *const c_char,
        flags: c_uint,
    ) -> c_int;
    pub fn pipe2(fds: *mut c_int, flags: c_int) -> c_int;
    pub fn getrlimit(resource: c_int, limit: *mut Rlimit) -> c_int;
    pub fn setrlimit(resource: c_int, limit: *const Rlimit) -> c_int;
    pub fn fcntl(fd: c_int, operation: c_int, ...) -> c_int;
    pub fn setpgid(pid: c_int, group: c_int) -> c_int;
    pub fn kill(pid: c_int, signal: c_int) -> c_int;
    pub fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    pub fn prctl(operation: c_int, ...) -> c_int;
    pub fn sendmsg(fd: c_int, message: *const MsgHdr, flags: c_int) -> isize;
    pub fn recvmsg(fd: c_int, message: *mut MsgHdr, flags: c_int) -> isize;
    pub fn recv(fd: c_int, buffer: *mut c_void, length: usize, flags: c_int) -> isize;
    pub fn getsockopt(
        fd: c_int,
        level: c_int,
        option: c_int,
        value: *mut c_void,
        len: *mut c_uint,
    ) -> c_int;
    pub fn ioctl(fd: c_int, operation: c_ulong, ...) -> c_int;
    pub fn fstatfs(fd: c_int, buffer: *mut c_void) -> c_int;
    pub fn statx(
        fd: c_int,
        path: *const c_char,
        flags: c_int,
        mask: c_uint,
        buffer: *mut Statx,
    ) -> c_int;
    pub fn poll(fds: *mut PollFd, count: c_ulong, timeout: c_int) -> c_int;
    pub fn process_vm_readv(
        pid: c_int,
        local: *const Iovec,
        local_count: c_ulong,
        remote: *const Iovec,
        remote_count: c_ulong,
        flags: c_ulong,
    ) -> isize;
    pub fn calloc(count: usize, size: usize) -> *mut c_void;
    pub fn free(pointer: *mut c_void);
    pub fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
    pub fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    pub fn dlclose(handle: *mut c_void) -> c_int;
}

// Linux's architecture-independent 256-byte statx ABI. The unused tail stays
// reserved rather than interpreting fields that policy never requested.
#[repr(C)]
#[derive(Default)]
pub struct Statx {
    mask: u32,
    block_size: u32,
    attributes: u64,
    links: u32,
    owner: u32,
    group: u32,
    mode: u16,
    reserved: u16,
    inode: u64,
    size: u64,
    blocks: u64,
    attributes_mask: u64,
    timestamps: [u64; 8],
    special_major: u32,
    special_minor: u32,
    device_major: u32,
    device_minor: u32,
    tail: [u64; 14],
}
pub struct Metadata(Statx);
impl Metadata {
    pub fn uid(&self) -> u32 {
        self.0.owner
    }
    pub fn gid(&self) -> u32 {
        self.0.group
    }
    pub fn mode(&self) -> u32 {
        u32::from(self.0.mode)
    }
    pub fn nlink(&self) -> u64 {
        u64::from(self.0.links)
    }
    pub fn ino(&self) -> u64 {
        self.0.inode
    }
    pub fn len(&self) -> u64 {
        self.0.size
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn is_dir(&self) -> bool {
        self.mode() & 0xf000 == 0x4000
    }
    pub fn is_file(&self) -> bool {
        self.mode() & 0xf000 == 0x8000
    }
    pub fn dev(&self) -> u64 {
        device(self.0.device_major, self.0.device_minor)
    }
    pub fn rdev(&self) -> u64 {
        device(self.0.special_major, self.0.special_minor)
    }
}
fn device(major: u32, minor: u32) -> u64 {
    let (major, minor) = (u64::from(major), u64::from(minor));
    (minor & 0xff)
        | ((major & 0xfff) << 8)
        | ((minor & 0xffff_ff00) << 12) // theme-ratchet: content (Linux dev_t minor bitmask)
        | ((major & 0xffff_f000) << 32) // theme-ratchet: content (Linux dev_t major bitmask)
}
pub fn metadata(fd: c_int) -> std::io::Result<Metadata> {
    let mut value = Statx::default();
    const REQUIRED: u32 = 0x31f; // type, mode, links, uid, gid, inode, size
    checked(unsafe { statx(fd, c"".as_ptr(), 0x1000 | 0x4000, REQUIRED, &raw mut value) })?;
    if value.mask & REQUIRED != REQUIRED {
        return Err(std::io::Error::other(
            "descriptor metadata lacks required fields",
        ));
    }
    Ok(Metadata(value))
}

pub fn checked(result: c_int) -> std::io::Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}
/// The install-only component has no runtime clock dependency. These are
/// kernel-I/O watchdogs, never desktop behaviour or fixture assertion time.
#[allow(clippy::disallowed_methods)]
pub fn watchdog() -> std::time::Instant {
    std::time::Instant::now()
}
/// Wall time is used only to retain bounded fixed crash evidence. Policy tests
/// pass an explicit wall reading to the retention rule.
#[allow(clippy::disallowed_methods)]
pub fn report_wall() -> std::time::SystemTime {
    std::time::SystemTime::now()
}
/// Only a still-owned, unreaped child PID returned by fork may reach this call.
pub fn child_pidfd(pid: c_int) -> std::io::Result<std::os::fd::OwnedFd> {
    open_pidfd(pid)
}
/// Pin a root-derived login process before checking its parent or logind facts.
/// The caller must verify those facts and liveness while retaining this handle;
/// an observed login process is not a child owned by the spawner.
pub fn login_pidfd(pid: c_int) -> std::io::Result<std::os::fd::OwnedFd> {
    if pid <= 1 {
        return Err(std::io::Error::other("invalid observed login process"));
    }
    open_pidfd(pid)
}
/// Fixed service identity, independent of the PID 1-created listening socket.
pub fn own_pidfd() -> std::io::Result<std::os::fd::OwnedFd> {
    open_pidfd(std::process::id() as c_int)
}
fn open_pidfd(pid: c_int) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    let fd = unsafe { syscall(SYS_PIDFD_OPEN, pid, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as c_int) })
}
pub fn ready_before(
    fd: &impl std::os::fd::AsFd,
    deadline: std::time::Instant,
) -> std::io::Result<bool> {
    use std::os::fd::AsRawFd;
    loop {
        let Some(remaining) = deadline.checked_duration_since(watchdog()) else {
            return Ok(false);
        };
        let mut descriptor = PollFd {
            fd: fd.as_fd().as_raw_fd(),
            events: POLLIN,
            revents: 0,
        };
        let timeout = remaining
            .as_millis()
            .saturating_add(1)
            .min(c_int::MAX as u128) as c_int;
        let result = unsafe { poll(&raw mut descriptor, 1, timeout) };
        if result < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if result > 0 {
            if descriptor.revents & 32 != 0 {
                return Err(std::io::Error::from_raw_os_error(9));
            }
            return Ok(true);
        }
    }
}
pub fn capabilities(mask: u64) -> std::io::Result<()> {
    let header = CapHeader {
        version: 0x20080522,
        pid: 0,
    };
    let data = [
        CapData {
            effective: mask as u32,
            permitted: mask as u32,
            inheritable: 0,
        },
        CapData {
            effective: (mask >> 32) as u32,
            permitted: (mask >> 32) as u32,
            inheritable: 0,
        },
    ];
    checked(unsafe { syscall(SYS_CAPSET, &raw const header, data.as_ptr()) } as i32)
}

/// Fixed host-tool children inherit only standard streams. Keep Rust's exec
/// error pipe open until exec while closing every other inherited descriptor.
pub fn host_command(program: &str) -> std::process::Command {
    use std::os::unix::process::CommandExt;
    let mut command = std::process::Command::new(program);
    command.env_clear().current_dir("/");
    unsafe {
        command.pre_exec(|| checked(syscall(SYS_CLOSE_RANGE, 3u32, u32::MAX, 4u32) as c_int));
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::MetadataExt,
    };
    #[test]
    fn host_children_clear_environment_set_root_cwd_and_close_nonstandard_descriptors() {
        let source = std::fs::File::open("/dev/null").unwrap();
        let raw = unsafe { libc::fcntl(source.as_raw_fd(), libc::F_DUPFD, 128) };
        assert!(raw >= 128);
        let leaked = unsafe { std::os::fd::OwnedFd::from_raw_fd(raw) };
        let output = host_command("/usr/bin/python3")
            .args(["-I", "-B", "-c", "import os, sys; assert os.getcwd() == '/'; assert 'PATH' not in os.environ; assert not os.path.exists('/proc/self/fd/' + sys.argv[1]); print('isolated')"])
            .arg(leaked.as_raw_fd().to_string())
            .output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"isolated\n");
    }

    #[test]
    fn open_flags_match_the_target_kernel_and_statx_matches_pinned_inodes() {
        assert_eq!(O_NOFOLLOW, libc::O_NOFOLLOW);
        assert_eq!(O_DIRECTORY, libc::O_DIRECTORY);
        assert_eq!(std::mem::size_of::<Statx>(), 256);
        for path in ["/dev/null", "/proc/self/ns/mnt", "/tmp"] {
            let file = std::fs::File::open(path).unwrap();
            let actual = metadata(file.as_raw_fd()).unwrap();
            let known = file.metadata().unwrap();
            assert_eq!(
                (
                    actual.dev(),
                    actual.ino(),
                    actual.mode(),
                    actual.uid(),
                    actual.gid(),
                    actual.nlink(),
                    actual.rdev(),
                    actual.len()
                ),
                (
                    known.dev(),
                    known.ino(),
                    known.mode(),
                    known.uid(),
                    known.gid(),
                    known.nlink(),
                    known.rdev(),
                    known.len()
                )
            );
        }
    }
}
