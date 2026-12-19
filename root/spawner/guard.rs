//! Today's X11 connect profile, with notification handling in the root guardian.
use super::{sys, wire::invalid};
use std::{
    io,
    os::fd::{FromRawFd, OwnedFd},
};
const NATIVE: u32 = if cfg!(target_arch = "x86_64") {
    0xc000003e
} else {
    0xc00000b7
};
const COMPAT: u32 = if cfg!(target_arch = "x86_64") {
    0x40000003
} else {
    0x40000028
};
const CONNECT: u32 = if cfg!(target_arch = "x86_64") {
    42
} else {
    203
};
const COMPAT_CONNECT: u32 = if cfg!(target_arch = "x86_64") {
    362
} else {
    283
};
const SOCKETCALL: u32 = if cfg!(target_arch = "x86_64") {
    102
} else {
    u32::MAX
};
const ALTERNATE: u32 = if cfg!(target_arch = "x86_64") {
    0x40000000 | 42
} else {
    203
};
const fn f(code: u16, k: u32, jt: u8, jf: u8) -> sys::Filter {
    sys::Filter { code, jt, jf, k }
}
pub fn filter() -> [sys::Filter; 19] {
    [
        f(0x20, 4, 0, 0),
        f(0x15, COMPAT, 2, 0),
        f(0x15, NATIVE, 6, 0),
        f(6, 0x80000000, 0, 0),
        f(0x20, 0, 0, 0),
        f(0x15, COMPAT_CONNECT, 6, 0),
        f(0x15, SOCKETCALL, 0, 11),
        f(0x20, 16, 0, 0),
        f(0x15, 3, 8, 9),
        f(0x20, 0, 0, 0),
        f(0x15, CONNECT, 1, 0),
        f(0x15, ALTERNATE, 0, 6),
        f(0x20, 32, 0, 0),
        f(0x15, 110, 3, 0),
        f(0x35, (2 + b"/tmp/.X11-unix/X0".len()) as u32, 0, 3),
        f(0x25, (12 + b"/tmp/.X11-unix/X0".len()) as u32, 2, 0),
        f(0x15, 28, 1, 0),
        f(6, 0x7fc00000, 0, 0),
        f(6, 0x7fff0000, 0, 0),
    ]
}
pub fn install() -> io::Result<OwnedFd> {
    let filter = filter();
    let program = sys::FilterProgram {
        len: filter.len() as u16,
        filter: filter.as_ptr(),
    };
    let fd = unsafe { sys::syscall(sys::SYS_SECCOMP, 1, 8, &raw const program) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}
const fn ioctl(direction: u32, number: u32, size: usize) -> u64 {
    ((direction << 30) | ((size as u32) << 16) | (33 << 8) | number) as u64
}
#[cfg(test)]
pub fn abstract_x11(address: &[u8]) -> bool {
    numeric_abstract_x11(address).is_some()
}
fn numeric_abstract_x11(address: &[u8]) -> Option<u32> {
    if address.len() < 3 || u16::from_ne_bytes([address[0], address[1]]) != 1 || address[2] != 0 {
        return None;
    }
    let digits = address[3..].strip_prefix(b"/tmp/.X11-unix/X")?;
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    digits.iter().try_fold(0_u32, |display, digit| {
        display
            .checked_mul(10)?
            .checked_add(u32::from(*digit - b'0'))
    })
}

// The session guard.
//
// The broker's filter is installed once per login and every program of the
// session inherits it, sudo'd and pkexec'd ones included. Its listener goes
// to one guard process confined to reading connect addresses: its own
// package-declared system account, CAP_SYS_PTRACE alone (to read the
// address of any trapped task), no-new-privileges, not dumpable, no
// descriptor but the listener, and a default-kill syscall allowlist. It only
// lets a connect continue or refuses an abstract numeric X11 one, so libxcb
// falls back to the session's `/tmp/.X11-unix`; it never injects a
// descriptor or fakes a result, and no account process ever holds the
// listener. Unreadable input fails open: the connect continues.

/// The system account the session guard runs as, which the package declares.
pub const SESSION_GUARD_USER: &std::ffi::CStr = c"seeddesk-x11-guard";
const CAP_SYS_PTRACE: u32 = 19;
const GUARD_SECUREBITS: u32 = 0xef; // NOROOT/NO_SETUID_FIXUP/NO_AMBIENT_RAISE + all locks
const KILL: u32 = 0x80000000;
const ALLOW: u32 = 0x7fff0000;

#[derive(Clone, Copy)]
struct GuardAbi {
    write: u32,
    ioctl: u32,
    process_vm_readv: u32,
    ppoll: u32,
    exit: u32,
    exit_group: u32,
    rt_sigreturn: u32,
    restart_syscall: u32,
}
const GUARD_X86_64: GuardAbi = GuardAbi {
    write: 1,
    ioctl: 16,
    process_vm_readv: 310,
    ppoll: 271,
    exit: 60,
    exit_group: 231,
    rt_sigreturn: 15,
    restart_syscall: 219,
};
const GUARD_AARCH64: GuardAbi = GuardAbi {
    write: 64,
    ioctl: 29,
    process_vm_readv: 270,
    ppoll: 73,
    exit: 93,
    exit_group: 94,
    rt_sigreturn: 139,
    restart_syscall: 128,
};
const GUARD_NATIVE: GuardAbi = if cfg!(target_arch = "x86_64") {
    GUARD_X86_64
} else {
    GUARD_AARCH64
};
const fn receive_request() -> u64 {
    ioctl(3, 0, std::mem::size_of::<sys::Notification>())
}
const fn send_request() -> u64 {
    ioctl(3, 1, std::mem::size_of::<sys::Response>())
}
const fn valid_request() -> u64 {
    ioctl(1, 2, 8)
}

/// The confined guard's syscall allowlist, at most 96 instructions, built
/// without allocating.
pub struct GuardFilter {
    code: [sys::Filter; 96],
    len: usize,
}
impl GuardFilter {
    fn push(&mut self, code: u16, k: u32, jt: u8, jf: u8) {
        self.code[self.len] = f(code, k, jt, jf);
        self.len += 1;
    }
    /// Allow `number` when every listed argument equals one of its values,
    /// compared at full width.
    fn allow(&mut self, number: u32, arguments: &[(u32, &[u64])]) {
        let body: usize = arguments
            .iter()
            .map(|(_, values)| values.len() * 4 + 1)
            .sum();
        self.push(0x20, 0, 0, 0); // LD nr
        self.push(0x15, number, 0, (body + 1) as u8);
        for &(index, values) in arguments {
            // Each value: low word, high word, then on a match jump past the
            // remaining values; after the last value, kill.
            for (position, &value) in values.iter().enumerate() {
                let remaining = (values.len() - position - 1) * 4;
                self.push(0x20, 16 + index * 8, 0, 0);
                self.push(0x15, value as u32, 0, 2);
                self.push(0x20, 16 + index * 8 + 4, 0, 0);
                self.push(0x15, (value >> 32) as u32, (remaining + 1) as u8, 0);
            }
            self.push(6, KILL, 0, 0);
        }
        self.push(6, ALLOW, 0, 0);
    }
    pub fn new(listener: i32) -> Self {
        let abi = GUARD_NATIVE;
        let mut filter = Self {
            code: [f(6, KILL, 0, 0); 96],
            len: 0,
        };
        filter.push(0x20, 4, 0, 0); // LD arch
        filter.push(0x15, NATIVE, 1, 0);
        filter.push(6, KILL, 0, 0);
        filter.allow(abi.exit, &[]);
        filter.allow(abi.exit_group, &[]);
        filter.allow(abi.rt_sigreturn, &[]);
        filter.allow(abi.restart_syscall, &[]);
        filter.allow(
            abi.ioctl,
            &[
                (0, &[listener as u64]),
                (1, &[receive_request(), send_request(), valid_request()]),
            ],
        );
        // One local and one remote vector, no flags. The length lives in
        // the guard's own vectors, which it never writes beyond 110 bytes.
        filter.allow(abi.process_vm_readv, &[(2, &[1]), (4, &[1]), (5, &[0])]);
        // The listener alone, no timeout and no signal mask.
        filter.allow(abi.ppoll, &[(1, &[1]), (2, &[0]), (3, &[0])]);
        // Fixed journal records, on the inherited journal stream only.
        filter.allow(abi.write, &[(0, &[JOURNAL as u64])]);
        filter.push(6, KILL, 0, 0);
        filter
    }
    pub fn program(&self) -> sys::FilterProgram {
        sys::FilterProgram {
            len: self.len as u16,
            filter: self.code.as_ptr(),
        }
    }
}

/// The steps that make the guard what it is, in order. Each is one direct
/// system call, so the order is the test's subject.
#[derive(Debug, PartialEq, Eq)]
pub enum GuardStep {
    /// Drop one capability from the bounding set, while still root.
    DropBounding(u32),
    Securebits,
    ClearGroups,
    Group(u32),
    User(u32),
    /// Permitted and effective become CAP_SYS_PTRACE alone.
    Capabilities,
    ClearAmbient,
    NoNewPrivileges,
    NotDumpable,
    /// Close every descriptor but the journal stream and the listener.
    CloseAllBut(i32),
    Install,
}

/// Confine the guard. `last_capability` is the highest the kernel knows.
pub fn confine_guard(
    listener: i32,
    (uid, gid): (u32, u32),
    last_capability: u32,
    mut call: impl FnMut(GuardStep) -> io::Result<()>,
) -> io::Result<()> {
    if uid == 0 || gid == 0 {
        return Err(invalid("the session guard account must not be root"));
    }
    for capability in 0..=last_capability {
        if capability != CAP_SYS_PTRACE {
            call(GuardStep::DropBounding(capability))?;
        }
    }
    call(GuardStep::Securebits)?;
    call(GuardStep::ClearGroups)?;
    call(GuardStep::Group(gid))?;
    call(GuardStep::User(uid))?;
    call(GuardStep::Capabilities)?;
    call(GuardStep::ClearAmbient)?;
    call(GuardStep::NoNewPrivileges)?;
    call(GuardStep::NotDumpable)?;
    call(GuardStep::CloseAllBut(listener))?;
    call(GuardStep::Install)
}

fn perform_guard_step(step: GuardStep, program: &sys::FilterProgram) -> io::Result<()> {
    let result = unsafe {
        match step {
            GuardStep::DropBounding(capability) => {
                sys::prctl(24, u64::from(capability), 0_u64, 0_u64, 0_u64)
            }
            GuardStep::Securebits => {
                sys::prctl(28, u64::from(GUARD_SECUREBITS), 0_u64, 0_u64, 0_u64)
            }
            GuardStep::ClearGroups => sys::setgroups(0, std::ptr::null()),
            GuardStep::Group(gid) => sys::setresgid(gid, gid, gid),
            GuardStep::User(uid) => sys::setresuid(uid, uid, uid),
            GuardStep::Capabilities => {
                return sys::capabilities(1 << CAP_SYS_PTRACE);
            }
            GuardStep::ClearAmbient => sys::prctl(47, 4_u64, 0_u64, 0_u64, 0_u64),
            GuardStep::NoNewPrivileges => sys::prctl(38, 1_u64, 0_u64, 0_u64, 0_u64),
            GuardStep::NotDumpable => sys::prctl(4, 0_u64, 0_u64, 0_u64, 0_u64),
            GuardStep::CloseAllBut(listener) => {
                // Every number but the journal stream and the listener.
                let mut first = 0_u32;
                let (low, high) = (JOURNAL.min(listener) as u32, JOURNAL.max(listener) as u32);
                for kept in [low, high] {
                    if kept > first {
                        sys::checked(
                            sys::syscall(sys::SYS_CLOSE_RANGE, first, kept - 1, 0_u32) as i32
                        )?;
                    }
                    first = first.max(kept + 1);
                }
                sys::syscall(sys::SYS_CLOSE_RANGE, first, u32::MAX, 0_u32) as i32
            }
            // The filter is the boundary: no fork, exec, open, signal or
            // ptrace remains, and writes go to the journal stream alone.
            GuardStep::Install => sys::syscall(sys::SYS_SECCOMP, 1_u32, 0_u32, program) as i32,
        }
    };
    if result == 0 {
        Ok(())
    } else if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Err(io::Error::from_raw_os_error(5))
    }
}

/// Read a trapped task's memory into `buffer` without allocating.
fn read_into(pid: u32, address: u64, buffer: &mut [u8]) -> io::Result<()> {
    if address == 0 {
        return Err(invalid("invalid guarded address"));
    }
    let local = sys::Iovec {
        base: buffer.as_mut_ptr().cast(),
        len: buffer.len(),
    };
    let remote = sys::Iovec {
        base: address as usize as *mut _,
        len: buffer.len(),
    };
    let n =
        unsafe { sys::process_vm_readv(pid as i32, &raw const local, 1, &raw const remote, 1, 0) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    if n as usize != buffer.len() {
        return Err(io::Error::from_raw_os_error(14));
    }
    Ok(())
}

/// The journal stream the guard inherits as its standard error.
const JOURNAL: i32 = 2;
/// How many refusals one guard records; later ones are not recorded.
const MAX_GUARD_RECORDS: u32 = 64;

/// The fixed record of one refusal, written without allocating. It names
/// only the requested display number, never an address, task or program.
pub fn refusal_record(requested: u32, buffer: &mut [u8; 192]) -> usize {
    const HEAD: &[u8] = b"{\"fields\":{\"event\":\"application_x11_abstract_fallback\",\"component\":\"seeddesk-x11-guard\",\"reason\":\"session_filesystem_socket\",\"requested_display\":";
    const TAIL: &[u8] = b",\"presented_display\":0}}\n";
    let mut digits = [0_u8; 10];
    let mut count = 0;
    let mut value = requested;
    loop {
        digits[count] = b'0' + (value % 10) as u8;
        count += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    let mut length = 0;
    for &byte in HEAD
        .iter()
        .chain(digits[..count].iter().rev())
        .chain(TAIL.iter())
    {
        buffer[length] = byte;
        length += 1;
    }
    length
}

/// The abstract numeric X11 display one trapped connect asks for, which is
/// refused; anything else, and anything unreadable, continues.
fn session_refusal(
    n: &sys::Notification,
    read: &mut impl FnMut(u32, u64, &mut [u8]) -> io::Result<()>,
) -> Option<u32> {
    let (address, length) = if n.data.arch == COMPAT && n.data.nr as u32 == SOCKETCALL {
        let mut arguments = [0_u8; 12];
        read(n.pid, (n.data.args[1] as u32) as u64, &mut arguments).ok()?;
        (
            u32::from_ne_bytes(arguments[4..8].try_into().unwrap()) as u64,
            u32::from_ne_bytes(arguments[8..12].try_into().unwrap()) as u64,
        )
    } else if n.data.arch == COMPAT || n.data.nr as u32 == ALTERNATE && cfg!(target_arch = "x86_64")
    {
        (
            (n.data.args[1] as u32) as u64,
            (n.data.args[2] as u32) as u64,
        )
    } else {
        (n.data.args[1], n.data.args[2])
    };
    if !(2..=110).contains(&length) {
        return None;
    }
    let mut bytes = [0_u8; 110];
    let bytes = &mut bytes[..length as usize];
    read(n.pid, address, bytes).ok()?;
    numeric_abstract_x11(bytes)
}

#[cfg(test)]
fn session_refuses(
    n: &sys::Notification,
    read: &mut impl FnMut(u32, u64, &mut [u8]) -> io::Result<()>,
) -> bool {
    session_refusal(n, read).is_some()
}

/// Answer one notification, as the confined guard: never with anything but
/// CONTINUE or ECONNREFUSED, and only while the notification is still live.
fn serve_one(listener: i32, records: &mut u32) {
    let mut n = sys::Notification::default();
    if unsafe { sys::ioctl(listener, receive_request() as _, &raw mut n) } != 0 {
        return;
    }
    if unsafe { sys::ioctl(listener, valid_request() as _, &raw const n.id) } != 0 {
        return;
    }
    let refused = session_refusal(&n, &mut read_into);
    if unsafe { sys::ioctl(listener, valid_request() as _, &raw const n.id) } != 0 {
        return;
    }
    let response = sys::Response {
        id: n.id,
        val: 0,
        error: if refused.is_some() { -111 } else { 0 },
        flags: u32::from(refused.is_none()),
    };
    let sent = unsafe { sys::ioctl(listener, send_request() as _, &raw const response) } == 0;
    if let Some(requested) = refused.filter(|_| sent && *records < MAX_GUARD_RECORDS) {
        *records += 1;
        let mut record = [0_u8; 192];
        let length = refusal_record(requested, &mut record);
        unsafe {
            // Full words, as the filter compares them.
            sys::syscall(
                GUARD_NATIVE.write as _,
                JOURNAL as usize,
                record.as_ptr(),
                length,
            );
        }
    }
}

/// Become the confined guard and serve until the last guarded task is gone.
/// Runs in the guard child; it never returns.
pub fn run_session_guard(listener: i32, account: (u32, u32), last_capability: u32) -> ! {
    let filter = GuardFilter::new(listener);
    let program = filter.program();
    if confine_guard(listener, account, last_capability, |step| {
        perform_guard_step(step, &program)
    })
    .is_err()
    {
        unsafe { sys::_exit(1) }
    }
    let mut records = 0;
    loop {
        let mut watch = [sys::PollFd {
            fd: listener,
            events: sys::POLLIN,
            revents: 0,
        }];
        let ready = unsafe {
            sys::syscall(
                GUARD_NATIVE.ppoll as _,
                watch.as_mut_ptr(),
                1_usize,
                0_usize,
                0_usize,
                8_usize,
            )
        };
        if ready < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(4) {
                continue;
            }
            unsafe { sys::_exit(1) }
        }
        if watch[0].revents & sys::POLLIN != 0 {
            serve_one(listener, &mut records);
        } else if watch[0].revents != 0 {
            // Every task that used the filter is gone.
            unsafe { sys::_exit(0) }
        }
    }
}

/// The session guard's account, from the system's user database.
pub fn session_guard_account() -> io::Result<(u32, u32)> {
    let entry = unsafe { sys::getpwnam(SESSION_GUARD_USER.as_ptr()) };
    if entry.is_null() {
        return Err(invalid(
            "the session guard's system account is missing; run sudo make run-fast",
        ));
    }
    let entry = unsafe { &*entry };
    if entry.uid == 0 || entry.gid == 0 {
        return Err(invalid(
            "the session guard's system account must not be root",
        ));
    }
    Ok((entry.uid, entry.gid))
}

/// The highest capability number this kernel knows.
pub fn last_capability() -> io::Result<u32> {
    std::fs::read_to_string("/proc/sys/kernel/cap_last_cap")?
        .trim()
        .parse()
        .map_err(|_| invalid("unreadable cap_last_cap"))
}

#[cfg(test)]
#[path = "guard_tests.rs"]
mod session_guard_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn abstract_numeric_x11_only() {
        for tail in ["0", "42", "4294967295", "0000000000000000000000"] {
            let mut a = vec![1, 0, 0];
            a.extend(format!("/tmp/.X11-unix/X{tail}").bytes());
            assert!(abstract_x11(&a));
            a[2] = b'/';
            assert!(!abstract_x11(&a));
        }
        for tail in ["", "-1", "4294967296", "0/other", "socket", "0\0"] {
            let mut a = vec![1, 0, 0];
            a.extend(format!("/tmp/.X11-unix/X{tail}").bytes());
            assert!(!abstract_x11(&a));
        }
    }
}
