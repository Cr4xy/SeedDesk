//! Linux UAPI used by the standalone, dependency-free host component.
pub use seeddesk_root_spawner_interface::sys_socket::*;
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
pub const MS_NOSUID: c_ulong = 2;
pub const MS_NODEV: c_ulong = 4;
pub const MS_NOEXEC: c_ulong = 8;
pub const MS_BIND: c_ulong = 4096;
pub const MS_REC: c_ulong = 16384;
pub const MS_SLAVE: c_ulong = 1 << 19;
pub const MS_SHARED: c_ulong = 1 << 20;
pub const SIGCHLD: u64 = 17;
pub const SIGKILL: c_int = 9;
pub const SIGUSR1: c_int = 10;
pub const SIG_BLOCK: c_int = 0;
pub const SYS_RT_SIGPROCMASK: c_long = if cfg!(target_arch = "x86_64") {
    14
} else {
    135
};
pub const SYS_SIGNALFD4: c_long = if cfg!(target_arch = "x86_64") {
    289
} else {
    74
};
pub const WNOHANG: c_int = 1;
pub const POLLIN: i16 = 1;
#[cfg(test)]
pub const POLLHUP: i16 = 16;
pub const SYS_CLONE3: c_long = 435;
pub const SYS_PIDFD_SEND_SIGNAL: c_long = 424;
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
pub const SYS_PRLIMIT64: c_long = if cfg!(target_arch = "x86_64") {
    302
} else {
    261
};
pub const SYS_KEYCTL: c_long = if cfg!(target_arch = "x86_64") {
    250
} else {
    219
};
/// Every resource limit the kernel keeps per process, `RLIMIT_NLIMITS`.
pub const RLIMIT_NLIMITS: c_int = 16;
#[cfg(test)]
pub const RLIMIT_NOFILE: c_int = 7;
pub const RLIMIT_CORE: c_int = 4;
pub const KEYCTL_JOIN_SESSION_KEYRING: c_int = 1;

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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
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
pub struct Group {
    pub name: *mut c_char,
    pub passwd: *mut c_char,
    pub gid: c_uint,
    pub members: *mut *mut c_char,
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
    pub fn openat(directory: c_int, name: *const c_char, flags: c_int, ...) -> c_int;
    pub fn fchownat(
        fd: c_int,
        name: *const c_char,
        uid: c_uint,
        gid: c_uint,
        flags: c_int,
    ) -> c_int;
    pub fn initgroups(user: *const c_char, gid: c_uint) -> c_int;
    pub fn setgroups(size: usize, list: *const c_uint) -> c_int;
    pub fn setresgid(real: c_uint, effective: c_uint, saved: c_uint) -> c_int;
    pub fn setresuid(real: c_uint, effective: c_uint, saved: c_uint) -> c_int;
    pub fn getresuid(real: *mut c_uint, effective: *mut c_uint, saved: *mut c_uint) -> c_int;
    pub fn getresgid(real: *mut c_uint, effective: *mut c_uint, saved: *mut c_uint) -> c_int;
    pub fn geteuid() -> c_uint;
    pub fn getpwnam(name: *const c_char) -> *mut Passwd;
    pub fn getpwuid(uid: c_uint) -> *mut Passwd;
    pub fn getgrnam(name: *const c_char) -> *mut Group;
    pub fn getgroups(size: c_int, list: *mut c_uint) -> c_int;
    pub fn dup2(old: c_int, new: c_int) -> c_int;
    pub fn close(fd: c_int) -> c_int;
    pub fn getrlimit(resource: c_int, limit: *mut Rlimit) -> c_int;
    pub fn setrlimit(resource: c_int, limit: *const Rlimit) -> c_int;
    pub fn fcntl(fd: c_int, operation: c_int, ...) -> c_int;
    pub fn setsid() -> c_int;
    pub fn kill(pid: c_int, signal: c_int) -> c_int;
    pub fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    pub fn prctl(operation: c_int, ...) -> c_int;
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
    #[cfg(test)]
    pub fn gid(&self) -> u32 {
        self.0.group
    }
    pub fn mode(&self) -> u32 {
        u32::from(self.0.mode)
    }
    #[cfg(test)]
    pub fn nlink(&self) -> u64 {
        u64::from(self.0.links)
    }
    pub fn ino(&self) -> u64 {
        self.0.inode
    }
    #[cfg(test)]
    pub fn len(&self) -> u64 {
        self.0.size
    }
    pub fn is_dir(&self) -> bool {
        self.mode() & 0xf000 == 0x4000
    }
    pub fn dev(&self) -> u64 {
        device(self.0.device_major, self.0.device_minor)
    }
    #[cfg(test)]
    pub fn rdev(&self) -> u64 {
        device(self.0.special_major, self.0.special_minor)
    }
}
fn device(major: u32, minor: u32) -> u64 {
    let (major, minor) = (u64::from(major), u64::from(minor));
    (minor & 0xff)
        | ((major & 0xfff) << 8)
        | ((minor & 0xffff_ff00) << 12)
        | ((major & 0xffff_f000) << 32)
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

/// The id of the mount the file `fd` lies on (`STATX_MNT_ID`).
pub fn mount_id(fd: c_int) -> std::io::Result<u64> {
    const MOUNT_ID: u32 = 0x1000;
    let mut value = Statx::default();
    // SAFETY: statx writes only the structure it is given; the empty path
    // with AT_EMPTY_PATH names `fd` itself.
    checked(unsafe { statx(fd, c"".as_ptr(), 0x1000, MOUNT_ID, &raw mut value) })?;
    if value.mask & MOUNT_ID == 0 {
        return Err(std::io::Error::other("the kernel reports no mount id"));
    }
    // The mount id follows the device numbers in the statx ABI.
    Ok(value.tail[0])
}

pub fn checked(result: c_int) -> std::io::Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

// Safe forms of the calls that have no memory or descriptor-ownership
// preconditions. Each holds its one unsafe block, so callers need none.

const F_DUPFD_CLOEXEC: c_int = 1030;
#[cfg(test)]
const F_GETFD: c_int = 1;
const F_SETFD: c_int = 2;
const PR_SET_DUMPABLE: c_int = 4;
const PR_SET_CHILD_SUBREAPER: c_int = 36;
const PR_CAP_AMBIENT: c_int = 47;
const PR_CAP_AMBIENT_CLEAR_ALL: c_int = 4;

fn nonnegative(result: c_int) -> std::io::Result<c_int> {
    if result < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(result)
    }
}
/// This process's effective user ID.
pub fn euid() -> u32 {
    // SAFETY: geteuid reads no memory and cannot fail.
    unsafe { geteuid() }
}
#[cfg(test)]
/// The descriptor flags (FD_CLOEXEC) of `fd`.
pub fn descriptor_flags(fd: std::os::fd::BorrowedFd<'_>) -> std::io::Result<c_int> {
    use std::os::fd::AsRawFd;
    // SAFETY: F_GETFD on a borrowed open descriptor reads no memory.
    nonnegative(unsafe { fcntl(fd.as_raw_fd(), F_GETFD) })
}
/// Replace the descriptor flags (FD_CLOEXEC) of `fd`.
pub fn set_descriptor_flags(fd: std::os::fd::BorrowedFd<'_>, flags: c_int) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: F_SETFD on a borrowed open descriptor reads no memory.
    checked(unsafe { fcntl(fd.as_raw_fd(), F_SETFD, flags) })
}
/// A close-on-exec duplicate of `fd` numbered at least `minimum`.
pub fn duplicate_at_least(
    fd: std::os::fd::BorrowedFd<'_>,
    minimum: c_int,
) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::{AsRawFd, FromRawFd};
    // SAFETY: F_DUPFD_CLOEXEC reads no memory; the new number is ours alone.
    let fd = nonnegative(unsafe { fcntl(fd.as_raw_fd(), F_DUPFD_CLOEXEC, minimum) })?;
    // SAFETY: fcntl just returned this open descriptor, owned by nobody else.
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
}
/// Open `name` below the directory `parent`.
pub fn open_at(
    parent: std::os::fd::BorrowedFd<'_>,
    name: &std::ffi::CStr,
    flags: c_int,
    mode: c_uint,
) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::{AsRawFd, FromRawFd};
    // SAFETY: openat reads only the NUL-terminated name it is given.
    let fd = nonnegative(unsafe { openat(parent.as_raw_fd(), name.as_ptr(), flags, mode) })?;
    // SAFETY: openat just returned this open descriptor, owned by nobody else.
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
}
/// Change the owner of `name` below the directory `parent`.
pub fn chown_at(
    parent: std::os::fd::BorrowedFd<'_>,
    name: &std::ffi::CStr,
    uid: u32,
    gid: u32,
    flags: c_int,
) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: fchownat reads only the NUL-terminated name it is given.
    checked(unsafe { fchownat(parent.as_raw_fd(), name.as_ptr(), uid, gid, flags) })
}
/// The file-system magic number of the file `fd` names.
pub fn file_system_type(fd: std::os::fd::BorrowedFd<'_>) -> std::io::Result<u64> {
    use std::os::fd::AsRawFd;
    // fstatfs's ABI is larger than its first word; reserve aligned storage.
    let mut statfs = [0u64; 32];
    // SAFETY: fstatfs writes at most its structure into this larger buffer.
    checked(unsafe { fstatfs(fd.as_raw_fd(), statfs.as_mut_ptr().cast()) })?;
    Ok(statfs[0])
}
/// Wait for the child `pid`: its wait status once it has ended and been
/// reaped, or None when WNOHANG found it still running.
pub fn wait_child(pid: c_int, options: c_int) -> std::io::Result<Option<c_int>> {
    let mut status = 0;
    // SAFETY: waitpid writes only the status it is given.
    match nonnegative(unsafe { waitpid(pid, &raw mut status, options) })? {
        0 => Ok(None),
        _ => Ok(Some(status)),
    }
}
/// Wait until one of `fds` is ready or `timeout` milliseconds pass (-1
/// waits without bound): how many are ready.
pub fn poll_ready(fds: &mut [PollFd], timeout: c_int) -> std::io::Result<usize> {
    // SAFETY: poll reads and writes exactly the slice it is given.
    nonnegative(unsafe { poll(fds.as_mut_ptr(), fds.len() as c_ulong, timeout) })
        .map(|ready| ready as usize)
}
/// Adopt the orphaned descendants of this process's children.
pub fn become_child_subreaper() -> std::io::Result<()> {
    // SAFETY: PR_SET_CHILD_SUBREAPER reads no memory.
    checked(unsafe {
        prctl(
            PR_SET_CHILD_SUBREAPER,
            1 as c_ulong,
            0 as c_ulong,
            0 as c_ulong,
            0 as c_ulong,
        )
    })
}
/// Clear every ambient capability of this thread.
pub fn clear_ambient_capabilities() -> std::io::Result<()> {
    // SAFETY: PR_CAP_AMBIENT_CLEAR_ALL reads no memory.
    checked(unsafe {
        prctl(
            PR_CAP_AMBIENT,
            PR_CAP_AMBIENT_CLEAR_ALL as c_ulong,
            0 as c_ulong,
            0 as c_ulong,
            0 as c_ulong,
        )
    })
}
/// Start a new session with this process as its leader.
pub fn new_session() -> std::io::Result<()> {
    // SAFETY: setsid reads no memory.
    nonnegative(unsafe { setsid() }).map(|_| ())
}
/// One resource limit of this process.
pub fn limit(resource: c_int) -> std::io::Result<Rlimit> {
    let mut limit = Rlimit::default();
    // SAFETY: getrlimit writes only the limit it is given.
    checked(unsafe { getrlimit(resource, &raw mut limit) })?;
    Ok(limit)
}
/// Make this process non-dumpable: no core file, and no other uid 0 process
/// lacking its capabilities may trace or read it.
pub fn set_not_dumpable() -> std::io::Result<()> {
    // SAFETY: PR_SET_DUMPABLE reads no memory.
    checked(unsafe {
        prctl(
            PR_SET_DUMPABLE,
            0 as c_ulong,
            0 as c_ulong,
            0 as c_ulong,
            0 as c_ulong,
        )
    })
}
/// Set one resource limit of this process.
pub fn set_limit(resource: c_int, limit: &Rlimit) -> std::io::Result<()> {
    // SAFETY: setrlimit reads only the limit it is given.
    checked(unsafe { setrlimit(resource, limit) })
}
/// The ID of the group NSS names `name`, if any.
pub fn group_id(name: &std::ffi::CStr) -> Option<u32> {
    // SAFETY: getgrnam reads only the NUL-terminated name; the entry is read
    // before any other NSS call could reuse its storage.
    let entry = unsafe { getgrnam(name.as_ptr()) };
    (!entry.is_null()).then(|| unsafe { (*entry).gid })
}
/// This process's supplementary group IDs.
pub fn supplementary_groups() -> std::io::Result<Vec<u32>> {
    // SAFETY: a zero size asks only for the count and writes nothing.
    let count = unsafe { getgroups(0, std::ptr::null_mut()) };
    if count < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut groups = vec![0; count as usize];
    // SAFETY: getgroups writes at most `count` IDs into the vector.
    let written = unsafe { getgroups(count, groups.as_mut_ptr()) };
    if written < 0 {
        return Err(std::io::Error::last_os_error());
    }
    groups.truncate(written as usize);
    Ok(groups)
}
/// Join `user`'s supplementary groups, with `gid` added.
pub fn init_groups(user: &std::ffi::CStr, gid: u32) -> std::io::Result<()> {
    // SAFETY: initgroups reads only the NUL-terminated name it is given.
    checked(unsafe { initgroups(user.as_ptr(), gid) })
}
/// Set all three group IDs of this process.
pub fn set_all_gids(gid: u32) -> std::io::Result<()> {
    // SAFETY: setresgid reads no memory.
    checked(unsafe { setresgid(gid, gid, gid) })
}
/// Set all three user IDs of this process.
pub fn set_all_uids(uid: u32) -> std::io::Result<()> {
    // SAFETY: setresuid reads no memory.
    checked(unsafe { setresuid(uid, uid, uid) })
}
/// Send `signal` to the process `pid`.
pub fn send_signal(pid: c_int, signal: c_int) -> std::io::Result<()> {
    // SAFETY: kill reads no memory.
    checked(unsafe { kill(pid, signal) })
}
/// Send `signal` to the process the pidfd `fd` names.
pub fn signal_pidfd(fd: std::os::fd::BorrowedFd<'_>, signal: c_int) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: pidfd_send_signal reads no memory given a null siginfo.
    let result = unsafe {
        syscall(
            SYS_PIDFD_SEND_SIGNAL,
            fd.as_raw_fd(),
            signal,
            std::ptr::null::<u8>(),
            0 as c_uint,
        )
    };
    checked(result as c_int)
}
/// One resource limit of the process `pid`, read without changing it.
pub fn process_limit(pid: c_int, resource: c_int) -> std::io::Result<Rlimit> {
    let mut limit = Rlimit::default();
    // SAFETY: prlimit64 with no new limit writes only the old one given.
    let result = unsafe {
        syscall(
            SYS_PRLIMIT64,
            pid,
            resource,
            std::ptr::null::<Rlimit>(),
            &raw mut limit,
        )
    };
    checked(result as c_int)?;
    Ok(limit)
}
/// Join a fresh anonymous session keyring.
pub fn join_new_session_keyring() -> std::io::Result<()> {
    // SAFETY: KEYCTL_JOIN_SESSION_KEYRING with a null name reads no memory.
    let id = unsafe {
        syscall(
            SYS_KEYCTL,
            KEYCTL_JOIN_SESSION_KEYRING,
            std::ptr::null::<c_char>(),
        )
    };
    if id < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}
/// The pidfd of the process at the other end of the Unix socket `fd`.
pub fn peer_pidfd(fd: std::os::fd::BorrowedFd<'_>) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::{AsRawFd, FromRawFd};
    const SO_PEERPIDFD: c_int = 77;
    let (mut pidfd, mut size) = (-1 as c_int, std::mem::size_of::<c_int>() as c_uint);
    // SAFETY: getsockopt writes at most `size` bytes into the integer given.
    checked(unsafe {
        getsockopt(
            fd.as_raw_fd(),
            SOL_SOCKET,
            SO_PEERPIDFD,
            (&raw mut pidfd).cast(),
            &raw mut size,
        )
    })?;
    if pidfd < 0 || size as usize != std::mem::size_of::<c_int>() {
        return Err(std::io::Error::other("no kernel peer pidfd"));
    }
    // SAFETY: the kernel just installed this descriptor for this process.
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(pidfd) })
}
/// The real, effective and saved user IDs of this process.
pub fn user_ids() -> std::io::Result<[u32; 3]> {
    let (mut real, mut effective, mut saved) = (0, 0, 0);
    // SAFETY: getresuid writes only the three IDs it is given.
    checked(unsafe { getresuid(&raw mut real, &raw mut effective, &raw mut saved) })?;
    Ok([real, effective, saved])
}
/// The real, effective and saved group IDs of this process.
pub fn group_ids() -> std::io::Result<[u32; 3]> {
    let (mut real, mut effective, mut saved) = (0, 0, 0);
    // SAFETY: getresgid writes only the three IDs it is given.
    checked(unsafe { getresgid(&raw mut real, &raw mut effective, &raw mut saved) })?;
    Ok([real, effective, saved])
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
#[cfg(test)]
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
    ready_before_on(fd, deadline, || (watchdog(), false))
}
/// The time left before `deadline` at `now`; `None` once it is reached,
/// even exactly: a clock that stands at a deadline (a held one) must never
/// make a wait look again without end.
pub fn left_before(
    deadline: std::time::Instant,
    now: std::time::Instant,
) -> Option<std::time::Duration> {
    deadline
        .checked_duration_since(now)
        .filter(|left| !left.is_zero())
}
/// [`ready_before`] with `deadline` read on the clock `now`, which also says
/// whether it is held: a held cleanup's (`held_clock::cleanup_look`) stands
/// still until a test moves it.
pub fn ready_before_on(
    fd: &impl std::os::fd::AsFd,
    deadline: std::time::Instant,
    now: impl Fn() -> (std::time::Instant, bool),
) -> std::io::Result<bool> {
    use std::os::fd::AsRawFd;
    let raw = fd.as_fd().as_raw_fd();
    wait_before(deadline, now, |timeout| {
        let mut descriptor = PollFd {
            fd: raw,
            events: POLLIN,
            revents: 0,
        };
        // SAFETY: poll reads and writes exactly the one descriptor given.
        let result = unsafe { poll(&raw mut descriptor, 1, timeout) };
        if result < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                return Ok(false);
            }
            return Err(error);
        }
        if result > 0 && descriptor.revents & 32 != 0 {
            return Err(std::io::Error::from_raw_os_error(9));
        }
        Ok(result > 0)
    })
}
/// How long a wait whose held clock stands still sleeps before it looks
/// again: a real cadence, never a near-spin on what is left.
pub const STANDING_LOOK_MS: c_int = 1000;
/// The loop of [`ready_before_on`]: `poll` waits at most its milliseconds
/// for the event. A held clock that stood since the last look waits at least
/// [`STANDING_LOOK_MS`]; without a hold every look waits what is left, as
/// always. A deadline reached, even exactly, has passed.
pub fn wait_before(
    deadline: std::time::Instant,
    now: impl Fn() -> (std::time::Instant, bool),
    mut poll: impl FnMut(c_int) -> std::io::Result<bool>,
) -> std::io::Result<bool> {
    let mut previous = None;
    loop {
        let (at, held) = now();
        let Some(remaining) = left_before(deadline, at) else {
            return Ok(false);
        };
        let mut timeout = remaining
            .as_millis()
            .saturating_add(1)
            .min(c_int::MAX as u128) as c_int;
        if previous.replace(at) == Some(at) && held {
            timeout = timeout.max(STANDING_LOOK_MS);
        }
        if poll(timeout)? {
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
