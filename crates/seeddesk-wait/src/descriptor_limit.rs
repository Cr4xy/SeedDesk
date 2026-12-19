//! A process that keeps many descriptors open raises its own soft
//! `RLIMIT_NOFILE`, within the hard limit, and gives every program it starts
//! the soft limit it was born with.
//!
//! This crate holds the state because it is the one every crate that starts
//! programs already reaches; installing the restore as a `pre_exec` hook is
//! `seeddesk_tool_sandbox::descriptor_limit::for_child`.
//!
//! A program started from a window is promised the login's limits. Many
//! programs still watch descriptors with `select`, which cannot take one
//! numbered past 1023, and some loop over every possible descriptor to close
//! them; so the raised limit belongs to the process that needs it and is never
//! handed on. The original soft limit is recorded before the first raise, and
//! the hook restores it in each child between fork and exec.
//!
//! A listener whose `accept` is refused for want of descriptors must neither
//! stop nor spin: the refusal ends once any descriptor of the process closes,
//! and nothing announces that. [`AcceptRefusals`] is the one accept step every
//! listener on a thread of its own takes, so that each pauses the same way.

use std::io;
use std::os::fd::BorrowedFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use rustix::io::Errno;
use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};

const NOT_RAISED: u64 = u64::MAX;

/// The soft limit this process had before [`raise`] first raised it.
static ORIGINAL_SOFT: AtomicU64 = AtomicU64::new(NOT_RAISED);

/// Raise this process's soft limit to `wanted`, or to the hard limit when that
/// is lower, and answer the soft limit it now has. A limit already as high is
/// left alone. Programs started through the hook keep the original.
pub fn raise(wanted: u64) -> io::Result<u64> {
    let limit = getrlimit(Resource::Nofile);
    let Some(soft) = limit.current else {
        return Ok(u64::MAX);
    };
    let target = limit.maximum.map_or(wanted, |hard| hard.min(wanted));
    if target <= soft {
        return Ok(soft);
    }
    // Record before setrlimit so concurrent forks restore the original limit, not a raised one.
    let _ = ORIGINAL_SOFT.compare_exchange(NOT_RAISED, soft, Ordering::SeqCst, Ordering::SeqCst);
    setrlimit(
        Resource::Nofile,
        Rlimit {
            current: Some(target),
            maximum: limit.maximum,
        },
    )?;
    Ok(target)
}

pub fn raised() -> bool {
    ORIGINAL_SOFT.load(Ordering::SeqCst) != NOT_RAISED
}

/// Async-signal-safe (no allocations/locks) so children can call it between fork and exec.
pub fn restore_original() -> io::Result<()> {
    let original = ORIGINAL_SOFT.load(Ordering::SeqCst);
    if original == NOT_RAISED {
        return Ok(());
    }
    let limit = getrlimit(Resource::Nofile);
    // The hard limit may have been lowered since; a soft limit above it
    // would be refused.
    let soft = limit.maximum.map_or(original, |hard| hard.min(original));
    setrlimit(
        Resource::Nofile,
        Rlimit {
            current: Some(soft),
            maximum: limit.maximum,
        },
    )?;
    Ok(())
}

/// Whether this error is the system refusing another descriptor, this
/// process's limit or the machine's.
pub fn is_exhaustion(error: &io::Error) -> bool {
    Errno::from_io_error(error).is_some_and(|errno| errno == Errno::MFILE || errno == Errno::NFILE)
}

/// How long a listener whose `accept` was refused for want of resources waits
/// before it tries again. While a descriptor table stays full, a caller waits
/// at most this long after one frees.
pub const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub enum Accepted<T> {
    /// A connection. `recovered` is true for the first one after a run of
    /// refusals, so a caller can say once that its listener serves again.
    Connection {
        value: T,
        recovered: bool,
    },
    /// The system had no descriptor or memory to spare; the step already
    /// waited [`ACCEPT_PAUSE`], or less when `stop` became readable. `first`
    /// is true for the first refusal of a run, so a caller warns once.
    Paused {
        first: bool,
    },
    Failed(io::Error),
}

#[derive(Debug, Default)]
pub struct AcceptRefusals {
    refusing: bool,
}

impl AcceptRefusals {
    pub const fn new() -> Self {
        Self { refusing: false }
    }

    /// Pauses on EMFILE/ENFILE/ENOMEM so poll loops don't spin on the still-readable listener
    /// queue.
    pub fn accept<T>(
        &mut self,
        mut accept: impl FnMut() -> io::Result<T>,
        stop: Option<BorrowedFd<'_>>,
    ) -> Accepted<T> {
        loop {
            match accept() {
                Ok(value) => {
                    let recovered = std::mem::replace(&mut self.refusing, false);
                    return Accepted::Connection { value, recovered };
                }
                Err(error)
                    if error.kind() == io::ErrorKind::Interrupted
                        || Errno::from_io_error(&error) == Some(Errno::CONNABORTED) => {}
                Err(error) if refused_for_resources(&error) => {
                    let first = !std::mem::replace(&mut self.refusing, true);
                    pause(stop);
                    return Accepted::Paused { first };
                }
                Err(error) => return Accepted::Failed(error),
            }
        }
    }
}

/// Whether `accept` was refused for want of descriptors or kernel memory,
/// which another process or another thread may free at any moment.
fn refused_for_resources(error: &io::Error) -> bool {
    is_exhaustion(error)
        || Errno::from_io_error(error)
            .is_some_and(|errno| errno == Errno::NOBUFS || errno == Errno::NOMEM)
}

/// The listeners' pause after a refused accept: [`ACCEPT_PAUSE`], or until
/// `stop` becomes readable, so a stop request still ends it at once.
pub fn pause(stop: Option<BorrowedFd<'_>>) {
    if let Some(stop) = stop {
        let waited = crate::first_ready(
            &[(stop, crate::Interest::Readable)],
            &crate::Once::after(ACCEPT_PAUSE),
        );
        if waited.is_ok() {
            return;
        }
    }
    #[allow(clippy::disallowed_methods)]
    // sleep: exempt a refused accept, out of descriptors, announces nothing when the next one would succeed
    thread::sleep(ACCEPT_PAUSE);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::{AsFd, OwnedFd};
    use std::os::unix::net::{UnixListener, UnixStream};

    #[test]
    fn exhaustion_is_recognised_for_this_process_and_for_the_machine() {
        assert!(is_exhaustion(&io::Error::from_raw_os_error(
            Errno::MFILE.raw_os_error()
        )));
        assert!(is_exhaustion(&io::Error::from_raw_os_error(
            Errno::NFILE.raw_os_error()
        )));
        assert!(!is_exhaustion(&io::Error::from_raw_os_error(
            Errno::NOENT.raw_os_error()
        )));
    }

    #[test]
    fn a_caller_that_left_before_it_was_accepted_is_skipped() {
        let mut answers = vec![Ok(7), Err(io::Error::from(Errno::CONNABORTED))];
        let mut refusals = AcceptRefusals::new();
        let accepted = refusals.accept(|| answers.pop().expect("asked once more"), None);
        assert!(matches!(
            accepted,
            Accepted::Connection {
                value: 7,
                recovered: false
            }
        ));
        assert!(answers.is_empty());
    }

    #[test]
    fn any_other_refusal_is_the_callers_to_handle() {
        let mut refusals = AcceptRefusals::new();
        let accepted = refusals.accept(|| Err::<(), _>(io::Error::from(Errno::BADF)), None);
        assert!(
            matches!(&accepted, Accepted::Failed(error) if Errno::from_io_error(error) == Some(Errno::BADF)),
            "{accepted:?}"
        );
    }

    /// Fills this process's descriptor table: lowers the soft limit to what
    /// is open now and copies a descriptor until the system refuses.
    fn fill_descriptors() -> Vec<OwnedFd> {
        let limit = getrlimit(Resource::Nofile);
        let source = std::fs::File::open("/dev/null").unwrap();
        let open = std::fs::read_dir("/proc/self/fd").unwrap().count() as u64;
        setrlimit(
            Resource::Nofile,
            Rlimit {
                current: Some(open + 8),
                maximum: limit.maximum,
            },
        )
        .unwrap();
        let mut held = Vec::new();
        loop {
            match rustix::io::fcntl_dupfd_cloexec(&source, 0) {
                Ok(copy) => held.push(copy),
                Err(error) => {
                    assert!(is_exhaustion(&error.into()));
                    // Kept with the copies: dropping it would free a slot.
                    held.push(OwnedFd::from(source));
                    return held;
                }
            }
        }
    }

    #[test]
    fn a_full_table_pauses_the_listener_until_a_descriptor_frees() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("listener");
        let listener = UnixListener::bind(&path).unwrap();
        // Non-blocking, so a refusal that took the waiting connection fails
        // the test instead of leaving it waiting.
        listener.set_nonblocking(true).unwrap();
        let (stop, stopping) = UnixStream::pair().unwrap();
        // Readable already, so each pause ends at once.
        use std::io::Write;
        (&stopping).write_all(b"x").unwrap();
        let _client = UnixStream::connect(&path).unwrap();

        let held = fill_descriptors();
        let mut refusals = AcceptRefusals::new();
        let first = refusals.accept(|| listener.accept(), Some(stop.as_fd()));
        let second = refusals.accept(|| listener.accept(), Some(stop.as_fd()));
        drop(held);
        let third = refusals.accept(|| listener.accept(), Some(stop.as_fd()));

        assert!(
            matches!(first, Accepted::Paused { first: true }),
            "{first:?}"
        );
        assert!(
            matches!(second, Accepted::Paused { first: false }),
            "{second:?}"
        );
        assert!(
            matches!(
                third,
                Accepted::Connection {
                    recovered: true,
                    ..
                }
            ),
            "{third:?}"
        );
    }
}
