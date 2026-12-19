//! Waiting for the event itself in the independent privileged `root/` workspace.
//!
//! `thread::sleep` is refused by Clippy (`root/clippy.toml`). This crate holds
//! the minimal kernel wait primitives used by `root/controller`:
//!
//! - descriptor readiness: [`first_ready`];
//! - process exit pinned by pidfd: [`Process`];
//! - flock ownership with explicit unlock on drop: [`FlockOwnership`].

mod flock;
pub use flock::FlockOwnership;

use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::process::Child;
use std::time::Duration;

use rustix::event::{PollFd, PollFlags};

/// How much longer a wait may last.
///
/// `remaining` answers `None` once the bound has passed and the wait must
/// report what it has. A wait asks again after every kernel wait it makes, so
/// a bound whose clock stands still keeps waiting until the event arrives, and
/// a bound that already passed still looks once before answering.
pub trait Bound {
    /// How long the wait may still last; `None` once the bound has passed.
    fn remaining(&self) -> Option<Duration>;
}

/// What a descriptor is waited for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interest {
    /// Something to read, a connection to accept, an end of file, a hang-up
    /// or an error: whatever makes the next read answer at once.
    Readable,
}

impl Interest {
    fn flags(self) -> PollFlags {
        match self {
            Self::Readable => PollFlags::IN,
        }
    }
}

fn timeout(remaining: Duration) -> Option<rustix::event::Timespec> {
    rustix::event::Timespec::try_from(remaining).ok()
}

/// Waits until any of `fds` is ready for its interest, or `bound` passes:
/// the index of the first ready descriptor, or `None` once the bound passed
/// with none ready. A hang-up or an error counts as ready.
pub fn first_ready(
    fds: &[(BorrowedFd<'_>, Interest)],
    bound: &impl Bound,
) -> io::Result<Option<usize>> {
    loop {
        let remaining = bound.remaining();
        let mut polled = fds
            .iter()
            .map(|(fd, interest)| PollFd::from_borrowed_fd(*fd, interest.flags()))
            .collect::<Vec<_>>();
        let limit = timeout(remaining.unwrap_or(Duration::ZERO));
        match rustix::event::poll(&mut polled, limit.as_ref()) {
            Ok(0) => {}
            Ok(_) => {
                if let Some(ready) = polled
                    .iter()
                    .position(|descriptor| !descriptor.revents().is_empty())
                {
                    return Ok(Some(ready));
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

/// A process pinned by a pidfd, which becomes readable when the process ends:
/// wait for it with [`first_ready`] without PID-reuse races.
#[derive(Debug)]
pub struct Process {
    pidfd: OwnedFd,
}

impl Process {
    /// Pins the process `pid`, or `None` when no such process exists any more.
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

    /// Pins a child this process has not reaped yet.
    pub fn of_child(child: &Child) -> io::Result<Self> {
        Self::pin(child.id())?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("child {} was already reaped", child.id()),
            )
        })
    }
}

impl AsFd for Process {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.pidfd.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::thread;

    impl<F: Fn() -> Option<Duration>> Bound for F {
        fn remaining(&self) -> Option<Duration> {
            self()
        }
    }

    const NOW: fn() -> Option<Duration> = || None;
    const FOREVER: fn() -> Option<Duration> = || Some(Duration::MAX);

    fn ready(fd: impl AsFd, interest: Interest, bound: &impl Bound) -> io::Result<bool> {
        Ok(first_ready(&[(fd.as_fd(), interest)], bound)?.is_some())
    }

    #[test]
    fn a_wait_whose_bound_passed_still_looks_once() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        assert!(!ready(&ours, Interest::Readable, &NOW).unwrap());
        (&theirs).write_all(b"x").unwrap();
        assert!(ready(&ours, Interest::Readable, &NOW).unwrap());
    }

    #[test]
    fn a_hang_up_is_ready() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        drop(theirs);
        assert!(ready(&ours, Interest::Readable, &FOREVER).unwrap());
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
                &FOREVER,
            )
            .unwrap(),
            Some(1)
        );
        assert_eq!(
            first_ready(&[(quiet.as_fd(), Interest::Readable)], &NOW).unwrap(),
            None
        );
    }

    #[test]
    fn a_bound_that_stands_still_keeps_the_wait_going_until_the_event() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counting = Arc::clone(&asked);
        let peer = thread::spawn(move || (&theirs).write_all(b"x").unwrap());
        let bound = move || {
            counting.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Some(Duration::ZERO)
        };
        assert!(ready(&ours, Interest::Readable, &bound).unwrap());
        assert!(asked.load(std::sync::atomic::Ordering::Relaxed) >= 1);
        peer.join().unwrap();
    }

    #[test]
    fn a_child_process_becomes_ready_on_exit() {
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let process = Process::of_child(&child).unwrap();
        assert!(!ready(&process, Interest::Readable, &NOW).unwrap());
        drop(child.stdin.take());
        assert!(ready(&process, Interest::Readable, &FOREVER).unwrap());
        // Ended, not reaped: the zombie keeps answering.
        assert!(ready(&process, Interest::Readable, &NOW).unwrap());
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn a_process_that_is_gone_pins_nothing() {
        let mut child = Command::new("true").spawn().unwrap();
        let pid = child.id();
        assert!(child.wait().unwrap().success());
        if let Some(process) = Process::pin(pid).unwrap() {
            drop(process);
        }
        assert!(Process::pin(0).is_err());
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn flock_ownership_unlocks_explicitly_on_drop_even_with_cloned_descriptor() {
        use rustix::fs::{flock, FlockOperation};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        let file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .unwrap();
        flock(&file, FlockOperation::NonBlockingLockExclusive).unwrap();
        let inherited = file.try_clone().unwrap();
        let owned = FlockOwnership::new(file);
        let prober = std::fs::File::open(&path).unwrap();
        assert!(flock(&prober, FlockOperation::NonBlockingLockExclusive).is_err());
        drop(owned);
        flock(&prober, FlockOperation::NonBlockingLockExclusive)
            .expect("dropping FlockOwnership explicitly unlocks even with a cloned fd");
        drop(inherited);
    }
}
