//! Waiting for the event itself.
//!
//! Nothing in SeedDesk sleeps to let something happen. A pause waits for
//! nothing: it ends before the thing it hoped for, so the caller looks again
//! and pauses again, or long after it, so every caller waits out the pause;
//! and a loaded machine stretches it past any deadline it was meant to fit
//! inside. Clippy refuses `thread::sleep` and every other pause everywhere in
//! the repository (`clippy.toml`, `apps/clippy.toml`).
//!
//! A wait here blocks on the thing it waits for, so it ends the moment that
//! thing happens and costs nothing while it does not:
//!
//! - a descriptor becoming readable or writable: [`ready`], [`first_ready`];
//! - a process ending, whether or not it is a child: [`Process`], and
//!   [`child_exit`] to reap a child that ended;
//! - a thread finishing its work: [`Thread`];
//! - a value another thread changes: [`Shared`];
//! - a file or directory changing: [`Changes`];
//! - a lock's holder letting it go: [`lock_free`];
//! - another thread asking a descriptor waiter to look again: [`Wake`], and
//!   [`Signal`] to ask every such waiter at once;
//! - another thread asking once and for good, to cancel or stop: [`Flag`];
//! - a message on a channel, beside other descriptors: [`sync_channel`].
//!
//! # How long a wait lasts
//!
//! Every wait takes a [`Bound`]: how much longer it may last. The bound is
//! the caller's, read on the caller's clock — a watchdog's deadline, a
//! behaviour-time deadline, a test's hang guard — and this crate reads no
//! clock of its own. A kernel wait's timeout only ends that one wait early;
//! whether the bound passed is decided by asking the bound again. So under a
//! test harness whose clock stands still, a bound that has not passed keeps
//! the wait going however much real time goes by, and a wait whose bound has
//! already passed still looks once before it answers. A bound on a clock the
//! harness moves names what announces the move ([`Bound::moved`]), and a wait
//! on a descriptor looks again the moment it does, as a timer would fire.
//!
//! # When no event exists
//!
//! A peer that offers nothing to wait on — a program whose state can only be
//! read by asking it again — is the one place a pause is still needed. That
//! pause is written where it stands, as [`pause`] (on the caller's clock) or
//! `thread::sleep`, with `#[allow(clippy::disallowed_methods)]` and a comment
//! `// sleep: exempt <reason>` naming what offers no event, so every one is
//! found by searching for that comment and none hides behind a helper.
//!
//! The refused-accept pause of [`descriptor_limit`] is the one pause that sits
//! behind a helper, because every broker listener must take it; its users are
//! found by searching for `AcceptRefusals`.
//!
//! This crate also holds [`kernel_wall`], the system-call filter installed on
//! SeedDesk's untrusted-code sandboxes, because it is the one crate every
//! sandbox launcher already reaches.

mod reader;
pub use reader::BoundedReader;

mod paths;
pub use paths::Paths;
mod flock;
pub use flock::{FlockChildShare, FlockOwnership};
pub mod descriptor_limit;
pub mod kernel_wall;

use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rustix::event::{PollFd, PollFlags};
use rustix::fs::inotify;

/// Transfers one fd ownership reference (no file bytes) over a dedicated Unix stream; caller sets
/// the socket deadline.
/// Returns socket errors or InvalidData on an incomplete frame.
pub fn send_descriptor(socket: &UnixStream, descriptor: BorrowedFd<'_>) -> io::Result<()> {
    use rustix::net::{sendmsg, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
    use std::{io::IoSlice, mem::MaybeUninit};
    let mut storage = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut storage);
    let descriptors = [descriptor];
    if !control.push(SendAncillaryMessage::ScmRights(&descriptors)) {
        return Err(io::Error::other("Could not frame the descriptor transfer"));
    }
    let sent = loop {
        match sendmsg(
            socket,
            &[IoSlice::new(b"F")],
            &mut control,
            SendFlags::NOSIGNAL,
        ) {
            Err(rustix::io::Errno::INTR) => continue,
            result => break result?,
        }
    };
    if sent != 1 {
        return Err(io::Error::other("Incomplete descriptor transfer"));
    }
    Ok(())
}

/// Receives one fd with close-on-exec already set; extra or truncated descriptors are rejected
/// (InvalidData) and closed.
pub fn receive_descriptor(socket: &UnixStream) -> io::Result<OwnedFd> {
    use rustix::net::{recvmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags};
    use std::{io::IoSliceMut, mem::MaybeUninit};
    let mut storage = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut storage);
    let mut marker = [0];
    let received = loop {
        match recvmsg(
            socket,
            &mut [IoSliceMut::new(&mut marker)],
            &mut control,
            RecvFlags::CMSG_CLOEXEC,
        ) {
            Err(rustix::io::Errno::INTR) => continue,
            result => break result?,
        }
    };
    let mut descriptor = None;
    let mut extra = false;
    for message in control.drain() {
        if let RecvAncillaryMessage::ScmRights(descriptors) = message {
            for received in descriptors {
                if descriptor.is_some() {
                    extra = true;
                } else {
                    descriptor = Some(received);
                }
            }
        } else {
            extra = true;
        }
    }
    if received.bytes != 1
        || marker != *b"F"
        || extra
        || received.flags.contains(ReturnFlags::CTRUNC)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid descriptor transfer",
        ));
    }
    descriptor
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Missing transferred descriptor"))
}

/// Wait deadline policy re-queried after every kernel wait so bounds can stand still (harness
/// clock), jump, or stay Forever.
pub trait Bound {
    fn remaining(&self) -> Option<Duration>;

    /// Optional Wake signaled when a test harness moves a non-realtime clock; descriptor waits
    /// poll, clear, and re-query remaining.
    fn moved(&self) -> Option<&Wake> {
        None
    }
}

impl<F: Fn() -> Option<Duration>> Bound for F {
    fn remaining(&self) -> Option<Duration> {
        self()
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Forever;

impl Bound for Forever {
    fn remaining(&self) -> Option<Duration> {
        Some(Duration::MAX)
    }
}

/// A bound that has already passed: the wait looks once and answers.
#[derive(Clone, Copy, Debug, Default)]
pub struct Now;

impl Bound for Now {
    fn remaining(&self) -> Option<Duration> {
        None
    }
}

/// Allows one kernel wait of duration without reading a clock (so frozen harness clocks don't stall
/// it); EINTR ends it early.
#[derive(Debug)]
pub struct Once(std::cell::Cell<Option<Duration>>);

impl Once {
    pub fn after(duration: Duration) -> Self {
        Self(std::cell::Cell::new(Some(duration)))
    }
}

impl Bound for Once {
    fn remaining(&self) -> Option<Duration> {
        self.0.take()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interest {
    /// Something to read, a connection to accept, an end of file, a hang-up
    /// or an error: whatever makes the next read answer at once.
    Readable,
    /// Room to write, or a hang-up or an error.
    Writable,
    /// Kernel state files (sysfs, cgroup.events) are always readable and signal changes via
    /// POLLPRI/POLLERR.
    Changed,
    /// A hang-up or an error alone: the writer of a pipe or the peer of a
    /// socket gone, however much is still there to read.
    Ended,
}

impl Interest {
    fn flags(self) -> PollFlags {
        match self {
            Self::Readable => PollFlags::IN,
            Self::Writable => PollFlags::OUT,
            Self::Changed => PollFlags::PRI,
            Self::Ended => PollFlags::empty(),
        }
    }
}

/// The kernel's timeout for one wait of at most `remaining`: none at all for
/// a wait that may last for ever.
fn timeout(remaining: Duration) -> Option<rustix::event::Timespec> {
    rustix::event::Timespec::try_from(remaining).ok()
}

/// Waits until `fd` is ready for `interest`, or `bound` passes: `true` once
/// it is ready. A hang-up or an error counts as ready, because the next call
/// on the descriptor then answers at once.
pub fn ready(fd: impl AsFd, interest: Interest, bound: &impl Bound) -> io::Result<bool> {
    Ok(first_ready(&[(fd.as_fd(), interest)], bound)?.is_some())
}

pub fn first_ready(
    fds: &[(BorrowedFd<'_>, Interest)],
    bound: &impl Bound,
) -> io::Result<Option<usize>> {
    Ok(first_readiness(fds, bound)?.map(|(index, _)| index))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Readiness {
    flags: PollFlags,
}

impl Readiness {
    pub fn readable(self) -> bool {
        self.flags.contains(PollFlags::IN)
    }

    pub fn writable(self) -> bool {
        self.flags.contains(PollFlags::OUT)
    }

    pub fn ended(self) -> bool {
        self.flags
            .intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL)
    }
}

pub fn first_readiness(
    fds: &[(BorrowedFd<'_>, Interest)],
    bound: &impl Bound,
) -> io::Result<Option<(usize, Readiness)>> {
    let moved = bound.moved();
    loop {
        let remaining = bound.remaining();
        let mut polled = fds
            .iter()
            .map(|(fd, interest)| PollFd::from_borrowed_fd(*fd, interest.flags()))
            .collect::<Vec<_>>();
        if let Some(moved) = moved {
            polled.push(PollFd::from_borrowed_fd(moved.as_fd(), PollFlags::IN));
        }
        let limit = timeout(remaining.unwrap_or(Duration::ZERO));
        match rustix::event::poll(&mut polled, limit.as_ref()) {
            Ok(0) => {}
            Ok(_) => {
                if let Some(ready) = polled[..fds.len()]
                    .iter()
                    .position(|descriptor| !descriptor.revents().is_empty())
                {
                    return Ok(Some((
                        ready,
                        Readiness {
                            flags: polled[ready].revents(),
                        },
                    )));
                }
                // Only the bound's clock moved: ask it again.
                if let Some(moved) = moved {
                    moved.clear()?;
                }
                continue;
            }
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
        }
        if remaining.is_none() {
            return Ok(None);
        }
    }
}

/// Waits for nothing until `bound` passes: the one pause there is, for a peer
/// that announces nothing at all. Clippy refuses it as it refuses
/// `thread::sleep`, so each use says where it stands what offers no event,
/// with `#[allow(clippy::disallowed_methods)]` and `// sleep: exempt <reason>`.
/// Unlike `thread::sleep` it is read on the bound's clock: a pause on
/// behaviour time is one a test moves past instead of waiting out.
pub fn pause(bound: &impl Bound) -> io::Result<()> {
    first_ready(&[], bound).map(|_| ())
}

/// A process pinned by a pidfd: whether it ended can be asked and waited for
/// whoever its parent is, and its PID can never name another process.
#[derive(Debug)]
pub struct Process {
    pidfd: OwnedFd,
}

impl Process {
    pub fn pin(pid: u32) -> io::Result<Option<Self>> {
        let Some(pid) = i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{pid} is no process ID"),
            ));
        };
        match rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty()) {
            Ok(pidfd) => Ok(Some(Self { pidfd })),
            Err(rustix::io::Errno::SRCH) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Pins a child this process has not reaped yet, which cannot have
    /// vanished: a child that ended stays a zombie until it is reaped.
    pub fn of_child(child: &Child) -> io::Result<Self> {
        Self::pin(child.id())?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("child {} was already reaped", child.id()),
            )
        })
    }

    /// Adopts a pidfd another process pinned and handed over, for example
    /// with [`receive_descriptor`]. Unlike [`Self::pin`] it cannot name a
    /// process that took over a reused PID while the descriptor travelled.
    #[must_use]
    pub fn from_pidfd(pidfd: OwnedFd) -> Self {
        Self { pidfd }
    }

    /// Whether the process has ended, without waiting and without reaping it.
    pub fn ended(&self) -> io::Result<bool> {
        self.wait(&Now)
    }

    /// Waits until the process ends, or `bound` passes: `true` once it ended.
    /// Nothing is reaped; a child that ended stays a zombie for its parent.
    pub fn wait(&self, bound: &impl Bound) -> io::Result<bool> {
        ready(&self.pidfd, Interest::Readable, bound)
    }
}

impl AsFd for Process {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.pidfd.as_fd()
    }
}

pub fn child_exit(child: &mut Child, bound: &impl Bound) -> io::Result<Option<ExitStatus>> {
    if let Some(status) = child.try_wait()? {
        return Ok(Some(status));
    }
    let process = Process::of_child(child)?;
    if process.wait(bound)? {
        return child.try_wait();
    }
    Ok(None)
}

/// Which of a program's outputs [`bounded_output`] reads. The other stays
/// whatever the caller set on the command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    Stdout,
    Stderr,
}

#[derive(Debug)]
pub enum Bounded {
    Finished { status: ExitStatus, output: Vec<u8> },
    TooLong,
    TimedOut,
}

/// Runs command in its own process group, reading output up to maximum bytes or bound; kills the
/// whole group (including helpers) on overflow/timeout and always reaps.
pub fn bounded_output(
    command: &mut std::process::Command,
    output: Output,
    maximum: usize,
    bound: &impl Bound,
) -> io::Result<Bounded> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    match output {
        Output::Stdout => command.stdout(Stdio::piped()),
        Output::Stderr => command.stderr(Stdio::piped()),
    };
    let mut running = Group(Some(command.process_group(0).spawn()?));
    let child = running.0.as_mut().expect("the program runs");
    let pipe: OwnedFd = match output {
        Output::Stdout => child.stdout.take().map(OwnedFd::from),
        Output::Stderr => child.stderr.take().map(OwnedFd::from),
    }
    .expect("the read output is piped");
    rustix::fs::fcntl_setfl(
        &pipe,
        rustix::fs::fcntl_getfl(&pipe)? | rustix::fs::OFlags::NONBLOCK,
    )?;
    let mut answer = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        match rustix::io::read(&pipe, &mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                if answer.len().saturating_add(read) > maximum {
                    return Ok(Bounded::TooLong);
                }
                answer.extend_from_slice(&chunk[..read]);
            }
            Err(rustix::io::Errno::AGAIN) => {
                if !ready(&pipe, Interest::Readable, bound)? {
                    return Ok(Bounded::TimedOut);
                }
            }
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let Some(status) = child_exit(child, bound)? else {
        return Ok(Bounded::TimedOut);
    };
    running.0 = None;
    Ok(Bounded::Finished {
        status,
        output: answer,
    })
}

/// A program's process group, killed and its leader reaped when let go.
struct Group(Option<Child>);

impl Drop for Group {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            if let Some(group) = i32::try_from(child.id())
                .ok()
                .and_then(rustix::process::Pid::from_raw)
            {
                let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Spawns flock(1) on a shared fd and explicitly unlocks after reaping: inotify close fires before
/// the kernel releases the lock, and inherited forks could otherwise keep it held.
pub fn lock_free(path: &Path, bound: &impl Bound) -> io::Result<bool> {
    lock_free_observed(path, bound, |_| Ok(()))
}

fn lock_free_observed(
    path: &Path,
    bound: &impl Bound,
    spawned: impl FnOnce(&std::fs::File) -> io::Result<()>,
) -> io::Result<bool> {
    use rustix::fs::{Mode, OFlags};
    let description = match rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    ) {
        Ok(description) => description,
        Err(rustix::io::Errno::NOENT) => return Ok(true),
        Err(error) => return Err(error.into()),
    };
    let description = FlockOwnership::new(std::fs::File::from(description));
    let mut taker = std::process::Command::new("/usr/bin/flock")
        .arg("--exclusive")
        .arg("0")
        .stdin(std::process::Stdio::from(description.file().try_clone()?))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    if let Err(error) = spawned(description.file()) {
        let _ = taker.kill();
        let _ = taker.wait();
        return Err(error);
    }
    let outcome = match child_exit(&mut taker, bound) {
        Ok(Some(status)) if status.success() => Ok(true),
        Ok(Some(status)) => Err(io::Error::other(format!(
            "taking the lock {} ended with {status}",
            path.display()
        ))),
        Ok(None) => {
            let _ = taker.kill();
            taker.wait()?;
            Ok(false)
        }
        Err(error) => {
            let _ = taker.kill();
            let _ = taker.wait();
            Err(error)
        }
    };
    let unlocked = description.release();
    outcome.and_then(|free| unlocked.map(|()| free))
}

/// A thread whose finishing is an event: its work holds one end of a socket
/// pair, which closes the moment the work returns or unwinds, and the other
/// end then reads its end of file.
#[derive(Debug)]
pub struct Thread<T> {
    handle: JoinHandle<T>,
    finished: UnixStream,
}

pub fn spawn<T: Send + 'static>(
    builder: thread::Builder,
    work: impl FnOnce() -> T + Send + 'static,
) -> io::Result<Thread<T>> {
    let (finishing, finished) = UnixStream::pair()?;
    let handle = builder.spawn(move || {
        let _finishing = Finishing(finishing);
        work()
    })?;
    Ok(Thread { handle, finished })
}

/// Calls shutdown(2), not just close, so a concurrent fork holding a duplicated fd before exec
/// cannot keep the waiter blocked.
struct Finishing(UnixStream);

impl Drop for Finishing {
    fn drop(&mut self) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
    }
}

impl<T> Thread<T> {
    /// Waits until the thread's work returned or unwound, or `bound` passes:
    /// `true` once it did, after which [`Thread::join`] returns at once.
    pub fn wait(&self, bound: &impl Bound) -> io::Result<bool> {
        ready(&self.finished, Interest::Readable, bound)
    }

    pub fn is_finished(&self) -> bool {
        // The pair's end is never read and never errs while open; a failed
        // look is a thread that cannot be shown finished.
        self.wait(&Now).unwrap_or(false)
    }

    pub fn join(self) -> thread::Result<T> {
        self.handle.join()
    }

    pub fn thread(&self) -> &thread::Thread {
        self.handle.thread()
    }
}

/// Readable once the thread's work is done, to wait for it beside other
/// descriptors.
impl<T> AsFd for Thread<T> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.finished.as_fd()
    }
}

/// A value other threads change and a waiter waits on: a mutex beside the
/// condition variable every change through [`Shared::update`] notifies.
#[derive(Debug, Default)]
pub struct Shared<T> {
    value: Mutex<T>,
    changed: Condvar,
}

impl<T> Shared<T> {
    pub const fn new(value: T) -> Self {
        Self {
            value: Mutex::new(value),
            changed: Condvar::new(),
        }
    }

    /// Mutating through this guard does not notify waiters; use update or notify_all.
    pub fn lock(&self) -> MutexGuard<'_, T> {
        self.value.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Locks the value, preserving any poison error for callers that report it.
    pub fn lock_checked(&self) -> std::sync::LockResult<MutexGuard<'_, T>> {
        self.value.lock()
    }

    pub fn try_lock(&self) -> std::sync::TryLockResult<MutexGuard<'_, T>> {
        self.value.try_lock()
    }

    pub fn update<R>(&self, change: impl FnOnce(&mut T) -> R) -> R {
        let result = change(&mut self.lock());
        self.changed.notify_all();
        result
    }

    pub fn notify_all(&self) {
        self.changed.notify_all();
    }

    pub fn notify_one(&self) {
        self.changed.notify_one();
    }

    /// Does not wake on Bound::moved() (synthetic clock advances); wait on a descriptor for time
    /// conditions.
    pub fn wait_until(
        &self,
        bound: &impl Bound,
        condition: impl FnMut(&T) -> bool,
    ) -> Option<MutexGuard<'_, T>> {
        let (guard, met) = self.wait_until_guard(self.lock(), bound, condition);
        met.then_some(guard)
    }

    pub fn wait_until_guard<'a>(
        &'a self,
        value: MutexGuard<'a, T>,
        bound: &impl Bound,
        condition: impl FnMut(&T) -> bool,
    ) -> (MutexGuard<'a, T>, bool) {
        wait_condvar_until(&self.changed, value, bound, condition)
    }
}

/// Waits on condvar until condition holds or bound passes. Prefer Shared for new state; for
/// existing owners with separate Mutex/Condvar.
pub fn wait_condvar_until<'a, T>(
    condvar: &Condvar,
    mut guard: MutexGuard<'a, T>,
    bound: &impl Bound,
    mut condition: impl FnMut(&T) -> bool,
) -> (MutexGuard<'a, T>, bool) {
    loop {
        if condition(&guard) {
            return (guard, true);
        }
        let Some(remaining) = bound.remaining() else {
            return (guard, false);
        };
        #[allow(clippy::disallowed_methods)]
        let (next, _) = condvar
            .wait_timeout(guard, remaining)
            .unwrap_or_else(PoisonError::into_inner);
        guard = next;
    }
}

/// Inotify watcher for files and directories; also monitors kernel cgroup.events so waiting for a
/// cgroup to empty works like a file.
#[derive(Debug)]
pub struct Changes {
    inotify: OwnedFd,
}

fn watched() -> inotify::WatchFlags {
    inotify::WatchFlags::ATTRIB
        | inotify::WatchFlags::CLOSE_WRITE
        | inotify::WatchFlags::CREATE
        | inotify::WatchFlags::DELETE
        | inotify::WatchFlags::DELETE_SELF
        | inotify::WatchFlags::MODIFY
        | inotify::WatchFlags::MOVE_SELF
        | inotify::WatchFlags::MOVED_FROM
        | inotify::WatchFlags::MOVED_TO
}

impl Changes {
    pub fn new() -> io::Result<Self> {
        let inotify =
            inotify::init(inotify::CreateFlags::CLOEXEC | inotify::CreateFlags::NONBLOCK)?;
        Ok(Self { inotify })
    }

    pub fn of(path: &Path) -> io::Result<Self> {
        let changes = Self::new()?;
        changes.watch(path)?;
        Ok(changes)
    }

    pub fn watch(&self, path: &Path) -> io::Result<()> {
        self.watch_key(path).map(|_| ())
    }

    /// Watches one directory without recursion, returning the key carried
    /// by its changes. Watch a file's parent to follow atomic replacement.
    pub fn watch_key(&self, path: &Path) -> io::Result<i32> {
        Ok(inotify::add_watch(&self.inotify, path, watched())?)
    }

    /// Watches only directory entry add/remove/move and dir deletion, ignoring file writes so busy
    /// directories cause no noisy wakes; returns the watch key.
    pub fn watch_entries_key(&self, path: &Path) -> io::Result<i32> {
        Ok(inotify::add_watch(
            &self.inotify,
            path,
            inotify::WatchFlags::CREATE
                | inotify::WatchFlags::DELETE
                | inotify::WatchFlags::MOVED_FROM
                | inotify::WatchFlags::MOVED_TO
                | inotify::WatchFlags::DELETE_SELF
                | inotify::WatchFlags::MOVE_SELF
                | inotify::WatchFlags::ONLYDIR,
        )?)
    }

    /// Inotify coalesces consecutive identical events (cannot count opens), and close fires right
    /// before the driver releases the device.
    pub fn watch_opens_key(&self, path: &Path) -> io::Result<i32> {
        Ok(inotify::add_watch(
            &self.inotify,
            path,
            inotify::WatchFlags::OPEN
                | inotify::WatchFlags::CLOSE_WRITE
                | inotify::WatchFlags::CLOSE_NOWRITE
                | inotify::WatchFlags::DELETE_SELF
                | inotify::WatchFlags::MOVE_SELF
                | inotify::WatchFlags::ONLYDIR,
        )?)
    }

    /// Watches one file's CLOSE_WRITE by inode (reports writes via hard links, not name
    /// removal/replacement; watches a symlink itself, never its target).
    pub fn watch_writes_key(&self, path: &Path) -> io::Result<i32> {
        Ok(inotify::add_watch(
            &self.inotify,
            path,
            inotify::WatchFlags::CLOSE_WRITE | inotify::WatchFlags::DONT_FOLLOW,
        )?)
    }

    /// Watches file opens/closes by inode across mounts (symlinks watched directly, needs read
    /// permission, re-adding returns same key; kernel coalesces equal events so opens cannot be
    /// counted).
    pub fn watch_file_opens_key(&self, path: &Path) -> io::Result<i32> {
        Ok(inotify::add_watch(
            &self.inotify,
            path,
            inotify::WatchFlags::OPEN
                | inotify::WatchFlags::CLOSE_WRITE
                | inotify::WatchFlags::CLOSE_NOWRITE
                | inotify::WatchFlags::DONT_FOLLOW,
        )?)
    }

    pub fn unwatch(&self, key: i32) -> io::Result<()> {
        inotify::remove_watch(&self.inotify, key).map_err(Into::into)
    }

    /// Takes a bounded batch of named invalidations. Kernel overflow and a
    /// removed watch invalidate the subscription, requiring authoritative
    /// resynchronization. Events left in the kernel keep this source ready.
    pub fn take(&self) -> io::Result<Vec<Change>> {
        use std::{mem::MaybeUninit, os::unix::ffi::OsStrExt};
        let mut buffer = [MaybeUninit::uninit(); 4096];
        let mut reader = inotify::Reader::new(&self.inotify, &mut buffer);
        let mut changes = Vec::new();
        loop {
            match reader.next() {
                Ok(event) => changes.push(Change {
                    key: event.wd(),
                    removed: event
                        .events()
                        .intersects(inotify::ReadFlags::DELETE | inotify::ReadFlags::MOVED_FROM),
                    name: event
                        .file_name()
                        .map(|name| std::ffi::OsStr::from_bytes(name.to_bytes()).to_owned()),
                    invalidated: event.events().intersects(
                        inotify::ReadFlags::QUEUE_OVERFLOW
                            | inotify::ReadFlags::IGNORED
                            | inotify::ReadFlags::DELETE_SELF
                            | inotify::ReadFlags::MOVE_SELF
                            | inotify::ReadFlags::UNMOUNT,
                    ),
                    settled: event
                        .events()
                        .intersects(inotify::ReadFlags::CLOSE_WRITE | inotify::ReadFlags::MOVED_TO),
                    created: event.events().contains(inotify::ReadFlags::CREATE),
                    opened: event.events().contains(inotify::ReadFlags::OPEN),
                }),
                Err(rustix::io::Errno::AGAIN) => break,
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
            }
            // Never abandon entries already read into the reader's buffer.
            if changes.len() >= 256 && reader.is_buffer_empty() {
                break;
            }
        }
        Ok(changes)
    }

    /// Also watches every read of the file `path`: the moment a reader takes
    /// bytes out of a FIFO, for one.
    pub fn watch_reads(&self, path: &Path) -> io::Result<()> {
        inotify::add_watch(&self.inotify, path, inotify::WatchFlags::ACCESS)?;
        Ok(())
    }

    /// Waits for the next change, or until `bound` passes: `true` once one
    /// came. Every change since watching started, or since the last wait,
    /// counts, so a caller that looks and then waits misses none.
    pub fn wait(&self, bound: &impl Bound) -> io::Result<bool> {
        let changed = ready(&self.inotify, Interest::Readable, bound)?;
        if changed {
            self.forget()?;
        }
        Ok(changed)
    }

    /// Polls condition before waiting and after each change; watching starts before the first check
    /// so intervening changes are never missed.
    pub fn wait_until(
        &self,
        bound: &impl Bound,
        mut condition: impl FnMut() -> bool,
    ) -> io::Result<bool> {
        loop {
            if condition() {
                return Ok(true);
            }
            if !ready(&self.inotify, Interest::Readable, bound)? {
                return Ok(condition());
            }
            self.forget()?;
        }
    }

    /// Discards every change announced so far, for a caller that waited on
    /// this beside other descriptors with [`first_ready`].
    pub fn forget(&self) -> io::Result<()> {
        let mut buffer = [0_u8; 4096];
        loop {
            match rustix::io::read(&self.inotify, &mut buffer) {
                Ok(0) | Err(rustix::io::Errno::AGAIN) => return Ok(()),
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
}

/// A filesystem wakeup, never an authoritative description of file state.
#[derive(Debug, Clone)]
pub struct Change {
    pub key: i32,
    pub removed: bool,
    pub name: Option<std::ffi::OsString>,
    pub invalidated: bool,
    /// The named entry was written and closed, or moved into place: its
    /// contents are complete. A write still in progress, such as the
    /// truncation that starts `echo word > file`, is reported without it.
    pub settled: bool,
    /// The named entry was made: a new file, which may still be written, or
    /// a link, which is complete the moment it is made.
    pub created: bool,
    /// The entry was opened. Without a name, the watched folder itself was
    /// opened, which is what listing it does.
    pub opened: bool,
}

impl AsFd for Changes {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.inotify.as_fd()
    }
}

/// A descriptor another thread makes readable to end a waiter's
/// [`first_ready`] early: a request to stop, or to look at something that
/// changed in memory rather than on a descriptor.
#[derive(Debug)]
pub struct Wake {
    eventfd: OwnedFd,
}

impl Wake {
    pub fn new() -> io::Result<Self> {
        let eventfd = rustix::event::eventfd(
            0,
            rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
        )?;
        Ok(Self { eventfd })
    }

    pub fn wake(&self) -> io::Result<()> {
        match rustix::io::write(&self.eventfd, &1_u64.to_ne_bytes()) {
            // The counter is full: it is readable already.
            Ok(_) | Err(rustix::io::Errno::AGAIN) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn clear(&self) -> io::Result<()> {
        let mut counter = [0_u8; 8];
        match rustix::io::read(&self.eventfd, &mut counter) {
            Ok(_) | Err(rustix::io::Errno::AGAIN) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

impl AsFd for Wake {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.eventfd.as_fd()
    }
}

/// A request another thread makes once — to cancel, to stop — which a waiter
/// on descriptors wakes for: readable from the moment it is raised, for good.
#[derive(Debug)]
pub struct Flag {
    raised: AtomicBool,
    wake: Wake,
}

impl Flag {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            raised: AtomicBool::new(false),
            wake: Wake::new()?,
        })
    }

    pub fn raise(&self) {
        self.raised.store(true, Ordering::Release);
        // A wake that cannot be written is a full counter, readable already.
        let _ = self.wake.wake();
    }

    pub fn is_raised(&self) -> bool {
        self.raised.load(Ordering::Acquire)
    }
}

impl AsFd for Flag {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.wake.as_fd()
    }
}

/// Bounded mpsc channel whose Receiver is an AsFd, readable while a message waits or once all
/// senders are gone.
pub fn sync_channel<T>(bound: usize) -> io::Result<(Sender<T>, Receiver<T>)> {
    let (sender, receiver) = std::sync::mpsc::sync_channel(bound);
    let wake = Arc::new(Wake::new()?);
    Ok((
        Sender {
            inner: Some(sender),
            wake: Arc::clone(&wake),
        },
        Receiver {
            inner: receiver,
            wake,
        },
    ))
}

/// The sending end of a [`sync_channel`]: every message it sends, and its own
/// end, wakes the receiver.
#[derive(Debug)]
pub struct Sender<T> {
    inner: Option<std::sync::mpsc::SyncSender<T>>,
    wake: Arc<Wake>,
}

impl<T> Sender<T> {
    fn inner(&self) -> &std::sync::mpsc::SyncSender<T> {
        self.inner
            .as_ref()
            .expect("a sender is only emptied as it is dropped")
    }

    pub fn send(&self, value: T) -> Result<(), std::sync::mpsc::SendError<T>> {
        let sent = self.inner().send(value);
        // A wake that cannot be written is a full counter, readable already.
        let _ = self.wake.wake();
        sent
    }

    pub fn try_send(&self, value: T) -> Result<(), std::sync::mpsc::TrySendError<T>> {
        let sent = self.inner().try_send(value);
        let _ = self.wake.wake();
        sent
    }
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            wake: Arc::clone(&self.wake),
        }
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        // The sender goes first, so the receiver woken here already sees it
        // gone when it is the last one.
        drop(self.inner.take());
        let _ = self.wake.wake();
    }
}

#[derive(Debug)]
pub struct Receiver<T> {
    inner: std::sync::mpsc::Receiver<T>,
    wake: Arc<Wake>,
}

impl<T> Receiver<T> {
    /// A message if one waits, as `Receiver::try_recv` answers. Finding none
    /// leaves the descriptor unreadable until the next message or the last
    /// sender's end.
    pub fn try_recv(&self) -> Result<T, std::sync::mpsc::TryRecvError> {
        match self.inner.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                // Cleared before looking again, so a message sent between the
                // two looks is either taken now or wakes the next wait.
                let _ = self.wake.clear();
                self.inner.try_recv()
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                // End is an invalidation too, acknowledged once. Leaving a
                // dead endpoint readable would spin a multiplexing owner.
                let _ = self.wake.clear();
                Err(std::sync::mpsc::TryRecvError::Disconnected)
            }
            received => received,
        }
    }

    pub fn recv(&self) -> Result<T, std::sync::mpsc::RecvError> {
        self.inner.recv()
    }

    /// Waits for a message until `bound` passes: the message, `Ok(None)` once
    /// the bound passed with none, or the channel's end.
    pub fn recv_within(
        &self,
        bound: &impl Bound,
    ) -> io::Result<Result<Option<T>, std::sync::mpsc::RecvError>> {
        loop {
            match self.try_recv() {
                Ok(value) => return Ok(Ok(Some(value))),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return Ok(Err(std::sync::mpsc::RecvError))
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
            if !ready(&*self.wake, Interest::Readable, bound)? {
                return Ok(match self.try_recv() {
                    Ok(value) => Ok(Some(value)),
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        Err(std::sync::mpsc::RecvError)
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => Ok(None),
                });
            }
        }
    }
}

/// Readable while a message may wait or once every sender is gone.
impl<T> AsFd for Receiver<T> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.wake.as_fd()
    }
}

/// Broadcast Wake notifier for descriptor waiters watching in-memory state; subscribe before
/// reading state so changes before waiting still wake.
#[derive(Debug, Default)]
pub struct Signal {
    subscribers: Mutex<Vec<Weak<Wake>>>,
}

impl Signal {
    pub const fn new() -> Self {
        Self {
            subscribers: Mutex::new(Vec::new()),
        }
    }

    /// A wake this signal makes readable, for as long as the waiter keeps it.
    pub fn subscribe(&self) -> io::Result<Arc<Wake>> {
        let wake = Arc::new(Wake::new()?);
        let mut subscribers = self
            .subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        subscribers.retain(|subscriber| subscriber.strong_count() > 0);
        subscribers.push(Arc::downgrade(&wake));
        Ok(wake)
    }

    pub fn notify(&self) {
        let mut subscribers = self
            .subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        subscribers.retain(|subscriber| match subscriber.upgrade() {
            Some(wake) => {
                // A wake that cannot be written is a full counter, readable
                // already, or a descriptor already gone with its waiter.
                let _ = wake.wake();
                true
            }
            None => false,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::process::{Command, Stdio};
    use std::sync::{mpsc, Arc};

    fn shell(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", script])
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    #[test]
    fn a_bounded_program_answers_with_its_output_and_status() {
        match bounded_output(
            &mut shell("printf type/answer; exit 3"),
            Output::Stdout,
            64,
            &Forever,
        )
        .unwrap()
        {
            Bounded::Finished { status, output } => {
                assert_eq!(status.code(), Some(3));
                assert_eq!(output, b"type/answer");
            }
            other => panic!("{other:?}"),
        }
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "printf reason >&2"])
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        assert!(matches!(
            bounded_output(&mut command, Output::Stderr, 64, &Forever).unwrap(),
            Bounded::Finished { output, .. } if output == b"reason"
        ));
    }

    #[test]
    fn a_stuck_program_and_its_helpers_are_stopped_when_the_bound_passes() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let mut command = shell("sleep infinity & wait");
        command
            .stdout(Stdio::piped())
            .stdin(Stdio::from(OwnedFd::from(theirs)));
        assert!(matches!(
            bounded_output(&mut command, Output::Stdout, 64, &Now).unwrap(),
            Bounded::TimedOut
        ));
        drop(command);
        // The helper held the other end as its standard input: once the
        // whole group is gone, this end reads its end of file.
        assert!(ready(&ours, Interest::Readable, &Forever).unwrap());
        assert_eq!((&ours).read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn a_program_writing_more_than_the_maximum_is_stopped() {
        assert!(matches!(
            bounded_output(&mut shell("exec yes"), Output::Stdout, 512, &Forever).unwrap(),
            Bounded::TooLong
        ));
    }

    #[test]
    fn a_wait_whose_bound_passed_still_looks_once() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        assert!(!ready(&ours, Interest::Readable, &Now).unwrap());
        (&theirs).write_all(b"x").unwrap();
        assert!(ready(&ours, Interest::Readable, &Now).unwrap());
    }

    #[test]
    fn a_hang_up_is_ready() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        drop(theirs);
        assert!(ready(&ours, Interest::Readable, &Forever).unwrap());
        assert_eq!((&ours).read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn the_first_ready_descriptor_is_named() {
        let (quiet, _quiet_peer) = UnixStream::pair().unwrap();
        let (loud, loud_peer) = UnixStream::pair().unwrap();
        (&loud_peer).write_all(b"x").unwrap();
        assert_eq!(
            first_ready(
                &[
                    (quiet.as_fd(), Interest::Readable),
                    (loud.as_fd(), Interest::Readable),
                ],
                &Forever,
            )
            .unwrap(),
            Some(1)
        );
        assert_eq!(
            first_ready(&[(quiet.as_fd(), Interest::Readable)], &Now).unwrap(),
            None
        );
    }

    /// A bound standing still keeps the wait going: the kernel's timeout ends
    /// one wait, and the bound is asked again.
    #[test]
    fn a_bound_that_stands_still_keeps_the_wait_going_until_the_event() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counting = Arc::clone(&asked);
        let peer = thread::spawn(move || (&theirs).write_all(b"x").unwrap());
        // A zero timeout each time: the wait spins on the bound, never
        // concluding the bound passed while it still answers.
        let bound = move || {
            counting.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Some(Duration::ZERO)
        };
        assert!(ready(&ours, Interest::Readable, &bound).unwrap());
        assert!(asked.load(std::sync::atomic::Ordering::Relaxed) >= 1);
        peer.join().unwrap();
    }

    #[test]
    fn a_child_is_reaped_the_moment_it_exits() {
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        assert_eq!(child_exit(&mut child, &Now).unwrap(), None);
        let process = Process::of_child(&child).unwrap();
        assert!(!process.ended().unwrap());
        drop(child.stdin.take());
        assert!(process.wait(&Forever).unwrap());
        // Ended, not reaped: the zombie keeps answering.
        assert!(process.ended().unwrap());
        let status = child_exit(&mut child, &Now).unwrap().expect("cat exited");
        assert!(status.success());
    }

    #[test]
    fn a_process_that_is_gone_pins_nothing() {
        let mut child = Command::new("true").spawn().unwrap();
        let pid = child.id();
        assert!(child_exit(&mut child, &Forever).unwrap().is_some());
        // Reaped: its PID names nothing of ours any more (or, rarely, a newer
        // process, which is not the one asked about but is still a process).
        if let Some(process) = Process::pin(pid).unwrap() {
            drop(process);
        }
        assert!(Process::pin(0).is_err());
    }

    #[test]
    fn a_thread_that_finished_or_unwound_is_waited_for() {
        let (release, released) = mpsc::channel::<()>();
        let worker = spawn(thread::Builder::new(), move || {
            released.recv().unwrap();
            7
        })
        .unwrap();
        assert!(!worker.is_finished());
        release.send(()).unwrap();
        assert!(worker.wait(&Forever).unwrap());
        assert_eq!(worker.join().unwrap(), 7);

        let panicking = spawn(thread::Builder::new(), || -> () {
            panic!("the work unwinds");
        })
        .unwrap();
        assert!(panicking.wait(&Forever).unwrap());
        assert!(panicking.join().is_err());
    }

    #[test]
    fn a_shared_value_wakes_its_waiter_on_every_change() {
        let shared = Arc::new(Shared::new(0_u32));
        let changing = Arc::clone(&shared);
        let changer = thread::spawn(move || {
            for _ in 0..3 {
                changing.update(|value| *value += 1);
            }
        });
        let value = shared.wait_until(&Forever, |value| *value == 3).unwrap();
        assert_eq!(*value, 3);
        drop(value);
        changer.join().unwrap();
        assert!(shared.wait_until(&Now, |value| *value == 4).is_none());
    }

    #[test]
    fn a_file_appearing_in_a_watched_directory_ends_the_wait() {
        let directory = tempfile::tempdir().unwrap();
        let changes = Changes::of(directory.path()).unwrap();
        let path = directory.path().join("published");
        assert!(!changes.wait_until(&Now, || path.exists()).unwrap());
        let publishing = path.clone();
        let publisher = thread::spawn(move || {
            std::fs::create_dir(&publishing).unwrap();
        });
        assert!(changes.wait_until(&Forever, || path.exists()).unwrap());
        publisher.join().unwrap();
    }

    #[test]
    fn a_change_is_settled_only_once_its_entry_holds_complete_contents() {
        use std::io::Write;
        let directory = tempfile::tempdir().unwrap();
        let changes = Changes::of(directory.path()).unwrap();
        let path = directory.path().join("word");
        let settled = |batch: &[Change]| {
            batch
                .iter()
                .filter(|change| change.name.as_deref() == Some(std::ffi::OsStr::new("word")))
                .map(|change| change.settled)
                .collect::<Vec<_>>()
        };
        // Written in place: the truncation and the write are not settled,
        // the close after writing is.
        // atomic-write: exempt the test writes in place to watch a write in progress.
        #[allow(clippy::disallowed_methods)]
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(b"gles").unwrap();
        let open = changes.take().unwrap();
        assert!(!open.is_empty());
        assert!(settled(&open).iter().all(|settled| !settled), "{open:?}");
        drop(file);
        assert_eq!(settled(&changes.take().unwrap()), vec![true]);
        let staged = directory.path().join("staged");
        // atomic-write: exempt an empty file staged for the move.
        #[allow(clippy::disallowed_methods)]
        std::fs::File::create(&staged).unwrap();
        let _ = changes.take().unwrap();
        std::fs::rename(&staged, &path).unwrap();
        assert!(settled(&changes.take().unwrap()).contains(&true));
        std::fs::remove_file(&path).unwrap();
        let removed = changes.take().unwrap();
        assert!(removed
            .iter()
            .any(|change| change.removed && !change.settled));
        std::os::unix::fs::symlink(&staged, &path).unwrap();
        let made = changes.take().unwrap();
        assert!(
            made.iter().any(|change| change.created && !change.settled),
            "{made:?}"
        );
    }

    #[test]
    fn an_entries_watch_reports_entries_coming_and_going_and_no_writes() {
        use std::io::Write;
        let directory = tempfile::tempdir().unwrap();
        let busy = directory.path().join("busy");
        // atomic-write: exempt the test writes in place to show a write is not reported.
        #[allow(clippy::disallowed_methods)]
        let mut file = std::fs::File::create(&busy).unwrap();
        let changes = Changes::new().unwrap();
        let key = changes.watch_entries_key(directory.path()).unwrap();
        file.write_all(b"noise").unwrap();
        drop(file);
        assert!(
            changes.take().unwrap().is_empty(),
            "a write in the directory wakes nobody"
        );
        std::fs::create_dir(directory.path().join("made")).unwrap();
        std::fs::rename(
            directory.path().join("made"),
            directory.path().join("moved"),
        )
        .unwrap();
        std::fs::remove_dir(directory.path().join("moved")).unwrap();
        let entries = changes.take().unwrap();
        assert!(entries.iter().all(|change| change.key == key));
        assert!(entries.iter().any(|change| change.created));
        assert!(
            entries.iter().filter(|change| change.removed).count() >= 2,
            "{entries:?}"
        );
        assert!(changes.watch_entries_key(&busy).is_err());
    }

    #[test]
    fn an_opens_watch_reports_openings_with_name_and_closes_without_opened() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("pcmC0D0c");
        seeddesk_atomic_file::write(&path, b"device").unwrap();
        let changes = Changes::new().unwrap();
        let key = changes.watch_opens_key(directory.path()).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let opened = changes.take().unwrap();
        assert!(
            opened.iter().any(|change| {
                change.key == key
                    && change.opened
                    && change.name.as_deref() == Some(std::ffi::OsStr::new("pcmC0D0c"))
            }),
            "opening reports opened with the entry name: {opened:?}"
        );
        drop(file);
        let closed = changes.take().unwrap();
        assert!(
            closed.iter().any(|change| {
                change.key == key
                    && !change.opened
                    && change.name.as_deref() == Some(std::ffi::OsStr::new("pcmC0D0c"))
            }),
            "closing reports a change without opened: {closed:?}"
        );
        assert!(changes.watch_opens_key(&path).is_err());
    }

    #[test]
    fn a_file_opens_watch_reports_openings_closes_and_stable_key() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("video0");
        seeddesk_atomic_file::write(&path, b"camera").unwrap();
        let changes = Changes::new().unwrap();
        let key = changes.watch_file_opens_key(&path).unwrap();
        assert_eq!(
            changes.watch_file_opens_key(&path).unwrap(),
            key,
            "adding the watch again returns the same key"
        );
        let file = std::fs::File::open(&path).unwrap();
        let opened = changes.take().unwrap();
        assert!(
            opened
                .iter()
                .any(|change| change.key == key && change.opened),
            "opening reports opened on the file watch: {opened:?}"
        );
        drop(file);
        let closed = changes.take().unwrap();
        assert!(
            closed
                .iter()
                .any(|change| change.key == key && !change.opened),
            "closing reports a change without opened: {closed:?}"
        );
    }

    #[test]
    fn a_writes_watch_reports_the_close_of_the_file_through_any_name_and_nothing_else() {
        use std::io::Write;
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("watched");
        seeddesk_atomic_file::write(&file, b"first").unwrap();
        let other = directory.path().join("other name");
        std::fs::hard_link(&file, &other).unwrap();
        let changes = Changes::new().unwrap();
        let key = changes.watch_writes_key(&file).unwrap();
        let mut writing = std::fs::OpenOptions::new()
            .append(true)
            .open(&other)
            .unwrap();
        writing.write_all(b" more").unwrap();
        assert!(
            changes.take().unwrap().is_empty(),
            "a write still in progress is not reported"
        );
        drop(writing);
        let closed = changes.take().unwrap();
        assert!(
            closed.len() == 1
                && closed[0].key == key
                && closed[0].settled
                && closed[0].name.is_none(),
            "the file closed after a write through another hard link: {closed:?}"
        );
        // Entries coming and going beside it, and its name changing, are not
        // the file's writes.
        seeddesk_atomic_file::write(directory.path().join("beside"), b"x").unwrap();
        std::fs::rename(&other, directory.path().join("renamed")).unwrap();
        assert!(changes
            .take()
            .unwrap()
            .iter()
            .all(|change| change.key != key || change.invalidated));

        // A symlink in a file's place is watched itself: writing its target
        // is not reported.
        let target = directory.path().join("target");
        seeddesk_atomic_file::write(&target, b"t").unwrap();
        let link = directory.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let links = Changes::new().unwrap();
        links.watch_writes_key(&link).unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&target)
            .unwrap()
            .write_all(b" written")
            .unwrap();
        assert!(
            links.take().unwrap().is_empty(),
            "a symlink's target is not followed"
        );
        assert!(Changes::new()
            .unwrap()
            .watch_writes_key(&directory.path().join("missing"))
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound));
    }

    /// A bound whose clock moves is asked again the moment its announcement
    /// comes, though the kernel's own timeout is far away.
    #[test]
    fn a_wait_looks_again_when_its_bound_says_its_clock_moved() {
        struct Moving {
            moves: Arc<Shared<u32>>,
            moved: Arc<Wake>,
        }
        impl Bound for Moving {
            fn remaining(&self) -> Option<Duration> {
                (*self.moves.lock() < 2).then_some(Duration::MAX)
            }
            fn moved(&self) -> Option<&Wake> {
                Some(&self.moved)
            }
        }
        let clock = Signal::new();
        let moves = Arc::new(Shared::new(0));
        let bound = Moving {
            moves: Arc::clone(&moves),
            moved: clock.subscribe().unwrap(),
        };
        let (quiet, _peer) = UnixStream::pair().unwrap();
        let mover = thread::spawn(move || {
            // Two moves: one that leaves the deadline ahead, one that passes it.
            for _ in 0..2 {
                moves.update(|moves| *moves += 1);
                clock.notify();
            }
        });
        assert!(!ready(&quiet, Interest::Readable, &bound).unwrap());
        mover.join().unwrap();
    }

    #[test]
    fn a_signal_wakes_every_subscriber_once_for_each_look() {
        let signal = Signal::new();
        let first = signal.subscribe().unwrap();
        let second = signal.subscribe().unwrap();
        assert!(!ready(&*first, Interest::Readable, &Now).unwrap());
        signal.notify();
        assert!(ready(&*first, Interest::Readable, &Now).unwrap());
        assert!(ready(&*second, Interest::Readable, &Now).unwrap());
        first.clear().unwrap();
        assert!(!ready(&*first, Interest::Readable, &Now).unwrap());
        drop(second);
        signal.notify();
        assert_eq!(signal.subscribers.lock().unwrap().len(), 1);
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn a_lock_is_free_once_its_holder_lets_it_go_and_a_lapsed_wait_never_holds_it() {
        use rustix::fs::{flock, FlockOperation};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        let holder = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .unwrap();
        flock(&holder, FlockOperation::NonBlockingLockExclusive).unwrap();
        // A wait whose bound passed answers that the lock was not free, and
        // the taker it started is gone without having held it.
        assert!(!lock_free(&path, &Now).unwrap());
        let waiter = {
            let path = path.clone();
            thread::spawn(move || lock_free(&path, &Forever).unwrap())
        };
        drop(holder);
        assert!(waiter.join().unwrap());
        let prober = std::fs::File::open(&path).unwrap();
        flock(&prober, FlockOperation::NonBlockingLockExclusive)
            .expect("the lock outlived every taker");
        // Asking about a file that is gone neither waits nor makes it.
        std::fs::remove_file(&path).unwrap();
        assert!(lock_free(&path, &Now).unwrap());
        assert!(!path.exists());
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn a_completed_probe_unlocks_even_a_retained_description() {
        use rustix::fs::{flock, FlockOperation};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        let holder = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .unwrap();
        flock(&holder, FlockOperation::LockExclusive).unwrap();
        let (retained, receiver) = mpsc::channel();
        let (released, release) = mpsc::channel();
        let worker = {
            let path = path.clone();
            thread::spawn(move || {
                lock_free_observed(&path, &Forever, |file| {
                    retained.send(file.try_clone()?).unwrap();
                    release.recv().unwrap();
                    Ok(())
                })
                .unwrap()
            })
        };
        let inherited = receiver.recv().unwrap();
        // The helper has the description and another fork retained a copy.
        flock(&holder, FlockOperation::Unlock).unwrap();
        released.send(()).unwrap();
        assert!(worker.join().unwrap());
        let prober = std::fs::File::open(&path).unwrap();
        flock(&prober, FlockOperation::NonBlockingLockExclusive)
            .expect("the completed probe explicitly unlocks its retained description");
        drop(inherited);
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn a_failed_probe_unlocks_its_retained_description_after_reaping_the_helper() {
        use rustix::fs::{flock, FlockOperation};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        let mut retained = None;
        let result = lock_free_observed(&path, &Forever, |file| {
            // Both this acquisition and the helper use the same description.
            flock(file, FlockOperation::LockExclusive)?;
            retained = Some(file.try_clone()?);
            Err(io::Error::other("ordered observation failure"))
        });
        assert_eq!(
            result.unwrap_err().to_string(),
            "ordered observation failure"
        );
        let prober = std::fs::File::open(&path).unwrap();
        flock(&prober, FlockOperation::NonBlockingLockExclusive)
            .expect("the error path reaps the helper and explicitly unlocks");
        drop(retained);
    }

    #[test]
    fn a_once_bound_grants_one_wait_and_ends_at_its_event_or_its_timeout() {
        let (reader, mut writer) = UnixStream::pair().unwrap();
        assert!(!ready(&reader, Interest::Readable, &Once::after(Duration::ZERO)).unwrap());
        std::io::Write::write_all(&mut writer, b"x").unwrap();
        // However long the one wait may last, the event ends it.
        assert!(ready(
            &reader,
            Interest::Readable,
            &Once::after(Duration::from_secs(3600))
        )
        .unwrap());
        let once = Once::after(Duration::ZERO);
        assert_eq!(once.remaining(), Some(Duration::ZERO));
        assert_eq!(once.remaining(), None, "the one wait was granted");
    }

    #[test]
    fn an_ended_stream_is_told_apart_from_one_with_bytes_to_read() {
        let (reader, mut writer) = UnixStream::pair().unwrap();
        writer.write_all(b"queued").unwrap();
        assert!(ready(&reader, Interest::Readable, &Now).unwrap());
        assert!(!ready(&reader, Interest::Ended, &Now).unwrap());
        drop(writer);
        assert!(ready(&reader, Interest::Ended, &Forever).unwrap());
    }

    #[test]
    fn a_raised_flag_stays_readable() {
        let flag = Flag::new().unwrap();
        assert!(!flag.is_raised());
        assert!(!ready(&flag, Interest::Readable, &Now).unwrap());
        flag.raise();
        assert!(flag.is_raised());
        assert!(ready(&flag, Interest::Readable, &Forever).unwrap());
        assert!(ready(&flag, Interest::Readable, &Now).unwrap());
    }

    #[test]
    fn a_channel_is_readable_while_a_message_waits_and_once_its_senders_are_gone() {
        let (sender, receiver) = sync_channel::<u32>(4).unwrap();
        assert!(!ready(&receiver, Interest::Readable, &Now).unwrap());
        let second = sender.clone();
        sender.send(1).unwrap();
        assert!(ready(&receiver, Interest::Readable, &Now).unwrap());
        assert_eq!(receiver.try_recv(), Ok(1));
        assert_eq!(
            receiver.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        );
        assert!(!ready(&receiver, Interest::Readable, &Now).unwrap());
        let sending = thread::spawn(move || second.send(2).unwrap());
        assert_eq!(receiver.recv_within(&Forever).unwrap(), Ok(Some(2)));
        sending.join().unwrap();
        assert_eq!(receiver.recv_within(&Now).unwrap(), Ok(None));
        drop(sender);
        assert!(ready(&receiver, Interest::Readable, &Forever).unwrap());
        assert_eq!(
            receiver.recv_within(&Forever).unwrap(),
            Err(std::sync::mpsc::RecvError)
        );
        assert!(
            !ready(&receiver, Interest::Readable, &Now).unwrap(),
            "an acknowledged disconnect must not spin the consumer"
        );
    }

    #[test]
    fn a_wake_is_readable_until_it_is_cleared() {
        let wake = Wake::new().unwrap();
        assert!(!ready(&wake, Interest::Readable, &Now).unwrap());
        wake.wake().unwrap();
        wake.wake().unwrap();
        assert!(ready(&wake, Interest::Readable, &Forever).unwrap());
        wake.clear().unwrap();
        assert!(!ready(&wake, Interest::Readable, &Now).unwrap());
    }
}

#[cfg(test)]
mod descriptor_tests {
    use super::*;
    use std::{
        fs::File,
        io::{Read, Write},
    };

    #[test]
    fn transferred_files_outlive_sender_and_keep_close_on_exec() {
        let (sender, receiver) = UnixStream::pair().unwrap();
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"whole captured content").unwrap();
        send_descriptor(&sender, file.as_fd()).unwrap();
        drop(file);
        drop(sender);
        let received = receive_descriptor(&receiver).unwrap();
        assert!(rustix::io::fcntl_getfd(&received)
            .unwrap()
            .contains(rustix::io::FdFlags::CLOEXEC));
        let mut file = File::from(received);
        std::io::Seek::rewind(&mut file).unwrap();
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        assert_eq!(text, "whole captured content");
    }

    #[test]
    fn extra_transferred_descriptors_are_closed_on_refusal() {
        use rustix::net::{sendmsg, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
        use std::{io::IoSlice, mem::MaybeUninit};
        let (sender, receiver) = UnixStream::pair().unwrap();
        let (sent, mut peer) = UnixStream::pair().unwrap();
        let mut storage = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
        let mut control = SendAncillaryBuffer::new(&mut storage);
        let fds = [sent.as_fd(), sent.as_fd()];
        assert!(control.push(SendAncillaryMessage::ScmRights(&fds)));
        sendmsg(
            &sender,
            &[IoSlice::new(b"F")],
            &mut control,
            SendFlags::NOSIGNAL,
        )
        .unwrap();
        assert!(receive_descriptor(&receiver).is_err());
        drop(sent);
        assert_eq!(
            peer.read(&mut [0]).unwrap(),
            0,
            "no refused descriptor keeps its peer alive"
        );
    }

    #[test]
    fn cancelled_transfer_keeps_the_callers_file_owned() {
        let (sender, receiver) = UnixStream::pair().unwrap();
        let file = tempfile::tempfile().unwrap();
        drop(receiver);
        assert!(send_descriptor(&sender, file.as_fd()).is_err());
        assert!(file.metadata().unwrap().is_file());
    }

    #[test]
    fn missing_descriptor_is_refused() {
        let (mut sender, receiver) = UnixStream::pair().unwrap();
        sender.write_all(b"F").unwrap();
        assert_eq!(
            receive_descriptor(&receiver).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
