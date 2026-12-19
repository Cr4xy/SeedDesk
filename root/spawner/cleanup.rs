//! Fixed login exit duty, independent of the broker's unit and credentials.
use super::{policy, sys, wire};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::Path,
    time::{Duration, Instant},
};
const MAX_GROUPS: usize = 4096;
pub fn processes(scope: &Path) -> Vec<i32> {
    let mut pending = vec![scope.to_path_buf()];
    let mut visited = 0;
    let mut pids = BTreeSet::new();
    while let Some(group) = pending.pop() {
        if visited == MAX_GROUPS {
            break;
        }
        visited += 1;
        pids.extend(
            fs::read_to_string(group.join("cgroup.procs"))
                .unwrap_or_default()
                .lines()
                .filter_map(|p| p.parse::<i32>().ok())
                .filter(|p| *p > 1),
        );
        if let Ok(entries) = fs::read_dir(&group) {
            for entry in entries.flatten() {
                if pending.len() + visited >= MAX_GROUPS {
                    break;
                }
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    pending.push(entry.path());
                }
            }
        }
    }
    pids.into_iter().collect()
}
fn signal(scope: &Path, pids: &[i32], signal: i32) {
    for pid in pids {
        let Ok(fd) = sys::child_pidfd(*pid) else {
            continue;
        };
        let member = fs::read_to_string(format!("/proc/{pid}/cgroup")).is_ok_and(|body| {
            body.lines().filter_map(|l| l.strip_prefix("0::")).any(|p| {
                Path::new("/sys/fs/cgroup")
                    .join(p.trim_start_matches('/'))
                    .starts_with(scope)
            })
        });
        if member {
            let _ = sys::signal_pidfd(fd.as_fd(), signal);
        }
    }
}
/// Return every dedicated-core partition through the privileged service, in
/// a fresh run of the installed executable: the confined console opener may
/// not connect to that account-owned socket itself, and an exec as root
/// regains root's capabilities.
fn return_dedicated() {
    let path = Path::new(super::console::EXECUTABLE);
    let result = policy::protected(path).and_then(|_| {
        sys::host_command(super::console::EXECUTABLE)
            .arg(RETURN_DEDICATED_ARGUMENT)
            .status()
    });
    match result {
        Ok(status) if status.success() => {}
        Ok(status) => eprintln!("seeddesk-spawner: dedicated-core return ended with {status}"),
        Err(error) => eprintln!("seeddesk-spawner: dedicated-core return could not start: {error}"),
    }
}
pub const RETURN_DEDICATED_ARGUMENT: &str = "--return-dedicated-cores";
/// One call to the privileged service while the cores return: without a
/// hold, what is left, at most a second, as always; while the cleanup is
/// held, a second of real time, whatever the standing clock says is left.
pub(crate) fn return_call_bound(left: Duration, held: bool) -> Duration {
    if held {
        Duration::from_secs(1)
    } else {
        left.min(Duration::from_secs(1))
    }
}
/// The installed executable's `--return-dedicated-cores`.
pub fn return_dedicated_cores() {
    let deadline = super::held_clock::cleanup_now() + Duration::from_secs(4);
    let Ok(entries) = fs::read_dir("/sys/fs/cgroup") else {
        return;
    };
    for entry in entries.flatten().take(MAX_GROUPS) {
        let name = entry.file_name();
        let Some(handle) = name
            .to_str()
            .and_then(|s| s.strip_prefix("seeddesk-dedicated-cores-"))
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|h| *h > 0)
        else {
            continue;
        };
        loop {
            let (now, held) = super::held_clock::cleanup_look();
            let Some(left) = sys::left_before(deadline, now) else {
                eprintln!("seeddesk-spawner: dedicated-core login cleanup did not settle");
                return;
            };
            let result = (|| -> io::Result<u8> {
                let mut stream = UnixStream::connect("/run/seeddesk-privileged/control")?;
                if wire::peer(&stream)?.uid != 0 {
                    return Err(wire::invalid("foreign privileged service"));
                }
                // login bound: one call to the privileged service, on the real
                // clock; the deadline is checked on the cleanup's clock.
                let call = return_call_bound(left, held);
                stream.set_read_timeout(Some(call))?;
                stream.set_write_timeout(Some(call))?;
                let mut header = [0u8; 20];
                header[..4].copy_from_slice(b"SDV1");
                header[4] = 32;
                header[12..].copy_from_slice(&handle.to_le_bytes());
                stream.write_all(&header)?;
                let mut answer = [0];
                stream.read_exact(&mut answer)?;
                Ok(answer[0])
            })();
            match result {
                Ok(1) => break,
                #[allow(clippy::disallowed_methods)]
                // sleep: exempt dedicated-return PENDING supplies no readiness event
                Ok(9) => std::thread::sleep(Duration::from_millis(10)),
                other => {
                    eprintln!("seeddesk-spawner: dedicated-core return failed: {other:?}");
                    break;
                }
            }
        }
    }
}
trait ExitDuty {
    fn return_dedicated(&mut self);
    fn selected(&self) -> Vec<i32>;
    fn term(&mut self, pids: &[i32]);
    fn grace(&mut self, duration: Duration);
    fn kill_login(&mut self) -> io::Result<()>;
    fn stop_background(&mut self) -> io::Result<()>;
}
fn execute(duty: &mut impl ExitDuty) -> io::Result<()> {
    duty.return_dedicated();
    duty.term(&duty.selected());
    duty.grace(Duration::from_millis(750));
    let killed = finished_cgroup_kill(duty.kill_login());
    let stopped = duty.stop_background();
    killed?;
    stopped
}
fn finished_cgroup_kill(result: io::Result<()>) -> io::Result<()> {
    match result {
        // logind may retire the empty group during TERM grace. A missing path
        // yields ENOENT; kernfs open/write yields ENODEV if its node becomes
        // inactive after lookup. Both finish this kill duty. Other failures
        // must remain failures, and execute still stops background work.
        Err(error)
            if error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(19) =>
        {
            Ok(())
        }
        other => other,
    }
}
struct KernelExit<'a> {
    scope: &'a Path,
}
impl KernelExit<'_> {
    fn await_exit(&self, duration: Duration) {
        let deadline = sys::watchdog() + duration;
        loop {
            let pids = self.selected();
            if pids.is_empty() {
                return;
            }
            let pinned: Vec<_> = pids
                .into_iter()
                .filter_map(|p| sys::child_pidfd(p).ok())
                .collect();
            if pinned.is_empty() {
                return;
            }
            let mut watches: Vec<_> = pinned
                .iter()
                .map(|fd| sys::PollFd {
                    fd: fd.as_raw_fd(),
                    events: sys::POLLIN,
                    revents: 0,
                })
                .collect();
            let Some(left) = deadline.checked_duration_since(sys::watchdog()) else {
                return;
            };
            let timeout = left.as_millis().saturating_add(1).min(i32::MAX as u128) as i32;
            if !matches!(sys::poll_ready(&mut watches, timeout), Ok(ready) if ready > 0) {
                return;
            }
        }
    }
}
impl ExitDuty for KernelExit<'_> {
    fn return_dedicated(&mut self) {
        return_dedicated();
    }
    fn selected(&self) -> Vec<i32> {
        processes(self.scope)
    }
    fn term(&mut self, pids: &[i32]) {
        signal(self.scope, pids, 15);
    }
    fn grace(&mut self, duration: Duration) {
        self.await_exit(duration);
    }
    #[allow(clippy::disallowed_methods)] // atomic-write: exempt cgroup.kill is a kernel command
    fn kill_login(&mut self) -> io::Result<()> {
        fs::write(self.scope.join("cgroup.kill"), b"1")
    }
    fn stop_background(&mut self) -> io::Result<()> {
        let status = sys::host_command("/usr/bin/systemctl")
            .args(["stop", "--no-block", "seeddesk-background-work.service"])
            .status()?;
        if !status.success() {
            return Err(io::Error::other("stop adopted login's background group"));
        }
        Ok(())
    }
}
pub fn end(account: &policy::Account) -> io::Result<()> {
    account.still_adopted()?;
    // PAM/logind can remove an empty scope during recovery or TERM grace.
    // That completes the kernel kill duty, not the background stop duty.
    require_scope_or_ended(policy::protected(&account.scope).map(|_| ()))?;
    execute(&mut KernelExit {
        scope: &account.scope,
    })
}

/// Explicit root stop ends the journal-bound login. The caller checked the
/// journal's kernel inode before beginning this fixed duty.
pub fn maintenance_end(account: &policy::Account) -> io::Result<()> {
    require_scope_or_ended(policy::protected(&account.scope).map(|_| ()))?;
    execute(&mut KernelExit {
        scope: &account.scope,
    })
}
fn require_scope_or_ended(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}
pub fn begin(account: &policy::Account) -> io::Result<Cleanup> {
    let pid = unsafe { sys::fork() };
    if pid < 0 {
        return Err(io::Error::last_os_error());
    }
    if pid == 0 {
        unsafe {
            sys::syscall(sys::SYS_CLOSE_RANGE, 3u32, u32::MAX, 0u32);
        }
        let result = end(account);
        if let Err(error) = &result {
            eprintln!("seeddesk-spawner: adopted login cleanup failed: {error}");
        }
        unsafe {
            sys::_exit(if result.is_ok() { 0 } else { 1 });
        }
    }
    let pidfd: OwnedFd = match sys::child_pidfd(pid) {
        Ok(fd) => fd,
        Err(error) => {
            let _ = sys::send_signal(pid, sys::SIGKILL);
            let _ = sys::wait_child(pid, 0);
            return Err(error);
        }
    };
    Ok(Cleanup {
        pid,
        pidfd,
        deadline: super::held_clock::cleanup_now() + Duration::from_secs(11),
        killed: false,
    })
}

pub struct Cleanup {
    pub pid: i32,
    pub pidfd: OwnedFd,
    pub deadline: Instant,
    pub killed: bool,
}

impl Cleanup {
    fn poll_with(
        &mut self,
        now: Instant,
        reap: impl FnOnce() -> io::Result<Option<i32>>,
        signal: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<Option<bool>> {
        if let Some(status) = reap()? {
            return Ok(Some(status == 0 && !self.killed));
        }
        if now >= self.deadline && !self.killed {
            signal()?;
            self.killed = true;
        }
        Ok(None)
    }
    pub fn poll(&mut self, now: Instant) -> io::Result<Option<bool>> {
        let pid = self.pid;
        let pidfd = self.pidfd.try_clone()?;
        self.poll_with(
            now,
            || sys::wait_child(pid, sys::WNOHANG),
            || match sys::signal_pidfd(pidfd.as_fd(), sys::SIGKILL) {
                Err(error) if error.raw_os_error() == Some(3) => Ok(()),
                other => other,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    const CLEANUP_BOUND: Duration = Duration::from_secs(5);

    #[test]
    fn live_cleanup_times_out_once_and_keeps_custody_until_reaped() {
        let now = sys::watchdog();
        let mut cleanup = Cleanup {
            pid: 42,
            pidfd: File::open("/dev/null").unwrap().into(),
            deadline: now + CLEANUP_BOUND,
            killed: false,
        };
        let signals = std::cell::Cell::new(0);
        assert_eq!(
            cleanup
                .poll_with(now, || Ok(None), || panic!("early kill"))
                .unwrap(),
            None
        );
        assert_eq!(
            cleanup
                .poll_with(
                    now + CLEANUP_BOUND,
                    || Ok(None),
                    || {
                        signals.set(signals.get() + 1);
                        Ok(())
                    }
                )
                .unwrap(),
            None
        );
        assert!(cleanup.killed);
        assert_eq!(
            cleanup
                .poll_with(
                    now + CLEANUP_BOUND + Duration::from_secs(1),
                    || Ok(None),
                    || panic!("repeated kill")
                )
                .unwrap(),
            None
        );
        assert_eq!(
            cleanup
                .poll_with(
                    now + CLEANUP_BOUND,
                    || Ok(Some(9)),
                    || panic!("kill reaped task")
                )
                .unwrap(),
            Some(false)
        );
        assert_eq!(signals.get(), 1);
    }

    #[test]
    fn logout_finishes_with_kernel_kill() {
        #[derive(Default)]
        struct Recorded(Vec<String>, Option<i32>);
        impl ExitDuty for Recorded {
            fn return_dedicated(&mut self) {
                self.0.push("return cores".into());
            }
            fn selected(&self) -> Vec<i32> {
                vec![10, 11, 20, 21]
            }
            fn term(&mut self, pids: &[i32]) {
                self.0.push(format!("term {pids:?}"));
            }
            fn grace(&mut self, duration: Duration) {
                self.0.push(format!("grace {}", duration.as_millis()));
            }
            fn kill_login(&mut self) -> io::Result<()> {
                self.0.push("cgroup.kill".into());
                self.1
                    .map_or(Ok(()), |errno| Err(io::Error::from_raw_os_error(errno)))
            }
            fn stop_background(&mut self) -> io::Result<()> {
                self.0.push("stop background".into());
                Ok(())
            }
        }
        require_scope_or_ended(Err(io::Error::from_raw_os_error(2))).unwrap();
        for errno in [None, Some(2), Some(19)] {
            let mut logout = Recorded(Vec::new(), errno);
            execute(&mut logout).unwrap();
            assert_eq!(
                logout.0,
                [
                    "return cores",
                    "term [10, 11, 20, 21]",
                    "grace 750",
                    "cgroup.kill",
                    "stop background"
                ]
            );
        }
        for errno in [1, 5, 13, 22, 95] {
            let mut refused = Recorded(Vec::new(), Some(errno));
            assert_eq!(
                execute(&mut refused).unwrap_err().raw_os_error(),
                Some(errno)
            );
            assert_eq!(refused.0.last().unwrap(), "stop background");
        }
        assert!(require_scope_or_ended(Err(io::Error::from_raw_os_error(13))).is_err());
    }
    #[test]
    fn exit_walk_includes_children_but_never_follows_a_symlink() {
        let root = tempfile::tempdir().unwrap();
        seeddesk_root_atomic_file::write(root.path().join("cgroup.procs"), "12\n").unwrap();
        fs::create_dir(root.path().join("launch")).unwrap();
        seeddesk_root_atomic_file::write(root.path().join("launch/cgroup.procs"), "13\n14\n")
            .unwrap();
        std::os::unix::fs::symlink("/", root.path().join("foreign")).unwrap();
        assert_eq!(processes(root.path()), vec![12, 13, 14]);
    }
}
