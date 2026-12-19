//! Classic-BPF system-call filter for SeedDesk's untrusted-code sandboxes.
//!
//! Bubblewrap installs the returned bytecode through `--add-seccomp-fd` on the
//! app sandbox, the tool sandbox and the Quarantine cell:
//!
//! - non-native architectures end the process (`SECCOMP_RET_KILL_PROCESS`), so
//!   32-bit compatibility tables such as `socketcall` cannot bypass the rules;
//! - kernel keyring calls (`add_key`, `request_key`, `keyctl`) answer `EPERM`,
//!   keeping sandboxes off the shared login session keyring and out of the
//!   kernel's host-side key request helpers;
//! - `io_uring` calls (`io_uring_setup`, `io_uring_enter`, `io_uring_register`)
//!   answer `ENOSYS`, as on a kernel without `io_uring`, so callers cannot
//!   open sockets outside `socket()` or issue `fadvise` through `io_uring`;
//! - watches that report file openings or readings are refused with `EPERM`:
//!   `fanotify_init`, `inotify_add_watch` when its mask asks for `IN_ACCESS`,
//!   `IN_CLOSE_NOWRITE` or `IN_OPEN` (`0x31`), and `fcntl` with `F_NOTIFY`;
//!   change-only watches continue to work;
//! - `fadvise64` with `POSIX_FADV_DONTNEED` answers success (`0`) without
//!   running, so a sandboxed program cannot evict shared system files from the
//!   page cache;
//! - `socket` and `socketpair` admit only `AF_UNIX`, `AF_INET`, `AF_INET6` and
//!   `AF_NETLINK`, and answer `EAFNOSUPPORT` for every other family;
//! - everything else, including call number `-1`, passes to the kernel.
//!
//! This module lives in `seeddesk-wait` because it is the one crate every
//! sandbox launcher in the repository already reaches.

use std::io;
use std::os::fd::OwnedFd;

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
compile_error!("seeddesk_wait::kernel_wall supports only x86_64 and aarch64");

const BPF_LD_W_ABS: u16 = 0x20;
const BPF_ALU_AND_K: u16 = 0x54;
const BPF_JMP_JEQ_K: u16 = 0x15;
const BPF_JMP_JSET_K: u16 = 0x45;
const BPF_RET_K: u16 = 0x06;

/// Offsets inside `struct seccomp_data` on little-endian 64-bit Linux.
const OFFSET_NR: u32 = 0;
const OFFSET_ARCH: u32 = 4;
const OFFSET_ARG0_LOW: u32 = 16;
const OFFSET_ARG1_LOW: u32 = 24;
const OFFSET_ARG2_LOW: u32 = 32;
const OFFSET_ARG3_LOW: u32 = 40;

#[cfg(any(target_arch = "x86_64", test))]
const AUDIT_ARCH_X86_64: u32 = 0xc000_003e;
#[cfg(any(target_arch = "aarch64", test))]
const AUDIT_ARCH_AARCH64: u32 = 0xc000_00b7;

/// Mask that clears Linux's `x32` call-table bit (`0x4000_0000`) on `x86_64`.
/// The filtered calls share their numbers across the native and `x32` tables,
/// while call number `-1` (which also carries that bit and is used by tracers
/// to skip a call) passes untouched.
#[cfg(any(target_arch = "x86_64", test))]
const X32_CLEAR_MASK: u32 = 0xbfff_ffff;

const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;
const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;

const EPERM: u32 = 1;
const ENOSYS: u32 = 38;
const EAFNOSUPPORT: u32 = 97;

const AF_UNIX: u32 = 1;
const AF_INET: u32 = 2;
const AF_INET6: u32 = 10;
const AF_NETLINK: u32 = 16;

/// `IN_ACCESS | IN_CLOSE_NOWRITE | IN_OPEN` (`0x01 | 0x10 | 0x20`).
const INOTIFY_READ_WATCH_MASK: u32 = 0x31;
/// `F_NOTIFY` (`F_LINUX_SPECIFIC_BASE + 2`).
const F_NOTIFY: u32 = 1026;
/// `POSIX_FADV_DONTNEED` on both `x86_64` and `aarch64`.
const POSIX_FADV_DONTNEED: u32 = 4;

/// One classic-BPF `struct sock_filter` instruction.
#[derive(Clone, Copy)]
struct Instruction {
    code: u16,
    jt: u8,
    jf: u8,
    k: u32,
}

const fn load(offset: u32) -> Instruction {
    Instruction {
        code: BPF_LD_W_ABS,
        jt: 0,
        jf: 0,
        k: offset,
    }
}

#[cfg(any(target_arch = "x86_64", test))]
const fn and(mask: u32) -> Instruction {
    Instruction {
        code: BPF_ALU_AND_K,
        jt: 0,
        jf: 0,
        k: mask,
    }
}

const fn jeq(value: u32, jt: u8, jf: u8) -> Instruction {
    Instruction {
        code: BPF_JMP_JEQ_K,
        jt,
        jf,
        k: value,
    }
}

const fn jset(mask: u32, jt: u8, jf: u8) -> Instruction {
    Instruction {
        code: BPF_JMP_JSET_K,
        jt,
        jf,
        k: mask,
    }
}

const fn ret(value: u32) -> Instruction {
    Instruction {
        code: BPF_RET_K,
        jt: 0,
        jf: 0,
        k: value,
    }
}

const fn encode<const N: usize, const BYTES: usize>(instructions: [Instruction; N]) -> [u8; BYTES] {
    assert!(BYTES == N * 8);
    let mut bytes = [0_u8; BYTES];
    let mut index = 0;
    while index < N {
        let instruction = instructions[index];
        let code = instruction.code.to_ne_bytes();
        let k = instruction.k.to_ne_bytes();
        let base = index * 8;
        bytes[base] = code[0];
        bytes[base + 1] = code[1];
        bytes[base + 2] = instruction.jt;
        bytes[base + 3] = instruction.jf;
        bytes[base + 4] = k[0];
        bytes[base + 5] = k[1];
        bytes[base + 6] = k[2];
        bytes[base + 7] = k[3];
        index += 1;
    }
    bytes
}

#[cfg(any(target_arch = "x86_64", test))]
const X86_64_PROGRAM: [u8; 33 * 8] = encode([
    // 0: load seccomp_data.arch.
    load(OFFSET_ARCH),
    // 1: require native x86_64; otherwise end the process at 2.
    jeq(AUDIT_ARCH_X86_64, 1, 0),
    // 2: kill non-native architecture calls.
    ret(SECCOMP_RET_KILL_PROCESS),
    // 3: load seccomp_data.nr.
    load(OFFSET_NR),
    // 4: clear the x32 bit so native and x32 tables share the rules below while -1 passes.
    and(X32_CLEAR_MASK),
    // 5: add_key -> EPERM (29).
    jeq(248, 23, 0),
    // 6: request_key -> EPERM (29).
    jeq(249, 22, 0),
    // 7: keyctl -> EPERM (29).
    jeq(250, 21, 0),
    // 8: fanotify_init -> EPERM (29).
    jeq(300, 20, 0),
    // 9: io_uring_setup -> ENOSYS (30).
    jeq(425, 20, 0),
    // 10: io_uring_enter -> ENOSYS (30).
    jeq(426, 19, 0),
    // 11: io_uring_register -> ENOSYS (30).
    jeq(427, 18, 0),
    // 12: inotify_add_watch -> inspect mask at 17.
    jeq(254, 4, 0),
    // 13: fcntl -> inspect command at 19.
    jeq(72, 5, 0),
    // 14: fadvise64 -> inspect advice at 21.
    jeq(221, 6, 0),
    // 15: socket -> inspect family at 23.
    jeq(41, 7, 0),
    // 16: socketpair -> inspect family at 23; all other calls allow at 28.
    jeq(53, 6, 11),
    // 17: load low 32 bits of args[2] (inotify watch mask).
    load(OFFSET_ARG2_LOW),
    // 18: refuse IN_ACCESS, IN_CLOSE_NOWRITE or IN_OPEN (29); allow other masks (28).
    jset(INOTIFY_READ_WATCH_MASK, 10, 9),
    // 19: load low 32 bits of args[1] (fcntl command).
    load(OFFSET_ARG1_LOW),
    // 20: refuse F_NOTIFY (29); allow other commands (28).
    jeq(F_NOTIFY, 8, 7),
    // 21: load low 32 bits of args[3] (fadvise64 advice).
    load(OFFSET_ARG3_LOW),
    // 22: turn POSIX_FADV_DONTNEED into a success no-op (32); allow other advice (28).
    jeq(POSIX_FADV_DONTNEED, 9, 5),
    // 23: load low 32 bits of args[0] (socket family).
    load(OFFSET_ARG0_LOW),
    // 24: allow AF_UNIX (28).
    jeq(AF_UNIX, 3, 0),
    // 25: allow AF_INET (28).
    jeq(AF_INET, 2, 0),
    // 26: allow AF_INET6 (28).
    jeq(AF_INET6, 1, 0),
    // 27: allow AF_NETLINK (28); every other family -> EAFNOSUPPORT (31).
    jeq(AF_NETLINK, 0, 3),
    // 28: allow.
    ret(SECCOMP_RET_ALLOW),
    // 29: refuse keyring calls and read/open file watches with EPERM.
    ret(SECCOMP_RET_ERRNO | EPERM),
    // 30: refuse io_uring calls with ENOSYS.
    ret(SECCOMP_RET_ERRNO | ENOSYS),
    // 31: refuse all other socket families with EAFNOSUPPORT.
    ret(SECCOMP_RET_ERRNO | EAFNOSUPPORT),
    // 32: answer success (errno 0) without running the call.
    ret(SECCOMP_RET_ERRNO),
]);

#[cfg(any(target_arch = "aarch64", test))]
const AARCH64_PROGRAM: [u8; 32 * 8] = encode([
    // 0: load seccomp_data.arch.
    load(OFFSET_ARCH),
    // 1: require native aarch64; otherwise end the process at 2.
    jeq(AUDIT_ARCH_AARCH64, 1, 0),
    // 2: kill non-native architecture calls.
    ret(SECCOMP_RET_KILL_PROCESS),
    // 3: load seccomp_data.nr.
    load(OFFSET_NR),
    // 4: add_key -> EPERM (28).
    jeq(217, 23, 0),
    // 5: request_key -> EPERM (28).
    jeq(218, 22, 0),
    // 6: keyctl -> EPERM (28).
    jeq(219, 21, 0),
    // 7: fanotify_init -> EPERM (28).
    jeq(262, 20, 0),
    // 8: io_uring_setup -> ENOSYS (29).
    jeq(425, 20, 0),
    // 9: io_uring_enter -> ENOSYS (29).
    jeq(426, 19, 0),
    // 10: io_uring_register -> ENOSYS (29).
    jeq(427, 18, 0),
    // 11: inotify_add_watch -> inspect mask at 16.
    jeq(27, 4, 0),
    // 12: fcntl -> inspect command at 18.
    jeq(25, 5, 0),
    // 13: fadvise64 -> inspect advice at 20.
    jeq(223, 6, 0),
    // 14: socket -> inspect family at 22.
    jeq(198, 7, 0),
    // 15: socketpair -> inspect family at 22; all other calls allow at 27.
    jeq(199, 6, 11),
    // 16: load low 32 bits of args[2] (inotify watch mask).
    load(OFFSET_ARG2_LOW),
    // 17: refuse IN_ACCESS, IN_CLOSE_NOWRITE or IN_OPEN (28); allow other masks (27).
    jset(INOTIFY_READ_WATCH_MASK, 10, 9),
    // 18: load low 32 bits of args[1] (fcntl command).
    load(OFFSET_ARG1_LOW),
    // 19: refuse F_NOTIFY (28); allow other commands (27).
    jeq(F_NOTIFY, 8, 7),
    // 20: load low 32 bits of args[3] (fadvise64 advice).
    load(OFFSET_ARG3_LOW),
    // 21: turn POSIX_FADV_DONTNEED into a success no-op (31); allow other advice (27).
    jeq(POSIX_FADV_DONTNEED, 9, 5),
    // 22: load low 32 bits of args[0] (socket family).
    load(OFFSET_ARG0_LOW),
    // 23: allow AF_UNIX (27).
    jeq(AF_UNIX, 3, 0),
    // 24: allow AF_INET (27).
    jeq(AF_INET, 2, 0),
    // 25: allow AF_INET6 (27).
    jeq(AF_INET6, 1, 0),
    // 26: allow AF_NETLINK (27); every other family -> EAFNOSUPPORT (30).
    jeq(AF_NETLINK, 0, 3),
    // 27: allow.
    ret(SECCOMP_RET_ALLOW),
    // 28: refuse keyring calls and read/open file watches with EPERM.
    ret(SECCOMP_RET_ERRNO | EPERM),
    // 29: refuse io_uring calls with ENOSYS.
    ret(SECCOMP_RET_ERRNO | ENOSYS),
    // 30: refuse all other socket families with EAFNOSUPPORT.
    ret(SECCOMP_RET_ERRNO | EAFNOSUPPORT),
    // 31: answer success (errno 0) without running the call.
    ret(SECCOMP_RET_ERRNO),
]);

/// The raw `struct sock_filter` bytecode bubblewrap's `--add-seccomp-fd` reads.
pub fn program() -> &'static [u8] {
    #[cfg(target_arch = "x86_64")]
    {
        &X86_64_PROGRAM
    }
    #[cfg(target_arch = "aarch64")]
    {
        &AARCH64_PROGRAM
    }
}

/// A fresh sealed anonymous memory file holding [`program`] at offset 0, with
/// close-on-exec set.
///
/// Allocates nothing and issues only async-signal-safe system calls, so a
/// launcher may also call it between `fork` and `exec`.
pub fn descriptor() -> io::Result<OwnedFd> {
    use rustix::fs::{fcntl_add_seals, memfd_create, MemfdFlags, SealFlags};
    let fd = memfd_create(
        c"seeddesk-kernel-wall",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )?;
    let bytes = program();
    let mut offset = 0;
    while offset < bytes.len() {
        match rustix::io::pwrite(&fd, &bytes[offset..], offset as u64) {
            Ok(0) => return Err(rustix::io::Errno::IO.into()),
            Ok(written) => offset += written,
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
        }
    }
    fcntl_add_seals(
        &fd,
        SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL,
    )?;
    Ok(fd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom, Write};

    fn seccomp_data(arch: u32, nr: u32, args: [u64; 6]) -> [u8; 64] {
        let mut data = [0_u8; 64];
        data[0..4].copy_from_slice(&nr.to_ne_bytes());
        data[4..8].copy_from_slice(&arch.to_ne_bytes());
        for (index, value) in args.into_iter().enumerate() {
            let start = 16 + index * 8;
            data[start..start + 8].copy_from_slice(&value.to_ne_bytes());
        }
        data
    }

    fn evaluate(bytecode: &[u8], data: &[u8; 64]) -> u32 {
        assert_eq!(bytecode.len() % 8, 0, "bytecode must be whole instructions");
        let count = bytecode.len() / 8;
        let instruction_at = |pc: usize| -> Instruction {
            let base = pc * 8;
            Instruction {
                code: u16::from_ne_bytes([bytecode[base], bytecode[base + 1]]),
                jt: bytecode[base + 2],
                jf: bytecode[base + 3],
                k: u32::from_ne_bytes([
                    bytecode[base + 4],
                    bytecode[base + 5],
                    bytecode[base + 6],
                    bytecode[base + 7],
                ]),
            }
        };
        let mut pc = 0usize;
        let mut acc = 0u32;
        while pc < count {
            let insn = instruction_at(pc);
            match insn.code {
                BPF_LD_W_ABS => {
                    let offset = insn.k as usize;
                    assert!(
                        offset % 4 == 0 && offset + 4 <= data.len(),
                        "bad seccomp_data offset {offset}"
                    );
                    acc = u32::from_ne_bytes([
                        data[offset],
                        data[offset + 1],
                        data[offset + 2],
                        data[offset + 3],
                    ]);
                    pc += 1;
                }
                BPF_ALU_AND_K => {
                    acc &= insn.k;
                    pc += 1;
                }
                BPF_JMP_JEQ_K => {
                    let jump = if acc == insn.k { insn.jt } else { insn.jf } as usize;
                    pc = pc + 1 + jump;
                    assert!(pc < count, "out-of-range BPF jump to {pc} (len {count})");
                }
                BPF_JMP_JSET_K => {
                    let jump = if acc & insn.k != 0 { insn.jt } else { insn.jf } as usize;
                    pc = pc + 1 + jump;
                    assert!(pc < count, "out-of-range BPF jump to {pc} (len {count})");
                }
                BPF_RET_K => return insn.k,
                other => panic!("unexpected BPF opcode {other:#x} at instruction {pc}"),
            }
        }
        panic!("BPF program fell off the end without returning");
    }

    struct TargetCases {
        bytecode: &'static [u8],
        native_arch: u32,
        foreign_arch: u32,
        key_calls: [u32; 3],
        io_uring_calls: [u32; 3],
        socket_calls: [u32; 2],
        fanotify_init: u32,
        inotify_add_watch: u32,
        fcntl: u32,
        fadvise64: u32,
        allowed_calls: [u32; 5],
        has_x32: bool,
    }

    fn verify_target(cases: &TargetCases) {
        let eval_args = |arch, nr, args| evaluate(cases.bytecode, &seccomp_data(arch, nr, args));
        let eval = |arch, nr, arg0| eval_args(arch, nr, [arg0, 0, 0, 0, 0, 0]);

        for nr in cases.key_calls {
            assert_eq!(
                eval(cases.native_arch, nr, 0),
                SECCOMP_RET_ERRNO | EPERM,
                "key call {nr}"
            );
        }
        assert_eq!(
            eval(cases.native_arch, cases.fanotify_init, 0),
            SECCOMP_RET_ERRNO | EPERM,
            "fanotify_init"
        );
        for nr in cases.io_uring_calls {
            assert_eq!(
                eval(cases.native_arch, nr, 0),
                SECCOMP_RET_ERRNO | ENOSYS,
                "io_uring call {nr}"
            );
        }
        // inotify_add_watch: change masks allowed, IN_ACCESS / IN_CLOSE_NOWRITE / IN_OPEN refused.
        for allowed_mask in [0x02_u32, 0x04, 0x08, 0x3ce, 0x0000_0fce] {
            assert_eq!(
                eval_args(
                    cases.native_arch,
                    cases.inotify_add_watch,
                    [3, 0, u64::from(allowed_mask), 0, 0, 0],
                ),
                SECCOMP_RET_ALLOW,
                "inotify allowed mask {allowed_mask:#x}"
            );
            assert_eq!(
                eval_args(
                    cases.native_arch,
                    cases.inotify_add_watch,
                    [
                        3,
                        0,
                        0xffff_ffff_0000_0000 | u64::from(allowed_mask),
                        0,
                        0,
                        0
                    ],
                ),
                SECCOMP_RET_ALLOW,
                "inotify allowed mask {allowed_mask:#x} with high bits"
            );
        }
        for refused_mask in [0x01_u32, 0x10, 0x20, 0x31, 0x02 | 0x20, 0xfff] {
            assert_eq!(
                eval_args(
                    cases.native_arch,
                    cases.inotify_add_watch,
                    [3, 0, u64::from(refused_mask), 0, 0, 0],
                ),
                SECCOMP_RET_ERRNO | EPERM,
                "inotify refused mask {refused_mask:#x}"
            );
            assert_eq!(
                eval_args(
                    cases.native_arch,
                    cases.inotify_add_watch,
                    [
                        3,
                        0,
                        0xdead_beef_0000_0000 | u64::from(refused_mask),
                        0,
                        0,
                        0
                    ],
                ),
                SECCOMP_RET_ERRNO | EPERM,
                "inotify refused mask {refused_mask:#x} with high bits"
            );
        }
        // fcntl: F_NOTIFY refused, other commands allowed.
        assert_eq!(
            eval_args(
                cases.native_arch,
                cases.fcntl,
                [3, u64::from(F_NOTIFY), 0, 0, 0, 0]
            ),
            SECCOMP_RET_ERRNO | EPERM,
            "fcntl F_NOTIFY"
        );
        assert_eq!(
            eval_args(
                cases.native_arch,
                cases.fcntl,
                [3, 0xffff_ffff_0000_0000 | u64::from(F_NOTIFY), 0, 0, 0, 0],
            ),
            SECCOMP_RET_ERRNO | EPERM,
            "fcntl F_NOTIFY with high bits"
        );
        for cmd in [0_u32, 1, 2, 3, 4, 1025, 1027, 1030] {
            assert_eq!(
                eval_args(
                    cases.native_arch,
                    cases.fcntl,
                    [3, u64::from(cmd), 0, 0, 0, 0]
                ),
                SECCOMP_RET_ALLOW,
                "fcntl allowed cmd {cmd}"
            );
        }
        // fadvise64: POSIX_FADV_DONTNEED returns success (errno 0), others allowed.
        assert_eq!(
            eval_args(
                cases.native_arch,
                cases.fadvise64,
                [3, 0, 0, u64::from(POSIX_FADV_DONTNEED), 0, 0],
            ),
            SECCOMP_RET_ERRNO,
            "fadvise64 POSIX_FADV_DONTNEED"
        );
        assert_eq!(
            eval_args(
                cases.native_arch,
                cases.fadvise64,
                [
                    3,
                    0,
                    0,
                    0xdead_beef_0000_0000 | u64::from(POSIX_FADV_DONTNEED),
                    0,
                    0
                ],
            ),
            SECCOMP_RET_ERRNO,
            "fadvise64 POSIX_FADV_DONTNEED with high bits"
        );
        for advice in [0_u32, 1, 2, 3, 5, 6] {
            assert_eq!(
                eval_args(
                    cases.native_arch,
                    cases.fadvise64,
                    [3, 0, 0, u64::from(advice), 0, 0]
                ),
                SECCOMP_RET_ALLOW,
                "fadvise64 allowed advice {advice}"
            );
        }
        for nr in cases.socket_calls {
            for family in [AF_UNIX, AF_INET, AF_INET6, AF_NETLINK] {
                assert_eq!(
                    eval(cases.native_arch, nr, u64::from(family)),
                    SECCOMP_RET_ALLOW,
                    "call {nr} family {family}"
                );
                assert_eq!(
                    eval(
                        cases.native_arch,
                        nr,
                        0xdead_beef_0000_0000 | u64::from(family),
                    ),
                    SECCOMP_RET_ALLOW,
                    "call {nr} family {family} with high bits"
                );
            }
            for family in [0_u32, 17, 38, 40, 0xffff] {
                assert_eq!(
                    eval(cases.native_arch, nr, u64::from(family)),
                    SECCOMP_RET_ERRNO | EAFNOSUPPORT,
                    "call {nr} refused family {family}"
                );
                assert_eq!(
                    eval(
                        cases.native_arch,
                        nr,
                        0xffff_ffff_0000_0000 | u64::from(family),
                    ),
                    SECCOMP_RET_ERRNO | EAFNOSUPPORT,
                    "call {nr} refused family {family} with high bits"
                );
            }
        }
        for nr in cases.allowed_calls {
            assert_eq!(
                eval(cases.native_arch, nr, 0),
                SECCOMP_RET_ALLOW,
                "allowed call {nr}"
            );
        }
        assert_eq!(
            eval(cases.foreign_arch, cases.allowed_calls[0], 0),
            SECCOMP_RET_KILL_PROCESS,
            "foreign arch must kill"
        );
        assert_eq!(
            eval(cases.native_arch, u32::MAX, 0),
            SECCOMP_RET_ALLOW,
            "syscall -1 must pass to kernel"
        );
        if cases.has_x32 {
            const X32_BIT: u32 = 0x4000_0000;
            for nr in cases.key_calls {
                assert_eq!(
                    eval(cases.native_arch, nr | X32_BIT, 0),
                    SECCOMP_RET_ERRNO | EPERM,
                    "x32 key call {nr}"
                );
            }
            assert_eq!(
                eval(cases.native_arch, cases.fanotify_init | X32_BIT, 0),
                SECCOMP_RET_ERRNO | EPERM,
                "x32 fanotify_init"
            );
            for nr in cases.io_uring_calls {
                assert_eq!(
                    eval(cases.native_arch, nr | X32_BIT, 0),
                    SECCOMP_RET_ERRNO | ENOSYS,
                    "x32 io_uring call {nr}"
                );
            }
            assert_eq!(
                eval_args(
                    cases.native_arch,
                    cases.inotify_add_watch | X32_BIT,
                    [3, 0, 0x20, 0, 0, 0],
                ),
                SECCOMP_RET_ERRNO | EPERM,
                "x32 inotify_add_watch IN_OPEN"
            );
            assert_eq!(
                eval_args(
                    cases.native_arch,
                    cases.inotify_add_watch | X32_BIT,
                    [3, 0, 0x02, 0, 0, 0],
                ),
                SECCOMP_RET_ALLOW,
                "x32 inotify_add_watch IN_MODIFY"
            );
            assert_eq!(
                eval_args(
                    cases.native_arch,
                    cases.fcntl | X32_BIT,
                    [3, u64::from(F_NOTIFY), 0, 0, 0, 0],
                ),
                SECCOMP_RET_ERRNO | EPERM,
                "x32 fcntl F_NOTIFY"
            );
            assert_eq!(
                eval_args(
                    cases.native_arch,
                    cases.fadvise64 | X32_BIT,
                    [3, 0, 0, u64::from(POSIX_FADV_DONTNEED), 0, 0],
                ),
                SECCOMP_RET_ERRNO,
                "x32 fadvise64 POSIX_FADV_DONTNEED"
            );
            for nr in cases.socket_calls {
                assert_eq!(
                    eval(cases.native_arch, nr | X32_BIT, u64::from(AF_UNIX)),
                    SECCOMP_RET_ALLOW,
                    "x32 socket call {nr} allowed family"
                );
                assert_eq!(
                    eval(cases.native_arch, nr | X32_BIT, 40),
                    SECCOMP_RET_ERRNO | EAFNOSUPPORT,
                    "x32 socket call {nr} refused family"
                );
            }
        }
    }

    #[test]
    fn programs_enforce_all_rules_for_x86_64_and_aarch64() {
        verify_target(&TargetCases {
            bytecode: &X86_64_PROGRAM,
            native_arch: AUDIT_ARCH_X86_64,
            foreign_arch: 0x4000_0003, // AUDIT_ARCH_I386
            key_calls: [248, 249, 250],
            io_uring_calls: [425, 426, 427],
            socket_calls: [41, 53],
            fanotify_init: 300,
            inotify_add_watch: 254,
            fcntl: 72,
            fadvise64: 221,
            // read, openat, clone, unshare, ioctl on x86_64.
            allowed_calls: [0, 257, 56, 272, 16],
            has_x32: true,
        });
        verify_target(&TargetCases {
            bytecode: &AARCH64_PROGRAM,
            native_arch: AUDIT_ARCH_AARCH64,
            foreign_arch: 0x4000_0028, // AUDIT_ARCH_ARM
            key_calls: [217, 218, 219],
            io_uring_calls: [425, 426, 427],
            socket_calls: [198, 199],
            fanotify_init: 262,
            inotify_add_watch: 27,
            fcntl: 25,
            fadvise64: 223,
            // read, openat, clone, unshare, ioctl on aarch64.
            allowed_calls: [63, 56, 220, 97, 29],
            has_x32: false,
        });
        #[cfg(target_arch = "x86_64")]
        assert_eq!(program(), &X86_64_PROGRAM);
        #[cfg(target_arch = "aarch64")]
        assert_eq!(program(), &AARCH64_PROGRAM);
    }

    #[test]
    fn descriptor_reads_program_from_offset_zero_and_refuses_writes() {
        let mut file = std::fs::File::from(descriptor().unwrap());
        assert_eq!(file.stream_position().unwrap(), 0);
        let mut read_back = Vec::new();
        file.read_to_end(&mut read_back).unwrap();
        assert_eq!(read_back, program());

        file.seek(SeekFrom::Start(0)).unwrap();
        let error = file.write_all(&[0_u8; 8]).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(EPERM as i32));
    }
}
