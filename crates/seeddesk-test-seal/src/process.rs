//! Owned, explicitly released programs inside a sealed native test.
//!
//! A dedicated namespace init owns each allocation. Kernel parentage, rather
//! than process groups, keeps double forks and detached children in custody.
//! Its death retires the namespace even when it cannot run its cleanup code.
//! The ordinary executable and toolkit backend run unchanged. Initialization,
//! input consumption and painting remain the program's own observations.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const WATCHDOG: Duration = Duration::from_secs(60);
const WORKER: &str = include_str!("process_worker.py");

/// A kernel process incarnation, valid even when a later PID is reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Birth {
    pub pid: u32,
    pub start_ticks: u64,
}

impl Birth {
    pub fn read(pid: u32) -> io::Result<Self> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
        let ticks = stat
            .rsplit_once(')')
            .and_then(|(_, fields)| fields.split_whitespace().nth(19))
            .and_then(|ticks| ticks.parse().ok())
            .ok_or_else(|| invalid("process stat has no birth"))?;
        Ok(Self {
            pid,
            start_ticks: ticks,
        })
    }

    pub fn exists(self) -> bool {
        Self::read(self.pid).ok() == Some(self)
    }

    fn present(self) -> io::Result<bool> {
        match Self::read(self.pid) {
            Ok(current) => Ok(current == self),
            Err(error) if matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }
}

/// A pinned process incarnation in the caller's PID namespace. Merely exiting
/// does not mean its parent reaped it; `wait_retired` observes both boundaries.
pub struct ProcessIdentity {
    birth: Birth,
    pidfd: OwnedFd,
}

impl ProcessIdentity {
    pub fn birth(&self) -> Birth {
        self.birth
    }

    pub fn exited(&self) -> io::Result<bool> {
        let mut descriptor = libc::pollfd {
            fd: self.pidfd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: descriptor is one initialized pollfd; zero never waits.
        let result = unsafe { libc::poll(&raw mut descriptor, 1, 0) };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(result > 0 && descriptor.revents & (libc::POLLIN | libc::POLLHUP) != 0)
    }

    pub fn wait_retired(&self) -> io::Result<()> {
        self.retire_by(crate::hang_guard::deadline(WATCHDOG))
    }

    fn retire_by(&self, guard: std::time::Instant) -> io::Result<()> {
        while !self.exited()? || self.birth.present()? {
            if crate::hang_guard::passed(guard) {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "owned process retirement stalled",
                ));
            }
            // The regular custodian reaps its children. If its wrapper was
            // killed, the enclosing seal's continuously running init adopts
            // and reaps it; this waits for that reap now, not at test teardown.
            std::thread::yield_now();
        }
        Ok(())
    }
}

/// Exactly what the program inherits. No host environment is copied.
pub struct ProcessSpec {
    program: PathBuf,
    args: Vec<OsString>,
    environment: BTreeMap<OsString, OsString>,
    directory: PathBuf,
    passed: Vec<OwnedFd>,
    input: Option<OwnedFd>,
    output: Option<OwnedFd>,
    error: Option<OwnedFd>,
}

impl ProcessSpec {
    pub fn new(program: impl Into<PathBuf>, directory: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            environment: BTreeMap::new(),
            directory: directory.into(),
            passed: Vec::new(),
            input: None,
            output: None,
            error: None,
        }
    }

    pub fn arg(mut self, argument: impl Into<OsString>) -> Self {
        self.args.push(argument.into());
        self
    }

    pub fn env(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.environment.insert(name.into(), value.into());
        self
    }

    /// Copies only explicit environment assignments from `command`. Its
    /// arguments, streams and any inherited parent environment are ignored.
    pub fn environment(mut self, command: &Command) -> Self {
        self.environment.extend(
            command
                .get_envs()
                .filter_map(|(name, value)| value.map(|value| (name.to_owned(), value.to_owned()))),
        );
        self
    }

    pub fn pass_fd(mut self, descriptor: OwnedFd) -> Self {
        self.passed.push(descriptor);
        self
    }

    pub fn stdin(mut self, descriptor: OwnedFd) -> Self {
        self.input = Some(descriptor);
        self
    }

    pub fn stdout(mut self, descriptor: OwnedFd) -> Self {
        self.output = Some(descriptor);
        self
    }

    pub fn stderr(mut self, descriptor: OwnedFd) -> Self {
        self.error = Some(descriptor);
        self
    }
}

/// Process execution and tree retirement; none of these proves UI readiness.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcessState {
    pub supervisor: Option<Birth>,
    pub principal: Option<Birth>,
    /// Python's subprocess status convention: zero succeeds, negatives signal.
    pub exit_code: Option<i32>,
    pub cancelled: bool,
    pub spawn_failed: bool,
    /// The actual exec/stream setup failure, not just absence of a principal.
    pub spawn_errno: Option<i32>,
    /// Unexpected custodian failure remains failure after another wait owner
    /// has consumed its exit status.
    pub worker_failed: bool,
    pub paused: bool,
    /// Every descendant exited and was reaped. The supervisor must still be
    /// waited for separately, by this owner or the broker to which it moved.
    pub complete: bool,
}

pub struct OwnedProcess {
    child: Option<Child>,
    pid: u32,
    pidfd: OwnedFd,
    worker: Option<ProcessIdentity>,
    namespace_depth: Option<usize>,
    control: UnixStream,
    buffered: Vec<u8>,
    state: ProcessState,
    released: bool,
    eof: bool,
    reaped: bool,
    retired: bool,
}

impl OwnedProcess {
    /// Starts the custodian only. `release` starts the real program after its
    /// owner has installed every identity, observation and cleanup resource.
    pub fn spawn_held(spec: ProcessSpec) -> io::Result<Self> {
        crate::assert_sealed("an owned native test process");
        if !spec.program.is_absolute() || !spec.directory.is_absolute() {
            return Err(invalid("owned program and directory must be absolute"));
        }
        let (control, worker) = UnixStream::pair()?;
        let descriptors = spec
            .passed
            .iter()
            .chain(spec.input.iter())
            .chain(spec.output.iter())
            .chain(spec.error.iter())
            .map(AsRawFd::as_raw_fd)
            .collect::<Vec<_>>();
        let passed = spec
            .passed
            .iter()
            .map(|descriptor| descriptor.as_raw_fd().to_string())
            .collect::<Vec<_>>()
            .join(",");
        let mut command = Command::new("/usr/bin/bwrap");
        // The custodian is PID 1 of this allocation. Even its own abrupt
        // death makes the kernel kill and reap every descendant before it
        // can exit, independently of the enclosing test's eventual teardown.
        command.args([
            "--unshare-user",
            "--unshare-pid",
            "--as-pid-1",
            "--die-with-parent",
            "--bind",
            "/",
            "/",
            // A plain bind is nodev. Preserve exactly the seal's private
            // null/zero/random/pts view so ordinary programs can open null;
            // the host's devices remain outside the enclosing seal.
            "--dev-bind",
            "/dev",
            "/dev",
            "--proc",
            "/proc",
            "--",
            "/usr/bin/python3",
        ]);
        command
            .arg("-I")
            .arg("-B")
            .arg("-c")
            .arg(WORKER)
            .arg(crate::checkout().join("scripts"))
            .arg(passed)
            .arg(
                spec.input
                    .as_ref()
                    .map_or(-1, AsRawFd::as_raw_fd)
                    .to_string(),
            )
            .arg(
                spec.output
                    .as_ref()
                    .map_or(1, AsRawFd::as_raw_fd)
                    .to_string(),
            )
            .arg(
                spec.error
                    .as_ref()
                    .map_or(2, AsRawFd::as_raw_fd)
                    .to_string(),
            )
            .arg(&spec.program)
            .args(&spec.args)
            .current_dir(&spec.directory)
            .process_group(0)
            .env_clear()
            .envs(&spec.environment)
            .stdin(Stdio::from(OwnedFd::from(worker)))
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        // SAFETY: only fcntl runs between fork and exec. Every named descriptor
        // remains owned by spec until spawn finishes; nothing else is granted.
        unsafe {
            command.pre_exec(move || {
                for descriptor in &descriptors {
                    if libc::fcntl(*descriptor, libc::F_SETFD, 0) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        // Command keeps its configured Stdio endpoint until dropped. Retaining
        // it here would keep the custodian's socket alive on a setup error.
        drop(command);
        // All requested descriptors crossed exec into the worker; no parent
        // copy may accidentally keep a tested application's stream open.
        drop(spec);
        let pid = child.id();
        // SAFETY: pid names our unreaped direct child; pidfd pins this exact
        // incarnation even after another owner reaps it and Linux reuses PID.
        let descriptor = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        if descriptor < 0 {
            let error = io::Error::last_os_error();
            drop(control);
            let mut child = child;
            let _ = child.wait();
            return Err(error);
        }
        // SAFETY: pidfd_open returned this new descriptor.
        let pidfd = unsafe { OwnedFd::from_raw_fd(descriptor as i32) };
        // Establish custody before any subsequent operation can fail.
        let mut owner = Self {
            child: Some(child),
            pid,
            pidfd,
            worker: None,
            namespace_depth: None,
            control,
            buffered: Vec::new(),
            state: ProcessState::default(),
            released: false,
            eof: false,
            reaped: false,
            retired: false,
        };
        owner.control.set_nonblocking(true)?;
        let guard = crate::hang_guard::deadline(WATCHDOG);
        while owner.snapshot()?.supervisor.is_none() {
            owner.wait_readable(guard)?;
        }
        Ok(owner)
    }

    /// Readable whenever the custodian reports a change of the program's
    /// state, which [`OwnedProcess::snapshot`] reads: a wait beside other
    /// descriptors wakes for the program starting, exiting or retiring.
    pub fn reports(&self) -> BorrowedFd<'_> {
        self.control.as_fd()
    }

    pub fn supervisor(&self) -> Birth {
        self.state
            .supervisor
            .expect("spawn awaited the supervisor birth")
    }

    /// Transfers only the supervisor wait handle to a broker; this owner retains cancellation and
    /// Drop-reaping. Signalled principals report as 128+signal here (exact negative signal stays in
    /// ProcessState::exit_code), so this handle cannot qualify broker signal classification.
    pub fn take_child(&mut self) -> Child {
        self.child
            .take()
            .expect("the owned child was already transferred")
    }

    pub fn release(&mut self) -> io::Result<()> {
        if self.released || self.state.complete {
            return Err(invalid("owned program already released or completed"));
        }
        self.control.write_all(b"R")?;
        self.released = true;
        let guard = crate::hang_guard::deadline(WATCHDOG);
        while self.snapshot()?.principal.is_none() && !self.state.complete {
            self.wait_readable(guard)?;
        }
        Ok(())
    }

    pub fn cancel(&mut self) -> io::Result<()> {
        if !self.state.complete && !self.eof {
            self.control.shutdown(std::net::Shutdown::Write)?;
        }
        Ok(())
    }

    /// A kernel-confirmed stop of the principal, for deliberately delaying an
    /// unchanged client's consumption. It is not an application completion.
    pub fn pause(&mut self) -> io::Result<()> {
        self.control.write_all(b"P")?;
        let guard = crate::hang_guard::deadline(WATCHDOG);
        while !self.snapshot()?.paused {
            if self.state.complete {
                return Err(invalid("program retired before pause"));
            }
            self.wait_readable(guard)?;
        }
        Ok(())
    }

    pub fn resume(&mut self) -> io::Result<()> {
        self.control.write_all(b"C")?;
        let guard = crate::hang_guard::deadline(WATCHDOG);
        while self.snapshot()?.paused {
            if self.state.complete {
                return Err(invalid("program retired before resume"));
            }
            self.wait_readable(guard)?;
        }
        Ok(())
    }

    pub fn snapshot(&mut self) -> io::Result<ProcessState> {
        let mut bytes = [0u8; 1024];
        while !self.eof {
            match self.control.read(&mut bytes) {
                Ok(0) => self.eof = true,
                Ok(count) => self.buffered.extend_from_slice(&bytes[..count]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        if self.buffered.len() > 8192 {
            return Err(invalid("owned process evidence exceeded its bound"));
        }
        while let Some(end) = self.buffered.iter().position(|byte| *byte == b'\n') {
            let line = self.buffered.drain(..=end).collect::<Vec<_>>();
            let text = std::str::from_utf8(&line[..end])
                .map_err(|_| invalid("invalid process evidence"))?;
            let fields = text.split('\t').collect::<Vec<_>>();
            match fields.as_slice() {
                ["held", pid, birth] if self.state.supervisor.is_none() => {
                    let worker = self.outer_birth(parse_birth(pid, birth)?)?;
                    self.namespace_depth = Some(namespace_pids(worker.pid)?.len() - 1);
                    self.worker = Some(ProcessIdentity {
                        birth: worker,
                        pidfd: open_pidfd(worker.pid)?,
                    });
                    self.state.supervisor = Some(Birth::read(self.pid)?);
                }
                ["started", pid, birth] if self.released && self.state.principal.is_none() => {
                    self.state.principal = Some(self.outer_birth(parse_birth(pid, birth)?)?);
                    self.control.write_all(b"A")?;
                }
                ["exited", code]
                    if self.state.principal.is_some() && self.state.exit_code.is_none() =>
                {
                    self.state.exit_code =
                        Some(code.parse().map_err(|_| invalid("invalid exit status"))?);
                }
                ["cancelled"] if self.state.exit_code.is_none() => self.state.cancelled = true,
                ["spawn_failed", errno] if self.state.principal.is_none() => {
                    self.state.spawn_failed = true;
                    self.state.spawn_errno =
                        Some(errno.parse().map_err(|_| invalid("invalid spawn errno"))?);
                }
                ["worker_failed"] if !self.state.complete => {
                    self.state.worker_failed = true;
                }
                ["paused"] if self.state.principal.is_some() && !self.state.paused => {
                    self.state.paused = true
                }
                ["resumed"] if self.state.paused => self.state.paused = false,
                ["complete"]
                    if !self.state.complete
                        && (self.state.exit_code.is_some()
                            || self.state.cancelled
                            || self.state.spawn_failed
                            || self.state.worker_failed) =>
                {
                    self.state.complete = true
                }
                _ => return Err(invalid("unexpected owned process evidence")),
            }
        }
        if self.eof && (!self.state.complete || !self.buffered.is_empty()) {
            return Err(invalid(
                "custodian exited without complete tree retirement evidence",
            ));
        }
        Ok(self.state.clone())
    }

    /// Waits only for execution and retirement. UI tests pump their broker and
    /// check application receipts independently before calling this.
    pub fn finish(&mut self) -> io::Result<ProcessState> {
        let guard = crate::hang_guard::deadline(WATCHDOG);
        let evidence: io::Result<()> = (|| {
            while !self.snapshot()?.complete || !self.eof {
                self.wait_readable(guard)?;
            }
            Ok(())
        })();
        if evidence.is_err() {
            // On protocol failure, kill the namespace init via pinned pidfd so bwrap waits for
            // kernel namespace retirement and reaps it; before handshake, --die-with-parent acts as
            // the backstop.
            let target = self
                .worker
                .as_ref()
                .map(|worker| &worker.pidfd)
                .unwrap_or(&self.pidfd);
            unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    target.as_raw_fd(),
                    libc::SIGKILL,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                );
            }
        }
        // Cleanup has its own authority after a business/evidence timeout.
        let cleanup_guard = crate::hang_guard::deadline(WATCHDOG);
        let cleanup = self.reap(cleanup_guard, evidence.is_ok());
        // A broker may have killed and reaped the transferred wrapper already.
        // Its old pidfd then yields ECHILD before the namespace init finished.
        // The independently pinned init must have exited AND been reaped.
        let namespace = self
            .worker
            .as_ref()
            .map_or(Ok(()), |worker| worker.retire_by(cleanup_guard));
        self.retired = self.reaped && namespace.is_ok();
        evidence?;
        cleanup?;
        namespace?;
        if self.state.worker_failed {
            return Err(invalid("the owned process custodian failed"));
        }
        if self.state.spawn_failed {
            return Err(invalid(&format!(
                "the owned program could not be started (errno {})",
                self.state.spawn_errno.expect("spawn failure carries errno")
            )));
        }
        Ok(self.state.clone())
    }

    /// inner.pid must come from allocation-side SO_PEERCRED/SCM_CREDENTIALS while the process is
    /// alive, not a deeper child's getpid().
    pub fn pin_descendant(&self, inner: Birth) -> io::Result<ProcessIdentity> {
        self.require_live_worker()?;
        let birth = self.outer_birth(inner)?;
        let pidfd = open_pidfd(birth.pid)?;
        if self.outer_birth(inner)? != birth || !birth.present()? {
            return Err(invalid(
                "owned descendant changed while its identity was pinned",
            ));
        }
        self.require_live_worker()?;
        Ok(ProcessIdentity { birth, pidfd })
    }

    fn require_live_worker(&self) -> io::Result<()> {
        let worker = self
            .worker
            .as_ref()
            .ok_or_else(|| invalid("owned namespace has no init identity"))?;
        if self.retired || worker.exited()? || !worker.birth.present()? {
            return Err(invalid(
                "owned namespace no longer accepts descendant identities",
            ));
        }
        Ok(())
    }

    fn wait_readable(&self, guard: std::time::Instant) -> io::Result<()> {
        if seeddesk_wait::ready(&self.control, seeddesk_wait::Interest::Readable, &|| {
            crate::hang_guard::remaining(guard)
        })? {
            return Ok(());
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "owned process stalled",
        ))
    }

    fn reap(&mut self, guard: std::time::Instant, check_status: bool) -> io::Result<()> {
        while !self.reaped {
            // SAFETY: siginfo_t is a plain kernel output structure. P_PIDFD
            // targets the pinned incarnation, never a reused numeric PID.
            let mut information: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let result = unsafe {
                libc::waitid(
                    libc::P_PIDFD,
                    self.pidfd.as_raw_fd() as libc::id_t,
                    &raw mut information,
                    libc::WEXITED | libc::WNOHANG,
                )
            };
            if result == 0 && unsafe { information.si_pid() } != 0 {
                self.reaped = true;
                // The custodian propagates the principal's terminal status.
                let expected = if self.state.worker_failed {
                    1
                } else {
                    self.state
                        .exit_code
                        .unwrap_or(if self.state.spawn_failed { 127 } else { 0 })
                };
                let actual = match information.si_code {
                    libc::CLD_EXITED => unsafe { information.si_status() },
                    libc::CLD_KILLED | libc::CLD_DUMPED => -unsafe { information.si_status() },
                    _ => return Err(invalid("invalid custodian exit state")),
                };
                // bubblewrap reports a signalled namespace init as 128+N.
                if check_status && actual != expected && !(expected < 0 && actual == 128 - expected)
                {
                    return Err(invalid(&format!(
                        "custodian status {actual} disagrees with principal status {expected}"
                    )));
                }
            } else if result < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)
            {
                self.reaped = true;
            } else if result < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
            {
                return Err(io::Error::last_os_error());
            } else if !seeddesk_wait::ready(
                &self.pidfd,
                seeddesk_wait::Interest::Readable,
                &|| crate::hang_guard::remaining(guard),
            )? {
                // The custodian's report channel is at its end already; its
                // exit is what this waits for.
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "owned process custodian did not exit",
                ));
            }
        }
        Ok(())
    }

    fn outer_birth(&self, inner: Birth) -> io::Result<Birth> {
        let mut matching_births = 0;
        let mut matching_namespaces = 0;
        for entry in std::fs::read_dir("/proc")? {
            let entry = entry?;
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(birth) = Birth::read(pid) else {
                continue;
            };
            if birth.start_ticks != inner.start_ticks {
                continue;
            }
            matching_births += 1;
            let Ok(pids) = namespace_pids(pid) else {
                continue;
            };
            let inner_pid = self
                .namespace_depth
                .map_or_else(|| pids.last(), |depth| pids.get(depth))
                .copied();
            if inner_pid != Some(inner.pid) {
                continue;
            }
            matching_namespaces += 1;
            // A matching inner number/tick in a different allocation is not
            // authority. Walk the still-live kernel ancestry to our wrapper.
            let boundary = self
                .worker
                .as_ref()
                .map_or(self.pid, |worker| worker.birth.pid);
            if reaches_owner(pid, boundary, |ancestor| {
                let stat = std::fs::read_to_string(format!("/proc/{ancestor}/stat"))?;
                stat.rsplit_once(')')
                    .and_then(|(_, fields)| fields.split_whitespace().nth(1))
                    .and_then(|pid| pid.parse::<u32>().ok())
                    .ok_or_else(|| invalid("process stat has no parent"))
            }) {
                return Ok(birth);
            }
        }
        Err(invalid(&format!(
            "custodian process birth has no matching owned outer process (birth matches {matching_births}, namespace matches {matching_namespaces})"
        )))
    }
}

fn reaches_owner(
    mut pid: u32,
    boundary: u32,
    mut parent: impl FnMut(u32) -> io::Result<u32>,
) -> bool {
    let mut lineage = Vec::new();
    for _ in 0..128 {
        if pid == boundary {
            return true;
        }
        match parent(pid) {
            Ok(next) if next != 0 && next != pid => {
                lineage.push((pid, next));
                pid = next;
                continue;
            }
            Err(error) if !matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => {
                return false;
            }
            _ => {}
        }
        // An intermediate parent can exit and be reaped after its child
        // named it. The still-live child has then been adopted within the
        // allocation. Resume only at an observed changed parent edge, never
        // by accepting namespace membership or retrying an unchanged chain.
        let mut adopted = None;
        while let Some((child, old_parent)) = lineage.pop() {
            match parent(child) {
                Ok(next) if next != old_parent && next != 0 && next != child => {
                    adopted = Some((child, next));
                    break;
                }
                Err(error) if !matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => {
                    return false;
                }
                _ => {}
            }
        }
        let Some((child, next)) = adopted else {
            return false;
        };
        lineage.push((child, next));
        pid = next;
    }
    false
}

fn namespace_pids(pid: u32) -> io::Result<Vec<u32>> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status"))?;
    let numbers = status
        .lines()
        .find_map(|line| line.strip_prefix("NSpid:"))
        .ok_or_else(|| invalid("process has no PID namespace identity"))?
        .split_whitespace()
        .map(|value| value.parse().map_err(|_| invalid("invalid namespace PID")))
        .collect::<io::Result<Vec<_>>>()?;
    if numbers.is_empty() {
        return Err(invalid("empty PID namespace identity"));
    }
    Ok(numbers)
}

fn open_pidfd(pid: u32) -> io::Result<OwnedFd> {
    let descriptor = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(descriptor as i32) })
}

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        if self.retired {
            return;
        }
        let _ = self.cancel();
        if let Err(error) = self.finish() {
            // The sealed namespace is the final backstop, but never describe
            // missing custody evidence as successful cleanup.
            eprintln!("owned process {} cleanup failed: {error}", self.pid);
            if !std::thread::panicking() {
                panic!("owned process cleanup failed: {error}");
            }
        }
    }
}

fn parse_birth(pid: &str, birth: &str) -> io::Result<Birth> {
    Ok(Birth {
        pid: pid.parse().map_err(|_| invalid("invalid process ID"))?,
        start_ticks: birth
            .parse()
            .map_err(|_| invalid("invalid process birth"))?,
    })
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
#[path = "process_tests.rs"]
mod tests;
