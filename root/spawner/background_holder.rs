//! Irreversible boundary for the fixed background holder, never launch children.
use super::super::sys;
use std::{fs, io, os::fd::AsRawFd, os::unix::net::UnixDatagram, path::Path};

#[cfg(not(all(target_pointer_width = "64", target_endian = "little")))]
compile_error!("the background holder requires a native 64-bit little-endian ABI");

// A single immutable ELF rodata object, with no writable alias. The filter
// denies mmap/mprotect/process_vm_writev and every other memory mutation API.
static READY: [u8; 7] = *b"READY=1";
const KILL: u32 = 0x80000000; // SECCOMP_RET_KILL_PROCESS
const ALLOW: u32 = 0x7fff0000;
const SECUREBITS: u32 = 0xef; // NOROOT/NO_SETUID_FIXUP/NO_AMBIENT_RAISE + all locks; KEEP_CAPS off

#[derive(Clone, Copy)]
struct Abi {
    arch: u32,
    close: u32,
    sendto: u32,
    ppoll: u32,
    exit: u32,
    exit_group: u32,
}
const X86_64: Abi = Abi {
    arch: 0xc000003e,
    close: 3,
    sendto: 44,
    ppoll: 271,
    exit: 60,
    exit_group: 231,
};
const AARCH64: Abi = Abi {
    arch: 0xc00000b7,
    close: 57,
    sendto: 206,
    ppoll: 73,
    exit: 93,
    exit_group: 94,
};
const NATIVE: Abi = if cfg!(target_arch = "x86_64") {
    X86_64
} else {
    AARCH64
};

const fn instruction(code: u16, k: u32, jt: u8, jf: u8) -> sys::Filter {
    sys::Filter { code, k, jt, jf }
}
struct Filter {
    // Fixed stack storage: no allocator or destructor may run after installation.
    code: [sys::Filter; 96],
    len: usize,
}
impl Filter {
    fn push(&mut self, code: u16, k: u32, jt: u8, jf: u8) {
        self.code[self.len] = instruction(code, k, jt, jf);
        self.len += 1;
    }
    fn allow(&mut self, number: u32, arguments: &[(u32, u64)]) {
        self.push(0x20, 0, 0, 0); // LD nr
        self.push(0x15, number, 0, (arguments.len() * 6 + 1) as u8);
        for &(index, value) in arguments {
            // Compare both halves, even for arguments the kernel truncates.
            for (offset, word) in [(0, value as u32), (4, (value >> 32) as u32)] {
                self.push(0x20, 16 + index * 8 + offset, 0, 0);
                self.push(0x15, word, 1, 0);
                self.push(6, KILL, 0, 0);
            }
        }
        self.push(6, ALLOW, 0, 0);
    }
    fn new(abi: Abi, notify: i32, message: u64) -> Self {
        let mut filter = Self {
            code: [instruction(6, KILL, 0, 0); 96],
            len: 0,
        };
        filter.push(0x20, 4, 0, 0); // LD arch
        filter.push(0x15, abi.arch, 1, 0);
        filter.push(6, KILL, 0, 0);
        // Only native syscall numbers: x32 shares AUDIT_ARCH_X86_64, but its
        // syscall bit is never masked, so every x32 number also fails closed.
        filter.allow(abi.exit, &[]);
        filter.allow(abi.exit_group, &[]);
        filter.allow(abi.close, &[(0, notify as u64)]);
        filter.allow(
            abi.sendto,
            &[
                (0, notify as u64),
                (1, message),
                (2, 7),
                (3, sys::MSG_NOSIGNAL as u64),
                (4, 0),
                (5, 0),
            ],
        );
        // No descriptors, timeout, or signal-mask pointer: ppoll cannot read
        // or write process memory or service any inherited authority.
        filter.allow(abi.ppoll, &[(0, 0), (1, 0), (2, 0), (3, 0), (4, 8)]);
        filter.push(6, KILL, 0, 0);
        filter
    }
}

enum Operation<'a> {
    SingleTask,
    Prctl(i32, u32),
    ClearCapabilities,
    CloseRange(u32, u32),
    Install(&'a sys::FilterProgram),
    Ready(i32),
    Close(i32),
}
fn require_single_task(directory: &Path) -> io::Result<()> {
    let mut tasks = fs::read_dir(directory)?;
    if tasks.next().transpose()?.is_none() || tasks.next().transpose()?.is_some() {
        return Err(io::Error::other("background holder is not single-threaded"));
    }
    Ok(())
}
fn perform(operation: Operation<'_>) -> io::Result<i32> {
    let result = match operation {
        Operation::SingleTask => {
            require_single_task(Path::new("/proc/self/task"))?;
            0
        }
        Operation::Prctl(option, argument) => unsafe {
            sys::prctl(option, u64::from(argument), 0_u64, 0_u64, 0_u64)
        },
        Operation::ClearCapabilities => {
            sys::capabilities(0)?;
            0
        }
        Operation::CloseRange(first, last) => unsafe {
            sys::syscall(sys::SYS_CLOSE_RANGE, first, last, 0_u32) as i32
        },
        Operation::Install(program) => unsafe {
            // TSYNC's positive offending TID is failure too, not success.
            sys::syscall(sys::SYS_SECCOMP, 1_u32, 1_u32, program) as i32
        },
        // The filter compares every argument as a full word, so each is
        // passed as one: syscall(2) takes the sixth on the stack, where a
        // narrower value leaves the slot's upper half as it found it.
        Operation::Ready(fd) => unsafe {
            sys::syscall(
                NATIVE.sendto as _,
                fd as usize,
                READY.as_ptr(),
                READY.len(),
                sys::MSG_NOSIGNAL as usize,
                0_usize,
                0_usize,
            ) as i32
        },
        Operation::Close(fd) => unsafe { sys::syscall(NATIVE.close as _, fd as usize) as i32 },
    };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}
fn zero(result: i32) -> io::Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(5))
    }
}

fn activate_with(
    notify: i32,
    program: &sys::FilterProgram,
    mut call: impl FnMut(Operation<'_>) -> io::Result<i32>,
) -> io::Result<()> {
    // NSS/provisioning have finished. From this proof onward, use only the
    // following direct syscalls, without NSS, fork, clone, or library workers.
    zero(call(Operation::SingleTask)?)?;
    zero(call(Operation::Prctl(47, 4))?)?; // PR_CAP_AMBIENT_CLEAR_ALL
    zero(call(Operation::Prctl(28, SECUREBITS))?)?; // PR_SET_SECUREBITS
    for capability in 0..=64 {
        match call(Operation::Prctl(23, capability)) {
            // PR_CAPBSET_READ
            Err(error) if error.raw_os_error() == Some(22) && capability > 0 => break,
            Err(error) => return Err(error),
            Ok(0 | 1) if capability < 64 => {
                zero(call(Operation::Prctl(24, capability))?)?; // PR_CAPBSET_DROP
            }
            _ => return Err(io::Error::other("unsupported holder capability set")),
        }
    }
    zero(call(Operation::ClearCapabilities)?)?; // effective/permitted/inheritable
                                                // PR_SET_DUMPABLE 0: a uid 0 process without capabilities is otherwise
                                                // reachable through ptrace-mode checks (/proc/<pid>/root, mem) by any
                                                // other uid 0 process whose capabilities it does not exceed, including
                                                // a confined root service.
    zero(call(Operation::Prctl(4, 0))?)?;
    // PR_SET_NO_NEW_PRIVS
    zero(call(Operation::Prctl(38, 1))?)?;
    // Include stdin/out/err, systemd activation descriptors and every setup
    // handle. close_range has no /proc enumeration omissions or RLIMIT bound.
    if notify > 0 {
        zero(call(Operation::CloseRange(0, notify as u32 - 1))?)?;
    }
    zero(call(Operation::CloseRange(notify as u32 + 1, u32::MAX))?)?;
    zero(call(Operation::Install(program))?)?;
    let sent = call(Operation::Ready(notify));
    let closed = call(Operation::Close(notify));
    if sent? != READY.len() as i32 {
        return Err(io::Error::from_raw_os_error(5));
    }
    zero(closed?)
}

/// On success this never returns into the allocator, Rust cleanup, or callers.
pub(super) fn run(notify: UnixDatagram) -> io::Result<()> {
    let fd = notify.as_raw_fd();
    let filter = Filter::new(NATIVE, fd, READY.as_ptr() as u64);
    let program = sys::FilterProgram {
        len: filter.len as u16,
        filter: filter.code.as_ptr(),
    };
    let mut closing = false;
    let result = activate_with(fd, &program, |operation| {
        closing |= matches!(operation, Operation::CloseRange(..));
        perform(operation)
    });
    if let Err(error) = result {
        if !closing {
            return Err(error);
        }
        // Standard streams are gone, and the filter may already be active.
        // Fail the unit without logging, unwinding, or running destructors.
        unsafe { sys::_exit(1) }
    }
    // The only FD is now closed. The permanent filter cannot create, receive,
    // duplicate or replace any FD, so its fixed notification exception is
    // unreachable. UID0 still protects the holder from desktop signals; it
    // grants no filesystem/DAC path through this wait-only boundary.
    loop {
        let result = unsafe {
            sys::syscall(
                NATIVE.ppoll as _,
                0_usize,
                0_usize,
                0_usize,
                0_usize,
                8_usize,
            )
        };
        if result != -1 || io::Error::last_os_error().raw_os_error() != Some(4) {
            unsafe { sys::_exit(1) }
        }
    }
}

#[cfg(test)]
#[path = "background_holder_tests.rs"]
mod tests;
