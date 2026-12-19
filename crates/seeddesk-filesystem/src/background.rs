//! Putting a process's work behind everything else on the machine: the idle
//! classes of the processor's and the disk's schedulers. Background work, such
//! as converting media or encoding a film, then takes only the time the
//! desktop leaves over, and still all of it.
//!
//! These live beside the filesystem's own system calls because this crate is
//! the part of the shared app runtime that already speaks to the kernel
//! through `libc`; `rustix` offers neither call.

/// Moves the calling process (and future threads/children) to idle CPU and I/O classes, ignoring
/// refusal so work still runs. Async-signal-safe (stack-only syscalls, no alloc/lock) for
/// fork-to-exec use.
pub fn take_spare_time() {
    const IOPRIO_WHO_PROCESS: libc::c_long = 1;
    const IOPRIO_CLASS_IDLE: libc::c_long = 3;
    const IOPRIO_CLASS_SHIFT: libc::c_long = 13;
    let parameter = libc::sched_param { sched_priority: 0 };
    // SAFETY: pid 0 names the calling process and `parameter` outlives the
    // call; ioprio_set takes plain integers.
    unsafe {
        libc::sched_setscheduler(0, libc::SCHED_IDLE, &parameter);
        libc::syscall(
            libc::SYS_ioprio_set,
            IOPRIO_WHO_PROCESS,
            0 as libc::c_long,
            IOPRIO_CLASS_IDLE << IOPRIO_CLASS_SHIFT,
        );
    }
}

pub fn in_spare_time(pid: u32) -> std::io::Result<bool> {
    // The scheduling policy is the 41st field of `/proc/<pid>/stat`, counted
    // after the parenthesised command name, which may itself hold spaces.
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let policy = stat
        .rfind(')')
        .and_then(|end| stat.get(end + 2..))
        .and_then(|fields| fields.split(' ').nth(41 - 3))
        .and_then(|field| field.parse::<libc::c_int>().ok())
        .ok_or_else(|| std::io::Error::other("the scheduling policy could not be read"))?;
    // SAFETY: a plain system call naming a process by its pid.
    let io = unsafe {
        libc::syscall(
            libc::SYS_ioprio_get,
            1 as libc::c_long,
            libc::c_long::from(pid),
        )
    };
    if io < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(policy == libc::SCHED_IDLE && io >> 13 == 3)
}
