//! A direct helper process whose creator stays alive until it is reaped.
//!
//! Use on a worker, for a known foreground executable that preserves its
//! credentials and parent-death signal. This owns exactly one process, never
//! a process group or descendants: services must use their no-fork mode. The
//! caller must not install an independent child reaper or ignore SIGCHLD.
//!
//! Ordinary cancellation kills and reaps through the retained `Child`. On
//! abrupt owner/creator death Linux sends SIGKILL; the kernel's new parent
//! then owns reaping, since a dead owner cannot wait. Drop requests ordinary
//! cleanup of an unobserved child without blocking the dropping thread. Use
//! `terminate_and_wait` when subsequent work requires completed cleanup.

use std::ffi::OsStr;
use std::io;
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;

/// Command spec for a nonprivileged foreground executable at an absolute path with no pre-exec
/// hook, credential/pgid change, daemonizing, or PR_SET_PDEATHSIG clearing.
/// Stdio defaults to /dev/null, env inherits unless cleared, and no shell is invoked.
pub struct CommandSpec {
    command: Command,
}

impl CommandSpec {
    pub fn new(program: impl AsRef<OsStr>) -> io::Result<Self> {
        if !Path::new(program.as_ref()).is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "An owned helper needs an absolute executable path.",
            ));
        }
        let mut command = Command::new(program);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Ok(Self { command })
    }

    pub fn arg(&mut self, argument: impl AsRef<OsStr>) -> &mut Self {
        self.command.arg(argument);
        self
    }

    pub fn args<I, S>(&mut self, arguments: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.command.args(arguments);
        self
    }

    pub fn env(&mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.command.env(key, value);
        self
    }

    pub fn env_remove(&mut self, key: impl AsRef<OsStr>) -> &mut Self {
        self.command.env_remove(key);
        self
    }

    pub fn env_clear(&mut self) -> &mut Self {
        self.command.env_clear();
        self
    }

    pub fn current_dir(&mut self, directory: impl AsRef<Path>) -> &mut Self {
        self.command.current_dir(directory);
        self
    }

    pub fn stdin(&mut self, stream: Stdio) -> &mut Self {
        self.command.stdin(stream);
        self
    }

    pub fn stdout(&mut self, stream: Stdio) -> &mut Self {
        self.command.stdout(stream);
        self
    }

    pub fn stderr(&mut self, stream: Stdio) -> &mut Self {
        self.command.stderr(stream);
        self
    }
}

struct Started {
    id: u32,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
}

/// Owns cancellation and the completion receipt, while the dedicated creator
/// thread retains the exact native `Child`. Taking a pipe never transfers
/// process ownership. This value cannot be converted into a bare `Child`.
pub struct OwnedChild {
    started: Started,
    stopped: Arc<crate::wait::Flag>,
    result: mpsc::Receiver<io::Result<ExitStatus>>,
    worker: Option<JoinHandle<()>>,
    status: Option<ExitStatus>,
}

impl OwnedChild {
    /// Starts on a dedicated thread and waits for exec or an explicit startup
    /// failure. Never call on a window thread. Linux procfs with
    /// CONFIG_PROC_CHILDREN is required; absence refuses the launch.
    pub fn spawn(specification: CommandSpec) -> io::Result<Self> {
        let stopped = Arc::new(crate::wait::Flag::new()?);
        Self::spawn_stoppable(specification, stopped)
    }

    /// Spawns using a caller-retained stop token so replacement or close can cancel even during
    /// startup; the creator thread still owns the child until reaped.
    /// Dropping an observed completion leaves the caller's stop token untouched.
    pub fn spawn_stoppable(
        specification: CommandSpec,
        stopped: Arc<crate::wait::Flag>,
    ) -> io::Result<Self> {
        let stopping = Arc::clone(&stopped);
        let (started_tx, started_rx) = mpsc::sync_channel(1);
        let (result_tx, result_rx) = mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("owned-child".into())
            .spawn(move || {
                if stopping.is_raised() {
                    let _ = started_tx.send(Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "The owned helper was stopped before startup.",
                    )));
                    return;
                }
                let mut child = match spawn_child(specification) {
                    Ok(child) => child,
                    Err(error) => {
                        let _ = started_tx.send(Err(error));
                        return;
                    }
                };
                let started = Started {
                    id: child.process.id(),
                    stdin: child.process.stdin.take(),
                    stdout: child.process.stdout.take(),
                    stderr: child.process.stderr.take(),
                };
                if started_tx.send(Ok(started)).is_err() {
                    // The receiver went away during startup. The guard still
                    // kills/reaps before this creating thread can exit.
                    return;
                }
                let result = supervise(&mut child, &stopping);
                // Even an observation error completes cleanup before its
                // receipt is published or this creating thread goes away.
                drop(child);
                let _ = result_tx.send(result);
            })?;
        match started_rx.recv() {
            Ok(Ok(started)) => Ok(Self {
                started,
                stopped,
                result: result_rx,
                worker: Some(worker),
                status: None,
            }),
            result => {
                let _ = worker.join();
                match result {
                    Ok(Err(error)) => Err(error),
                    _ => Err(worker_ended()),
                }
            }
        }
    }

    /// A diagnostic identifier only. Never use it as authority to signal a
    /// process; cancellation operates on the retained native child.
    pub fn id(&self) -> u32 {
        self.started.id
    }

    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.started.stdin.take()
    }

    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.started.stdout.take()
    }

    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.started.stderr.take()
    }

    /// Requests cleanup and returns at once. Completion still needs `wait`
    /// or `try_wait`; a stop request is not a reap receipt.
    pub fn request_stop(&self) {
        self.stopped.raise();
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if let Some(status) = self.status {
            return Ok(Some(status));
        }
        match self.result.try_recv() {
            Ok(result) => self.record(result).map(Some),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => Err(worker_ended()),
        }
    }

    /// Reaps the exact child (worker-only; callers must drain piped stdout/stderr concurrently to
    /// avoid deadlock).
    /// Closes any untaken stdin pipe before waiting so the child sees EOF; a take_stdin writer
    /// stays caller-owned.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        drop(self.started.stdin.take());
        if let Some(status) = self.status {
            return Ok(status);
        }
        let result = self.result.recv().unwrap_or_else(|_| Err(worker_ended()));
        if let Some(worker) = self.worker.take() {
            worker.join().map_err(|_| worker_ended())?;
        }
        self.record(result)
    }

    /// Requests SIGKILL and waits for reaping. Worker-only. Repeated calls
    /// return the cached status and never signal an already-reaped PID.
    pub fn terminate_and_wait(&mut self) -> io::Result<ExitStatus> {
        self.request_stop();
        self.wait()
    }

    fn record(&mut self, result: io::Result<ExitStatus>) -> io::Result<ExitStatus> {
        let status = result?;
        self.status = Some(status);
        // Detach the settled worker without joining so try_wait never blocks and thread resources
        // retire.
        drop(self.worker.take());
        Ok(status)
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        // Do not raise the shared stop flag after normal completion, or callers adopting the result
        // see false cancellation.
        if self.status.is_none() {
            self.request_stop();
        }
        // Detaching the handle leaves the finite cleanup worker, not the
        // process, in charge. Its retained Child guard runs before it exits.
    }
}

fn worker_ended() -> io::Error {
    io::Error::other("The owned helper worker ended without a reap receipt.")
}

fn spawn_child(specification: CommandSpec) -> io::Result<ChildGuard<Child>> {
    fenced_command(specification)?.spawn().map(ChildGuard::new)
}

fn fenced_command(mut specification: CommandSpec) -> io::Result<Command> {
    let creator = creator_record()?;
    // SAFETY: the private hook performs only prctl/getpid/read system calls,
    // stack arithmetic and errno conversion. It allocates nothing and touches
    // no userspace locks or shared file position. No caller hook can join it.
    unsafe {
        specification.command.pre_exec(move || {
            arm_and_check(
                || {
                    rustix::process::set_parent_process_death_signal(Some(
                        rustix::process::Signal::KILL,
                    ))
                },
                |bytes| rustix::io::read(&creator, bytes),
                rustix::process::getpid().as_raw_nonzero().get() as u32,
            )
            .map_err(io::Error::from)
        });
    }
    crate::child::restore_descriptor_limit(&mut specification.command);
    Ok(specification.command)
}

fn creator_record() -> io::Result<std::os::fd::OwnedFd> {
    // Only this new worker opens this inode, and only its one child reads it.
    // Do not read it here: seq_file could cache pre-fork or stale list bytes.
    // The inode pins the creator's struct pid rather than re-looking up a TID.
    let original = rustix::fs::open(
        c"/proc/thread-self/children",
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?;
    // Command replaces descriptors 0/1/2 BEFORE running pre_exec. Even when
    // the owner started with closed stdio, its proof must survive that setup.
    let creator = rustix::io::fcntl_dupfd_cloexec(&original, 3)?;
    drop(original);
    require_procfs(rustix::fs::fstatfs(&creator)?.f_type)?;
    Ok(creator)
}

fn require_procfs(kind: rustix::fs::FsWord) -> io::Result<()> {
    if kind != rustix::fs::PROC_SUPER_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "An owned helper needs its creator record on genuine Linux procfs.",
        ));
    }
    Ok(())
}

// Linux v6.12 fs/proc/array.c get_children_pid takes tasklist_lock while
// looking up the inode's original task and its children. kernel/exit.c
// forget_original_parent sends pdeath_signal and moves the children under
// that lock's write side. After arming, either our original linkage is still
// present and its removal signals us, or this fresh read refuses exec. This
// also covers reparenting to another live thread of the SAME process.
// proc_pid_make_inode (fs/proc/base.c) retains get_task_pid(PIDTYPE_PID), so
// a held inode never retargets a reused TID. See those upstream functions:
// https://github.com/torvalds/linux/tree/v6.12/fs/proc
// https://github.com/torvalds/linux/blob/v6.12/kernel/exit.c
//
// The children-list omission caveat concerns exiting siblings between reads.
// This creator spawns exactly one child, which is executing this check.
// Absence, a namespace mismatch, malformed data or an extra child fail closed.
fn arm_and_check(
    arm: impl FnOnce() -> rustix::io::Result<()>,
    mut read: impl FnMut(&mut [u8]) -> rustix::io::Result<usize>,
    own_pid: u32,
) -> rustix::io::Result<()> {
    arm()?;
    // Max 10-digit Linux PID + separator + 1 extra byte to fail closed on overlong responses.
    let mut bytes = [0; 12];
    let mut used = 0;
    loop {
        match read(&mut bytes[used..]) {
            Ok(0) => break,
            Ok(count) => {
                used += count;
                if used == bytes.len() {
                    return Err(rustix::io::Errno::CHILD);
                }
            }
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error),
        }
    }
    if sole_child(&bytes[..used], own_pid) {
        Ok(())
    } else {
        Err(rustix::io::Errno::CHILD)
    }
}

fn sole_child(bytes: &[u8], own_pid: u32) -> bool {
    let Some((&b' ', digits)) = bytes.split_last() else {
        return false;
    };
    if digits.is_empty() || digits[0] == b'0' || own_pid == 0 {
        return false;
    }
    digits.iter().try_fold(0_u32, |number, digit| {
        if !digit.is_ascii_digit() {
            return None;
        }
        number.checked_mul(10)?.checked_add(u32::from(digit - b'0'))
    }) == Some(own_pid)
}

fn supervise(child: &mut ChildGuard<Child>, stopped: &crate::wait::Flag) -> io::Result<ExitStatus> {
    if stopped.is_raised() {
        return child.terminate_and_wait();
    }
    if let Some(status) = child.try_wait()? {
        return Ok(status);
    }
    let process = crate::wait::Process::of_child(&child.process)?;
    crate::wait::first_ready(
        &[
            (stopped.as_fd(), crate::wait::Interest::Readable),
            (process.as_fd(), crate::wait::Interest::Readable),
        ],
        &crate::wait::Forever,
    )?;
    if stopped.is_raised() {
        child.terminate_and_wait()
    } else {
        child.wait()
    }
}

// The private seam lets ordering tests use a synchronous fake child. Native
// operation always retains the std Child; no numeric signal operation exists.
trait ChildProcess {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>>;
    fn kill(&mut self) -> io::Result<()>;
    fn wait(&mut self) -> io::Result<ExitStatus>;
}

impl ChildProcess for Child {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        Child::try_wait(self)
    }

    fn kill(&mut self) -> io::Result<()> {
        Child::kill(self)
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        Child::wait(self)
    }
}

struct ChildGuard<C: ChildProcess> {
    process: C,
    status: Option<ExitStatus>,
}

impl<C: ChildProcess> ChildGuard<C> {
    fn new(process: C) -> Self {
        Self {
            process,
            status: None,
        }
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.status.is_none() {
            self.status = self.process.try_wait()?;
        }
        Ok(self.status)
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.status {
            return Ok(status);
        }
        let status = loop {
            match self.process.wait() {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                result => break result?,
            }
        };
        self.status = Some(status);
        Ok(status)
    }

    fn terminate_and_wait(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.try_wait()? {
            return Ok(status);
        }
        // Child::kill also checks its cached wait state. Nothing else can
        // reap this Child, so an exited but unreaped PID cannot be reused.
        self.process.kill()?;
        self.wait()
    }
}

impl<C: ChildProcess> Drop for ChildGuard<C> {
    fn drop(&mut self) {
        if self.status.is_none() {
            let _ = self.process.kill();
            let _ = self.wait();
        }
    }
}

#[cfg(test)]
#[path = "owned_child_tests.rs"]
mod tests;
