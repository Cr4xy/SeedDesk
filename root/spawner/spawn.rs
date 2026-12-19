//! The account session supervisor's birth, once per login, and the confined
//! session guard serving its filter. The child is born in its destination.
use super::{
    guard,
    policy::Account,
    selinux, sys,
    wire::{self, invalid},
};
use std::{
    ffi::CString,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
        unix::net::UnixStream,
    },
    time::Duration,
};
/// The login's own resource limits, read off its PAM leader: the values its
/// PAM stack (pam_limits, from limits.conf) gave the login. The broker is born
/// with these instead of this unit's, so it and every program it starts carry
/// the limits a program started from the login's own shell would.
pub fn login_limits(leader: i32) -> io::Result<Vec<sys::Rlimit>> {
    (0..sys::RLIMIT_NLIMITS)
        .map(|resource| sys::process_limit(leader, resource))
        .collect()
}

fn apply_limits(limits: &[sys::Rlimit]) -> io::Result<()> {
    if limits.len() != sys::RLIMIT_NLIMITS as usize {
        return Err(invalid("the login's resource limits are incomplete"));
    }
    for (resource, limit) in limits.iter().enumerate() {
        sys::set_limit(resource as _, limit)?;
    }
    Ok(())
}

/// A fresh session keyring of the account's own, joined once every
/// credential is the account's, as pam_keyinit gives a login. It replaces the
/// one this unit's service manager made for the unit; the account's user
/// keyring stays reachable through it.
fn join_session_keyring() -> io::Result<()> {
    sys::join_new_session_keyring()
}

fn dropped_then_keyring<C>(
    drop_credentials: impl FnOnce() -> io::Result<C>,
    join: impl FnOnce() -> io::Result<()>,
) -> io::Result<C> {
    let credentials = drop_credentials()?;
    join()?;
    Ok(credentials)
}

fn duplicate_away_from_targets(fd: BorrowedFd<'_>, targets: &[i32]) -> io::Result<OwnedFd> {
    let mut minimum = 3;
    loop {
        let owned = sys::duplicate_at_least(fd, minimum)?;
        let raw = owned.as_raw_fd();
        if !targets.contains(&raw) {
            return Ok(owned);
        }
        minimum = raw + 1;
    }
}

fn exec_error_code(error: &io::Error) -> i32 {
    error.raw_os_error().unwrap_or(5)
}

#[derive(Default)]
struct ExecError {
    bytes: [u8; 4],
    received: usize,
}

impl ExecError {
    fn poll(&mut self, stream: &mut impl Read) -> io::Result<Option<()>> {
        match stream.read(&mut self.bytes[self.received..]) {
            Ok(0) if self.received == 0 => return Ok(Some(())),
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated private exec error",
                ))
            }
            Ok(count) => self.received += count,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                return Ok(None)
            }
            Err(error) => return Err(error),
        }
        if self.received < self.bytes.len() {
            return Ok(None);
        }
        let code = i32::from_le_bytes(self.bytes);
        Err(if code > 0 {
            io::Error::from_raw_os_error(code)
        } else {
            invalid("invalid private exec error")
        })
    }
}

/// A child remains pinned until reaped. On any failed launch, terminate the
/// exact child before returning the failure; no PID is resolved after reap.
struct Unreaped {
    pid: i32,
    fd: OwnedFd,
    armed: bool,
}

impl Unreaped {
    fn new(pid: i32, fd: OwnedFd) -> Self {
        Self {
            pid,
            fd,
            armed: true,
        }
    }
}

impl Drop for Unreaped {
    fn drop(&mut self) {
        if self.armed {
            let _ = sys::signal_pidfd(self.fd.as_fd(), sys::SIGKILL);
            // The child is account code; a root guardian remains to reap it
            // if kernel I/O delays termination. It occupies its bounded slot.
            while let Err(error) = sys::wait_child(self.pid, 0) {
                if error.kind() != io::ErrorKind::Interrupted {
                    break;
                }
            }
        }
    }
}

pub(super) fn close_except(keep: &[RawFd]) -> io::Result<()> {
    // Resolve only the fixed procfs directory, before any account code runs.
    let fds: Vec<i32> = std::fs::read_dir("/proc/self/fd")?
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    for fd in fds {
        if fd > 2 && !keep.contains(&fd) {
            unsafe {
                sys::close(fd);
            }
        }
    }
    Ok(())
}

pub fn clone_into(cgroup: RawFd, pidfd: &mut i32) -> io::Result<i32> {
    let args = sys::CloneArgs {
        flags: sys::CLONE_INTO_CGROUP | sys::CLONE_PIDFD,
        pidfd: (pidfd as *mut i32) as u64,
        exit_signal: sys::SIGCHLD,
        cgroup: cgroup as u64,
        ..Default::default()
    };
    let pid = unsafe {
        sys::syscall(
            sys::SYS_CLONE3,
            &raw const args,
            std::mem::size_of_val(&args),
        )
    };
    if pid < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(pid as i32)
    }
}

fn null_unmapped_stdio(targets: &[RawFd], standard: [RawFd; 3]) -> io::Result<()> {
    let null = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")?;
    // Pin away from stdio even if open reused a closed standard descriptor.
    let pinned = duplicate_away_from_targets(null.as_fd(), &standard)?;
    drop(null);
    for target in standard {
        if !targets.contains(&target) && unsafe { sys::dup2(pinned.as_raw_fd(), target) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// The account's session supervisor and the session guard serving its
/// filter, once per login.
pub struct Supervisor {
    pub pid: i32,
    pub pidfd: OwnedFd,
    pub guard_pid: i32,
    pub guard: OwnedFd,
}

/// Where the supervisor finds the guard's pidfd; every other descriptor it is
/// born with is the caller's `inherited` list.
pub const SUPERVISOR_GUARD_DESCRIPTOR: RawFd = 6;

/// Start the login's supervisor in its root-owned group of the delegated part.
///
/// The child enters the session view and starts a process session of its
/// own, installs the session's X11 filter while still root and hands its
/// listener here, drops every credential and joins a session keyring of its
/// own. The confined guard is started with that listener before the child may
/// exec, and the child receives the guard's pidfd. Only then is the account's
/// program opened, below the NSS home, and executed with the fixed
/// environment and the inherited descriptors at their numbers. The caller
/// applied the login's limits beforehand. Under SELinux the program enters
/// the account's default context for `login`, as `pam_selinux` would give it.
pub fn start_supervisor(
    account: &Account,
    view: &OwnedFd,
    groups: &super::policy::LoginGroups,
    limits: &[sys::Rlimit],
    inherited: Vec<(OwnedFd, RawFd)>,
    environment: &[CString],
    login: selinux::Login,
) -> io::Result<Supervisor> {
    let guard_account = guard::session_guard_account()?;
    let last_capability = guard::last_capability()?;
    account.initialize_groups()?;
    let exec_context = selinux::account_context(&account.user, account.gid, login);
    apply_limits(limits)?;
    let (mut handoff, mut child_handoff) = UnixStream::pair()?;
    let (mut exec_error, mut child_error) = UnixStream::pair()?;
    let mut raw_pidfd = -1;
    let pid = clone_into(groups.supervisor.as_raw_fd(), &mut raw_pidfd)?;
    if pid == 0 {
        drop(handoff);
        drop(exec_error);
        let result: io::Result<()> = (|| {
            sys::checked(unsafe { sys::setns(view.as_raw_fd(), sys::CLONE_NEWNS) })?;
            sys::new_session()?;
            let listener = guard::install()?;
            wire::send(&mut child_handoff, b"G", &[listener.as_raw_fd()])?;
            drop(listener);
            let credentials =
                dropped_then_keyring(|| account.drop_credentials(), join_session_keyring)?;
            wire::send(&mut child_handoff, b"C", &[])?;
            let mut proceed = wire::receive(&mut child_handoff)?;
            if proceed.body != b"E" || proceed.fds.len() != 1 {
                return Err(invalid("the supervisor's guard was not started"));
            }
            let guard = proceed.fds.remove(0);
            let mut targets: Vec<RawFd> = inherited.iter().map(|(_, target)| *target).collect();
            targets.push(SUPERVISOR_GUARD_DESCRIPTOR);
            let mut pinned = Vec::new();
            for (fd, _) in &inherited {
                pinned.push(duplicate_away_from_targets(fd.as_fd(), &targets)?);
            }
            pinned.push(duplicate_away_from_targets(guard.as_fd(), &targets)?);
            drop(guard);
            let program = account.open_account_session(&credentials)?;
            let program = duplicate_away_from_targets(program.as_fd(), &targets)?;
            let error = duplicate_away_from_targets(child_error.as_fd(), &targets)?;
            child_error = UnixStream::from(error);
            for (fd, target) in pinned.iter().zip(&targets) {
                if unsafe { sys::dup2(fd.as_raw_fd(), *target) } < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            null_unmapped_stdio(&targets, [0, 1, 2])?;
            let mut keep = targets.clone();
            keep.extend([program.as_raw_fd(), child_error.as_raw_fd()]);
            close_except(&keep)?;
            // Scripts require the descriptor to remain open for /dev/fd/N.
            sys::set_descriptor_flags(program.as_fd(), 0)?;
            let args = [c"seeddesk-session".as_ptr(), std::ptr::null()];
            let env: Vec<_> = environment
                .iter()
                .map(|value| value.as_ptr())
                .chain(std::iter::once(std::ptr::null()))
                .collect();
            let exec = || {
                unsafe {
                    sys::syscall(
                        sys::SYS_EXECVEAT,
                        program.as_raw_fd(),
                        c"".as_ptr(),
                        args.as_ptr(),
                        env.as_ptr(),
                        0x1000,
                    );
                }
                io::Error::last_os_error()
            };
            let Some(context) = &exec_context else {
                return Err(exec());
            };
            if let Err(error) = selinux::set_exec_context(context) {
                warn(&format!(
                    "the account's SELinux context could not be set ({error})"
                ));
                return Err(exec());
            }
            // The policy enters the account's domain only through a system
            // program, never through a file below the account's home: env,
            // in that domain, then runs the opened session program by its
            // descriptor, which stays open across exec.
            let path = CString::new(format!("/proc/self/fd/{}", program.as_raw_fd()))
                .map_err(|_| invalid("the session program's descriptor path"))?;
            let through = [c"env".as_ptr(), path.as_ptr(), std::ptr::null()];
            unsafe {
                sys::syscall(
                    sys::SYS_EXECVEAT,
                    -100, // AT_FDCWD: an absolute path
                    SYSTEM_ENV.as_ptr(),
                    through.as_ptr(),
                    env.as_ptr(),
                    0,
                );
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::PermissionDenied {
                return Err(error);
            }
            // A policy that refuses this program the account's domain must
            // not end the login: it keeps the service's domain instead.
            warn("SELinux refused the account's context for its session program");
            selinux::clear_exec_context()?;
            Err(exec())
        })();
        if let Err(e) = result {
            let _ = child_error.write_all(&exec_error_code(&e).to_le_bytes());
        }
        unsafe { sys::_exit(127) }
    }
    drop(child_error);
    drop(child_handoff);
    let mut child = Unreaped::new(pid, unsafe { OwnedFd::from_raw_fd(raw_pidfd) });
    // The child answers, or ends and its end of each stream closes: a
    // busy machine only makes it late. One that does neither is given up
    // once its group was free for its patience.
    let packet = super::free_time::receive(
        &mut handoff,
        pid,
        "login.supervisor_handoff",
        CHILD_PATIENCE,
        "the login's supervisor",
    )?;
    if packet.body != b"G" || packet.fds.len() != 1 {
        return Err(invalid("the supervisor supplied no guard listener"));
    }
    let listener = packet.fds.into_iter().next().unwrap();
    let (guard_pid, guard) = start_session_guard_in(
        listener,
        guard_account,
        last_capability,
        groups.guard.as_raw_fd(),
    )?;
    let credentials = super::free_time::receive(
        &mut handoff,
        pid,
        "login.supervisor_handoff",
        CHILD_PATIENCE,
        "the login's supervisor",
    )?;
    if credentials.body != b"C" || !credentials.fds.is_empty() {
        let _ = end_guard(&guard);
        return Err(invalid("the supervisor supplied no credential handoff"));
    }
    if let Err(error) = account.launched_task(pid) {
        let _ = end_guard(&guard);
        return Err(error);
    }
    wire::send(&mut handoff, b"E", &[guard.as_raw_fd()])?;
    // Its exec closes this stream; a failed one writes why.
    let mut exec = ExecError::default();
    if let Err(error) = super::free_time::await_io(
        &mut exec_error,
        pid,
        "login.supervisor_handoff",
        CHILD_PATIENCE,
        "the login's supervisor's exec",
        |stream| exec.poll(stream),
    ) {
        let _ = end_guard(&guard);
        return Err(error);
    }
    child.armed = false;
    Ok(Supervisor {
        pid,
        pidfd: child.fd.try_clone()?,
        guard_pid,
        guard,
    })
}

/// How long a forked supervisor may show no progress, while the machine is
/// free for it, before it answers its preparer or execs.
const CHILD_PATIENCE: Duration = Duration::from_secs(5);

/// The system program through which the session program enters the
/// account's SELinux context.
const SYSTEM_ENV: &std::ffi::CStr = c"/usr/bin/env";

/// A line on the login's standard error, which the journal keeps, from a
/// child that may hold no lock another thread took before it was born.
fn warn(message: &str) {
    let mut stderr = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(2) });
    let _ = stderr.write_all(
        format!("seeddesk: {message}; its programs keep the service's domain\n").as_bytes(),
    );
}

fn end_guard(guard: &OwnedFd) -> io::Result<()> {
    sys::signal_pidfd(guard.as_fd(), sys::SIGKILL)
}

/// Start the confined session guard in its own group with the session's
/// filter listener. Returns its PID and pidfd; this process keeps no copy of
/// the listener.
fn start_session_guard_in(
    listener: OwnedFd,
    account: (u32, u32),
    last_capability: u32,
    group: RawFd,
) -> io::Result<(i32, OwnedFd)> {
    let mut raw_pidfd = -1;
    let pid = clone_into(group, &mut raw_pidfd)?;
    if pid == 0 {
        guard::run_session_guard(listener.as_raw_fd(), account, last_capability);
    }
    drop(listener);
    Ok((pid, unsafe { OwnedFd::from_raw_fd(raw_pidfd) }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn partial_exec_errors_keep_the_original_free_time_patience() {
        let (mut receiver, mut sender) = UnixStream::pair().unwrap();
        sender.write_all(&[13]).unwrap();
        let start = sys::watchdog();
        let mut now = start;
        let mut exec = ExecError::default();
        let error = super::super::free_time::await_io_with(
            &mut receiver,
            super::super::free_time::Patience::start(start, None, Duration::from_secs(3)),
            || {
                now += Duration::from_secs(1);
                (now, None)
            },
            |_, _| Ok(true),
            "a private exec error",
            |stream| exec.poll(stream),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(exec.received, 1);
    }

    #[test]
    fn exec_error_eof_and_complete_errno_keep_their_meanings() {
        let mut exec = ExecError::default();
        assert_eq!(exec.poll(&mut &[][..]).unwrap(), Some(()));
        let mut exec = ExecError::default();
        assert_eq!(exec.poll(&mut &[13][..]).unwrap(), None);
        assert_eq!(
            exec.poll(&mut &[][..]).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        let mut exec = ExecError::default();
        let code = 13i32.to_le_bytes();
        assert_eq!(
            exec.poll(&mut &code[..]).unwrap_err().raw_os_error(),
            Some(13)
        );
    }

    use super::*;

    #[test]
    fn the_supervisor_is_born_with_the_logins_limits_and_its_own_session_keyring() {
        use std::cell::RefCell;
        // The leader's own values, not this process's, are what is read.
        let mut leader = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                "ulimit -c 0 && ulimit -n 256 && echo set && exec sleep infinity",
            ])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut set = [0u8; 4];
        leader.stdout.take().unwrap().read_exact(&mut set).unwrap();
        assert_eq!(&set, b"set\n");
        let read = login_limits(leader.id() as i32).unwrap();
        leader.kill().unwrap();
        leader.wait().unwrap();
        assert_eq!(read.len(), sys::RLIMIT_NLIMITS as usize);
        assert_eq!(
            read[sys::RLIMIT_NOFILE as usize],
            sys::Rlimit {
                current: 256,
                maximum: 256
            }
        );
        assert_eq!(
            read[4],
            sys::Rlimit {
                current: 0,
                maximum: 0
            },
            "core"
        );
        assert!(
            apply_limits(&read[..3]).is_err(),
            "a partial set is refused"
        );
        let stages = RefCell::new(Vec::new());
        // The keyring is joined only once every credential is the account's.
        dropped_then_keyring(
            || {
                stages.borrow_mut().push("drop");
                Ok(())
            },
            || {
                stages.borrow_mut().push("keyring");
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(*stages.borrow(), ["drop", "keyring"]);
        let failed: io::Result<()> = dropped_then_keyring(
            || Err(invalid("credential drop failed")),
            || panic!("joined a keyring with root credentials"),
        );
        assert!(failed.is_err());
        let unjoined: io::Result<()> =
            dropped_then_keyring(|| Ok(()), || Err(invalid("no keyring")));
        assert!(unjoined.is_err(), "a failed join never starts the broker");
    }

    #[test]
    fn omitted_standard_streams_use_null_and_explicit_mappings_are_preserved() {
        use std::os::unix::fs::MetadataExt;
        for mask in 0..8 {
            // Real dup2 on scratch descriptors leaves the runner's stdio alone.
            let streams: Vec<_> = (0..3)
                .map(|_| std::fs::File::open("/dev/zero").unwrap())
                .collect();
            let standard = std::array::from_fn(|i| streams[i].as_raw_fd());
            let targets: Vec<_> = standard
                .iter()
                .enumerate()
                .filter_map(|(i, fd)| (mask & (1 << i) != 0).then_some(*fd))
                .collect();
            null_unmapped_stdio(&targets, standard).unwrap();
            let null = std::fs::metadata("/dev/null").unwrap().rdev();
            let zero = std::fs::metadata("/dev/zero").unwrap().rdev();
            for (i, stream) in streams.iter().enumerate() {
                assert_eq!(
                    stream.metadata().unwrap().rdev(),
                    if mask & (1 << i) == 0 { null } else { zero }
                );
            }
        }
    }
}
